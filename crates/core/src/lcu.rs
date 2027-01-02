use crate::error::{CoreError, CoreResult};
use crate::lockfile::Lockfile;
use crate::model::{
    ApplyReport, ChampSelectState, DraftPhase, DraftPick, PostGameSummary, QueueInfo,
    Recommendation, Role,
};
use serde_json::{json, Value};
use std::time::Duration;

/// Nombre legado (v0.1–v0.4) de la página/set gestionados: se sigue
/// reconociendo para migrar el existente en vez de crear otro.
pub const LEGACY_MANAGED_NAME: &str = "Rift Companion";
/// Prefijo de la página de runas gestionada: «RC · Warwick JG».
pub const RUNE_PAGE_PREFIX: &str = "RC · ";
/// Prefijo del item set gestionado: «Rift Companion · Warwick Jungla · OP.GG».
pub const ITEM_SET_PREFIX: &str = "Rift Companion · ";
/// Límite de longitud del nombre de página de runas en el cliente.
pub const RUNE_PAGE_NAME_MAX: usize = 22;

fn role_abbreviation(role: Role) -> &'static str {
    match role {
        Role::Top => "TOP",
        Role::Jungle => "JG",
        Role::Mid => "MID",
        Role::Adc => "ADC",
        Role::Support => "SUP",
        Role::Unknown => "",
    }
}

/// Sufijo corto de variante para el nombre de página (v0.8): la
/// principal no lleva nada; las demás se distinguen de un vistazo.
fn variant_suffix(rec: &Recommendation) -> &'static str {
    match rec.variant_label.as_deref() {
        Some(label) if label.starts_with("Contra") => " VS",
        Some(label) if label.starts_with("Mayor") => " WR",
        Some(label) if label.starts_with("Experimental") => " EXP",
        Some(label) if label.starts_with("Challenger") => " CH",
        Some(label) if label.starts_with("Pro") => " PRO",
        Some(_) => " *",
        None => "",
    }
}

/// Nombre de la página de runas gestionada según campeón, rol y
/// variante, recortando el campeón para no pasar de 22 caracteres.
pub fn rune_page_name(rec: &Recommendation) -> String {
    let abbreviation = role_abbreviation(rec.role);
    let role_suffix = if abbreviation.is_empty() {
        String::new()
    } else {
        format!(" {abbreviation}")
    };
    let suffix = format!("{role_suffix}{}", variant_suffix(rec));
    let budget = RUNE_PAGE_NAME_MAX
        .saturating_sub(RUNE_PAGE_PREFIX.chars().count() + suffix.chars().count());
    let champion: String = rec.champion_name.chars().take(budget).collect();
    format!("{RUNE_PAGE_PREFIX}{}{suffix}", champion.trim_end())
}

/// Etiqueta corta de fuente para nombres: OP.GG, Local o Preset.
pub fn source_short_label(rec: &Recommendation) -> &'static str {
    use crate::model::RecommendationSource;
    match rec.source {
        RecommendationSource::Local => "Local",
        RecommendationSource::Preset => "Preset",
        RecommendationSource::Pro => "Pro",
        _ => "OP.GG",
    }
}

/// Título del item set gestionado según campeón, rol, fuente y
/// variante («· Contra este equipo» / «· Mayor winrate» si aplica).
pub fn item_set_title(rec: &Recommendation) -> String {
    let variant = match &rec.variant_label {
        Some(label) => format!(" · {label}"),
        None => String::new(),
    };
    format!(
        "{ITEM_SET_PREFIX}{} {} · {}{variant}",
        rec.champion_name,
        rec.role.label_es(),
        source_short_label(rec)
    )
}

/// ¿Es esta la página de runas que gestiona la app (nueva o legada)?
pub fn is_managed_rune_page_name(name: &str) -> bool {
    name == LEGACY_MANAGED_NAME || name.starts_with(RUNE_PAGE_PREFIX)
}

/// ¿Es este el item set que gestiona la app (nuevo o legado)?
pub fn is_managed_item_set_title(title: &str) -> bool {
    title == LEGACY_MANAGED_NAME || title.starts_with(ITEM_SET_PREFIX)
}

/// Cliente de la API local del cliente de League (LCU).
/// Solo habla con 127.0.0.1; el certificado autofirmado del cliente se
/// acepta únicamente porque el destino es loopback por construcción.
pub struct LcuClient {
    http: reqwest::Client,
    base_url: String,
    password: String,
}

impl LcuClient {
    pub fn from_lockfile(lockfile: &Lockfile) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            http,
            base_url: lockfile.base_url(),
            password: lockfile.password.clone(),
        })
    }

    pub fn connect() -> CoreResult<Self> {
        Self::from_lockfile(&crate::lockfile::discover()?)
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> CoreResult<Value> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base_url))
            .basic_auth("riot", Some(&self.password));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(CoreError::Http {
                context: format!("LCU {path}"),
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn gameflow_phase(&self) -> CoreResult<String> {
        let value = self
            .request(
                reqwest::Method::GET,
                "/lol-gameflow/v1/gameflow-phase",
                None,
            )
            .await?;
        Ok(value.as_str().unwrap_or("None").to_string())
    }

    /// Cola actual según gameflow y, si hace falta, el lobby.
    /// Devuelve None si el cliente no la expone ahora mismo.
    pub async fn current_queue(&self) -> Option<QueueInfo> {
        if let Ok(session) = self
            .request(reqwest::Method::GET, "/lol-gameflow/v1/session", None)
            .await
        {
            if let Some(queue) = parse_gameflow_queue(&session) {
                return Some(queue);
            }
        }
        if let Ok(lobby) = self
            .request(reqwest::Method::GET, "/lol-lobby/v2/lobby", None)
            .await
        {
            if let Some(queue) = parse_lobby_queue(&lobby) {
                return Some(queue);
            }
        }
        None
    }

    pub async fn champ_select_state(&self) -> CoreResult<ChampSelectState> {
        let phase = self.gameflow_phase().await?;
        let queue = if crate::model::phase_is_active(&phase) {
            self.current_queue().await
        } else {
            None
        };
        if phase != "ChampSelect" {
            return Ok(ChampSelectState {
                phase,
                queue,
                ..Default::default()
            });
        }
        let session = self
            .request(reqwest::Method::GET, "/lol-champ-select/v1/session", None)
            .await?;
        let mut state = parse_champ_select_session(&session, phase);
        state.queue = queue;
        Ok(state)
    }

    /// Invocador actual: Riot ID (gameName+tagLine) y puuid si el
    /// cliente lo expone. Sirve para no teclear el Riot ID a mano.
    pub async fn current_summoner(&self) -> CoreResult<CurrentSummoner> {
        let value = self
            .request(
                reqwest::Method::GET,
                "/lol-summoner/v1/current-summoner",
                None,
            )
            .await?;
        parse_current_summoner(&value)
            .ok_or_else(|| CoreError::msg("LCU: invocador actual incompleto"))
    }

    /// Región que anuncia el cliente (p. ej. "EUW"), para autodetectar
    /// la plataforma de la API de Riot.
    pub async fn region(&self) -> Option<String> {
        let value = self
            .request(reqwest::Method::GET, "/riotclient/region-locale", None)
            .await
            .ok()?;
        parse_region_locale(&value)
    }

    /// Resumen de fin de partida. `None` si el endpoint no responde o
    /// no trae tu fila: se omite la tarjeta sin romper nada.
    pub async fn end_of_game(&self) -> Option<PostGameSummary> {
        let value = self
            .request(
                reqwest::Method::GET,
                "/lol-end-of-game/v1/eog-stats-block",
                None,
            )
            .await
            .ok()?;
        parse_end_of_game(&value)
    }

    /// Aplica runas, hechizos e item set, informando de cada parte.
    /// Nunca borra páginas ni sets del usuario.
    pub async fn apply(&self, rec: &Recommendation) -> ApplyReport {
        self.apply_with_components(rec, &[]).await
    }

    /// Como `apply`, con bloque «Componentes» en el item set
    /// (v0.14): los componentes del primer objeto y de las botas en
    /// orden de prioridad, para las primeras vueltas a base. Un solo
    /// bloque, no uno por vuelta: la tienda ya muestra el resto de
    /// bloques en orden y más bloques liarían la lectura.
    pub async fn apply_with_components(
        &self,
        rec: &Recommendation,
        component_item_ids: &[i64],
    ) -> ApplyReport {
        let mut report = ApplyReport::default();

        match self.apply_rune_page(rec).await {
            Ok(message) => report.push_ok("Runas", message),
            Err(e) => report.push_err("Runas", e.to_string()),
        }
        match self.apply_spells(rec).await {
            Ok(message) => report.push_ok("Hechizos", message),
            Err(e) => report.push_err("Hechizos", e.to_string()),
        }
        match self.apply_item_set(rec, component_item_ids).await {
            Ok(message) => report.push_ok("Objetos", message),
            Err(e) => report.push_err("Objetos", e.to_string()),
        }
        report
    }

    async fn apply_rune_page(&self, rec: &Recommendation) -> CoreResult<String> {
        let payload = rune_page_payload(rec);
        let pages = self
            .request(reqwest::Method::GET, "/lol-perks/v1/pages", None)
            .await?;
        let existing_id = pages.as_array().and_then(|pages| {
            pages.iter().find_map(|page| {
                if page
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(is_managed_rune_page_name)
                {
                    page.get("id").and_then(Value::as_i64)
                } else {
                    None
                }
            })
        });
        match existing_id {
            Some(id) => {
                self.request(
                    reqwest::Method::PUT,
                    &format!("/lol-perks/v1/pages/{id}"),
                    Some(payload),
                )
                .await?;
                Ok(format!("página «{}» actualizada", rune_page_name(rec)))
            }
            None => match self
                .request(reqwest::Method::POST, "/lol-perks/v1/pages", Some(payload))
                .await
            {
                Ok(_) => Ok(format!("página «{}» creada", rune_page_name(rec))),
                Err(e) => Err(CoreError::msg(format!(
                    "no se pudo crear la página (¿sin huecos libres? libera una página): {e}"
                ))),
            },
        }
    }

    async fn apply_spells(&self, rec: &Recommendation) -> CoreResult<String> {
        if rec.spell_ids.len() != 2 {
            return Err(CoreError::msg("la recomendación no tiene dos hechizos"));
        }
        self.request(
            reqwest::Method::PATCH,
            "/lol-champ-select/v1/session/my-selection",
            Some(json!({
                "spell1Id": rec.spell_ids[0],
                "spell2Id": rec.spell_ids[1],
            })),
        )
        .await?;
        Ok("hechizos aplicados".into())
    }

    async fn apply_item_set(
        &self,
        rec: &Recommendation,
        component_item_ids: &[i64],
    ) -> CoreResult<String> {
        let summoner = self
            .request(
                reqwest::Method::GET,
                "/lol-summoner/v1/current-summoner",
                None,
            )
            .await?;
        let summoner_id = summoner
            .get("summonerId")
            .and_then(Value::as_i64)
            .ok_or_else(|| CoreError::msg("LCU: sin summonerId del jugador actual"))?;
        let account_id = summoner
            .get("accountId")
            .and_then(Value::as_i64)
            .unwrap_or(summoner_id);

        // Si no se pueden leer los sets existentes, no se sobrescribe nada.
        let current = self
            .request(
                reqwest::Method::GET,
                &format!("/lol-item-sets/v1/item-sets/{summoner_id}/sets"),
                None,
            )
            .await
            .map_err(|e| {
                CoreError::msg(format!(
                    "no se pudieron leer tus item sets, no se toca nada: {e}"
                ))
            })?;

        let merged = merge_item_sets_with_components(&current, rec, component_item_ids);
        self.request(
            reqwest::Method::PUT,
            &format!("/lol-item-sets/v1/item-sets/{summoner_id}/sets"),
            Some(json!({
                "accountId": account_id,
                "itemSets": merged,
                "timestamp": current.get("timestamp").cloned().unwrap_or(json!(0)),
            })),
        )
        .await?;
        Ok(format!("item set «{}» guardado", item_set_title(rec)))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CurrentSummoner {
    pub game_name: String,
    pub tag_line: String,
    pub puuid: Option<String>,
    pub summoner_id: Option<i64>,
}

pub fn parse_current_summoner(value: &Value) -> Option<CurrentSummoner> {
    let game_name = value
        .get("gameName")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| value.get("displayName").and_then(Value::as_str))?
        .to_string();
    Some(CurrentSummoner {
        game_name,
        tag_line: value
            .get("tagLine")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        puuid: value
            .get("puuid")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(str::to_string),
        summoner_id: value.get("summonerId").and_then(Value::as_i64),
    })
}

pub fn parse_region_locale(value: &Value) -> Option<String> {
    value
        .get("region")
        .and_then(Value::as_str)
        .filter(|region| !region.trim().is_empty())
        .map(|region| region.trim().to_string())
}

/// Parsea el bloque de estadísticas de fin de partida buscando tu fila
/// (`isLocalPlayer` o el jugador local del bloque). Tolerante: los
/// nombres de campo de stats son los del cliente (CHAMPIONS_KILLED…).
pub fn parse_end_of_game(value: &Value) -> Option<PostGameSummary> {
    let game_length = value
        .get("gameLength")
        .and_then(Value::as_i64)
        .filter(|secs| *secs > 0);
    let local_name = value
        .get("localPlayer")
        .and_then(|p| {
            p.get("summonerName")
                .and_then(Value::as_str)
                .or_else(|| p.get("gameName").and_then(Value::as_str))
        })
        .map(str::to_string);

    let teams = value.get("teams").and_then(Value::as_array)?;
    let mut found: Option<(&Value, Option<bool>)> = None;
    for team in teams {
        let team_win = team.get("isWinningTeam").and_then(Value::as_bool);
        let Some(players) = team.get("players").and_then(Value::as_array) else {
            continue;
        };
        for player in players {
            let is_local = player
                .get("isLocalPlayer")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || local_name.as_deref().is_some_and(|name| {
                    player.get("summonerName").and_then(Value::as_str) == Some(name)
                        || player.get("gameName").and_then(Value::as_str) == Some(name)
                });
            if is_local {
                found = Some((player, team_win));
            }
        }
    }
    let (player, team_win) = found?;
    let stats = player.get("stats").unwrap_or(player);
    let stat = |field: &str| stats.get(field).and_then(Value::as_i64).unwrap_or(0);
    let win = stats
        .get("WIN")
        .and_then(Value::as_i64)
        .map(|v| v != 0)
        .or(team_win);
    let item_ids: Vec<i64> = (0..=6)
        .map(|i| stat(&format!("ITEM{i}")))
        .filter(|id| *id != 0)
        .collect();
    Some(PostGameSummary {
        champion_id: player.get("championId").and_then(Value::as_i64),
        champion_name: player
            .get("championName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        win,
        kills: stat("CHAMPIONS_KILLED"),
        deaths: stat("NUM_DEATHS"),
        assists: stat("ASSISTS"),
        minions: stat("MINIONS_KILLED"),
        neutral_minions: stat("NEUTRAL_MINIONS_KILLED"),
        damage_to_champions: stat("TOTAL_DAMAGE_DEALT_TO_CHAMPIONS"),
        game_length_secs: game_length,
        item_ids,
    })
}

pub fn rune_page_payload(rec: &Recommendation) -> Value {
    json!({
        "name": rune_page_name(rec),
        "primaryStyleId": rec.primary_style_id,
        "subStyleId": rec.sub_style_id,
        "selectedPerkIds": rec.rune_ids,
        "current": true,
    })
}

fn item_block(title: &str, item_ids: &[i64]) -> Value {
    json!({
        "type": title,
        "items": item_ids.iter().map(|id| json!({"id": id.to_string(), "count": 1})).collect::<Vec<_>>(),
    })
}

pub fn item_set_payload(rec: &Recommendation) -> Value {
    item_set_payload_with_components(rec, &[])
}

/// Item set con bloque «Componentes» (v0.14) tras «Inicio»: los
/// componentes del primer objeto y de las botas en orden de
/// prioridad, para comprar en las primeras vueltas a base sin
/// buscarlos en la tienda. Un solo bloque — no uno por vuelta —
/// para no liar la lectura del resto de bloques. Los IDs que ya
/// estén en Inicio o en la secuencia no se duplican.
pub fn item_set_payload_with_components(rec: &Recommendation, component_item_ids: &[i64]) -> Value {
    // Bloques en orden de compra (Inicio → Primer objeto → Botas →
    // Núcleo → Situacionales): es lo que el usuario ve en la tienda,
    // y las botas ya no aparecen en último lugar.
    let mut blocks: Vec<Value> = rec
        .purchase_blocks()
        .iter()
        .map(|block| item_block(block.title, &block.item_ids))
        .collect();
    let sequence = rec.purchase_sequence();
    let components: Vec<i64> = component_item_ids
        .iter()
        .copied()
        .filter(|id| !rec.starter_item_ids.contains(id) && !sequence.contains(id))
        .collect();
    if !components.is_empty() {
        let at = if rec.starter_item_ids.is_empty() {
            0
        } else {
            1
        };
        blocks.insert(at, item_block("Componentes", &components));
    }
    json!({
        "title": item_set_title(rec),
        "type": "custom",
        "map": "any",
        "mode": "any",
        "priority": false,
        "sortrank": 0,
        "blocks": blocks,
        "associatedChampions": [rec.champion_id],
        "associatedMaps": [11],
    })
}

/// Fusiona nuestro set con los existentes preservando intactos los del
/// usuario; solo se sustituye un set anterior nuestro con el mismo título.
pub fn merge_item_sets(current: &Value, rec: &Recommendation) -> Vec<Value> {
    merge_item_sets_with_components(current, rec, &[])
}

pub fn merge_item_sets_with_components(
    current: &Value,
    rec: &Recommendation,
    component_item_ids: &[i64],
) -> Vec<Value> {
    let mut sets: Vec<Value> = current
        .get("itemSets")
        .and_then(Value::as_array)
        .map(|sets| {
            sets.iter()
                .filter(|set| {
                    !set.get("title")
                        .and_then(Value::as_str)
                        .is_some_and(is_managed_item_set_title)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    sets.push(item_set_payload_with_components(rec, component_item_ids));
    sets
}

fn champion_ids(team: Option<&Vec<Value>>) -> Vec<i64> {
    team.map(|players| {
        players
            .iter()
            .filter_map(|p| p.get("championId").and_then(Value::as_i64))
            .filter(|id| *id != 0)
            .collect()
    })
    .unwrap_or_default()
}

fn ban_ids(bans: Option<&Vec<Value>>) -> Vec<i64> {
    bans.map(|ids| {
        ids.iter()
            .filter_map(Value::as_i64)
            .filter(|id| *id != 0)
            .collect()
    })
    .unwrap_or_default()
}

/// Cola desde la sesión de gameflow: `gameData.queue.{id,name}`.
pub fn parse_gameflow_queue(session: &Value) -> Option<QueueInfo> {
    let queue = session.get("gameData")?.get("queue")?;
    let queue_id = queue.get("id").and_then(Value::as_i64);
    let name = queue
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|n| !n.trim().is_empty());
    if queue_id.is_none() && name.is_none() {
        return None;
    }
    // id 0 sin nombre suele ser "sin cola" en menús, no una personalizada.
    if queue_id == Some(0) && name.is_none() {
        return None;
    }
    Some(QueueInfo::new(queue_id, name))
}

/// Cola desde el lobby: `gameConfig.queueId`.
pub fn parse_lobby_queue(lobby: &Value) -> Option<QueueInfo> {
    let config = lobby.get("gameConfig")?;
    let queue_id = config.get("queueId").and_then(Value::as_i64)?;
    Some(QueueInfo::new(Some(queue_id), None))
}

fn draft_picks(team: Option<&Vec<Value>>, local_cell: Option<i64>) -> Vec<DraftPick> {
    team.map(|players| {
        players
            .iter()
            .filter_map(|p| {
                let champion_id = p.get("championId").and_then(Value::as_i64).unwrap_or(0);
                if champion_id == 0 {
                    return None;
                }
                Some(DraftPick {
                    champion_id,
                    role: Role::from_assigned_position(
                        p.get("assignedPosition")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                    is_local: local_cell.is_some()
                        && p.get("cellId").and_then(Value::as_i64) == local_cell,
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Fase del draft desde `timer.phase` y, si no aclara, desde el primer
/// grupo de acciones sin completar (`actions` es una lista de grupos;
/// cada acción tiene `type` ban/pick y `completed`).
pub fn parse_draft_phase(session: &Value) -> DraftPhase {
    // El timer solo distingue PLANNING / BAN_PICK / FINALIZATION, y
    // BAN_PICK cubre baneos y picks: mandan las acciones.
    if let Some(groups) = session.get("actions").and_then(Value::as_array) {
        let mut any_action = false;
        for group in groups {
            let Some(actions) = group.as_array() else {
                continue;
            };
            for action in actions {
                any_action = true;
                let completed = action
                    .get("completed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !completed {
                    return match action.get("type").and_then(Value::as_str) {
                        Some("ban") => DraftPhase::Ban,
                        Some("pick") => DraftPhase::Pick,
                        _ => DraftPhase::Unknown,
                    };
                }
            }
        }
        if any_action {
            return DraftPhase::Finalization;
        }
    }
    match session
        .get("timer")
        .and_then(|timer| timer.get("phase"))
        .and_then(Value::as_str)
        .map(|phase| phase.to_ascii_uppercase())
        .as_deref()
    {
        // En planificación aún no se banea, pero las sugerencias ya sirven.
        Some("PLANNING") => DraftPhase::Ban,
        Some("FINALIZATION") => DraftPhase::Finalization,
        _ => DraftPhase::Unknown,
    }
}

/// Bans completados desde las acciones, por si `bans` aún no los refleja.
/// Devuelve (aliados, enemigos).
fn action_bans(session: &Value) -> (Vec<i64>, Vec<i64>) {
    let mut ally = Vec::new();
    let mut enemy = Vec::new();
    if let Some(groups) = session.get("actions").and_then(Value::as_array) {
        for group in groups {
            let Some(actions) = group.as_array() else {
                continue;
            };
            for action in actions {
                if action.get("type").and_then(Value::as_str) != Some("ban")
                    || !action
                        .get("completed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                {
                    continue;
                }
                let champion_id = action
                    .get("championId")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if champion_id == 0 {
                    continue;
                }
                if action
                    .get("isAllyAction")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    ally.push(champion_id);
                } else {
                    enemy.push(champion_id);
                }
            }
        }
    }
    (ally, enemy)
}

fn merge_ids(primary: Vec<i64>, extra: Vec<i64>) -> Vec<i64> {
    let mut merged = primary;
    for id in extra {
        if !merged.contains(&id) {
            merged.push(id);
        }
    }
    merged
}

/// Parsea la sesión de selección de campeón de la LCU.
/// En Solo/Dúo los aliados fuera del grupo llegan anonimizados por el
/// propio cliente; solo se leen campeón y rol propios y picks enemigos.
pub fn parse_champ_select_session(session: &Value, phase: String) -> ChampSelectState {
    let local_cell = session.get("localPlayerCellId").and_then(Value::as_i64);
    let my_team = session.get("myTeam").and_then(Value::as_array);
    let their_team = session.get("theirTeam").and_then(Value::as_array);

    let mut local_champion_id = None;
    let mut local_role = Role::Unknown;
    if let (Some(cell), Some(team)) = (local_cell, my_team) {
        if let Some(me) = team
            .iter()
            .find(|p| p.get("cellId").and_then(Value::as_i64) == Some(cell))
        {
            let locked = me.get("championId").and_then(Value::as_i64).unwrap_or(0);
            let intent = me
                .get("championPickIntent")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            local_champion_id = if locked != 0 {
                Some(locked)
            } else if intent != 0 {
                Some(intent)
            } else {
                None
            };
            local_role = Role::from_assigned_position(
                me.get("assignedPosition")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
        }
    }

    let enemy_lane_champion_id = if local_role != Role::Unknown {
        their_team.and_then(|team| {
            team.iter().find_map(|p| {
                let role = Role::from_assigned_position(
                    p.get("assignedPosition")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                let champion_id = p.get("championId").and_then(Value::as_i64).unwrap_or(0);
                if role == local_role && champion_id != 0 {
                    Some(champion_id)
                } else {
                    None
                }
            })
        })
    } else {
        None
    };

    let bans = session.get("bans");
    let (action_ally_bans, action_enemy_bans) = action_bans(session);
    ChampSelectState {
        phase,
        queue: None,
        local_champion_id,
        local_role,
        enemy_lane_champion_id,
        enemy_champion_ids: champion_ids(their_team),
        ally_champion_ids: champion_ids(my_team),
        enemy_ban_ids: merge_ids(
            ban_ids(
                bans.and_then(|b| b.get("theirTeamBans"))
                    .and_then(Value::as_array),
            ),
            action_enemy_bans,
        ),
        ally_ban_ids: merge_ids(
            ban_ids(
                bans.and_then(|b| b.get("myTeamBans"))
                    .and_then(Value::as_array),
            ),
            action_ally_bans,
        ),
        draft_phase: parse_draft_phase(session),
        ally_picks: draft_picks(my_team, local_cell),
        enemy_picks: draft_picks(their_team, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RecommendationSource;

    fn sample_rec() -> Recommendation {
        Recommendation {
            champion_id: 103,
            champion_name: "Ahri".into(),
            role: Role::Mid,
            source: RecommendationSource::Opgg,
            patch: None,
            win_rate: None,
            sample_size: None,
            primary_style_id: 8200,
            sub_style_id: 8300,
            rune_ids: vec![8214, 8226, 8210, 8237, 8347, 8304, 5008, 5008, 5001],
            spell_ids: vec![4, 12],
            starter_item_ids: vec![1056],
            core_item_ids: vec![6655, 3020],
            boots_item_id: None,
            purchase_order_ids: Vec::new(),
            situational_item_ids: vec![3089],
            skill_order: vec!["Q".into(), "W".into(), "E".into()],
            skill_sequence: vec![],
            mode: crate::model::RankedMode::SoloDuo,
            weak_counters: vec![],
            strong_counters: vec![],
            synergies: vec![],
            opgg_url: None,
            coachless_url: None,
            source_note: None,
            variant_label: None,
            off_meta_candidates: Vec::new(),
            fetched_at_unix: 0,
        }
    }

    #[test]
    fn parses_champ_select_session() {
        let session = json!({
            "localPlayerCellId": 2,
            "myTeam": [
                {"cellId": 0, "championId": 266, "assignedPosition": "top"},
                {"cellId": 2, "championId": 0, "championPickIntent": 103, "assignedPosition": "middle"}
            ],
            "theirTeam": [
                {"cellId": 5, "championId": 238, "assignedPosition": "middle"},
                {"cellId": 6, "championId": 0, "assignedPosition": "top"}
            ],
            "bans": {"myTeamBans": [157, 0], "theirTeamBans": [84]}
        });
        let state = parse_champ_select_session(&session, "ChampSelect".into());
        assert_eq!(state.local_champion_id, Some(103));
        assert_eq!(state.local_role, Role::Mid);
        assert_eq!(state.enemy_champion_ids, vec![238]);
        assert_eq!(state.ally_champion_ids, vec![266]);
        assert_eq!(state.ally_ban_ids, vec![157]);
        assert_eq!(state.enemy_ban_ids, vec![84]);
    }

    #[test]
    fn parses_draft_phase_bans_and_picks_with_positions() {
        // Fase de baneos según timer; bans desde acciones completadas.
        let session = json!({
            "localPlayerCellId": 1,
            "timer": {"phase": "BAN_PICK", "adjustedTimeLeftInPhase": 20000},
            "myTeam": [
                {"cellId": 0, "championId": 0, "assignedPosition": "top"},
                {"cellId": 1, "championId": 0, "championPickIntent": 19, "assignedPosition": "jungle"}
            ],
            "theirTeam": [
                {"cellId": 5, "championId": 0, "assignedPosition": "jungle"}
            ],
            "bans": {"myTeamBans": [], "theirTeamBans": [157]},
            "actions": [
                [
                    {"type": "ban", "championId": 84, "completed": true, "isAllyAction": true, "actorCellId": 0},
                    {"type": "ban", "championId": 0, "completed": false, "isAllyAction": true, "actorCellId": 1}
                ],
                [
                    {"type": "pick", "championId": 0, "completed": false, "isAllyAction": true, "actorCellId": 0}
                ]
            ]
        });
        let state = parse_champ_select_session(&session, "ChampSelect".into());
        assert_eq!(state.draft_phase, DraftPhase::Ban);
        assert_eq!(state.ally_ban_ids, vec![84]);
        assert_eq!(state.enemy_ban_ids, vec![157]);
        assert!(state.ally_picks.is_empty());

        // Sin timer claro manda el primer grupo sin completar: picks.
        let session = json!({
            "localPlayerCellId": 2,
            "timer": {"phase": ""},
            "myTeam": [
                {"cellId": 0, "championId": 266, "assignedPosition": "top"},
                {"cellId": 2, "championId": 0, "assignedPosition": "middle"}
            ],
            "theirTeam": [
                {"cellId": 5, "championId": 238, "assignedPosition": "middle"},
                {"cellId": 6, "championId": 64, "assignedPosition": "jungle"}
            ],
            "actions": [
                [{"type": "ban", "championId": 157, "completed": true, "isAllyAction": true}],
                [{"type": "pick", "championId": 266, "completed": true, "isAllyAction": true}],
                [{"type": "pick", "championId": 0, "completed": false, "isAllyAction": true}]
            ]
        });
        let state = parse_champ_select_session(&session, "ChampSelect".into());
        assert_eq!(state.draft_phase, DraftPhase::Pick);
        assert_eq!(state.ally_picks.len(), 1);
        assert_eq!(state.ally_picks[0].role, Role::Top);
        assert!(!state.ally_picks[0].is_local);
        assert_eq!(state.enemy_picks.len(), 2);
        assert_eq!(state.enemy_lane_champion_id, Some(238));

        // Todo completado: draft cerrado.
        let session = json!({
            "timer": {"phase": "FINALIZATION"},
            "actions": [[{"type": "pick", "championId": 103, "completed": true, "isAllyAction": true}]]
        });
        assert_eq!(parse_draft_phase(&session), DraftPhase::Finalization);
        let session = json!({
            "actions": [[{"type": "pick", "championId": 103, "completed": true, "isAllyAction": true}]]
        });
        assert_eq!(parse_draft_phase(&session), DraftPhase::Finalization);
        assert_eq!(parse_draft_phase(&json!({})), DraftPhase::Unknown);
    }

    #[test]
    fn rune_page_payload_shape() {
        let payload = rune_page_payload(&sample_rec());
        assert_eq!(payload["name"], json!("RC · Ahri MID"));
        assert_eq!(payload["primaryStyleId"], json!(8200));
        assert_eq!(payload["subStyleId"], json!(8300));
        assert_eq!(payload["selectedPerkIds"].as_array().unwrap().len(), 9);
        assert_eq!(payload["current"], json!(true));
    }

    #[test]
    fn merge_preserves_user_item_sets() {
        let current = json!({
            "itemSets": [
                {"title": "Mi set de Ahri", "blocks": []},
                {"title": "Rift Companion", "blocks": [{"type": "viejo", "items": []}]},
                {"title": "ARAM locura", "blocks": []}
            ],
            "timestamp": 123
        });
        let merged = merge_item_sets(&current, &sample_rec());
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0]["title"], json!("Mi set de Ahri"));
        assert_eq!(merged[1]["title"], json!("ARAM locura"));
        assert_eq!(
            merged[2]["title"],
            json!("Rift Companion · Ahri Central · OP.GG")
        );
        assert_eq!(merged[2]["associatedChampions"], json!([103]));
        let blocks = merged[2]["blocks"].as_array().unwrap();
        // Bloques en orden de compra: las botas (3020, en el núcleo de
        // la muestra legada) van tras el primer objeto, no al final.
        let titles: Vec<&str> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(
            titles,
            vec!["Inicio", "Primer objeto", "Botas", "Situacionales"]
        );
        assert_eq!(blocks[1]["items"][0]["id"], json!("6655"));
        assert_eq!(blocks[2]["items"][0]["id"], json!("3020"));

        // Con componentes (v0.14): un bloque tras Inicio, sin
        // duplicar lo que ya está en Inicio o en la secuencia.
        let payload = item_set_payload_with_components(&sample_rec(), &[3802, 1026, 1001, 6655]);
        let blocks = payload["blocks"].as_array().unwrap();
        let titles: Vec<&str> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(
            titles,
            vec![
                "Inicio",
                "Componentes",
                "Primer objeto",
                "Botas",
                "Situacionales"
            ]
        );
        let component_ids: Vec<&str> = blocks[1]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(component_ids, vec!["3802", "1026", "1001"]);
    }
    #[test]
    fn managed_names_carry_champion_role_and_source_within_limit() {
        let mut rec = sample_rec();
        rec.champion_name = "Warwick".into();
        rec.role = Role::Jungle;
        assert_eq!(rune_page_name(&rec), "RC · Warwick JG");
        assert_eq!(
            item_set_title(&rec),
            "Rift Companion · Warwick Jungla · OP.GG"
        );

        // Campeón largo: se recorta para no pasar de 22 caracteres.
        rec.champion_name = "Nunu y Willump".into();
        rec.role = Role::Support;
        let name = rune_page_name(&rec);
        assert!(name.chars().count() <= RUNE_PAGE_NAME_MAX, "{name}");
        assert!(name.starts_with("RC · Nunu"));
        assert!(name.ends_with(" SUP"));

        // Fuente local etiquetada en el item set.
        rec.source = RecommendationSource::Local;
        assert!(item_set_title(&rec).ends_with("· Local"));

        // Variantes (v0.8): sufijo corto en la página, título completo
        // en el item set, y el límite de 22 se sigue respetando.
        rec.champion_name = "Warwick".into();
        rec.role = Role::Jungle;
        rec.source = RecommendationSource::Opgg;
        rec.variant_label = Some("Contra este equipo".into());
        assert_eq!(rune_page_name(&rec), "RC · Warwick JG VS");
        assert_eq!(
            item_set_title(&rec),
            "Rift Companion · Warwick Jungla · OP.GG · Contra este equipo"
        );
        rec.variant_label = Some("Mayor winrate".into());
        assert_eq!(rune_page_name(&rec), "RC · Warwick JG WR");
        rec.variant_label = Some("Experimental".into());
        assert_eq!(rune_page_name(&rec), "RC · Warwick JG EXP");
        assert_eq!(
            item_set_title(&rec),
            "Rift Companion · Warwick Jungla · OP.GG · Experimental"
        );
        rec.variant_label = Some("Challenger".into());
        assert_eq!(rune_page_name(&rec), "RC · Warwick JG CH");
        assert_eq!(
            item_set_title(&rec),
            "Rift Companion · Warwick Jungla · OP.GG · Challenger"
        );
        rec.variant_label = Some("Mayor winrate".into());
        rec.champion_name = "Nunu y Willump".into();
        rec.role = Role::Support;
        let name = rune_page_name(&rec);
        assert!(name.chars().count() <= RUNE_PAGE_NAME_MAX, "{name}");
        assert!(name.ends_with(" SUP WR"), "{name}");

        // Identificación de la gestionada: nueva y legada, no las del usuario.
        assert!(is_managed_rune_page_name("RC · Warwick JG"));
        assert!(is_managed_rune_page_name("Rift Companion"));
        assert!(!is_managed_rune_page_name("Mi página de Warwick"));
        assert!(is_managed_item_set_title(
            "Rift Companion · Ahri Central · Local"
        ));
        assert!(is_managed_item_set_title("Rift Companion"));
        assert!(!is_managed_item_set_title("Rift Companion personal"));
    }

    #[test]
    fn merge_replaces_legacy_and_new_managed_sets_only() {
        let current = json!({
            "itemSets": [
                {"title": "Rift Companion", "blocks": []},
                {"title": "Rift Companion · Warwick Jungla · OP.GG", "blocks": []},
                {"title": "Mi set", "blocks": []}
            ],
            "timestamp": 1
        });
        let merged = merge_item_sets(&current, &sample_rec());
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["title"], json!("Mi set"));
        assert_eq!(
            merged[1]["title"],
            json!("Rift Companion · Ahri Central · OP.GG")
        );
    }

    #[test]
    fn parses_queues_from_gameflow_and_lobby() {
        let solo = json!({"gameData": {"queue": {"id": 420, "name": "Ranked Solo/Duo"}}});
        let queue = parse_gameflow_queue(&solo).unwrap();
        assert_eq!(queue.ranked_mode(), Some(crate::model::RankedMode::SoloDuo));

        let flex = json!({"gameData": {"queue": {"id": 440, "name": "Ranked Flex"}}});
        assert_eq!(
            parse_gameflow_queue(&flex).unwrap().ranked_mode(),
            Some(crate::model::RankedMode::Flex)
        );

        let aram = json!({"gameData": {"queue": {"id": 450, "name": "ARAM"}}});
        let queue = parse_gameflow_queue(&aram).unwrap();
        assert!(!queue.is_ranked());
        assert_eq!(queue.display_name(), "ARAM");

        let normal = json!({"gameConfig": {"queueId": 400, "mapId": 11}});
        let queue = parse_lobby_queue(&normal).unwrap();
        assert!(!queue.is_ranked());
        assert_eq!(queue.display_name(), "Normal (reclutamiento)");

        // Sin cola en menús: gameflow sin queue o id 0 sin nombre.
        assert!(parse_gameflow_queue(&json!({"gameData": {}})).is_none());
        assert!(parse_gameflow_queue(&json!({"gameData": {"queue": {"id": 0}}})).is_none());
    }

    #[test]
    fn parses_current_summoner_and_region() {
        let summoner = parse_current_summoner(&json!({
            "gameName": "Jugador", "tagLine": "EUW", "puuid": "abc",
            "summonerId": 123, "displayName": "Jugador"
        }))
        .unwrap();
        assert_eq!(summoner.game_name, "Jugador");
        assert_eq!(summoner.tag_line, "EUW");
        assert_eq!(summoner.puuid.as_deref(), Some("abc"));

        let region = parse_region_locale(&json!({"region": "EUW", "locale": "es_ES"}));
        assert_eq!(region.as_deref(), Some("EUW"));
        assert!(parse_region_locale(&json!({})).is_none());
    }

    #[test]
    fn parses_end_of_game_local_player() {
        let summary = parse_end_of_game(&json!({
            "gameLength": 1800,
            "localPlayer": {"summonerName": "Jugador"},
            "teams": [
                {"teamId": 100, "isWinningTeam": true, "players": [
                    {"summonerName": "Otro", "championId": 103, "stats": {"CHAMPIONS_KILLED": 2}},
                    {"summonerName": "Jugador", "championId": 19, "championName": "Warwick",
                     "stats": {
                        "WIN": 1, "CHAMPIONS_KILLED": 8, "NUM_DEATHS": 3, "ASSISTS": 11,
                        "MINIONS_KILLED": 40, "NEUTRAL_MINIONS_KILLED": 160,
                        "TOTAL_DAMAGE_DEALT_TO_CHAMPIONS": 21000,
                        "ITEM0": 6631, "ITEM1": 3153, "ITEM2": 0, "ITEM6": 3364
                     }}
                ]},
                {"teamId": 200, "isWinningTeam": false, "players": []}
            ]
        }))
        .unwrap();
        assert_eq!(summary.champion_id, Some(19));
        assert_eq!(summary.win, Some(true));
        assert_eq!(summary.kills, 8);
        assert_eq!(summary.cs(), 200);
        assert!((summary.cs_per_min().unwrap() - 200.0 / 30.0).abs() < 0.01);
        assert_eq!(summary.item_ids, vec![6631, 3153, 3364]);

        // Sin tu fila no hay resumen (la tarjeta se omite).
        assert!(parse_end_of_game(&json!({"teams": []})).is_none());
        assert!(parse_end_of_game(&json!({})).is_none());
    }

    #[test]
    fn ranked_gate_blocks_non_ranked_and_allows_manual_outside_game() {
        use crate::model::{ranked_gate, QueueInfo, RankedGate, RankedMode};
        let aram = QueueInfo::new(Some(450), Some("ARAM".into()));
        // En selección ARAM: bloqueado, no se pide recomendación.
        match ranked_gate("ChampSelect", Some(&aram)) {
            RankedGate::Blocked(message) => {
                assert!(message.contains("Solo Rankeds"));
                assert!(message.contains("ARAM"));
            }
            other => panic!("esperado Blocked, fue {other:?}"),
        }
        // En sala normal también manda el aviso.
        let normal = QueueInfo::new(Some(400), None);
        assert!(matches!(
            ranked_gate("Lobby", Some(&normal)),
            RankedGate::Blocked(_)
        ));
        // Ranked confirmada: permitido con su modo.
        let flex = QueueInfo::new(Some(440), None);
        assert_eq!(
            ranked_gate("ChampSelect", Some(&flex)),
            RankedGate::Ranked(RankedMode::Flex)
        );
        // Fuera de partida: manual usable aunque la última cola fuera ARAM.
        assert_eq!(ranked_gate("None", Some(&aram)), RankedGate::Manual);
        assert_eq!(ranked_gate("EndOfGame", Some(&aram)), RankedGate::Manual);
        // Selección sin cola confirmable: no se asume ranked.
        assert!(matches!(
            ranked_gate("ChampSelect", None),
            RankedGate::Blocked(_)
        ));
    }
}
