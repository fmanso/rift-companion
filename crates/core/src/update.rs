//! Actualización contra las releases públicas de GitHub (v0.11 aviso,
//! v0.13 descarga en un clic).
//!
//! Se consulta la última release y se avisa si es más nueva que la
//! versión en ejecución. Si el usuario acepta, se descarga el asset
//! `rift-companion-windows.zip` de esa release —solo si su URL es
//! exactamente la esperada para la etiqueta—, se verifica tamaño y
//! SHA-256 contra lo que publica la API, se extrae el ejecutable a
//! un archivo preparado (`rift-companion.new.exe`) y un script de
//! PowerShell lo sustituye cuando la app se cierra, con copia `.bak`
//! y vuelta atrás si algo falla. Nada se ejecuta de lo descargado
//! hasta que el usuario reinicia con la versión nueva ya colocada.

use crate::error::{CoreError, CoreResult};
use serde::Deserialize;
use sha2::Digest;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// API pública de la última release del repositorio.
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/fmanso/rift-companion/releases/latest";

/// Como mucho una comprobación automática cada 24 horas.
pub const UPDATE_CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;

/// Nombre exacto del asset de Windows en cada release.
pub const WINDOWS_ASSET_NAME: &str = "rift-companion-windows.zip";
/// Ejecutable dentro del zip (en la raíz: el workflow empaqueta el
/// contenido de `dist/rift-companion/`, no la carpeta).
pub const WINDOWS_EXE_ENTRY: &str = "rift-companion.exe";
/// Nombre del ejecutable descargado y verificado, listo para el
/// script de sustitución.
pub const STAGED_EXE_NAME: &str = "rift-companion.new.exe";
/// Tope de descarga del asset (100 MiB): el zip real ronda unos
/// pocos MB; más que esto no es nuestra release.
pub const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// Tamaño mínimo plausible del ejecutable (64 KiB): por debajo, el
/// zip no trae la app aunque empiece por `MZ`.
pub const MIN_EXE_BYTES: usize = 64 * 1024;

/// Versión semántica sencilla (`v1.2.3`, `1.2`, `0.11.0-beta.1`).
///
/// La comparación sigue semver en lo que importa aquí: el núcleo
/// numérico manda y una prerelease es anterior a la versión estable con
/// el mismo núcleo. Los metadatos de build (`+...`) se ignoran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    prerelease: Vec<PrereleasePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrereleasePart {
    Numeric(u64),
    Text(String),
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw
            .strip_prefix('v')
            .or_else(|| raw.strip_prefix('V'))
            .unwrap_or(raw);
        let (without_build, _) = match raw.split_once('+') {
            Some((before, _)) => (before, ()),
            None => (raw, ()),
        };
        let (core_raw, prerelease_raw) = match without_build.split_once('-') {
            Some((core, prerelease)) => (core, Some(prerelease)),
            None => (without_build, None),
        };
        let mut core = [0_u64; 3];
        let parts: Vec<&str> = core_raw.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            core[index] = part.parse().ok()?;
        }
        let mut prerelease = Vec::new();
        if let Some(prerelease_raw) = prerelease_raw {
            if prerelease_raw.is_empty() {
                return None;
            }
            for part in prerelease_raw.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.bytes().all(|byte| byte.is_ascii_digit()) {
                    prerelease.push(PrereleasePart::Numeric(part.parse().ok()?));
                } else {
                    prerelease.push(PrereleasePart::Text(part.to_ascii_lowercase()));
                }
            }
        }
        Some(Self { core, prerelease })
    }

    pub fn is_newer_than(&self, other: &Version) -> bool {
        self.cmp(other) == Ordering::Greater
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.core.cmp(&other.core) {
            Ordering::Equal => {}
            ordering => return ordering,
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            // La estable es posterior a cualquier prerelease del mismo núcleo.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (left, right) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    let ordering = match (left, right) {
                        (PrereleasePart::Numeric(a), PrereleasePart::Numeric(b)) => a.cmp(b),
                        // En semver, un identificador numérico precede a uno de texto.
                        (PrereleasePart::Numeric(_), PrereleasePart::Text(_)) => Ordering::Less,
                        (PrereleasePart::Text(_), PrereleasePart::Numeric(_)) => Ordering::Greater,
                        (PrereleasePart::Text(a), PrereleasePart::Text(b)) => a.cmp(b),
                    };
                    if ordering != Ordering::Equal {
                        return ordering;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Última release publicada, ya validada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRelease {
    /// Etiqueta tal como la publica GitHub (`v0.12.0`).
    pub tag: String,
    pub version: Version,
    pub name: String,
    pub html_url: String,
    /// Asset de Windows descargable en un clic, si la release lo trae
    /// y pasa todas las validaciones. Sin asset solo cabe el aviso
    /// con enlace a la página de la release.
    pub asset: Option<ReleaseAsset>,
}

/// Asset `rift-companion-windows.zip` de una release, validado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    /// URL de descarga: exactamente
    /// `https://github.com/fmanso/rift-companion/releases/download/{tag}/rift-companion-windows.zip`.
    pub download_url: String,
    /// Tamaño publicado por la API, si viene.
    pub size: Option<u64>,
    /// Digest publicado por la API (`sha256:<hex>` en minúsculas),
    /// si viene. Las releases antiguas pueden no traerlo.
    pub digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    #[serde(default)]
    browser_download_url: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

/// URL de descarga esperada para el asset de Windows de `tag`.
pub fn expected_asset_url(tag: &str) -> String {
    format!("https://github.com/fmanso/rift-companion/releases/download/{tag}/{WINDOWS_ASSET_NAME}")
}

/// ¿Es un digest `sha256:<64 hex>` bien formado?
fn valid_sha256_digest(digest: &str) -> bool {
    match digest.split_once(':') {
        Some(("sha256", hex)) => {
            hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        }
        _ => false,
    }
}

/// Extrae y valida el asset de Windows de una release. Cualquier
/// anomalía (ausente, duplicado, URL distinta de la esperada, tamaño
/// imposible o digest mal formado) deja `asset: None`: se avisa de
/// la versión nueva, pero no se ofrece descarga en un clic.
fn validated_asset(tag: &str, assets: &[GithubAsset]) -> Option<ReleaseAsset> {
    // La etiqueta forma parte de la URL: solo caracteres de versión.
    if tag.is_empty()
        || !tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
    {
        return None;
    }
    let mut matching = assets
        .iter()
        .filter(|asset| asset.name == WINDOWS_ASSET_NAME);
    let asset = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let download_url = asset.browser_download_url.clone()?;
    if download_url != expected_asset_url(tag) {
        return None;
    }
    if let Some(size) = asset.size {
        if size == 0 || size > MAX_UPDATE_DOWNLOAD_BYTES {
            return None;
        }
    }
    let digest = match &asset.digest {
        Some(raw) => {
            let normalized = raw.trim().to_ascii_lowercase();
            if !valid_sha256_digest(&normalized) {
                return None;
            }
            Some(normalized)
        }
        None => None,
    };
    Some(ReleaseAsset {
        name: asset.name.clone(),
        download_url,
        size: asset.size,
        digest,
    })
}

/// Parsea la respuesta de `releases/latest`.
///
/// Se exige que el enlace sea de las releases de este repositorio: la
/// app solo abre en el navegador URLs conocidas, nunca una arbitraria
/// que venga en una respuesta de red.
pub fn parse_latest_release(json: &str) -> CoreResult<LatestRelease> {
    let release: GithubRelease = serde_json::from_str(json)?;
    if release.draft || release.prerelease {
        return Err(CoreError::msg(
            "la última release de GitHub es un borrador o una prerelease",
        ));
    }
    let version = Version::parse(&release.tag_name).ok_or_else(|| {
        CoreError::msg(format!(
            "etiqueta de release no reconocida: {}",
            release.tag_name
        ))
    })?;
    if !release
        .html_url
        .starts_with("https://github.com/fmanso/rift-companion/releases/")
    {
        return Err(CoreError::msg(
            "la release de GitHub trae un enlace inesperado",
        ));
    }
    let asset = validated_asset(&release.tag_name, &release.assets);
    Ok(LatestRelease {
        name: release
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| release.tag_name.clone()),
        tag: release.tag_name,
        version,
        html_url: release.html_url,
        asset,
    })
}

/// ¿Toca comprobar ahora? Desactivado por ajuste o comprobado hace
/// menos de 24 h, no. Un reloj que retrocede tampoco dispara otra
/// comprobación inmediata: se espera a que la marca quede atrás.
pub fn should_check_for_update(enabled: bool, last_check_unix: i64, now_unix: i64) -> bool {
    if !enabled {
        return false;
    }
    if last_check_unix <= 0 {
        return true;
    }
    now_unix.saturating_sub(last_check_unix) >= UPDATE_CHECK_INTERVAL_SECS
}

/// Aviso a mostrar, si la release es más nueva que la versión actual.
pub fn update_notice(current_version: &str, release: &LatestRelease) -> Option<String> {
    let current = Version::parse(current_version)?;
    if release.version.is_newer_than(&current) {
        Some(format!(
            "Hay una versión nueva: {} (tienes la {current_version}).",
            release.tag
        ))
    } else {
        None
    }
}

/// Consulta la última release en la API pública de GitHub, sin clave.
pub async fn fetch_latest_release() -> CoreResult<LatestRelease> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(concat!(
            "rift-companion/",
            env!("CARGO_PKG_VERSION"),
            " (personal use)"
        ))
        .build()?;
    let response = http
        .get(LATEST_RELEASE_API_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(CoreError::Http {
            context: "comprobación de actualización".to_string(),
            status: status.as_u16(),
            body: body.chars().take(200).collect(),
        });
    }
    parse_latest_release(&body)
}

/// SHA-256 en hex minúsculas, como lo publica la API de GitHub.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Actualización descargada y verificada, lista para sustituir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    /// Ejecutable nuevo ya verificado (`staging_dir/rift-companion.new.exe`).
    pub staged_exe: PathBuf,
    pub tag: String,
    pub version: Version,
    /// Tamaño del zip descargado.
    pub download_size_bytes: u64,
    /// SHA-256 del zip descargado (coincide con el digest si venía).
    pub sha256: String,
}

/// Parte pura de la actualización: verifica tamaño y SHA-256 del zip
/// contra el asset y extrae el ejecutable, exigiendo cabecera PE
/// (`MZ`) y tamaño mínimo. Acepta el exe en la raíz del zip (como lo
/// empaqueta el workflow) o anidado en `rift-companion/`.
pub fn verify_and_extract_exe(asset: &ReleaseAsset, zip_bytes: &[u8]) -> CoreResult<Vec<u8>> {
    if zip_bytes.len() as u64 > MAX_UPDATE_DOWNLOAD_BYTES {
        return Err(CoreError::msg(format!(
            "la descarga supera el tamaño máximo ({} > {MAX_UPDATE_DOWNLOAD_BYTES} bytes)",
            zip_bytes.len()
        )));
    }
    if let Some(expected_size) = asset.size {
        if zip_bytes.len() as u64 != expected_size {
            return Err(CoreError::msg(format!(
                "el tamaño descargado no coincide con el publicado \
                 ({} != {expected_size} bytes): no se instala nada",
                zip_bytes.len()
            )));
        }
    }
    if let Some(digest) = &asset.digest {
        let expected = digest.strip_prefix("sha256:").unwrap_or(digest);
        let actual = sha256_hex(zip_bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(CoreError::msg(
                "el SHA-256 de la descarga no coincide con el publicado \
                 por GitHub: no se instala nada",
            ));
        }
    }
    let entries = crate::zipfile::read_zip_bytes(zip_bytes)?;
    let nested = format!("rift-companion/{WINDOWS_EXE_ENTRY}");
    let mut found: Vec<&Vec<u8>> = entries
        .iter()
        .filter(|(name, _)| name == WINDOWS_EXE_ENTRY || name == &nested)
        .map(|(_, bytes)| bytes)
        .collect();
    let exe = match found.len() {
        1 => found.remove(0),
        0 => {
            return Err(CoreError::msg(format!(
                "el zip de la release no trae {WINDOWS_EXE_ENTRY}"
            )))
        }
        _ => {
            return Err(CoreError::msg(
                "el zip de la release trae el ejecutable duplicado",
            ))
        }
    };
    if exe.len() < MIN_EXE_BYTES || !exe.starts_with(b"MZ") {
        return Err(CoreError::msg(
            "el ejecutable descargado no parece un PE de Windows válido",
        ));
    }
    Ok(exe.clone())
}

/// Descarga el asset de la release, lo verifica y deja el ejecutable
/// nuevo como `staging_dir/rift-companion.new.exe`.
///
/// La URL se revalida aquí aunque venga de [`parse_latest_release`]:
/// solo se descarga de la URL exacta esperada para la etiqueta. Si
/// algo falla no queda ningún ejecutable preparado (se retira
/// también uno anterior), para que nadie sustituya con un resto.
pub async fn download_and_stage_update(
    release: &LatestRelease,
    staging_dir: &Path,
) -> CoreResult<StagedUpdate> {
    let asset = release.asset.as_ref().ok_or_else(|| {
        CoreError::msg(
            "esta release no trae el asset de Windows descargable; \
             descarga manual desde la página de la release",
        )
    })?;
    if asset.name != WINDOWS_ASSET_NAME || asset.download_url != expected_asset_url(&release.tag) {
        return Err(CoreError::msg(
            "la URL del asset no es la esperada para esta release: no se descarga",
        ));
    }
    if let Some(size) = asset.size {
        if size == 0 || size > MAX_UPDATE_DOWNLOAD_BYTES {
            return Err(CoreError::msg(
                "el tamaño publicado del asset no es plausible: no se descarga",
            ));
        }
    }
    if let Some(digest) = &asset.digest {
        if !valid_sha256_digest(&digest.to_ascii_lowercase()) {
            return Err(CoreError::msg(
                "el digest publicado del asset no es válido: no se descarga",
            ));
        }
    }

    std::fs::create_dir_all(staging_dir)?;
    let staged_exe = staging_dir.join(STAGED_EXE_NAME);
    // Fuera restos de un intento anterior antes de empezar.
    let _ = std::fs::remove_file(&staged_exe);

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .user_agent(concat!(
            "rift-companion/",
            env!("CARGO_PKG_VERSION"),
            " (personal use)"
        ))
        .build()?;
    let mut response = http.get(&asset.download_url).send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(CoreError::Http {
            context: "descarga de actualización".to_string(),
            status: status.as_u16(),
            body: String::new(),
        });
    }
    if let Some(length) = response.content_length() {
        if length > MAX_UPDATE_DOWNLOAD_BYTES {
            return Err(CoreError::msg(
                "la descarga supera el tamaño máximo: no se instala nada",
            ));
        }
    }
    let mut zip_bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if zip_bytes.len() as u64 + chunk.len() as u64 > MAX_UPDATE_DOWNLOAD_BYTES {
            return Err(CoreError::msg(
                "la descarga supera el tamaño máximo: no se instala nada",
            ));
        }
        zip_bytes.extend_from_slice(&chunk);
    }

    let exe = verify_and_extract_exe(asset, &zip_bytes)?;
    // Escritura por temporal + renombrado: el .new.exe solo aparece
    // cuando está completo y verificado.
    let temp = staging_dir.join(format!(".{STAGED_EXE_NAME}.tmp-{}", std::process::id()));
    let written = (|| -> CoreResult<()> {
        std::fs::write(&temp, &exe)?;
        std::fs::rename(&temp, &staged_exe)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
        let _ = std::fs::remove_file(&staged_exe);
    }
    written?;

    Ok(StagedUpdate {
        staged_exe,
        tag: release.tag.clone(),
        version: release.version.clone(),
        download_size_bytes: zip_bytes.len() as u64,
        sha256: sha256_hex(&zip_bytes),
    })
}

/// Comilla una ruta para PowerShell: comillas simples, duplicando
/// las que traiga la propia ruta (`O'Brien` -> `'O''Brien'`).
fn powershell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

/// Script de PowerShell que sustituye el ejecutable en ejecución por
/// el preparado: espera a que `pid` salga (con timeout), copia el
/// actual a `.bak`, mueve el nuevo encima con reintentos, si falla
/// restaura el `.bak`, relanza la app y se autoborra. La copia
/// `.bak` se conserva tras el éxito, por si hay que volver a mano.
///
/// La app lo escribe en un `.ps1` temporal, lo lanza con
/// `powershell -NoProfile -ExecutionPolicy Bypass -File <script>` y
/// se cierra; el script hace el resto sin permisos de administrador.
pub fn replacement_script(pid: u32, current_exe: &Path, staged_exe: &Path) -> String {
    format!(
        r#"# Sustitución de Rift Companion generada por la propia app.
$ErrorActionPreference = 'Stop'
$current = {current}
$staged = {staged}
$backup = "$current.bak"
$targetPid = {pid}

function Invoke-WithRetry {{
    param([scriptblock]$Action, [int]$Attempts = 20)
    for ($i = 0; $i -lt $Attempts; $i++) {{
        try {{
            & $Action
            return $true
        }} catch {{
            Start-Sleep -Milliseconds 500
        }}
    }}
    return $false
}}

# Esperar a que la app se cierre (máx. 60 s). Si sigue viva, no se
# toca nada: la actualización queda preparada para otro intento.
$deadline = (Get-Date).AddSeconds(60)
while ((Get-Process -Id $targetPid -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) {{
    Start-Sleep -Milliseconds 250
}}
if (Get-Process -Id $targetPid -ErrorAction SilentlyContinue) {{
    Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
    exit 1
}}

$replaced = $false
try {{
    if (Test-Path -LiteralPath $current) {{
        if (-not (Invoke-WithRetry {{ Copy-Item -LiteralPath $current -Destination $backup -Force }})) {{
            throw 'no se pudo copiar el ejecutable actual a .bak'
        }}
    }}
    $replaced = Invoke-WithRetry {{ Move-Item -LiteralPath $staged -Destination $current -Force }}
    if (-not $replaced) {{
        throw 'no se pudo colocar el ejecutable nuevo'
    }}
}} catch {{
    # Vuelta atrás: restaurar la copia .bak si la hay.
    if ((-not $replaced) -and (Test-Path -LiteralPath $backup)) {{
        Invoke-WithRetry {{ Copy-Item -LiteralPath $backup -Destination $current -Force }} | Out-Null
    }}
}}

if (Test-Path -LiteralPath $current) {{
    Start-Process -FilePath $current
}}
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
if (-not $replaced) {{
    exit 1
}}
"#,
        current = powershell_quote(current_exe),
        staged = powershell_quote(staged_exe),
        pid = pid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(raw: &str) -> Version {
        Version::parse(raw).unwrap()
    }

    #[test]
    fn compares_versions_semantically() {
        assert!(version("v0.12.0").is_newer_than(&version("0.11.0")));
        assert!(version("0.11.1").is_newer_than(&version("v0.11.0")));
        assert!(version("1.0.0").is_newer_than(&version("0.99.99")));
        assert!(!version("0.11.0").is_newer_than(&version("0.11.0")));
        assert!(!version("0.10.9").is_newer_than(&version("0.11.0")));
        // Componentes omitidos valen cero y el build se ignora.
        assert_eq!(version("1.2"), version("v1.2.0+build.7"));
        // Una prerelease es anterior a su estable.
        assert!(version("0.12.0").is_newer_than(&version("0.12.0-beta.1")));
        assert!(version("0.12.0-beta.2").is_newer_than(&version("0.12.0-beta.1")));
        assert!(version("0.12.0-beta.1").is_newer_than(&version("0.12.0-alpha.9")));
        assert!(Version::parse("no-es-version").is_none());
        assert!(Version::parse("v1.2.3.4").is_none());
        assert!(Version::parse("").is_none());
    }

    #[test]
    fn parses_github_release_fixture() {
        let json = r#"{
            "tag_name": "v0.12.0",
            "name": "Rift Companion 0.12.0",
            "html_url": "https://github.com/fmanso/rift-companion/releases/tag/v0.12.0",
            "draft": false,
            "prerelease": false,
            "assets": [{"name": "rift-companion-windows.zip"}]
        }"#;
        let release = parse_latest_release(json).unwrap();
        assert_eq!(release.tag, "v0.12.0");
        assert_eq!(release.version, version("0.12.0"));
        assert_eq!(release.name, "Rift Companion 0.12.0");
        assert_eq!(
            update_notice("0.11.0", &release).as_deref(),
            Some("Hay una versión nueva: v0.12.0 (tienes la 0.11.0).")
        );
        assert!(update_notice("0.12.0", &release).is_none());
        assert!(update_notice("0.13.0", &release).is_none());
        // Asset sin URL de descarga: aviso sí, un clic no.
        assert!(release.asset.is_none());
    }

    #[test]
    fn rejects_unexpected_release_payloads() {
        // Enlace fuera de las releases del repositorio: no se abre.
        let foreign = r#"{"tag_name":"v9.9.9","html_url":"https://example.com/x"}"#;
        assert!(parse_latest_release(foreign).is_err());
        let prerelease = r#"{
            "tag_name": "v0.12.0-beta.1",
            "html_url": "https://github.com/fmanso/rift-companion/releases/tag/v0.12.0-beta.1",
            "prerelease": true
        }"#;
        assert!(parse_latest_release(prerelease).is_err());
        assert!(parse_latest_release("{}").is_err());
        assert!(parse_latest_release("no json").is_err());
    }

    #[test]
    fn update_check_decision_once_a_day() {
        let now = 1_800_000_000;
        assert!(should_check_for_update(true, 0, now));
        assert!(!should_check_for_update(false, 0, now));
        assert!(!should_check_for_update(true, now - 60, now));
        assert!(!should_check_for_update(
            true,
            now - UPDATE_CHECK_INTERVAL_SECS + 1,
            now
        ));
        assert!(should_check_for_update(
            true,
            now - UPDATE_CHECK_INTERVAL_SECS,
            now
        ));
        // Reloj hacia atrás: no se comprueba en bucle.
        assert!(!should_check_for_update(true, now + 3600, now));
        assert!(!should_check_for_update(false, now - 999_999, now));
    }

    fn release_json(assets: &str) -> String {
        format!(
            r#"{{
                "tag_name": "v0.13.0",
                "name": "Rift Companion 0.13.0",
                "html_url": "https://github.com/fmanso/rift-companion/releases/tag/v0.13.0",
                "draft": false,
                "prerelease": false,
                "assets": {assets}
            }}"#
        )
    }

    #[test]
    fn parses_valid_windows_asset() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let json = release_json(&format!(
            r#"[
                {{"name": "notas.txt",
                  "browser_download_url": "https://github.com/fmanso/rift-companion/releases/download/v0.13.0/notas.txt",
                  "size": 10}},
                {{"name": "rift-companion-windows.zip",
                  "browser_download_url": "https://github.com/fmanso/rift-companion/releases/download/v0.13.0/rift-companion-windows.zip",
                  "size": 1234567,
                  "digest": "{digest}"}}
            ]"#
        ));
        let release = parse_latest_release(&json).unwrap();
        let asset = release.asset.expect("asset válido");
        assert_eq!(asset.name, WINDOWS_ASSET_NAME);
        assert_eq!(asset.download_url, expected_asset_url("v0.13.0"));
        assert_eq!(asset.size, Some(1_234_567));
        assert_eq!(asset.digest.as_deref(), Some(digest.as_str()));

        // Sin size ni digest (release antigua) también vale.
        let json = release_json(
            r#"[{"name": "rift-companion-windows.zip",
                 "browser_download_url": "https://github.com/fmanso/rift-companion/releases/download/v0.13.0/rift-companion-windows.zip"}]"#,
        );
        let asset = parse_latest_release(&json).unwrap().asset.unwrap();
        assert_eq!(asset.size, None);
        assert_eq!(asset.digest, None);
    }

    #[test]
    fn invalid_or_foreign_asset_means_no_one_click() {
        let url = expected_asset_url("v0.13.0");
        for assets in [
            // Sin assets / asset ajeno.
            "[]".to_string(),
            format!(
                r#"[{{"name": "otro.zip", "browser_download_url": "{url}", "size": 10}}]"#
            ),
            // URL de otro repositorio, de otra etiqueta o con truco.
            r#"[{"name": "rift-companion-windows.zip",
                 "browser_download_url": "https://github.com/otro/rift-companion/releases/download/v0.13.0/rift-companion-windows.zip",
                 "size": 10}]"#
                .to_string(),
            r#"[{"name": "rift-companion-windows.zip",
                 "browser_download_url": "https://github.com/fmanso/rift-companion/releases/download/v9.9.9/rift-companion-windows.zip",
                 "size": 10}]"#
                .to_string(),
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}?x=1", "size": 10}}]"#
            ),
            // Tamaño imposible.
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": 0}}]"#
            ),
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": {}}}]"#,
                MAX_UPDATE_DOWNLOAD_BYTES + 1
            ),
            // Digest mal formado: no se ignora, se descarta el asset.
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": 10,
                     "digest": "sha256:no-es-hex"}}]"#
            ),
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": 10,
                     "digest": "md5:{}"}}]"#,
                "a".repeat(32)
            ),
            // Duplicado: ambiguo.
            format!(
                r#"[{{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": 10}},
                    {{"name": "rift-companion-windows.zip",
                     "browser_download_url": "{url}", "size": 10}}]"#
            ),
        ] {
            let release = parse_latest_release(&release_json(&assets)).unwrap();
            assert!(release.asset.is_none(), "assets: {assets}");
            // El aviso de versión nueva sigue funcionando.
            assert!(update_notice("0.12.0", &release).is_some());
        }
    }

    fn fake_exe() -> Vec<u8> {
        let mut exe = vec![0u8; MIN_EXE_BYTES + 1024];
        exe[0] = b'M';
        exe[1] = b'Z';
        exe
    }

    fn asset_for(zip: &[u8]) -> ReleaseAsset {
        ReleaseAsset {
            name: WINDOWS_ASSET_NAME.to_string(),
            download_url: expected_asset_url("v0.13.0"),
            size: Some(zip.len() as u64),
            digest: Some(format!("sha256:{}", sha256_hex(zip))),
        }
    }

    #[test]
    fn verifies_and_extracts_exe_from_zip() {
        let exe = fake_exe();
        // Como lo empaqueta el workflow: exe en la raíz, con README.
        let zip = crate::zipfile::write_zip_bytes(&[
            (WINDOWS_EXE_ENTRY, exe.as_slice()),
            ("README.md", b"hola".as_slice()),
            ("LICENSE", b"MIT".as_slice()),
        ])
        .unwrap();
        let asset = asset_for(&zip);
        assert_eq!(verify_and_extract_exe(&asset, &zip).unwrap(), exe);

        // También anidado en carpeta, por si el empaquetado cambia.
        let nested = crate::zipfile::write_zip_bytes(&[(
            "rift-companion/rift-companion.exe",
            exe.as_slice(),
        )])
        .unwrap();
        assert_eq!(
            verify_and_extract_exe(&asset_for(&nested), &nested).unwrap(),
            exe
        );
    }

    #[test]
    fn rejects_bad_downloads() {
        let exe = fake_exe();
        let zip = crate::zipfile::write_zip_bytes(&[(WINDOWS_EXE_ENTRY, exe.as_slice())]).unwrap();

        // Digest que no coincide.
        let mut asset = asset_for(&zip);
        asset.digest = Some(format!("sha256:{}", "0".repeat(64)));
        let error = verify_and_extract_exe(&asset, &zip)
            .unwrap_err()
            .to_string();
        assert!(error.contains("SHA-256"), "{error}");

        // Tamaño que no coincide.
        let mut asset = asset_for(&zip);
        asset.size = Some(zip.len() as u64 + 1);
        assert!(verify_and_extract_exe(&asset, &zip).is_err());

        // Sin exe, exe que no es PE y exe demasiado pequeño.
        let no_exe = crate::zipfile::write_zip_bytes(&[("README.md", b"hola".as_slice())]).unwrap();
        assert!(verify_and_extract_exe(&asset_for(&no_exe), &no_exe).is_err());
        let not_pe = vec![0u8; MIN_EXE_BYTES + 1];
        let zip_not_pe =
            crate::zipfile::write_zip_bytes(&[(WINDOWS_EXE_ENTRY, not_pe.as_slice())]).unwrap();
        assert!(verify_and_extract_exe(&asset_for(&zip_not_pe), &zip_not_pe).is_err());
        let tiny = b"MZ".to_vec();
        let zip_tiny =
            crate::zipfile::write_zip_bytes(&[(WINDOWS_EXE_ENTRY, tiny.as_slice())]).unwrap();
        assert!(verify_and_extract_exe(&asset_for(&zip_tiny), &zip_tiny).is_err());

        // Basura que no es zip.
        let asset = ReleaseAsset {
            name: WINDOWS_ASSET_NAME.to_string(),
            download_url: expected_asset_url("v0.13.0"),
            size: None,
            digest: None,
        };
        assert!(verify_and_extract_exe(&asset, b"no es un zip").is_err());
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn replacement_script_waits_backs_up_rolls_back_and_escapes() {
        let current = Path::new(r"C:\Users\O'Brien\Rift Companion\rift-companion.exe");
        let staged = Path::new(r"C:\Users\O'Brien\Rift Companion\rift-companion.new.exe");
        let script = replacement_script(4242, current, staged);
        // Rutas entre comillas simples con el apóstrofo duplicado.
        assert!(
            script.contains(r"$current = 'C:\Users\O''Brien\Rift Companion\rift-companion.exe'"),
            "{script}"
        );
        assert!(script.contains(r"rift-companion.new.exe'"));
        assert!(!script.contains(r"O'Brien\Rift"), "{script}");
        // Espera al PID con timeout.
        assert!(script.contains("$targetPid = 4242"));
        assert!(script.contains("Get-Process -Id $targetPid"));
        assert!(script.contains("AddSeconds(60)"));
        // Copia .bak, sustitución con reintentos y vuelta atrás.
        assert!(script.contains(r#"$backup = "$current.bak""#));
        assert!(script.contains("Copy-Item -LiteralPath $current -Destination $backup"));
        assert!(script.contains("Move-Item -LiteralPath $staged -Destination $current"));
        assert!(script.contains("Copy-Item -LiteralPath $backup -Destination $current"));
        assert!(script.contains("Invoke-WithRetry"));
        // Relanza y se autoborra.
        assert!(script.contains("Start-Process -FilePath $current"));
        assert!(script.contains("Remove-Item -LiteralPath $PSCommandPath"));
    }
}
