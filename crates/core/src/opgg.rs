use crate::datadragon::{DataDragon, DEFAULT_SHARDS};
use crate::error::{CoreError, CoreResult};
use crate::model::{
    normalize_name, now_unix, ChampionRef, Recommendation, RecommendationSource, Role,
};
use serde_json::{json, Value};
use std::time::Duration;

pub const OPGG_MCP_ENDPOINT: &str = "https://mcp-api.op.gg/mcp";

/// Cliente MCP (Streamable HTTP) para el servidor oficial de OP.GG.
/// Solo hace consultas ocasionales; la caché evita repetirlas.
pub struct OpggClient {
    http: reqwest::Client,
    endpoint: String,
    session_id: Option<String>,
    next_id: u64,
    initialized: bool,
    tool_schema: Option<Value>,
}

impl OpggClient {
    pub fn new() -> CoreResult<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent("rift-companion/0.1 (personal use)")
                .build()?,
            endpoint: OPGG_MCP_ENDPOINT.to_string(),
            session_id: None,
            next_id: 1,
            initialized: false,
            tool_schema: None,
        })
    }

    async fn rpc(&mut self, method: &str, params: Value) -> CoreResult<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut request = self
            .http
            .post(&self.endpoint)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-03-26")
            .json(&body);
        if let Some(session) = &self.session_id {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = request.send().await?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session_id = Some(session.to_string());
        }
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(CoreError::Http {
                context: "OP.GG MCP".into(),
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let message = parse_mcp_body(&text)?;
        if let Some(error) = message.get("error") {
            return Err(CoreError::msg(format!("OP.GG MCP: {error}")));
        }
        message
            .get("result")
            .cloned()
            .ok_or_else(|| CoreError::msg("OP.GG MCP: respuesta sin result"))
    }

    async fn notify_initialized(&mut self) {
        let body = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let mut request = self
            .http
            .post(&self.endpoint)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-03-26")
            .json(&body);
        if let Some(session) = &self.session_id {
            request = request.header("Mcp-Session-Id", session);
        }
        let _ = request.send().await;
    }

    async fn ensure_initialized(&mut self) -> CoreResult<()> {
        if self.initialized {
            return Ok(());
        }
        self.rpc(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "rift-companion", "version": "0.1.0"}
            }),
        )
        .await?;
        self.notify_initialized().await;
        self.initialized = true;
        Ok(())
    }

    /// Inspecciona tools/list para conocer los enums reales de la herramienta.
    async fn champion_tool_schema(&mut self) -> Option<Value> {
        if self.tool_schema.is_none() {
            if let Ok(result) = self.rpc("tools/list", json!({})).await {
                if let Some(tools) = result.get("tools").and_then(Value::as_array) {
                    self.tool_schema = tools
                        .iter()
                        .find(|t| {
                            t.get("name").and_then(Value::as_str)
                                == Some("lol_get_champion_analysis")
                        })
                        .and_then(|t| t.get("inputSchema").cloned());
                }
            }
        }
        self.tool_schema.clone()
    }

    pub async fn champion_analysis(
        &mut self,
        champion: &ChampionRef,
        role: Role,
        dd: &DataDragon,
    ) -> CoreResult<Recommendation> {
        self.ensure_initialized().await?;
        let schema = self.champion_tool_schema().await;
        let position = pick_enum(&schema, "position", role.opgg_candidates());
        let game_mode = pick_enum(
            &schema,
            "game_mode",
            &[
                "ranked",
                "solo_ranked",
                "ranked_solo",
                "soloq",
                "solo",
                "RANKED",
                "SOLO_RANKED",
            ],
        );
        let lang = pick_enum(&schema, "lang", &["en_US", "en", "es_ES", "es"]);

        let result = self
            .rpc(
                "tools/call",
                json!({
                    "name": "lol_get_champion_analysis",
                    "arguments": {
                        "champion": champion.name,
                        "position": position,
                        "game_mode": game_mode,
                        "lang": lang,
                        "desired_output_fields": [
                            "data",
                            "data.summary",
                            "data.summary.{win_rate,pick_rate,ban_rate,games,patch,version}",
                            "data.runes",
                            "data.rune_builds",
                            "data.items",
                            "data.item_builds",
                            "data.core_items",
                            "data.starter_items",
                            "data.situational_items",
                            "data.spells",
                            "data.summoner_spells",
                            "data.skills",
                            "data.skill_order",
                            "data.weak_counters",
                            "runes",
                            "items",
                            "spells",
                            "skill_order",
                            "win_rate",
                            "patch"
                        ]
                    }
                }),
            )
            .await?;

        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(CoreError::msg(format!(
                "OP.GG MCP devolvió un error: {}",
                extract_text(&result).unwrap_or_default()
            )));
        }
        let payload = extract_tool_payload(&result);
        map_opgg_recommendation(&payload, champion, role, dd)
    }
}

fn pick_enum(schema: &Option<Value>, property: &str, candidates: &[&str]) -> String {
    if let Some(values) = schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get(property))
        .and_then(|p| p.get("enum"))
        .and_then(Value::as_array)
    {
        let allowed: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
        for candidate in candidates {
            if allowed.contains(candidate) {
                return candidate.to_string();
            }
        }
        // Comparación sin distinguir mayúsculas ni separadores.
        for candidate in candidates {
            if let Some(found) = allowed
                .iter()
                .find(|a| normalize_name(a) == normalize_name(candidate))
            {
                return found.to_string();
            }
        }
        if let Some(first) = allowed.first() {
            return first.to_string();
        }
    }
    candidates[0].to_string()
}

/// Parsea el cuerpo de una respuesta MCP: JSON directo o flujo SSE.
pub fn parse_mcp_body(body: &str) -> CoreResult<Value> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return Ok(serde_json::from_str(trimmed)?);
    }
    let mut last: Option<Value> = None;
    for line in body.lines() {
        let line = line.trim();
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(data) {
                // Preferimos el mensaje con result/error frente a notificaciones.
                if value.get("result").is_some() || value.get("error").is_some() || last.is_none() {
                    last = Some(value);
                }
            }
        }
    }
    last.ok_or_else(|| CoreError::msg("OP.GG MCP: respuesta no reconocida (ni JSON ni SSE)"))
}

fn extract_text(result: &Value) -> Option<String> {
    result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find_map(|item| item.get("text").and_then(Value::as_str).map(str::to_string))
        })
}

/// Extrae la carga útil de un resultado tools/call.
pub fn extract_tool_payload(result: &Value) -> Value {
    if let Some(structured) = result.get("structuredContent") {
        return structured.clone();
    }
    if let Some(text) = extract_text(result) {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            return value;
        }
    }
    result.clone()
}

#[derive(Default)]
struct Found {
    rune_sequences: Vec<Vec<i64>>,
    spell_sequences: Vec<Vec<i64>>,
    starter_items: Vec<i64>,
    core_items: Vec<i64>,
    situational_items: Vec<i64>,
    skill_order: Vec<String>,
    primary_style: Option<i64>,
    sub_style: Option<i64>,
    win_rate: Option<(usize, f64)>,
    sample_size: Option<(usize, u64)>,
    patch: Option<String>,
}

fn entry_id(entry: &Value, by_name: &dyn Fn(&str) -> Option<i64>) -> Option<i64> {
    match entry {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok().or_else(|| by_name(s)),
        Value::Object(map) => {
            for key in ["id", "item_id", "rune_id", "perk_id", "spell_id", "key"] {
                if let Some(value) = map.get(key) {
                    if let Some(id) = entry_id(value, by_name) {
                        return Some(id);
                    }
                }
            }
            for key in ["name", "rune_name", "item_name", "spell_name", "title"] {
                if let Some(name) = map.get(key).and_then(Value::as_str) {
                    if let Some(id) = by_name(name) {
                        return Some(id);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_id_array(
    array: &[Value],
    by_name: &dyn Fn(&str) -> Option<i64>,
    is_valid: impl Fn(i64) -> bool,
) -> Vec<i64> {
    array
        .iter()
        .filter_map(|entry| entry_id(entry, by_name))
        .filter(|id| is_valid(*id))
        .collect()
}

fn parse_skill_value(value: &Value) -> Vec<String> {
    let mut letters: Vec<String> = Vec::new();
    let mut push = |letter: &str| {
        let letter = letter.to_ascii_uppercase();
        if ["Q", "W", "E", "R"].contains(&letter.as_str()) && !letters.contains(&letter) {
            letters.push(letter);
        }
    };
    match value {
        Value::String(s) => {
            for ch in s.chars() {
                push(&ch.to_string());
            }
        }
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::String(s) => {
                        for ch in s.chars() {
                            push(&ch.to_string());
                        }
                    }
                    Value::Object(map) => {
                        for key in ["key", "skill", "name", "ability"] {
                            if let Some(s) = map.get(key).and_then(Value::as_str) {
                                push(s.trim());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    letters
}

fn walk(value: &Value, context: &str, depth: usize, dd: &DataDragon, found: &mut Found) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let normalized = normalize_name(key);
                match normalized.as_str() {
                    "winrate" => {
                        if let Some(rate) = child.as_f64() {
                            let rate = if rate > 1.0 { rate / 100.0 } else { rate };
                            if (0.0..=1.0).contains(&rate)
                                && found.win_rate.map(|(d, _)| depth < d).unwrap_or(true)
                            {
                                found.win_rate = Some((depth, rate));
                            }
                        }
                    }
                    "games" | "sample" | "samplesize" | "playcount" | "totalgames" => {
                        if let Some(n) = child.as_u64() {
                            if found.sample_size.map(|(d, _)| depth < d).unwrap_or(true) {
                                found.sample_size = Some((depth, n));
                            }
                        }
                    }
                    "patch" | "version" | "gameversion" => {
                        if found.patch.is_none() {
                            if let Some(s) = child.as_str() {
                                found.patch = Some(s.to_string());
                            }
                        }
                    }
                    "primarystyle" | "primarystyleid" | "mainstyle" | "mainrune"
                        if found.primary_style.is_none() =>
                    {
                        found.primary_style = entry_id(child, &|name| dd.style_id_by_name(name));
                    }
                    "substyle" | "substyleid" | "secondarystyle" | "subrune"
                        if found.sub_style.is_none() =>
                    {
                        found.sub_style = entry_id(child, &|name| dd.style_id_by_name(name));
                    }
                    _ => {}
                }
                if (normalized.contains("skill") || normalized.contains("ability"))
                    && found.skill_order.is_empty()
                {
                    let parsed = parse_skill_value(child);
                    if parsed.len() >= 3 {
                        found.skill_order = parsed;
                    }
                }
                walk(child, &normalized, depth + 1, dd, found);
            }
        }
        Value::Array(items) => {
            let is_runes = (context.contains("rune") || context.contains("perk"))
                && !context.contains("style");
            let is_spells = context.contains("spell") || context.contains("summoner");
            let is_items = context.contains("item")
                || context.contains("build")
                || context.contains("core")
                || context.contains("starter")
                || context.contains("situational");
            if is_runes {
                let ids = parse_id_array(items, &|n| dd.rune_id_by_name(n), |id| dd.is_rune(id));
                if ids.len() >= 6 {
                    found.rune_sequences.push(ids);
                }
            } else if is_spells {
                let ids = parse_id_array(items, &|n| dd.spell_id_by_name(n), |id| dd.is_spell(id));
                if ids.len() >= 2 {
                    found.spell_sequences.push(ids);
                }
            } else if is_items {
                let ids = parse_id_array(items, &|n| dd.item_id_by_name(n), |id| dd.is_item(id));
                if !ids.is_empty() {
                    let target = if context.contains("starter") || context.contains("initial") {
                        &mut found.starter_items
                    } else if context.contains("situational") || context.contains("optional") {
                        &mut found.situational_items
                    } else {
                        &mut found.core_items
                    };
                    for id in ids {
                        if !target.contains(&id) {
                            target.push(id);
                        }
                    }
                }
            }
            for item in items {
                walk(item, context, depth + 1, dd, found);
            }
        }
        _ => {}
    }
}

fn default_spells(role: Role) -> Vec<i64> {
    match role {
        Role::Jungle => vec![4, 11], // Flash + Smite
        Role::Adc => vec![4, 7],     // Flash + Heal
        Role::Support => vec![4, 3], // Flash + Exhaust
        _ => vec![4, 12],            // Flash + Teleport
    }
}

/// Mapeador tolerante: el esquema exacto de OP.GG no está documentado,
/// así que se busca recursivamente por claves plausibles y se resuelven
/// nombres a IDs con Data Dragon. Todo ID resultante se valida.
pub fn map_opgg_recommendation(
    payload: &Value,
    champion: &ChampionRef,
    role: Role,
    dd: &DataDragon,
) -> CoreResult<Recommendation> {
    let mut found = Found::default();
    walk(payload, "", 0, dd, &mut found);

    // Secuencia de runas: preferimos 9 IDs, luego la más larga.
    found.rune_sequences.sort_by_key(|seq| {
        (
            std::cmp::Reverse(seq.len() >= 9),
            std::cmp::Reverse(seq.len()),
        )
    });
    let mut rune_ids = found.rune_sequences.into_iter().next().ok_or_else(|| {
        CoreError::msg("OP.GG: no se encontró una página de runas reconocible en la respuesta")
    })?;
    rune_ids.truncate(9);
    if rune_ids.len() == 6 {
        rune_ids.extend(DEFAULT_SHARDS);
    }
    if rune_ids.len() != 9 {
        return Err(CoreError::msg(format!(
            "OP.GG: página de runas incompleta ({} IDs)",
            rune_ids.len()
        )));
    }

    let primary_style_id = found
        .primary_style
        .or_else(|| dd.style_of_rune(rune_ids[0]))
        .ok_or_else(|| CoreError::msg("OP.GG: no se pudo determinar la rama principal"))?;
    let sub_style_id = found
        .sub_style
        .filter(|id| *id != primary_style_id)
        .or_else(|| dd.style_of_rune(rune_ids[4]))
        .filter(|id| *id != primary_style_id)
        .ok_or_else(|| CoreError::msg("OP.GG: no se pudo determinar la rama secundaria"))?;

    let spell_ids = found
        .spell_sequences
        .into_iter()
        .find_map(|seq| {
            let mut pair: Vec<i64> = Vec::new();
            for id in seq {
                if !pair.contains(&id) {
                    pair.push(id);
                }
                if pair.len() == 2 {
                    break;
                }
            }
            if pair.len() == 2 {
                Some(pair)
            } else {
                None
            }
        })
        .unwrap_or_else(|| default_spells(role));

    if found.core_items.is_empty() && found.starter_items.is_empty() {
        return Err(CoreError::msg(
            "OP.GG: no se encontraron objetos reconocibles en la respuesta",
        ));
    }

    let rec = Recommendation {
        champion_id: champion.id,
        champion_name: champion.name.clone(),
        role,
        source: RecommendationSource::Opgg,
        patch: found.patch,
        win_rate: found.win_rate.map(|(_, rate)| rate),
        sample_size: found.sample_size.map(|(_, n)| n),
        primary_style_id,
        sub_style_id,
        rune_ids,
        spell_ids,
        starter_item_ids: found.starter_items,
        core_item_ids: found.core_items,
        situational_item_ids: found.situational_items,
        skill_order: found.skill_order,
        fetched_at_unix: now_unix(),
    };
    dd.validate(&rec)?;
    Ok(rec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_sse_body() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n\n";
        let value = parse_mcp_body(body).unwrap();
        assert_eq!(value["result"]["ok"], json!(true));
    }

    #[test]
    fn parses_plain_json_body() {
        let value = parse_mcp_body(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).unwrap();
        assert!(value.get("result").is_some());
    }

    fn dd_fixture() -> DataDragon {
        DataDragon::from_json(
            "15.1.1".into(),
            &json!({"data": {"Ahri": {"key": "103", "name": "Ahri"}}}),
            &json!({"data": {
                "1056": {"name": "Doran's Ring"},
                "6655": {"name": "Luden's Companion"},
                "3020": {"name": "Sorcerer's Shoes"},
                "3089": {"name": "Rabadon's Deathcap"}
            }}),
            &json!([
                {"id": 8200, "name": "Sorcery", "icon": "a.png", "slots": [{"runes": [
                    {"id": 8214, "name": "Summon Aery", "icon": "a.png"},
                    {"id": 8226, "name": "Manaflow Band", "icon": "a.png"},
                    {"id": 8210, "name": "Transcendence", "icon": "a.png"},
                    {"id": 8237, "name": "Scorch", "icon": "a.png"}
                ]}]},
                {"id": 8300, "name": "Inspiration", "icon": "b.png", "slots": [{"runes": [
                    {"id": 8347, "name": "Cosmic Insight", "icon": "b.png"},
                    {"id": 8304, "name": "Biscuit Delivery", "icon": "b.png"}
                ]}]}
            ]),
            &json!({"data": {
                "SummonerFlash": {"key": "4", "name": "Flash"},
                "SummonerTeleport": {"key": "12", "name": "Teleport"}
            }}),
        )
        .unwrap()
    }

    #[test]
    fn maps_plausible_opgg_payload() {
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        // Forma plausible con nombres en vez de IDs y anidamiento data.*.
        let payload = json!({
            "data": {
                "summary": {"win_rate": 52.4, "games": 12345, "patch": "15.1"},
                "runes": {
                    "primary_style": "Sorcery",
                    "sub_style": "Inspiration",
                    "rune_ids": ["Summon Aery", "Manaflow Band", "Transcendence", "Scorch",
                                 "Cosmic Insight", "Biscuit Delivery"]
                },
                "starter_items": [{"name": "Doran's Ring"}],
                "core_items": [{"id": 6655}, {"name": "Sorcerer's Shoes"}],
                "situational_items": [3089],
                "summoner_spells": ["Flash", "Teleport"],
                "skill_order": "Q > W > E"
            }
        });
        let rec = map_opgg_recommendation(&payload, &champion, Role::Mid, &dd).unwrap();
        assert_eq!(rec.primary_style_id, 8200);
        assert_eq!(rec.sub_style_id, 8300);
        assert_eq!(rec.rune_ids.len(), 9);
        assert_eq!(rec.rune_ids[0], 8214);
        assert_eq!(rec.spell_ids, vec![4, 12]);
        assert_eq!(rec.starter_item_ids, vec![1056]);
        assert_eq!(rec.core_item_ids, vec![6655, 3020]);
        assert_eq!(rec.situational_item_ids, vec![3089]);
        assert_eq!(rec.skill_order, vec!["Q", "W", "E"]);
        assert!((rec.win_rate.unwrap() - 0.524).abs() < 0.001);
        assert_eq!(rec.sample_size, Some(12345));
    }

    #[test]
    fn rejects_payload_without_runes() {
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let payload = json!({"data": {"summary": {"win_rate": 50.0}}});
        assert!(map_opgg_recommendation(&payload, &champion, Role::Mid, &dd).is_err());
    }
}
