use crate::datadragon::{DataDragon, DEFAULT_SHARDS};
use crate::error::{CoreError, CoreResult};
use crate::meta::{parse_lane_meta, LaneMeta};
use crate::model::{
    normalize_name, now_unix, patch_of_version, ChampionRef, CounterEntry, OffMetaCandidate,
    RankedMode, Recommendation, RecommendationSource, Role, SynergyEntry,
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
    tool_schemas: std::collections::HashMap<String, Value>,
}

impl OpggClient {
    pub fn new() -> CoreResult<Self> {
        Self::with_endpoint(OPGG_MCP_ENDPOINT.to_string())
    }

    /// Cliente contra otro endpoint MCP (tests de degradación con un
    /// endpoint muerto; la app usa siempre [`OPGG_MCP_ENDPOINT`]).
    pub fn with_endpoint(endpoint: String) -> CoreResult<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(20))
                .user_agent("rift-companion/0.9 (personal use)")
                .build()?,
            endpoint,
            session_id: None,
            next_id: 1,
            initialized: false,
            tool_schemas: Default::default(),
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
        if std::env::var_os("RIFT_DEBUG_OPGG").is_some() {
            eprintln!("rpc {method} ...");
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
                "clientInfo": {"name": "rift-companion", "version": "0.9.0"}
            }),
        )
        .await?;
        self.notify_initialized().await;
        self.initialized = true;
        Ok(())
    }

    /// Inspecciona tools/list para conocer las herramientas reales y
    /// sus enums. Si el servidor cambia o una herramienta desaparece,
    /// se degrada con gracia: el llamante decide el mensaje.
    async fn tool_schema(&mut self, name: &str) -> Option<Value> {
        if self.tool_schemas.is_empty() {
            if let Ok(result) = self.rpc("tools/list", json!({})).await {
                if let Some(tools) = result.get("tools").and_then(Value::as_array) {
                    for tool in tools {
                        if let (Some(tool_name), Some(schema)) = (
                            tool.get("name").and_then(Value::as_str),
                            tool.get("inputSchema"),
                        ) {
                            self.tool_schemas
                                .insert(tool_name.to_string(), schema.clone());
                        }
                    }
                }
            }
        }
        self.tool_schemas.get(name).cloned()
    }

    async fn champion_tool_schema(&mut self) -> Option<Value> {
        self.tool_schema("lol_get_champion_analysis").await
    }

    /// Tier list de un carril (v0.9) vía `lol_list_lane_meta_champions`.
    /// Descubrimiento defensivo: si la herramienta no está en
    /// tools/list, error claro y la app sigue sin meta.
    pub async fn lane_meta(&mut self, role: Role, dd: &DataDragon) -> CoreResult<LaneMeta> {
        self.ensure_initialized().await?;
        let schema = self.tool_schema("lol_list_lane_meta_champions").await;
        if schema.is_none() && !self.tool_schemas.is_empty() {
            return Err(CoreError::msg(
                "OP.GG MCP ya no ofrece la tier list de carril                  (lol_list_lane_meta_champions no está en tools/list)",
            ));
        }
        let position = pick_enum(&schema, "position", role.opgg_candidates());
        let lang = pick_enum(&schema, "lang", &["en_US", "en", "es_ES", "es"]);
        let result = self
            .rpc(
                "tools/call",
                json!({
                    "name": "lol_list_lane_meta_champions",
                    "arguments": {
                        "position": position,
                        "lang": lang,
                        "desired_output_fields": ["data"],
                        "client_app": "Rift Companion 0.9",
                        "user_intent": "Show lane meta tiers for the user champion pool"
                    }
                }),
            )
            .await?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(CoreError::msg(format!(
                "OP.GG MCP devolvió un error en la tier list: {}",
                extract_text(&result).unwrap_or_default()
            )));
        }
        let payload = extract_tool_payload(&result);
        parse_lane_meta(&payload, role, patch_of_version(&dd.version), dd).ok_or_else(|| {
            CoreError::msg("OP.GG: tier list sin campeones reconocibles en la respuesta")
        })
    }

    pub async fn champion_analysis(
        &mut self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
        dd: &DataDragon,
    ) -> CoreResult<Recommendation> {
        self.champion_analysis_tier(champion, role, mode, None, dd)
            .await
    }

    /// Análisis filtrado por tier (v0.17): `tier=Some("challenger")`
    /// pide la build de Challenger; `None` omite el parámetro y
    /// OP.GG agrega todos los tiers (la principal). Si el schema de
    /// la herramienta declara un enum de tiers sin el pedido, error
    /// claro en vez de pedir otro tier en silencio.
    pub async fn champion_analysis_tier(
        &mut self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
        tier: Option<&str>,
        dd: &DataDragon,
    ) -> CoreResult<Recommendation> {
        self.ensure_initialized().await?;
        let schema = self.champion_tool_schema().await;
        let position = pick_enum(&schema, "position", role.opgg_candidates());
        // Solo Rankeds: 420 -> "ranked", 440 -> "flex". Nunca otro modo.
        let game_mode = pick_enum(&schema, "game_mode", &[mode.opgg_game_mode()]);
        let lang = pick_enum(&schema, "lang", &["en_US", "en", "es_ES", "es"]);
        let tier = match tier {
            Some(wanted) => Some(pick_enum_exact(&schema, "tier", wanted).ok_or_else(|| {
                CoreError::msg(format!(
                    "OP.GG MCP ya no acepta el tier «{wanted}» en el análisis de campeón"
                ))
            })?),
            None => None,
        };

        let mut arguments = json!({
            "champion": champion.name,
            "position": position,
            "game_mode": game_mode,
            "lang": lang,
            "desired_output_fields": ["data"],
            "client_app": "Rift Companion 0.17",
            "user_intent": "Show the recommended build for the champion and role selected in champion select"
        });
        if let Some(tier) = &tier {
            arguments["tier"] = json!(tier);
            arguments["user_intent"] = json!(
                "Show the Challenger build for the champion and role as an alternative to try"
            );
        }
        let result = self
            .rpc(
                "tools/call",
                json!({
                    "name": "lol_get_champion_analysis",
                    "arguments": arguments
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
        if std::env::var_os("RIFT_DEBUG_OPGG").is_some() {
            eprintln!("position={position} game_mode={game_mode} lang={lang}");
            eprintln!(
                "schema={}",
                serde_json::to_string_pretty(&schema).unwrap_or_default()
            );
            eprintln!(
                "payload={}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        }
        let mut rec = map_opgg_recommendation(&payload, champion, role, dd)?;
        rec.mode = mode;
        rec.opgg_url = extract_opgg_url(&result);
        Ok(rec)
    }
}

/// URL de la página de OP.GG que la respuesta trae en un bloque de texto
/// aparte: `OP.GG page: https://op.gg/...`.
pub fn extract_opgg_url(result: &Value) -> Option<String> {
    let items = result.get("content")?.as_array()?;
    for item in items {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            for line in text.lines() {
                if let Some(url) = line.trim().strip_prefix("OP.GG page:") {
                    let url = url.trim();
                    if url.starts_with("https://op.gg/") {
                        return Some(url.to_string());
                    }
                }
            }
        }
    }
    None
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

/// Como `pick_enum` pero sin sustituciones: si el schema declara un
/// enum y el valor pedido no está, `None`. Sin schema o sin enum, el
/// valor tal cual (la documentación del MCP lo respalda).
fn pick_enum_exact(schema: &Option<Value>, property: &str, wanted: &str) -> Option<String> {
    let values = schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get(property))
        .and_then(|p| p.get("enum"))
        .and_then(Value::as_array);
    match values {
        Some(values) => values
            .iter()
            .filter_map(Value::as_str)
            .find(|allowed| normalize_name(allowed) == normalize_name(wanted))
            .map(str::to_string),
        None => Some(wanted.to_string()),
    }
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
        if let Some(value) = parse_compact_payload(&text) {
            return value;
        }
    }
    result.clone()
}

/// El MCP de OP.GG devuelve texto en un formato compacto propio: primero las
/// definiciones `class Nombre: campo1,campo2` y después una expresión con
/// constructores posicionales, p. ej. `Data(Summary(19,...),...)`.
/// Esto lo convierte a JSON con los nombres de campo de cada clase.
pub fn parse_compact_payload(text: &str) -> Option<Value> {
    let mut schemas: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut expr_start = None;
    let mut pos = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("class ") {
            if let Some((name, fields)) = rest.split_once(':') {
                schemas.insert(
                    name.trim().to_string(),
                    fields
                        .split(',')
                        .map(|f| f.trim().to_string())
                        .filter(|f| !f.is_empty())
                        .collect(),
                );
            }
            pos += line.len() + 1;
        } else if trimmed.is_empty() {
            pos += line.len() + 1;
        } else {
            expr_start = Some(pos);
            break;
        }
    }
    let expr = &text[expr_start?..];
    let mut parser = CompactParser {
        chars: expr.chars().collect(),
        pos: 0,
        schemas: &schemas,
    };
    parser.parse_value()
}

struct CompactParser<'a> {
    chars: Vec<char>,
    pos: usize,
    schemas: &'a std::collections::HashMap<String, Vec<String>>,
}

impl CompactParser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Value> {
        self.skip_ws();
        match self.peek()? {
            '[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(']') {
                        self.pos += 1;
                        break;
                    }
                    items.push(self.parse_value()?);
                    self.skip_ws();
                    if self.peek() == Some(',') {
                        self.pos += 1;
                    }
                }
                Some(Value::Array(items))
            }
            '"' => self.parse_string().map(Value::String),
            c if c.is_ascii_alphabetic() || c == '_' => {
                let ident = self.parse_ident();
                self.skip_ws();
                if self.peek() == Some('(') {
                    self.pos += 1;
                    let mut args = Vec::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(')') {
                            self.pos += 1;
                            break;
                        }
                        args.push(self.parse_value()?);
                        self.skip_ws();
                        if self.peek() == Some(',') {
                            self.pos += 1;
                        }
                    }
                    match self.schemas.get(&ident) {
                        Some(fields) => {
                            let mut map = serde_json::Map::new();
                            for (field, value) in fields.iter().zip(args) {
                                map.insert(field.clone(), value);
                            }
                            Some(Value::Object(map))
                        }
                        None => Some(json!({"_class": ident, "_args": args})),
                    }
                } else {
                    match ident.as_str() {
                        "true" => Some(Value::Bool(true)),
                        "false" => Some(Value::Bool(false)),
                        "null" | "None" => Some(Value::Null),
                        _ => Some(Value::String(ident)),
                    }
                }
            }
            _ => self.parse_number(),
        }
    }

    fn parse_ident(&mut self) -> String {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
            self.pos += 1;
        }
        self.chars[start..self.pos].iter().collect()
    }

    fn parse_string(&mut self) -> Option<String> {
        // Escaneo respetando escapes; la decodificación la hace serde_json.
        let start = self.pos;
        self.pos += 1;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                '\\' => self.pos += 1,
                '"' => break,
                _ => {}
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        serde_json::from_str(&raw).ok()
    }

    fn parse_number(&mut self) -> Option<Value> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
        {
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        if let Ok(i) = raw.parse::<i64>() {
            Some(json!(i))
        } else {
            raw.parse::<f64>().ok().map(|f| json!(f))
        }
    }
}

#[derive(Default)]
struct Found {
    rune_sequences: Vec<Vec<i64>>,
    spell_sequences: Vec<Vec<i64>>,
    starter_items: Vec<i64>,
    core_items: Vec<i64>,
    boots_items: Vec<i64>,
    situational_items: Vec<i64>,
    skill_order: Vec<String>,
    skill_sequence: Vec<String>,
    weak_counters: Vec<CounterEntry>,
    strong_counters: Vec<CounterEntry>,
    synergies: Vec<SynergyEntry>,
    primary_style: Option<i64>,
    sub_style: Option<i64>,
    off_meta_candidates: Vec<OffMetaCandidate>,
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

/// Secuencia completa nivel a nivel, con repeticiones (Q,W,E,W,W,R...).
fn parse_skill_sequence(value: &Value) -> Vec<String> {
    let mut letters = Vec::new();
    if let Some(items) = value.as_array() {
        for item in items {
            if let Some(s) = item.as_str() {
                let letter = s.trim().to_ascii_uppercase();
                if ["Q", "W", "E", "R"].contains(&letter.as_str()) {
                    letters.push(letter);
                }
            }
        }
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

fn ids_of(value: Option<&Value>) -> Vec<i64> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

/// Entradas de un campo de OP.GG que puede venir como objeto único
/// (la forma real observada: solo la opción principal) o como lista
/// de opciones con play/win/pick_rate (alternativas aprovechables
/// para la variante Experimental, v0.16).
fn opgg_entries(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Array(items)) => items.iter().filter(|item| item.is_object()).collect(),
        Some(object @ Value::Object(_)) => vec![object],
        _ => Vec::new(),
    }
}

fn opgg_pick_rate(entry: &Value) -> Option<f64> {
    let rate = entry.get("pick_rate")?.as_f64()?;
    let rate = if rate > 1.0 { rate / 100.0 } else { rate };
    (0.0..=1.0).contains(&rate).then_some(rate)
}

fn opgg_play(entry: &Value) -> u64 {
    entry.get("play").and_then(Value::as_u64).unwrap_or(0)
}

/// Winrate de una entrada: `win`/`play` si `win` es conteo de
/// victorias; si no, el `win_rate` que traiga.
fn opgg_entry_win_rate(entry: &Value) -> Option<f64> {
    let play = opgg_play(entry);
    if let Some(win) = entry.get("win").and_then(Value::as_u64) {
        if play > 0 && win <= play {
            return Some(win as f64 / play as f64);
        }
    }
    let rate = entry.get("win_rate")?.as_f64()?;
    let rate = if rate > 1.0 { rate / 100.0 } else { rate };
    (0.0..=1.0).contains(&rate).then_some(rate)
}

/// La entrada principal de una lista: mayor pick_rate, desempate por
/// partidas. Con objeto único, esa misma.
fn opgg_principal<'a>(entries: &[&'a Value]) -> Option<&'a Value> {
    entries.iter().copied().max_by(|a, b| {
        opgg_pick_rate(a)
            .unwrap_or(0.0)
            .partial_cmp(&opgg_pick_rate(b).unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| opgg_play(a).cmp(&opgg_play(b)))
    })
}

/// Extracción de la forma real conocida de la respuesta de OP.GG
/// (`data.runes.primary_rune_ids`, `data.core_items.ids`, etc.).
/// Tiene prioridad sobre el mapeador tolerante genérico.
fn extract_known_shape(payload: &Value, dd: &DataDragon, found: &mut Found) {
    let Some(data) = payload.get("data") else {
        return;
    };

    // Runas: objeto único (forma real observada) o lista de páginas
    // con play/win/pick_rate. La principal manda; el resto quedan
    // como candidatas off-meta (v0.16) con sus cifras, sin filtrar
    // aquí: la cualificación (rareza, muestra, rendimiento) es de
    // `variants`.
    let rune_entries = opgg_entries(data.get("runes"));
    let rune_page_of = |entry: &Value| -> Vec<i64> {
        let mut seq = ids_of(entry.get("primary_rune_ids"));
        seq.extend(ids_of(entry.get("secondary_rune_ids")));
        seq.extend(ids_of(entry.get("stat_mod_ids")));
        seq
    };
    let valid_page = |seq: &[i64]| {
        seq.len() >= 6
            && seq
                .iter()
                .all(|id| dd.is_rune(*id) || (5000..5010).contains(id))
    };
    if let Some(runes) = opgg_principal(&rune_entries) {
        let seq = rune_page_of(runes);
        if valid_page(&seq) {
            found.rune_sequences.insert(0, seq);
        }
        if let Some(id) = runes.get("primary_page_id").and_then(Value::as_i64) {
            found.primary_style = Some(id);
        }
        if let Some(id) = runes.get("secondary_page_id").and_then(Value::as_i64) {
            found.sub_style = Some(id);
        }
        let principal_pick = opgg_pick_rate(runes);
        for entry in &rune_entries {
            if std::ptr::eq(*entry, runes) {
                continue;
            }
            let seq = rune_page_of(entry);
            let (Some(win_rate), play) = (opgg_entry_win_rate(entry), opgg_play(entry)) else {
                continue;
            };
            if seq.len() == 9 && valid_page(&seq) && play > 0 {
                found.off_meta_candidates.push(OffMetaCandidate {
                    source: RecommendationSource::Opgg,
                    detail: "página de runas poco jugada en OP.GG".to_string(),
                    pick_rate: opgg_pick_rate(entry),
                    principal_pick_rate: principal_pick,
                    sample_size: play,
                    win_rate,
                    primary_style_id: entry.get("primary_page_id").and_then(Value::as_i64),
                    sub_style_id: entry.get("secondary_page_id").and_then(Value::as_i64),
                    rune_ids: seq,
                    core_item_ids: Vec::new(),
                    item_id: None,
                    slot: None,
                    principal_adjusted_win_rate: None,
                    wpa: None,
                    principal_wpa: None,
                    starter_item_id: None,
                    spell_ids: Vec::new(),
                    source_url: None,
                });
            }
        }
    }

    let spells = ids_of(
        opgg_principal(&opgg_entries(data.get("summoner_spells")))
            .and_then(|entry| entry.get("ids")),
    );
    if spells.len() >= 2 {
        found.spell_sequences.insert(0, spells);
    }

    let starter = ids_of(
        opgg_principal(&opgg_entries(data.get("starter_items"))).and_then(|entry| entry.get("ids")),
    );
    if !starter.is_empty() {
        found.starter_items = starter;
    }
    // Núcleo en el orden de OP.GG y botas aparte: su sitio en la
    // secuencia de compra es tras el primer objeto, no al final.
    // Si core_items trae varias entradas, las no principales son
    // candidatas off-meta (set de núcleo o primer objeto raro).
    let core_entries = opgg_entries(data.get("core_items"));
    if let Some(principal_core) = opgg_principal(&core_entries) {
        let core = ids_of(principal_core.get("ids"));
        if !core.is_empty() {
            found.core_items = core.clone();
        }
        let principal_pick = opgg_pick_rate(principal_core);
        for entry in &core_entries {
            if std::ptr::eq(*entry, principal_core) {
                continue;
            }
            let ids: Vec<i64> = ids_of(entry.get("ids"))
                .into_iter()
                .filter(|id| dd.is_item(*id))
                .collect();
            let (Some(win_rate), play) = (opgg_entry_win_rate(entry), opgg_play(entry)) else {
                continue;
            };
            if !ids.is_empty() && ids != core && play > 0 {
                found.off_meta_candidates.push(OffMetaCandidate {
                    source: RecommendationSource::Opgg,
                    detail: if ids.len() == 1 {
                        "primer objeto poco jugado en OP.GG".to_string()
                    } else {
                        "set de núcleo poco jugado en OP.GG".to_string()
                    },
                    pick_rate: opgg_pick_rate(entry),
                    principal_pick_rate: principal_pick,
                    sample_size: play,
                    win_rate,
                    primary_style_id: None,
                    sub_style_id: None,
                    rune_ids: Vec::new(),
                    core_item_ids: ids,
                    item_id: None,
                    slot: None,
                    principal_adjusted_win_rate: None,
                    wpa: None,
                    principal_wpa: None,
                    starter_item_id: None,
                    spell_ids: Vec::new(),
                    source_url: None,
                });
            }
        }
    }
    let boots =
        ids_of(opgg_principal(&opgg_entries(data.get("boots"))).and_then(|entry| entry.get("ids")));
    if !boots.is_empty() {
        found.boots_items = boots;
    }
    // Huecos tardíos (v0.17): `fourth_items`, `fifth_items`,
    // `sixth_items` y `last_items` vienen como listas reales de
    // opciones con ids/play/win/pick_rate (verificado contra el MCP
    // el 2027-01-02: p. ej. cuarto objeto con tres opciones). La
    // opción principal de cada hueco (mayor pick) alimenta los
    // situacionales; las demás quedan como candidatas off-meta con
    // su hueco y el winrate ajustado de la principal comparable,
    // para que la Experimental funcione también en manual.
    let mut situational: Vec<i64> = Vec::new();
    for (slot_key, slot, slot_label) in [
        ("fourth_items", Some(4u8), "cuarto objeto"),
        ("fifth_items", Some(5u8), "quinto objeto"),
        ("sixth_items", Some(6u8), "sexto objeto"),
        // `last_items`: frecuencia en la build final, sin hueco fijo;
        // la candidata entra como objeto final (sin slot).
        ("last_items", None, "objeto final"),
    ] {
        let entries = opgg_entries(data.get(slot_key));
        let Some(principal) = opgg_principal(&entries) else {
            continue;
        };
        for id in ids_of(principal.get("ids")) {
            if dd.is_item(id)
                && !situational.contains(&id)
                && !found.core_items.contains(&id)
                && !found.boots_items.contains(&id)
            {
                situational.push(id);
            }
        }
        let principal_pick = opgg_pick_rate(principal);
        let principal_adjusted = opgg_entry_win_rate(principal).map(|rate| {
            let play = opgg_play(principal) as f64;
            (rate * play + 25.0) / (play + 50.0)
        });
        for entry in &entries {
            if std::ptr::eq(*entry, principal) {
                continue;
            }
            let ids: Vec<i64> = ids_of(entry.get("ids"))
                .into_iter()
                .filter(|id| dd.is_item(*id) && !crate::model::is_boots(*id))
                .collect();
            let (Some(win_rate), play) = (opgg_entry_win_rate(entry), opgg_play(entry)) else {
                continue;
            };
            // Una candidata por hueco y objeto: si la entrada trae
            // varios IDs se queda el primero (las listas reales
            // traen uno por opción).
            let Some(item) = ids.first().copied() else {
                continue;
            };
            if play == 0 || found.core_items.contains(&item) {
                continue;
            }
            found.off_meta_candidates.push(OffMetaCandidate {
                source: RecommendationSource::Opgg,
                detail: format!("{slot_label} poco jugado en OP.GG"),
                pick_rate: opgg_pick_rate(entry),
                principal_pick_rate: principal_pick,
                sample_size: play,
                win_rate,
                primary_style_id: None,
                sub_style_id: None,
                rune_ids: Vec::new(),
                core_item_ids: Vec::new(),
                item_id: Some(item),
                slot,
                principal_adjusted_win_rate: principal_adjusted,
                wpa: None,
                principal_wpa: None,
                starter_item_id: None,
                spell_ids: Vec::new(),
                source_url: None,
            });
        }
    }
    if !situational.is_empty() {
        found.situational_items = situational;
    }

    if let Some(masteries) = data.get("skill_masteries").and_then(|v| v.get("ids")) {
        let order = parse_skill_value(masteries);
        if order.len() >= 3 {
            found.skill_order = order;
        }
    }

    let parse_counters = |key: &str| -> Vec<CounterEntry> {
        data.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let champion_id = item.get("champion_id")?.as_i64()?;
                        let win_rate = item.get("my_win_rate")?.as_f64()?;
                        Some(CounterEntry {
                            champion_id,
                            champion_name: item
                                .get("champion_name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            play: item.get("play").and_then(Value::as_u64).unwrap_or(0),
                            win_rate: if win_rate > 1.0 {
                                win_rate / 100.0
                            } else {
                                win_rate
                            },
                        })
                    })
                    .take(5)
                    .collect()
            })
            .unwrap_or_default()
    };
    let weak = parse_counters("weak_counters");
    if !weak.is_empty() {
        found.weak_counters = weak;
    }
    let strong = parse_counters("strong_counters");
    if !strong.is_empty() {
        found.strong_counters = strong;
    }

    if let Some(synergies) = data.get("synergies") {
        let mut all: Vec<SynergyEntry> = Vec::new();
        for (key, position) in [
            ("top", Role::Top),
            ("mid", Role::Mid),
            ("jungle", Role::Jungle),
            ("adc", Role::Adc),
            ("support", Role::Support),
        ] {
            if let Some(items) = synergies.get(key).and_then(Value::as_array) {
                for item in items {
                    let (Some(champion_id), Some(win_rate)) = (
                        item.get("synergy_champion_id").and_then(Value::as_i64),
                        item.get("win_rate").and_then(Value::as_f64),
                    ) else {
                        continue;
                    };
                    all.push(SynergyEntry {
                        champion_id,
                        champion_name: item
                            .get("synergy_champion_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        position,
                        play: item.get("play").and_then(Value::as_u64).unwrap_or(0),
                        win_rate: if win_rate > 1.0 {
                            win_rate / 100.0
                        } else {
                            win_rate
                        },
                    });
                }
            }
        }
        // Muestra razonable primero; si ninguna llega, las de más partidas.
        let mut reasonable: Vec<SynergyEntry> =
            all.iter().filter(|e| e.play >= 100).cloned().collect();
        if reasonable.is_empty() {
            reasonable = all;
            reasonable.sort_by_key(|e| std::cmp::Reverse(e.play));
            reasonable.truncate(5);
        } else {
            reasonable.sort_by(|a, b| {
                b.win_rate
                    .partial_cmp(&a.win_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(b.play.cmp(&a.play))
            });
            reasonable.truncate(5);
        }
        if !reasonable.is_empty() {
            found.synergies = reasonable;
        }
    }

    if let Some(order) = data.get("skills").and_then(|v| v.get("order")) {
        let sequence = parse_skill_sequence(order);
        if sequence.len() >= 3 {
            found.skill_sequence = sequence;
        }
    }

    if let Some(stats) = data.get("summary").and_then(|v| v.get("average_stats")) {
        if let Some(rate) = stats.get("win_rate").and_then(Value::as_f64) {
            found.win_rate = Some((0, if rate > 1.0 { rate / 100.0 } else { rate }));
        }
        if let Some(play) = stats.get("play").and_then(Value::as_u64) {
            found.sample_size = Some((0, play));
        }
    }
    if let Some(version) = data
        .get("trends")
        .and_then(|v| v.get("win"))
        .and_then(|v| v.get("version"))
        .and_then(Value::as_str)
    {
        found.patch = Some(version.to_string());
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
    extract_known_shape(payload, dd, &mut found);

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

    let mut rec = Recommendation {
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
        boots_item_id: found.boots_items.first().copied(),
        purchase_order_ids: Vec::new(),
        situational_item_ids: found.situational_items,
        skill_order: found.skill_order,
        skill_sequence: found.skill_sequence,
        mode: RankedMode::SoloDuo,
        weak_counters: found.weak_counters,
        strong_counters: found.strong_counters,
        synergies: found.synergies,
        opgg_url: None,
        coachless_url: None,
        source_note: None,
        variant_label: None,
        off_meta_candidates: found.off_meta_candidates,
        fetched_at_unix: now_unix(),
    };
    rec.normalize_purchase_order();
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
                "3089": {"name": "Rabadon's Deathcap"},
                "3065": {"name": "Spirit Visage"},
                "3075": {"name": "Thornmail"},
                "3157": {"name": "Zhonya's Hourglass"}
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
        assert_eq!(rec.core_item_ids, vec![6655]);
        assert_eq!(rec.boots_item_id, Some(3020));
        assert_eq!(rec.purchase_order_ids, vec![6655, 3020]);
        assert_eq!(rec.situational_item_ids, vec![3089]);
        assert_eq!(rec.skill_order, vec!["Q", "W", "E"]);
        assert!((rec.win_rate.unwrap() - 0.524).abs() < 0.001);
        assert_eq!(rec.sample_size, Some(12345));
    }

    #[test]
    fn parses_real_compact_opgg_format() {
        // Forma real observada del MCP de OP.GG (2026-12-31): definiciones
        // de clase y expresión con constructores posicionales en texto.
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let text = "class LolGetChampionAnalysis: data\n\
            class Data: summary,weak_counters,strong_counters,synergies,core_items,boots,starter_items,fourth_items,summoner_spells,runes,skills,skill_masteries,trends\n\
            class StrongCounter: champion_id,champion_name,play,win,my_win_rate,counter_win_rate,win_rate\n\
            class Synergies: top,mid,jungle,adc,support\n\
            class Synergy: synergy_champion_id,synergy_champion_name,synergy_position,play,win,win_rate\n\
            class Summary: id,average_stats\n\
            class AverageStats: play,win_rate\n\
            class CoreItems: ids,ids_names,play,win,pick_rate\n\
            class Runes: id,primary_page_id,primary_page_name,primary_rune_ids,primary_rune_names,secondary_page_id,secondary_page_name,secondary_rune_ids,secondary_rune_names,stat_mod_ids,stat_mod_names,play,win,pick_rate\n\
            class Skills: order,play,win,pick_rate\n\
            class SkillMasteries: ids,play,win,pick_rate,builds\n\
            class Trends: total_rank,win\n\
            class Win: version,rate\n\
            \n\
            LolGetChampionAnalysis(Data(Summary(103,AverageStats(12345,0.52)),\
            [StrongCounter(238,\"Zed\",1111,490,0.44,0.56,0.56),StrongCounter(105,\"Fizz\",900,420,0.47,0.53,0.53)],\
            [StrongCounter(7,\"LeBlanc\",800,470,0.59,0.41,0.59)],\
            Synergies([],[Synergy(64,\"Lee Sin\",\"JUNGLE\",500,290,0.58)],[Synergy(64,\"Lee Sin\",\"JUNGLE\",600,330,0.55),Synergy(11,\"Master Yi\",\"JUNGLE\",40,30,0.75)],[],[]),\
            CoreItems([6655],[\"Luden's Companion\"],100,55,0.4),\
            CoreItems([3020],[\"Sorcerer's Shoes\"],200,110,0.6),\
            CoreItems([1056],[\"Doran's Ring\"],300,160,0.7),\
            [CoreItems([3089],[\"Rabadon's Deathcap\"],50,30,0.2)],\
            CoreItems([4,12],[4,12],400,210,0.9),\
            Runes(8214,8200,\"Sorcery\",[8214,8226,8210,8237],[\"Summon Aery\",\"Manaflow Band\",\"Transcendence\",\"Scorch\"],8300,\"Inspiration\",[8347,8304],[\"Cosmic Insight\",\"Biscuit Delivery\"],[5005,5008,5001],[5005,5008,5001],500,270,0.5),\
            Skills([\"Q\",\"W\",\"E\",\"Q\",\"Q\",\"R\",\"Q\"],10,6,0.5),\
            SkillMasteries([\"Q\",\"W\",\"E\"],20,12,0.6,[]),\
            Trends(10,Win(\"16.24\",0.52))))";
        let result = json!({"content": [{"type": "text", "text": text}]});
        let payload = extract_tool_payload(&result);
        let rec = map_opgg_recommendation(&payload, &champion, Role::Mid, &dd).unwrap();
        assert_eq!(rec.primary_style_id, 8200);
        assert_eq!(rec.sub_style_id, 8300);
        assert_eq!(
            rec.rune_ids,
            vec![8214, 8226, 8210, 8237, 8347, 8304, 5005, 5008, 5001]
        );
        assert_eq!(rec.spell_ids, vec![4, 12]);
        assert_eq!(rec.starter_item_ids, vec![1056]);
        assert_eq!(rec.core_item_ids, vec![6655]);
        assert_eq!(rec.boots_item_id, Some(3020));
        assert_eq!(rec.purchase_order_ids, vec![6655, 3020]);
        assert_eq!(rec.situational_item_ids, vec![3089]);
        assert_eq!(rec.skill_order, vec!["Q", "W", "E"]);
        assert_eq!(rec.sample_size, Some(12345));
        assert_eq!(rec.patch.as_deref(), Some("16.24"));
        assert_eq!(rec.skill_sequence, vec!["Q", "W", "E", "Q", "Q", "R", "Q"]);
        assert_eq!(rec.weak_counters.len(), 2);
        assert_eq!(rec.weak_counters[0].champion_name, "Zed");
        assert!((rec.weak_counters[0].win_rate - 0.44).abs() < 0.001);
        assert_eq!(rec.strong_counters.len(), 1);
        assert_eq!(rec.strong_counters[0].champion_id, 7);
        // Sinergias: muestra >= 100 y ordenadas por winrate; la de 40
        // partidas con 75% queda fuera por muestra insuficiente.
        assert_eq!(rec.synergies.len(), 2);
        assert!((rec.synergies[0].win_rate - 0.58).abs() < 0.001);
        assert!(rec.synergies.iter().all(|e| e.play >= 100));
        // Forma real con objeto único: no hay alternativas que conservar.
        assert!(rec.off_meta_candidates.is_empty());
    }

    #[test]
    fn keeps_opgg_alternatives_as_off_meta_candidates() {
        // Si runes/core_items vienen como lista con play/win/pick_rate,
        // la principal es la de mayor pick y el resto se conserva como
        // candidatas off-meta con sus cifras (v0.16).
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let payload = json!({
            "data": {
                "summary": {"average_stats": {"play": 50000, "win_rate": 0.51}},
                "runes": [
                    {"primary_page_id": 8200, "secondary_page_id": 8300,
                     "primary_rune_ids": [8214, 8226, 8210, 8237],
                     "secondary_rune_ids": [8347, 8304],
                     "stat_mod_ids": [5005, 5008, 5001],
                     "play": 25000, "win": 12750, "pick_rate": 0.5},
                    {"primary_page_id": 8200, "secondary_page_id": 8300,
                     "primary_rune_ids": [8226, 8214, 8210, 8237],
                     "secondary_rune_ids": [8304, 8347],
                     "stat_mod_ids": [5008, 5005, 5001],
                     "play": 1500, "win": 795, "pick_rate": 0.07}
                ],
                "core_items": [
                    {"ids": [6655], "play": 20000, "win": 10200, "pick_rate": 0.4},
                    {"ids": [3089], "play": 2000, "win": 1060, "pick_rate": 0.08}
                ],
                "boots": {"ids": [3020], "play": 30000, "win": 15300, "pick_rate": 0.6},
                "starter_items": {"ids": [1056], "play": 40000, "win": 20400, "pick_rate": 0.8},
                "summoner_spells": {"ids": [4, 12], "play": 45000, "win": 22950, "pick_rate": 0.9}
            }
        });
        let rec = map_opgg_recommendation(&payload, &champion, Role::Mid, &dd).unwrap();
        // Principal: la de mayor pick_rate en cada campo.
        assert_eq!(rec.rune_ids[0], 8214);
        assert_eq!(rec.core_item_ids, vec![6655]);
        // Alternativas conservadas con pick/win/muestra.
        assert_eq!(rec.off_meta_candidates.len(), 2);
        let page = &rec.off_meta_candidates[0];
        assert_eq!(page.rune_ids[0], 8226);
        assert_eq!(page.sample_size, 1500);
        assert!((page.win_rate - 0.53).abs() < 0.001);
        assert_eq!(page.pick_rate, Some(0.07));
        assert_eq!(page.principal_pick_rate, Some(0.5));
        let core = &rec.off_meta_candidates[1];
        assert_eq!(core.core_item_ids, vec![3089]);
        assert_eq!(core.sample_size, 2000);
        assert_eq!(core.pick_rate, Some(0.08));
    }

    #[test]
    fn parses_slot_alternatives_as_off_meta_candidates() {
        // Forma real verificada (2027-01-02): fourth_items y
        // fifth_items son listas de opciones con ids/play/win/
        // pick_rate. La principal de cada hueco va a situacionales;
        // las demás quedan como candidatas con hueco y el winrate
        // ajustado de la principal comparable.
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let payload = json!({
            "data": {
                "summary": {"average_stats": {"play": 50000, "win_rate": 0.51}},
                "runes": {"primary_page_id": 8200, "secondary_page_id": 8300,
                     "primary_rune_ids": [8214, 8226, 8210, 8237],
                     "secondary_rune_ids": [8347, 8304],
                     "stat_mod_ids": [5005, 5008, 5001],
                     "play": 25000, "win": 12750, "pick_rate": 0.5},
                "core_items": {"ids": [6655], "play": 20000, "win": 10200, "pick_rate": 0.4},
                "boots": {"ids": [3020], "play": 30000, "win": 15300, "pick_rate": 0.6},
                "starter_items": {"ids": [1056], "play": 40000, "win": 20400, "pick_rate": 0.8},
                "summoner_spells": {"ids": [4, 12], "play": 45000, "win": 22950, "pick_rate": 0.9},
                "fourth_items": [
                    {"ids": [3065], "play": 4897, "win": 2810, "pick_rate": 0.26},
                    {"ids": [3089], "play": 2000, "win": 1200, "pick_rate": 0.08}
                ],
                "fifth_items": [
                    {"ids": [3075], "play": 3106, "win": 1660, "pick_rate": 0.16},
                    {"ids": [3157], "play": 1500, "win": 840, "pick_rate": 0.07}
                ]
            }
        });
        let rec = map_opgg_recommendation(&payload, &champion, Role::Mid, &dd).unwrap();
        // Principales de hueco a situacionales; alternativas no.
        assert_eq!(rec.situational_item_ids, vec![3065, 3075]);
        assert_eq!(rec.off_meta_candidates.len(), 2);
        let fourth = &rec.off_meta_candidates[0];
        assert_eq!(fourth.item_id, Some(3089));
        assert_eq!(fourth.slot, Some(4));
        assert_eq!(fourth.pick_rate, Some(0.08));
        assert_eq!(fourth.principal_pick_rate, Some(0.26));
        assert_eq!(fourth.sample_size, 2000);
        assert!((fourth.win_rate - 0.60).abs() < 0.001);
        // Ajustado de la principal del hueco: 2810/4897 con prior 50.
        let principal_adj = fourth.principal_adjusted_win_rate.unwrap();
        assert!((principal_adj - 0.573).abs() < 0.002, "{principal_adj}");
        assert!(fourth.detail.contains("cuarto objeto"));
        let fifth = &rec.off_meta_candidates[1];
        assert_eq!(fifth.item_id, Some(3157));
        assert_eq!(fifth.slot, Some(5));
        assert!(fifth.detail.contains("quinto objeto"));
    }

    #[test]
    fn extracts_opgg_page_url() {
        let result = json!({"content": [
            {"type": "text", "text": "class Data: summary\n\nData()"},
            {"type": "text", "text": "OP.GG page: https://op.gg/lol/champions/warwick/build/jungle?utm_source=opgg_mcp"}
        ]});
        assert_eq!(
            extract_opgg_url(&result).as_deref(),
            Some("https://op.gg/lol/champions/warwick/build/jungle?utm_source=opgg_mcp")
        );
        let evil =
            json!({"content": [{"type": "text", "text": "OP.GG page: https://example.com/x"}]});
        assert!(extract_opgg_url(&evil).is_none());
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

    #[test]
    fn chaos_empty_and_garbage_mcp_bodies_error_clearly() {
        for body in [
            "",
            "   \n  ",
            "basura sin json",
            "<html><body>502 Bad Gateway</body></html>",
            "data: no-es-json\n\n",
            "event: message\ndata: [DONE]\n\n",
        ] {
            let error = parse_mcp_body(body).unwrap_err().to_string();
            assert!(
                error.contains("no reconocida"),
                "cuerpo {body:?} -> {error}"
            );
        }
        // JSON empezado pero roto: error, no panic ni vacío.
        assert!(parse_mcp_body("{\"jsonrpc\":").is_err());
    }

    #[test]
    fn chaos_changed_payload_format_errors_instead_of_guessing() {
        // OP.GG renombra las claves: sin página de runas reconocible
        // se devuelve error claro (el proveedor caerá a caché/preset),
        // nunca una recomendación inventada.
        let dd = dd_fixture();
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        for payload in [
            json!({"data": {"summary": {"win_rate": 52.0, "games": 1000},
                            "perks": {"primary": "Sorcery"},
                            "items": [6655, 3020]}}),
            json!({"resultado": {"campeon": "Ahri", "victorias": 0.52}}),
            json!({}),
            json!(null),
            json!([1, 2, 3]),
            json!("texto suelto"),
        ] {
            let error = map_opgg_recommendation(&payload, &champion, Role::Mid, &dd)
                .unwrap_err()
                .to_string();
            assert!(error.contains("OP.GG"), "{payload} -> {error}");
        }
    }
}
