//! Cliente de la API oficial de Riot con la clave personal del usuario.
//!
//! - La clave viaja solo en la cabecera `X-Riot-Token` hacia
//!   `*.api.riotgames.com`; nunca se escribe en disco ni en el log.
//! - Todas las peticiones pasan por el limitador de ritmo de clave
//!   personal (márgenes seguros: 18/s y 90/2 min).
//! - 429 se respeta esperando `Retry-After`; 401/403 se explican como
//!   clave inválida o caducada (las dev keys caducan a las 24 h).
//! - Sin clave no se construye cliente: `riot_client_if_configured`
//!   devuelve `None` y la app no intenta ninguna llamada.

use crate::error::{CoreError, CoreResult};
use crate::model::{patch_of_version, RankedMode, Role};
use crate::ratelimit::{now_ms, RateLimiter};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Plataforma (servidor) de League y su routing regional para
/// account-v1 / match-v5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Platform {
    pub id: &'static str,
    pub label_es: &'static str,
    pub routing: &'static str,
}

pub const PLATFORMS: &[Platform] = &[
    Platform {
        id: "euw1",
        label_es: "EUW (Europa occidental)",
        routing: "europe",
    },
    Platform {
        id: "eun1",
        label_es: "EUNE (Europa nórdica y oriental)",
        routing: "europe",
    },
    Platform {
        id: "na1",
        label_es: "NA (Norteamérica)",
        routing: "americas",
    },
    Platform {
        id: "br1",
        label_es: "BR (Brasil)",
        routing: "americas",
    },
    Platform {
        id: "la1",
        label_es: "LAN (Latinoamérica norte)",
        routing: "americas",
    },
    Platform {
        id: "la2",
        label_es: "LAS (Latinoamérica sur)",
        routing: "americas",
    },
    Platform {
        id: "kr",
        label_es: "KR (Corea)",
        routing: "asia",
    },
    Platform {
        id: "jp1",
        label_es: "JP (Japón)",
        routing: "asia",
    },
    Platform {
        id: "oc1",
        label_es: "OCE (Oceanía)",
        routing: "sea",
    },
    Platform {
        id: "ph2",
        label_es: "PH (Filipinas)",
        routing: "sea",
    },
    Platform {
        id: "sg2",
        label_es: "SG (Singapur)",
        routing: "sea",
    },
    Platform {
        id: "th2",
        label_es: "TH (Tailandia)",
        routing: "sea",
    },
    Platform {
        id: "tw2",
        label_es: "TW (Taiwán)",
        routing: "sea",
    },
    Platform {
        id: "vn2",
        label_es: "VN (Vietnam)",
        routing: "sea",
    },
    Platform {
        id: "tr1",
        label_es: "TR (Turquía)",
        routing: "europe",
    },
    Platform {
        id: "ru",
        label_es: "RU (Rusia)",
        routing: "europe",
    },
    Platform {
        id: "me1",
        label_es: "ME (Oriente Medio)",
        routing: "europe",
    },
];

impl Platform {
    pub fn from_id(id: &str) -> Option<Self> {
        let normalized = id.trim().to_ascii_lowercase();
        PLATFORMS.iter().find(|p| p.id == normalized).copied()
    }

    /// Plataforma desde la región que anuncia el cliente LCU
    /// (`/riotclient/region-locale` devuelve p. ej. "EUW").
    pub fn from_lcu_region(region: &str) -> Option<Self> {
        let id = match region.trim().to_ascii_uppercase().as_str() {
            "EUW" => "euw1",
            "EUNE" | "EUN" => "eun1",
            "NA" => "na1",
            "BR" => "br1",
            "LAN" | "LA1" => "la1",
            "LAS" | "LA2" => "la2",
            "KR" => "kr",
            "JP" => "jp1",
            "OCE" | "OC" => "oc1",
            "PH" => "ph2",
            "SG" => "sg2",
            "TH" => "th2",
            "TW" => "tw2",
            "VN" => "vn2",
            "TR" => "tr1",
            "RU" => "ru",
            "ME" => "me1",
            _ => return None,
        };
        Self::from_id(id)
    }

    pub fn platform_host(self) -> String {
        format!("https://{}.api.riotgames.com", self.id)
    }

    pub fn routing_host(self) -> String {
        format!("https://{}.api.riotgames.com", self.routing)
    }
}

impl Default for Platform {
    fn default() -> Self {
        PLATFORMS[0] // EUW
    }
}

/// Codifica un segmento de ruta (nombres con espacios, acentos, etc.).
fn encode_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct RiotAccount {
    pub puuid: String,
    pub game_name: String,
    pub tag_line: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summoner {
    pub id: String,
    pub account_id: String,
    pub puuid: String,
    pub profile_icon_id: i64,
    pub summoner_level: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LeagueEntry {
    pub queue_type: String,
    pub tier: String,
    pub rank: String,
    pub league_points: i64,
    pub wins: i64,
    pub losses: i64,
    pub puuid: Option<String>,
    pub summoner_id: Option<String>,
}

impl LeagueEntry {
    pub fn mode(&self) -> Option<RankedMode> {
        match self.queue_type.as_str() {
            "RANKED_SOLO_5x5" => Some(RankedMode::SoloDuo),
            "RANKED_FLEX_SR" => Some(RankedMode::Flex),
            _ => None,
        }
    }

    pub fn label_es(&self) -> String {
        let tier = tier_label_es(&self.tier);
        if is_apex_tier(&self.tier) {
            format!("{tier} · {} LP", self.league_points)
        } else {
            format!("{tier} {} · {} LP", self.rank, self.league_points)
        }
    }

    pub fn win_rate(&self) -> Option<f64> {
        let total = self.wins + self.losses;
        if total > 0 {
            Some(self.wins as f64 / total as f64)
        } else {
            None
        }
    }
}

pub fn tier_label_es(tier: &str) -> String {
    match tier.to_ascii_uppercase().as_str() {
        "IRON" => "Hierro".into(),
        "BRONZE" => "Bronce".into(),
        "SILVER" => "Plata".into(),
        "GOLD" => "Oro".into(),
        "PLATINUM" => "Platino".into(),
        "EMERALD" => "Esmeralda".into(),
        "DIAMOND" => "Diamante".into(),
        "MASTER" => "Maestro".into(),
        "GRANDMASTER" => "Gran Maestro".into(),
        "CHALLENGER" => "Challenger".into(),
        other => other.to_string(),
    }
}

pub fn is_apex_tier(tier: &str) -> bool {
    matches!(
        tier.to_ascii_uppercase().as_str(),
        "MASTER" | "GRANDMASTER" | "CHALLENGER"
    )
}

pub const TIERS: [&str; 10] = [
    "IRON",
    "BRONZE",
    "SILVER",
    "GOLD",
    "PLATINUM",
    "EMERALD",
    "DIAMOND",
    "MASTER",
    "GRANDMASTER",
    "CHALLENGER",
];
pub const DIVISIONS: [&str; 4] = ["I", "II", "III", "IV"];

#[derive(Debug, Clone, PartialEq)]
pub struct ChampionMastery {
    pub champion_id: i64,
    pub level: i64,
    pub points: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchParticipant {
    pub puuid: String,
    pub champion_id: i64,
    pub champion_name: String,
    pub team_id: i64,
    pub role: Role,
    pub win: bool,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub minions: i64,
    pub neutral_minions: i64,
    pub damage_to_champions: i64,
    pub spell_ids: [i64; 2],
    /// item0..item6 (0 = hueco vacío).
    pub item_ids: Vec<i64>,
    pub primary_style_id: i64,
    pub sub_style_id: i64,
    /// 9 IDs en el orden de una página LCU: 4+2 runas y 3 fragmentos
    /// (ofensivo, flexible, defensivo).
    pub rune_ids: Vec<i64>,
}

impl MatchParticipant {
    pub fn cs(&self) -> i64 {
        self.minions + self.neutral_minions
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchDetail {
    pub match_id: String,
    pub queue_id: i64,
    pub game_version: String,
    pub patch: Option<String>,
    pub game_duration_secs: i64,
    /// `gameCreation` de match-v5 (ms Unix). 0 si no vino.
    pub game_creation_ms: i64,
    /// `gameEndTimestamp` de match-v5 (ms Unix). 0 si no vino.
    pub game_end_timestamp_ms: i64,
    pub participants: Vec<MatchParticipant>,
}

impl MatchDetail {
    pub fn participant(&self, puuid: &str) -> Option<&MatchParticipant> {
        self.participants.iter().find(|p| p.puuid == puuid)
    }

    /// Fin de la partida en segundos Unix: el timestamp de fin si vino,
    /// si no creación + duración. 0 si no hay ninguna referencia.
    pub fn game_end_unix(&self) -> i64 {
        if self.game_end_timestamp_ms > 0 {
            self.game_end_timestamp_ms / 1000
        } else if self.game_creation_ms > 0 {
            self.game_creation_ms / 1000 + self.game_duration_secs.max(0)
        } else {
            0
        }
    }

    /// Rival de la misma línea (otro equipo, mismo rol), si existe.
    pub fn lane_opponent(&self, participant: &MatchParticipant) -> Option<&MatchParticipant> {
        if participant.role == Role::Unknown {
            return None;
        }
        self.participants
            .iter()
            .find(|p| p.team_id != participant.team_id && p.role == participant.role)
    }
}

/// Orden de habilidades y de compra de un participante, desde la timeline.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParticipantTimeline {
    pub puuid: String,
    pub skill_sequence: Vec<String>,
    pub purchase_order: Vec<i64>,
}

/// Foto de un participante en un frame de la timeline (cada minuto).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameParticipant {
    pub participant_id: i64,
    pub total_gold: i64,
    /// Súbditos de línea + jungla.
    pub cs: i64,
    pub xp: i64,
    pub level: i64,
}

/// Un frame de la timeline: timestamp y foto de los 10 participantes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelineFrame {
    pub timestamp_ms: i64,
    pub participants: Vec<FrameParticipant>,
}

impl TimelineFrame {
    pub fn participant(&self, participant_id: i64) -> Option<&FrameParticipant> {
        self.participants
            .iter()
            .find(|p| p.participant_id == participant_id)
    }
}

/// Evento relevante de la timeline para el análisis postpartida:
/// asesinatos entre campeones y objetivos. El resto de eventos
/// (compras, habilidades) ya se resume en `ParticipantTimeline`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelineEvent {
    pub timestamp_ms: i64,
    /// CHAMPION_KILL, ELITE_MONSTER_KILL o BUILDING_KILL.
    pub kind: String,
    pub killer_id: i64,
    pub victim_id: i64,
    pub assisting_ids: Vec<i64>,
    /// Equipo que se llevó el objetivo (killerTeamId), si vino.
    pub killer_team_id: i64,
    /// DRAGON, BARON_NASHOR, RIFTHERALD, HORDE, ATAKHAN…
    pub monster_type: String,
    /// FIRE_DRAGON, EARTH_DRAGON… cuando aplica.
    pub monster_sub_type: String,
    /// TOWER_BUILDING o INHIBITOR_BUILDING.
    pub building_type: String,
    /// teamId del evento: en BUILDING_KILL es el equipo dueño del
    /// edificio destruido, no el que lo tiró.
    pub team_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchTimeline {
    pub participants: Vec<ParticipantTimeline>,
    /// participantId (1..10) -> puuid, tal como lo declara la timeline.
    pub puuid_by_participant_id: Vec<(i64, String)>,
    pub frames: Vec<TimelineFrame>,
    pub events: Vec<TimelineEvent>,
}

impl MatchTimeline {
    pub fn for_puuid(&self, puuid: &str) -> Option<&ParticipantTimeline> {
        self.participants.iter().find(|p| p.puuid == puuid)
    }

    pub fn participant_id_of(&self, puuid: &str) -> Option<i64> {
        self.puuid_by_participant_id
            .iter()
            .find(|(_, p)| p == puuid)
            .map(|(id, _)| *id)
    }

    pub fn puuid_of(&self, participant_id: i64) -> Option<&str> {
        self.puuid_by_participant_id
            .iter()
            .find(|(id, _)| *id == participant_id)
            .map(|(_, puuid)| puuid.as_str())
    }

    /// Frame más cercano a un minuto dado sin pasarse (o el primero si
    /// todos son posteriores). `None` si la timeline no trae frames.
    pub fn frame_at_minute(&self, minute: i64) -> Option<&TimelineFrame> {
        let target_ms = minute.max(0) * 60_000;
        self.frames
            .iter()
            .rfind(|frame| frame.timestamp_ms <= target_ms)
            .or_else(|| self.frames.first())
    }
}

/// Estadísticas personales con un campeón en un modo, de tus partidas
/// recientes ya descargadas. Función pura: sin red.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalChampionStats {
    pub games: u64,
    pub wins: u64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub cs: i64,
    pub duration_secs: i64,
}

impl PersonalChampionStats {
    pub fn win_rate(&self) -> Option<f64> {
        if self.games > 0 {
            Some(self.wins as f64 / self.games as f64)
        } else {
            None
        }
    }

    pub fn kda(&self) -> Option<f64> {
        if self.games > 0 {
            Some((self.kills + self.assists) as f64 / self.deaths.max(1) as f64)
        } else {
            None
        }
    }

    pub fn cs_per_min(&self) -> Option<f64> {
        if self.duration_secs > 0 {
            Some(self.cs as f64 / (self.duration_secs as f64 / 60.0))
        } else {
            None
        }
    }
}

pub fn personal_champion_stats(
    matches: &[MatchDetail],
    puuid: &str,
    champion_id: i64,
    mode: RankedMode,
) -> PersonalChampionStats {
    let mut stats = PersonalChampionStats::default();
    for detail in matches {
        if detail.queue_id != mode.queue_id() {
            continue;
        }
        let Some(me) = detail.participant(puuid) else {
            continue;
        };
        if me.champion_id != champion_id {
            continue;
        }
        stats.games += 1;
        if me.win {
            stats.wins += 1;
        }
        stats.kills += me.kills;
        stats.deaths += me.deaths;
        stats.assists += me.assists;
        stats.cs += me.cs();
        stats.duration_secs += detail.game_duration_secs;
    }
    stats
}

/// Error de la API de Riot con mensaje claro para el usuario.
#[derive(Debug, Clone, PartialEq)]
pub enum RiotError {
    /// 401/403: clave inválida, caducada o sin permiso para el endpoint.
    InvalidKey(u16),
    /// 404: cuenta/partida no encontrada.
    NotFound(String),
    /// 429 tras agotar las esperas permitidas.
    RateLimited {
        retry_after_secs: u64,
    },
    Http {
        status: u16,
        body: String,
    },
    Network(String),
}

impl std::fmt::Display for RiotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey(status) => write!(
                f,
                "clave de Riot rechazada (HTTP {status}): puede ser inválida o haber \
                 caducado — las claves de desarrollo caducan a las 24 horas; genera \
                 una nueva en developer.riotgames.com o registra una clave personal"
            ),
            Self::NotFound(what) => write!(f, "no encontrado en la API de Riot: {what}"),
            Self::RateLimited { retry_after_secs } => write!(
                f,
                "límite de ritmo de la API de Riot alcanzado; reintenta en {retry_after_secs} s"
            ),
            Self::Http { status, body } => {
                write!(
                    f,
                    "API de Riot: HTTP {status} {}",
                    body.chars().take(200).collect::<String>()
                )
            }
            Self::Network(message) => write!(f, "error de red con la API de Riot: {message}"),
        }
    }
}

impl std::error::Error for RiotError {}

impl From<RiotError> for CoreError {
    fn from(error: RiotError) -> Self {
        CoreError::msg(error.to_string())
    }
}

pub type RiotResult<T> = Result<T, RiotError>;

/// Cliente de la API de Riot. Clonable barato: comparte limitador.
#[derive(Clone)]
pub struct RiotClient {
    http: reqwest::Client,
    api_key: Arc<String>,
    platform: Platform,
    limiter: Arc<Mutex<RateLimiter>>,
    /// Veces que se espera un 429 antes de rendirse.
    max_rate_limit_waits: u32,
}

impl RiotClient {
    pub fn new(api_key: &str, platform: Platform) -> CoreResult<Self> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(CoreError::msg("clave de Riot vacía"));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(0)
            .build()?;
        Ok(Self {
            http,
            api_key: Arc::new(key.to_string()),
            platform,
            limiter: Arc::new(Mutex::new(RateLimiter::personal_key())),
            max_rate_limit_waits: 5,
        })
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    pub fn requests_made(&self) -> u64 {
        self.limiter.lock().map(|l| l.total_reserved).unwrap_or(0)
    }

    async fn acquire(&self) {
        let wait_ms = {
            let mut limiter = self.limiter.lock().unwrap_or_else(|e| e.into_inner());
            limiter.reserve(now_ms())
        };
        if wait_ms > 0 {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        }
    }

    async fn get_json(&self, url: &str, not_found_what: &str) -> RiotResult<Value> {
        let mut waits = 0;
        loop {
            self.acquire().await;
            let response = self
                .http
                .get(url)
                .header("X-Riot-Token", self.api_key.as_str())
                .send()
                .await
                .map_err(|e| RiotError::Network(e.to_string()))?;
            let status = response.status().as_u16();
            match status {
                200..=299 => {
                    let text = response
                        .text()
                        .await
                        .map_err(|e| RiotError::Network(e.to_string()))?;
                    return serde_json::from_str(&text).map_err(|e| {
                        RiotError::Network(format!("respuesta no válida de Riot: {e}"))
                    });
                }
                401 | 403 => return Err(RiotError::InvalidKey(status)),
                404 => return Err(RiotError::NotFound(not_found_what.to_string())),
                429 => {
                    let retry_after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(10);
                    if waits >= self.max_rate_limit_waits {
                        return Err(RiotError::RateLimited {
                            retry_after_secs: retry_after,
                        });
                    }
                    waits += 1;
                    tokio::time::sleep(Duration::from_secs(retry_after.min(180))).await;
                }
                500..=599 if waits < 2 => {
                    waits += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                _ => {
                    let body = response.text().await.unwrap_or_default();
                    return Err(RiotError::Http { status, body });
                }
            }
        }
    }

    pub async fn account_by_riot_id(
        &self,
        game_name: &str,
        tag_line: &str,
    ) -> RiotResult<RiotAccount> {
        let url = format!(
            "{}/riot/account/v1/accounts/by-riot-id/{}/{}",
            self.platform.routing_host(),
            encode_segment(game_name.trim()),
            encode_segment(tag_line.trim().trim_start_matches('#'))
        );
        let value = self
            .get_json(&url, &format!("cuenta {game_name}#{tag_line}"))
            .await?;
        parse_account(&value).ok_or_else(|| RiotError::Network("cuenta sin puuid".into()))
    }

    pub async fn summoner_by_puuid(&self, puuid: &str) -> RiotResult<Summoner> {
        let url = format!(
            "{}/lol/summoner/v4/summoners/by-puuid/{}",
            self.platform.platform_host(),
            encode_segment(puuid)
        );
        let value = self.get_json(&url, "invocador").await?;
        parse_summoner(&value).ok_or_else(|| RiotError::Network("invocador incompleto".into()))
    }

    pub async fn league_entries_by_puuid(&self, puuid: &str) -> RiotResult<Vec<LeagueEntry>> {
        let url = format!(
            "{}/lol/league/v4/entries/by-puuid/{}",
            self.platform.platform_host(),
            encode_segment(puuid)
        );
        let value = self.get_json(&url, "entradas de liga").await?;
        Ok(parse_league_entries(&value))
    }

    pub async fn champion_masteries(&self, puuid: &str) -> RiotResult<Vec<ChampionMastery>> {
        let url = format!(
            "{}/lol/champion-mastery/v4/champion-masteries/by-puuid/{}",
            self.platform.platform_host(),
            encode_segment(puuid)
        );
        let value = self.get_json(&url, "maestrías").await?;
        Ok(parse_masteries(&value))
    }

    pub async fn match_ids(
        &self,
        puuid: &str,
        mode: RankedMode,
        start: u32,
        count: u32,
    ) -> RiotResult<Vec<String>> {
        let url = format!(
            "{}/lol/match/v5/matches/by-puuid/{}/ids?queue={}&start={start}&count={count}",
            self.platform.routing_host(),
            encode_segment(puuid),
            mode.queue_id()
        );
        let value = self.get_json(&url, "historial de partidas").await?;
        Ok(value
            .as_array()
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn match_detail(&self, match_id: &str) -> RiotResult<MatchDetail> {
        let url = format!(
            "{}/lol/match/v5/matches/{}",
            self.platform.routing_host(),
            encode_segment(match_id)
        );
        let value = self.get_json(&url, &format!("partida {match_id}")).await?;
        parse_match_detail(&value)
            .ok_or_else(|| RiotError::Network(format!("partida {match_id} incompleta")))
    }

    pub async fn match_timeline(&self, match_id: &str) -> RiotResult<MatchTimeline> {
        let url = format!(
            "{}/lol/match/v5/matches/{}/timeline",
            self.platform.routing_host(),
            encode_segment(match_id)
        );
        let value = self
            .get_json(&url, &format!("timeline de {match_id}"))
            .await?;
        Ok(parse_match_timeline(&value))
    }

    /// PUUIDs semilla de una página de la escalera (tier/división/cola).
    pub async fn seed_puuids(
        &self,
        mode: RankedMode,
        tier: &str,
        division: &str,
        page: u32,
    ) -> RiotResult<Vec<String>> {
        let queue = match mode {
            RankedMode::SoloDuo => "RANKED_SOLO_5x5",
            RankedMode::Flex => "RANKED_FLEX_SR",
        };
        let url = format!(
            "{}/lol/league/v4/entries/{queue}/{tier}/{division}?page={page}",
            self.platform.platform_host()
        );
        let value = self.get_json(&url, "escalera de liga").await?;
        let entries = parse_league_entries(&value);
        let mut puuids = Vec::new();
        for entry in entries {
            if let Some(puuid) = entry.puuid {
                puuids.push(puuid);
            } else if let Some(summoner_id) = entry.summoner_id {
                // Respuestas antiguas sin puuid: se resuelve por summoner-v4.
                let url = format!(
                    "{}/lol/summoner/v4/summoners/{}",
                    self.platform.platform_host(),
                    encode_segment(&summoner_id)
                );
                if let Ok(value) = self.get_json(&url, "invocador semilla").await {
                    if let Some(summoner) = parse_summoner(&value) {
                        puuids.push(summoner.puuid);
                    }
                }
            }
        }
        Ok(puuids)
    }
}

/// Sin clave configurada no hay cliente y no se intenta ninguna llamada.
pub fn riot_client_if_configured(api_key: Option<&str>, platform: Platform) -> Option<RiotClient> {
    let key = api_key?.trim();
    if key.is_empty() {
        return None;
    }
    RiotClient::new(key, platform).ok()
}

// ---- Parsers puros (testeables con fixtures) ----

pub fn parse_account(value: &Value) -> Option<RiotAccount> {
    Some(RiotAccount {
        puuid: value.get("puuid")?.as_str()?.to_string(),
        game_name: value
            .get("gameName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        tag_line: value
            .get("tagLine")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

pub fn parse_summoner(value: &Value) -> Option<Summoner> {
    Some(Summoner {
        id: value.get("id")?.as_str()?.to_string(),
        account_id: value
            .get("accountId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        puuid: value.get("puuid")?.as_str()?.to_string(),
        profile_icon_id: value
            .get("profileIconId")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        summoner_level: value
            .get("summonerLevel")
            .and_then(Value::as_i64)
            .unwrap_or(0),
    })
}

pub fn parse_league_entries(value: &Value) -> Vec<LeagueEntry> {
    let Some(entries) = value.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            Some(LeagueEntry {
                queue_type: entry.get("queueType")?.as_str()?.to_string(),
                tier: entry
                    .get("tier")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                rank: entry
                    .get("rank")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                league_points: entry
                    .get("leaguePoints")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                wins: entry.get("wins").and_then(Value::as_i64).unwrap_or(0),
                losses: entry.get("losses").and_then(Value::as_i64).unwrap_or(0),
                puuid: entry
                    .get("puuid")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                summoner_id: entry
                    .get("summonerId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

pub fn parse_masteries(value: &Value) -> Vec<ChampionMastery> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    let mut masteries: Vec<ChampionMastery> = list
        .iter()
        .filter_map(|m| {
            Some(ChampionMastery {
                champion_id: m.get("championId")?.as_i64()?,
                level: m.get("championLevel").and_then(Value::as_i64).unwrap_or(0),
                points: m.get("championPoints").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect();
    masteries.sort_by_key(|m| std::cmp::Reverse(m.points));
    masteries
}

fn parse_participant(value: &Value) -> Option<MatchParticipant> {
    let perks = value.get("perks");
    let styles = perks
        .and_then(|p| p.get("styles"))
        .and_then(Value::as_array);
    let style_at = |index: usize| styles.and_then(|s| s.get(index));
    let selections = |index: usize| -> Vec<i64> {
        style_at(index)
            .and_then(|s| s.get("selections"))
            .and_then(Value::as_array)
            .map(|sel| {
                sel.iter()
                    .filter_map(|s| s.get("perk").and_then(Value::as_i64))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut rune_ids = selections(0);
    rune_ids.extend(selections(1));
    if let Some(stat) = perks.and_then(|p| p.get("statPerks")) {
        // Orden de página LCU: ofensivo, flexible, defensivo.
        for field in ["offense", "flex", "defense"] {
            if let Some(id) = stat.get(field).and_then(Value::as_i64) {
                rune_ids.push(id);
            }
        }
    }
    Some(MatchParticipant {
        puuid: value.get("puuid")?.as_str()?.to_string(),
        champion_id: value.get("championId")?.as_i64()?,
        champion_name: value
            .get("championName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        team_id: value.get("teamId").and_then(Value::as_i64).unwrap_or(0),
        role: Role::from_team_position(
            value
                .get("teamPosition")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        win: value.get("win").and_then(Value::as_bool).unwrap_or(false),
        kills: value.get("kills").and_then(Value::as_i64).unwrap_or(0),
        deaths: value.get("deaths").and_then(Value::as_i64).unwrap_or(0),
        assists: value.get("assists").and_then(Value::as_i64).unwrap_or(0),
        minions: value
            .get("totalMinionsKilled")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        neutral_minions: value
            .get("neutralMinionsKilled")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        damage_to_champions: value
            .get("totalDamageDealtToChampions")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        spell_ids: [
            value
                .get("summoner1Id")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            value
                .get("summoner2Id")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        ],
        item_ids: (0..=6)
            .map(|i| {
                value
                    .get(format!("item{i}"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
            })
            .collect(),
        primary_style_id: style_at(0)
            .and_then(|s| s.get("style"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        sub_style_id: style_at(1)
            .and_then(|s| s.get("style"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        rune_ids,
    })
}

pub fn parse_match_detail(value: &Value) -> Option<MatchDetail> {
    let metadata = value.get("metadata")?;
    let info = value.get("info")?;
    let game_version = info
        .get("gameVersion")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let participants = info
        .get("participants")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_participant).collect())
        .unwrap_or_default();
    Some(MatchDetail {
        match_id: metadata.get("matchId")?.as_str()?.to_string(),
        queue_id: info.get("queueId").and_then(Value::as_i64).unwrap_or(0),
        patch: patch_of_version(&game_version),
        game_version,
        game_duration_secs: info
            .get("gameDuration")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        game_creation_ms: info
            .get("gameCreation")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        game_end_timestamp_ms: info
            .get("gameEndTimestamp")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        participants,
    })
}

pub fn parse_match_timeline(value: &Value) -> MatchTimeline {
    let info = value.get("info");
    // participantId (1..10) -> puuid
    let mut puuid_by_id: std::collections::HashMap<i64, String> = Default::default();
    if let Some(list) = info
        .and_then(|i| i.get("participants"))
        .and_then(Value::as_array)
    {
        for participant in list {
            if let (Some(id), Some(puuid)) = (
                participant.get("participantId").and_then(Value::as_i64),
                participant.get("puuid").and_then(Value::as_str),
            ) {
                puuid_by_id.insert(id, puuid.to_string());
            }
        }
    }
    let mut by_puuid: std::collections::HashMap<String, ParticipantTimeline> = Default::default();
    let mut frames_out: Vec<TimelineFrame> = Vec::new();
    let mut events_out: Vec<TimelineEvent> = Vec::new();
    if let Some(frames) = info.and_then(|i| i.get("frames")).and_then(Value::as_array) {
        for frame in frames {
            // Foto por minuto de los 10 participantes.
            if let Some(participant_frames) =
                frame.get("participantFrames").and_then(Value::as_object)
            {
                let mut participants: Vec<FrameParticipant> = participant_frames
                    .values()
                    .filter_map(|value| {
                        Some(FrameParticipant {
                            participant_id: value.get("participantId")?.as_i64()?,
                            total_gold: value.get("totalGold").and_then(Value::as_i64).unwrap_or(0),
                            cs: value
                                .get("minionsKilled")
                                .and_then(Value::as_i64)
                                .unwrap_or(0)
                                + value
                                    .get("jungleMinionsKilled")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0),
                            xp: value.get("xp").and_then(Value::as_i64).unwrap_or(0),
                            level: value.get("level").and_then(Value::as_i64).unwrap_or(0),
                        })
                    })
                    .collect();
                participants.sort_by_key(|p| p.participant_id);
                if !participants.is_empty() {
                    frames_out.push(TimelineFrame {
                        timestamp_ms: frame.get("timestamp").and_then(Value::as_i64).unwrap_or(0),
                        participants,
                    });
                }
            }
            let Some(events) = frame.get("events").and_then(Value::as_array) else {
                continue;
            };
            for event in events {
                // Eventos para el análisis postpartida.
                if let Some(kind @ ("CHAMPION_KILL" | "ELITE_MONSTER_KILL" | "BUILDING_KILL")) =
                    event.get("type").and_then(Value::as_str)
                {
                    events_out.push(TimelineEvent {
                        timestamp_ms: event.get("timestamp").and_then(Value::as_i64).unwrap_or(0),
                        kind: kind.to_string(),
                        killer_id: event.get("killerId").and_then(Value::as_i64).unwrap_or(0),
                        victim_id: event.get("victimId").and_then(Value::as_i64).unwrap_or(0),
                        assisting_ids: event
                            .get("assistingParticipantIds")
                            .and_then(Value::as_array)
                            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
                            .unwrap_or_default(),
                        killer_team_id: event
                            .get("killerTeamId")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        monster_type: event
                            .get("monsterType")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        monster_sub_type: event
                            .get("monsterSubType")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        building_type: event
                            .get("buildingType")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        team_id: event.get("teamId").and_then(Value::as_i64).unwrap_or(0),
                    });
                }
                let Some(participant_id) = event.get("participantId").and_then(Value::as_i64)
                else {
                    continue;
                };
                let Some(puuid) = puuid_by_id.get(&participant_id) else {
                    continue;
                };
                match event.get("type").and_then(Value::as_str) {
                    Some("SKILL_LEVEL_UP") => {
                        if let Some(slot) = event.get("skillSlot").and_then(Value::as_i64) {
                            let letter = match slot {
                                1 => "Q",
                                2 => "W",
                                3 => "E",
                                4 => "R",
                                _ => continue,
                            };
                            by_puuid
                                .entry(puuid.clone())
                                .or_insert_with(|| ParticipantTimeline {
                                    puuid: puuid.clone(),
                                    ..Default::default()
                                })
                                .skill_sequence
                                .push(letter.to_string());
                        }
                    }
                    Some("ITEM_PURCHASED") => {
                        if let Some(item_id) = event.get("itemId").and_then(Value::as_i64) {
                            by_puuid
                                .entry(puuid.clone())
                                .or_insert_with(|| ParticipantTimeline {
                                    puuid: puuid.clone(),
                                    ..Default::default()
                                })
                                .purchase_order
                                .push(item_id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    frames_out.sort_by_key(|frame| frame.timestamp_ms);
    events_out.sort_by_key(|event| event.timestamp_ms);
    let mut puuid_by_participant_id: Vec<(i64, String)> = puuid_by_id.into_iter().collect();
    puuid_by_participant_id.sort_by_key(|(id, _)| *id);
    MatchTimeline {
        participants: by_puuid.into_values().collect(),
        puuid_by_participant_id,
        frames: frames_out,
        events: events_out,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn platforms_and_lcu_region_mapping() {
        let euw = Platform::from_id("EUW1").unwrap();
        assert_eq!(euw.routing, "europe");
        assert_eq!(euw.platform_host(), "https://euw1.api.riotgames.com");
        assert_eq!(euw.routing_host(), "https://europe.api.riotgames.com");
        assert_eq!(Platform::from_lcu_region("EUW").unwrap().id, "euw1");
        assert_eq!(Platform::from_lcu_region("EUNE").unwrap().id, "eun1");
        assert_eq!(Platform::from_lcu_region("NA").unwrap().routing, "americas");
        assert_eq!(Platform::from_lcu_region("KR").unwrap().routing, "asia");
        assert!(Platform::from_lcu_region("??").is_none());
        assert!(Platform::from_id("xx9").is_none());
    }

    #[test]
    fn no_key_means_no_client_and_no_calls() {
        assert!(riot_client_if_configured(None, Platform::default()).is_none());
        assert!(riot_client_if_configured(Some(""), Platform::default()).is_none());
        assert!(riot_client_if_configured(Some("   "), Platform::default()).is_none());
        assert!(riot_client_if_configured(Some("RGAPI-test"), Platform::default()).is_some());
    }

    #[test]
    fn parses_account_summoner_league_and_mastery() {
        let account = parse_account(&json!({
            "puuid": "abc-123", "gameName": "Jugador", "tagLine": "EUW"
        }))
        .unwrap();
        assert_eq!(account.puuid, "abc-123");
        assert_eq!(account.game_name, "Jugador");

        let summoner = parse_summoner(&json!({
            "id": "sid", "accountId": "aid", "puuid": "abc-123",
            "profileIconId": 29, "summonerLevel": 312
        }))
        .unwrap();
        assert_eq!(summoner.summoner_level, 312);

        let entries = parse_league_entries(&json!([
            {"queueType": "RANKED_SOLO_5x5", "tier": "GOLD", "rank": "II",
             "leaguePoints": 47, "wins": 60, "losses": 55, "puuid": "abc-123"},
            {"queueType": "RANKED_FLEX_SR", "tier": "PLATINUM", "rank": "IV",
             "leaguePoints": 12, "wins": 10, "losses": 9}
        ]));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].mode(), Some(RankedMode::SoloDuo));
        assert_eq!(entries[0].label_es(), "Oro II · 47 LP");
        assert_eq!(entries[1].mode(), Some(RankedMode::Flex));

        let masteries = parse_masteries(&json!([
            {"championId": 103, "championLevel": 7, "championPoints": 250000},
            {"championId": 19, "championLevel": 10, "championPoints": 400000}
        ]));
        assert_eq!(masteries[0].champion_id, 19);
        assert_eq!(masteries[1].points, 250000);
    }

    pub(crate) fn match_fixture() -> Value {
        json!({
            "metadata": {"matchId": "EUW1_7000000001", "participants": ["p1", "p2"]},
            "info": {
                "queueId": 420,
                "gameVersion": "16.24.613.1234",
                "gameDuration": 1800,
                "gameCreation": 1767225600000i64,
                "gameEndTimestamp": 1767227400000i64,
                "participants": [
                    {
                        "puuid": "p1", "championId": 19, "championName": "Warwick",
                        "teamId": 100, "teamPosition": "JUNGLE", "win": true,
                        "kills": 8, "deaths": 3, "assists": 11,
                        "totalMinionsKilled": 40, "neutralMinionsKilled": 160,
                        "totalDamageDealtToChampions": 21000,
                        "summoner1Id": 4, "summoner2Id": 11,
                        "item0": 6631, "item1": 3153, "item2": 3047, "item3": 6333,
                        "item4": 0, "item5": 0, "item6": 3364,
                        "perks": {
                            "statPerks": {"defense": 5001, "flex": 5008, "offense": 5005},
                            "styles": [
                                {"style": 8000, "selections": [
                                    {"perk": 8008}, {"perk": 9111}, {"perk": 9104}, {"perk": 8299}
                                ]},
                                {"style": 8200, "selections": [
                                    {"perk": 8232}, {"perk": 8234}
                                ]}
                            ]
                        }
                    },
                    {
                        "puuid": "p2", "championId": 64, "championName": "LeeSin",
                        "teamId": 200, "teamPosition": "JUNGLE", "win": false,
                        "kills": 4, "deaths": 7, "assists": 6,
                        "totalMinionsKilled": 30, "neutralMinionsKilled": 140,
                        "totalDamageDealtToChampions": 15000,
                        "summoner1Id": 4, "summoner2Id": 11,
                        "item0": 6692, "item1": 0, "item2": 0, "item3": 0,
                        "item4": 0, "item5": 0, "item6": 3340,
                        "perks": {"statPerks": {"defense": 5001, "flex": 5008, "offense": 5008},
                                  "styles": []}
                    }
                ]
            }
        })
    }

    #[test]
    fn parses_match_detail_with_runes_in_lcu_order() {
        let detail = parse_match_detail(&match_fixture()).unwrap();
        assert_eq!(detail.match_id, "EUW1_7000000001");
        assert_eq!(detail.patch.as_deref(), Some("16.24"));
        let me = detail.participant("p1").unwrap();
        assert_eq!(me.role, Role::Jungle);
        assert_eq!(me.primary_style_id, 8000);
        assert_eq!(me.sub_style_id, 8200);
        assert_eq!(
            me.rune_ids,
            vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001]
        );
        assert_eq!(me.cs(), 200);
        let opponent = detail.lane_opponent(me).unwrap();
        assert_eq!(opponent.champion_id, 64);
    }

    #[test]
    fn parses_timeline_skill_and_purchase_order() {
        let timeline = parse_match_timeline(&json!({
            "info": {
                "participants": [
                    {"participantId": 1, "puuid": "p1"},
                    {"participantId": 2, "puuid": "p2"}
                ],
                "frames": [
                    {"events": [
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 1102},
                        {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 2},
                        {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 1}
                    ]},
                    {"events": [
                        {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 2},
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 6631},
                        {"type": "CHAMPION_KILL", "participantId": 1}
                    ]}
                ]
            }
        }));
        let mine = timeline.for_puuid("p1").unwrap();
        assert_eq!(mine.skill_sequence, vec!["W", "Q", "W"]);
        assert_eq!(mine.purchase_order, vec![1102, 6631]);
    }

    #[test]
    fn personal_stats_filter_by_champion_and_mode() {
        let detail = parse_match_detail(&match_fixture()).unwrap();
        let stats =
            personal_champion_stats(std::slice::from_ref(&detail), "p1", 19, RankedMode::SoloDuo);
        assert_eq!(stats.games, 1);
        assert_eq!(stats.wins, 1);
        assert!((stats.kda().unwrap() - 19.0 / 3.0).abs() < 0.01);
        assert!((stats.cs_per_min().unwrap() - 200.0 / 30.0).abs() < 0.01);
        // Otro modo u otro campeón: sin partidas.
        assert_eq!(
            personal_champion_stats(std::slice::from_ref(&detail), "p1", 19, RankedMode::Flex)
                .games,
            0
        );
        assert_eq!(
            personal_champion_stats(
                std::slice::from_ref(&detail),
                "p1",
                103,
                RankedMode::SoloDuo
            )
            .games,
            0
        );
    }

    #[test]
    fn error_messages_are_clear() {
        let message = RiotError::InvalidKey(403).to_string();
        assert!(message.contains("24 horas"));
        assert!(RiotError::RateLimited {
            retry_after_secs: 30
        }
        .to_string()
        .contains("30 s"));
        assert_eq!(
            encode_segment("Nombre con espacios"),
            "Nombre%20con%20espacios"
        );
    }
}
