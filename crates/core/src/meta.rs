//! Meta de carril (v0.9): tier list de OP.GG vía su MCP
//! (`lol_list_lane_meta_champions`), caché de 24 h y aviso de cambios
//! de parche para tu pool.
//!
//! La tier list no trae parche en el payload: el parche asociado es el
//! de Data Dragon en el momento de descargar. Al refrescar con un
//! parche distinto al de la instantánea guardada se comparan los
//! campeones de la pool y se genera una línea por cambio relevante
//! (tier o winrate). Solo entonces: sin spam en cada arranque.

use crate::datadragon::DataDragon;
use crate::error::CoreResult;
use crate::model::{now_unix, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Caché de la tier list: 24 h (el meta no cambia por horas).
pub const META_TTL_SECS: u64 = 24 * 3600;
/// Cambio de winrate (puntos porcentuales) que merece aviso de parche.
pub const PATCH_WINRATE_ALERT_PP: f64 = 1.5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierEntry {
    pub champion_id: i64,
    pub champion_name: String,
    /// Tier OP.GG: 0 = OP, 1 fuerte, 2 bueno, 3 medio, 4 débil, 5 RIP.
    pub tier: i64,
    pub rank: i64,
    /// Ranking en el parche anterior según OP.GG, si viene.
    pub rank_prev_patch: Option<i64>,
    pub win_rate: f64,
    pub pick_rate: f64,
    pub ban_rate: f64,
    pub play: u64,
    pub is_rip: bool,
}

impl TierEntry {
    pub fn tier_label(&self) -> String {
        match self.tier {
            0 => "OP".to_string(),
            1..=5 => format!("T{}", self.tier),
            other => format!("T{other}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneMeta {
    pub role: Role,
    /// Parche de Data Dragon cuando se descargó.
    pub patch: Option<String>,
    pub fetched_at_unix: u64,
    pub entries: Vec<TierEntry>,
    /// Líneas de cambio de parche para la pool, calculadas al refrescar
    /// con parche nuevo. Se conservan hasta el siguiente parche.
    #[serde(default)]
    pub patch_changes: Vec<String>,
}

impl LaneMeta {
    pub fn entry(&self, champion_id: i64) -> Option<&TierEntry> {
        self.entries.iter().find(|e| e.champion_id == champion_id)
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.fetched_at_unix) < META_TTL_SECS
    }
}

fn rate(value: Option<&Value>) -> f64 {
    let raw = value.and_then(Value::as_f64).unwrap_or(0.0);
    if raw > 1.0 {
        raw / 100.0
    } else {
        raw
    }
}

/// Parsea el payload ya convertido a JSON de
/// `lol_list_lane_meta_champions`: `data.positions.<rol>[]` con
/// champion (nombre), tier, rank, win_rate, pick_rate, ban_rate, play.
/// Tolera que la lista venga directamente en `data` o con otro nombre
/// de posición; los campeones que Data Dragon no conoce se saltan.
pub fn parse_lane_meta(
    payload: &Value,
    role: Role,
    patch: Option<String>,
    dd: &DataDragon,
) -> Option<LaneMeta> {
    let positions = payload.get("data").and_then(|d| d.get("positions"));
    let list = positions
        .and_then(|p| {
            p.get(role.slug())
                .or_else(|| p.get("adc").filter(|_| role == Role::Adc))
        })
        .or_else(|| payload.get("data").and_then(|d| d.get("champions")))
        .or_else(|| payload.get("data"))
        .and_then(Value::as_array)?;
    let mut entries: Vec<TierEntry> = Vec::new();
    for item in list {
        let Some(name) = item.get("champion").and_then(Value::as_str) else {
            continue;
        };
        let Some(champion_id) = dd.champion_id_by_name(name) else {
            continue;
        };
        if entries.iter().any(|e| e.champion_id == champion_id) {
            continue;
        }
        entries.push(TierEntry {
            champion_id,
            champion_name: dd
                .champion(champion_id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| name.to_string()),
            tier: item.get("tier").and_then(Value::as_i64).unwrap_or(3),
            rank: item
                .get("rank")
                .and_then(Value::as_i64)
                .unwrap_or(entries.len() as i64 + 1),
            rank_prev_patch: item.get("rank_prev_patch").and_then(Value::as_i64),
            win_rate: rate(item.get("win_rate")),
            pick_rate: rate(item.get("pick_rate")),
            ban_rate: rate(item.get("ban_rate")),
            play: item.get("play").and_then(Value::as_u64).unwrap_or(0),
            is_rip: item.get("is_rip").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    if entries.is_empty() {
        return None;
    }
    entries.sort_by_key(|e| e.rank);
    Some(LaneMeta {
        role,
        patch,
        fetched_at_unix: now_unix(),
        entries,
        patch_changes: Vec::new(),
    })
}

/// Líneas de cambio entre la instantánea del parche anterior y la
/// nueva, solo para campeones de la pool en este rol. Vacío si el
/// parche no cambió o nada relevante se movió.
pub fn patch_change_lines(
    previous: &LaneMeta,
    current: &LaneMeta,
    pool_champion_ids: &[i64],
) -> Vec<String> {
    if previous.patch.is_none() || current.patch.is_none() || previous.patch == current.patch {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for champion_id in pool_champion_ids {
        let (Some(before), Some(after)) =
            (previous.entry(*champion_id), current.entry(*champion_id))
        else {
            continue;
        };
        let wr_delta_pp = (after.win_rate - before.win_rate) * 100.0;
        if before.tier != after.tier {
            let direction = if after.tier < before.tier {
                "sube"
            } else {
                "baja"
            };
            lines.push(format!(
                "{} {}: {} → {} en {} (parche {})",
                after.champion_name,
                direction,
                before.tier_label(),
                after.tier_label(),
                current.role.label_es(),
                current.patch.as_deref().unwrap_or("?")
            ));
        } else if wr_delta_pp.abs() >= PATCH_WINRATE_ALERT_PP {
            lines.push(format!(
                "{}: winrate {:+.1} pp en {} (parche {}, ahora {:.1}%)",
                after.champion_name,
                wr_delta_pp,
                current.role.label_es(),
                current.patch.as_deref().unwrap_or("?"),
                after.win_rate * 100.0
            ));
        }
    }
    lines
}

/// Caché en disco de tier lists, una por rol.
#[derive(Debug, Clone)]
pub struct MetaCache {
    dir: PathBuf,
}

impl MetaCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, role: Role) -> PathBuf {
        self.dir.join(format!("meta-{}.json", role.slug()))
    }

    pub fn load(&self, role: Role) -> Option<LaneMeta> {
        let content = std::fs::read_to_string(self.path(role)).ok()?;
        serde_json::from_str(&content).ok()
    }

    pub fn save(&self, meta: &LaneMeta) -> CoreResult<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.path(meta.role), serde_json::to_string(meta)?)?;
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
            &json!({"data": {
                "Warwick": {"key": "19", "name": "Warwick"},
                "Ahri": {"key": "103", "name": "Ahri"},
                "LeeSin": {"key": "64", "name": "Lee Sin"}
            }}),
            &json!({"data": {}}),
            &json!([]),
            &json!({"data": {}}),
        )
        .unwrap()
    }

    fn payload() -> Value {
        // Forma real del MCP tras convertir el formato compacto.
        json!({"data": {"positions": {"jungle": [
            {"champion": "Lee Sin", "is_rip": false, "play": 541361, "win": 264117,
             "win_rate": 0.49, "pick_rate": 0.13, "ban_rate": 0.16, "tier": 1,
             "rank": 5, "rank_prev": 5, "rank_prev_patch": 8},
            {"champion": "Warwick", "is_rip": false, "play": 117606, "win": 60509,
             "win_rate": 0.51, "pick_rate": 0.03, "ban_rate": 0.02, "tier": 2,
             "rank": 13, "rank_prev": 13, "rank_prev_patch": 18},
            {"champion": "Inventado", "tier": 1, "rank": 1, "win_rate": 0.6,
             "pick_rate": 0.1, "ban_rate": 0.0, "play": 10}
        ]}}})
    }

    #[test]
    fn parses_lane_meta_and_skips_unknown_champions() {
        let dd = dd_fixture();
        let meta = parse_lane_meta(&payload(), Role::Jungle, Some("26.24".into()), &dd).unwrap();
        assert_eq!(meta.entries.len(), 2);
        // Ordenado por rank; el inventado fuera.
        assert_eq!(meta.entries[0].champion_name, "Lee Sin");
        let warwick = meta.entry(19).unwrap();
        assert_eq!(warwick.tier_label(), "T2");
        assert_eq!(warwick.rank_prev_patch, Some(18));
        assert!((warwick.win_rate - 0.51).abs() < 0.001);
        assert!(meta.is_fresh(now_unix()));
        assert!(!meta.is_fresh(now_unix() + META_TTL_SECS + 1));
    }

    #[test]
    fn patch_changes_only_on_new_patch_and_for_pool() {
        let dd = dd_fixture();
        let previous =
            parse_lane_meta(&payload(), Role::Jungle, Some("26.23".into()), &dd).unwrap();
        let mut current =
            parse_lane_meta(&payload(), Role::Jungle, Some("26.24".into()), &dd).unwrap();
        // Warwick sube de T2 a T1; Lee Sin solo mueve winrate 0.4 pp.
        current.entries.iter_mut().for_each(|e| {
            if e.champion_id == 19 {
                e.tier = 1;
            }
            if e.champion_id == 64 {
                e.win_rate += 0.004;
            }
        });
        let lines = patch_change_lines(&previous, &current, &[19, 64]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Warwick sube"));
        assert!(lines[0].contains("T2 → T1"));

        // Mismo parche: sin aviso aunque cambie el tier.
        let mut same_patch = current.clone();
        same_patch.patch = Some("26.23".into());
        assert!(patch_change_lines(&previous, &same_patch, &[19]).is_empty());

        // Fuera de la pool: sin aviso.
        assert!(patch_change_lines(&previous, &current, &[103]).is_empty());

        // Winrate que se mueve de verdad sin cambiar de tier.
        let mut wr = parse_lane_meta(&payload(), Role::Jungle, Some("26.24".into()), &dd).unwrap();
        wr.entries
            .iter_mut()
            .find(|e| e.champion_id == 19)
            .unwrap()
            .win_rate += 0.021;
        let lines = patch_change_lines(&previous, &wr, &[19]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("+2.1 pp"));
    }

    #[test]
    fn chaos_empty_or_changed_payload_is_none_not_panic() {
        let dd = dd_fixture();
        for payload in [
            json!({}),
            json!(null),
            json!({"data": null}),
            json!({"data": {"positions": {}}}),
            json!({"data": {"positions": {"jungle": []}}}),
            // Formato cambiado: claves renombradas, sin campeones.
            json!({"resultado": {"carril": "jungla", "lista": [{"nombre": "Warwick"}]}}),
            json!({"data": {"positions": {"jungle": [{"nombre": "Warwick", "nivel": 1}]}}}),
            json!({"data": {"positions": {"jungle": [{"champion": "Inventado"}]}}}),
            json!("texto suelto"),
            json!([1, 2, 3]),
        ] {
            assert!(
                parse_lane_meta(&payload, Role::Jungle, Some("26.24".into()), &dd).is_none(),
                "payload: {payload}"
            );
        }
    }

    #[test]
    fn meta_cache_round_trip() {
        let dir = std::env::temp_dir().join(format!("rift-meta-test-{}", std::process::id()));
        let cache = MetaCache::new(dir.clone());
        assert!(cache.load(Role::Jungle).is_none());
        let dd = dd_fixture();
        let meta = parse_lane_meta(&payload(), Role::Jungle, Some("26.24".into()), &dd).unwrap();
        cache.save(&meta).unwrap();
        assert_eq!(cache.load(Role::Jungle).unwrap(), meta);
        let _ = std::fs::remove_dir_all(dir);
    }
}
