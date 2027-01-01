//! Notas de parche de tu pool (v0.15).
//!
//! Compara los datos estáticos de Data Dragon del parche anterior
//! contra el actual —versiones concretas, con caché en disco— y se
//! queda solo con lo que toca a tu pool y a los objetos de tus
//! builds: estadísticas base, descripciones de habilidades y runas
//! cuando el texto cambia, y costes/descripciones de objetos.
//! Sin caché ni red para el parche anterior no se inventa nada: la
//! app lo dice en una línea.

use crate::datadragon::{fetch_cached, sanitize_description, BASE};
use crate::error::CoreResult;
use crate::model::patch_of_version;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Foto de los datos estáticos de una versión, ya reducida a lo que
/// se compara entre parches.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PatchSnapshot {
    pub version: String,
    pub patch: String,
    pub champions: HashMap<i64, ChampionSnapshot>,
    pub items: HashMap<i64, ItemSnapshot>,
    pub runes: HashMap<i64, RuneSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChampionSnapshot {
    pub name: String,
    /// Estadísticas base (hp, armor, attackdamage…) tal cual vienen.
    pub stats: HashMap<String, f64>,
    /// Habilidades (nombre, descripción saneada) desde el detalle
    /// del campeón; vacío si no se descargó su detalle.
    pub spells: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemSnapshot {
    pub name: String,
    pub gold_total: i64,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuneSnapshot {
    pub name: String,
    pub description: String,
}

/// Construye la foto desde los JSON de una versión. `champion_details`
/// son los `champion/{clave}.json` de tu pool (con habilidades); el
/// resto sale de champion.json, item.json y runesReforged.json.
pub fn snapshot_from_json(
    version: &str,
    champions: &Value,
    items: &Value,
    runes: &Value,
    champion_details: &[Value],
) -> PatchSnapshot {
    let mut snapshot = PatchSnapshot {
        version: version.to_string(),
        patch: patch_of_version(version).unwrap_or_else(|| version.to_string()),
        ..Default::default()
    };
    if let Some(data) = champions.get("data").and_then(Value::as_object) {
        for (key, champ) in data {
            let Some(id) = champ
                .get("key")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
            else {
                continue;
            };
            let stats = champ
                .get("stats")
                .and_then(Value::as_object)
                .map(|stats| {
                    stats
                        .iter()
                        .filter_map(|(name, value)| value.as_f64().map(|v| (name.clone(), v)))
                        .collect()
                })
                .unwrap_or_default();
            snapshot.champions.insert(
                id,
                ChampionSnapshot {
                    name: champ
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_string(),
                    stats,
                    spells: Vec::new(),
                },
            );
        }
    }
    // Habilidades desde el detalle de cada campeón de la pool.
    for detail in champion_details {
        let Some(data) = detail.get("data").and_then(Value::as_object) else {
            continue;
        };
        for champ in data.values() {
            let Some(id) = champ
                .get("key")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
            else {
                continue;
            };
            let mut spells = Vec::new();
            if let Some(passive) = champ.get("passive") {
                spells.push((
                    passive
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Pasiva")
                        .to_string(),
                    sanitize_description(
                        passive
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    ),
                ));
            }
            if let Some(list) = champ.get("spells").and_then(Value::as_array) {
                for spell in list {
                    spells.push((
                        spell
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Habilidad")
                            .to_string(),
                        sanitize_description(
                            spell
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        ),
                    ));
                }
            }
            if let Some(entry) = snapshot.champions.get_mut(&id) {
                entry.spells = spells;
            }
        }
    }
    if let Some(data) = items.get("data").and_then(Value::as_object) {
        for (id_str, item) in data {
            if let (Ok(id), Some(name)) = (
                id_str.parse::<i64>(),
                item.get("name").and_then(Value::as_str),
            ) {
                snapshot.items.insert(
                    id,
                    ItemSnapshot {
                        name: name.to_string(),
                        gold_total: item
                            .get("gold")
                            .and_then(|g| g.get("total"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        description: sanitize_description(
                            item.get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        ),
                    },
                );
            }
        }
    }
    if let Some(styles) = runes.as_array() {
        for style in styles {
            if let Some(slots) = style.get("slots").and_then(Value::as_array) {
                for slot in slots {
                    if let Some(perks) = slot.get("runes").and_then(Value::as_array) {
                        for perk in perks {
                            if let (Some(id), Some(name)) = (
                                perk.get("id").and_then(Value::as_i64),
                                perk.get("name").and_then(Value::as_str),
                            ) {
                                snapshot.runes.insert(
                                    id,
                                    RuneSnapshot {
                                        name: name.to_string(),
                                        description: sanitize_description(
                                            perk.get("longDesc")
                                                .and_then(Value::as_str)
                                                .filter(|d| !d.trim().is_empty())
                                                .or_else(|| {
                                                    perk.get("shortDesc").and_then(Value::as_str)
                                                })
                                                .unwrap_or_default(),
                                        ),
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    snapshot
}

/// Etiquetas en español de las estadísticas base que se comparan.
fn stat_label_es(stat: &str) -> Option<&'static str> {
    Some(match stat {
        "hp" => "vida",
        "hpperlevel" => "vida por nivel",
        "mp" => "maná",
        "mpperlevel" => "maná por nivel",
        "movespeed" => "velocidad de movimiento",
        "armor" => "armadura",
        "armorperlevel" => "armadura por nivel",
        "spellblock" => "resistencia mágica",
        "spellblockperlevel" => "resistencia mágica por nivel",
        "attackrange" => "alcance de ataque",
        "hpregen" => "regeneración de vida",
        "hpregenperlevel" => "regeneración de vida por nivel",
        "mpregen" => "regeneración de maná",
        "mpregenperlevel" => "regeneración de maná por nivel",
        "crit" => "crítico",
        "critperlevel" => "crítico por nivel",
        "attackdamage" => "daño de ataque",
        "attackdamageperlevel" => "daño de ataque por nivel",
        "attackspeedperlevel" => "velocidad de ataque por nivel",
        "attackspeed" => "velocidad de ataque",
        _ => return None,
    })
}

fn format_stat(value: f64) -> String {
    if (value - value.round()).abs() < 0.001 {
        format!("{:.0}", value)
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// Máximo de líneas que se enseñan; el resto se resume en una línea.
pub const MAX_PATCH_NOTE_LINES: usize = 30;

/// Diff entre parches para tu pool y los objetos/runas de tus builds.
/// Una línea por cambio, con antes → después donde hay cifra. Si el
/// parche es el mismo, vacío: las notas solo salen al cambiar.
pub fn patch_notes(
    previous: &PatchSnapshot,
    current: &PatchSnapshot,
    pool_champion_ids: &[i64],
    build_item_ids: &[i64],
    build_rune_ids: &[i64],
) -> Vec<String> {
    if previous.patch == current.patch {
        return Vec::new();
    }
    let mut lines = Vec::new();

    let mut pool: Vec<i64> = pool_champion_ids.to_vec();
    pool.sort_unstable();
    pool.dedup();
    for champion_id in &pool {
        let (Some(before), Some(after)) = (
            previous.champions.get(champion_id),
            current.champions.get(champion_id),
        ) else {
            continue;
        };
        let mut stat_names: Vec<&String> = after.stats.keys().collect();
        stat_names.sort();
        for stat in stat_names {
            let Some(label) = stat_label_es(stat) else {
                continue;
            };
            let (Some(old), Some(new)) = (before.stats.get(stat), after.stats.get(stat)) else {
                continue;
            };
            if (old - new).abs() > 0.001 {
                lines.push(format!(
                    "{}: {} {} → {}",
                    after.name,
                    label,
                    format_stat(*old),
                    format_stat(*new)
                ));
            }
        }
        // Habilidades: solo si ambas fotos traen el detalle.
        if !before.spells.is_empty() && !after.spells.is_empty() {
            for (index, (name, description)) in after.spells.iter().enumerate() {
                let changed = before
                    .spells
                    .get(index)
                    .map(|(_, old)| old != description)
                    .unwrap_or(false);
                if changed {
                    lines.push(format!(
                        "{}: descripción de «{}» actualizada",
                        after.name, name
                    ));
                }
            }
        }
    }

    let mut item_ids: Vec<i64> = build_item_ids.to_vec();
    item_ids.sort_unstable();
    item_ids.dedup();
    for item_id in &item_ids {
        let (Some(before), Some(after)) = (previous.items.get(item_id), current.items.get(item_id))
        else {
            continue;
        };
        if before.gold_total != after.gold_total && before.gold_total > 0 && after.gold_total > 0 {
            lines.push(format!(
                "{}: coste {} → {} de oro",
                after.name, before.gold_total, after.gold_total
            ));
        } else if before.description != after.description
            && !before.description.is_empty()
            && !after.description.is_empty()
        {
            lines.push(format!("{}: descripción actualizada", after.name));
        }
    }

    let mut rune_ids: Vec<i64> = build_rune_ids.to_vec();
    rune_ids.sort_unstable();
    rune_ids.dedup();
    for rune_id in &rune_ids {
        let (Some(before), Some(after)) = (previous.runes.get(rune_id), current.runes.get(rune_id))
        else {
            continue;
        };
        if before.description != after.description
            && !before.description.is_empty()
            && !after.description.is_empty()
        {
            lines.push(format!("Runa {}: descripción actualizada", after.name));
        }
    }

    if lines.len() > MAX_PATCH_NOTE_LINES {
        let extra = lines.len() - MAX_PATCH_NOTE_LINES;
        lines.truncate(MAX_PATCH_NOTE_LINES);
        lines.push(format!("… y {extra} cambios más en tu pool y tus builds."));
    }
    lines
}

/// Descarga (con caché inmutable por versión) la foto del parche
/// actual y la del parche anterior para tu pool. Devuelve
/// (actual, anterior) o un error claro si no hay red ni caché.
pub async fn load_patch_snapshots(
    cache_dir: &Path,
    pool_champion_keys: &[String],
) -> CoreResult<(PatchSnapshot, Option<PatchSnapshot>)> {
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
    let version_list: Vec<String> = versions
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let Some(current_version) = version_list.first().cloned() else {
        return Err(crate::error::CoreError::msg(
            "Data Dragon: sin versión actual",
        ));
    };
    let current_patch = patch_of_version(&current_version);
    // Primera versión de un parche distinto: el parche anterior
    // (saltando hotfixes del mismo parche).
    let previous_version = version_list
        .iter()
        .skip(1)
        .find(|version| patch_of_version(version) != current_patch)
        .cloned();

    let current = load_snapshot(&client, &dir, &current_version, pool_champion_keys).await?;
    let previous = match previous_version {
        Some(version) => load_snapshot(&client, &dir, &version, pool_champion_keys)
            .await
            .ok(),
        None => None,
    };
    Ok((current, previous))
}

async fn load_snapshot(
    client: &reqwest::Client,
    dir: &Path,
    version: &str,
    pool_champion_keys: &[String],
) -> CoreResult<PatchSnapshot> {
    // es_ES para que las descripciones comparadas sean las que ves;
    // los nombres de campeón/objeto salen también en español.
    let mut parts = Vec::new();
    for file in ["champion", "item", "runesReforged"] {
        let url = format!("{BASE}/cdn/{version}/data/es_ES/{file}.json");
        let path = dir.join(format!("{version}-{file}-es.json"));
        parts.push(fetch_cached(client, &url, &path, Duration::from_secs(30 * 24 * 3600)).await?);
    }
    let mut details = Vec::new();
    for key in pool_champion_keys.iter().take(12) {
        let url = format!("{BASE}/cdn/{version}/data/es_ES/champion/{key}.json");
        let path = dir.join(format!("{version}-champion-{key}-es.json"));
        if let Ok(detail) =
            fetch_cached(client, &url, &path, Duration::from_secs(30 * 24 * 3600)).await
        {
            details.push(detail);
        }
    }
    Ok(snapshot_from_json(
        version, &parts[0], &parts[1], &parts[2], &details,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(
        version: &str,
        hp: f64,
        item_gold: i64,
        spell_desc: &str,
        rune_desc: &str,
    ) -> PatchSnapshot {
        snapshot_from_json(
            version,
            &json!({"data": {
                "Warwick": {"key": "19", "name": "Warwick",
                            "stats": {"hp": hp, "armor": 33.0, "attackdamage": 65.0}},
                "Ahri": {"key": "103", "name": "Ahri", "stats": {"hp": 590.0}}
            }}),
            &json!({"data": {
                "6631": {"name": "Stridebreaker", "description": "<mainText>Dash.</mainText>",
                         "gold": {"total": item_gold}},
                "3153": {"name": "Blade of The Ruined King", "description": "<mainText>Old.</mainText>",
                         "gold": {"total": 3200}}
            }}),
            &json!([{"id": 8000, "name": "Precision", "slots": [{"runes": [
                {"id": 8008, "name": "Lethal Tempo", "longDesc": rune_desc}
            ]}]}]),
            &[json!({"data": {"Warwick": {
                "key": "19", "name": "Warwick",
                "passive": {"name": "Eternal Hunger", "description": "Heals."},
                "spells": [{"name": "Jaws of the Beast", "description": spell_desc}]
            }}})],
        )
    }

    #[test]
    fn diff_reports_pool_stats_items_and_descriptions() {
        let previous = snapshot("16.23.1", 620.0, 3300, "Bites for 100.", "Attack speed.");
        let current = snapshot(
            "16.24.1",
            650.0,
            3200,
            "Bites for 110.",
            "More attack speed.",
        );
        let lines = patch_notes(&previous, &current, &[19], &[6631, 3153], &[8008]);
        assert!(
            lines.iter().any(|l| l == "Warwick: vida 620 → 650"),
            "{lines:?}"
        );
        assert!(lines
            .iter()
            .any(|l| l.contains("Jaws of the Beast") && l.contains("actualizada")));
        assert!(lines
            .iter()
            .any(|l| l == "Stridebreaker: coste 3300 → 3200 de oro"));
        assert!(lines
            .iter()
            .any(|l| l.contains("Lethal Tempo") && l.contains("actualizada")));
        // Ahri no está en la pool y su objeto sin cambio no sale.
        assert!(!lines.iter().any(|l| l.contains("Ahri")));
        assert!(!lines.iter().any(|l| l.contains("Ruined King")));
    }

    #[test]
    fn same_patch_or_no_changes_means_no_notes() {
        let previous = snapshot("16.24.1", 620.0, 3300, "Bites.", "Speed.");
        let hotfix = snapshot("16.24.2", 999.0, 1000, "Other.", "Other.");
        assert!(patch_notes(&previous, &hotfix, &[19], &[6631], &[8008]).is_empty());

        let identical = snapshot("16.25.1", 620.0, 3300, "Bites.", "Speed.");
        assert!(patch_notes(&previous, &identical, &[19], &[6631], &[8008]).is_empty());
    }
}
