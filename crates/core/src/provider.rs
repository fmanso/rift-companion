use crate::cache::RecommendationCache;
use crate::datadragon::DataDragon;
use crate::error::{CoreError, CoreResult};
use crate::meta::{patch_change_lines, LaneMeta, MetaCache};
use crate::model::{patch_of_version, ChampionRef, RankedMode, Recommendation, Role};
use crate::opgg::OpggClient;
use crate::preset::{find_preset, Preset};
use crate::store::Store;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Muestra local mínima para que el colector mande sobre OP.GG.
pub const LOCAL_MAIN_MIN_SAMPLE: u64 = 500;

/// Tier de OP.GG para la variante Challenger (v0.17).
pub const CHALLENGER_TIER: &str = "challenger";

/// Recomendación principal y, si existe, la de la otra fuente como
/// contraste etiquetado. Nunca se promedian fuentes: cada una conserva
/// su parche y su tamaño de muestra.
#[derive(Debug, Clone, PartialEq)]
pub struct RecommendationBundle {
    pub main: Recommendation,
    pub contrast: Option<Recommendation>,
    /// Alternativa local de mayor winrate (v0.8), si el colector tiene
    /// una página con muestra suficiente. La cualificación final
    /// (distinta y mejor que la principal) la decide `variants`.
    pub winrate_alternative: Option<Recommendation>,
    /// Build de Challenger de OP.GG (v0.17), si OP.GG la devuelve
    /// para este campeón/rol/modo. La cualificación (difiere de la
    /// principal, muestra mínima) la decide `variants`.
    pub challenger: Option<Recommendation>,
    /// Por qué manda la principal (regla de tamaño de muestra).
    pub decision_note: String,
}

/// Fuente de recomendaciones: OP.GG + caché + presets y, cuando el
/// colector local tiene muestra, los agregados propios de la API de Riot.
pub trait RecommendationProvider: Send + Sync {
    fn recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> impl Future<Output = CoreResult<RecommendationBundle>> + Send;
}

/// Regla de fuente acordada, pura y testeable:
/// - muestra local ≥ 500: manda local, OP.GG como contraste;
/// - muestra local menor (pero existente): manda OP.GG y la local
///   queda como nota/contraste etiquetado con su n;
/// - sin local: manda OP.GG; sin OP.GG: manda lo que haya.
pub fn choose_bundle(
    local: Option<Recommendation>,
    opgg: Option<Recommendation>,
) -> Option<RecommendationBundle> {
    match (local, opgg) {
        (Some(local), Some(opgg)) => {
            let n = local.sample_size.unwrap_or(0);
            if n >= LOCAL_MAIN_MIN_SAMPLE {
                let note = format!(
                    "Manda tu colector local: n={n} ≥ {LOCAL_MAIN_MIN_SAMPLE} en este \
                     parche. OP.GG queda como contraste, sin mezclar poblaciones."
                );
                Some(RecommendationBundle {
                    main: with_note(local, &note),
                    contrast: Some(opgg),
                    winrate_alternative: None,
                    challenger: None,
                    decision_note: note,
                })
            } else {
                let note = format!(
                    "Manda OP.GG: tu muestra local aún es n={n} (< {LOCAL_MAIN_MIN_SAMPLE}). \
                     La local se muestra como contraste etiquetado."
                );
                Some(RecommendationBundle {
                    main: with_note(opgg, &note),
                    contrast: Some(local),
                    winrate_alternative: None,
                    challenger: None,
                    decision_note: note,
                })
            }
        }
        (Some(local), None) => {
            let n = local.sample_size.unwrap_or(0);
            let note = format!(
                "Solo hay recomendación local (n={n}); OP.GG no respondió o no tiene datos."
            );
            Some(RecommendationBundle {
                main: with_note(local, &note),
                contrast: None,
                winrate_alternative: None,
                challenger: None,
                decision_note: note,
            })
        }
        (None, Some(opgg)) => Some(RecommendationBundle {
            main: opgg,
            contrast: None,
            winrate_alternative: None,
            challenger: None,
            decision_note: "Sin muestra local todavía: manda OP.GG. Pon en marcha el \
                            colector para construir tu propia muestra."
                .to_string(),
        }),
        (None, None) => None,
    }
}

fn with_note(mut rec: Recommendation, note: &str) -> Recommendation {
    rec.source_note = Some(note.to_string());
    rec
}

pub struct CompositeProvider {
    opgg: Mutex<OpggClient>,
    cache: RecommendationCache,
    presets: Vec<Preset>,
    dd: Arc<DataDragon>,
    store: Option<Arc<Store>>,
    meta_cache: Option<MetaCache>,
}

impl CompositeProvider {
    pub fn new(
        cache: RecommendationCache,
        presets: Vec<Preset>,
        dd: Arc<DataDragon>,
    ) -> CoreResult<Self> {
        Ok(Self {
            opgg: Mutex::new(OpggClient::new()?),
            cache,
            presets,
            dd,
            store: None,
            meta_cache: None,
        })
    }

    /// Sustituye el endpoint MCP de OP.GG (tests de degradación con
    /// un endpoint muerto; la app no lo usa).
    pub fn with_opgg_endpoint(mut self, endpoint: String) -> CoreResult<Self> {
        self.opgg = Mutex::new(OpggClient::with_endpoint(endpoint)?);
        Ok(self)
    }

    pub fn with_store(mut self, store: Arc<Store>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn with_meta_cache(mut self, meta_cache: MetaCache) -> Self {
        self.meta_cache = Some(meta_cache);
        self
    }

    /// Tier list de un carril (v0.9) con caché de 24 h. Al refrescar
    /// con parche nuevo se calculan los cambios de la pool y se
    /// guardan con la instantánea; si OP.GG falla, se sirve la caché
    /// aunque haya caducado, etiquetada por su fecha en la UI.
    pub async fn lane_meta(&self, role: Role, pool_champion_ids: &[i64]) -> CoreResult<LaneMeta> {
        let cached = self.meta_cache.as_ref().and_then(|cache| cache.load(role));
        if let Some(meta) = &cached {
            if meta.is_fresh(crate::model::now_unix()) {
                return Ok(meta.clone());
            }
        }
        let live = {
            let mut client = self.opgg.lock().await;
            client.lane_meta(role, &self.dd).await
        };
        match live {
            Ok(mut meta) => {
                if let Some(previous) = &cached {
                    let changes = patch_change_lines(previous, &meta, pool_champion_ids);
                    if !changes.is_empty() {
                        meta.patch_changes = changes;
                    } else if previous.patch == meta.patch {
                        // Mismo parche: conserva el aviso del cambio anterior.
                        meta.patch_changes = previous.patch_changes.clone();
                    }
                }
                if let Some(cache) = &self.meta_cache {
                    let _ = cache.save(&meta);
                }
                Ok(meta)
            }
            Err(error) => match cached {
                Some(meta) => Ok(meta),
                None => Err(error),
            },
        }
    }

    /// Recomendación local desde los agregados del colector, si hay
    /// almacén y muestra para el parche actual.
    fn local_recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> Option<Recommendation> {
        let store = self.store.as_ref()?;
        let patch = patch_of_version(&self.dd.version)?;
        let aggregate = store.aggregate(champion.id, role, mode, &patch);
        let dd = self.dd.clone();
        let rec = aggregate.to_recommendation(
            champion.id,
            &champion.name,
            role,
            mode,
            &patch,
            move |id| {
                dd.champion(id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| format!("Campeón {id}"))
            },
        )?;
        // Si algún ID ya no existe en este parche, no se ofrece.
        self.dd.validate(&rec).ok()?;
        Some(rec)
    }

    /// Alternativa local de mayor winrate desde los agregados, si hay
    /// almacén y una página con muestra suficiente en este parche.
    fn local_winrate_alternative(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> Option<Recommendation> {
        let store = self.store.as_ref()?;
        let patch = patch_of_version(&self.dd.version)?;
        let aggregate = store.aggregate(champion.id, role, mode, &patch);
        let dd = self.dd.clone();
        let rec = aggregate.winrate_alternative(
            champion.id,
            &champion.name,
            role,
            mode,
            &patch,
            move |id| {
                dd.champion(id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| format!("Campeón {id}"))
            },
        )?;
        self.dd.validate(&rec).ok()?;
        Some(rec)
    }

    /// Bundle sin red: solo colector local y caché fresca de OP.GG.
    /// Para el asistente de draft, que no debe machacar OP.GG pidiendo
    /// cada campeón de la pool en cada selección.
    pub fn cached_bundle(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> Option<RecommendationBundle> {
        let local = self.local_recommendation(champion, role, mode);
        let opgg = self
            .cache
            .get_fresh(champion.id, role, mode)
            .filter(|rec| self.dd.validate(rec).is_ok());
        let mut bundle = choose_bundle(local, opgg)?;
        bundle.winrate_alternative = self.local_winrate_alternative(champion, role, mode);
        // Challenger solo desde caché fresca: sin red en el draft.
        bundle.challenger = self
            .cache
            .get_fresh_tier(champion.id, role, mode, Some(CHALLENGER_TIER))
            .filter(|rec| self.dd.validate(rec).is_ok());
        Some(bundle)
    }

    /// Matchups locales de un campeón (n≥30) como evidencia de draft.
    pub fn local_matchups(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
    ) -> Vec<crate::draft::MatchupEvidence> {
        let Some(store) = self.store.as_ref() else {
            return Vec::new();
        };
        let Some(patch) = patch_of_version(&self.dd.version) else {
            return Vec::new();
        };
        store
            .aggregate(champion_id, role, mode, &patch)
            .matchups
            .iter()
            .filter(|matchup| matchup.games >= 30)
            .map(|matchup| crate::draft::MatchupEvidence {
                opponent_id: matchup.value,
                win_rate: matchup.win_rate(),
                games: matchup.games,
                source: "local",
            })
            .collect()
    }

    async fn opgg_recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> CoreResult<Recommendation> {
        if let Some(cached) = self.cache.get_fresh(champion.id, role, mode) {
            if self.dd.validate(&cached).is_ok() {
                return Ok(cached);
            }
        }

        let live = {
            let mut client = self.opgg.lock().await;
            client
                .champion_analysis(champion, role, mode, &self.dd)
                .await
        };

        match live {
            Ok(rec) => {
                let _ = self.cache.put(&rec);
                Ok(rec)
            }
            Err(live_error) => {
                if let Some(stale) = self.cache.get_any(champion.id, role, mode) {
                    if self.dd.validate(&stale).is_ok() {
                        return Ok(stale);
                    }
                }
                if let Some(mut preset) = find_preset(&self.presets, champion.id, role) {
                    preset.mode = mode;
                    self.dd.validate(&preset)?;
                    return Ok(preset);
                }
                Err(CoreError::msg(format!(
                    "sin recomendación para {}: {live_error}. \
                     Añade un preset en presets.json como reserva.",
                    champion.name
                )))
            }
        }
    }

    /// Build Challenger de OP.GG (v0.17): caché por tier con el
    /// mismo TTL que la principal, una sola petición cuando se pide
    /// recomendación (nunca en cada poll: la caché fresca manda).
    /// Sin datos Challenger o con OP.GG caído devuelve `None` y la
    /// variante simplemente no aparece; jamás un preset disfrazado.
    async fn challenger_recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> Option<Recommendation> {
        if let Some(cached) =
            self.cache
                .get_fresh_tier(champion.id, role, mode, Some(CHALLENGER_TIER))
        {
            if self.dd.validate(&cached).is_ok() {
                return Some(cached);
            }
        }
        let live = {
            let mut client = self.opgg.lock().await;
            client
                .champion_analysis_tier(champion, role, mode, Some(CHALLENGER_TIER), &self.dd)
                .await
        };
        match live {
            Ok(rec) => {
                let _ = self.cache.put_tier(&rec, Some(CHALLENGER_TIER));
                Some(rec)
            }
            Err(_) => self
                .cache
                .get_any_tier(champion.id, role, mode, Some(CHALLENGER_TIER))
                .filter(|rec| self.dd.validate(rec).is_ok()),
        }
    }
}

impl RecommendationProvider for CompositeProvider {
    async fn recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> CoreResult<RecommendationBundle> {
        let local = self.local_recommendation(champion, role, mode);
        // Con muestra local amplia no hace falta gastar la llamada a
        // OP.GG si la caché fresca ya da el contraste.
        let opgg = match self.opgg_recommendation(champion, role, mode).await {
            Ok(rec) => Some(rec),
            Err(error) => {
                if local.is_none() {
                    return Err(error);
                }
                None
            }
        };
        let opgg_is_preset = matches!(
            opgg.as_ref().map(|rec| rec.source),
            Some(crate::model::RecommendationSource::Preset)
        );
        let mut bundle = choose_bundle(local, opgg)
            .ok_or_else(|| CoreError::msg(format!("sin recomendación para {}", champion.name)))?;
        bundle.winrate_alternative = self.local_winrate_alternative(champion, role, mode);
        // Challenger: segunda petición solo si OP.GG respondió de
        // verdad (si cayó a preset, no se insiste) y la principal no
        // es ya de ese tier (nunca lo es: la principal agrega todos).
        if !opgg_is_preset {
            bundle.challenger = self.challenger_recommendation(champion, role, mode).await;
        }
        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RecommendationSource;

    fn rec(source: RecommendationSource, sample: u64) -> Recommendation {
        Recommendation {
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
            source,
            patch: Some("16.24".into()),
            win_rate: Some(0.52),
            sample_size: Some(sample),
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            spell_ids: vec![4, 11],
            starter_item_ids: vec![1102],
            core_item_ids: vec![6631],
            boots_item_id: None,
            purchase_order_ids: Vec::new(),
            situational_item_ids: vec![],
            skill_order: vec!["W".into(), "Q".into(), "E".into()],
            skill_sequence: vec![],
            mode: RankedMode::SoloDuo,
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
    fn local_wins_at_or_above_500_sample() {
        let bundle = choose_bundle(
            Some(rec(RecommendationSource::Local, 500)),
            Some(rec(RecommendationSource::Opgg, 173_535)),
        )
        .unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::Local);
        assert_eq!(bundle.contrast.unwrap().source, RecommendationSource::Opgg);
        assert!(bundle.decision_note.contains("n=500"));
    }

    #[test]
    fn opgg_wins_below_500_with_local_as_contrast() {
        let bundle = choose_bundle(
            Some(rec(RecommendationSource::Local, 499)),
            Some(rec(RecommendationSource::Opgg, 173_535)),
        )
        .unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::Opgg);
        let contrast = bundle.contrast.unwrap();
        assert_eq!(contrast.source, RecommendationSource::Local);
        assert_eq!(contrast.sample_size, Some(499));
        assert!(bundle.decision_note.contains("n=499"));
    }

    #[test]
    fn single_source_cases() {
        let bundle = choose_bundle(Some(rec(RecommendationSource::Local, 12)), None).unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::Local);
        assert!(bundle.contrast.is_none());

        let bundle = choose_bundle(None, Some(rec(RecommendationSource::Opgg, 1000))).unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::Opgg);
        assert!(bundle.decision_note.contains("Sin muestra local"));

        assert!(choose_bundle(None, None).is_none());
    }

    fn dd_fixture() -> DataDragon {
        use serde_json::json;
        DataDragon::from_json(
            "15.1.1".into(),
            &json!({"data": {"Ahri": {"key": "103", "name": "Ahri"}}}),
            &json!({"data": {
                "1056": {"name": "Doran's Ring"},
                "6655": {"name": "Luden's Companion"},
                "3020": {"name": "Sorcerer's Shoes"}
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

    fn ahri_rec(source: RecommendationSource, fetched_at_unix: u64) -> Recommendation {
        let mut rec = rec(source, 1000);
        rec.champion_id = 103;
        rec.champion_name = "Ahri".into();
        rec.role = Role::Mid;
        rec.rune_ids = vec![8214, 8226, 8210, 8237, 8347, 8304, 5005, 5008, 5001];
        rec.spell_ids = vec![4, 12];
        rec.starter_item_ids = vec![1056];
        rec.core_item_ids = vec![6655];
        rec.boots_item_id = Some(3020);
        rec.fetched_at_unix = fetched_at_unix;
        rec
    }

    /// Caos de fuente: con OP.GG caído (endpoint muerto) la
    /// recomendación degrada a caché caducada etiquetada, sin caché
    /// a preset, y sin nada a un error claro. Nunca a datos frescos
    /// inventados.
    #[tokio::test]
    async fn chaos_dead_opgg_degrades_to_stale_cache_then_preset() {
        let champion = ChampionRef {
            id: 103,
            key: "Ahri".into(),
            name: "Ahri".into(),
        };
        let dead = "http://127.0.0.1:1/mcp".to_string();
        let base = std::env::temp_dir().join(format!("rift-provider-chaos-{}", std::process::id()));

        // 1) Caché caducada: se sirve etiquetada como tal.
        let cache = RecommendationCache::with_ttl(base.join("con-cache"), 3600);
        cache
            .put(&ahri_rec(
                RecommendationSource::Opgg,
                crate::model::now_unix() - 7200,
            ))
            .unwrap();
        let provider = CompositeProvider::new(cache, Vec::new(), Arc::new(dd_fixture()))
            .unwrap()
            .with_opgg_endpoint(dead.clone())
            .unwrap();
        let bundle = provider
            .recommendation(&champion, Role::Mid, RankedMode::SoloDuo)
            .await
            .unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::StaleCache);
        assert_eq!(bundle.main.champion_id, 103);

        // 2) Sin caché pero con preset: manda el preset.
        let preset = Preset {
            champion_id: 103,
            champion_name: "Ahri".into(),
            role: Role::Mid,
            primary_style_id: 8200,
            sub_style_id: 8300,
            rune_ids: vec![8214, 8226, 8210, 8237, 8347, 8304, 5005, 5008, 5001],
            spell_ids: vec![4, 12],
            starter_item_ids: vec![1056],
            core_item_ids: vec![6655],
            boots_item_id: Some(3020),
            situational_item_ids: Vec::new(),
            skill_order: vec!["Q".into(), "W".into(), "E".into()],
        };
        let cache = RecommendationCache::with_ttl(base.join("sin-cache"), 3600);
        let provider = CompositeProvider::new(cache, vec![preset], Arc::new(dd_fixture()))
            .unwrap()
            .with_opgg_endpoint(dead.clone())
            .unwrap();
        let bundle = provider
            .recommendation(&champion, Role::Mid, RankedMode::SoloDuo)
            .await
            .unwrap();
        assert_eq!(bundle.main.source, RecommendationSource::Preset);

        // 3) Sin caché ni preset: error claro, no recomendación falsa.
        let cache = RecommendationCache::with_ttl(base.join("vacia"), 3600);
        let provider = CompositeProvider::new(cache, Vec::new(), Arc::new(dd_fixture()))
            .unwrap()
            .with_opgg_endpoint(dead)
            .unwrap();
        let error = provider
            .recommendation(&champion, Role::Mid, RankedMode::SoloDuo)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("sin recomendación"), "{error}");

        let _ = std::fs::remove_dir_all(base);
    }
}
