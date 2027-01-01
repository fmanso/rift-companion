//! Cobertura local de la pool y cadencia del colector automático.
//!
//! La lógica de decisión es pura y testeable: la app aporta el estado
//! (ajuste, clave, pool, fase del cliente y última tanda) y aquí se
//! decide si toca recolectar. La cobertura se construye desde el
//! almacén SQLite sin hacer red.

use crate::model::RankedMode;
use crate::provider::LOCAL_MAIN_MIN_SAMPLE;
use crate::settings::PoolEntry;
use crate::store::{Store, WINRATE_VARIANT_MIN_SAMPLE};

/// Cadencia entre tandas automáticas. Una tanda puede tardar unos diez
/// minutos con el limitador de clave personal; 45 minutos deja aire a
/// las peticiones interactivas y evita machacar la API.
pub const AUTO_COLLECT_INTERVAL_SECS: i64 = 45 * 60;
/// Espera antes de reintentar tras pausar por selección/partida o tras
/// un arranque que no pudo hacerse.
pub const AUTO_COLLECT_RETRY_SECS: i64 = 2 * 60;

/// Fases en las que el colector automático no arranca y, si estaba en
/// marcha, se pausa: selección y partida tienen prioridad absoluta
/// sobre el limitador compartido de la clave de Riot.
pub fn phase_blocks_auto_collect(phase: &str) -> bool {
    matches!(
        phase,
        "ReadyCheck" | "ChampSelect" | "GameStart" | "InProgress" | "Reconnect"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoCollectDecision {
    Start,
    /// No toca todavía; `next_at_unix` es el próximo intento.
    Wait {
        next_at_unix: i64,
        reason: &'static str,
    },
    Disabled,
    MissingKey,
    MissingPool,
    AlreadyRunning,
    /// Selección o partida en curso.
    BusyPhase,
}

#[derive(Debug, Clone, Copy)]
pub struct AutoCollectInputs<'a> {
    pub enabled: bool,
    pub has_api_key: bool,
    pub pool_empty: bool,
    pub running: bool,
    pub phase: &'a str,
    pub now_unix: i64,
    /// Fin de la última tanda registrada (automática o manual). Si fue
    /// hace menos que el intervalo, no se duplica trabajo al abrir.
    pub last_finished_unix: Option<i64>,
    /// Próximo intento programado tras una pausa o un fallo de arranque.
    pub next_attempt_unix: Option<i64>,
}

pub fn auto_collect_decision(inputs: AutoCollectInputs<'_>) -> AutoCollectDecision {
    if !inputs.enabled {
        return AutoCollectDecision::Disabled;
    }
    if !inputs.has_api_key {
        return AutoCollectDecision::MissingKey;
    }
    if inputs.pool_empty {
        return AutoCollectDecision::MissingPool;
    }
    if inputs.running {
        return AutoCollectDecision::AlreadyRunning;
    }
    if phase_blocks_auto_collect(inputs.phase) {
        return AutoCollectDecision::BusyPhase;
    }
    if let Some(next) = inputs.next_attempt_unix {
        if next > inputs.now_unix {
            return AutoCollectDecision::Wait {
                next_at_unix: next,
                reason: "reintento programado",
            };
        }
    }
    if let Some(last) = inputs.last_finished_unix {
        let next = last + AUTO_COLLECT_INTERVAL_SECS;
        if next > inputs.now_unix {
            return AutoCollectDecision::Wait {
                next_at_unix: next,
                reason: "cadencia entre tandas",
            };
        }
    }
    AutoCollectDecision::Start
}

/// Cobertura de un campeón+rol de la pool en un modo y parche.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolCoverage {
    pub entry: PoolEntry,
    pub mode: RankedMode,
    pub patch: String,
    /// Observaciones del parche actual.
    pub sample: u64,
    /// Parche anterior con muestra y su n, si existe. Al cambiar de
    /// parche la muestra útil vuelve a cero: se enseña, no se suma.
    pub previous_patch: Option<(String, u64)>,
    /// Ganancia media de muestra por tanda registrada para este
    /// campeón (solo tandas con ganancia positiva).
    pub average_gain_per_run: Option<f64>,
    pub estimated_batches_to_local: Option<u64>,
    pub estimated_batches_to_winrate: Option<u64>,
}

impl PoolCoverage {
    pub fn local_progress(&self) -> f64 {
        progress(self.sample, LOCAL_MAIN_MIN_SAMPLE)
    }

    pub fn winrate_progress(&self) -> f64 {
        progress(self.sample, WINRATE_VARIANT_MIN_SAMPLE)
    }

    pub fn local_reached(&self) -> bool {
        self.sample >= LOCAL_MAIN_MIN_SAMPLE
    }

    pub fn winrate_reached(&self) -> bool {
        self.sample >= WINRATE_VARIANT_MIN_SAMPLE
    }
}

fn progress(sample: u64, target: u64) -> f64 {
    if target == 0 {
        return 1.0;
    }
    (sample as f64 / target as f64).clamp(0.0, 1.0)
}

/// Tandas estimadas para llegar a `target` con la ganancia media
/// observada. Sin ganancia positiva registrada no se estima nada:
/// inventar un ritmo sería peor que no decirlo.
pub fn estimated_batches(sample: u64, target: u64, average_gain: Option<f64>) -> Option<u64> {
    if sample >= target {
        return Some(0);
    }
    let gain = average_gain.filter(|gain| *gain > 0.0)?;
    Some(((target - sample) as f64 / gain).ceil() as u64)
}

/// Resumen de cobertura para pintar el panel.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageReport {
    pub mode: RankedMode,
    pub patch: String,
    pub entries: Vec<PoolCoverage>,
    /// Partidas procesadas totales en la base (todos los parches/modos).
    pub total_processed_matches: u64,
    /// Partidas procesadas del modo y parche actuales.
    pub patch_processed_matches: u64,
    /// Fin de la última tanda registrada, si hay alguna.
    pub last_collected_unix: Option<i64>,
    /// Partidas nuevas de la última tanda registrada.
    pub last_run_new_matches: Option<u64>,
}

pub fn coverage_report(
    store: &Store,
    pool: &[PoolEntry],
    mode: RankedMode,
    patch: &str,
) -> CoverageReport {
    let entries = pool
        .iter()
        .map(|entry| {
            let sample = store.observation_count(entry.champion_id, entry.role, mode, patch);
            let previous_patch =
                store.previous_patch_sample(entry.champion_id, entry.role, mode, patch);
            let average_gain_per_run =
                store.average_sample_gain(entry.champion_id, entry.role, mode, patch);
            PoolCoverage {
                entry: entry.clone(),
                mode,
                patch: patch.to_string(),
                sample,
                previous_patch,
                average_gain_per_run,
                estimated_batches_to_local: estimated_batches(
                    sample,
                    LOCAL_MAIN_MIN_SAMPLE,
                    average_gain_per_run,
                ),
                estimated_batches_to_winrate: estimated_batches(
                    sample,
                    WINRATE_VARIANT_MIN_SAMPLE,
                    average_gain_per_run,
                ),
            }
        })
        .collect();
    let last_run = store.latest_collector_run();
    CoverageReport {
        mode,
        patch: patch.to_string(),
        entries,
        total_processed_matches: store.processed_matches(),
        patch_processed_matches: store.processed_matches_for(mode, patch),
        last_collected_unix: last_run
            .as_ref()
            .map(|run| run.finished_at_unix)
            .or_else(|| store.latest_processed_match_seen_at()),
        last_run_new_matches: last_run.map(|run| run.new_matches),
    }
}

/// ¿La pool tiene poca cobertura? Con algún campeón por debajo del
/// umbral de la variante Mayor winrate merece la pena abrir semillas
/// de divisiones vecinas; por encima, el bracket propio basta.
pub fn pool_needs_neighbor_seeds(report: &CoverageReport) -> bool {
    report
        .entries
        .iter()
        .any(|entry| entry.sample < WINRATE_VARIANT_MIN_SAMPLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;

    fn inputs() -> AutoCollectInputs<'static> {
        AutoCollectInputs {
            enabled: true,
            has_api_key: true,
            pool_empty: false,
            running: false,
            phase: "None",
            now_unix: 1_000_000,
            last_finished_unix: None,
            next_attempt_unix: None,
        }
    }

    #[test]
    fn auto_collect_never_starts_without_opt_in_key_or_pool() {
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                enabled: false,
                ..inputs()
            }),
            AutoCollectDecision::Disabled
        );
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                has_api_key: false,
                ..inputs()
            }),
            AutoCollectDecision::MissingKey
        );
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                pool_empty: true,
                ..inputs()
            }),
            AutoCollectDecision::MissingPool
        );
    }

    #[test]
    fn auto_collect_waits_during_selection_and_game() {
        for phase in ["ChampSelect", "InProgress", "GameStart", "Reconnect"] {
            assert_eq!(
                auto_collect_decision(AutoCollectInputs { phase, ..inputs() }),
                AutoCollectDecision::BusyPhase,
                "fase {phase}"
            );
        }
        // En menús o sin cliente sí puede.
        assert_eq!(auto_collect_decision(inputs()), AutoCollectDecision::Start);
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                phase: "",
                ..inputs()
            }),
            AutoCollectDecision::Start
        );
    }

    #[test]
    fn auto_collect_respects_interval_and_retry() {
        let now = inputs().now_unix;
        // Última tanda hace 10 minutos: espera hasta cumplir 45.
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                last_finished_unix: Some(now - 10 * 60),
                ..inputs()
            }),
            AutoCollectDecision::Wait {
                next_at_unix: now + 35 * 60,
                reason: "cadencia entre tandas",
            }
        );
        // Última tanda hace más que el intervalo: arranca al abrir.
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                last_finished_unix: Some(now - AUTO_COLLECT_INTERVAL_SECS - 1),
                ..inputs()
            }),
            AutoCollectDecision::Start
        );
        // Reintento tras pausa manda sobre la cadencia.
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                next_attempt_unix: Some(now + 120),
                ..inputs()
            }),
            AutoCollectDecision::Wait {
                next_at_unix: now + 120,
                reason: "reintento programado",
            }
        );
        assert_eq!(
            auto_collect_decision(AutoCollectInputs {
                running: true,
                ..inputs()
            }),
            AutoCollectDecision::AlreadyRunning
        );
    }

    #[test]
    fn coverage_progress_and_estimates() {
        let entry = PoolEntry {
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
        };
        let coverage = PoolCoverage {
            entry,
            mode: RankedMode::SoloDuo,
            patch: "16.24".into(),
            sample: 125,
            previous_patch: Some(("16.23".into(), 480)),
            average_gain_per_run: Some(25.0),
            estimated_batches_to_local: estimated_batches(125, 500, Some(25.0)),
            estimated_batches_to_winrate: estimated_batches(125, 50, Some(25.0)),
        };
        assert_eq!(coverage.local_progress(), 0.25);
        assert_eq!(coverage.winrate_progress(), 1.0);
        assert!(coverage.winrate_reached());
        assert!(!coverage.local_reached());
        assert_eq!(coverage.estimated_batches_to_local, Some(15));
        assert_eq!(coverage.estimated_batches_to_winrate, Some(0));
        // Sin ganancia observada no se estima.
        assert_eq!(estimated_batches(10, 500, None), None);
        assert_eq!(estimated_batches(10, 500, Some(0.0)), None);
    }
}
