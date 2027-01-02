//! Almacén local del colector: SQLite embebido (rusqlite `bundled`, sin
//! dependencias del sistema; compila igual en Windows con MSVC).
//!
//! Se eligió SQLite frente a JSON agregado porque el colector reanuda sin
//! reprocesar (dedupe por `match_id` con índice), escribe observaciones
//! de forma incremental y consulta agregados por campeón/rol/parche/modo
//! sin cargar todo en memoria. Todo queda en un archivo local del usuario.
//!
//! Se guardan las observaciones de los 10 participantes de cada partida
//! muestreada (campeón, rol, victoria, runas, hechizos, objetos finales,
//! rival de línea y, cuando hay timeline, orden de habilidades y de
//! compra). No se guardan nombres ni PUUIDs de otros jugadores.

use crate::error::{CoreError, CoreResult};
use crate::model::{
    is_boots, now_unix, CounterEntry, OffMetaCandidate, RankedMode, Recommendation,
    RecommendationSource, Role,
};
use crate::postgame::{BracketStats, PostGameAnalysis};
use crate::riot::{MatchDetail, MatchTimeline};
use crate::session::{LeagueSnapshot, PersonalMatch};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// Objetos que nunca forman parte de una build recomendada:
/// abalorios, consumibles y centinelas.
const EXCLUDED_ITEMS: &[i64] = &[
    3340, 3330, 3363, 3364, 3513, // abalorios
    2003, 2010, 2031, 2033, 2055, 2138, 2139, 2140, 2420, 2421, 2422, 2423,
    2424, // consumibles
];

pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CountedOption<T> {
    pub value: T,
    pub games: u64,
    pub wins: u64,
}

impl<T> CountedOption<T> {
    pub fn win_rate(&self) -> f64 {
        if self.games > 0 {
            self.wins as f64 / self.games as f64
        } else {
            0.0
        }
    }

    /// Puntuación de elección: winrate con shrinkage hacia 0.5
    /// (prior de 50 partidas) ponderado por popularidad, para que una
    /// opción rara con 3/3 no gane a la habitual con 55% en 400.
    pub fn score(&self) -> f64 {
        let adjusted = (self.wins as f64 + 25.0) / (self.games as f64 + 50.0);
        let popularity = self.games as f64 / (self.games as f64 + 30.0);
        adjusted * popularity
    }

    /// Winrate con shrinkage hacia 0.5 (prior de 50 partidas), sin el
    /// factor de popularidad: para comparar variantes por rendimiento.
    pub fn adjusted_win_rate(&self) -> f64 {
        (self.wins as f64 + 25.0) / (self.games as f64 + 50.0)
    }
}

/// Página de runas completa tal como se jugó.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunePage {
    pub primary_style_id: i64,
    pub sub_style_id: i64,
    pub rune_ids: Vec<i64>,
}

/// Agregados de un campeón+rol+modo+parche en la muestra local.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChampionAggregate {
    pub games: u64,
    pub wins: u64,
    pub rune_pages: Vec<CountedOption<RunePage>>,
    pub spell_pairs: Vec<CountedOption<[i64; 2]>>,
    /// Objetos finales por frecuencia (sin abalorios ni consumibles).
    pub final_items: Vec<CountedOption<i64>>,
    /// Primer objeto comprado (de timelines), para los iniciales.
    pub first_purchases: Vec<CountedOption<i64>>,
    /// Secuencias de compra completas (de timelines), para ordenar
    /// núcleo y botas según cuándo se compran de verdad.
    pub purchase_orders: Vec<CountedOption<Vec<i64>>>,
    pub skill_sequences: Vec<CountedOption<Vec<String>>>,
    /// Matchups contra el rival de línea: (campeón rival, partidas, victorias).
    pub matchups: Vec<CountedOption<i64>>,
}

impl ChampionAggregate {
    pub fn win_rate(&self) -> Option<f64> {
        if self.games > 0 {
            Some(self.wins as f64 / self.games as f64)
        } else {
            None
        }
    }

    fn best<T: Clone>(options: &[CountedOption<T>]) -> Option<&CountedOption<T>> {
        options.iter().max_by(|a, b| {
            a.score()
                .partial_cmp(&b.score())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }

    /// Construye la recomendación local aplicable al cliente, o `None`
    /// si la muestra no da para una página de runas y dos hechizos.
    pub fn to_recommendation(
        &self,
        champion_id: i64,
        champion_name: &str,
        role: Role,
        mode: RankedMode,
        patch: &str,
        champion_name_of: impl Fn(i64) -> String,
    ) -> Option<Recommendation> {
        if self.games == 0 {
            return None;
        }
        let page = Self::best(&self.rune_pages)?;
        if page.value.rune_ids.len() != 9 {
            return None;
        }
        let spells = Self::best(&self.spell_pairs)?;
        if spells.value[0] == 0 || spells.value[1] == 0 || spells.value[0] == spells.value[1] {
            return None;
        }

        // Núcleo: objetos finales frecuentes (≥25% de las partidas, máx. 5).
        // Las botas salen del núcleo y van a su campo; el orden de compra
        // sale de las posiciones medias en las secuencias de timeline
        // (con la frecuencia como desempate), no de la frecuencia sola:
        // ordenar por frecuencia dejaba las botas donde cayeran.
        let threshold = (self.games as f64 * 0.25).ceil() as u64;
        let mut by_frequency = self.final_items.clone();
        by_frequency.sort_by_key(|item| std::cmp::Reverse(item.games));
        let boots = by_frequency
            .iter()
            .find(|item| is_boots(item.value) && item.games >= threshold.max(1))
            .map(|item| item.value);
        let mut core: Vec<i64> = by_frequency
            .iter()
            .filter(|item| item.games >= threshold.max(1) && !is_boots(item.value))
            .take(5)
            .map(|item| item.value)
            .collect();
        if core.is_empty() {
            core = by_frequency
                .iter()
                .filter(|item| !is_boots(item.value))
                .take(3)
                .map(|item| item.value)
                .collect();
        }
        if core.is_empty() {
            return None;
        }
        // Posición media de cada objeto en las compras observadas.
        let mean_position = |id: i64| -> Option<f64> {
            let mut total = 0f64;
            let mut weight = 0f64;
            for order in &self.purchase_orders {
                if let Some(pos) = order.value.iter().position(|item| *item == id) {
                    total += pos as f64 * order.games as f64;
                    weight += order.games as f64;
                }
            }
            (weight > 0.0).then_some(total / weight)
        };
        let mut sequence: Vec<i64> = core.clone();
        if let Some(boots) = boots {
            sequence.push(boots);
        }
        sequence.sort_by(|a, b| {
            let key = |id: &i64| mean_position(*id).unwrap_or(f64::MAX);
            key(a)
                .partial_cmp(&key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        // Sin timelines la secuencia queda núcleo por frecuencia con las
        // botas al final: normalize las recoloca tras el primer objeto.
        let situational: Vec<i64> = by_frequency
            .iter()
            .map(|item| item.value)
            .filter(|id| !core.contains(id) && Some(*id) != boots)
            .take(4)
            .collect();

        let starter: Vec<i64> = Self::best(&self.first_purchases)
            .map(|first| vec![first.value])
            .unwrap_or_default();

        let skill_sequence = Self::best(&self.skill_sequences)
            .map(|seq| seq.value.clone())
            .unwrap_or_default();
        let skill_order = skill_priority(&skill_sequence);

        // Counters locales solo con muestra mínima por matchup.
        let mut weak: Vec<&CountedOption<i64>> =
            self.matchups.iter().filter(|m| m.games >= 30).collect();
        weak.sort_by(|a, b| {
            a.win_rate()
                .partial_cmp(&b.win_rate())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let to_entry = |m: &CountedOption<i64>| CounterEntry {
            champion_id: m.value,
            champion_name: champion_name_of(m.value),
            play: m.games,
            win_rate: m.win_rate(),
        };
        let weak_counters: Vec<CounterEntry> = weak
            .iter()
            .filter(|m| m.win_rate() < 0.5)
            .take(5)
            .map(|m| to_entry(m))
            .collect();
        let strong_counters: Vec<CounterEntry> = weak
            .iter()
            .rev()
            .filter(|m| m.win_rate() > 0.5)
            .take(5)
            .map(|m| to_entry(m))
            .collect();

        // Candidatas off-meta de tu bracket (v0.16): páginas de runas
        // y objetos finales poco frecuentes con muestra mínima. Aquí
        // solo se recogen con su cuota; rareza/rendimiento frente a
        // la principal los juzga `variants`.
        let mut off_meta_candidates: Vec<OffMetaCandidate> = Vec::new();
        if self.games > 0 {
            let total = self.games as f64;
            let mut pages: Vec<&CountedOption<RunePage>> = self
                .rune_pages
                .iter()
                .filter(|candidate| {
                    candidate.games >= OFF_META_LOCAL_MIN_SAMPLE
                        && candidate.value.rune_ids.len() == 9
                        && candidate.value.rune_ids != page.value.rune_ids
                        && (candidate.games as f64 / total) < 0.35
                })
                .collect();
            pages.sort_by(|a, b| {
                b.adjusted_win_rate()
                    .partial_cmp(&a.adjusted_win_rate())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for candidate in pages.into_iter().take(3) {
                off_meta_candidates.push(OffMetaCandidate {
                    source: RecommendationSource::Local,
                    detail: "página de runas poco frecuente en tu bracket".to_string(),
                    pick_rate: Some(candidate.games as f64 / total),
                    principal_pick_rate: Some(page.games as f64 / total),
                    sample_size: candidate.games,
                    win_rate: candidate.win_rate(),
                    primary_style_id: Some(candidate.value.primary_style_id),
                    sub_style_id: Some(candidate.value.sub_style_id),
                    rune_ids: candidate.value.rune_ids.clone(),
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
            let principal_item_quota = by_frequency.first().map(|item| item.games as f64 / total);
            let mut items: Vec<&CountedOption<i64>> = self
                .final_items
                .iter()
                .filter(|candidate| {
                    candidate.games >= OFF_META_LOCAL_MIN_SAMPLE
                        && !is_boots(candidate.value)
                        && !core.contains(&candidate.value)
                        && Some(candidate.value) != boots
                        && !starter.contains(&candidate.value)
                        && (candidate.games as f64 / total) < 0.35
                })
                .collect();
            items.sort_by(|a, b| {
                b.adjusted_win_rate()
                    .partial_cmp(&a.adjusted_win_rate())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for candidate in items.into_iter().take(3) {
                off_meta_candidates.push(OffMetaCandidate {
                    source: RecommendationSource::Local,
                    detail: "objeto final poco frecuente en tu bracket".to_string(),
                    pick_rate: Some(candidate.games as f64 / total),
                    principal_pick_rate: principal_item_quota,
                    sample_size: candidate.games,
                    win_rate: candidate.win_rate(),
                    primary_style_id: None,
                    sub_style_id: None,
                    rune_ids: Vec::new(),
                    core_item_ids: Vec::new(),
                    item_id: Some(candidate.value),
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

        let mut rec = Recommendation {
            champion_id,
            champion_name: champion_name.to_string(),
            role,
            source: RecommendationSource::Local,
            patch: Some(patch.to_string()),
            win_rate: self.win_rate(),
            sample_size: Some(self.games),
            primary_style_id: page.value.primary_style_id,
            sub_style_id: page.value.sub_style_id,
            rune_ids: page.value.rune_ids.clone(),
            spell_ids: spells.value.to_vec(),
            starter_item_ids: starter,
            core_item_ids: core,
            boots_item_id: boots,
            purchase_order_ids: sequence,
            situational_item_ids: situational,
            skill_order,
            skill_sequence,
            mode,
            weak_counters,
            strong_counters,
            synergies: Vec::new(),
            opgg_url: None,
            coachless_url: None,
            source_note: None,
            variant_label: None,
            off_meta_candidates,
            fetched_at_unix: now_unix(),
        };
        rec.normalize_purchase_order();
        Some(rec)
    }

    /// Alternativa local de mayor winrate (v0.8): la página de runas
    /// con mejor winrate ajustado (shrinkage) entre las que tienen
    /// muestra suficiente, sobre la misma base de objetos/hechizos que
    /// la recomendación local. La muestra y el winrate devueltos son
    /// los de ESA página, no los del campeón: es lo que se está
    /// comparando. Si ninguna página llega al mínimo, `None`.
    pub fn winrate_alternative(
        &self,
        champion_id: i64,
        champion_name: &str,
        role: Role,
        mode: RankedMode,
        patch: &str,
        champion_name_of: impl Fn(i64) -> String,
    ) -> Option<Recommendation> {
        let page = self
            .rune_pages
            .iter()
            .filter(|page| {
                page.games >= WINRATE_VARIANT_MIN_SAMPLE && page.value.rune_ids.len() == 9
            })
            .max_by(|a, b| {
                a.adjusted_win_rate()
                    .partial_cmp(&b.adjusted_win_rate())
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.games.cmp(&b.games))
            })?;
        let mut rec = self.to_recommendation(
            champion_id,
            champion_name,
            role,
            mode,
            patch,
            champion_name_of,
        )?;
        rec.primary_style_id = page.value.primary_style_id;
        rec.sub_style_id = page.value.sub_style_id;
        rec.rune_ids = page.value.rune_ids.clone();
        rec.sample_size = Some(page.games);
        rec.win_rate = Some(page.win_rate());
        rec.source_note = Some(format!(
            "Página de runas local con mejor winrate ajustado: {:.1}% en n={} \
             (objetos y hechizos, los de la recomendación local).",
            page.win_rate() * 100.0,
            page.games
        ));
        Some(rec)
    }
}

/// Muestra mínima de una página de runas local para ofrecerse como
/// variante «Mayor winrate»: por debajo, el winrate es ruido.
pub const WINRATE_VARIANT_MIN_SAMPLE: u64 = 50;

/// Muestra mínima local para recoger una candidata off-meta (v0.16):
/// la misma vara que «Mayor winrate», el winrate por debajo es ruido.
pub const OFF_META_LOCAL_MIN_SAMPLE: u64 = 50;

/// Prioridad Q/W/E desde la secuencia más común: orden por cuántas veces
/// se sube cada habilidad en los primeros 9 niveles (sin la definitiva).
pub fn skill_priority(sequence: &[String]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for skill in sequence.iter().take(9) {
        if skill != "R" {
            *counts.entry(skill.as_str()).or_default() += 1;
        }
    }
    let mut skills: Vec<&str> = counts.keys().copied().collect();
    skills.sort_by(|a, b| counts[b].cmp(&counts[a]).then_with(|| a.cmp(b)));
    skills.iter().map(|s| s.to_string()).collect()
}

/// Clave ordenable de un parche "16.24" para comparar parches sin
/// depender del orden lexicográfico ("16.9" < "16.24").
fn patch_key(patch: &str) -> (u64, u64) {
    let mut parts = patch.split('.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor)
}

fn db_error(e: rusqlite::Error) -> CoreError {
    CoreError::msg(format!("almacén local del colector: {e}"))
}

/// Añade una columna si la tabla aún no la tiene (migraciones suaves
/// sobre bases creadas por versiones anteriores).
fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> CoreResult<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(db_error)?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(db_error)?;
    let exists = columns.flatten().any(|name| name == column);
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))
            .map_err(db_error)?;
    }
    Ok(())
}

/// Agregados de un cruce concreto campeón+rol contra el rival de
/// línea (v0.14), desde las observaciones del colector en un modo y
/// parche. Las diferencias al 15 solo existen en observaciones con
/// timeline (v0.14 en adelante): `lane_games` es su muestra propia,
/// que puede ser menor que `games`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchupAggregate {
    pub games: u64,
    pub wins: u64,
    pub lane_games: u64,
    pub avg_gold_diff_15: Option<f64>,
    pub avg_cs_diff_15: Option<f64>,
    pub avg_xp_diff_15: Option<f64>,
    /// Páginas de runas jugadas en este cruce.
    pub rune_pages: Vec<CountedOption<RunePage>>,
    /// Primer objeto completo comprado en este cruce (de timelines:
    /// primer objeto del orden de compra que sigue en el inventario
    /// final y no son botas).
    pub first_items: Vec<CountedOption<i64>>,
}

impl MatchupAggregate {
    pub fn win_rate(&self) -> Option<f64> {
        (self.games > 0).then_some(self.wins as f64 / self.games as f64)
    }
}

/// Una tanda del colector ya terminada, para cadencia automática,
/// estado discreto y estimación de tandas restantes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorRunRecord {
    pub automatic: bool,
    pub mode: RankedMode,
    pub patch: String,
    pub started_at_unix: i64,
    pub finished_at_unix: i64,
    pub new_matches: u64,
    pub skipped_matches: u64,
    pub errors: u64,
    pub stopped: bool,
}

/// Muestra de un campeón de la pool antes y después de una tanda.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorRunPoolSample {
    pub champion_id: i64,
    pub role: Role,
    pub sample_before: u64,
    pub sample_after: u64,
}

impl Store {
    pub fn open(path: &Path) -> CoreResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(db_error)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS matches (
                match_id TEXT PRIMARY KEY,
                queue_id INTEGER NOT NULL,
                patch TEXT,
                processed INTEGER NOT NULL DEFAULT 0,
                seen_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS observations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                match_id TEXT NOT NULL,
                champion_id INTEGER NOT NULL,
                role TEXT NOT NULL,
                queue_id INTEGER NOT NULL,
                patch TEXT NOT NULL,
                win INTEGER NOT NULL,
                primary_style_id INTEGER NOT NULL,
                sub_style_id INTEGER NOT NULL,
                rune_ids TEXT NOT NULL,
                spell_ids TEXT NOT NULL,
                item_ids TEXT NOT NULL,
                enemy_champion_id INTEGER,
                skill_sequence TEXT,
                purchase_order TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_obs_champion
                ON observations (champion_id, role, queue_id, patch);
            CREATE TABLE IF NOT EXISTS seed_players (
                puuid TEXT PRIMARY KEY,
                last_scanned_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS league_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                mode TEXT NOT NULL,
                tier TEXT NOT NULL,
                rank TEXT NOT NULL,
                league_points INTEGER NOT NULL,
                wins INTEGER NOT NULL,
                losses INTEGER NOT NULL,
                taken_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_snapshots_mode_time
                ON league_snapshots (mode, taken_at);
            CREATE TABLE IF NOT EXISTS personal_matches (
                match_id TEXT PRIMARY KEY,
                mode TEXT NOT NULL,
                champion_id INTEGER NOT NULL,
                champion_name TEXT NOT NULL,
                role TEXT NOT NULL,
                win INTEGER NOT NULL,
                kills INTEGER NOT NULL,
                deaths INTEGER NOT NULL,
                assists INTEGER NOT NULL,
                cs INTEGER NOT NULL,
                damage_to_champions INTEGER NOT NULL,
                duration_secs INTEGER NOT NULL,
                ended_at INTEGER NOT NULL,
                enemy_champion_id INTEGER,
                enemy_champion_name TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_personal_ended
                ON personal_matches (ended_at);
            CREATE TABLE IF NOT EXISTS guardrail_alerts (
                day_start INTEGER NOT NULL,
                kind TEXT NOT NULL,
                threshold INTEGER NOT NULL,
                PRIMARY KEY (day_start, kind, threshold)
            );
            CREATE TABLE IF NOT EXISTS collector_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                automatic INTEGER NOT NULL,
                queue_id INTEGER NOT NULL,
                patch TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                finished_at INTEGER NOT NULL,
                new_matches INTEGER NOT NULL,
                skipped_matches INTEGER NOT NULL,
                errors INTEGER NOT NULL,
                stopped INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_collector_runs_finished
                ON collector_runs (finished_at);
            CREATE TABLE IF NOT EXISTS collector_run_pool (
                run_id INTEGER NOT NULL,
                champion_id INTEGER NOT NULL,
                role TEXT NOT NULL,
                sample_before INTEGER NOT NULL,
                sample_after INTEGER NOT NULL,
                PRIMARY KEY (run_id, champion_id, role)
            );
            CREATE TABLE IF NOT EXISTS postgame_analyses (
                match_id TEXT PRIMARY KEY,
                analysis_json TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );",
        )
        .map_err(db_error)?;
        // Migraciones v0.12: estadísticas de rendimiento por observación
        // (comparación con tu bracket) y parche en tus partidas. Las
        // filas antiguas quedan con NULL y no cuentan en las medias.
        for (table, column, decl) in [
            ("observations", "kills", "INTEGER"),
            ("observations", "deaths", "INTEGER"),
            ("observations", "assists", "INTEGER"),
            ("observations", "cs", "INTEGER"),
            ("observations", "damage_to_champions", "INTEGER"),
            ("observations", "duration_secs", "INTEGER"),
            ("observations", "gold_at_15", "INTEGER"),
            // Migraciones v0.14: tú contra tu rival de línea al 15,
            // para el matchup en detalle. NULL sin timeline.
            ("observations", "lane_gold_diff_15", "INTEGER"),
            ("observations", "lane_cs_diff_15", "INTEGER"),
            ("observations", "lane_xp_diff_15", "INTEGER"),
            ("personal_matches", "patch", "TEXT"),
        ] {
            ensure_column(&conn, table, column, decl)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Copia consistente de la base en `path` con `VACUUM INTO`,
    /// segura con la conexión abierta (para la copia de seguridad).
    /// Si `path` ya existe se sustituye: `VACUUM INTO` exige un
    /// destino nuevo.
    pub fn vacuum_into(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        if path.is_file() {
            std::fs::remove_file(path)?;
        }
        // VACUUM INTO no acepta parámetros ligados: la ruta va como
        // literal SQL con las comillas simples duplicadas.
        let literal = path.to_string_lossy().replace('\'', "''");
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch(&format!("VACUUM INTO '{literal}'"))
            .map_err(db_error)
    }

    pub fn is_seen(&self, match_id: &str) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT 1 FROM matches WHERE match_id = ?1",
            params![match_id],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// Marca una partida como vista sin procesar (otro parche/cola),
    /// para no volver a pedirla al reanudar.
    pub fn mark_skipped(&self, match_id: &str, queue_id: i64, patch: Option<&str>) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT OR IGNORE INTO matches (match_id, queue_id, patch, processed, seen_at)
             VALUES (?1, ?2, ?3, 0, ?4)",
            params![match_id, queue_id, patch, now_unix() as i64],
        );
    }

    /// Guarda una partida procesada con las observaciones de sus 10
    /// participantes. Devuelve cuántas observaciones se guardaron.
    pub fn record_match(
        &self,
        detail: &MatchDetail,
        timeline: Option<&MatchTimeline>,
    ) -> CoreResult<usize> {
        let patch = detail.patch.clone().unwrap_or_default();
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction().map_err(db_error)?;
        tx.execute(
            "INSERT OR IGNORE INTO matches (match_id, queue_id, patch, processed, seen_at)
             VALUES (?1, ?2, ?3, 1, ?4)",
            params![detail.match_id, detail.queue_id, patch, now_unix() as i64],
        )
        .map_err(db_error)?;
        let mut saved = 0;
        for participant in &detail.participants {
            if participant.role == Role::Unknown || participant.rune_ids.len() != 9 {
                continue;
            }
            let enemy = detail.lane_opponent(participant).map(|p| p.champion_id);
            let participant_timeline = timeline.and_then(|t| t.for_puuid(&participant.puuid));
            let skill_sequence = participant_timeline
                .filter(|t| !t.skill_sequence.is_empty())
                .map(|t| serde_json::to_string(&t.skill_sequence).unwrap_or_default());
            let purchase_order = participant_timeline
                .filter(|t| !t.purchase_order.is_empty())
                .map(|t| serde_json::to_string(&t.purchase_order).unwrap_or_default());
            let items: Vec<i64> = participant
                .item_ids
                .iter()
                .copied()
                .filter(|id| *id != 0)
                .collect();
            // Oro al 15 desde la timeline, si la hubo (comparación con
            // tu bracket en el análisis postpartida), y tú contra tu
            // rival de línea al 15 (matchup en detalle, v0.14).
            let frame_15 = timeline.and_then(|timeline| {
                if detail.game_duration_secs < 15 * 60 {
                    return None;
                }
                let mine_id = timeline.participant_id_of(&participant.puuid)?;
                let frame = timeline.frame_at_minute(15)?;
                let mine = frame.participant(mine_id)?.clone();
                let rival = detail
                    .lane_opponent(participant)
                    .and_then(|opponent| timeline.participant_id_of(&opponent.puuid))
                    .and_then(|rival_id| frame.participant(rival_id))
                    .cloned();
                Some((mine, rival))
            });
            let gold_at_15 = frame_15.as_ref().map(|(mine, _)| mine.total_gold);
            let lane_diff = |pick: fn(&crate::riot::FrameParticipant) -> i64| {
                frame_15
                    .as_ref()
                    .and_then(|(mine, rival)| rival.as_ref().map(|rival| pick(mine) - pick(rival)))
            };
            let lane_gold_diff_15 = lane_diff(|frame| frame.total_gold);
            let lane_cs_diff_15 = lane_diff(|frame| frame.cs);
            let lane_xp_diff_15 = lane_diff(|frame| frame.xp);
            tx.execute(
                "INSERT INTO observations
                 (match_id, champion_id, role, queue_id, patch, win,
                  primary_style_id, sub_style_id, rune_ids, spell_ids, item_ids,
                  enemy_champion_id, skill_sequence, purchase_order,
                  kills, deaths, assists, cs, damage_to_champions,
                  duration_secs, gold_at_15,
                  lane_gold_diff_15, lane_cs_diff_15, lane_xp_diff_15)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                         ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
                params![
                    detail.match_id,
                    participant.champion_id,
                    participant.role.slug(),
                    detail.queue_id,
                    patch,
                    participant.win as i64,
                    participant.primary_style_id,
                    participant.sub_style_id,
                    serde_json::to_string(&participant.rune_ids).unwrap_or_default(),
                    serde_json::to_string(&participant.spell_ids).unwrap_or_default(),
                    serde_json::to_string(&items).unwrap_or_default(),
                    enemy,
                    skill_sequence,
                    purchase_order,
                    participant.kills,
                    participant.deaths,
                    participant.assists,
                    participant.cs(),
                    participant.damage_to_champions,
                    detail.game_duration_secs,
                    gold_at_15,
                    lane_gold_diff_15,
                    lane_cs_diff_15,
                    lane_xp_diff_15,
                ],
            )
            .map_err(db_error)?;
            saved += 1;
        }
        tx.commit().map_err(db_error)?;
        Ok(saved)
    }

    pub fn seed_last_scanned(&self, puuid: &str) -> Option<u64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT last_scanned_at FROM seed_players WHERE puuid = ?1",
            params![puuid],
            |row| row.get::<_, i64>(0),
        )
        .ok()
        .map(|v| v as u64)
    }

    pub fn mark_seed_scanned(&self, puuid: &str) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT INTO seed_players (puuid, last_scanned_at) VALUES (?1, ?2)
             ON CONFLICT(puuid) DO UPDATE SET last_scanned_at = excluded.last_scanned_at",
            params![puuid, now_unix() as i64],
        );
    }

    pub fn processed_matches(&self) -> u64 {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT COUNT(*) FROM matches WHERE processed = 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v as u64)
        .unwrap_or(0)
    }

    /// Observaciones por campeón+rol de la pool en un modo y parche.
    pub fn observation_count(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        patch: &str,
    ) -> u64 {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT COUNT(*) FROM observations
             WHERE champion_id = ?1 AND role = ?2 AND queue_id = ?3 AND patch = ?4",
            params![champion_id, role.slug(), mode.queue_id(), patch],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v as u64)
        .unwrap_or(0)
    }

    /// Partidas procesadas de un modo y parche concretos.
    pub fn processed_matches_for(&self, mode: RankedMode, patch: &str) -> u64 {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT COUNT(*) FROM matches
             WHERE processed = 1 AND queue_id = ?1 AND patch = ?2",
            params![mode.queue_id(), patch],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v as u64)
        .unwrap_or(0)
    }

    /// Muestra del parche anterior más reciente con observaciones de
    /// este campeón+rol+modo. Sirve para enseñar qué había antes del
    /// cambio de parche sin sumarlo a la muestra útil actual.
    pub fn previous_patch_sample(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        current_patch: &str,
    ) -> Option<(String, u64)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT patch, COUNT(*) FROM observations
                 WHERE champion_id = ?1 AND role = ?2 AND queue_id = ?3
                   AND patch != ?4
                 GROUP BY patch",
            )
            .ok()?;
        let rows = stmt.query_map(
            params![champion_id, role.slug(), mode.queue_id(), current_patch],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        );
        let mut best: Option<(String, u64)> = None;
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                let candidate = (row.0, row.1.max(0) as u64);
                let replace = match &best {
                    None => true,
                    Some((patch, _)) => patch_key(&candidate.0) > patch_key(patch),
                };
                if replace {
                    best = Some(candidate);
                }
            }
        }
        best.filter(|(_, sample)| *sample > 0)
    }

    /// Registra una tanda terminada con la muestra de la pool antes y
    /// después. Es la base de la cadencia automática entre reinicios
    /// y de la estimación honesta de tandas restantes.
    pub fn record_collector_run(
        &self,
        run: &CollectorRunRecord,
        pool_samples: &[CollectorRunPoolSample],
    ) {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tx) = conn.transaction() else {
            return;
        };
        let inserted = tx.execute(
            "INSERT INTO collector_runs
             (automatic, queue_id, patch, started_at, finished_at,
              new_matches, skipped_matches, errors, stopped)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run.automatic as i64,
                run.mode.queue_id(),
                run.patch,
                run.started_at_unix,
                run.finished_at_unix,
                run.new_matches as i64,
                run.skipped_matches as i64,
                run.errors as i64,
                run.stopped as i64,
            ],
        );
        if inserted.is_err() {
            return;
        }
        let run_id = tx.last_insert_rowid();
        for sample in pool_samples {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO collector_run_pool
                 (run_id, champion_id, role, sample_before, sample_after)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    run_id,
                    sample.champion_id,
                    sample.role.slug(),
                    sample.sample_before as i64,
                    sample.sample_after as i64,
                ],
            );
        }
        let _ = tx.commit();
    }

    /// Última partida procesada vista, para bases anteriores a v0.10
    /// sin historial de tandas registrado.
    pub fn latest_processed_match_seen_at(&self) -> Option<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT MAX(seen_at) FROM matches WHERE processed = 1",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
    }

    pub fn latest_collector_run(&self) -> Option<CollectorRunRecord> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT automatic, queue_id, patch, started_at, finished_at,
                    new_matches, skipped_matches, errors, stopped
             FROM collector_runs
             ORDER BY finished_at DESC, id DESC
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )
        .ok()
        .map(
            |(automatic, queue_id, patch, started, finished, new, skipped, errors, stopped)| {
                CollectorRunRecord {
                    automatic: automatic != 0,
                    mode: RankedMode::from_queue_id(queue_id).unwrap_or(RankedMode::SoloDuo),
                    patch,
                    started_at_unix: started,
                    finished_at_unix: finished,
                    new_matches: new.max(0) as u64,
                    skipped_matches: skipped.max(0) as u64,
                    errors: errors.max(0) as u64,
                    stopped: stopped != 0,
                }
            },
        )
    }

    /// Ganancia media de muestra por tanda para un campeón+rol en el
    /// modo y parche actuales. Solo cuentan tandas con ganancia
    /// positiva: una tanda detenida a los diez segundos no debe
    /// hundir la estimación, y sin tandas útiles no hay estimación.
    pub fn average_sample_gain(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        patch: &str,
    ) -> Option<f64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let (total_gain, runs) = conn
            .query_row(
                "SELECT COALESCE(SUM(p.sample_after - p.sample_before), 0),
                        COUNT(*)
                 FROM collector_run_pool p
                 JOIN collector_runs r ON r.id = p.run_id
                 WHERE p.champion_id = ?1 AND p.role = ?2
                   AND r.queue_id = ?3 AND r.patch = ?4
                   AND p.sample_after > p.sample_before",
                params![champion_id, role.slug(), mode.queue_id(), patch],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .ok()?;
        if runs <= 0 || total_gain <= 0 {
            None
        } else {
            Some(total_gain as f64 / runs as f64)
        }
    }

    /// Guarda una instantánea de liga. Si la última guardada de ese modo
    /// es idéntica (tier/división/LP/W/L), no duplica y devuelve `false`.
    pub fn record_snapshot(&self, snapshot: &LeagueSnapshot) -> bool {
        if let Some(last) = self.latest_snapshot(snapshot.mode) {
            if last.same_league_state(snapshot) {
                return false;
            }
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO league_snapshots
             (mode, tier, rank, league_points, wins, losses, taken_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                snapshot.mode.slug(),
                snapshot.tier,
                snapshot.rank,
                snapshot.league_points,
                snapshot.wins,
                snapshot.losses,
                snapshot.taken_at_unix,
            ],
        )
        .is_ok()
    }

    pub fn latest_snapshot(&self, mode: RankedMode) -> Option<LeagueSnapshot> {
        self.snapshots(Some(mode), 0).into_iter().last()
    }

    /// Instantáneas desde `since_unix`, ordenadas de antigua a reciente.
    pub fn snapshots(&self, mode: Option<RankedMode>, since_unix: i64) -> Vec<LeagueSnapshot> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT mode, tier, rank, league_points, wins, losses, taken_at
             FROM league_snapshots
             WHERE taken_at >= ?1 AND (?2 IS NULL OR mode = ?2)
             ORDER BY taken_at ASC, id ASC",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return Vec::new(),
        };
        let mode_slug = mode.map(|m| m.slug());
        let rows = stmt.query_map(params![since_unix, mode_slug], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        });
        let mut snapshots = Vec::new();
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                let (mode, tier, rank, lp, wins, losses, taken_at) = row;
                snapshots.push(LeagueSnapshot {
                    mode: if mode == "flex" {
                        RankedMode::Flex
                    } else {
                        RankedMode::SoloDuo
                    },
                    tier,
                    rank,
                    league_points: lp,
                    wins,
                    losses,
                    taken_at_unix: taken_at,
                });
            }
        }
        snapshots
    }

    /// Guarda (o actualiza) el resumen de una partida tuya. Es la caché
    /// que evita repedir tus partidas a Riot en cada arranque.
    pub fn record_personal_match(&self, game: &PersonalMatch) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT INTO personal_matches
             (match_id, mode, champion_id, champion_name, role, win, kills,
              deaths, assists, cs, damage_to_champions, duration_secs,
              ended_at, enemy_champion_id, enemy_champion_name, patch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(match_id) DO UPDATE SET
              mode = excluded.mode, champion_id = excluded.champion_id,
              champion_name = excluded.champion_name, role = excluded.role,
              win = excluded.win, kills = excluded.kills,
              deaths = excluded.deaths, assists = excluded.assists,
              cs = excluded.cs,
              damage_to_champions = excluded.damage_to_champions,
              duration_secs = excluded.duration_secs,
              ended_at = excluded.ended_at,
              enemy_champion_id = excluded.enemy_champion_id,
              enemy_champion_name = excluded.enemy_champion_name,
              patch = excluded.patch",
            params![
                game.match_id,
                game.mode.slug(),
                game.champion_id,
                game.champion_name,
                game.role.slug(),
                game.win as i64,
                game.kills,
                game.deaths,
                game.assists,
                game.cs,
                game.damage_to_champions,
                game.duration_secs,
                game.ended_at_unix,
                game.enemy_champion_id,
                game.enemy_champion_name,
                game.patch,
            ],
        );
    }

    pub fn has_personal_match(&self, match_id: &str) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT 1 FROM personal_matches WHERE match_id = ?1",
            params![match_id],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// Tus partidas guardadas, de la más reciente a la más antigua.
    pub fn personal_matches(&self, limit: usize) -> Vec<PersonalMatch> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT match_id, mode, champion_id, champion_name, role, win,
                    kills, deaths, assists, cs, damage_to_champions,
                    duration_secs, ended_at, enemy_champion_id,
                    enemy_champion_name, patch
             FROM personal_matches
             ORDER BY ended_at DESC, match_id DESC
             LIMIT ?1",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return Vec::new(),
        };
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, i64>(12)?,
                row.get::<_, Option<i64>>(13)?,
                row.get::<_, Option<String>>(14)?,
                row.get::<_, Option<String>>(15)?,
            ))
        });
        let mut matches = Vec::new();
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                let (
                    match_id,
                    mode,
                    champion_id,
                    champion_name,
                    role,
                    win,
                    kills,
                    deaths,
                    assists,
                    cs,
                    damage,
                    duration,
                    ended_at,
                    enemy_id,
                    enemy_name,
                    patch,
                ) = row;
                matches.push(PersonalMatch {
                    match_id,
                    mode: if mode == "flex" {
                        RankedMode::Flex
                    } else {
                        RankedMode::SoloDuo
                    },
                    champion_id,
                    champion_name,
                    role: Role::all_known()
                        .into_iter()
                        .find(|r| r.slug() == role)
                        .unwrap_or(Role::Unknown),
                    win: win != 0,
                    kills,
                    deaths,
                    assists,
                    cs,
                    damage_to_champions: damage,
                    duration_secs: duration,
                    ended_at_unix: ended_at,
                    enemy_champion_id: enemy_id,
                    enemy_champion_name: enemy_name,
                    patch,
                });
            }
        }
        matches
    }

    /// ¿Ya se mostró hoy este aviso del guardarraíl?
    pub fn guardrail_alert_shown(&self, day_start_unix: i64, kind: &str, threshold: u32) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT 1 FROM guardrail_alerts
             WHERE day_start = ?1 AND kind = ?2 AND threshold = ?3",
            params![day_start_unix, kind, threshold as i64],
            |_| Ok(()),
        )
        .is_ok()
    }

    pub fn mark_guardrail_alert(&self, day_start_unix: i64, kind: &str, threshold: u32) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT OR IGNORE INTO guardrail_alerts (day_start, kind, threshold)
             VALUES (?1, ?2, ?3)",
            params![day_start_unix, kind, threshold as i64],
        );
    }

    /// Medias de tu bracket local para un campeón+rol+modo+parche,
    /// desde las observaciones del colector con estadísticas (v0.12).
    /// Las observaciones antiguas sin estadísticas no cuentan.
    pub fn bracket_stats(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        patch: &str,
    ) -> BracketStats {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn.query_row(
            "SELECT COUNT(*),
                    AVG(cs * 60.0 / duration_secs),
                    AVG(damage_to_champions * 60.0 / duration_secs),
                    AVG((kills + assists) * 1.0 / MAX(deaths, 1)),
                    AVG(gold_at_15),
                    COUNT(gold_at_15)
             FROM observations
             WHERE champion_id = ?1 AND role = ?2 AND queue_id = ?3 AND patch = ?4
               AND duration_secs > 0 AND cs IS NOT NULL",
            params![champion_id, role.slug(), mode.queue_id(), patch],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<f64>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        );
        match row {
            Ok((games, cs, damage, kda, gold, gold_games)) => BracketStats {
                games: games.max(0) as u64,
                cs_per_min: cs.unwrap_or(0.0),
                damage_per_min: damage.unwrap_or(0.0),
                kda: kda.unwrap_or(0.0),
                gold_at_15: gold,
                gold_at_15_games: gold_games.max(0) as u64,
            },
            Err(_) => BracketStats::default(),
        }
    }

    /// Análisis postpartida cacheado de una partida tuya, si ya se
    /// calculó. Se guarda el análisis derivado, nunca la timeline
    /// cruda (que trae PUUIDs de otros jugadores).
    pub fn postgame_analysis(&self, match_id: &str) -> Option<PostGameAnalysis> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let json: String = conn
            .query_row(
                "SELECT analysis_json FROM postgame_analyses WHERE match_id = ?1",
                params![match_id],
                |row| row.get(0),
            )
            .ok()?;
        serde_json::from_str(&json).ok()
    }

    pub fn record_postgame_analysis(&self, analysis: &PostGameAnalysis) {
        let Ok(json) = serde_json::to_string(analysis) else {
            return;
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT INTO postgame_analyses (match_id, analysis_json, fetched_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(match_id) DO UPDATE SET
              analysis_json = excluded.analysis_json,
              fetched_at = excluded.fetched_at",
            params![analysis.match_id, json, now_unix() as i64],
        );
    }

    pub fn aggregate(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        patch: &str,
    ) -> ChampionAggregate {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT win, primary_style_id, sub_style_id, rune_ids, spell_ids,
                    item_ids, enemy_champion_id, skill_sequence, purchase_order
             FROM observations
             WHERE champion_id = ?1 AND role = ?2 AND queue_id = ?3 AND patch = ?4",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return ChampionAggregate::default(),
        };
        let rows = stmt.query_map(
            params![champion_id, role.slug(), mode.queue_id(), patch],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            },
        );
        let mut aggregate = ChampionAggregate::default();
        let mut pages: HashMap<RunePage, (u64, u64)> = HashMap::new();
        let mut spells: HashMap<[i64; 2], (u64, u64)> = HashMap::new();
        let mut items: HashMap<i64, (u64, u64)> = HashMap::new();
        let mut firsts: HashMap<i64, (u64, u64)> = HashMap::new();
        let mut purchases_map: HashMap<Vec<i64>, (u64, u64)> = HashMap::new();
        let mut sequences: HashMap<Vec<String>, (u64, u64)> = HashMap::new();
        let mut matchups: HashMap<i64, (u64, u64)> = HashMap::new();

        if let Ok(rows) = rows {
            for row in rows.flatten() {
                let (win, primary, sub, rune_json, spell_json, item_json, enemy, seq, purchases) =
                    row;
                let win = win != 0;
                aggregate.games += 1;
                if win {
                    aggregate.wins += 1;
                }
                let bump = |map: &mut HashMap<i64, (u64, u64)>, key: i64| {
                    let entry = map.entry(key).or_default();
                    entry.0 += 1;
                    if win {
                        entry.1 += 1;
                    }
                };
                if let Ok(rune_ids) = serde_json::from_str::<Vec<i64>>(&rune_json) {
                    let page = RunePage {
                        primary_style_id: primary,
                        sub_style_id: sub,
                        rune_ids,
                    };
                    let entry = pages.entry(page).or_default();
                    entry.0 += 1;
                    if win {
                        entry.1 += 1;
                    }
                }
                if let Ok(spell_ids) = serde_json::from_str::<Vec<i64>>(&spell_json) {
                    if spell_ids.len() == 2 {
                        // Orden canónico para agrupar Flash+Smite y Smite+Flash.
                        let mut pair = [spell_ids[0], spell_ids[1]];
                        pair.sort_unstable();
                        let entry = spells.entry(pair).or_default();
                        entry.0 += 1;
                        if win {
                            entry.1 += 1;
                        }
                    }
                }
                if let Ok(item_ids) = serde_json::from_str::<Vec<i64>>(&item_json) {
                    let mut seen = Vec::new();
                    for item_id in item_ids {
                        if EXCLUDED_ITEMS.contains(&item_id) || seen.contains(&item_id) {
                            continue;
                        }
                        seen.push(item_id);
                        bump(&mut items, item_id);
                    }
                }
                if let Some(enemy_id) = enemy {
                    bump(&mut matchups, enemy_id);
                }
                if let Some(seq_json) = seq {
                    if let Ok(sequence) = serde_json::from_str::<Vec<String>>(&seq_json) {
                        if !sequence.is_empty() {
                            let entry = sequences.entry(sequence).or_default();
                            entry.0 += 1;
                            if win {
                                entry.1 += 1;
                            }
                        }
                    }
                }
                if let Some(purchase_json) = purchases {
                    if let Ok(order) = serde_json::from_str::<Vec<i64>>(&purchase_json) {
                        if let Some(first) = order.iter().find(|id| !EXCLUDED_ITEMS.contains(id)) {
                            bump(&mut firsts, *first);
                        }
                        let cleaned: Vec<i64> = order
                            .into_iter()
                            .filter(|id| !EXCLUDED_ITEMS.contains(id))
                            .collect();
                        if !cleaned.is_empty() {
                            let entry = purchases_map.entry(cleaned).or_default();
                            entry.0 += 1;
                            if win {
                                entry.1 += 1;
                            }
                        }
                    }
                }
            }
        }

        fn collect<T>(map: HashMap<T, (u64, u64)>) -> Vec<CountedOption<T>> {
            map.into_iter()
                .map(|(value, (games, wins))| CountedOption { value, games, wins })
                .collect()
        }
        aggregate.rune_pages = collect(pages);
        aggregate.spell_pairs = collect(spells);
        aggregate.final_items = collect(items);
        aggregate.first_purchases = collect(firsts);
        aggregate.purchase_orders = collect(purchases_map);
        aggregate.skill_sequences = collect(sequences);
        aggregate.matchups = collect(matchups);
        aggregate
    }

    /// Agregados de un cruce concreto contra el rival de línea
    /// (v0.14): winrate, diferencias medias al 15 con su muestra
    /// propia, páginas de runas y primer objeto completo en ese
    /// cruce. Sin observaciones, agregado vacío (games = 0).
    pub fn matchup_aggregate(
        &self,
        champion_id: i64,
        role: Role,
        mode: RankedMode,
        patch: &str,
        enemy_champion_id: i64,
    ) -> MatchupAggregate {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = match conn.prepare(
            "SELECT win, primary_style_id, sub_style_id, rune_ids, item_ids,
                    purchase_order, lane_gold_diff_15, lane_cs_diff_15,
                    lane_xp_diff_15
             FROM observations
             WHERE champion_id = ?1 AND role = ?2 AND queue_id = ?3
               AND patch = ?4 AND enemy_champion_id = ?5",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return MatchupAggregate::default(),
        };
        let rows = stmt.query_map(
            params![
                champion_id,
                role.slug(),
                mode.queue_id(),
                patch,
                enemy_champion_id
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                ))
            },
        );
        let mut aggregate = MatchupAggregate::default();
        let mut pages: HashMap<RunePage, (u64, u64)> = HashMap::new();
        let mut first_items: HashMap<i64, (u64, u64)> = HashMap::new();
        let (mut gold_sum, mut cs_sum, mut xp_sum) = (0i64, 0i64, 0i64);
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                let (
                    win,
                    primary,
                    sub,
                    rune_json,
                    item_json,
                    purchase_json,
                    gold_diff,
                    cs_diff,
                    xp_diff,
                ) = row;
                let win = win != 0;
                aggregate.games += 1;
                if win {
                    aggregate.wins += 1;
                }
                if let (Some(gold), Some(cs), Some(xp)) = (gold_diff, cs_diff, xp_diff) {
                    aggregate.lane_games += 1;
                    gold_sum += gold;
                    cs_sum += cs;
                    xp_sum += xp;
                }
                if let Ok(rune_ids) = serde_json::from_str::<Vec<i64>>(&rune_json) {
                    if rune_ids.len() == 9 {
                        let page = RunePage {
                            primary_style_id: primary,
                            sub_style_id: sub,
                            rune_ids,
                        };
                        let entry = pages.entry(page).or_default();
                        entry.0 += 1;
                        if win {
                            entry.1 += 1;
                        }
                    }
                }
                // Primer objeto completo: el primero del orden de
                // compra que sigue en el inventario final y no son
                // botas ni consumibles. Los componentes comprados y
                // consumidos al completar no están en el final.
                let final_items: Vec<i64> = serde_json::from_str(&item_json).unwrap_or_default();
                if let Some(purchase_json) = purchase_json {
                    if let Ok(order) = serde_json::from_str::<Vec<i64>>(&purchase_json) {
                        if let Some(first) = order.iter().find(|id| {
                            final_items.contains(id)
                                && !is_boots(**id)
                                && !EXCLUDED_ITEMS.contains(id)
                        }) {
                            let entry = first_items.entry(*first).or_default();
                            entry.0 += 1;
                            if win {
                                entry.1 += 1;
                            }
                        }
                    }
                }
            }
        }
        if aggregate.lane_games > 0 {
            let n = aggregate.lane_games as f64;
            aggregate.avg_gold_diff_15 = Some(gold_sum as f64 / n);
            aggregate.avg_cs_diff_15 = Some(cs_sum as f64 / n);
            aggregate.avg_xp_diff_15 = Some(xp_sum as f64 / n);
        }
        fn collect<T>(map: HashMap<T, (u64, u64)>) -> Vec<CountedOption<T>> {
            map.into_iter()
                .map(|(value, (games, wins))| CountedOption { value, games, wins })
                .collect()
        }
        aggregate.rune_pages = collect(pages);
        aggregate.first_items = collect(first_items);
        aggregate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::riot::{parse_match_detail, parse_match_timeline};
    use serde_json::json;

    fn temp_store() -> (Store, std::path::PathBuf) {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rift-store-test-{}-{}-{unique}",
            std::process::id(),
            now_unix()
        ));
        let path = dir.join("collector.db");
        (Store::open(&path).unwrap(), dir)
    }

    fn warwick_match(id: &str, win: bool, core_item: i64, enemy_id: i64) -> MatchDetail {
        let mut fixture = crate::riot::tests::match_fixture();
        fixture["metadata"]["matchId"] = json!(id);
        fixture["info"]["participants"][0]["win"] = json!(win);
        fixture["info"]["participants"][0]["item0"] = json!(core_item);
        fixture["info"]["participants"][1]["championId"] = json!(enemy_id);
        parse_match_detail(&fixture).unwrap()
    }

    #[test]
    fn records_dedupes_and_aggregates() {
        let (store, dir) = temp_store();
        let timeline = parse_match_timeline(&json!({
            "info": {
                "participants": [{"participantId": 1, "puuid": "p1"}],
                "frames": [{"events": [
                    {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 1102},
                    {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 2},
                    {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 1},
                    {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 2},
                    {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 3},
                    {"type": "SKILL_LEVEL_UP", "participantId": 1, "skillSlot": 2}
                ]}]
            }
        }));
        for i in 0..4 {
            let detail = warwick_match(&format!("EUW1_{i}"), i < 3, 6631, 64);
            assert!(!store.is_seen(&detail.match_id));
            store.record_match(&detail, Some(&timeline)).unwrap();
            assert!(store.is_seen(&detail.match_id));
        }
        store.mark_skipped("EUW1_old", 420, Some("16.23"));
        assert!(store.is_seen("EUW1_old"));
        assert_eq!(store.processed_matches(), 4);
        assert_eq!(
            store.observation_count(19, Role::Jungle, RankedMode::SoloDuo, "16.24"),
            4
        );

        let aggregate = store.aggregate(19, Role::Jungle, RankedMode::SoloDuo, "16.24");
        assert_eq!(aggregate.games, 4);
        assert_eq!(aggregate.wins, 3);
        assert_eq!(aggregate.rune_pages.len(), 1);
        assert_eq!(aggregate.rune_pages[0].games, 4);
        // Abalorio 3364 excluido de los objetos finales.
        assert!(aggregate.final_items.iter().all(|i| i.value != 3364));
        assert!(aggregate
            .final_items
            .iter()
            .any(|i| i.value == 6631 && i.games == 4));
        assert_eq!(aggregate.matchups[0].value, 64);
        assert_eq!(aggregate.first_purchases[0].value, 1102);

        let rec = aggregate
            .to_recommendation(
                19,
                "Warwick",
                Role::Jungle,
                RankedMode::SoloDuo,
                "16.24",
                |id| format!("Campeón {id}"),
            )
            .unwrap();
        assert_eq!(rec.source, RecommendationSource::Local);
        assert_eq!(rec.sample_size, Some(4));
        assert_eq!(rec.rune_ids.len(), 9);
        assert_eq!(rec.spell_ids, vec![4, 11]);
        assert!(rec.core_item_ids.contains(&6631));
        assert_eq!(rec.starter_item_ids, vec![1102]);
        assert_eq!(rec.skill_order[0], "W");
        // Matchup con n=4 no llega al mínimo de counters locales.
        assert!(rec.weak_counters.is_empty() && rec.strong_counters.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshots_dedupe_and_personal_matches_round_trip() {
        let (store, dir) = temp_store();
        let snap = |lp: i64, taken_at: i64| LeagueSnapshot {
            mode: RankedMode::SoloDuo,
            tier: "GOLD".into(),
            rank: "II".into(),
            league_points: lp,
            wins: 60,
            losses: 55,
            taken_at_unix: taken_at,
        };
        assert!(store.record_snapshot(&snap(40, 1000)));
        // Idéntica seguida: no duplica.
        assert!(!store.record_snapshot(&snap(40, 2000)));
        assert!(store.record_snapshot(&snap(62, 3000)));
        let snapshots = store.snapshots(None, 0);
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[1].league_points, 62);
        assert_eq!(
            store
                .latest_snapshot(RankedMode::SoloDuo)
                .unwrap()
                .taken_at_unix,
            3000
        );
        assert!(store.latest_snapshot(RankedMode::Flex).is_none());

        let detail = warwick_match("EUW1_personal", true, 6631, 64);
        let personal = PersonalMatch::from_detail(&detail, "p1").unwrap();
        assert_eq!(personal.champion_name, "Warwick");
        assert_eq!(personal.enemy_champion_name.as_deref(), Some("LeeSin"));
        assert!(personal.ended_at_unix > 0);
        assert!(!store.has_personal_match("EUW1_personal"));
        store.record_personal_match(&personal);
        assert!(store.has_personal_match("EUW1_personal"));
        let loaded = store.personal_matches(10);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], personal);

        // Guardarraíl: una vez por umbral y día.
        assert!(!store.guardrail_alert_shown(5000, "loss_streak", 3));
        store.mark_guardrail_alert(5000, "loss_streak", 3);
        assert!(store.guardrail_alert_shown(5000, "loss_streak", 3));
        assert!(!store.guardrail_alert_shown(5000, "loss_streak", 4));
        assert!(!store.guardrail_alert_shown(6000, "loss_streak", 3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn collector_runs_previous_patch_and_average_gain() {
        let (store, dir) = temp_store();
        // Dos partidas del parche anterior y una del actual.
        for (id, version) in [
            ("EUW1_old1", "16.23.1.1"),
            ("EUW1_old2", "16.23.1.1"),
            ("EUW1_new1", "16.24.1.1"),
        ] {
            let mut detail = warwick_match(id, true, 6631, 64);
            detail.patch = crate::model::patch_of_version(version);
            store.record_match(&detail, None).unwrap();
        }
        assert_eq!(
            store.previous_patch_sample(19, Role::Jungle, RankedMode::SoloDuo, "16.24"),
            Some(("16.23".to_string(), 2))
        );
        assert_eq!(store.processed_matches_for(RankedMode::SoloDuo, "16.24"), 1);
        assert_eq!(store.processed_matches_for(RankedMode::Flex, "16.24"), 0);
        assert!(store.latest_collector_run().is_none());
        assert!(store
            .average_sample_gain(19, Role::Jungle, RankedMode::SoloDuo, "16.24")
            .is_none());

        let run = |finished: i64, new_matches: u64| CollectorRunRecord {
            automatic: true,
            mode: RankedMode::SoloDuo,
            patch: "16.24".into(),
            started_at_unix: finished - 600,
            finished_at_unix: finished,
            new_matches,
            skipped_matches: 3,
            errors: 0,
            stopped: false,
        };
        let sample = |before: u64, after: u64| CollectorRunPoolSample {
            champion_id: 19,
            role: Role::Jungle,
            sample_before: before,
            sample_after: after,
        };
        store.record_collector_run(&run(10_000, 40), &[sample(1, 21)]);
        // Tanda sin ganancia: no hunde la media.
        store.record_collector_run(&run(20_000, 0), &[sample(21, 21)]);
        store.record_collector_run(&run(30_000, 60), &[sample(21, 61)]);
        let latest = store.latest_collector_run().unwrap();
        assert!(latest.automatic);
        assert_eq!(latest.finished_at_unix, 30_000);
        assert_eq!(latest.new_matches, 60);
        // (20 + 40) / 2 tandas con ganancia.
        assert_eq!(
            store.average_sample_gain(19, Role::Jungle, RankedMode::SoloDuo, "16.24"),
            Some(30.0)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bracket_stats_and_postgame_cache_round_trip() {
        let (store, dir) = temp_store();
        // Timeline con frame al 15: oro de Warwick (participante 1).
        let timeline = parse_match_timeline(&json!({
            "info": {
                "participants": [{"participantId": 1, "puuid": "p1"}],
                "frames": [{
                    "timestamp": 15 * 60_000,
                    "participantFrames": {
                        "1": {"participantId": 1, "totalGold": 6800,
                              "minionsKilled": 30, "jungleMinionsKilled": 90,
                              "xp": 6500, "level": 9}
                    },
                    "events": []
                }]
            }
        }));
        for i in 0..2 {
            let detail = warwick_match(&format!("EUW1_bracket{i}"), true, 6631, 64);
            store.record_match(&detail, Some(&timeline)).unwrap();
        }
        // Sin timeline: cuenta para CS/daño/KDA pero no para oro al 15.
        let detail = warwick_match("EUW1_bracket_sin_timeline", false, 6631, 64);
        store.record_match(&detail, None).unwrap();

        let bracket = store.bracket_stats(19, Role::Jungle, RankedMode::SoloDuo, "16.24");
        assert_eq!(bracket.games, 3);
        // Warwick del fixture: 200 CS y 21.000 de daño en 30 min.
        assert!((bracket.cs_per_min - 200.0 / 30.0).abs() < 0.01);
        assert!((bracket.damage_per_min - 700.0).abs() < 0.01);
        assert!((bracket.kda - 19.0 / 3.0).abs() < 0.01);
        assert_eq!(bracket.gold_at_15, Some(6800.0));
        assert_eq!(bracket.gold_at_15_games, 2);
        // Otro parche: sin muestra.
        assert_eq!(
            store
                .bracket_stats(19, Role::Jungle, RankedMode::SoloDuo, "16.23")
                .games,
            0
        );

        // Caché del análisis postpartida: ida y vuelta sin PUUIDs.
        assert!(store.postgame_analysis("EUW1_bracket0").is_none());
        let analysis = PostGameAnalysis {
            match_id: "EUW1_bracket0".into(),
            champion_name: "Warwick".into(),
            gold_diff_series: vec![(0, 0), (15, -380), (30, 2_700)],
            reading: vec!["Al 15 ibas +420 de oro.".into()],
            ..Default::default()
        };
        store.record_postgame_analysis(&analysis);
        assert_eq!(store.postgame_analysis("EUW1_bracket0"), Some(analysis));

        // El parche de tus partidas se guarda y se recupera.
        let personal = PersonalMatch::from_detail(&detail, "p1").unwrap();
        assert_eq!(personal.patch.as_deref(), Some("16.24"));
        store.record_personal_match(&personal);
        assert_eq!(store.personal_matches(1)[0].patch.as_deref(), Some("16.24"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn matchup_aggregate_lane_diffs_runes_and_first_item() {
        let (store, dir) = temp_store();
        // Timeline: compras (starter, componente, primer objeto,
        // botas) y frame al 15 de Warwick (1) contra Lee Sin (2).
        let timeline = parse_match_timeline(&json!({
            "info": {
                "participants": [
                    {"participantId": 1, "puuid": "p1"},
                    {"participantId": 2, "puuid": "p2"}
                ],
                "frames": [
                    {"timestamp": 0, "events": [
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 1102},
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 1036},
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 6631},
                        {"type": "ITEM_PURCHASED", "participantId": 1, "itemId": 3047}
                    ]},
                    {"timestamp": 15 * 60_000,
                     "participantFrames": {
                        "1": {"participantId": 1, "totalGold": 6800,
                              "minionsKilled": 30, "jungleMinionsKilled": 90,
                              "xp": 6500, "level": 9},
                        "2": {"participantId": 2, "totalGold": 6200,
                              "minionsKilled": 25, "jungleMinionsKilled": 80,
                              "xp": 6100, "level": 9}
                     },
                     "events": []}
                ]
            }
        }));
        for i in 0..3 {
            let detail = warwick_match(&format!("EUW1_matchup{i}"), i < 2, 6631, 64);
            store.record_match(&detail, Some(&timeline)).unwrap();
        }
        // Sin timeline: cuenta para el cruce, no para las diferencias.
        let detail = warwick_match("EUW1_matchup_sin_timeline", true, 6631, 64);
        store.record_match(&detail, None).unwrap();
        // Otro rival: no entra en este cruce.
        let detail = warwick_match("EUW1_otro_rival", true, 6631, 104);
        store.record_match(&detail, Some(&timeline)).unwrap();

        let aggregate = store.matchup_aggregate(19, Role::Jungle, RankedMode::SoloDuo, "16.24", 64);
        assert_eq!(aggregate.games, 4);
        assert_eq!(aggregate.wins, 3);
        assert_eq!(aggregate.lane_games, 3);
        assert_eq!(aggregate.avg_gold_diff_15, Some(600.0));
        assert_eq!(aggregate.avg_cs_diff_15, Some(15.0));
        assert_eq!(aggregate.avg_xp_diff_15, Some(400.0));
        assert_eq!(aggregate.rune_pages.len(), 1);
        assert_eq!(aggregate.rune_pages[0].games, 4);
        // Primer objeto completo: 6631 (ni starter, ni componente
        // 1036 que no queda en el inventario final, ni botas).
        assert_eq!(aggregate.first_items.len(), 1);
        assert_eq!(aggregate.first_items[0].value, 6631);
        assert_eq!(aggregate.first_items[0].games, 3);
        // Cruce sin observaciones: vacío, sin inventar.
        let empty = store.matchup_aggregate(19, Role::Jungle, RankedMode::SoloDuo, "16.24", 999);
        assert_eq!(empty.games, 0);
        assert_eq!(empty.win_rate(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shrinkage_prefers_popular_over_rare_perfect() {
        let popular = CountedOption {
            value: "habitual",
            games: 400,
            wins: 220,
        };
        let rare = CountedOption {
            value: "rara",
            games: 3,
            wins: 3,
        };
        assert!(popular.score() > rare.score());
    }

    #[test]
    fn local_off_meta_candidates_carry_quota_and_sample() {
        // Agregado sintético de tu bracket: página habitual, página
        // rara con muestra (80/1000) y objeto final raro (60/1000).
        let page = |keystone: i64| RunePage {
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![keystone, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
        };
        let aggregate = ChampionAggregate {
            games: 1000,
            wins: 510,
            rune_pages: vec![
                CountedOption {
                    value: page(8008),
                    games: 600,
                    wins: 306,
                },
                CountedOption {
                    value: page(8010),
                    games: 80,
                    wins: 44,
                },
                // Rara pero sin muestra mínima: no se recoge.
                CountedOption {
                    value: page(8005),
                    games: 20,
                    wins: 14,
                },
            ],
            spell_pairs: vec![CountedOption {
                value: [4, 11],
                games: 1000,
                wins: 510,
            }],
            final_items: vec![
                CountedOption {
                    value: 3111,
                    games: 900,
                    wins: 459,
                },
                CountedOption {
                    value: 6631,
                    games: 800,
                    wins: 408,
                },
                CountedOption {
                    value: 3153,
                    games: 700,
                    wins: 357,
                },
                CountedOption {
                    value: 6333,
                    games: 600,
                    wins: 306,
                },
                CountedOption {
                    value: 3065,
                    games: 60,
                    wins: 34,
                },
            ],
            first_purchases: vec![CountedOption {
                value: 1102,
                games: 1000,
                wins: 510,
            }],
            ..Default::default()
        };
        let rec = aggregate
            .to_recommendation(
                19,
                "Warwick",
                Role::Jungle,
                RankedMode::SoloDuo,
                "16.24",
                |id| format!("Campeón {id}"),
            )
            .unwrap();
        assert_eq!(rec.rune_ids[0], 8008);
        assert_eq!(rec.off_meta_candidates.len(), 2);
        let rare_page = &rec.off_meta_candidates[0];
        assert_eq!(rare_page.rune_ids[0], 8010);
        assert_eq!(rare_page.sample_size, 80);
        assert_eq!(rare_page.pick_rate, Some(0.08));
        assert_eq!(rare_page.principal_pick_rate, Some(0.6));
        // Winrate ajustado con shrinkage: por encima del 51% principal.
        assert!(rare_page.adjusted_win_rate() > 0.51);
        let rare_item = &rec.off_meta_candidates[1];
        assert_eq!(rare_item.item_id, Some(3065));
        assert_eq!(rare_item.pick_rate, Some(0.06));
    }

    #[test]
    fn skill_priority_from_sequence() {
        let sequence: Vec<String> = ["W", "Q", "E", "W", "W", "R", "W", "Q", "W"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(skill_priority(&sequence), vec!["W", "Q", "E"]);
    }
}
