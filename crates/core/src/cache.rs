use crate::error::CoreResult;
use crate::model::{now_unix, RankedMode, Recommendation, RecommendationSource, Role};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_TTL_SECS: u64 = 12 * 3600;

#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry {
    fetched_at_unix: u64,
    recommendation: Recommendation,
}

/// Caché en disco de recomendaciones, una por campeón y rol.
#[derive(Debug, Clone)]
pub struct RecommendationCache {
    dir: PathBuf,
    ttl_secs: u64,
}

impl RecommendationCache {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            ttl_secs: DEFAULT_TTL_SECS,
        }
    }

    pub fn with_ttl(dir: PathBuf, ttl_secs: u64) -> Self {
        Self { dir, ttl_secs }
    }

    /// Caché separada por tier (v0.17): la build Challenger no pisa
    /// ni se confunde con la principal de todos los tiers.
    fn path_tier(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        tier: Option<&str>,
    ) -> PathBuf {
        match tier {
            Some(tier) => self.dir.join(format!(
                "rec-{champion_id}-{}-{}-{tier}.json",
                role.slug(),
                mode.slug()
            )),
            None => self.dir.join(format!(
                "rec-{champion_id}-{}-{}.json",
                role.slug(),
                mode.slug()
            )),
        }
    }

    pub fn put(&self, rec: &Recommendation) -> CoreResult<()> {
        self.put_tier(rec, None)
    }

    pub fn put_tier(&self, rec: &Recommendation, tier: Option<&str>) -> CoreResult<()> {
        std::fs::create_dir_all(&self.dir)?;
        let entry = CacheEntry {
            fetched_at_unix: rec.fetched_at_unix,
            recommendation: rec.clone(),
        };
        std::fs::write(
            self.path_tier(rec.champion_id, rec.role, rec.mode, tier),
            serde_json::to_string(&entry)?,
        )?;
        Ok(())
    }

    fn read_tier(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        tier: Option<&str>,
    ) -> Option<CacheEntry> {
        let content =
            std::fs::read_to_string(self.path_tier(champion_id, role, mode, tier)).ok()?;
        serde_json::from_str(&content).ok()
    }

    pub fn is_fresh(&self, fetched_at_unix: u64, now: u64) -> bool {
        now.saturating_sub(fetched_at_unix) < self.ttl_secs
    }

    /// Recomendación en caché si sigue dentro del TTL.
    pub fn get_fresh(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
    ) -> Option<Recommendation> {
        self.get_fresh_tier(champion_id, role, mode, None)
    }

    pub fn get_fresh_tier(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        tier: Option<&str>,
    ) -> Option<Recommendation> {
        let entry = self.read_tier(champion_id, role, mode, tier)?;
        if self.is_fresh(entry.fetched_at_unix, now_unix()) {
            let mut rec = entry.recommendation;
            rec.source = RecommendationSource::Cache;
            Some(rec)
        } else {
            None
        }
    }

    /// Recomendación en caché aunque haya caducado, etiquetada como tal.
    /// Es la reserva cuando la fuente en vivo no responde.
    pub fn get_any(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
    ) -> Option<Recommendation> {
        self.get_any_tier(champion_id, role, mode, None)
    }

    pub fn get_any_tier(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        tier: Option<&str>,
    ) -> Option<Recommendation> {
        let entry = self.read_tier(champion_id, role, mode, tier)?;
        let mut rec = entry.recommendation;
        rec.source = if self.is_fresh(entry.fetched_at_unix, now_unix()) {
            RecommendationSource::Cache
        } else {
            RecommendationSource::StaleCache
        };
        Some(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RecommendationSource;

    fn sample(fetched_at: u64) -> Recommendation {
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
            starter_item_ids: vec![],
            core_item_ids: vec![6655],
            boots_item_id: None,
            purchase_order_ids: Vec::new(),
            situational_item_ids: vec![],
            skill_order: vec!["Q".into()],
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
            fetched_at_unix: fetched_at,
        }
    }

    #[test]
    fn ttl_decides_fresh_vs_stale() {
        let dir = std::env::temp_dir().join(format!("rift-cache-test-{}", std::process::id()));
        let cache = RecommendationCache::with_ttl(dir.clone(), 3600);
        let now = now_unix();

        cache.put(&sample(now)).unwrap();
        assert!(cache
            .get_fresh(103, Role::Mid, RankedMode::SoloDuo)
            .is_some());
        assert_eq!(
            cache
                .get_any(103, Role::Mid, RankedMode::SoloDuo)
                .unwrap()
                .source,
            RecommendationSource::Cache
        );

        cache.put(&sample(now - 7200)).unwrap();
        assert!(cache
            .get_fresh(103, Role::Mid, RankedMode::SoloDuo)
            .is_none());
        assert_eq!(
            cache
                .get_any(103, Role::Mid, RankedMode::SoloDuo)
                .unwrap()
                .source,
            RecommendationSource::StaleCache
        );

        // La caché distingue SoloQ de Flex.
        cache.put(&sample(now)).unwrap();
        assert!(cache
            .get_fresh(103, Role::Mid, RankedMode::SoloDuo)
            .is_some());
        assert!(cache.get_fresh(103, Role::Mid, RankedMode::Flex).is_none());
        assert!(cache.get_any(103, Role::Mid, RankedMode::Flex).is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tier_cache_is_separate_from_principal() {
        // La build Challenger (v0.17) no pisa la principal ni se
        // sirve en su lugar, y viceversa.
        let dir = std::env::temp_dir().join(format!("rift-cache-tier-{}", std::process::id()));
        let cache = RecommendationCache::with_ttl(dir.clone(), 3600);
        let now = now_unix();
        let mut principal = sample(now);
        principal.core_item_ids = vec![6655];
        let mut challenger = sample(now);
        challenger.core_item_ids = vec![3089];
        cache.put(&principal).unwrap();
        cache.put_tier(&challenger, Some("challenger")).unwrap();
        assert_eq!(
            cache
                .get_fresh(103, Role::Mid, RankedMode::SoloDuo)
                .unwrap()
                .core_item_ids,
            vec![6655]
        );
        assert_eq!(
            cache
                .get_fresh_tier(103, Role::Mid, RankedMode::SoloDuo, Some("challenger"))
                .unwrap()
                .core_item_ids,
            vec![3089]
        );
        assert!(cache
            .get_any_tier(103, Role::Mid, RankedMode::Flex, Some("challenger"))
            .is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
