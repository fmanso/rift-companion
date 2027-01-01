//! Sesión, progreso de LP y panel personal de la pool (v0.6).
//!
//! Todo lo de aquí es lógica pura sobre datos ya descargados o guardados
//! en local: instantáneas de liga, resúmenes de tus partidas y ajustes
//! del guardarraíl. Sin red y sin UI, para poder testearlo con fixtures.
//!
//! Decisiones de diseño:
//! - La «sesión» es el día natural local (la app calcula el inicio del
//!   día y lo pasa como rango Unix); el LP neto se calcula contra la
//!   última instantánea anterior al día si existe, y si no contra la
//!   primera de hoy etiquetándolo «desde que abriste la app». Nunca se
//!   inventa una referencia.
//! - El valor ordenable de un rango es tier×400 + división×100 + LP.
//!   En apex (Master+) no hay divisiones: el valor es la base de Master
//!   más los LP, continuo entre Master/Gran Maestro/Challenger porque
//!   esos tiers son umbrales de LP sobre la misma escalera.

use crate::model::{RankedMode, Role};
use crate::riot::{is_apex_tier, tier_label_es, LeagueEntry, MatchDetail};

/// Instantánea de tu liga en un modo, guardada en el SQLite local.
#[derive(Debug, Clone, PartialEq)]
pub struct LeagueSnapshot {
    pub mode: RankedMode,
    pub tier: String,
    pub rank: String,
    pub league_points: i64,
    pub wins: i64,
    pub losses: i64,
    pub taken_at_unix: i64,
}

impl LeagueSnapshot {
    pub fn from_entry(entry: &LeagueEntry, taken_at_unix: i64) -> Option<Self> {
        Some(Self {
            mode: entry.mode()?,
            tier: entry.tier.clone(),
            rank: entry.rank.clone(),
            league_points: entry.league_points,
            wins: entry.wins,
            losses: entry.losses,
            taken_at_unix,
        })
    }

    /// Valor numérico ordenable para graficar y restar LP entre
    /// instantáneas. `None` si el tier no se reconoce (sin rango).
    pub fn value(&self) -> Option<i64> {
        rank_value(&self.tier, &self.rank, self.league_points)
    }

    pub fn label_es(&self) -> String {
        let tier = tier_label_es(&self.tier);
        if is_apex_tier(&self.tier) {
            format!("{tier} · {} LP", self.league_points)
        } else {
            format!("{tier} {} · {} LP", self.rank, self.league_points)
        }
    }

    /// Misma foto de liga que otra (para no guardar duplicados seguidos).
    pub fn same_league_state(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.tier == other.tier
            && self.rank == other.rank
            && self.league_points == other.league_points
            && self.wins == other.wins
            && self.losses == other.losses
    }
}

const TIER_ORDER: [&str; 10] = [
    "IRON",
    "BRONZE",
    "SILVER",
    "GOLD",
    "PLATINUM",
    "EMERALD",
    "DIAMOND",
    "MASTER",
    "GRANDMASTER",
    "CHALLENGER",
];

/// Tier+división+LP a un valor ordenable. Cada división vale 100 LP y
/// cada tier 400, así que subir de Oro I 90 LP a Platino IV 10 LP es
/// +20. En apex el valor es base de Master + LP (sin saltos entre
/// Master, Gran Maestro y Challenger).
pub fn rank_value(tier: &str, rank: &str, league_points: i64) -> Option<i64> {
    let tier = tier.trim().to_ascii_uppercase();
    let index = TIER_ORDER.iter().position(|t| *t == tier)? as i64;
    let lp = league_points.max(0);
    if is_apex_tier(&tier) {
        // Base de Master (índice 7) + LP: continuo en toda la escalera apex.
        return Some(7 * 400 + lp);
    }
    let division = match rank.trim().to_ascii_uppercase().as_str() {
        "IV" => 0,
        "III" => 100,
        "II" => 200,
        "I" => 300,
        _ => return None,
    };
    Some(index * 400 + division + lp)
}

/// De dónde sale la referencia del LP neto del día.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetLpReference {
    /// Última instantánea de ayer o antes: LP neto del día completo.
    BeforeToday,
    /// Primera instantánea de hoy: solo desde que abriste la app.
    FirstToday,
    /// Sin instantáneas suficientes: no se muestra ningún número.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetLp {
    pub delta: Option<i64>,
    pub reference: NetLpReference,
}

/// LP neto de hoy en un modo desde las instantáneas guardadas.
/// `snapshots` puede venir en cualquier orden; se filtra por modo.
pub fn net_lp_today(snapshots: &[LeagueSnapshot], mode: RankedMode, day_start_unix: i64) -> NetLp {
    let mut mine: Vec<&LeagueSnapshot> = snapshots.iter().filter(|s| s.mode == mode).collect();
    mine.sort_by_key(|s| s.taken_at_unix);
    let Some(latest) = mine.last() else {
        return NetLp {
            delta: None,
            reference: NetLpReference::None,
        };
    };
    // Sin instantánea de hoy no sabemos el LP actual: nada que restar.
    if latest.taken_at_unix < day_start_unix {
        return NetLp {
            delta: None,
            reference: NetLpReference::None,
        };
    }
    let Some(latest_value) = latest.value() else {
        return NetLp {
            delta: None,
            reference: NetLpReference::None,
        };
    };
    if let Some(reference) = mine
        .iter()
        .rev()
        .find(|s| s.taken_at_unix < day_start_unix)
        .and_then(|s| s.value())
    {
        return NetLp {
            delta: Some(latest_value - reference),
            reference: NetLpReference::BeforeToday,
        };
    }
    let first_today = mine.iter().find(|s| s.taken_at_unix >= day_start_unix);
    match first_today.and_then(|s| s.value()) {
        // Una sola instantánea hoy: delta 0 sería inventado.
        Some(first)
            if mine
                .iter()
                .filter(|s| s.taken_at_unix >= day_start_unix)
                .count()
                >= 2 =>
        {
            NetLp {
                delta: Some(latest_value - first),
                reference: NetLpReference::FirstToday,
            }
        }
        _ => NetLp {
            delta: None,
            reference: NetLpReference::None,
        },
    }
}

/// Resumen de una partida tuya, tal como se guarda en el SQLite local.
/// Sin PUUIDs: ni el tuyo ni los de nadie.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalMatch {
    pub match_id: String,
    pub mode: RankedMode,
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    pub win: bool,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub cs: i64,
    pub damage_to_champions: i64,
    pub duration_secs: i64,
    /// Fin de la partida (Unix, segundos). 0 si Riot no lo dio.
    pub ended_at_unix: i64,
    pub enemy_champion_id: Option<i64>,
    pub enemy_champion_name: Option<String>,
    /// Parche de la partida («16.24»), para comparar con tu bracket
    /// local del mismo parche. `None` en partidas guardadas antes de
    /// la v0.12.
    pub patch: Option<String>,
}

impl PersonalMatch {
    pub fn from_detail(detail: &MatchDetail, puuid: &str) -> Option<Self> {
        let mode = RankedMode::from_queue_id(detail.queue_id)?;
        let me = detail.participant(puuid)?;
        let enemy = detail.lane_opponent(me);
        Some(Self {
            match_id: detail.match_id.clone(),
            mode,
            champion_id: me.champion_id,
            champion_name: me.champion_name.clone(),
            role: me.role,
            win: me.win,
            kills: me.kills,
            deaths: me.deaths,
            assists: me.assists,
            cs: me.cs(),
            damage_to_champions: me.damage_to_champions,
            duration_secs: detail.game_duration_secs,
            ended_at_unix: detail.game_end_unix(),
            enemy_champion_id: enemy.map(|p| p.champion_id),
            enemy_champion_name: enemy.map(|p| p.champion_name.clone()),
            patch: detail.patch.clone(),
        })
    }

    pub fn kda(&self) -> f64 {
        (self.kills + self.assists) as f64 / self.deaths.max(1) as f64
    }
}

/// Tu día ranked: W-L, racha y partidas de hoy (ambos modos).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DayStats {
    pub wins: u64,
    pub losses: u64,
    /// Racha actual con signo: +3 = tres victorias seguidas, −2 = dos
    /// derrotas. Se calcula sobre tus partidas más recientes aunque la
    /// racha empezara ayer.
    pub streak: i32,
    /// Partidas de hoy, de la más reciente a la más antigua.
    pub games_today: Vec<PersonalMatch>,
}

impl DayStats {
    pub fn games(&self) -> u64 {
        self.wins + self.losses
    }
}

/// Estadísticas del día desde tus partidas guardadas. El rango del día
/// lo decide la app con la hora local; aquí solo se filtra.
pub fn day_stats(matches: &[PersonalMatch], day_start_unix: i64, day_end_unix: i64) -> DayStats {
    let mut sorted: Vec<&PersonalMatch> = matches.iter().filter(|m| m.ended_at_unix > 0).collect();
    sorted.sort_by_key(|m| std::cmp::Reverse(m.ended_at_unix));

    // Racha: desde la partida más reciente hacia atrás.
    let mut streak = 0i32;
    if let Some(latest) = sorted.first() {
        for game in &sorted {
            if game.win == latest.win {
                streak += if latest.win { 1 } else { -1 };
            } else {
                break;
            }
        }
    }

    let games_today: Vec<PersonalMatch> = sorted
        .iter()
        .filter(|m| m.ended_at_unix >= day_start_unix && m.ended_at_unix < day_end_unix)
        .map(|m| (*m).clone())
        .collect();
    DayStats {
        wins: games_today.iter().filter(|m| m.win).count() as u64,
        losses: games_today.iter().filter(|m| !m.win).count() as u64,
        streak,
        games_today,
    }
}

/// Agregado personal de un campeón de tu pool en un modo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PoolPanelEntry {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    pub games: u64,
    pub wins: u64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub cs: i64,
    pub damage_to_champions: i64,
    pub duration_secs: i64,
    /// Mejor matchup personal (rival, partidas, victorias) con n≥3.
    pub best_matchup: Option<(String, u64, u64)>,
    /// Peor matchup personal con n≥3.
    pub worst_matchup: Option<(String, u64, u64)>,
}

impl PoolPanelEntry {
    pub fn win_rate(&self) -> Option<f64> {
        if self.games > 0 {
            Some(self.wins as f64 / self.games as f64)
        } else {
            None
        }
    }

    pub fn kda(&self) -> Option<f64> {
        if self.games > 0 {
            Some((self.kills + self.assists) as f64 / self.deaths.max(1) as f64)
        } else {
            None
        }
    }

    pub fn cs_per_min(&self) -> Option<f64> {
        if self.duration_secs > 0 {
            Some(self.cs as f64 / (self.duration_secs as f64 / 60.0))
        } else {
            None
        }
    }

    pub fn damage_per_min(&self) -> Option<f64> {
        if self.duration_secs > 0 {
            Some(self.damage_to_champions as f64 / (self.duration_secs as f64 / 60.0))
        } else {
            None
        }
    }
}

/// Mínimo de partidas contra un rival para enseñarlo como matchup
/// personal. Es muestra pequeña y la UI lo etiqueta como tal.
pub const MIN_PERSONAL_MATCHUP_GAMES: u64 = 3;

/// Panel de tu pool desde tus partidas guardadas: una entrada por
/// campeón+rol de la pool, solo partidas de ese modo y ese rol.
/// Orden fijo: más partidas primero, luego mejor winrate.
pub fn pool_panel(
    matches: &[PersonalMatch],
    pool: &[(i64, String, Role)],
    mode: RankedMode,
) -> Vec<PoolPanelEntry> {
    let mut entries: Vec<PoolPanelEntry> = pool
        .iter()
        .map(|(champion_id, champion_name, role)| {
            let mut entry = PoolPanelEntry {
                champion_id: *champion_id,
                champion_name: champion_name.clone(),
                role: *role,
                ..Default::default()
            };
            let mut matchups: std::collections::HashMap<String, (u64, u64)> =
                std::collections::HashMap::new();
            for game in matches
                .iter()
                .filter(|m| m.mode == mode && m.champion_id == *champion_id && m.role == *role)
            {
                entry.games += 1;
                if game.win {
                    entry.wins += 1;
                }
                entry.kills += game.kills;
                entry.deaths += game.deaths;
                entry.assists += game.assists;
                entry.cs += game.cs;
                entry.damage_to_champions += game.damage_to_champions;
                entry.duration_secs += game.duration_secs;
                if let Some(enemy) = &game.enemy_champion_name {
                    let slot = matchups.entry(enemy.clone()).or_default();
                    slot.0 += 1;
                    if game.win {
                        slot.1 += 1;
                    }
                }
            }
            let mut eligible: Vec<(String, u64, u64)> = matchups
                .into_iter()
                .filter(|(_, (games, _))| *games >= MIN_PERSONAL_MATCHUP_GAMES)
                .map(|(name, (games, wins))| (name, games, wins))
                .collect();
            // Mejor: más winrate; a igualdad, más partidas. Peor: al revés.
            eligible.sort_by(|a, b| {
                let rate = |m: &(String, u64, u64)| m.2 as f64 / m.1.max(1) as f64;
                rate(b)
                    .partial_cmp(&rate(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            entry.best_matchup = eligible.first().cloned();
            entry.worst_matchup = eligible.last().cloned();
            if entry.best_matchup == entry.worst_matchup {
                // Un solo matchup elegible: se enseña una vez, como mejor
                // si ganas más de la mitad y como peor si no.
                if let Some(only) = entry.best_matchup.clone() {
                    if only.2 * 2 >= only.1 {
                        entry.worst_matchup = None;
                    } else {
                        entry.best_matchup = None;
                    }
                }
            }
            entry
        })
        .collect();
    entries.sort_by(|a, b| {
        b.games.cmp(&a.games).then_with(|| {
            b.win_rate()
                .unwrap_or(0.0)
                .partial_cmp(&a.win_rate().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    entries
}

/// Aviso del guardarraíl que toca mostrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailAlert {
    LossStreak { threshold: u32, streak: u32 },
    GamesToday { threshold: u32, games: u32 },
}

impl GuardrailAlert {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::LossStreak { .. } => "loss_streak",
            Self::GamesToday { .. } => "games_today",
        }
    }

    pub fn threshold(&self) -> u32 {
        match self {
            Self::LossStreak { threshold, .. } | Self::GamesToday { threshold, .. } => *threshold,
        }
    }

    pub fn message_es(&self) -> String {
        match self {
            Self::LossStreak { streak, .. } => format!(
                "Guardarraíl: llevas {streak} derrotas seguidas. Quizá sea momento de una pausa; tú decides."
            ),
            Self::GamesToday { games, .. } => format!(
                "Guardarraíl: llevas {games} partidas ranked hoy. Quizá sea momento de una pausa; tú decides."
            ),
        }
    }
}

/// Evalúa el guardarraíl. Umbral 0 = apagado. La racha de derrotas solo
/// avisa si tu partida más reciente es de hoy (no al abrir la app con la
/// racha de ayer). Que el aviso salga una vez por umbral y día lo
/// garantiza la app consultando el almacén antes de mostrarlo.
pub fn evaluate_guardrails(
    stats: &DayStats,
    loss_streak_threshold: u32,
    games_today_threshold: u32,
) -> Vec<GuardrailAlert> {
    let mut alerts = Vec::new();
    if loss_streak_threshold > 0
        && stats.streak <= -(loss_streak_threshold as i32)
        && !stats.games_today.is_empty()
        && !stats.games_today[0].win
    {
        alerts.push(GuardrailAlert::LossStreak {
            threshold: loss_streak_threshold,
            streak: stats.streak.unsigned_abs(),
        });
    }
    if games_today_threshold > 0 && stats.games() >= games_today_threshold as u64 {
        alerts.push(GuardrailAlert::GamesToday {
            threshold: games_today_threshold,
            games: stats.games() as u32,
        });
    }
    alerts
}

/// Puntos de la gráfica de LP: (timestamp, valor, etiqueta de rango).
/// Filtra por modo y ventana, ordena y colapsa valores consecutivos
/// iguales quedándose con el primero y el último de cada tramo.
pub fn lp_series(
    snapshots: &[LeagueSnapshot],
    mode: RankedMode,
    since_unix: i64,
) -> Vec<(i64, i64, String)> {
    let mut points: Vec<(i64, i64, String)> = snapshots
        .iter()
        .filter(|s| s.mode == mode && s.taken_at_unix >= since_unix)
        .filter_map(|s| {
            s.value()
                .map(|value| (s.taken_at_unix, value, s.label_es()))
        })
        .collect();
    points.sort_by_key(|p| p.0);
    let mut collapsed: Vec<(i64, i64, String)> = Vec::new();
    for point in points {
        let same_as_last = collapsed.last().map(|last| last.1) == Some(point.1);
        let same_as_previous = collapsed.len() >= 2 && collapsed[collapsed.len() - 2].1 == point.1;
        if same_as_last && same_as_previous {
            // Tercer punto seguido con el mismo valor: el tramo plano se
            // queda con su primer y último punto.
            if let Some(last) = collapsed.last_mut() {
                *last = point;
            }
        } else {
            collapsed.push(point);
        }
    }
    collapsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        mode: RankedMode,
        tier: &str,
        rank: &str,
        lp: i64,
        taken_at_unix: i64,
    ) -> LeagueSnapshot {
        LeagueSnapshot {
            mode,
            tier: tier.into(),
            rank: rank.into(),
            league_points: lp,
            wins: 0,
            losses: 0,
            taken_at_unix,
        }
    }

    fn game(id: &str, win: bool, ended_at_unix: i64) -> PersonalMatch {
        PersonalMatch {
            match_id: id.into(),
            mode: RankedMode::SoloDuo,
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
            win,
            kills: 5,
            deaths: 4,
            assists: 7,
            cs: 180,
            damage_to_champions: 18000,
            duration_secs: 1800,
            ended_at_unix,
            enemy_champion_id: Some(64),
            enemy_champion_name: Some("Lee Sin".into()),
            patch: Some("16.24".into()),
        }
    }

    #[test]
    fn rank_value_orders_divisions_tiers_and_apex() {
        // Divisiones dentro del tier.
        assert!(rank_value("GOLD", "IV", 90) < rank_value("GOLD", "III", 0));
        assert!(rank_value("GOLD", "I", 99) < rank_value("PLATINUM", "IV", 0));
        // Promoción: Oro I 90 -> Platino IV 10 es +20.
        assert_eq!(
            rank_value("PLATINUM", "IV", 10).unwrap() - rank_value("GOLD", "I", 90).unwrap(),
            20
        );
        // Descenso de tier.
        assert!(rank_value("SILVER", "I", 50) < rank_value("GOLD", "IV", 0));
        // Apex continuo por LP, sin saltos entre Master/GM/Challenger.
        assert_eq!(
            rank_value("MASTER", "I", 250),
            rank_value("GRANDMASTER", "I", 250)
        );
        assert!(rank_value("DIAMOND", "I", 99) < rank_value("MASTER", "I", 0));
        // Diamante I con 100 LP es justo la puerta de Master.
        assert_eq!(
            rank_value("DIAMOND", "I", 100),
            rank_value("MASTER", "I", 0)
        );
        assert!(rank_value("CHALLENGER", "I", 900) > rank_value("MASTER", "I", 300));
        // Sin rango o división rara: None.
        assert_eq!(rank_value("", "", 0), None);
        assert_eq!(rank_value("GOLD", "V", 0), None);
        assert_eq!(rank_value("UNRANKED", "", 0), None);
    }

    #[test]
    fn net_lp_with_yesterday_reference() {
        let day_start = 1_000_000;
        let snapshots = vec![
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 40, day_start - 3600),
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 62, day_start + 3600),
            snapshot(RankedMode::Flex, "SILVER", "I", 10, day_start + 3600),
        ];
        let net = net_lp_today(&snapshots, RankedMode::SoloDuo, day_start);
        assert_eq!(net.delta, Some(22));
        assert_eq!(net.reference, NetLpReference::BeforeToday);
        // Flex solo tiene una instantánea hoy: sin referencia, sin número.
        let flex = net_lp_today(&snapshots, RankedMode::Flex, day_start);
        assert_eq!(flex.delta, None);
        assert_eq!(flex.reference, NetLpReference::None);
    }

    #[test]
    fn net_lp_first_today_and_no_reference_cases() {
        let day_start = 1_000_000;
        // Dos instantáneas hoy y ninguna de antes: desde que abriste la app.
        let snapshots = vec![
            snapshot(RankedMode::SoloDuo, "GOLD", "I", 90, day_start + 100),
            snapshot(RankedMode::SoloDuo, "PLATINUM", "IV", 15, day_start + 7200),
        ];
        let net = net_lp_today(&snapshots, RankedMode::SoloDuo, day_start);
        assert_eq!(net.delta, Some(25));
        assert_eq!(net.reference, NetLpReference::FirstToday);

        // Solo instantáneas viejas: el LP actual es desconocido.
        let old = vec![snapshot(
            RankedMode::SoloDuo,
            "GOLD",
            "II",
            40,
            day_start - 100,
        )];
        assert_eq!(
            net_lp_today(&old, RankedMode::SoloDuo, day_start).delta,
            None
        );
        assert_eq!(
            net_lp_today(&[], RankedMode::SoloDuo, day_start).delta,
            None
        );
    }

    #[test]
    fn day_stats_wins_losses_and_streak() {
        let day_start = 1_000_000;
        let day_end = day_start + 86_400;
        let matches = vec![
            game("ayer-1", true, day_start - 7200),
            game("hoy-1", false, day_start + 3600),
            game("hoy-2", false, day_start + 7200),
            game("hoy-3", false, day_start + 10_800),
            game("sin-fecha", true, 0),
        ];
        let stats = day_stats(&matches, day_start, day_end);
        assert_eq!(stats.wins, 0);
        assert_eq!(stats.losses, 3);
        assert_eq!(stats.streak, -3);
        assert_eq!(stats.games_today[0].match_id, "hoy-3");

        // Racha que viene de ayer y sigue hoy.
        let matches = vec![
            game("ayer-1", true, day_start - 7200),
            game("ayer-2", true, day_start - 3600),
            game("hoy-1", true, day_start + 3600),
        ];
        let stats = day_stats(&matches, day_start, day_end);
        assert_eq!(stats.streak, 3);
        assert_eq!(stats.wins, 1);
    }

    #[test]
    fn pool_panel_aggregates_and_matchup_threshold() {
        let mut matches = Vec::new();
        // Warwick jungla: 4 contra Lee Sin (3V), 2 contra Vi (0V).
        for i in 0..4 {
            matches.push(game(&format!("ww-{i}"), i < 3, 1000 + i));
        }
        for i in 0..2 {
            let mut g = game(&format!("ww-vi-{i}"), false, 2000 + i);
            g.enemy_champion_id = Some(254);
            g.enemy_champion_name = Some("Vi".into());
            matches.push(g);
        }
        // Ahri central: 1 partida. Y una de Warwick en Flex que no cuenta.
        let mut ahri = game("ahri-1", true, 3000);
        ahri.champion_id = 103;
        ahri.champion_name = "Ahri".into();
        ahri.role = Role::Mid;
        matches.push(ahri);
        let mut flex = game("ww-flex", true, 4000);
        flex.mode = RankedMode::Flex;
        matches.push(flex);

        let pool = vec![
            (19, "Warwick".to_string(), Role::Jungle),
            (103, "Ahri".to_string(), Role::Mid),
        ];
        let panel = pool_panel(&matches, &pool, RankedMode::SoloDuo);
        assert_eq!(panel[0].champion_name, "Warwick");
        assert_eq!(panel[0].games, 6);
        assert_eq!(panel[0].wins, 3);
        assert!((panel[0].win_rate().unwrap() - 0.5).abs() < 0.001);
        assert!(panel[0].kda().unwrap() > 0.0);
        assert!(panel[0].cs_per_min().unwrap() > 0.0);
        assert!(panel[0].damage_per_min().unwrap() > 0.0);
        // Lee Sin llega al umbral n≥3; Vi (n=2) no aparece.
        assert_eq!(panel[0].best_matchup, Some(("Lee Sin".to_string(), 4, 3)));
        assert_eq!(panel[0].worst_matchup, None);
        assert_eq!(panel[1].games, 1);
        assert_eq!(panel[1].best_matchup, None);
    }

    #[test]
    fn guardrails_thresholds_and_disabled() {
        let day_start = 1_000_000;
        let matches = vec![
            game("1", false, day_start + 100),
            game("2", false, day_start + 200),
            game("3", false, day_start + 300),
            game("4", true, day_start + 400),
            game("5", false, day_start + 500),
            game("6", false, day_start + 600),
            game("7", false, day_start + 700),
        ];
        let stats = day_stats(&matches, day_start, day_start + 86_400);
        assert_eq!(stats.streak, -3);
        // Apagado con 0.
        assert!(evaluate_guardrails(&stats, 0, 0).is_empty());
        // Ambos umbrales alcanzados.
        let alerts = evaluate_guardrails(&stats, 3, 7);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].kind(), "loss_streak");
        assert_eq!(alerts[1].kind(), "games_today");
        // Umbral por encima: nada.
        assert!(evaluate_guardrails(&stats, 4, 8).is_empty());

        // Racha de ayer sin partidas hoy: no avisa al abrir la app.
        let yesterday = vec![
            game("a", false, day_start - 300),
            game("b", false, day_start - 200),
            game("c", false, day_start - 100),
        ];
        let stats = day_stats(&yesterday, day_start, day_start + 86_400);
        assert_eq!(stats.streak, -3);
        assert!(evaluate_guardrails(&stats, 3, 0).is_empty());
    }

    #[test]
    fn lp_series_filters_collapses_and_labels() {
        let since = 1_000_000;
        let snapshots = vec![
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 40, since - 100),
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 40, since + 100),
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 40, since + 200),
            snapshot(RankedMode::SoloDuo, "GOLD", "II", 40, since + 300),
            snapshot(RankedMode::SoloDuo, "GOLD", "I", 5, since + 400),
            snapshot(RankedMode::Flex, "SILVER", "I", 5, since + 400),
        ];
        let series = lp_series(&snapshots, RankedMode::SoloDuo, since);
        // Tramo plano colapsado a primer/último punto + el cambio.
        assert_eq!(series.len(), 3);
        assert_eq!(series[0].0, since + 100);
        assert_eq!(series[1].0, since + 300);
        assert!(series[2].2.contains("Oro I"));
    }
}
