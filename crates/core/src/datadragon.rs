use crate::error::{CoreError, CoreResult};
use crate::model::{normalize_name, ChampionRef, Recommendation};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const BASE: &str = "https://ddragon.leagueoflegends.com";
/// Fragmentos de estadística: no vienen en runesReforged.json.
pub const STAT_SHARD_IDS: [i64; 9] = [5001, 5002, 5003, 5005, 5007, 5008, 5010, 5011, 5013];
pub const DEFAULT_SHARDS: [i64; 3] = [5008, 5008, 5001];

#[derive(Debug, Clone)]
pub struct NamedId {
    pub id: i64,
    pub name: String,
    pub icon_path: Option<String>,
}

/// Datos de compra de un objeto desde `item.json` (v0.14): precio
/// total y de combinación (`gold.base`), componentes directos
/// (`from`), en qué se convierte (`into`) y etiquetas. Sirve para la
/// ruta de componentes por vueltas a base; un objeto sin precio
/// comprable queda fuera de esa ruta.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemInfo {
    pub id: i64,
    pub name: String,
    pub gold_total: i64,
    pub gold_base: i64,
    pub purchasable: bool,
    pub from: Vec<i64>,
    pub into: Vec<i64>,
    pub tags: Vec<String>,
}

impl ItemInfo {
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
    }

    /// Componente defensivo temprano (armadura, RM o vida).
    pub fn is_defensive(&self) -> bool {
        self.has_tag("Armor") || self.has_tag("SpellBlock") || self.has_tag("Health")
    }
}

/// Perfil heurístico de un campeón desde Data Dragon: etiquetas
/// (Tank, Mage, Marksman…) y la escala 0-10 de ataque/magia/defensa.
/// Sirve para estimar composición; es una heurística, no una verdad.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChampionProfile {
    pub tags: Vec<String>,
    pub attack: i64,
    pub magic: i64,
    pub defense: i64,
}

impl ChampionProfile {
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
    }

    /// Peso físico estimado 0..1 desde attack vs magic.
    pub fn physical_weight(&self) -> f64 {
        let total = self.attack + self.magic;
        if total <= 0 {
            0.5
        } else {
            self.attack as f64 / total as f64
        }
    }

    pub fn is_tank(&self) -> bool {
        self.has_tag("Tank")
    }

    /// Frontline heurística: tanque o luchador con defensa alta.
    pub fn is_frontline(&self) -> bool {
        self.is_tank() || (self.has_tag("Fighter") && self.defense >= 6)
    }
}

/// Datos estáticos de Data Dragon con mapeos nombre -> ID.
/// Se usa para resolver nombres de OP.GG y validar IDs antes de aplicar.
#[derive(Debug, Clone, Default)]
pub struct DataDragon {
    pub version: String,
    pub champions: Vec<ChampionRef>,
    champion_by_id: HashMap<i64, ChampionRef>,
    champion_profiles: HashMap<i64, ChampionProfile>,
    champion_by_name: HashMap<String, i64>,
    items: HashMap<i64, NamedId>,
    item_infos: HashMap<i64, ItemInfo>,
    item_by_name: HashMap<String, i64>,
    runes: HashMap<i64, NamedId>,
    rune_by_name: HashMap<String, i64>,
    rune_style: HashMap<i64, i64>,
    styles: HashMap<i64, NamedId>,
    style_by_name: HashMap<String, i64>,
    spells: HashMap<i64, NamedId>,
    spell_by_name: HashMap<String, i64>,
    spell_key: HashMap<i64, String>,
}

fn alias(normalized: &str) -> &str {
    match normalized {
        "wukong" => "monkeyking",
        "nunuwillump" => "nunu",
        "renataglasc" => "renata",
        other => other,
    }
}

impl DataDragon {
    pub fn from_json(
        version: String,
        champions: &Value,
        items: &Value,
        runes: &Value,
        spells: &Value,
    ) -> CoreResult<Self> {
        let mut dd = DataDragon {
            version,
            ..Default::default()
        };

        if let Some(data) = champions.get("data").and_then(Value::as_object) {
            for (key, champ) in data {
                let id = champ
                    .get("key")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<i64>().ok());
                let name = champ.get("name").and_then(Value::as_str).unwrap_or(key);
                if let Some(id) = id {
                    let champion = ChampionRef {
                        id,
                        key: key.clone(),
                        name: name.to_string(),
                    };
                    dd.champion_by_name.insert(normalize_name(name), id);
                    dd.champion_by_name.insert(normalize_name(key), id);
                    dd.champion_by_id.insert(id, champion.clone());
                    let info = champ.get("info");
                    let info_value = |field: &str| {
                        info.and_then(|info| info.get(field))
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                    };
                    dd.champion_profiles.insert(
                        id,
                        ChampionProfile {
                            tags: champ
                                .get("tags")
                                .and_then(Value::as_array)
                                .map(|tags| {
                                    tags.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default(),
                            attack: info_value("attack"),
                            magic: info_value("magic"),
                            defense: info_value("defense"),
                        },
                    );
                    dd.champions.push(champion);
                }
            }
        }
        dd.champions.sort_by(|a, b| a.name.cmp(&b.name));

        if let Some(data) = items.get("data").and_then(Value::as_object) {
            for (id_str, item) in data {
                if let (Ok(id), Some(name)) = (
                    id_str.parse::<i64>(),
                    item.get("name").and_then(Value::as_str),
                ) {
                    dd.item_by_name.insert(normalize_name(name), id);
                    dd.items.insert(
                        id,
                        NamedId {
                            id,
                            name: name.to_string(),
                            icon_path: None,
                        },
                    );
                    let gold = item.get("gold");
                    let gold_value = |field: &str| {
                        gold.and_then(|gold| gold.get(field))
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                    };
                    let id_list = |field: &str| -> Vec<i64> {
                        item.get(field)
                            .and_then(Value::as_array)
                            .map(|values| {
                                values
                                    .iter()
                                    .filter_map(|value| {
                                        value
                                            .as_str()
                                            .and_then(|s| s.parse::<i64>().ok())
                                            .or_else(|| value.as_i64())
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    dd.item_infos.insert(
                        id,
                        ItemInfo {
                            id,
                            name: name.to_string(),
                            gold_total: gold_value("total"),
                            gold_base: gold_value("base"),
                            purchasable: gold
                                .and_then(|gold| gold.get("purchasable"))
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            from: id_list("from"),
                            into: id_list("into"),
                            tags: item
                                .get("tags")
                                .and_then(Value::as_array)
                                .map(|tags| {
                                    tags.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default(),
                        },
                    );
                }
            }
        }

        if let Some(styles) = runes.as_array() {
            for style in styles {
                let style_id = style.get("id").and_then(Value::as_i64);
                let style_name = style.get("name").and_then(Value::as_str);
                if let (Some(style_id), Some(style_name)) = (style_id, style_name) {
                    dd.style_by_name
                        .insert(normalize_name(style_name), style_id);
                    dd.styles.insert(
                        style_id,
                        NamedId {
                            id: style_id,
                            name: style_name.to_string(),
                            icon_path: style
                                .get("icon")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                    );
                    if let Some(slots) = style.get("slots").and_then(Value::as_array) {
                        for slot in slots {
                            if let Some(perks) = slot.get("runes").and_then(Value::as_array) {
                                for perk in perks {
                                    if let (Some(id), Some(name)) = (
                                        perk.get("id").and_then(Value::as_i64),
                                        perk.get("name").and_then(Value::as_str),
                                    ) {
                                        dd.rune_by_name.insert(normalize_name(name), id);
                                        dd.rune_style.insert(id, style_id);
                                        dd.runes.insert(
                                            id,
                                            NamedId {
                                                id,
                                                name: name.to_string(),
                                                icon_path: perk
                                                    .get("icon")
                                                    .and_then(Value::as_str)
                                                    .map(str::to_string),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(data) = spells.get("data").and_then(Value::as_object) {
            for (key, spell) in data {
                let id = spell
                    .get("key")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<i64>().ok());
                let name = spell.get("name").and_then(Value::as_str).unwrap_or(key);
                if let Some(id) = id {
                    dd.spell_by_name.insert(normalize_name(name), id);
                    dd.spell_by_name.insert(normalize_name(key), id);
                    dd.spell_key.insert(id, key.clone());
                    dd.spells.insert(
                        id,
                        NamedId {
                            id,
                            name: name.to_string(),
                            icon_path: None,
                        },
                    );
                }
            }
        }

        if dd.champions.is_empty() {
            return Err(CoreError::msg("Data Dragon no devolvió campeones"));
        }
        Ok(dd)
    }

    /// Descarga (o lee de caché en disco) la versión actual y sus datos.
    pub async fn load(cache_dir: &Path) -> CoreResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        let dir = cache_dir.join("datadragon");
        std::fs::create_dir_all(&dir)?;

        let versions = fetch_cached(
            &client,
            &format!("{BASE}/api/versions.json"),
            &dir.join("versions.json"),
            Duration::from_secs(12 * 3600),
        )
        .await?;
        let version = versions
            .as_array()
            .and_then(|v| v.first())
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::msg("Data Dragon: sin versión actual"))?
            .to_string();

        let mut parts = Vec::new();
        for file in ["champion", "item", "runesReforged", "summoner"] {
            let url = format!("{BASE}/cdn/{version}/data/en_US/{file}.json");
            let path = dir.join(format!("{version}-{file}.json"));
            // Los datos de una versión concreta son inmutables: caché larga.
            parts.push(
                fetch_cached(&client, &url, &path, Duration::from_secs(30 * 24 * 3600)).await?,
            );
        }
        Self::from_json(version, &parts[0], &parts[1], &parts[2], &parts[3])
    }

    pub fn champion(&self, id: i64) -> Option<&ChampionRef> {
        self.champion_by_id.get(&id)
    }

    pub fn champion_profile(&self, id: i64) -> Option<&ChampionProfile> {
        self.champion_profiles.get(&id)
    }

    pub fn champion_id_by_name(&self, name: &str) -> Option<i64> {
        let normalized = normalize_name(name);
        self.champion_by_name
            .get(alias(&normalized))
            .or_else(|| self.champion_by_name.get(&normalized))
            .copied()
    }

    pub fn item_id_by_name(&self, name: &str) -> Option<i64> {
        self.item_by_name.get(&normalize_name(name)).copied()
    }

    pub fn rune_id_by_name(&self, name: &str) -> Option<i64> {
        self.rune_by_name.get(&normalize_name(name)).copied()
    }

    pub fn style_id_by_name(&self, name: &str) -> Option<i64> {
        self.style_by_name.get(&normalize_name(name)).copied()
    }

    pub fn spell_id_by_name(&self, name: &str) -> Option<i64> {
        self.spell_by_name.get(&normalize_name(name)).copied()
    }

    pub fn item_name(&self, id: i64) -> Option<&str> {
        self.items.get(&id).map(|i| i.name.as_str())
    }

    /// Precio y componentes de un objeto, si Data Dragon los trae.
    pub fn item_info(&self, id: i64) -> Option<&ItemInfo> {
        self.item_infos.get(&id)
    }

    pub fn rune_name(&self, id: i64) -> Option<&str> {
        self.runes.get(&id).map(|r| r.name.as_str())
    }

    pub fn style_name(&self, id: i64) -> Option<&str> {
        self.styles.get(&id).map(|s| s.name.as_str())
    }

    pub fn spell_name(&self, id: i64) -> Option<&str> {
        self.spells.get(&id).map(|s| s.name.as_str())
    }

    pub fn style_of_rune(&self, rune_id: i64) -> Option<i64> {
        self.rune_style.get(&rune_id).copied()
    }

    pub fn is_item(&self, id: i64) -> bool {
        self.items.contains_key(&id)
    }

    pub fn is_rune(&self, id: i64) -> bool {
        self.runes.contains_key(&id) || STAT_SHARD_IDS.contains(&id)
    }

    pub fn is_spell(&self, id: i64) -> bool {
        self.spells.contains_key(&id)
    }

    pub fn champion_icon_url(&self, champion_id: i64) -> Option<String> {
        self.champion(champion_id)
            .map(|c| format!("{BASE}/cdn/{}/img/champion/{}.png", self.version, c.key))
    }

    pub fn item_icon_url(&self, item_id: i64) -> String {
        format!("{BASE}/cdn/{}/img/item/{item_id}.png", self.version)
    }

    pub fn spell_icon_url(&self, spell_id: i64) -> Option<String> {
        self.spell_key
            .get(&spell_id)
            .map(|key| format!("{BASE}/cdn/{}/img/spell/{key}.png", self.version))
    }

    pub fn rune_icon_url(&self, rune_id: i64) -> Option<String> {
        self.runes
            .get(&rune_id)
            .and_then(|r| r.icon_path.as_ref())
            .map(|icon| format!("{BASE}/cdn/img/{icon}"))
    }

    /// Valida que todos los IDs de la recomendación existen en esta versión.
    pub fn validate(&self, rec: &Recommendation) -> CoreResult<()> {
        if self.champion(rec.champion_id).is_none() {
            return Err(CoreError::msg(format!(
                "campeón desconocido en Data Dragon {}: {}",
                self.version, rec.champion_id
            )));
        }
        if rec.rune_ids.len() != 9 {
            return Err(CoreError::msg(format!(
                "la página de runas debe tener 9 IDs, tiene {}",
                rec.rune_ids.len()
            )));
        }
        for id in &rec.rune_ids {
            if !self.is_rune(*id) {
                return Err(CoreError::msg(format!("runa desconocida: {id}")));
            }
        }
        if rec.spell_ids.len() != 2 || rec.spell_ids[0] == rec.spell_ids[1] {
            return Err(CoreError::msg("se necesitan dos hechizos distintos"));
        }
        for id in &rec.spell_ids {
            if !self.is_spell(*id) {
                return Err(CoreError::msg(format!("hechizo desconocido: {id}")));
            }
        }
        for id in rec.all_item_ids() {
            if !self.is_item(id) {
                return Err(CoreError::msg(format!("objeto desconocido: {id}")));
            }
        }
        Ok(())
    }
}

async fn fetch_cached(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    ttl: Duration,
) -> CoreResult<Value> {
    if let Ok(meta) = std::fs::metadata(path) {
        if let Ok(modified) = meta.modified() {
            if SystemTime::now()
                .duration_since(modified)
                .map(|age| age < ttl)
                .unwrap_or(false)
            {
                if let Ok(content) = std::fs::read_to_string(path) {
                    if let Ok(value) = serde_json::from_str(&content) {
                        return Ok(value);
                    }
                }
            }
        }
    }
    match client.get(url).send().await {
        Ok(response) if response.status().is_success() => {
            let text = response.text().await?;
            let value: Value = serde_json::from_str(&text)?;
            let _ = std::fs::write(path, &text);
            Ok(value)
        }
        Ok(response) => {
            // Sin red pero con caché vieja: mejor datos viejos que nada.
            if let Ok(content) = std::fs::read_to_string(path) {
                if let Ok(value) = serde_json::from_str(&content) {
                    return Ok(value);
                }
            }
            Err(CoreError::Http {
                context: "Data Dragon".into(),
                status: response.status().as_u16(),
                body: String::new(),
            })
        }
        Err(e) => {
            if let Ok(content) = std::fs::read_to_string(path) {
                if let Ok(value) = serde_json::from_str(&content) {
                    return Ok(value);
                }
            }
            Err(e.into())
        }
    }
}

/// Descarga un icono a la caché en disco y devuelve su ruta local.
pub async fn cache_icon(cache_dir: &Path, url: &str, file_name: &str) -> Option<PathBuf> {
    let dir = cache_dir.join("icons");
    let path = dir.join(file_name);
    if path.exists() {
        return Some(path);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let bytes = client.get(url).send().await.ok()?.bytes().await.ok()?;
    std::fs::write(&path, &bytes).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> DataDragon {
        DataDragon::from_json(
            "15.1.1".into(),
            &json!({"data": {
                "Ahri": {"key": "103", "name": "Ahri", "tags": ["Mage", "Assassin"],
                         "info": {"attack": 3, "defense": 4, "magic": 8, "difficulty": 5}},
                "MonkeyKing": {"key": "62", "name": "Wukong", "tags": ["Fighter", "Tank"],
                               "info": {"attack": 8, "defense": 5, "magic": 2, "difficulty": 3}},
                "Kaisa": {"key": "145", "name": "Kai'Sa", "tags": ["Marksman"],
                          "info": {"attack": 8, "defense": 5, "magic": 3, "difficulty": 6}}
            }}),
            &json!({"data": {
                "6655": {"name": "Luden's Companion",
                         "gold": {"base": 650, "purchasable": true, "total": 2850},
                         "from": ["3802", "1026"], "into": [], "tags": ["SpellDamage"]},
                "3020": {"name": "Sorcerer's Shoes",
                         "gold": {"base": 800, "purchasable": true, "total": 1100},
                         "from": ["1001"], "tags": ["Boots"]},
                "3802": {"name": "Lost Chapter",
                         "gold": {"base": 465, "purchasable": true, "total": 1200},
                         "from": ["1052", "1027"], "into": ["6655"], "tags": ["SpellDamage"]},
                "1026": {"name": "Blasting Wand",
                         "gold": {"base": 850, "purchasable": true, "total": 850},
                         "tags": ["SpellDamage"]}
            }}),
            &json!([
                {"id": 8200, "name": "Sorcery", "icon": "perk-images/Styles/7202_Sorcery.png",
                 "slots": [{"runes": [{"id": 8214, "name": "Summon Aery", "icon": "perk-images/Styles/Sorcery/SummonAery/SummonAery.png"}]}]},
                {"id": 8300, "name": "Inspiration", "icon": "perk-images/Styles/7203_Whimsy.png",
                 "slots": [{"runes": [{"id": 8347, "name": "Cosmic Insight", "icon": "x.png"}]}]}
            ]),
            &json!({"data": {
                "SummonerFlash": {"key": "4", "name": "Flash"},
                "SummonerTeleport": {"key": "12", "name": "Teleport"}
            }}),
        )
        .unwrap()
    }

    #[test]
    fn maps_names_to_ids_with_normalization_and_aliases() {
        let dd = fixture();
        assert_eq!(dd.champion_id_by_name("ahri"), Some(103));
        assert_eq!(dd.champion_id_by_name("Wukong"), Some(62));
        assert_eq!(dd.champion_id_by_name("Kai'Sa"), Some(145));
        assert_eq!(dd.item_id_by_name("Luden's Companion"), Some(6655));
        assert_eq!(dd.rune_id_by_name("summon aery"), Some(8214));
        assert_eq!(dd.style_id_by_name("Sorcery"), Some(8200));
        assert_eq!(dd.spell_id_by_name("Flash"), Some(4));
        assert_eq!(dd.style_of_rune(8214), Some(8200));
        assert!(dd.is_rune(5008));
        assert!(!dd.is_item(999999));

        // Precios y componentes (v0.14).
        let luden = dd.item_info(6655).unwrap();
        assert_eq!(luden.gold_total, 2850);
        assert_eq!(luden.gold_base, 650);
        assert_eq!(luden.from, vec![3802, 1026]);
        assert!(luden.purchasable && luden.has_tag("SpellDamage"));
        assert_eq!(dd.item_info(3802).unwrap().into, vec![6655]);
        assert!(dd.item_info(999999).is_none());

        let ahri = dd.champion_profile(103).unwrap();
        assert!(ahri.has_tag("Mage"));
        assert!(ahri.physical_weight() < 0.5);
        assert!(!ahri.is_frontline());
        let wukong = dd.champion_profile(62).unwrap();
        assert!(wukong.is_tank() && wukong.is_frontline());
        assert!(wukong.physical_weight() > 0.5);
        assert!(dd.champion_profile(999999).is_none());
    }

    /// Caos de fuente: con la red muerta se sirve la caché vieja en
    /// disco; sin caché (o con caché corrupta), error claro.
    #[tokio::test]
    async fn chaos_dead_url_falls_back_to_stale_cache() {
        let dir = std::env::temp_dir().join(format!("rift-dd-chaos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("champion.json");
        std::fs::write(&path, r#"{"data":{"Ahri":{"key":"103"}}}"#).unwrap();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        // TTL cero: la caché siempre está caducada y se intenta la red.
        let value = fetch_cached(
            &client,
            "http://127.0.0.1:1/champion.json",
            &path,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(value["data"]["Ahri"]["key"], json!("103"));

        // Sin caché en disco: error, no un JSON vacío inventado.
        let missing = dir.join("no-existe.json");
        assert!(fetch_cached(
            &client,
            "http://127.0.0.1:1/champion.json",
            &missing,
            Duration::ZERO,
        )
        .await
        .is_err());

        // Caché corrupta tampoco salva: error.
        std::fs::write(&path, "esto no es json").unwrap();
        assert!(fetch_cached(
            &client,
            "http://127.0.0.1:1/champion.json",
            &path,
            Duration::ZERO,
        )
        .await
        .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
