//! Comprobación de actualizaciones contra las releases públicas de GitHub.
//!
//! Solo se consulta la última release y se avisa si es más nueva que la
//! versión en ejecución. Nunca se descarga ni se instala nada desde la
//! app: el enlace lleva a la página de la release y decide el usuario.

use crate::error::{CoreError, CoreResult};
use serde::Deserialize;
use std::cmp::Ordering;
use std::time::Duration;

/// API pública de la última release del repositorio.
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/fmanso/rift-companion/releases/latest";

/// Como mucho una comprobación automática cada 24 horas.
pub const UPDATE_CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;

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
    Ok(LatestRelease {
        name: release
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| release.tag_name.clone()),
        tag: release.tag_name,
        version,
        html_url: release.html_url,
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
}
