use crate::error::{CoreError, CoreResult};
use std::path::PathBuf;

/// Credenciales de la API local del cliente (LCU), leídas de su `lockfile`.
/// La contraseña solo se usa contra 127.0.0.1 y nunca se guarda en disco.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    pub process_name: String,
    pub pid: u32,
    pub port: u16,
    pub password: String,
    pub protocol: String,
}

impl Lockfile {
    pub fn parse(content: &str) -> CoreResult<Self> {
        let parts: Vec<&str> = content.trim().split(':').collect();
        if parts.len() != 5 {
            return Err(CoreError::InvalidLockfile(format!(
                "se esperaban 5 campos separados por ':', hay {}",
                parts.len()
            )));
        }
        let pid = parts[1]
            .parse::<u32>()
            .map_err(|_| CoreError::InvalidLockfile("pid no numérico".into()))?;
        let port = parts[2]
            .parse::<u16>()
            .map_err(|_| CoreError::InvalidLockfile("puerto no numérico".into()))?;
        if parts[3].is_empty() {
            return Err(CoreError::InvalidLockfile("contraseña vacía".into()));
        }
        Ok(Self {
            process_name: parts[0].to_string(),
            pid,
            port,
            password: parts[3].to_string(),
            protocol: parts[4].to_string(),
        })
    }

    pub fn base_url(&self) -> String {
        // Siempre loopback: el certificado autofirmado del cliente solo se
        // acepta para 127.0.0.1, nunca para un host remoto.
        format!("https://127.0.0.1:{}", self.port)
    }
}

/// Rutas habituales del lockfile en Windows.
pub fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(custom) = std::env::var("RIFT_COMPANION_LOCKFILE") {
        if !custom.trim().is_empty() {
            paths.push(PathBuf::from(custom));
        }
    }
    for drive in ["C:", "D:", "E:"] {
        paths.push(PathBuf::from(format!(
            "{drive}\\Riot Games\\League of Legends\\lockfile"
        )));
        paths.push(PathBuf::from(format!(
            "{drive}\\Program Files\\Riot Games\\League of Legends\\lockfile"
        )));
        paths.push(PathBuf::from(format!(
            "{drive}\\Program Files (x86)\\Riot Games\\League of Legends\\lockfile"
        )));
    }
    paths
}

pub fn discover() -> CoreResult<Lockfile> {
    for path in candidate_paths() {
        if let Ok(content) = std::fs::read_to_string(&path) {
            return Lockfile::parse(&content);
        }
    }
    Err(CoreError::LockfileNotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_lockfile() {
        let lf = Lockfile::parse("LeagueClient:12345:54321:secret-token:https\n").unwrap();
        assert_eq!(lf.process_name, "LeagueClient");
        assert_eq!(lf.pid, 12345);
        assert_eq!(lf.port, 54321);
        assert_eq!(lf.password, "secret-token");
        assert_eq!(lf.base_url(), "https://127.0.0.1:54321");
    }

    #[test]
    fn rejects_malformed_lockfile() {
        assert!(Lockfile::parse("LeagueClient:12345").is_err());
        assert!(Lockfile::parse("LeagueClient:x:54321:secret:https").is_err());
        assert!(Lockfile::parse("LeagueClient:1:99999:secret:https").is_err());
        assert!(Lockfile::parse("LeagueClient:1:54321::https").is_err());
    }
}
