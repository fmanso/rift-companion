use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Top,
    Jungle,
    Mid,
    Adc,
    Support,
    #[default]
    Unknown,
}

impl Role {
    pub fn from_assigned_position(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "jungle" => Self::Jungle,
            "middle" | "mid" => Self::Mid,
            "bottom" | "bot" | "adc" => Self::Adc,
            "utility" | "support" => Self::Support,
            _ => Self::Unknown,
        }
    }

    pub fn label_es(self) -> &'static str {
        match self {
            Self::Top => "Superior",
            Self::Jungle => "Jungla",
            Self::Mid => "Central",
            Self::Adc => "Inferior",
            Self::Support => "Apoyo",
            Self::Unknown => "Sin rol",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Jungle => "jungle",
            Self::Mid => "mid",
            Self::Adc => "adc",
            Self::Support => "support",
            Self::Unknown => "unknown",
        }
    }

    /// Valores candidatos para el enum `position` de OP.GG, en orden de preferencia.
    pub fn opgg_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Top => &["top", "TOP"],
            Self::Jungle => &["jungle", "JUNGLE"],
            Self::Mid => &["mid", "middle", "MID", "MIDDLE"],
            Self::Adc => &["adc", "bottom", "bot", "ADC", "BOTTOM"],
            Self::Support => &["support", "utility", "SUPPORT", "UTILITY"],
            Self::Unknown => &["mid", "middle", "MID"],
        }
    }

    pub fn all_known() -> [Role; 5] {
        [Self::Top, Self::Jungle, Self::Mid, Self::Adc, Self::Support]
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label_es())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChampionRef {
    pub id: i64,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationSource {
    Opgg,
    Cache,
    StaleCache,
    Preset,
}

impl RecommendationSource {
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Opgg => "Datos: OP.GG",
            Self::Cache => "Datos: OP.GG (caché)",
            Self::StaleCache => "Datos: OP.GG (caché caducada)",
            Self::Preset => "Preset local",
        }
    }
}

/// Recomendación normalizada, independiente de la fuente que la produjo.
/// Es el contrato que permitirá añadir el colector con la API de Riot
/// sin tocar la interfaz ni la integración con el cliente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    pub source: RecommendationSource,
    pub patch: Option<String>,
    pub win_rate: Option<f64>,
    pub sample_size: Option<u64>,
    pub primary_style_id: i64,
    pub sub_style_id: i64,
    /// 9 IDs: 4 de la rama principal, 2 de la secundaria y 3 fragmentos.
    pub rune_ids: Vec<i64>,
    pub spell_ids: Vec<i64>,
    pub starter_item_ids: Vec<i64>,
    pub core_item_ids: Vec<i64>,
    pub situational_item_ids: Vec<i64>,
    pub skill_order: Vec<String>,
    pub fetched_at_unix: u64,
}

impl Recommendation {
    pub fn all_item_ids(&self) -> Vec<i64> {
        let mut ids = Vec::new();
        for id in self
            .starter_item_ids
            .iter()
            .chain(&self.core_item_ids)
            .chain(&self.situational_item_ids)
        {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChampSelectState {
    pub phase: String,
    pub local_champion_id: Option<i64>,
    pub local_role: Role,
    pub enemy_champion_ids: Vec<i64>,
    pub ally_champion_ids: Vec<i64>,
    pub enemy_ban_ids: Vec<i64>,
    pub ally_ban_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyPartResult {
    pub part: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub parts: Vec<ApplyPartResult>,
}

impl ApplyReport {
    pub fn push_ok(&mut self, part: &str, message: impl Into<String>) {
        self.parts.push(ApplyPartResult {
            part: part.to_string(),
            ok: true,
            message: message.into(),
        });
    }

    pub fn push_err(&mut self, part: &str, message: impl Into<String>) {
        self.parts.push(ApplyPartResult {
            part: part.to_string(),
            ok: false,
            message: message.into(),
        });
    }

    pub fn all_ok(&self) -> bool {
        !self.parts.is_empty() && self.parts.iter().all(|p| p.ok)
    }

    pub fn summary_es(&self) -> String {
        self.parts
            .iter()
            .map(|p| {
                let mark = if p.ok { "✓" } else { "✗" };
                format!("{mark} {}: {}", p.part, p.message)
            })
            .collect::<Vec<_>>()
            .join("  ·  ")
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normaliza un nombre para mapearlo a un ID: minúsculas y solo alfanuméricos.
pub fn normalize_name(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}
