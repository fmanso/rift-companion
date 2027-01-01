//! Lector/escritor ZIP mínimo y seguro, sin crate `zip`.
//!
//! Solo lo que necesita la app: escribir copias de seguridad
//! (entradas *stored*, sin compresión, con CRC32 propio) y leer zips
//! ajenos acotados (el asset de la release de GitHub y copias de
//! seguridad importadas), con métodos stored (0) y deflate (8) vía
//! flate2. La lectura valida el directorio central, CRC32 y tamaños,
//! y rechaza rutas peligrosas (`..`, absolutas, con `\` o `:`) y
//! bombas zip (demasiadas entradas o demasiado tamaño descomprimido).
//!
//! No soporta ZIP64, cifrado ni métodos distintos de 0/8: un zip así
//! se rechaza con un error claro en vez de interpretarse a medias.

use crate::error::{CoreError, CoreResult};
use std::io::Read;
use std::path::Path;

/// Máximo de entradas aceptadas al leer (la release trae 3 archivos y
/// una copia de seguridad otros 3; 1024 deja margen de sobra).
pub const MAX_ZIP_ENTRIES: usize = 1024;
/// Máximo tamaño descomprimido total aceptado al leer (256 MiB): el
/// ejecutable y la base del colector quedan muy por debajo.
pub const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
/// Máximo tamaño del propio archivo zip aceptado al leer (256 MiB).
pub const MAX_ZIP_FILE_BYTES: u64 = 256 * 1024 * 1024;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
/// Fecha DOS mínima (1980-01-01): las entradas que escribimos no
/// necesitan marca de tiempo (el manifiesto de la copia ya la lleva).
const DOS_DATE_1980: u16 = 0x0021;
const FLAG_UTF8: u16 = 0x0800;
const FLAG_ENCRYPTED: u16 = 0x0001;

/// CRC32 (IEEE, polinomio 0xEDB88320) calculado sin dependencias.
pub fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 != 0 {
                    0xEDB8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// ¿Es segura una ruta de entrada zip? Relativa, con `/` como único
/// separador y sin componentes vacíos, `.` ni `..`. Se rechazan `\`
/// (separador en Windows) y `:` (unidad `C:` y flujos alternos NTFS).
/// Las entradas de directorio (`nombre/`) se validan sin la barra
/// final; quien lee decide si las salta.
fn validate_entry_name(name: &str) -> CoreResult<()> {
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(CoreError::msg(format!(
            "ruta de entrada zip no segura: {name:?}"
        )));
    }
    Ok(())
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_u16(bytes: &[u8], offset: usize) -> CoreResult<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
        .ok_or_else(|| CoreError::msg("zip truncado"))
}

fn read_u32(bytes: &[u8], offset: usize) -> CoreResult<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        .ok_or_else(|| CoreError::msg("zip truncado"))
}

/// Serializa entradas como zip con método stored (sin compresión).
/// Los nombres se validan igual que al leer y no puede haber
/// duplicados: lo que escribimos siempre lo podemos releer.
pub fn write_zip_bytes(entries: &[(&str, &[u8])]) -> CoreResult<Vec<u8>> {
    if entries.len() > MAX_ZIP_ENTRIES {
        return Err(CoreError::msg(format!(
            "demasiadas entradas para el zip: {} (máximo {MAX_ZIP_ENTRIES})",
            entries.len()
        )));
    }
    let mut names: Vec<&str> = Vec::with_capacity(entries.len());
    let mut total: u64 = 0;
    for (name, data) in entries {
        validate_entry_name(name)?;
        if name.ends_with('/') {
            return Err(CoreError::msg(format!(
                "no se escriben entradas de directorio: {name:?}"
            )));
        }
        if names.contains(name) {
            return Err(CoreError::msg(format!("entrada zip duplicada: {name:?}")));
        }
        names.push(name);
        total = total.saturating_add(data.len() as u64);
        if data.len() > u32::MAX as usize || total > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(CoreError::msg(
                "contenido demasiado grande para el zip (sin ZIP64)",
            ));
        }
    }

    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let local_offset = out.len() as u32;

        // Cabecera local.
        push_u32(&mut out, LOCAL_HEADER_SIG);
        push_u16(&mut out, 20); // versión necesaria
        push_u16(&mut out, FLAG_UTF8);
        push_u16(&mut out, 0); // método stored
        push_u16(&mut out, 0); // hora DOS
        push_u16(&mut out, DOS_DATE_1980);
        push_u32(&mut out, crc);
        push_u32(&mut out, size); // comprimido
        push_u32(&mut out, size); // descomprimido
        push_u16(&mut out, name_bytes.len() as u16);
        push_u16(&mut out, 0); // extra
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Entrada del directorio central.
        push_u32(&mut central, CENTRAL_HEADER_SIG);
        push_u16(&mut central, 20); // versión que lo creó
        push_u16(&mut central, 20); // versión necesaria
        push_u16(&mut central, FLAG_UTF8);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, DOS_DATE_1980);
        push_u32(&mut central, crc);
        push_u32(&mut central, size);
        push_u32(&mut central, size);
        push_u16(&mut central, name_bytes.len() as u16);
        push_u16(&mut central, 0); // extra
        push_u16(&mut central, 0); // comentario
        push_u16(&mut central, 0); // disco inicial
        push_u16(&mut central, 0); // atributos internos
        push_u32(&mut central, 0); // atributos externos
        push_u32(&mut central, local_offset);
        central.extend_from_slice(name_bytes);
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    // Fin del directorio central (EOCD), sin comentario.
    push_u32(&mut out, EOCD_SIG);
    push_u16(&mut out, 0); // disco
    push_u16(&mut out, 0); // disco del directorio central
    push_u16(&mut out, entries.len() as u16);
    push_u16(&mut out, entries.len() as u16);
    push_u32(&mut out, central_size);
    push_u32(&mut out, central_offset);
    push_u16(&mut out, 0); // comentario
    Ok(out)
}

/// Escribe un zip (stored) en `path`, creando el directorio padre.
pub fn write_zip(path: &Path, entries: &[(&str, &[u8])]) -> CoreResult<()> {
    let bytes = write_zip_bytes(entries)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Lee un zip de disco. Rechaza archivos de más de
/// [`MAX_ZIP_FILE_BYTES`] antes de cargarlos en memoria.
pub fn read_zip(path: &Path) -> CoreResult<Vec<(String, Vec<u8>)>> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > MAX_ZIP_FILE_BYTES {
        return Err(CoreError::msg(format!(
            "el zip supera el tamaño máximo ({} > {MAX_ZIP_FILE_BYTES} bytes)",
            metadata.len()
        )));
    }
    read_zip_bytes(&std::fs::read(path)?)
}

/// Lee un zip en memoria devolviendo sus entradas de archivo en el
/// orden del directorio central. Las entradas de directorio se
/// validan pero no se devuelven. Todo se verifica: firmas, límites,
/// método, tamaños y CRC32 de cada entrada.
pub fn read_zip_bytes(bytes: &[u8]) -> CoreResult<Vec<(String, Vec<u8>)>> {
    if bytes.len() as u64 > MAX_ZIP_FILE_BYTES {
        return Err(CoreError::msg("el zip supera el tamaño máximo"));
    }
    let eocd = find_eocd(bytes)?;
    let disk = read_u16(bytes, eocd + 4)?;
    let central_disk = read_u16(bytes, eocd + 6)?;
    let entries_here = read_u16(bytes, eocd + 8)?;
    let entries_total = read_u16(bytes, eocd + 10)?;
    let central_size = read_u32(bytes, eocd + 12)?;
    let central_offset = read_u32(bytes, eocd + 16)?;
    if disk != 0 || central_disk != 0 || entries_here != entries_total {
        return Err(CoreError::msg("zip multidisco no soportado"));
    }
    if entries_total == u16::MAX || central_size == u32::MAX || central_offset == u32::MAX {
        return Err(CoreError::msg("zip ZIP64 no soportado"));
    }
    if entries_total as usize > MAX_ZIP_ENTRIES {
        return Err(CoreError::msg(format!(
            "zip con demasiadas entradas: {entries_total} (máximo {MAX_ZIP_ENTRIES})"
        )));
    }
    let central_start = central_offset as usize;
    let central_end = central_start
        .checked_add(central_size as usize)
        .filter(|end| *end <= eocd)
        .ok_or_else(|| CoreError::msg("directorio central del zip fuera de rango"))?;

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total_uncompressed: u64 = 0;
    let mut cursor = central_start;
    for _ in 0..entries_total {
        if read_u32(bytes, cursor)? != CENTRAL_HEADER_SIG {
            return Err(CoreError::msg(
                "directorio central del zip no válido (firma inesperada)",
            ));
        }
        let flags = read_u16(bytes, cursor + 8)?;
        let method = read_u16(bytes, cursor + 10)?;
        let crc = read_u32(bytes, cursor + 16)?;
        let compressed_size = read_u32(bytes, cursor + 20)?;
        let uncompressed_size = read_u32(bytes, cursor + 24)?;
        let name_len = read_u16(bytes, cursor + 28)? as usize;
        let extra_len = read_u16(bytes, cursor + 30)? as usize;
        let comment_len = read_u16(bytes, cursor + 32)? as usize;
        let disk_start = read_u16(bytes, cursor + 34)?;
        let local_offset = read_u32(bytes, cursor + 42)?;
        if flags & FLAG_ENCRYPTED != 0 {
            return Err(CoreError::msg("zip cifrado no soportado"));
        }
        if disk_start != 0
            || compressed_size == u32::MAX
            || uncompressed_size == u32::MAX
            || local_offset == u32::MAX
        {
            return Err(CoreError::msg("zip ZIP64 o multidisco no soportado"));
        }
        let name_start = cursor + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= central_end)
            .ok_or_else(|| CoreError::msg("nombre de entrada zip fuera de rango"))?;
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| CoreError::msg("nombre de entrada zip no es UTF-8"))?
            .to_string();
        validate_entry_name(&name)?;
        cursor = name_end
            .checked_add(extra_len + comment_len)
            .filter(|end| *end <= central_end)
            .ok_or_else(|| CoreError::msg("directorio central del zip fuera de rango"))?;

        if name.ends_with('/') {
            // Directorio: se valida la ruta y se salta; no debe traer
            // datos (el flujo deflate vacío sí ocupa algún byte).
            if uncompressed_size != 0 || crc != 0 {
                return Err(CoreError::msg(format!(
                    "entrada de directorio zip con datos: {name:?}"
                )));
            }
            continue;
        }
        if entries.iter().any(|(existing, _)| existing == &name) {
            return Err(CoreError::msg(format!("entrada zip duplicada: {name:?}")));
        }
        total_uncompressed = total_uncompressed.saturating_add(u64::from(uncompressed_size));
        if u64::from(uncompressed_size) > MAX_ZIP_UNCOMPRESSED_BYTES
            || total_uncompressed > MAX_ZIP_UNCOMPRESSED_BYTES
        {
            return Err(CoreError::msg(
                "zip con demasiado tamaño descomprimido (posible bomba zip)",
            ));
        }
        let data = extract_entry(
            bytes,
            local_offset as usize,
            central_start,
            &name,
            method,
            compressed_size as usize,
            uncompressed_size as usize,
        )?;
        if crc32(&data) != crc {
            return Err(CoreError::msg(format!(
                "CRC32 no coincide en la entrada zip {name:?} (archivo corrupto)"
            )));
        }
        entries.push((name, data));
    }
    if cursor != central_end {
        return Err(CoreError::msg(
            "directorio central del zip con bytes de más",
        ));
    }
    Ok(entries)
}

/// Localiza el EOCD buscando su firma desde el final (el comentario
/// final puede ocupar hasta 64 KiB) y exigiendo que el comentario
/// declarado cuadre exactamente con el resto del archivo.
fn find_eocd(bytes: &[u8]) -> CoreResult<usize> {
    if bytes.len() < 22 {
        return Err(CoreError::msg("no es un zip (demasiado pequeño)"));
    }
    let window = bytes.len().min(22 + u16::MAX as usize);
    let start = bytes.len() - window;
    for offset in (start..=bytes.len() - 22).rev() {
        if read_u32(bytes, offset)? == EOCD_SIG {
            let comment_len = read_u16(bytes, offset + 20)? as usize;
            if offset + 22 + comment_len == bytes.len() {
                return Ok(offset);
            }
        }
    }
    Err(CoreError::msg(
        "no es un zip (sin fin de directorio central)",
    ))
}

/// Extrae una entrada usando su cabecera local para localizar los
/// datos y los tamaños del directorio central (la cabecera local
/// puede traerlos a cero si hay descriptor de datos).
#[allow(clippy::too_many_arguments)]
fn extract_entry(
    bytes: &[u8],
    local_offset: usize,
    central_start: usize,
    name: &str,
    method: u16,
    compressed_size: usize,
    uncompressed_size: usize,
) -> CoreResult<Vec<u8>> {
    if read_u32(bytes, local_offset)? != LOCAL_HEADER_SIG {
        return Err(CoreError::msg(format!(
            "cabecera local zip no válida en {name:?}"
        )));
    }
    let local_method = read_u16(bytes, local_offset + 8)?;
    if local_method != method {
        return Err(CoreError::msg(format!(
            "método zip inconsistente en {name:?}"
        )));
    }
    let name_len = read_u16(bytes, local_offset + 26)? as usize;
    let extra_len = read_u16(bytes, local_offset + 28)? as usize;
    let name_start = local_offset + 30;
    let name_end = name_start
        .checked_add(name_len)
        .ok_or_else(|| CoreError::msg("zip truncado"))?;
    let local_name = bytes
        .get(name_start..name_end)
        .ok_or_else(|| CoreError::msg("zip truncado"))?;
    if local_name != name.as_bytes() {
        return Err(CoreError::msg(format!(
            "nombre zip inconsistente entre cabeceras: {name:?}"
        )));
    }
    let data_start = name_end
        .checked_add(extra_len)
        .ok_or_else(|| CoreError::msg("zip truncado"))?;
    let data_end = data_start
        .checked_add(compressed_size)
        .filter(|end| *end <= central_start && *end <= bytes.len())
        .ok_or_else(|| CoreError::msg(format!("datos zip fuera de rango en {name:?}")))?;
    let compressed = &bytes[data_start..data_end];
    match method {
        0 => {
            if compressed_size != uncompressed_size {
                return Err(CoreError::msg(format!(
                    "tamaños zip inconsistentes en {name:?} (stored)"
                )));
            }
            Ok(compressed.to_vec())
        }
        8 => {
            // Se lee como mucho un byte más de lo declarado: si el
            // flujo infla más, es una bomba o está corrupto.
            let mut decoder =
                flate2::read::DeflateDecoder::new(compressed).take(uncompressed_size as u64 + 1);
            let mut data = Vec::with_capacity(uncompressed_size);
            decoder
                .read_to_end(&mut data)
                .map_err(|e| CoreError::msg(format!("deflate no válido en {name:?}: {e}")))?;
            if data.len() != uncompressed_size {
                return Err(CoreError::msg(format!(
                    "tamaño descomprimido zip inconsistente en {name:?}: \
                     declarado {uncompressed_size}, real {}",
                    data.len()
                )));
            }
            Ok(data)
        }
        other => Err(CoreError::msg(format!(
            "método de compresión zip no soportado ({other}) en {name:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn crc32_known_vector() {
        // Vector clásico: CRC32("123456789") = 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn stored_round_trip_bytes_and_file() {
        let entries: Vec<(&str, &[u8])> = vec![
            ("manifest.json", b"{\"format\":1}"),
            ("carpeta/datos.bin", &[0u8, 1, 2, 255, 254]),
            ("vacio.txt", b""),
        ];
        let bytes = write_zip_bytes(&entries).unwrap();
        let read = read_zip_bytes(&bytes).unwrap();
        assert_eq!(read.len(), 3);
        assert_eq!(
            read[0],
            ("manifest.json".to_string(), b"{\"format\":1}".to_vec())
        );
        assert_eq!(read[1].0, "carpeta/datos.bin");
        assert_eq!(read[1].1, vec![0, 1, 2, 255, 254]);
        assert_eq!(read[2].1, Vec::<u8>::new());

        let dir = std::env::temp_dir().join(format!("rift-zip-test-{}", std::process::id()));
        let path = dir.join("copia.zip");
        write_zip(&path, &entries).unwrap();
        assert_eq!(read_zip(&path).unwrap(), read);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Construye a mano un zip con una entrada deflate, como el que
    /// produce Compress-Archive en la release de Windows.
    fn deflate_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        let compressed = encoder.finish().unwrap();
        let crc = crc32(data);
        let mut out = Vec::new();
        push_u32(&mut out, LOCAL_HEADER_SIG);
        push_u16(&mut out, 20);
        push_u16(&mut out, FLAG_UTF8);
        push_u16(&mut out, 8);
        push_u16(&mut out, 0);
        push_u16(&mut out, DOS_DATE_1980);
        push_u32(&mut out, crc);
        push_u32(&mut out, compressed.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&compressed);
        let central_offset = out.len() as u32;
        push_u32(&mut out, CENTRAL_HEADER_SIG);
        push_u16(&mut out, 20);
        push_u16(&mut out, 20);
        push_u16(&mut out, FLAG_UTF8);
        push_u16(&mut out, 8);
        push_u16(&mut out, 0);
        push_u16(&mut out, DOS_DATE_1980);
        push_u32(&mut out, crc);
        push_u32(&mut out, compressed.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u32(&mut out, 0);
        push_u32(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        let central_size = out.len() as u32 - central_offset;
        push_u32(&mut out, EOCD_SIG);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 1);
        push_u16(&mut out, 1);
        push_u32(&mut out, central_size);
        push_u32(&mut out, central_offset);
        push_u16(&mut out, 0);
        out
    }

    #[test]
    fn reads_deflate_entry() {
        let data = "hola mundo, hola zip. ".repeat(200);
        let zip = deflate_zip("rift-companion.exe", data.as_bytes());
        let read = read_zip_bytes(&zip).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].0, "rift-companion.exe");
        assert_eq!(read[0].1, data.as_bytes());
    }

    #[test]
    fn skips_directory_entries_even_deflated_empty() {
        // Algunos escritores (python zipfile, .NET) deflatan incluso
        // la entrada de directorio vacía: se salta sin devolverla.
        let zip = deflate_zip("carpeta/", b"");
        assert!(read_zip_bytes(&zip).unwrap().is_empty());
    }

    #[test]
    fn rejects_corrupt_crc_and_truncation() {
        let mut zip = write_zip_bytes(&[("a.txt", b"contenido")]).unwrap();
        // Corromper un byte de los datos (tras la cabecera local).
        let data_offset = 30 + "a.txt".len();
        zip[data_offset] ^= 0xFF;
        let error = read_zip_bytes(&zip).unwrap_err().to_string();
        assert!(error.contains("CRC32"), "{error}");

        let good = write_zip_bytes(&[("a.txt", b"contenido")]).unwrap();
        assert!(read_zip_bytes(&good[..good.len() - 10]).is_err());
        assert!(read_zip_bytes(b"esto no es un zip").is_err());
        assert!(read_zip_bytes(b"").is_err());
    }

    #[test]
    fn rejects_dangerous_paths_on_read_and_write() {
        for name in [
            "../fuera.txt",
            "carpeta/../../fuera.txt",
            "/absoluta.txt",
            "C:/windows.txt",
            "carpeta\\windows.txt",
            "./punto.txt",
            "doble//barra.txt",
            "",
        ] {
            assert!(
                write_zip_bytes(&[(name, b"x")]).is_err(),
                "escritura debió rechazar {name:?}"
            );
            // Un zip ajeno con esa ruta también se rechaza al leer.
            let zip = deflate_zip(name, b"x");
            assert!(
                read_zip_bytes(&zip).is_err(),
                "lectura debió rechazar {name:?}"
            );
        }
        assert!(write_zip_bytes(&[("a.txt", b"1"), ("a.txt", b"2")]).is_err());
    }

    #[test]
    fn rejects_zip_bomb_declaration() {
        // Entrada deflate que declara descomprimir más del límite:
        // se rechaza por la declaración, sin inflar nada.
        let mut zip = deflate_zip("bomba.bin", b"pequeno");
        let huge = (MAX_ZIP_UNCOMPRESSED_BYTES + 1) as u32;
        // Tamaño descomprimido en la cabecera central (offset 24).
        let central = zip
            .windows(4)
            .position(|w| w == CENTRAL_HEADER_SIG.to_le_bytes())
            .unwrap();
        zip[central + 24..central + 28].copy_from_slice(&huge.to_le_bytes());
        let error = read_zip_bytes(&zip).unwrap_err().to_string();
        assert!(error.contains("bomba zip"), "{error}");
    }
}
