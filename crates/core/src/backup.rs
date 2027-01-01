//! Copia de seguridad y restauración sin secretos (v0.13).
//!
//! Una copia es un zip con `manifest.json`, `settings.json` y, si se
//! incluye, `collector.db`. Nunca lleva claves: [`AppSettings`] no
//! las contiene (viven en el almacén de credenciales del sistema) y
//! aquí no se añade nada más.
//!
//! Restaurar es en dos pasos para no pisar datos a mitad de uso:
//! [`stage_restore`] valida la copia, guarda una copia previa
//! automática de lo actual y deja lo nuevo en
//! `config_dir/pending-restore/`; [`apply_pending_restore`] lo aplica
//! al arrancar, antes de abrir ajustes ni base de datos.

use crate::error::{CoreError, CoreResult};
use crate::model::now_unix;
use crate::settings::AppSettings;
use crate::zipfile::{read_zip, write_zip};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const BACKUP_FORMAT: &str = "rift-companion-backup";
pub const BACKUP_FORMAT_VERSION: u32 = 1;
pub const MANIFEST_ENTRY: &str = "manifest.json";
pub const SETTINGS_ENTRY: &str = "settings.json";
pub const DATABASE_ENTRY: &str = "collector.db";
/// Subdirectorio de `config_dir` con la restauración preparada.
pub const PENDING_RESTORE_DIR: &str = "pending-restore";
/// Subdirectorio de `config_dir` con las copias previas automáticas.
pub const PRE_RESTORE_BACKUPS_DIR: &str = "backups";
const MARKER_ENTRY: &str = "marker.json";
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BackupManifest {
    format: String,
    format_version: u32,
    app_version: String,
    created_at_unix: i64,
    has_database: bool,
}

/// Contenido ya validado de una copia de seguridad.
#[derive(Debug, Clone, PartialEq)]
pub struct BackupInfo {
    pub format_version: u32,
    /// Versión de la app que creó la copia.
    pub app_version: String,
    pub created_at_unix: i64,
    pub has_database: bool,
    /// Ajustes que trae la copia (para enseñarlos antes de restaurar).
    pub settings: AppSettings,
}

/// Restauración preparada, pendiente de aplicar al arrancar.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedRestore {
    pub pending_dir: PathBuf,
    /// Copia automática de lo que había antes, por si hay que volver.
    pub pre_restore_backup: PathBuf,
    pub info: BackupInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreMarker {
    format: String,
    format_version: u32,
    staged_at_unix: i64,
    has_database: bool,
    source_app_version: String,
}

/// Exporta ajustes y, si se pasa, la base del colector a un zip en
/// `dest`. `db_file` debe ser un archivo consistente: con la conexión
/// abierta, primero `Store::vacuum_into` a un temporal y luego esto.
/// Si `db_file` se pasa pero no existe, es error (no se exporta una
/// copia sin base creyendo que la lleva).
pub fn export_backup(
    settings: &AppSettings,
    db_file: Option<&Path>,
    dest: &Path,
    app_version: &str,
) -> CoreResult<()> {
    let database = match db_file {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|e| {
                CoreError::msg(format!(
                    "no se pudo leer la base del colector para la copia ({}): {e}",
                    path.display()
                ))
            })?;
            validate_sqlite_bytes(&bytes)?;
            Some(bytes)
        }
        None => None,
    };
    let manifest = BackupManifest {
        format: BACKUP_FORMAT.to_string(),
        format_version: BACKUP_FORMAT_VERSION,
        app_version: app_version.to_string(),
        created_at_unix: now_unix() as i64,
        has_database: database.is_some(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    let settings_json = serde_json::to_string_pretty(settings)?;
    let mut entries: Vec<(&str, &[u8])> = vec![
        (MANIFEST_ENTRY, manifest_json.as_bytes()),
        (SETTINGS_ENTRY, settings_json.as_bytes()),
    ];
    if let Some(bytes) = &database {
        entries.push((DATABASE_ENTRY, bytes.as_slice()));
    }
    write_zip(dest, &entries)
}

struct LoadedBackup {
    info: BackupInfo,
    settings_json: Vec<u8>,
    database: Option<Vec<u8>>,
}

/// Valida una copia sin tocar nada: formato y versión del
/// manifiesto, ajustes parseables y, si trae base, cabecera SQLite
/// más `PRAGMA quick_check`. Entradas extrañas se rechazan.
pub fn inspect_backup(path: &Path) -> CoreResult<BackupInfo> {
    Ok(load_backup(path)?.info)
}

fn load_backup(path: &Path) -> CoreResult<LoadedBackup> {
    let entries = read_zip(path)?;
    let mut manifest_json: Option<Vec<u8>> = None;
    let mut settings_json: Option<Vec<u8>> = None;
    let mut database: Option<Vec<u8>> = None;
    for (name, bytes) in entries {
        match name.as_str() {
            MANIFEST_ENTRY => manifest_json = Some(bytes),
            SETTINGS_ENTRY => settings_json = Some(bytes),
            DATABASE_ENTRY => database = Some(bytes),
            other => {
                return Err(CoreError::msg(format!(
                    "la copia trae una entrada inesperada: {other:?}"
                )))
            }
        }
    }
    let manifest_json = manifest_json
        .ok_or_else(|| CoreError::msg("la copia no trae manifest.json: no es una copia válida"))?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_json)
        .map_err(|e| CoreError::msg(format!("manifiesto de la copia no válido: {e}")))?;
    if manifest.format != BACKUP_FORMAT {
        return Err(CoreError::msg(format!(
            "formato de copia no reconocido: {:?}",
            manifest.format
        )));
    }
    if manifest.format_version != BACKUP_FORMAT_VERSION {
        return Err(CoreError::msg(format!(
            "versión de formato de copia no soportada: {} (esta app entiende la {BACKUP_FORMAT_VERSION})",
            manifest.format_version
        )));
    }
    if manifest.has_database != database.is_some() {
        return Err(CoreError::msg(
            "el manifiesto de la copia no cuadra con su contenido (base de datos)",
        ));
    }
    let settings_json = settings_json
        .ok_or_else(|| CoreError::msg("la copia no trae settings.json: no es una copia válida"))?;
    let settings_value: serde_json::Value = serde_json::from_slice(&settings_json)
        .map_err(|e| CoreError::msg(format!("settings.json de la copia no válido: {e}")))?;
    if !settings_value.is_object() {
        return Err(CoreError::msg(
            "settings.json de la copia no es un objeto de ajustes",
        ));
    }
    let settings: AppSettings = serde_json::from_value(settings_value)
        .map_err(|e| CoreError::msg(format!("settings.json de la copia no válido: {e}")))?;
    if let Some(bytes) = &database {
        validate_sqlite_bytes(bytes)?;
        quick_check_sqlite(bytes)?;
    }
    Ok(LoadedBackup {
        info: BackupInfo {
            format_version: manifest.format_version,
            app_version: manifest.app_version,
            created_at_unix: manifest.created_at_unix,
            has_database: manifest.has_database,
            settings,
        },
        settings_json,
        database,
    })
}

fn validate_sqlite_bytes(bytes: &[u8]) -> CoreResult<()> {
    if !bytes.starts_with(SQLITE_HEADER) {
        return Err(CoreError::msg(
            "la base del colector de la copia no es un archivo SQLite",
        ));
    }
    Ok(())
}

/// `PRAGMA quick_check` sobre una copia temporal en solo lectura.
fn quick_check_sqlite(bytes: &[u8]) -> CoreResult<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!(
        "rift-backup-check-{}-{unique}.db",
        std::process::id()
    ));
    let result = (|| -> CoreResult<()> {
        std::fs::write(&temp, bytes)?;
        let conn = rusqlite::Connection::open_with_flags(
            &temp,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| CoreError::msg(format!("base de la copia no se pudo abrir: {e}")))?;
        let verdict: String = conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(|e| CoreError::msg(format!("quick_check de la copia falló: {e}")))?;
        if verdict != "ok" {
            return Err(CoreError::msg(format!(
                "la base de la copia no pasa quick_check: {verdict}"
            )));
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&temp);
    let _ = std::fs::remove_file(temp.with_extension("db-wal"));
    let _ = std::fs::remove_file(temp.with_extension("db-shm"));
    result
}

/// Prepara una restauración sin tocar los archivos vivos: valida la
/// copia, guarda una copia previa automática de lo actual en
/// `config_dir/backups/pre-restore-<unix>.zip` y deja lo nuevo en
/// `config_dir/pending-restore/` con su marcador. Se aplica al
/// arrancar con [`apply_pending_restore`] (que es quien necesita
/// `data_dir`; aquí se acepta por simetría de la API).
///
/// `current_db_file` puede apuntar a un archivo aún inexistente
/// (colector nunca usado): entonces la copia previa va sin base.
pub fn stage_restore(
    backup_path: &Path,
    config_dir: &Path,
    _data_dir: &Path,
    current_settings: &AppSettings,
    current_db_file: Option<&Path>,
    app_version: &str,
) -> CoreResult<StagedRestore> {
    // Validar antes de tocar nada: una copia mala no deja ni copia
    // previa ni pending a medias.
    let loaded = load_backup(backup_path)?;

    let backups_dir = config_dir.join(PRE_RESTORE_BACKUPS_DIR);
    std::fs::create_dir_all(&backups_dir)?;
    let stamp = now_unix();
    let mut pre_restore_backup = backups_dir.join(format!("pre-restore-{stamp}.zip"));
    let mut suffix = 1;
    while pre_restore_backup.exists() {
        pre_restore_backup = backups_dir.join(format!("pre-restore-{stamp}-{suffix}.zip"));
        suffix += 1;
    }
    let current_db = current_db_file.filter(|path| path.is_file());
    export_backup(
        current_settings,
        current_db,
        &pre_restore_backup,
        app_version,
    )?;

    let pending_dir = config_dir.join(PENDING_RESTORE_DIR);
    let staging_dir = config_dir.join(format!(".{PENDING_RESTORE_DIR}.tmp-{}", std::process::id()));
    let staged = (|| -> CoreResult<()> {
        if staging_dir.exists() {
            std::fs::remove_dir_all(&staging_dir)?;
        }
        std::fs::create_dir_all(&staging_dir)?;
        std::fs::write(staging_dir.join(SETTINGS_ENTRY), &loaded.settings_json)?;
        if let Some(bytes) = &loaded.database {
            std::fs::write(staging_dir.join(DATABASE_ENTRY), bytes)?;
        }
        // El marcador va el último: sin marcador no hay nada que
        // aplicar, aunque el proceso muera a mitad de la preparación.
        let marker = RestoreMarker {
            format: BACKUP_FORMAT.to_string(),
            format_version: BACKUP_FORMAT_VERSION,
            staged_at_unix: now_unix() as i64,
            has_database: loaded.database.is_some(),
            source_app_version: loaded.info.app_version.clone(),
        };
        std::fs::write(
            staging_dir.join(MARKER_ENTRY),
            serde_json::to_string_pretty(&marker)?,
        )?;
        if pending_dir.exists() {
            std::fs::remove_dir_all(&pending_dir)?;
        }
        std::fs::rename(&staging_dir, &pending_dir)?;
        Ok(())
    })();
    if staged.is_err() {
        let _ = std::fs::remove_dir_all(&staging_dir);
    }
    staged?;

    Ok(StagedRestore {
        pending_dir,
        pre_restore_backup,
        info: loaded.info,
    })
}

/// Aplica la restauración preparada, si la hay: mueve
/// `pending-restore/settings.json` a `config_dir/settings.json` y,
/// solo si la copia traía base, `collector.db` a
/// `data_dir/collector.db` (sin base en la copia, la actual no se
/// toca). Borra el directorio pending y devuelve `true`. Sin
/// pending (o sin marcador: preparación interrumpida) devuelve
/// `false` sin tocar nada.
///
/// Debe llamarse al arrancar, antes de cargar ajustes y de abrir el
/// almacén del colector: sustituye archivos que nadie debe tener
/// abiertos. Al sustituir la base se retiran sus `-wal`/`-shm`
/// antiguos, que ya no corresponden al archivo nuevo.
pub fn apply_pending_restore(config_dir: &Path, data_dir: &Path) -> CoreResult<bool> {
    let pending_dir = config_dir.join(PENDING_RESTORE_DIR);
    let marker_path = pending_dir.join(MARKER_ENTRY);
    if !marker_path.is_file() {
        return Ok(false);
    }
    let marker: RestoreMarker = serde_json::from_slice(&std::fs::read(&marker_path)?)
        .map_err(|e| CoreError::msg(format!("marcador de restauración no válido: {e}")))?;
    if marker.format != BACKUP_FORMAT || marker.format_version != BACKUP_FORMAT_VERSION {
        return Err(CoreError::msg(
            "marcador de restauración de un formato no soportado",
        ));
    }
    let pending_settings = pending_dir.join(SETTINGS_ENTRY);
    if !pending_settings.is_file() {
        return Err(CoreError::msg(
            "restauración preparada sin settings.json: no se aplica nada",
        ));
    }
    let pending_db = pending_dir.join(DATABASE_ENTRY);
    if marker.has_database && !pending_db.is_file() {
        return Err(CoreError::msg(
            "restauración preparada sin collector.db: no se aplica nada",
        ));
    }

    std::fs::create_dir_all(config_dir)?;
    std::fs::create_dir_all(data_dir)?;
    // Copiar (no mover) y borrar pending solo al final: si el proceso
    // muere a mitad, al siguiente arranque se reaplica igual.
    copy_replace(&pending_settings, &config_dir.join(SETTINGS_ENTRY))?;
    if marker.has_database {
        let target_db = data_dir.join(DATABASE_ENTRY);
        copy_replace(&pending_db, &target_db)?;
        for sidecar in [
            "collector.db-wal",
            "collector.db-shm",
            "collector.db-journal",
        ] {
            let _ = std::fs::remove_file(data_dir.join(sidecar));
        }
    }
    std::fs::remove_dir_all(&pending_dir)?;
    Ok(true)
}

/// Copia `src` sobre `dst` pasando por un temporal en el mismo
/// directorio, para que `dst` nunca quede a medias.
fn copy_replace(src: &Path, dst: &Path) -> CoreResult<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let file_name = dst
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archivo".to_string());
    let temp = parent.join(format!(".{file_name}.restore-tmp-{}", std::process::id()));
    let result = (|| -> CoreResult<()> {
        std::fs::copy(src, &temp)?;
        std::fs::rename(&temp, dst)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;
    use crate::settings::PoolEntry;
    use crate::store::Store;
    use crate::zipfile::{read_zip, write_zip};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rift-backup-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings(platform: &str) -> AppSettings {
        AppSettings {
            platform_id: platform.into(),
            riot_id_name: "Jugador".into(),
            riot_id_tag: "EUW".into(),
            pool: vec![PoolEntry {
                champion_id: 19,
                champion_name: "Warwick".into(),
                role: Role::Jungle,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn full_round_trip_with_real_database() {
        let root = temp_dir("round-trip");
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        // Estado original con base real del colector.
        let db_path = data_dir.join("collector.db");
        {
            let store = Store::open(&db_path).unwrap();
            store.mark_skipped("EUW1_123", 420, Some("16.1"));
            // Copia consistente con la conexión abierta.
            let vacuumed = root.join("vacuum.db");
            store.vacuum_into(&vacuumed).unwrap();
            let backup_path = root.join("copia.zip");
            export_backup(&settings("euw1"), Some(&vacuumed), &backup_path, "0.13.0").unwrap();

            let info = inspect_backup(&backup_path).unwrap();
            assert_eq!(info.app_version, "0.13.0");
            assert_eq!(info.format_version, 1);
            assert!(info.has_database);
            assert_eq!(info.settings, settings("euw1"));

            // Sin secretos en el archivo, ni de casualidad.
            let raw = std::fs::read(&backup_path).unwrap();
            let text = String::from_utf8_lossy(&raw).to_ascii_lowercase();
            assert!(!text.contains("rgapi"), "la copia no debe llevar claves");
            assert!(!text.contains("password"), "la copia no debe llevar claves");
            let names: Vec<String> = read_zip(&backup_path)
                .unwrap()
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            assert_eq!(names, ["manifest.json", "settings.json", "collector.db"]);
        }

        // Estado actual distinto, que la restauración debe sustituir
        // dejando copia previa.
        let current_settings = settings("na1");
        current_settings
            .save(&config_dir.join("settings.json"))
            .unwrap();
        {
            let store = Store::open(&db_path).unwrap();
            store.mark_skipped("NA1_999", 420, Some("16.1"));
        }

        let backup_path = root.join("copia.zip");
        let staged = stage_restore(
            &backup_path,
            &config_dir,
            &data_dir,
            &current_settings,
            Some(&db_path),
            "0.13.0",
        )
        .unwrap();
        assert!(staged.pending_dir.join("marker.json").is_file());
        assert!(staged.pre_restore_backup.is_file());
        assert!(staged
            .pre_restore_backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("pre-restore-"));
        // La copia previa guarda lo de antes de restaurar.
        let pre = inspect_backup(&staged.pre_restore_backup).unwrap();
        assert_eq!(pre.settings.platform_id, "na1");
        assert!(pre.has_database);
        // Los archivos vivos aún no se han tocado.
        assert_eq!(
            AppSettings::load(&config_dir.join("settings.json")).platform_id,
            "na1"
        );

        assert!(apply_pending_restore(&config_dir, &data_dir).unwrap());
        assert!(!staged.pending_dir.exists());
        assert_eq!(
            AppSettings::load(&config_dir.join("settings.json")),
            settings("euw1")
        );
        let store = Store::open(&db_path).unwrap();
        assert!(store.is_seen("EUW1_123"), "datos restaurados");
        assert!(
            !store.is_seen("NA1_999"),
            "lo posterior a la copia ya no está"
        );
        drop(store);
        // Sin pending, aplicar de nuevo es un no-op.
        assert!(!apply_pending_restore(&config_dir, &data_dir).unwrap());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn restore_without_database_keeps_current_database() {
        let root = temp_dir("sin-db");
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let db_path = data_dir.join("collector.db");
        Store::open(&db_path)
            .unwrap()
            .mark_skipped("EUW1_1", 420, None);

        let backup_path = root.join("solo-ajustes.zip");
        export_backup(&settings("euw1"), None, &backup_path, "0.13.0").unwrap();
        let info = inspect_backup(&backup_path).unwrap();
        assert!(!info.has_database);

        stage_restore(
            &backup_path,
            &config_dir,
            &data_dir,
            &settings("na1"),
            Some(&db_path),
            "0.13.0",
        )
        .unwrap();
        assert!(apply_pending_restore(&config_dir, &data_dir).unwrap());
        assert_eq!(
            AppSettings::load(&config_dir.join("settings.json")).platform_id,
            "euw1"
        );
        // La base actual sigue intacta.
        assert!(Store::open(&db_path).unwrap().is_seen("EUW1_1"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_invalid_manifest_and_strange_entries() {
        let root = temp_dir("invalida");
        let settings_json = serde_json::to_string(&settings("euw1")).unwrap();

        // Formato ajeno.
        let path = root.join("ajena.zip");
        write_zip(
            &path,
            &[
                (
                    "manifest.json",
                    br#"{"format":"otra-cosa","format_version":1,"app_version":"1","created_at_unix":0,"has_database":false}"#.as_slice(),
                ),
                ("settings.json", settings_json.as_bytes()),
            ],
        )
        .unwrap();
        assert!(inspect_backup(&path).is_err());

        // Versión de formato futura.
        let path = root.join("futura.zip");
        write_zip(
            &path,
            &[
                (
                    "manifest.json",
                    br#"{"format":"rift-companion-backup","format_version":99,"app_version":"9","created_at_unix":0,"has_database":false}"#.as_slice(),
                ),
                ("settings.json", settings_json.as_bytes()),
            ],
        )
        .unwrap();
        let error = inspect_backup(&path).unwrap_err().to_string();
        assert!(error.contains("no soportada"), "{error}");

        // Entrada extraña (p. ej. un ejecutable colado).
        let path = root.join("extra.zip");
        let good = root.join("buena.zip");
        export_backup(&settings("euw1"), None, &good, "0.13.0").unwrap();
        let mut entries = read_zip(&good).unwrap();
        entries.push(("malware.exe".into(), b"MZ".to_vec()));
        let refs: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        write_zip(&path, &refs).unwrap();
        assert!(inspect_backup(&path).is_err());

        // Sin manifiesto.
        let path = root.join("sin-manifiesto.zip");
        write_zip(&path, &[("settings.json", settings_json.as_bytes())]).unwrap();
        assert!(inspect_backup(&path).is_err());

        // Base que no es SQLite.
        let path = root.join("db-mala.zip");
        write_zip(
            &path,
            &[
                (
                    "manifest.json",
                    br#"{"format":"rift-companion-backup","format_version":1,"app_version":"0.13.0","created_at_unix":0,"has_database":true}"#.as_slice(),
                ),
                ("settings.json", settings_json.as_bytes()),
                ("collector.db", b"esto no es sqlite".as_slice()),
            ],
        )
        .unwrap();
        assert!(inspect_backup(&path).is_err());

        // Exportar con base inexistente es error, no copia sin base.
        assert!(export_backup(
            &settings("euw1"),
            Some(&root.join("no-existe.db")),
            &root.join("x.zip"),
            "0.13.0"
        )
        .is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stage_rejects_bad_backup_without_touching_anything() {
        let root = temp_dir("stage-malo");
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&config_dir).unwrap();
        let bad = root.join("malo.zip");
        std::fs::write(&bad, b"no es un zip").unwrap();
        assert!(stage_restore(
            &bad,
            &config_dir,
            &data_dir,
            &settings("euw1"),
            None,
            "0.13.0"
        )
        .is_err());
        assert!(!config_dir.join(PENDING_RESTORE_DIR).exists());
        assert!(!config_dir.join(PRE_RESTORE_BACKUPS_DIR).exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
