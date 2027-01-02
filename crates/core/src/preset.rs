use crate::error::CoreResult;
use crate::model::{now_unix, RankedMode, Recommendation, RecommendationSource, Role};
use serde::Deserialize;
use std::path::Path;

/// Preset local editable por el usuario en `presets.json`.
/// Reserva cuando OP.GG no responde y no hay caché.
#[derive(Debug, Clone, Deserialize)]
pub struct Preset {
    pub champion_id: i64,
    pub champion_name: String,
    #[serde(default)]
    pub role: Role,
    pub primary_style_id: i64,
    pub sub_style_id: i64,
    pub rune_ids: Vec<i64>,
    pub spell_ids: Vec<i64>,
    #[serde(default)]
    pub starter_item_ids: Vec<i64>,
    #[serde(default)]
    pub core_item_ids: Vec<i64>,
    #[serde(default)]
    pub boots_item_id: Option<i64>,
    #[serde(default)]
    pub situational_item_ids: Vec<i64>,
    #[serde(default)]
    pub skill_order: Vec<String>,
}

impl Preset {
    pub fn to_recommendation(&self, role: Role) -> Recommendation {
        let mut rec = Recommendation {
            champion_id: self.champion_id,
            champion_name: self.champion_name.clone(),
            role,
            source: RecommendationSource::Preset,
            patch: None,
            win_rate: None,
            sample_size: None,
            primary_style_id: self.primary_style_id,
            sub_style_id: self.sub_style_id,
            rune_ids: self.rune_ids.clone(),
            spell_ids: self.spell_ids.clone(),
            starter_item_ids: self.starter_item_ids.clone(),
            core_item_ids: self.core_item_ids.clone(),
            boots_item_id: self.boots_item_id,
            purchase_order_ids: Vec::new(),
            situational_item_ids: self.situational_item_ids.clone(),
            skill_order: self.skill_order.clone(),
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
            fetched_at_unix: now_unix(),
        };
        rec.normalize_purchase_order();
        rec
    }
}

pub fn load_presets(path: &Path) -> CoreResult<Vec<Preset>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content)?)
}

pub fn find_preset(presets: &[Preset], champion_id: i64, role: Role) -> Option<Recommendation> {
    presets
        .iter()
        .find(|p| p.champion_id == champion_id && p.role == role)
        .or_else(|| {
            presets
                .iter()
                .find(|p| p.champion_id == champion_id && p.role == Role::Unknown)
        })
        .map(|p| p.to_recommendation(role))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_preset() {
        let json = r#"[{
            "champion_id": 103, "champion_name": "Ahri", "role": "mid",
            "primary_style_id": 8200, "sub_style_id": 8300,
            "rune_ids": [8214,8226,8210,8237,8347,8304,5008,5008,5001],
            "spell_ids": [4,12], "core_item_ids": [6655,3020],
            "skill_order": ["Q","W","E"]
        }]"#;
        let presets: Vec<Preset> = serde_json::from_str(json).unwrap();
        let rec = find_preset(&presets, 103, Role::Mid).unwrap();
        assert_eq!(rec.source, RecommendationSource::Preset);
        assert_eq!(rec.rune_ids.len(), 9);
        assert!(find_preset(&presets, 999, Role::Mid).is_none());
    }
}
