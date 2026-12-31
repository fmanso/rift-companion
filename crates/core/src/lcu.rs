use crate::error::{CoreError, CoreResult};
use crate::lockfile::Lockfile;
use crate::model::{ApplyReport, ChampSelectState, QueueInfo, Recommendation, Role};
use serde_json::{json, Value};
use std::time::Duration;

pub const RUNE_PAGE_NAME: &str = "Rift Companion";
pub const ITEM_SET_TITLE: &str = "Rift Companion";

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

    /// Aplica runas, hechizos e item set, informando de cada parte.
    /// Nunca borra páginas ni sets del usuario.
    pub async fn apply(&self, rec: &Recommendation) -> ApplyReport {
        let mut report = ApplyReport::default();

        match self.apply_rune_page(rec).await {
            Ok(message) => report.push_ok("Runas", message),
            Err(e) => report.push_err("Runas", e.to_string()),
        }
        match self.apply_spells(rec).await {
            Ok(message) => report.push_ok("Hechizos", message),
            Err(e) => report.push_err("Hechizos", e.to_string()),
        }
        match self.apply_item_set(rec).await {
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
                if page.get("name").and_then(Value::as_str) == Some(RUNE_PAGE_NAME) {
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
                Ok(format!("página «{RUNE_PAGE_NAME}» actualizada"))
            }
            None => match self
                .request(reqwest::Method::POST, "/lol-perks/v1/pages", Some(payload))
                .await
            {
                Ok(_) => Ok(format!("página «{RUNE_PAGE_NAME}» creada")),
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

    async fn apply_item_set(&self, rec: &Recommendation) -> CoreResult<String> {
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

        let merged = merge_item_sets(&current, rec);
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
        Ok(format!("item set «{ITEM_SET_TITLE}» guardado"))
    }
}

pub fn rune_page_payload(rec: &Recommendation) -> Value {
    json!({
        "name": RUNE_PAGE_NAME,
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
    let mut blocks = Vec::new();
    if !rec.starter_item_ids.is_empty() {
        blocks.push(item_block("Iniciales", &rec.starter_item_ids));
    }
    if !rec.core_item_ids.is_empty() {
        blocks.push(item_block("Núcleo", &rec.core_item_ids));
    }
    if !rec.situational_item_ids.is_empty() {
        blocks.push(item_block("Situacionales", &rec.situational_item_ids));
    }
    json!({
        "title": ITEM_SET_TITLE,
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
    let mut sets: Vec<Value> = current
        .get("itemSets")
        .and_then(Value::as_array)
        .map(|sets| {
            sets.iter()
                .filter(|set| set.get("title").and_then(Value::as_str) != Some(ITEM_SET_TITLE))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    sets.push(item_set_payload(rec));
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
    ChampSelectState {
        phase,
        queue: None,
        local_champion_id,
        local_role,
        enemy_lane_champion_id,
        enemy_champion_ids: champion_ids(their_team),
        ally_champion_ids: champion_ids(my_team),
        enemy_ban_ids: ban_ids(
            bans.and_then(|b| b.get("theirTeamBans"))
                .and_then(Value::as_array),
        ),
        ally_ban_ids: ban_ids(
            bans.and_then(|b| b.get("myTeamBans"))
                .and_then(Value::as_array),
        ),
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
            situational_item_ids: vec![3089],
            skill_order: vec!["Q".into(), "W".into(), "E".into()],
            skill_sequence: vec![],
            mode: crate::model::RankedMode::SoloDuo,
            weak_counters: vec![],
            strong_counters: vec![],
            synergies: vec![],
            opgg_url: None,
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
    fn rune_page_payload_shape() {
        let payload = rune_page_payload(&sample_rec());
        assert_eq!(payload["name"], json!(RUNE_PAGE_NAME));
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
        assert_eq!(merged[2]["title"], json!(ITEM_SET_TITLE));
        assert_eq!(merged[2]["associatedChampions"], json!([103]));
        let blocks = merged[2]["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1]["items"][0]["id"], json!("6655"));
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
