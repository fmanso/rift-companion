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
    /// Competición profesional vía Leaguepedia (CC BY-SA).
    Pro,
    /// Opciones por hueco ordenadas por WPA vía Coachless.gg (v0.18),
    /// partidas Emerald+. Solo alimenta la variante Experimental.
    Coachless,
}

impl RecommendationSource {
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Opgg => "Datos: OP.GG",
            Self::Cache => "Datos: OP.GG (caché)",
            Self::StaleCache => "Datos: OP.GG (caché caducada)",
            Self::Preset => "Preset local",
            Self::Local => "Datos: local (tu colector)",
            Self::Pro => "Datos: Leaguepedia (CC BY-SA)",
            Self::Coachless => "Datos: Coachless.gg (WPA, Emerald+)",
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

/// Candidata off-meta (v0.16) que una fuente sostiene con datos:
/// una página de runas, un set de núcleo o un objeto poco jugados
/// pero con rendimiento. No es una build completa: es el cambio que
/// la fuente respalda; la variante «Experimental» lo aplica sobre la
/// principal etiquetando qué pieza viene de qué fuente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OffMetaCandidate {
    pub source: RecommendationSource,
    /// Qué es, en una frase corta («página de runas poco jugada»).
    pub detail: String,
    /// Cuota de uso 0..1 (pick_rate de OP.GG o cuota en tu bracket).
    pub pick_rate: Option<f64>,
    /// Cuota de la opción principal comparable, si la fuente la da.
    #[serde(default)]
    pub principal_pick_rate: Option<f64>,
    pub sample_size: u64,
    pub win_rate: f64,
    /// Página de runas alternativa completa (9 IDs), si el cambio es eso.
    #[serde(default)]
    pub primary_style_id: Option<i64>,
    #[serde(default)]
    pub sub_style_id: Option<i64>,
    #[serde(default)]
    pub rune_ids: Vec<i64>,
    /// Set de núcleo alternativo (1 ID = primer objeto alternativo).
    #[serde(default)]
    pub core_item_ids: Vec<i64>,
    /// Objeto final alternativo suelto (colector local).
    #[serde(default)]
    pub item_id: Option<i64>,
    /// Hueco de compra que ocupa la alternativa (v0.17): 4 = cuarto
    /// objeto, 5 = quinto, etc., cuando viene de las listas por hueco
    /// de OP.GG (`fourth_items`, `fifth_items`…). `None` = sin hueco
    /// concreto (runas, núcleo o colector local).
    #[serde(default)]
    pub slot: Option<u8>,
    /// Winrate ajustado de la opción principal comparable (la del
    /// mismo hueco), si la fuente lo da: la candidata debe igualarlo
    /// o superarlo, no solo el winrate global del campeón.
    #[serde(default)]
    pub principal_adjusted_win_rate: Option<f64>,
    /// WPA de la candidata (Coachless, v0.18), en puntos de
    /// probabilidad de victoria. Si viene, la cualificación usa WPA
    /// en vez de winrate ajustado: es la métrica de esa fuente.
    #[serde(default)]
    pub wpa: Option<f64>,
    /// WPA de la opción principal comparable en el mismo hueco.
    #[serde(default)]
    pub principal_wpa: Option<f64>,
    /// Objeto inicial alternativo (Coachless): sustituye el primero
    /// de la principal y conserva pociones/centinelas.
    #[serde(default)]
    pub starter_item_id: Option<i64>,
    /// Hechizos alternativos completos (Coachless), si el cambio es eso.
    #[serde(default)]
    pub spell_ids: Vec<i64>,
    /// Enlace a la página de la fuente para esta candidata, si existe.
    #[serde(default)]
    pub source_url: Option<String>,
}

impl OffMetaCandidate {
    /// Winrate ajustado (shrinkage, prior de 50), como el resto de
    /// comparaciones de variantes.
    pub fn adjusted_win_rate(&self) -> f64 {
        (self.win_rate * self.sample_size as f64 + 25.0) / (self.sample_size as f64 + 50.0)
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
    /// Núcleo SIN botas, en el orden de la fuente.
    pub core_item_ids: Vec<i64>,
    /// Botas tier 2 recomendadas, fuera del núcleo: su sitio en la
    /// secuencia de compra lo marca `purchase_order_ids`.
    #[serde(default)]
    pub boots_item_id: Option<i64>,
    /// Secuencia de compra del núcleo + botas en orden realista
    /// (primer objeto → botas → resto, o botas antes si la fuente
    /// local lo indica). Vacía en recomendaciones antiguas: se
    /// reconstruye al normalizar.
    #[serde(default)]
    pub purchase_order_ids: Vec<i64>,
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
    /// URL de la página del campeón en Coachless.gg (v0.18), cuando
    /// la variante Experimental viene de su WPA.
    #[serde(default)]
    pub coachless_url: Option<String>,
    /// Por qué manda esta fuente (regla de tamaño de muestra), si aplica.
    #[serde(default)]
    pub source_note: Option<String>,
    /// Título de la variante de build (v0.8) cuando no es la principal:
    /// «Contra este equipo» o «Mayor winrate». Viaja en el nombre de la
    /// página/item set aplicados. `None` = principal.
    #[serde(default)]
    pub variant_label: Option<String>,
    /// Candidatas off-meta que esta fuente trae (v0.16): alternativas
    /// poco jugadas con su muestra. Viajan con la recomendación y su
    /// caché; la cualificación final la decide `variants`.
    #[serde(default)]
    pub off_meta_candidates: Vec<OffMetaCandidate>,
    pub fetched_at_unix: u64,
}

/// IDs de botas tier 2 (y variantes) conocidas.
pub const BOOT_IDS: &[i64] = &[
    3005, 3006, 3008, 3009, 3010, 3013, 3020, 3047, 3111, 3117, 3158, 3168, 3170, 3171, 3172, 3173,
    3174, 3175, 3176,
];

pub fn is_boots(id: i64) -> bool {
    BOOT_IDS.contains(&id)
}

/// Bloque de compra para la UI y el item set del cliente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseBlock {
    pub title: &'static str,
    pub item_ids: Vec<i64>,
}

impl Recommendation {
    pub fn all_item_ids(&self) -> Vec<i64> {
        let mut ids = Vec::new();
        for id in self
            .starter_item_ids
            .iter()
            .chain(&self.purchase_sequence())
            .chain(&self.situational_item_ids)
        {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }

    /// Núcleo sin botas (deduplicado, orden de la fuente).
    pub fn core_without_boots(&self) -> Vec<i64> {
        let mut core = Vec::new();
        for id in &self.core_item_ids {
            if !is_boots(*id) && !core.contains(id) {
                core.push(*id);
            }
        }
        core
    }

    /// Botas recomendadas, vengan del campo propio o de una
    /// recomendación antigua que las traía dentro del núcleo.
    pub fn boots(&self) -> Option<i64> {
        self.boots_item_id
            .filter(|id| is_boots(*id))
            .or_else(|| self.core_item_ids.iter().copied().find(|id| is_boots(*id)))
            .or_else(|| {
                self.situational_item_ids
                    .iter()
                    .copied()
                    .find(|id| is_boots(*id))
            })
    }

    /// Secuencia de compra núcleo + botas en orden realista.
    ///
    /// Respeta `purchase_order_ids` si la fuente lo dio (colector local
    /// desde timelines), pero corrige el caso histórico de las botas al
    /// final: con núcleo presente, las botas van tras el primer objeto
    /// salvo que la secuencia las ponga antes a propósito.
    pub fn purchase_sequence(&self) -> Vec<i64> {
        let core = self.core_without_boots();
        let boots = self.boots();
        let mut sequence: Vec<i64> = Vec::new();
        for id in &self.purchase_order_ids {
            if (core.contains(id) || Some(*id) == boots) && !sequence.contains(id) {
                sequence.push(*id);
            }
        }
        for id in &core {
            if !sequence.contains(id) {
                sequence.push(*id);
            }
        }
        if let Some(boots) = boots {
            if !sequence.contains(&boots) {
                // Tras el primer objeto del núcleo (o al principio si no hay).
                let at = usize::min(1, sequence.len());
                sequence.insert(at, boots);
            } else if core.len() > 1 && sequence.last() == Some(&boots) {
                sequence.retain(|id| *id != boots);
                sequence.insert(1, boots);
            }
        }
        sequence
    }

    /// Deja la recomendación en la forma canónica: botas fuera del
    /// núcleo y secuencia de compra explícita. Idempotente; se aplica
    /// al construir desde cualquier fuente y al leer caché antigua.
    pub fn normalize_purchase_order(&mut self) {
        let boots = self.boots();
        self.core_item_ids = self.core_without_boots();
        self.boots_item_id = boots;
        if let Some(boots) = boots {
            self.situational_item_ids.retain(|id| *id != boots);
        }
        self.purchase_order_ids = self.purchase_sequence();
    }

    /// Bloques en orden de compra: Inicio → Primer objeto → Botas →
    /// Núcleo → Situacionales (opciones, no pasos). Si la fuente pone
    /// las botas antes del primer objeto, el bloque Botas va antes.
    pub fn purchase_blocks(&self) -> Vec<PurchaseBlock> {
        let mut blocks = Vec::new();
        if !self.starter_item_ids.is_empty() {
            blocks.push(PurchaseBlock {
                title: "Inicio",
                item_ids: self.starter_item_ids.clone(),
            });
        }
        let sequence = self.purchase_sequence();
        let boots = self.boots();
        let mut first: Vec<i64> = Vec::new();
        let mut rest: Vec<i64> = Vec::new();
        for id in &sequence {
            if Some(*id) == boots {
                continue;
            }
            if first.is_empty() {
                first.push(*id);
            } else {
                rest.push(*id);
            }
        }
        let boots_first =
            boots.is_some() && sequence.first() == boots.as_ref() && !first.is_empty();
        if boots_first {
            blocks.push(PurchaseBlock {
                title: "Botas",
                item_ids: vec![boots.unwrap()],
            });
        }
        if !first.is_empty() {
            blocks.push(PurchaseBlock {
                title: "Primer objeto",
                item_ids: first,
            });
        }
        if let Some(boots) = boots {
            if !boots_first {
                blocks.push(PurchaseBlock {
                    title: "Botas",
                    item_ids: vec![boots],
                });
            }
        }
        if !rest.is_empty() {
            blocks.push(PurchaseBlock {
                title: "Núcleo",
                item_ids: rest,
            });
        }
        let situational: Vec<i64> = self
            .situational_item_ids
            .iter()
            .copied()
            .filter(|id| Some(*id) != boots && !sequence.contains(id))
            .collect();
        if !situational.is_empty() {
            blocks.push(PurchaseBlock {
                title: "Situacionales",
                item_ids: situational,
            });
        }
        blocks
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

#[cfg(test)]
mod purchase_order_tests {
    use super::*;

    fn rec(core: Vec<i64>, boots: Option<i64>, sequence: Vec<i64>) -> Recommendation {
        Recommendation {
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
            source: RecommendationSource::Opgg,
            patch: None,
            win_rate: None,
            sample_size: None,
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            spell_ids: vec![4, 11],
            starter_item_ids: vec![1102],
            core_item_ids: core,
            boots_item_id: boots,
            purchase_order_ids: sequence,
            situational_item_ids: vec![3065],
            skill_order: vec!["W".into(), "Q".into(), "E".into()],
            skill_sequence: Vec::new(),
            mode: RankedMode::SoloDuo,
            weak_counters: Vec::new(),
            strong_counters: Vec::new(),
            synergies: Vec::new(),
            opgg_url: None,
            coachless_url: None,
            source_note: None,
            variant_label: None,
            off_meta_candidates: Vec::new(),
            fetched_at_unix: 0,
        }
    }

    #[test]
    fn boots_go_after_first_item_never_last_with_core() {
        // Forma OP.GG: núcleo en su orden y botas aparte.
        let mut r = rec(vec![6631, 3153, 6333], Some(3047), Vec::new());
        r.normalize_purchase_order();
        assert_eq!(r.core_item_ids, vec![6631, 3153, 6333]);
        assert_eq!(r.purchase_order_ids, vec![6631, 3047, 3153, 6333]);
        let titles: Vec<&str> = r.purchase_blocks().iter().map(|b| b.title).collect();
        assert_eq!(
            titles,
            vec![
                "Inicio",
                "Primer objeto",
                "Botas",
                "Núcleo",
                "Situacionales"
            ]
        );
    }

    #[test]
    fn legacy_boots_inside_core_are_extracted_and_reordered() {
        // Caché antigua: botas añadidas al final del núcleo.
        let mut r = rec(vec![6631, 3153, 6333, 3047], None, Vec::new());
        r.normalize_purchase_order();
        assert_eq!(r.boots_item_id, Some(3047));
        assert_eq!(r.purchase_order_ids, vec![6631, 3047, 3153, 6333]);
    }

    #[test]
    fn local_sequence_boots_first_is_respected() {
        // El colector observó botas antes del primer objeto: se respeta.
        let mut r = rec(vec![6631, 3153], Some(3047), vec![3047, 6631, 3153]);
        r.normalize_purchase_order();
        assert_eq!(r.purchase_order_ids, vec![3047, 6631, 3153]);
        let titles: Vec<&str> = r.purchase_blocks().iter().map(|b| b.title).collect();
        assert_eq!(
            titles,
            vec![
                "Inicio",
                "Botas",
                "Primer objeto",
                "Núcleo",
                "Situacionales"
            ]
        );
    }
}
