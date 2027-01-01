use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

/// Registro de diagnóstico en un archivo local, con marcas de tiempo UTC.
/// Solo eventos de la app: cada evento pasa por
/// [`crate::diagnostics::sanitize`] antes de escribirse, así que ni
/// un error de red con la clave dentro deja secretos en disco.
#[derive(Debug)]
pub struct DiagLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DiagLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn log(&self, event: &str) {
        let line = format!(
            "{} {}\n",
            format_timestamp_utc(crate::model::now_unix()),
            crate::diagnostics::sanitize(event)
        );
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// Formatea segundos Unix como `YYYY-MM-DD HH:MM:SSZ` sin dependencias.
pub fn format_timestamp_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (hour, minute, second) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    // Algoritmo civil-from-days de Howard Hinnant.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps() {
        assert_eq!(format_timestamp_utc(0), "1970-01-01 00:00:00Z");
        // 2026-12-31 12:00:00 UTC
        assert_eq!(format_timestamp_utc(1_798_718_400), "2026-12-31 12:00:00Z");
    }

    #[test]
    fn appends_lines() {
        let dir = std::env::temp_dir().join(format!("rift-diag-test-{}", std::process::id()));
        let path = dir.join("rift-companion.log");
        let log = DiagLog::new(path.clone());
        log.log("arranque");
        log.log("cola detectada: Ranked Solo/Dúo (420)");
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 2);
        assert!(content.contains("arranque"));
        assert!(content.contains("420"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn log_sanitizes_secrets_before_writing() {
        let dir =
            std::env::temp_dir().join(format!("rift-diag-sanitize-test-{}", std::process::id()));
        let path = dir.join("rift-companion.log");
        let log = DiagLog::new(path.clone());
        log.log("fallo RGAPI-secreto-total con password=hunter2");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains("secreto-total"), "{content}");
        assert!(!content.contains("hunter2"), "{content}");
        assert!(content.contains("[redactado]"), "{content}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
