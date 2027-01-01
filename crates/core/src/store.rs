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
    is_boots, now_unix, CounterEntry, RankedMode, Recommendation, RecommendationSource, Role,
};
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
            source_note: None,
            variant_label: None,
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

fn db_error(e: rusqlite::Error) -> CoreError {
    CoreError::msg(format!("almacén local del colector: {e}"))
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
            );",
        )
        .map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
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
            tx.execute(
                "INSERT INTO observations
                 (match_id, champion_id, role, queue_id, patch, win,
                  primary_style_id, sub_style_id, rune_ids, spell_ids, item_ids,
                  enemy_champion_id, skill_sequence, purchase_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
              ended_at, enemy_champion_id, enemy_champion_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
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
              enemy_champion_name = excluded.enemy_champion_name",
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
                    enemy_champion_name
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
    fn skill_priority_from_sequence() {
        let sequence: Vec<String> = ["W", "Q", "E", "W", "W", "R", "W", "Q", "W"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(skill_priority(&sequence), vec!["W", "Q", "E"]);
    }
}
