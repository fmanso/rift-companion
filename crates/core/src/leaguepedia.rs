//! Datos profesionales de Leaguepedia (v0.9) vía su API Cargo
//! (`https://lol.fandom.com/api.php`, `action=cargoquery`).
//!
//! La API es gratuita y de cortesía. Fandom limita mucho las
//! consultas anónimas, así que el login con *bot password* (cuenta
//! gratuita) es opcional pero recomendado; sin credenciales se
//! consulta en anónimo con caché muy larga. En ambos casos las
//! peticiones van espaciadas (≥6 s) y con backoff ante rate limit:
//! es un servicio comunitario, no hay que machacarlo.
//!
//! Tablas usadas: `ScoreboardPlayers` unida a `ScoreboardGames`.
//! Forma real observada (2026-12-31/2027-01-01, consulta anónima):
//! Items separados por `;`, SummonerSpells por `,`, Runes con la
//! página completa por nombres («Electrocute,Sudden Impact,…,
//! Attack Speed,Adaptive Force,Health»), KeystoneRune, PrimaryTree,
//! SecondaryTree, PlayerWin Yes/No, Patch y DateTime_UTC.
//!
//! Contenido CC BY-SA: donde se muestren estos datos se atribuye
//! «Datos: Leaguepedia (CC BY-SA)».

use crate::datadragon::{DataDragon, DEFAULT_SHARDS};
use crate::error::{CoreError, CoreResult};
use crate::model::{
    is_boots, now_unix, ChampionRef, RankedMode, Recommendation, RecommendationSource, Role,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const LEAGUEPEDIA_API: &str = "https://lol.fandom.com/api.php";
pub const LEAGUEPEDIA_ATTRIBUTION: &str = "Datos: Leaguepedia (CC BY-SA)";
/// Espaciado mínimo entre peticiones a Fandom.
pub const MIN_SPACING_SECS: u64 = 6;
/// Caché con login: 3 días. Anónimo: 7 días (cuesta más consultar).
pub const PRO_CACHE_TTL_AUTH_SECS: u64 = 3 * 24 * 3600;
pub const PRO_CACHE_TTL_ANON_SECS: u64 = 7 * 24 * 3600;
/// La variante Pro exige muestra y recencia: sin eso no se inventa.
pub const PRO_MIN_GAMES: usize = 3;
pub const PRO_MAX_AGE_DAYS: i64 = 120;

/// Una fila de ScoreboardPlayers (+ datos de la partida).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProGameRow {
    pub champion_name: String,
    pub role_label: String,
    pub player_win: Option<bool>,
    pub items: Vec<String>,
    pub spells: Vec<String>,
    /// Página de runas completa por nombres, si la fila la trae.
    pub runes: Vec<String>,
    pub keystone: Option<String>,
    pub primary_tree: Option<String>,
    pub secondary_tree: Option<String>,
    pub date_unix: Option<i64>,
    pub patch: Option<String>,
    pub bans: Vec<String>,
}

impl ProGameRow {
    pub fn role(&self) -> Role {
        match self.role_label.trim().to_ascii_lowercase().as_str() {
            "top" => Role::Top,
            "jungle" => Role::Jungle,
            "mid" | "middle" => Role::Mid,
            "adc" | "bot" | "bottom" => Role::Adc,
            "support" => Role::Support,
            _ => Role::Unknown,
        }
    }
}

/// Nombre de rol tal como lo escribe Leaguepedia en `SP.Role`.
pub fn leaguepedia_role_label(role: Role) -> Option<&'static str> {
    match role {
        Role::Top => Some("Top"),
        Role::Jungle => Some("Jungle"),
        Role::Mid => Some("Mid"),
        Role::Adc => Some("ADC"),
        Role::Support => Some("Support"),
        Role::Unknown => None,
    }
}

/// "2026-12-25 12:03:00" (UTC) → unix. Sin dependencias de fecha.
pub fn parse_cargo_datetime(value: &str) -> Option<i64> {
    let (date, time) = value.trim().split_once(' ')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let minute: i64 = t.next().unwrap_or("0").parse().ok()?;
    let second: i64 = t.next().unwrap_or("0").parse().ok()?;
    // Días desde epoch (algoritmo civil de Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

fn split_list(value: Option<&Value>, separator: char) -> Vec<String> {
    value
        .and_then(Value::as_str)
        .map(|text| {
            text.split(separator)
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn text_field(title: &Value, key: &str) -> Option<String> {
    title
        .get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// ¿La respuesta es un error de rate limit de Fandom/MediaWiki?
pub fn is_rate_limit_response(payload: &Value) -> bool {
    let Some(error) = payload.get("error") else {
        return false;
    };
    let code = error.get("code").and_then(Value::as_str).unwrap_or("");
    let info = error.get("info").and_then(Value::as_str).unwrap_or("");
    code.contains("ratelimit")
        || info.to_ascii_lowercase().contains("rate limit")
        || info.to_ascii_lowercase().contains("too many requests")
}

/// Parsea una respuesta cargoquery a filas pro. Los errores de la API
/// (incluido rate limit) salen como error legible, nunca como vacío.
pub fn parse_cargo_rows(payload: &Value) -> CoreResult<Vec<ProGameRow>> {
    if let Some(error) = payload.get("error") {
        if is_rate_limit_response(payload) {
            return Err(CoreError::msg(
                "Leaguepedia: límite de consultas alcanzado. \
                 Con login de bot password se consulta mejor; \
                 si no, espera unos minutos (la caché cubre el uso diario).",
            ));
        }
        let info = error
            .get("info")
            .and_then(Value::as_str)
            .unwrap_or("error desconocido");
        return Err(CoreError::msg(format!("Leaguepedia: {info}")));
    }
    let Some(rows) = payload.get("cargoquery").and_then(Value::as_array) else {
        return Err(CoreError::msg(
            "Leaguepedia: respuesta sin cargoquery (¿cambió la API?)",
        ));
    };
    let mut parsed = Vec::new();
    for row in rows {
        let Some(title) = row.get("title") else {
            continue;
        };
        let Some(champion_name) = text_field(title, "Champion") else {
            continue;
        };
        let mut bans = split_list(title.get("Team1Bans"), ',');
        bans.extend(split_list(title.get("Team2Bans"), ','));
        parsed.push(ProGameRow {
            champion_name,
            role_label: text_field(title, "Role").unwrap_or_default(),
            player_win: match text_field(title, "PlayerWin").as_deref() {
                Some("Yes") => Some(true),
                Some("No") => Some(false),
                _ => None,
            },
            items: split_list(title.get("Items"), ';'),
            spells: split_list(title.get("SummonerSpells"), ','),
            runes: split_list(title.get("Runes"), ','),
            keystone: text_field(title, "KeystoneRune"),
            primary_tree: text_field(title, "PrimaryTree"),
            secondary_tree: text_field(title, "SecondaryTree"),
            date_unix: text_field(title, "DateTime UTC")
                .as_deref()
                .and_then(parse_cargo_datetime),
            patch: text_field(title, "Patch"),
            bans,
        });
    }
    Ok(parsed)
}

/// Resumen pro de un campeón+rol para la tarjeta de Progreso.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProChampionStats {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    pub games: usize,
    pub wins: usize,
    pub latest_date_unix: Option<i64>,
    pub latest_patch: Option<String>,
    pub keystone: Option<String>,
    pub primary_tree: Option<String>,
    pub secondary_tree: Option<String>,
    /// Objetos finales más usados (nombre, veces), sin wards.
    pub top_items: Vec<(String, usize)>,
    /// Veces baneado en las partidas muestreadas (contexto, no total).
    pub bans_in_sample: usize,
    pub fetched_at_unix: u64,
    pub anonymous: bool,
}

impl ProChampionStats {
    pub fn win_rate(&self) -> Option<f64> {
        if self.games == 0 {
            None
        } else {
            Some(self.wins as f64 / self.games as f64)
        }
    }

    pub fn is_recent(&self, now: u64) -> bool {
        match self.latest_date_unix {
            Some(date) => now as i64 - date <= PRO_MAX_AGE_DAYS * 86_400,
            None => false,
        }
    }
}

fn most_common(values: impl Iterator<Item = String>) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
        .map(|(value, _)| value)
}

fn is_ward_or_trinket(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("ward") || lower.contains("trinket") || lower.contains("lens")
}

/// Filtra las filas de un campeón+rol (la consulta ya filtra, pero la
/// caché puede traer más y el rol de la fila manda).
pub fn rows_for<'a>(
    rows: &'a [ProGameRow],
    champion_name: &str,
    role: Role,
) -> Vec<&'a ProGameRow> {
    rows.iter()
        .filter(|row| {
            crate::model::normalize_name(&row.champion_name)
                == crate::model::normalize_name(champion_name)
                && (role == Role::Unknown || row.role() == role)
        })
        .collect()
}

pub fn aggregate_pro_stats(
    rows: &[ProGameRow],
    champion: &ChampionRef,
    role: Role,
    anonymous: bool,
) -> Option<ProChampionStats> {
    let mine = rows_for(rows, &champion.name, role);
    if mine.is_empty() {
        return None;
    }
    let wins = mine
        .iter()
        .filter(|row| row.player_win == Some(true))
        .count();
    let latest = mine
        .iter()
        .filter_map(|row| row.date_unix.map(|date| (date, row)))
        .max_by_key(|(date, _)| *date);
    let mut item_counts: HashMap<String, usize> = HashMap::new();
    for row in &mine {
        let mut seen: Vec<&String> = Vec::new();
        for item in &row.items {
            if is_ward_or_trinket(item) || seen.contains(&item) {
                continue;
            }
            seen.push(item);
            *item_counts.entry(item.clone()).or_default() += 1;
        }
    }
    let mut top_items: Vec<(String, usize)> = item_counts.into_iter().collect();
    top_items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    top_items.truncate(6);
    Some(ProChampionStats {
        champion_id: champion.id,
        champion_name: champion.name.clone(),
        role,
        games: mine.len(),
        wins,
        latest_date_unix: latest.map(|(date, _)| date),
        latest_patch: latest.and_then(|(_, row)| row.patch.clone()),
        keystone: most_common(mine.iter().filter_map(|row| row.keystone.clone())),
        primary_tree: most_common(mine.iter().filter_map(|row| row.primary_tree.clone())),
        secondary_tree: most_common(mine.iter().filter_map(|row| row.secondary_tree.clone())),
        top_items,
        bans_in_sample: mine
            .iter()
            .flat_map(|row| &row.bans)
            .filter(|ban| {
                crate::model::normalize_name(ban) == crate::model::normalize_name(&champion.name)
            })
            .count(),
        fetched_at_unix: now_unix(),
        anonymous,
    })
}

/// Fragmentos de estadística por nombre tal como los escribe Leaguepedia.
fn shard_id_by_name(name: &str) -> Option<i64> {
    match crate::model::normalize_name(name).as_str() {
        "attackspeed" => Some(5005),
        "adaptiveforce" => Some(5008),
        "abilityhaste" | "cooldownreduction" => Some(5007),
        "movementspeed" => Some(5010),
        "health" | "healthscaling" | "flathealth" => Some(5001),
        "armor" => Some(5002),
        "magicresist" | "magicresistance" => Some(5003),
        "tenacity" | "tenacityandslowresist" => Some(5013),
        _ => None,
    }
}

/// Página de runas desde los nombres de una fila: 4+2 runas y, si
/// vienen, 3 fragmentos. `None` si no resuelven al menos las 6 runas.
fn rune_page_from_names(names: &[String], dd: &DataDragon) -> Option<(Vec<i64>, i64, i64)> {
    let mut runes: Vec<i64> = Vec::new();
    let mut shards: Vec<i64> = Vec::new();
    for name in names {
        if let Some(id) = dd.rune_id_by_name(name) {
            if !runes.contains(&id) {
                runes.push(id);
            }
        } else if let Some(id) = shard_id_by_name(name) {
            if !shards.contains(&id) {
                shards.push(id);
            }
        }
    }
    if runes.len() < 6 {
        return None;
    }
    runes.truncate(6);
    let primary_style = dd.style_of_rune(runes[0])?;
    let sub_style = dd.style_of_rune(runes[4])?;
    if primary_style == sub_style {
        return None;
    }
    while shards.len() < 3 {
        shards.push(DEFAULT_SHARDS[shards.len()]);
    }
    shards.truncate(3);
    runes.extend(shards);
    Some((runes, primary_style, sub_style))
}

/// Construye la variante «Pro» solo con build completa y reciente.
///
/// - Muestra ≥ `PRO_MIN_GAMES` partidas pro del campeón+rol y la más
///   reciente dentro de `PRO_MAX_AGE_DAYS`.
/// - Runas: la página completa más repetida en las filas. Si ninguna
///   fila trae página completa pero sí clave+ramas y la principal usa
///   las mismas ramas, se completa desde la principal cambiando la
///   clave, y se dice en la nota. Si no, no hay variante.
/// - Objetos: los finales más frecuentes (sin wards ni componentes
///   sueltos evidentes), botas en su sitio de la secuencia.
/// - Hechizos: la pareja más repetida. Habilidades: de la principal
///   (Leaguepedia no las publica en estas tablas), también dicho.
pub fn build_pro_recommendation(
    rows: &[ProGameRow],
    champion: &ChampionRef,
    role: Role,
    mode: RankedMode,
    dd: &DataDragon,
    principal: Option<&Recommendation>,
    now: u64,
) -> Option<Recommendation> {
    let mine = rows_for(rows, &champion.name, role);
    if mine.len() < PRO_MIN_GAMES {
        return None;
    }
    let stats = aggregate_pro_stats(rows, champion, role, false)?;
    if !stats.is_recent(now) {
        return None;
    }

    // Página de runas completa más repetida entre las filas recientes.
    let mut page_counts: HashMap<Vec<i64>, (usize, i64, i64)> = HashMap::new();
    for row in &mine {
        if let Some((page, primary, sub)) = rune_page_from_names(&row.runes, dd) {
            let entry = page_counts.entry(page).or_insert((0, primary, sub));
            entry.0 += 1;
        }
    }
    let mut completed_from_principal = false;
    let (rune_ids, primary_style_id, sub_style_id) = match page_counts
        .into_iter()
        .max_by_key(|(_, (count, _, _))| *count)
    {
        Some((page, (_, primary, sub))) => (page, primary, sub),
        None => {
            // Solo clave+ramas: completar desde la principal si
            // comparte ramas; si no, no hay build completa honesta.
            let principal = principal?;
            let keystone = stats.keystone.as_deref()?;
            let keystone_id = dd.rune_id_by_name(keystone)?;
            if dd.style_of_rune(keystone_id) != Some(principal.primary_style_id) {
                return None;
            }
            if let Some(tree) = &stats.secondary_tree {
                if dd.style_id_by_name(tree) != Some(principal.sub_style_id) {
                    return None;
                }
            }
            let mut page = principal.rune_ids.clone();
            page[0] = keystone_id;
            completed_from_principal = true;
            (page, principal.primary_style_id, principal.sub_style_id)
        }
    };

    // Objetos finales más frecuentes; fuera wards y objetos de inicio
    // que ya no deberían estar al final salvo Dark Seal/Doran vendidos.
    let starter_names = ["Doran's Blade", "Doran's Ring", "Doran's Shield", "Cull"];
    let mut item_counts: HashMap<i64, usize> = HashMap::new();
    for row in &mine {
        let mut seen: Vec<i64> = Vec::new();
        for name in &row.items {
            if is_ward_or_trinket(name) || starter_names.contains(&name.as_str()) {
                continue;
            }
            let Some(id) = dd.item_id_by_name(name) else {
                continue;
            };
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            *item_counts.entry(id).or_default() += 1;
        }
    }
    let mut ranked_items: Vec<(i64, usize)> = item_counts.into_iter().collect();
    ranked_items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let boots = ranked_items
        .iter()
        .find(|(id, _)| is_boots(*id))
        .map(|(id, _)| *id);
    let core: Vec<i64> = ranked_items
        .iter()
        .filter(|(id, count)| !is_boots(*id) && *count >= 2)
        .take(5)
        .map(|(id, _)| *id)
        .collect();
    if core.len() < 2 {
        return None;
    }
    let situational: Vec<i64> = ranked_items
        .iter()
        .filter(|(id, _)| !is_boots(*id) && !core.contains(id))
        .take(3)
        .map(|(id, _)| *id)
        .collect();

    // Hechizos: pareja más repetida (Flash primero si está).
    let spell_pair = most_common(mine.iter().filter_map(|row| {
        let ids: Vec<i64> = row
            .spells
            .iter()
            .filter_map(|name| dd.spell_id_by_name(name))
            .collect();
        if ids.len() >= 2 {
            Some(format!("{},{}", ids[0], ids[1]))
        } else {
            None
        }
    }))
    .and_then(|pair| {
        let mut parts = pair.split(',');
        Some(vec![
            parts.next()?.parse::<i64>().ok()?,
            parts.next()?.parse::<i64>().ok()?,
        ])
    })
    .or_else(|| principal.map(|rec| rec.spell_ids.clone()))?;

    let date_label = stats
        .latest_date_unix
        .map(|date| {
            let days = ((now as i64 - date) / 86_400).max(0);
            if days == 0 {
                "hoy".to_string()
            } else if days == 1 {
                "ayer".to_string()
            } else {
                format!("hace {days} días")
            }
        })
        .unwrap_or_default();
    let mut note = format!(
        "Competición profesional: {} partidas, última {} (parche {}). {LEAGUEPEDIA_ATTRIBUTION}.",
        stats.games,
        date_label,
        stats.latest_patch.as_deref().unwrap_or("?")
    );
    if completed_from_principal {
        note.push_str(
            " Leaguepedia solo publica clave y ramas en estas filas: el resto de \
             runas se completa desde tu build principal.",
        );
    }
    if principal.is_some() {
        note.push_str(" Orden de habilidades: el de tu build principal.");
    }

    let mut rec = Recommendation {
        champion_id: champion.id,
        champion_name: champion.name.clone(),
        role,
        source: RecommendationSource::Pro,
        patch: stats.latest_patch.clone(),
        win_rate: stats.win_rate(),
        sample_size: Some(stats.games as u64),
        primary_style_id,
        sub_style_id,
        rune_ids,
        spell_ids: spell_pair,
        starter_item_ids: principal
            .map(|rec| rec.starter_item_ids.clone())
            .unwrap_or_default(),
        core_item_ids: core,
        boots_item_id: boots,
        purchase_order_ids: Vec::new(),
        situational_item_ids: situational,
        skill_order: principal
            .map(|rec| rec.skill_order.clone())
            .unwrap_or_default(),
        skill_sequence: principal
            .map(|rec| rec.skill_sequence.clone())
            .unwrap_or_default(),
        mode,
        weak_counters: Vec::new(),
        strong_counters: Vec::new(),
        synergies: Vec::new(),
        opgg_url: None,
        coachless_url: None,
        source_note: Some(note),
        variant_label: Some("Pro".to_string()),
        off_meta_candidates: Vec::new(),
        fetched_at_unix: now,
    };
    rec.normalize_purchase_order();
    dd.validate(&rec).ok()?;
    Some(rec)
}

/// Espera necesaria antes de la siguiente petición (lógica pura).
pub fn spacing_wait_ms(last_request_ms: Option<u64>, now_ms: u64, spacing_ms: u64) -> u64 {
    match last_request_ms {
        None => 0,
        Some(last) => spacing_ms.saturating_sub(now_ms.saturating_sub(last)),
    }
}

/// Backoff ante rate limit: 30 s, 60 s, 120 s… con techo de 5 min.
pub fn rate_limit_backoff_secs(attempt: u32) -> u64 {
    (30u64 << attempt.min(4)).min(300)
}

fn url_encode(value: &str) -> String {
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

fn encode_params(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Cliente Cargo con espaciado, cookies de sesión y login opcional.
pub struct LeaguepediaClient {
    http: reqwest::Client,
    cookies: Vec<String>,
    last_request: Option<Instant>,
    pub logged_in: bool,
}

impl LeaguepediaClient {
    pub fn new() -> CoreResult<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(30))
                .user_agent(
                    "rift-companion/0.9 (personal app; https://github.com/fmanso/rift-companion)",
                )
                .build()?,
            cookies: Vec::new(),
            last_request: None,
            logged_in: false,
        })
    }

    async fn throttle(&mut self) {
        if let Some(last) = self.last_request {
            let elapsed = last.elapsed();
            let spacing = Duration::from_secs(MIN_SPACING_SECS);
            if elapsed < spacing {
                tokio::time::sleep(spacing - elapsed).await;
            }
        }
        self.last_request = Some(Instant::now());
    }

    fn store_cookies(&mut self, headers: &reqwest::header::HeaderMap) {
        for value in headers.get_all(reqwest::header::SET_COOKIE) {
            if let Ok(text) = value.to_str() {
                if let Some(pair) = text.split(';').next() {
                    let pair = pair.trim().to_string();
                    if let Some((name, _)) = pair.split_once('=') {
                        self.cookies
                            .retain(|cookie| !cookie.starts_with(&format!("{name}=")));
                        self.cookies.push(pair);
                    }
                }
            }
        }
    }

    async fn get_json(&mut self, params: &[(&str, String)]) -> CoreResult<Value> {
        self.throttle().await;
        let url = format!("{LEAGUEPEDIA_API}?{}", encode_params(params));
        let mut request = self.http.get(&url);
        if !self.cookies.is_empty() {
            request = request.header("Cookie", self.cookies.join("; "));
        }
        let response = request.send().await?;
        self.store_cookies(response.headers());
        let status = response.status();
        let text = response.text().await?;
        if status.as_u16() == 429 {
            return Err(CoreError::msg(
                "Leaguepedia: límite de consultas alcanzado (429). \
                 Con login de bot password se consulta mejor.",
            ));
        }
        if !status.is_success() {
            return Err(CoreError::Http {
                context: "Leaguepedia".into(),
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Login con bot password (MediaWiki): token + POST de login.
    /// La contraseña solo viaja en esta petición; nunca se registra.
    pub async fn login(&mut self, username: &str, bot_password: &str) -> CoreResult<()> {
        let token_payload = self
            .get_json(&[
                ("action", "query".into()),
                ("meta", "tokens".into()),
                ("type", "login".into()),
                ("format", "json".into()),
            ])
            .await?;
        let token = token_payload
            .get("query")
            .and_then(|q| q.get("tokens"))
            .and_then(|t| t.get("logintoken"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::msg("Leaguepedia: no se obtuvo token de login (¿rate limit?)")
            })?
            .to_string();

        self.throttle().await;
        let body = encode_params(&[
            ("action", "login".to_string()),
            ("lgname", username.to_string()),
            ("lgpassword", bot_password.to_string()),
            ("lgtoken", token),
            ("format", "json".to_string()),
        ]);
        let mut request = self
            .http
            .post(LEAGUEPEDIA_API)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body);
        if !self.cookies.is_empty() {
            request = request.header("Cookie", self.cookies.join("; "));
        }
        let response = request.send().await?;
        self.store_cookies(response.headers());
        let text = response.text().await?;
        let payload: Value = serde_json::from_str(&text)
            .map_err(|_| CoreError::msg("Leaguepedia: respuesta de login no reconocida"))?;
        parse_login_response(&payload)?;
        self.logged_in = true;
        Ok(())
    }

    /// Filas pro recientes de un campeón+rol (una sola consulta).
    pub async fn champion_rows(
        &mut self,
        champion_name: &str,
        role: Role,
        limit: usize,
    ) -> CoreResult<Vec<ProGameRow>> {
        let escaped = champion_name.replace('\\', "\\\\").replace('\'', "\\'");
        let mut where_clause = format!("SP.Champion='{escaped}'");
        if let Some(label) = leaguepedia_role_label(role) {
            where_clause.push_str(&format!(" AND SP.Role='{label}'"));
        }
        let payload = self
            .get_json(&[
                ("action", "cargoquery".into()),
                ("format", "json".into()),
                ("limit", limit.clamp(1, 500).to_string()),
                ("tables", "ScoreboardPlayers=SP,ScoreboardGames=SG".into()),
                (
                    "fields",
                    "SP.Champion,SP.Role,SP.PlayerWin,SP.Items,SP.SummonerSpells,\
                     SP.Runes,SP.KeystoneRune,SP.PrimaryTree,SP.SecondaryTree,\
                     SG.DateTime_UTC,SG.Patch,SG.Team1Bans,SG.Team2Bans"
                        .into(),
                ),
                ("join_on", "SP.GameId=SG.GameId".into()),
                ("where", where_clause),
                ("order_by", "SG.DateTime_UTC DESC".into()),
            ])
            .await?;
        parse_cargo_rows(&payload)
    }
}

/// Resultado del login MediaWiki: `{"login":{"result":"Success",…}}`.
pub fn parse_login_response(payload: &Value) -> CoreResult<()> {
    let login = payload
        .get("login")
        .ok_or_else(|| CoreError::msg("Leaguepedia: respuesta de login sin bloque login"))?;
    match login.get("result").and_then(Value::as_str) {
        Some("Success") => Ok(()),
        Some(other) => {
            let reason = login
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("sin detalle");
            Err(CoreError::msg(format!(
                "Leaguepedia: login rechazado ({other}): {reason}. \
                 Revisa el usuario y la bot password (no es tu contraseña normal)."
            )))
        }
        None => Err(CoreError::msg("Leaguepedia: login sin resultado")),
    }
}

/// Caché en disco de filas pro por campeón+rol.
#[derive(Debug, Clone)]
pub struct ProCache {
    dir: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProCacheEntry {
    fetched_at_unix: u64,
    anonymous: bool,
    rows: Vec<ProGameRow>,
}

impl ProCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, champion_id: i64, role: Role) -> PathBuf {
        self.dir
            .join(format!("pro-{champion_id}-{}.json", role.slug()))
    }

    /// Filas en caché si siguen frescas para su tipo de consulta.
    pub fn load_fresh(
        &self,
        champion_id: i64,
        role: Role,
        now: u64,
    ) -> Option<(Vec<ProGameRow>, bool)> {
        let content = std::fs::read_to_string(self.path(champion_id, role)).ok()?;
        let entry: ProCacheEntry = serde_json::from_str(&content).ok()?;
        let ttl = if entry.anonymous {
            PRO_CACHE_TTL_ANON_SECS
        } else {
            PRO_CACHE_TTL_AUTH_SECS
        };
        if now.saturating_sub(entry.fetched_at_unix) < ttl {
            Some((entry.rows, entry.anonymous))
        } else {
            None
        }
    }

    /// Filas en caché aunque hayan caducado (reserva si la red falla).
    pub fn load_any(&self, champion_id: i64, role: Role) -> Option<(Vec<ProGameRow>, bool)> {
        let content = std::fs::read_to_string(self.path(champion_id, role)).ok()?;
        let entry: ProCacheEntry = serde_json::from_str(&content).ok()?;
        Some((entry.rows, entry.anonymous))
    }

    pub fn save(
        &self,
        champion_id: i64,
        role: Role,
        rows: &[ProGameRow],
        anonymous: bool,
    ) -> CoreResult<()> {
        std::fs::create_dir_all(&self.dir)?;
        let entry = ProCacheEntry {
            fetched_at_unix: now_unix(),
            anonymous,
            rows: rows.to_vec(),
        };
        std::fs::write(self.path(champion_id, role), serde_json::to_string(&entry)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dd_fixture() -> DataDragon {
        DataDragon::from_json(
            "26.24.1".into(),
            &json!({"data": {"Ahri": {"key": "103", "name": "Ahri"}}}),
            &json!({"data": {
                "1056": {"name": "Doran's Ring"},
                "6655": {"name": "Luden's Companion"},
                "3020": {"name": "Sorcerer's Shoes"},
                "3089": {"name": "Rabadon's Deathcap"},
                "3135": {"name": "Void Staff"},
                "3157": {"name": "Zhonya's Hourglass"},
                "2055": {"name": "Control Ward"}
            }}),
            &json!([
                {"id": 8100, "name": "Domination", "icon": "a.png", "slots": [{"runes": [
                    {"id": 8112, "name": "Electrocute", "icon": "a.png"},
                    {"id": 8126, "name": "Cheap Shot", "icon": "a.png"},
                    {"id": 8138, "name": "Eyeball Collection", "icon": "a.png"},
                    {"id": 8106, "name": "Ultimate Hunter", "icon": "a.png"}
                ]}]},
                {"id": 8200, "name": "Sorcery", "icon": "b.png", "slots": [{"runes": [
                    {"id": 8226, "name": "Manaflow Band", "icon": "b.png"},
                    {"id": 8210, "name": "Transcendence", "icon": "b.png"}
                ]}]}
            ]),
            &json!({"data": {
                "SummonerFlash": {"key": "4", "name": "Flash"},
                "SummonerTeleport": {"key": "12", "name": "Teleport"}
            }}),
        )
        .unwrap()
    }

    fn cargo_fixture() -> Value {
        // Forma real observada de la API (filas Ahri Mid recientes).
        let row = |date: &str, win: &str, items: &str| {
            json!({"title": {
                "Champion": "Ahri", "Role": "Mid", "PlayerWin": win,
                "Items": items,
                "SummonerSpells": "Flash,Teleport",
                "Runes": "Electrocute,Cheap Shot,Eyeball Collection,Ultimate Hunter,Manaflow Band,Transcendence,Attack Speed,Adaptive Force,Health",
                "KeystoneRune": "Electrocute", "PrimaryTree": "Domination",
                "SecondaryTree": "Sorcery",
                "DateTime UTC": date, "Patch": "26.24",
                "Team1Bans": "Akali,Ahri,Lee Sin", "Team2Bans": "Nocturne,Syndra",
                "DateTime UTC__precision": "0"
            }})
        };
        json!({"cargoquery": [
            row("2026-12-25 12:03:00", "Yes",
                "Doran's Ring;Luden's Companion;Sorcerer's Shoes;Rabadon's Deathcap;Control Ward"),
            row("2026-12-20 14:34:00", "No",
                "Luden's Companion;Sorcerer's Shoes;Void Staff;Zhonya's Hourglass"),
            row("2026-12-18 10:40:00", "Yes",
                "Luden's Companion;Sorcerer's Shoes;Rabadon's Deathcap;Void Staff"),
            row("2026-12-10 09:00:00", "Yes",
                "Luden's Companion;Sorcerer's Shoes;Rabadon's Deathcap")
        ]})
    }

    #[test]
    fn parses_cargo_rows_real_shape() {
        let rows = parse_cargo_rows(&cargo_fixture()).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].role(), Role::Mid);
        assert_eq!(rows[0].player_win, Some(true));
        assert_eq!(rows[0].runes.len(), 9);
        assert_eq!(rows[0].spells, vec!["Flash", "Teleport"]);
        assert!(rows[0].bans.contains(&"Ahri".to_string()));
        assert_eq!(
            rows[0].date_unix,
            parse_cargo_datetime("2026-12-25 12:03:00")
        );
        // 2026-12-25 12:03 UTC conocido.
        assert_eq!(rows[0].date_unix, Some(1_798_200_180));
    }

    #[test]
    fn cargo_errors_and_rate_limit_are_clear() {
        let limited = json!({"error": {"code": "ratelimited", "info": "Rate limit exceeded"}});
        assert!(is_rate_limit_response(&limited));
        let error = parse_cargo_rows(&limited).unwrap_err().to_string();
        assert!(error.contains("límite de consultas"));
        let other = json!({"error": {"code": "badvalue", "info": "bad field"}});
        assert!(!is_rate_limit_response(&other));
        assert!(parse_cargo_rows(&other).is_err());
        assert!(parse_cargo_rows(&json!({"nope": 1})).is_err());
        // Un vacío legítimo no es un error: cargoquery vacío da cero
        // filas, distinto de cualquier respuesta de error de arriba.
        assert_eq!(
            parse_cargo_rows(&json!({"cargoquery": []})).unwrap().len(),
            0
        );
    }

    #[test]
    fn login_response_parsing() {
        assert!(parse_login_response(&json!({"login": {"result": "Success"}})).is_ok());
        let error = parse_login_response(
            &json!({"login": {"result": "Failed", "reason": "Incorrect password"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("bot password"));
    }

    #[test]
    fn spacing_and_backoff_pure_logic() {
        assert_eq!(spacing_wait_ms(None, 1000, 6000), 0);
        assert_eq!(spacing_wait_ms(Some(1000), 3000, 6000), 4000);
        assert_eq!(spacing_wait_ms(Some(1000), 9000, 6000), 0);
        assert_eq!(rate_limit_backoff_secs(0), 30);
        assert_eq!(rate_limit_backoff_secs(1), 60);
        assert_eq!(rate_limit_backoff_secs(2), 120);
        assert_eq!(rate_limit_backoff_secs(3), 240);
        // Crece de forma monótona hasta el techo de 5 min y no lo pasa.
        let backoffs: Vec<u64> = (0..=10).map(rate_limit_backoff_secs).collect();
        assert!(backoffs.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(rate_limit_backoff_secs(10), 300);
        assert_eq!(url_encode("a b'c"), "a%20b%27c");
    }

    #[test]
    fn pro_variant_only_with_recent_complete_data() {
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let rows = parse_cargo_rows(&cargo_fixture()).unwrap();
        let now = parse_cargo_datetime("2027-01-01 12:00:00").unwrap() as u64;
        let rec = build_pro_recommendation(
            &rows,
            &champion,
            Role::Mid,
            RankedMode::SoloDuo,
            &dd,
            None,
            now,
        )
        .expect("variante Pro");
        assert_eq!(rec.source, RecommendationSource::Pro);
        assert_eq!(rec.variant_label.as_deref(), Some("Pro"));
        assert_eq!(rec.sample_size, Some(4));
        assert!((rec.win_rate.unwrap() - 0.75).abs() < 0.001);
        assert_eq!(rec.rune_ids[0], 8112);
        assert_eq!(rec.rune_ids.len(), 9);
        assert_eq!(rec.primary_style_id, 8100);
        assert_eq!(rec.sub_style_id, 8200);
        assert_eq!(rec.spell_ids, vec![4, 12]);
        // Botas tras el primer objeto, nunca últimas; sin wards ni Doran.
        assert_eq!(rec.boots_item_id, Some(3020));
        assert_eq!(rec.purchase_order_ids[1], 3020);
        assert!(!rec.all_item_ids().contains(&2055));
        assert!(!rec.all_item_ids().contains(&1056));
        assert!(rec
            .source_note
            .as_deref()
            .unwrap()
            .contains("Leaguepedia (CC BY-SA)"));

        // Muestra insuficiente: no hay variante.
        assert!(build_pro_recommendation(
            &rows[..2],
            &champion,
            Role::Mid,
            RankedMode::SoloDuo,
            &dd,
            None,
            now,
        )
        .is_none());

        // Datos viejos: no hay variante aunque haya muestra.
        let later = now + (PRO_MAX_AGE_DAYS as u64 + 30) * 86_400;
        assert!(build_pro_recommendation(
            &rows,
            &champion,
            Role::Mid,
            RankedMode::SoloDuo,
            &dd,
            None,
            later,
        )
        .is_none());

        // Rol distinto: las filas Mid no sirven para Jungla.
        assert!(build_pro_recommendation(
            &rows,
            &champion,
            Role::Jungle,
            RankedMode::SoloDuo,
            &dd,
            None,
            now,
        )
        .is_none());
    }

    #[test]
    fn pro_stats_aggregate() {
        let rows = parse_cargo_rows(&cargo_fixture()).unwrap();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let stats = aggregate_pro_stats(&rows, &champion, Role::Mid, true).unwrap();
        assert_eq!(stats.games, 4);
        assert_eq!(stats.wins, 3);
        assert_eq!(stats.keystone.as_deref(), Some("Electrocute"));
        assert_eq!(stats.latest_patch.as_deref(), Some("26.24"));
        assert_eq!(stats.bans_in_sample, 4);
        assert_eq!(stats.top_items[0].0, "Luden's Companion");
    }

    #[test]
    fn pro_cache_ttl_depends_on_anonymous() {
        let dir = std::env::temp_dir().join(format!("rift-pro-test-{}", std::process::id()));
        let cache = ProCache::new(dir.clone());
        let rows = parse_cargo_rows(&cargo_fixture()).unwrap();
        cache.save(103, Role::Mid, &rows, true).unwrap();
        let now = now_unix();
        assert!(cache.load_fresh(103, Role::Mid, now).is_some());
        // Anónimo aguanta 7 días; con login serían 3.
        assert!(cache
            .load_fresh(103, Role::Mid, now + 4 * 24 * 3600)
            .is_some());
        assert!(cache
            .load_fresh(103, Role::Mid, now + 8 * 24 * 3600)
            .is_none());
        assert!(cache.load_any(103, Role::Mid).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
