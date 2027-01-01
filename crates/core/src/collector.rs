//! Colector local: muestrea partidas ranked de tu bracket con la API
//! oficial de Riot para alimentar los agregados de tu pool.
//!
//! - Semillas: jugadores de tu tier/división (league-v4).
//! - De cada semilla, sus partidas recientes de la cola elegida;
//!   detalle solo de las no vistas y del parche actual.
//! - Timeline solo si en la partida juega un campeón de tu pool
//!   (orden de habilidades y de compra).
//! - Lo lanza el botón de la UI o, si el usuario lo activó, el
//!   programador automático de la app (ver `coverage`); se puede
//!   detener y al reanudar no reprocesa partidas ya vistas (dedupe
//!   en SQLite). Con poca cobertura, las semillas pueden venir también
//!   de divisiones vecinas del bracket.
//! - El ritmo lo marca el limitador de clave personal del cliente Riot;
//!   un 429 se respeta esperando `Retry-After` dentro del cliente.

use crate::error::CoreResult;
use crate::model::{now_unix, RankedMode};
use crate::riot::{MatchDetail, MatchTimeline, RiotClient, RiotError};
use crate::settings::PoolEntry;
use crate::store::Store;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Fuente de partidas del colector. La implementación real es
/// `RiotClient`; los tests usan una falsa sin red.
pub trait MatchSource: Send + Sync {
    fn seed_puuids(
        &self,
        mode: RankedMode,
        tier: &str,
        division: &str,
        page: u32,
    ) -> impl Future<Output = Result<Vec<String>, RiotError>> + Send;
    fn match_ids(
        &self,
        puuid: &str,
        mode: RankedMode,
        count: u32,
    ) -> impl Future<Output = Result<Vec<String>, RiotError>> + Send;
    fn match_detail(
        &self,
        match_id: &str,
    ) -> impl Future<Output = Result<MatchDetail, RiotError>> + Send;
    fn match_timeline(
        &self,
        match_id: &str,
    ) -> impl Future<Output = Result<MatchTimeline, RiotError>> + Send;
}

impl MatchSource for RiotClient {
    async fn seed_puuids(
        &self,
        mode: RankedMode,
        tier: &str,
        division: &str,
        page: u32,
    ) -> Result<Vec<String>, RiotError> {
        RiotClient::seed_puuids(self, mode, tier, division, page).await
    }

    async fn match_ids(
        &self,
        puuid: &str,
        mode: RankedMode,
        count: u32,
    ) -> Result<Vec<String>, RiotError> {
        RiotClient::match_ids(self, puuid, mode, 0, count).await
    }

    async fn match_detail(&self, match_id: &str) -> Result<MatchDetail, RiotError> {
        RiotClient::match_detail(self, match_id).await
    }

    async fn match_timeline(&self, match_id: &str) -> Result<MatchTimeline, RiotError> {
        RiotClient::match_timeline(self, match_id).await
    }
}

#[derive(Debug, Clone)]
pub struct CollectorConfig {
    pub mode: RankedMode,
    pub tier: String,
    pub division: String,
    /// Parche actual ("16.24"); solo se procesan partidas de este parche.
    pub patch: String,
    pub pool: Vec<PoolEntry>,
    /// Divisiones vecinas de las que también sembrar cuando la pool
    /// tiene poca cobertura. Vacío = solo el bracket propio. El
    /// bracket propio conserva la mayoría de las semillas.
    pub neighbor_brackets: Vec<(String, String)>,
    /// Semillas a reunir por tanda.
    pub max_seeds: usize,
    /// Partidas recientes a mirar por semilla.
    pub matches_per_seed: u32,
    /// Tope de partidas nuevas por tanda (0 = sin tope).
    pub max_new_matches: usize,
}

impl CollectorConfig {
    pub fn pool_champion_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.pool.iter().map(|entry| entry.champion_id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// Divisiones vecinas de un bracket, de más cercana a más lejana en
/// la escalera. En los extremos se cruza de tier (Oro I ↔ Platino IV).
/// En apex (Master+) no hay divisiones vecinas útiles: la escalera es
/// por LP y sembrar de Diamante mezclaría otro nivel de juego.
pub fn neighboring_brackets(tier: &str, division: &str) -> Vec<(String, String)> {
    const TIERS: [&str; 7] = [
        "IRON", "BRONZE", "SILVER", "GOLD", "PLATINUM", "EMERALD", "DIAMOND",
    ];
    const DIVISIONS: [&str; 4] = ["IV", "III", "II", "I"];
    let Some(tier_index) = TIERS.iter().position(|t| *t == tier) else {
        return Vec::new();
    };
    let Some(division_index) = DIVISIONS.iter().position(|d| *d == division) else {
        return Vec::new();
    };
    // Posición lineal en la escalera: cada tier son 4 divisiones.
    let position = tier_index * 4 + division_index;
    let mut neighbors = Vec::new();
    for delta in [1isize, -1] {
        let neighbor = position as isize + delta;
        if neighbor < 0 || neighbor >= (TIERS.len() * 4) as isize {
            continue;
        }
        let neighbor = neighbor as usize;
        neighbors.push((
            TIERS[neighbor / 4].to_string(),
            DIVISIONS[neighbor % 4].to_string(),
        ));
    }
    neighbors
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CollectorProgress {
    pub running: bool,
    pub message: String,
    pub seeds_total: usize,
    pub seeds_done: usize,
    pub matches_processed: usize,
    pub matches_skipped: usize,
    pub timelines_fetched: usize,
    pub errors: usize,
    /// Observaciones acumuladas por campeón de la pool (nombre -> n).
    pub pool_observations: HashMap<String, u64>,
    pub last_error: Option<String>,
}

impl CollectorProgress {
    pub fn summary_es(&self) -> String {
        let mut lines = vec![self.message.clone()];
        lines.push(format!(
            "Semillas {}/{} · partidas nuevas {} · descartadas {} · timelines {} · errores {}",
            self.seeds_done,
            self.seeds_total,
            self.matches_processed,
            self.matches_skipped,
            self.timelines_fetched,
            self.errors
        ));
        if !self.pool_observations.is_empty() {
            let mut pool: Vec<(&String, &u64)> = self.pool_observations.iter().collect();
            pool.sort_by(|a, b| a.0.cmp(b.0));
            lines.push(
                pool.iter()
                    .map(|(name, n)| format!("{name}: n={n}"))
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        if let Some(error) = &self.last_error {
            lines.push(format!("Último error: {error}"));
        }
        lines.join("\n")
    }
}

/// No reescanear la misma semilla antes de este tiempo.
const SEED_RESCAN_SECS: u64 = 6 * 3600;

pub struct Collector<S: MatchSource> {
    source: S,
    store: Arc<Store>,
    stop: Arc<AtomicBool>,
}

impl<S: MatchSource> Collector<S> {
    pub fn new(source: S, store: Arc<Store>, stop: Arc<AtomicBool>) -> Self {
        Self {
            source,
            store,
            stop,
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn refresh_pool_counts(&self, config: &CollectorConfig, progress: &mut CollectorProgress) {
        progress.pool_observations = config
            .pool
            .iter()
            .map(|entry| {
                (
                    format!("{} {}", entry.champion_name, entry.role.label_es()),
                    self.store.observation_count(
                        entry.champion_id,
                        entry.role,
                        config.mode,
                        &config.patch,
                    ),
                )
            })
            .collect();
    }

    /// Ejecuta una tanda de muestreo hasta agotar semillas, llegar al
    /// tope o recibir la orden de parar. `on_progress` recibe cada
    /// avance para pintar la UI.
    pub async fn run(
        &self,
        config: &CollectorConfig,
        mut on_progress: impl FnMut(&CollectorProgress),
    ) -> CoreResult<CollectorProgress> {
        let mut progress = CollectorProgress {
            running: true,
            message: format!(
                "Reuniendo semillas de {} {} ({})…",
                crate::riot::tier_label_es(&config.tier),
                config.division,
                config.mode.label_es()
            ),
            ..Default::default()
        };
        self.refresh_pool_counts(config, &mut progress);
        on_progress(&progress);

        // Semillas: páginas de la escalera hasta reunir las pedidas.
        // Con divisiones vecinas (poca cobertura), el bracket propio
        // se queda con dos tercios y las vecinas completan el resto;
        // si un bracket da pocas semillas, el siguiente rellena.
        let mut brackets: Vec<(String, String, usize)> = Vec::new();
        if config.neighbor_brackets.is_empty() {
            brackets.push((
                config.tier.clone(),
                config.division.clone(),
                config.max_seeds,
            ));
        } else {
            let primary_target = (config.max_seeds * 2).div_ceil(3);
            brackets.push((config.tier.clone(), config.division.clone(), primary_target));
            let neighbor_count = config.neighbor_brackets.len();
            for (index, (tier, division)) in config.neighbor_brackets.iter().enumerate() {
                let remaining = config.max_seeds - primary_target;
                let share = remaining * (index + 1) / neighbor_count;
                brackets.push((tier.clone(), division.clone(), primary_target + share));
            }
        }
        let mut seeds: Vec<String> = Vec::new();
        'brackets: for (tier, division, target) in &brackets {
            let mut page = 1u32;
            while seeds.len() < *target && !self.stopped() {
                match self
                    .source
                    .seed_puuids(config.mode, tier, division, page)
                    .await
                {
                    Ok(puuids) => {
                        if puuids.is_empty() {
                            break;
                        }
                        for puuid in puuids {
                            if seeds.len() >= *target {
                                break;
                            }
                            if !seeds.contains(&puuid) {
                                seeds.push(puuid);
                            }
                        }
                        page += 1;
                    }
                    Err(RiotError::InvalidKey(status)) => {
                        progress.running = false;
                        progress.message = RiotError::InvalidKey(status).to_string();
                        on_progress(&progress);
                        return Ok(progress);
                    }
                    Err(e) => {
                        progress.errors += 1;
                        progress.last_error = Some(e.to_string());
                        break 'brackets;
                    }
                }
            }
        }
        seeds.truncate(config.max_seeds);
        progress.seeds_total = seeds.len();
        progress.message = format!(
            "Muestreando {} semillas del parche {}…",
            seeds.len(),
            config.patch
        );
        on_progress(&progress);

        let pool_ids = config.pool_champion_ids();
        'seeds: for puuid in &seeds {
            if self.stopped() {
                break;
            }
            if let Some(last) = self.store.seed_last_scanned(puuid) {
                if now_unix().saturating_sub(last) < SEED_RESCAN_SECS {
                    progress.seeds_done += 1;
                    on_progress(&progress);
                    continue;
                }
            }
            let match_ids = match self
                .source
                .match_ids(puuid, config.mode, config.matches_per_seed)
                .await
            {
                Ok(ids) => ids,
                Err(RiotError::InvalidKey(status)) => {
                    progress.message = RiotError::InvalidKey(status).to_string();
                    break 'seeds;
                }
                Err(e) => {
                    progress.errors += 1;
                    progress.last_error = Some(e.to_string());
                    progress.seeds_done += 1;
                    on_progress(&progress);
                    continue;
                }
            };

            for match_id in &match_ids {
                if self.stopped() {
                    break 'seeds;
                }
                if config.max_new_matches > 0
                    && progress.matches_processed >= config.max_new_matches
                {
                    progress.message = format!(
                        "Tope de la tanda alcanzado ({} partidas nuevas).",
                        config.max_new_matches
                    );
                    break 'seeds;
                }
                if self.store.is_seen(match_id) {
                    continue;
                }
                let detail = match self.source.match_detail(match_id).await {
                    Ok(detail) => detail,
                    Err(RiotError::InvalidKey(status)) => {
                        progress.message = RiotError::InvalidKey(status).to_string();
                        break 'seeds;
                    }
                    Err(e) => {
                        progress.errors += 1;
                        progress.last_error = Some(e.to_string());
                        continue;
                    }
                };
                if detail.queue_id != config.mode.queue_id()
                    || detail.patch.as_deref() != Some(config.patch.as_str())
                {
                    self.store
                        .mark_skipped(match_id, detail.queue_id, detail.patch.as_deref());
                    progress.matches_skipped += 1;
                    continue;
                }
                // Timeline solo si juega un campeón de la pool.
                let timeline = if detail
                    .participants
                    .iter()
                    .any(|p| pool_ids.contains(&p.champion_id))
                {
                    match self.source.match_timeline(match_id).await {
                        Ok(timeline) => {
                            progress.timelines_fetched += 1;
                            Some(timeline)
                        }
                        Err(e) => {
                            progress.errors += 1;
                            progress.last_error = Some(format!("timeline {match_id}: {e}"));
                            None
                        }
                    }
                } else {
                    None
                };
                match self.store.record_match(&detail, timeline.as_ref()) {
                    Ok(_) => progress.matches_processed += 1,
                    Err(e) => {
                        progress.errors += 1;
                        progress.last_error = Some(e.to_string());
                    }
                }
                self.refresh_pool_counts(config, &mut progress);
                on_progress(&progress);
            }
            self.store.mark_seed_scanned(puuid);
            progress.seeds_done += 1;
            on_progress(&progress);
        }

        progress.running = false;
        if self.stopped() {
            progress.message = "Colector detenido. Lo muestreado queda guardado; \
                                al reanudar no se reprocesa."
                .to_string();
        } else if progress.message.starts_with("Muestreando")
            || progress.message.starts_with("Reuniendo")
        {
            progress.message = format!(
                "Tanda terminada: {} partidas nuevas del parche {} en tu almacén local.",
                progress.matches_processed, config.patch
            );
        }
        self.refresh_pool_counts(config, &mut progress);
        on_progress(&progress);
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;
    use crate::riot::{parse_match_detail, MatchTimeline};
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeSource {
        detail_calls: Mutex<Vec<String>>,
        timeline_calls: Mutex<Vec<String>>,
        seed_calls: Mutex<Vec<(String, String, u32)>>,
    }

    fn detail(id: &str, patch_version: &str, champion_id: i64) -> MatchDetail {
        let mut fixture = crate::riot::tests::match_fixture();
        fixture["metadata"]["matchId"] = json!(id);
        fixture["info"]["gameVersion"] = json!(patch_version);
        fixture["info"]["participants"][0]["championId"] = json!(champion_id);
        parse_match_detail(&fixture).unwrap()
    }

    impl MatchSource for FakeSource {
        async fn seed_puuids(
            &self,
            _mode: RankedMode,
            tier: &str,
            division: &str,
            page: u32,
        ) -> Result<Vec<String>, RiotError> {
            self.seed_calls
                .lock()
                .unwrap()
                .push((tier.to_string(), division.to_string(), page));
            if page != 1 {
                return Ok(vec![]);
            }
            if tier == "GOLD" && division == "II" {
                Ok(vec!["seed-1".into(), "seed-2".into()])
            } else {
                Ok(vec![
                    format!("seed-{tier}-{division}-1"),
                    format!("seed-{tier}-{division}-2"),
                ])
            }
        }

        async fn match_ids(
            &self,
            puuid: &str,
            _mode: RankedMode,
            _count: u32,
        ) -> Result<Vec<String>, RiotError> {
            Ok(match puuid {
                // m1: parche actual con Warwick (pool) -> detalle + timeline
                // m2: parche viejo -> descartada
                "seed-1" => vec!["m1".into(), "m2".into()],
                // m1 repetida (dedupe) y m3 sin campeones de la pool
                _ => vec!["m1".into(), "m3".into()],
            })
        }

        async fn match_detail(&self, match_id: &str) -> Result<MatchDetail, RiotError> {
            self.detail_calls.lock().unwrap().push(match_id.to_string());
            Ok(match match_id {
                "m1" => detail("m1", "16.24.1.1", 19),
                "m2" => detail("m2", "16.23.1.1", 19),
                _ => detail("m3", "16.24.1.1", 103),
            })
        }

        async fn match_timeline(&self, match_id: &str) -> Result<MatchTimeline, RiotError> {
            self.timeline_calls
                .lock()
                .unwrap()
                .push(match_id.to_string());
            Ok(MatchTimeline::default())
        }
    }

    fn config() -> CollectorConfig {
        CollectorConfig {
            mode: RankedMode::SoloDuo,
            tier: "GOLD".into(),
            division: "II".into(),
            patch: "16.24".into(),
            pool: vec![PoolEntry {
                champion_id: 19,
                champion_name: "Warwick".into(),
                role: Role::Jungle,
            }],
            neighbor_brackets: Vec::new(),
            max_seeds: 10,
            matches_per_seed: 20,
            max_new_matches: 0,
        }
    }

    #[tokio::test]
    async fn collects_dedupes_skips_old_patch_and_timelines_only_for_pool() {
        let dir = std::env::temp_dir().join(format!(
            "rift-collector-test-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let store = Arc::new(Store::open(&dir.join("collector.db")).unwrap());
        let source = FakeSource::default();
        let collector = Collector::new(source, store.clone(), Arc::new(AtomicBool::new(false)));
        let progress = collector.run(&config(), |_| {}).await.unwrap();

        assert_eq!(progress.matches_processed, 2); // m1 y m3
        assert_eq!(progress.matches_skipped, 1); // m2, parche viejo
        assert_eq!(progress.timelines_fetched, 1); // solo m1 (Warwick en pool)
        assert_eq!(progress.seeds_done, 2);
        assert_eq!(progress.pool_observations.get("Warwick Jungla"), Some(&1));
        assert_eq!(store.processed_matches(), 2);

        // Segunda tanda: todo visto o semillas recientes, nada se reprocesa.
        let source = FakeSource::default();
        let collector = Collector::new(source, store.clone(), Arc::new(AtomicBool::new(false)));
        let progress = collector.run(&config(), |_| {}).await.unwrap();
        assert_eq!(progress.matches_processed, 0);
        assert_eq!(store.processed_matches(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn neighboring_brackets_cross_tiers_and_skip_apex() {
        assert_eq!(
            neighboring_brackets("GOLD", "II"),
            vec![
                ("GOLD".to_string(), "I".to_string()),
                ("GOLD".to_string(), "III".to_string()),
            ]
        );
        assert_eq!(
            neighboring_brackets("GOLD", "I")[0],
            ("PLATINUM".to_string(), "IV".to_string())
        );
        assert_eq!(
            neighboring_brackets("IRON", "IV"),
            vec![("IRON".to_string(), "III".to_string())]
        );
        assert!(neighboring_brackets("MASTER", "I").is_empty());
        assert!(neighboring_brackets("GOLD", "V").is_empty());
    }

    #[tokio::test]
    async fn neighbor_brackets_fill_seeds_when_coverage_is_low() {
        let dir = std::env::temp_dir().join(format!(
            "rift-collector-neighbors-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let store = Arc::new(Store::open(&dir.join("collector.db")).unwrap());
        let source = FakeSource::default();
        let mut config = config();
        config.max_seeds = 6;
        config.neighbor_brackets = neighboring_brackets("GOLD", "II");
        let collector = Collector::new(source, store, Arc::new(AtomicBool::new(false)));
        let progress = collector.run(&config, |_| {}).await.unwrap();
        // 2 del bracket propio + 2 + 2 de las vecinas.
        assert_eq!(progress.seeds_total, 6);
        assert_eq!(progress.seeds_done, 6);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stop_flag_halts_collection() {
        let dir = std::env::temp_dir().join(format!(
            "rift-collector-stop-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let store = Arc::new(Store::open(&dir.join("collector.db")).unwrap());
        let collector = Collector::new(
            FakeSource::default(),
            store,
            Arc::new(AtomicBool::new(true)),
        );
        let progress = collector.run(&config(), |_| {}).await.unwrap();
        assert_eq!(progress.matches_processed, 0);
        assert!(progress.message.contains("detenido"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
