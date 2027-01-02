//! Ajustes persistentes de la app (JSON en el directorio de configuración).
//!
//! Aquí nunca va la clave de Riot: eso vive en el almacén de credenciales
//! del sistema (ver `secrets`). Aquí van plataforma, Riot ID manual, la
//! pool de campeones del colector y el bracket de reserva.

use crate::error::CoreResult;
use crate::model::Role;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Un campeón de tu pool para el colector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolEntry {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    /// Plataforma elegida a mano ("euw1"…). Si el cliente LCU anuncia su
    /// región, esa manda al probar conexión y se guarda aquí.
    #[serde(default = "default_platform")]
    pub platform_id: String,
    /// Riot ID manual de respaldo cuando no hay cliente abierto.
    #[serde(default)]
    pub riot_id_name: String,
    #[serde(default)]
    pub riot_id_tag: String,
    /// Pool del colector: campeones+rol que se muestrean a fondo.
    #[serde(default)]
    pub pool: Vec<PoolEntry>,
    /// Bracket de reserva del colector si no hay clave o estás sin rango.
    #[serde(default = "default_tier")]
    pub collector_tier: String,
    #[serde(default = "default_division")]
    pub collector_division: String,
    /// Cola que muestrea el colector: 420 Solo/Dúo o 440 Flex.
    #[serde(default = "default_queue")]
    pub collector_queue_id: i64,
    /// Aplicar automáticamente la recomendación principal en selección
    /// ranked. Desactivado por defecto; lo activa el usuario.
    #[serde(default)]
    pub auto_apply: bool,
    /// Recolectar automáticamente en segundo plano mientras la app está
    /// abierta (v0.10). Desactivado por defecto; lo activa el usuario.
    /// Nunca arranca sin clave, sin pool ni durante selección/partida.
    #[serde(default)]
    pub auto_collect: bool,
    /// Guardarraíl: avisar tras X derrotas seguidas. 0 = apagado.
    #[serde(default)]
    pub guardrail_loss_streak: u32,
    /// Guardarraíl: avisar tras Y partidas ranked hoy. 0 = apagado.
    #[serde(default)]
    pub guardrail_games_today: u32,
    /// Usuario de Fandom para Leaguepedia (la bot password va al
    /// almacén de credenciales, nunca aquí). Vacío = modo anónimo.
    #[serde(default)]
    pub fandom_username: String,
    /// Comprobar al arrancar si hay una release nueva en GitHub
    /// (v0.11). Activado por defecto; avisa y, si el usuario pulsa, descarga e instala verificando origen y digest.
    #[serde(default = "default_true")]
    pub check_updates: bool,
    /// Última comprobación de actualización (unix), para no repetirla
    /// más de una vez al día. 0 = nunca.
    #[serde(default)]
    pub last_update_check_unix: i64,
    /// Minimizar/cerrar oculta la ventana en la bandeja del sistema en
    /// vez de minimizarla o salir (v0.11). Desactivado por defecto;
    /// salir de verdad sigue en el menú de la bandeja.
    #[serde(default)]
    pub minimize_to_tray: bool,
    /// Atajo global Ctrl+Alt+R para mostrar/ocultar la ventana (v0.11,
    /// solo Windows). Activado por defecto.
    #[serde(default = "default_true")]
    pub global_hotkey: bool,
    /// Escala de letra de la interfaz en porcentaje (v0.13). Solo
    /// valen los valores de [`FONT_SCALE_PERCENTS`]; cualquier otro
    /// se normaliza a 100 al cargar (ver
    /// [`normalize_font_scale_percent`]).
    #[serde(default = "default_font_scale_percent")]
    pub font_scale_percent: u32,
    /// Parche cuyas notas de pool ya descartaste (v0.15): «16.24».
    /// Vacío = ninguna; al cambiar de parche vuelven a salir.
    #[serde(default)]
    pub dismissed_patch_notes: String,
    /// Usar Coachless.gg (WPA, Emerald+) como fuente de la variante
    /// Experimental (v0.18). Activado por defecto; desactivado, la
    /// app no le pide nada a Coachless.
    #[serde(default = "default_true")]
    pub use_coachless: bool,
}

/// Escalas de letra válidas, en porcentaje.
pub const FONT_SCALE_PERCENTS: [u32; 3] = [100, 110, 125];

/// Devuelve la escala si es una de las válidas; cualquier otro valor
/// (archivo editado a mano, versión futura…) cae a 100.
pub fn normalize_font_scale_percent(value: u32) -> u32 {
    if FONT_SCALE_PERCENTS.contains(&value) {
        value
    } else {
        100
    }
}

fn default_platform() -> String {
    "euw1".to_string()
}
fn default_tier() -> String {
    "GOLD".to_string()
}
fn default_division() -> String {
    "II".to_string()
}
fn default_queue() -> i64 {
    420
}
fn default_true() -> bool {
    true
}
fn default_font_scale_percent() -> u32 {
    100
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            platform_id: default_platform(),
            riot_id_name: String::new(),
            riot_id_tag: String::new(),
            pool: Vec::new(),
            collector_tier: default_tier(),
            collector_division: default_division(),
            collector_queue_id: default_queue(),
            auto_apply: false,
            auto_collect: false,
            guardrail_loss_streak: 0,
            guardrail_games_today: 0,
            fandom_username: String::new(),
            check_updates: true,
            last_update_check_unix: 0,
            minimize_to_tray: false,
            global_hotkey: true,
            font_scale_percent: default_font_scale_percent(),
            dismissed_patch_notes: String::new(),
            use_coachless: true,
        }
    }
}

impl AppSettings {
    pub fn load(path: &Path) -> Self {
        let mut settings: Self = std::fs::read_to_string(path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_default();
        settings.font_scale_percent = normalize_font_scale_percent(settings.font_scale_percent);
        settings
    }

    /// Escala de letra ya normalizada (100, 110 o 125), aunque el
    /// campo se haya tocado en memoria con otro valor.
    pub fn normalized_font_scale_percent(&self) -> u32 {
        normalize_font_scale_percent(self.font_scale_percent)
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn pool_champion_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.pool.iter().map(|entry| entry.champion_id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// Parsea la pool desde el texto editable de ajustes: una línea por
/// campeón, «Nombre Rol» (rol en español o inglés). Devuelve las entradas
/// y los errores por línea para mostrarlos tal cual.
pub fn parse_pool_text(
    text: &str,
    resolve: impl Fn(&str) -> Option<(i64, String)>,
) -> (Vec<PoolEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts: Vec<&str> = line.rsplitn(2, char::is_whitespace).collect();
        parts.reverse();
        if parts.len() < 2 {
            errors.push(format!(
                "línea {}: escribe «Campeón Rol», p. ej. «Warwick Jungla»",
                index + 1
            ));
            continue;
        }
        let (name, role_label) = (parts[0].trim(), parts[1].trim());
        let role = parse_role_label(role_label);
        if role == Role::Unknown {
            errors.push(format!(
                "línea {}: rol no reconocido «{role_label}» (Superior, Jungla, Central, Inferior, Apoyo)",
                index + 1
            ));
            continue;
        }
        match resolve(name) {
            Some((champion_id, champion_name)) => {
                let entry = PoolEntry {
                    champion_id,
                    champion_name,
                    role,
                };
                if !entries.contains(&entry) {
                    entries.push(entry);
                }
            }
            None => errors.push(format!(
                "línea {}: campeón no reconocido «{name}»",
                index + 1
            )),
        }
    }
    (entries, errors)
}

pub fn parse_role_label(label: &str) -> Role {
    let normalized = label.trim().to_ascii_lowercase();
    for role in Role::all_known() {
        if role.label_es().to_ascii_lowercase() == normalized || role.slug() == normalized {
            return role;
        }
    }
    Role::from_assigned_position(label)
}

pub fn pool_to_text(pool: &[PoolEntry]) -> String {
    pool.iter()
        .map(|entry| format!("{} {}", entry.champion_name, entry.role.label_es()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(name: &str) -> Option<(i64, String)> {
        match name.to_ascii_lowercase().as_str() {
            "warwick" => Some((19, "Warwick".into())),
            "ahri" => Some((103, "Ahri".into())),
            "kai'sa" | "kaisa" => Some((145, "Kai'Sa".into())),
            _ => None,
        }
    }

    #[test]
    fn parses_pool_text_with_spanish_and_english_roles() {
        let (entries, errors) = parse_pool_text(
            "Warwick Jungla\nAhri mid\nKai'Sa Inferior\n# comentario\n\nInventado Jungla\nWarwick Inventado\nSoloNombre",
            resolve,
        );
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].role, Role::Jungle);
        assert_eq!(entries[1].role, Role::Mid);
        assert_eq!(entries[2].champion_name, "Kai'Sa");
        assert_eq!(errors.len(), 3);
        assert_eq!(
            pool_to_text(&entries),
            "Warwick Jungla\nAhri Central\nKai'Sa Inferior"
        );
    }

    #[test]
    fn settings_round_trip_without_secrets() {
        let dir = std::env::temp_dir().join(format!("rift-settings-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let settings = AppSettings {
            platform_id: "euw1".into(),
            riot_id_name: "Jugador".into(),
            riot_id_tag: "EUW".into(),
            pool: vec![PoolEntry {
                champion_id: 19,
                champion_name: "Warwick".into(),
                role: Role::Jungle,
            }],
            ..Default::default()
        };
        settings.save(&path).unwrap();
        let loaded = AppSettings::load(&path);
        assert_eq!(loaded, settings);
        assert_eq!(loaded.pool_champion_ids(), vec![19]);
        // El archivo no contiene nada parecido a una clave.
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.to_ascii_lowercase().contains("api_key"));
        assert!(!content.contains("RGAPI"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_settings_file_gives_defaults() {
        let settings = AppSettings::load(Path::new("/no/existe/settings.json"));
        assert_eq!(settings.platform_id, "euw1");
        assert_eq!(settings.collector_queue_id, 420);
        assert!(settings.pool.is_empty());
        assert!(!settings.auto_collect);
        assert!(!settings.auto_apply);
        assert!(settings.check_updates);
        assert_eq!(settings.last_update_check_unix, 0);
        assert!(!settings.minimize_to_tray);
        assert!(settings.global_hotkey);
        assert!(settings.use_coachless);
        assert_eq!(settings.font_scale_percent, 100);
    }

    #[test]
    fn font_scale_persists_and_normalizes() {
        // Solo 100/110/125 son válidos; el resto cae a 100.
        assert_eq!(FONT_SCALE_PERCENTS, [100, 110, 125]);
        for valid in FONT_SCALE_PERCENTS {
            assert_eq!(normalize_font_scale_percent(valid), valid);
        }
        for invalid in [0, 90, 115, 150, u32::MAX] {
            assert_eq!(normalize_font_scale_percent(invalid), 100);
        }

        let dir = std::env::temp_dir().join(format!("rift-font-scale-test-{}", std::process::id()));
        let path = dir.join("settings.json");

        // Una escala válida se guarda y se recupera tal cual.
        let settings = AppSettings {
            font_scale_percent: 125,
            ..Default::default()
        };
        assert_eq!(settings.normalized_font_scale_percent(), 125);
        settings.save(&path).unwrap();
        assert_eq!(AppSettings::load(&path).font_scale_percent, 125);

        // Un valor fuera de la lista en el archivo se normaliza a 100
        // al cargar, sin tirar el resto de ajustes.
        std::fs::write(
            &path,
            r#"{"font_scale_percent": 150, "platform_id": "euw1"}"#,
        )
        .unwrap();
        let loaded = AppSettings::load(&path);
        assert_eq!(loaded.font_scale_percent, 100);
        assert_eq!(loaded.platform_id, "euw1");

        // Un archivo antiguo sin el campo usa el defecto, 100.
        std::fs::write(&path, r#"{"platform_id": "euw1"}"#).unwrap();
        assert_eq!(AppSettings::load(&path).font_scale_percent, 100);

        let _ = std::fs::remove_dir_all(dir);
    }
}
