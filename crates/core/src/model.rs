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

    /// Rol desde el `teamPosition` de match-v5 (TOP/JUNGLE/MIDDLE/BOTTOM/UTILITY).
    pub fn from_team_position(value: &str) -> Self {
        Self::from_assigned_position(value)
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

/// Las dos únicas colas soportadas: la app es solo para Rankeds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RankedMode {
    #[default]
    SoloDuo,
    Flex,
}

impl RankedMode {
    pub fn from_queue_id(queue_id: i64) -> Option<Self> {
        match queue_id {
            420 => Some(Self::SoloDuo),
            440 => Some(Self::Flex),
            _ => None,
        }
    }

    pub fn queue_id(self) -> i64 {
        match self {
            Self::SoloDuo => 420,
            Self::Flex => 440,
        }
    }

    /// Valor `game_mode` que espera el MCP de OP.GG.
    pub fn opgg_game_mode(self) -> &'static str {
        match self {
            Self::SoloDuo => "ranked",
            Self::Flex => "flex",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::SoloDuo => "soloq",
            Self::Flex => "flex",
        }
    }

    pub fn label_es(self) -> &'static str {
        match self {
            Self::SoloDuo => "Ranked Solo/Dúo",
            Self::Flex => "Ranked Flex",
        }
    }
}

/// Cola detectada en el cliente, sea ranked o no.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueInfo {
    pub queue_id: Option<i64>,
    pub name: Option<String>,
}

impl QueueInfo {
    pub fn new(queue_id: Option<i64>, name: Option<String>) -> Self {
        Self { queue_id, name }
    }

    pub fn ranked_mode(&self) -> Option<RankedMode> {
        self.queue_id.and_then(RankedMode::from_queue_id)
    }

    pub fn is_ranked(&self) -> bool {
        self.ranked_mode().is_some()
    }

    /// Nombre para mostrar: el del cliente si viene, si no uno conocido.
    pub fn display_name(&self) -> String {
        if let Some(mode) = self.ranked_mode() {
            return mode.label_es().to_string();
        }
        if let Some(name) = &self.name {
            if !name.trim().is_empty() {
                return name.clone();
            }
        }
        match self.queue_id {
            Some(400) => "Normal (reclutamiento)".to_string(),
            Some(430) => "Normal (selección oculta)".to_string(),
            Some(450) => "ARAM".to_string(),
            Some(490) => "Partida rápida".to_string(),
            Some(700) => "Clash".to_string(),
            Some(830..=850) => "Contra bots".to_string(),
            Some(900) => "URF".to_string(),
            Some(1020) => "Uno para todos".to_string(),
            Some(1300) => "Nexus Blitz".to_string(),
            Some(1700) => "Arena".to_string(),
            Some(0) => "Personalizada".to_string(),
            Some(id) => format!("Cola {id}"),
            None => "Cola desconocida".to_string(),
        }
    }
}

/// Fases en las que hay una sala/partida en curso y manda la cola detectada.
/// Fuera de ellas (menús, sin cliente) la selección manual sigue usable.
pub fn phase_is_active(phase: &str) -> bool {
    matches!(
        phase,
        "Lobby"
            | "Matchmaking"
            | "ReadyCheck"
            | "ChampSelect"
            | "GameStart"
            | "InProgress"
            | "Reconnect"
    )
}

/// Decisión de la puerta "solo Rankeds" para una fase y cola dadas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RankedGate {
    /// Cola ranked confirmada: se puede pedir recomendación de este modo.
    Ranked(RankedMode),
    /// Sin partida activa: modo manual usable con el modo por defecto.
    Manual,
    /// Partida/sala activa no ranked (o cola no confirmable en selección):
    /// avisar, no pedir nada y desactivar Aplicar.
    Blocked(String),
}

pub fn ranked_gate(phase: &str, queue: Option<&QueueInfo>) -> RankedGate {
    if !phase_is_active(phase) {
        return RankedGate::Manual;
    }
    match queue {
        Some(queue) => match queue.ranked_mode() {
            Some(mode) => RankedGate::Ranked(mode),
            None => RankedGate::Blocked(format!(
                "Solo Rankeds: modo no soportado ({})",
                queue.display_name()
            )),
        },
        // En selección sin cola confirmada no se asume ranked.
        None if phase == "ChampSelect" => RankedGate::Blocked(
            "Solo Rankeds: no se pudo confirmar la cola de esta selección".to_string(),
        ),
        None => RankedGate::Manual,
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
    /// Agregados propios del colector local (API oficial de Riot).
    Local,
}

impl RecommendationSource {
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Opgg => "Datos: OP.GG",
            Self::Cache => "Datos: OP.GG (caché)",
            Self::StaleCache => "Datos: OP.GG (caché caducada)",
            Self::Preset => "Preset local",
            Self::Local => "Datos: local (tu colector)",
        }
    }

    pub fn is_local(self) -> bool {
        matches!(self, Self::Local)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CounterEntry {
    pub champion_id: i64,
    pub champion_name: String,
    pub play: u64,
    /// Winrate de nuestro campeón contra este rival (0..1).
    pub win_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynergyEntry {
    pub champion_id: i64,
    pub champion_name: String,
    pub position: Role,
    pub play: u64,
    pub win_rate: f64,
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
    /// Secuencia completa de subida de habilidades, nivel a nivel.
    #[serde(default)]
    pub skill_sequence: Vec<String>,
    #[serde(default)]
    pub mode: RankedMode,
    #[serde(default)]
    pub weak_counters: Vec<CounterEntry>,
    #[serde(default)]
    pub strong_counters: Vec<CounterEntry>,
    #[serde(default)]
    pub synergies: Vec<SynergyEntry>,
    /// URL de la página de OP.GG que trae la respuesta, si vino.
    #[serde(default)]
    pub opgg_url: Option<String>,
    /// Por qué manda esta fuente (regla de tamaño de muestra), si aplica.
    #[serde(default)]
    pub source_note: Option<String>,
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

/// Fase del draft dentro de la selección de campeón.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftPhase {
    Ban,
    Pick,
    /// Todo elegido: últimos segundos para runas/hechizos.
    Finalization,
    #[default]
    Unknown,
}

impl DraftPhase {
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Ban => "Fase de baneos",
            Self::Pick => "Fase de picks",
            Self::Finalization => "Draft cerrado",
            Self::Unknown => "En selección",
        }
    }
}

/// Un pick visible del draft con su posición asignada si el cliente la da.
/// En Solo/Dúo los aliados llegan anonimizados: aquí solo hay campeón y
/// rol, nunca identidad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPick {
    pub champion_id: i64,
    pub role: Role,
    #[serde(default)]
    pub is_local: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChampSelectState {
    pub phase: String,
    pub queue: Option<QueueInfo>,
    pub local_champion_id: Option<i64>,
    pub local_role: Role,
    /// Enemigo asignado a tu misma posición, si ya eligió.
    pub enemy_lane_champion_id: Option<i64>,
    pub enemy_champion_ids: Vec<i64>,
    pub ally_champion_ids: Vec<i64>,
    pub enemy_ban_ids: Vec<i64>,
    pub ally_ban_ids: Vec<i64>,
    /// Fase del draft (baneos/picks/cerrado) según timer y acciones.
    #[serde(default)]
    pub draft_phase: DraftPhase,
    /// Picks aliados visibles con posición (incluye el tuyo marcado).
    #[serde(default)]
    pub ally_picks: Vec<DraftPick>,
    /// Picks enemigos visibles con posición.
    #[serde(default)]
    pub enemy_picks: Vec<DraftPick>,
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

/// Parche "mayor.menor" desde una versión completa: la de Data Dragon
/// ("16.24.1") o el `gameVersion` de match-v5 ("16.24.613.1234").
pub fn patch_of_version(version: &str) -> Option<String> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some(format!("{major}.{minor}"))
}

/// Resumen de tu partida recién terminada (endpoint de fin de partida LCU).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PostGameSummary {
    pub champion_id: Option<i64>,
    pub champion_name: String,
    pub win: Option<bool>,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub minions: i64,
    pub neutral_minions: i64,
    pub damage_to_champions: i64,
    pub game_length_secs: Option<i64>,
    pub item_ids: Vec<i64>,
}

impl PostGameSummary {
    pub fn cs(&self) -> i64 {
        self.minions + self.neutral_minions
    }

    pub fn cs_per_min(&self) -> Option<f64> {
        let secs = self.game_length_secs.filter(|s| *s > 0)?;
        Some(self.cs() as f64 / (secs as f64 / 60.0))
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
