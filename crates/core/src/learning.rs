//! Plan de aprendizaje semanal honesto (v0.15).
//!
//! Solo tus datos: partidas personales cacheadas, tu pool e
//! instantáneas de LP. Cada línea cita su cifra y su muestra; si no
//! hay datos suficientes se dice qué falta en vez de rellenar con
//! consejos genéricos. Lógica pura: la app pasa el «ahora» y los datos
//! ya cargados, sin red ni UI.

use crate::model::{RankedMode, Role};
use crate::session::{pool_panel, LeagueSnapshot, PersonalMatch, PoolPanelEntry};
use crate::settings::PoolEntry;
use std::collections::HashMap;

/// Ventana principal del plan: últimos 30 días.
pub const PLAN_WINDOW_DAYS: i64 = 30;
/// Mínimo de partidas con un campeón de la pool para decir que rinde
/// mejor o peor que otro.
pub const MIN_CHAMPION_GAMES: u64 = 5;
/// Mínimo de partidas contra un rival para señalarlo como matchup que
/// te cuesta (muestra pequeña, etiquetada como tal).
pub const MIN_MATCHUP_GAMES: u64 = 3;
/// Mínimo por semana para comparar tendencias entre semanas.
pub const MIN_TREND_GAMES: usize = 5;

const DAY: i64 = 86_400;

/// Plan semanal listo para pintar: líneas de hechos con cifra y una
/// única recomendación accionable derivada de esos números.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LearningPlan {
    /// Hechos con cifra y muestra (mejor/peor campeón, matchup,
    /// tendencia, LP). Puede ir vacío si no hay datos.
    pub lines: Vec<String>,
    /// La recomendación de la semana, o qué falta para poder darla.
    pub recommendation: String,
    /// Partidas ranked tuyas en la ventana del plan.
    pub games_in_window: usize,
    /// ¿Hay datos suficientes para una recomendación de verdad?
    pub has_enough_data: bool,
}

fn pct(rate: f64) -> String {
    format!("{:.0}%", rate * 100.0)
}

struct WeekMetrics {
    games: usize,
    cs_per_min: f64,
    deaths_per_game: f64,
    damage_per_min: f64,
}

fn week_metrics(matches: &[&PersonalMatch]) -> WeekMetrics {
    let minutes: f64 = matches
        .iter()
        .map(|m| m.duration_secs.max(0) as f64 / 60.0)
        .sum();
    let games = matches.len();
    WeekMetrics {
        games,
        cs_per_min: if minutes > 0.0 {
            matches.iter().map(|m| m.cs).sum::<i64>() as f64 / minutes
        } else {
            0.0
        },
        deaths_per_game: if games > 0 {
            matches.iter().map(|m| m.deaths).sum::<i64>() as f64 / games as f64
        } else {
            0.0
        },
        damage_per_min: if minutes > 0.0 {
            matches.iter().map(|m| m.damage_to_champions).sum::<i64>() as f64 / minutes
        } else {
            0.0
        },
    }
}

/// Construye el plan desde tus partidas, tu pool y tus instantáneas
/// de LP. `mode` es el modo que estás mirando en Progreso;
/// `collector_sample` es la muestra total del colector para tu pool
/// en el parche actual (para decir si falta colector o partidas).
pub fn learning_plan(
    matches: &[PersonalMatch],
    pool: &[PoolEntry],
    snapshots: &[LeagueSnapshot],
    mode: RankedMode,
    collector_sample: u64,
    now_unix: i64,
) -> LearningPlan {
    let window_start = now_unix - PLAN_WINDOW_DAYS * DAY;
    let recent: Vec<&PersonalMatch> = matches
        .iter()
        .filter(|m| m.mode == mode && m.ended_at_unix >= window_start && m.ended_at_unix > 0)
        .collect();
    let games_in_window = recent.len();

    if pool.is_empty() {
        return LearningPlan {
            lines: Vec::new(),
            recommendation: "Define tu pool en Ajustes: sin pool no hay plan que valga \
                             (el plan compara tus campeones entre sí)."
                .to_string(),
            games_in_window,
            has_enough_data: false,
        };
    }

    let pool_tuples: Vec<(i64, String, Role)> = pool
        .iter()
        .map(|e| (e.champion_id, e.champion_name.clone(), e.role))
        .collect();
    let recent_owned: Vec<PersonalMatch> = recent.iter().map(|m| (*m).clone()).collect();
    let panel = pool_panel(&recent_owned, &pool_tuples, mode);
    let eligible: Vec<&PoolPanelEntry> = panel
        .iter()
        .filter(|e| e.games >= MIN_CHAMPION_GAMES)
        .collect();

    let mut lines = Vec::new();
    let mut best: Option<&PoolPanelEntry> = None;
    let mut worst: Option<&PoolPanelEntry> = None;
    if !eligible.is_empty() {
        let mut by_rate = eligible.clone();
        by_rate.sort_by(|a, b| {
            b.win_rate()
                .unwrap_or(0.0)
                .partial_cmp(&a.win_rate().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.games.cmp(&a.games))
        });
        best = by_rate.first().copied();
        worst = by_rate.last().copied();
        if let Some(best) = best {
            lines.push(format!(
                "Tu mejor campeón ({} días): {} {} · {} de {} victorias ({}).",
                PLAN_WINDOW_DAYS,
                best.champion_name,
                best.role.label_es(),
                best.wins,
                best.games,
                pct(best.win_rate().unwrap_or(0.0))
            ));
        }
        if let Some(worst) = worst {
            if eligible.len() > 1 {
                lines.push(format!(
                    "El que más te cuesta: {} {} · {} de {} victorias ({}).",
                    worst.champion_name,
                    worst.role.label_es(),
                    worst.wins,
                    worst.games,
                    pct(worst.win_rate().unwrap_or(0.0))
                ));
            }
        }
    }

    // Matchup que te cuesta: rival de línea con peor winrate entre
    // tus campeones de pool, con muestra mínima.
    let pool_ids: Vec<i64> = pool.iter().map(|e| e.champion_id).collect();
    let mut matchups: HashMap<(i64, String, String), (u64, u64)> = HashMap::new();
    for game in &recent {
        if !pool_ids.contains(&game.champion_id) {
            continue;
        }
        if let Some(enemy) = &game.enemy_champion_name {
            let slot = matchups
                .entry((game.champion_id, game.champion_name.clone(), enemy.clone()))
                .or_default();
            slot.0 += 1;
            if game.win {
                slot.1 += 1;
            }
        }
    }
    let costly = matchups
        .iter()
        .filter(|(_, (games, _))| *games >= MIN_MATCHUP_GAMES)
        .min_by(|a, b| {
            let rate = |m: &(u64, u64)| m.1 as f64 / m.0.max(1) as f64;
            rate(a.1)
                .partial_cmp(&rate(b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1 .0.cmp(&a.1 .0))
        });
    let mut costly_line: Option<(String, String, u64, u64)> = None;
    if let Some(((_, champion, enemy), (games, wins))) = costly {
        // Solo merece línea si de verdad pierdes ese cruce.
        if (*wins as f64) < (*games as f64) / 2.0 {
            lines.push(format!(
                "Matchup que te cuesta: {} contra {} · {} de {} victorias ({}; muestra pequeña).",
                champion,
                enemy,
                wins,
                games,
                pct(*wins as f64 / *games as f64)
            ));
            costly_line = Some((champion.clone(), enemy.clone(), *games, *wins));
        }
    }

    // Tendencia: esta semana contra la anterior.
    let this_week: Vec<&PersonalMatch> = recent
        .iter()
        .filter(|m| m.ended_at_unix >= now_unix - 7 * DAY)
        .copied()
        .collect();
    let last_week: Vec<&PersonalMatch> = recent
        .iter()
        .filter(|m| m.ended_at_unix >= now_unix - 14 * DAY && m.ended_at_unix < now_unix - 7 * DAY)
        .copied()
        .collect();
    let mut trend: Option<(&'static str, f64, f64, bool)> = None; // (qué, antes, ahora, mejora)
    if this_week.len() >= MIN_TREND_GAMES && last_week.len() >= MIN_TREND_GAMES {
        let now_m = week_metrics(&this_week);
        let before_m = week_metrics(&last_week);
        // La tendencia con mayor cambio relativo entre CS/min,
        // muertes/partida y daño/min.
        let candidates: [(&'static str, f64, f64, bool); 3] = [
            (
                "CS/min",
                before_m.cs_per_min,
                now_m.cs_per_min,
                now_m.cs_per_min > before_m.cs_per_min,
            ),
            (
                "muertes por partida",
                before_m.deaths_per_game,
                now_m.deaths_per_game,
                now_m.deaths_per_game < before_m.deaths_per_game,
            ),
            (
                "daño/min",
                before_m.damage_per_min,
                now_m.damage_per_min,
                now_m.damage_per_min > before_m.damage_per_min,
            ),
        ];
        trend = candidates
            .into_iter()
            .filter(|(_, before, _, _)| *before > 0.0)
            .max_by(|a, b| {
                let change = |c: &(&str, f64, f64, bool)| ((c.2 - c.1) / c.1).abs();
                change(a)
                    .partial_cmp(&change(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .filter(|(_, before, now, _)| ((now - before) / before).abs() >= 0.05);
        if let Some((what, before, now, improves)) = trend {
            let format_value = |v: f64| {
                if what == "daño/min" {
                    format!("{v:.0}")
                } else {
                    format!("{v:.1}")
                }
            };
            lines.push(format!(
                "Tendencia ({} partidas esta semana, {} la anterior): {} {} → {} ({}).",
                now_m.games,
                before_m.games,
                what,
                format_value(before),
                format_value(now),
                if improves { "mejor" } else { "peor" }
            ));
        }
    }

    // LP de la última semana desde instantáneas, si hay referencia.
    let mut mine: Vec<&LeagueSnapshot> = snapshots.iter().filter(|s| s.mode == mode).collect();
    mine.sort_by_key(|s| s.taken_at_unix);
    if let (Some(latest), Some(reference)) = (
        mine.last(),
        mine.iter()
            .rev()
            .find(|s| s.taken_at_unix <= now_unix - 7 * DAY),
    ) {
        if let (Some(latest_value), Some(reference_value)) = (latest.value(), reference.value()) {
            if latest.taken_at_unix > reference.taken_at_unix {
                lines.push(format!(
                    "LP en 7 días ({}): {:+} · ahora {}.",
                    mode.label_es(),
                    latest_value - reference_value,
                    latest.label_es()
                ));
            }
        }
    }

    // Una recomendación accionable, derivada de los números de arriba
    // y en este orden de evidencia.
    let pool_games: u64 = panel.iter().map(|e| e.games).sum();
    let (recommendation, has_enough_data) = if let (Some(best), Some(worst)) = (best, worst) {
        let best_rate = best.win_rate().unwrap_or(0.0);
        let worst_rate = worst.win_rate().unwrap_or(0.0);
        if eligible.len() > 1 && worst_rate < 0.45 && best_rate >= 0.55 {
            (
                format!(
                    "Esta semana: prioriza {} ({} en {} partidas) y deja {} ({}) para cuando el draft lo pida; \
                     la diferencia entre ambos es de {:.0} puntos con tus datos.",
                    best.champion_name,
                    pct(best_rate),
                    best.games,
                    worst.champion_name,
                    pct(worst_rate),
                    (best_rate - worst_rate) * 100.0
                ),
                true,
            )
        } else if let Some((champion, enemy, games, wins)) = &costly_line {
            (
                format!(
                    "Esta semana: si ves {enemy} enfrente jugando {champion}, considera banearlo o cambiar de campeón de pool; \
                     llevas {wins} de {games} en ese cruce.",
                ),
                true,
            )
        } else if let Some((what, before, now, improves)) = trend {
            if improves {
                (
                    format!(
                        "Esta semana: mantén lo que estás haciendo con {what} ({before:.1} → {now:.1}); \
                         es tu tendencia que más se mueve y va a mejor.",
                    ),
                    true,
                )
            } else {
                (
                    format!(
                        "Esta semana: vigila {what} ({before:.1} → {now:.1} entre semanas); \
                         es lo que más ha empeorado en tus números.",
                    ),
                    true,
                )
            }
        } else {
            (
                format!(
                    "Sin señal clara esta semana: tu pool está pareja ({} entre {} y {} con n≥{} por campeón). \
                     Sigue jugando tu pool y el plan se afina solo.",
                    pct(best_rate),
                    best.champion_name,
                    worst.champion_name,
                    MIN_CHAMPION_GAMES
                ),
                true,
            )
        }
    } else if let Some((champion, enemy, games, wins)) = &costly_line {
        (
            format!(
                "Esta semana: si ves {enemy} enfrente jugando {champion}, considera banearlo o cambiar de campeón de pool; \
                 llevas {wins} de {games} en ese cruce.",
            ),
            true,
        )
    } else {
        // Sin muestra suficiente: decir qué falta, con cifras.
        let missing = if pool_games == 0 {
            format!(
                "No tienes partidas ranked con tu pool en {} en los últimos {} días ({} partidas en total en ese modo). \
                 Juega con tu pool o revisa que la pool de Ajustes sea la que juegas.",
                mode.label_es(),
                PLAN_WINDOW_DAYS,
                games_in_window
            )
        } else {
            format!(
                "Aún no hay muestra para comparar tu pool: {} partidas con ella en {} días y ningún campeón llega a {} partidas. \
                 Juega unas partidas más con tus campeones principales{}.",
                pool_games,
                PLAN_WINDOW_DAYS,
                MIN_CHAMPION_GAMES,
                if collector_sample < 50 {
                    format!(
                        "; tu colector lleva n={collector_sample} en este parche, actívalo en Ajustes para engordar la muestra local"
                    )
                } else {
                    String::new()
                }
            )
        };
        (missing, false)
    };

    LearningPlan {
        lines,
        recommendation,
        games_in_window,
        has_enough_data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn game(
        id: usize,
        champion_id: i64,
        champion_name: &str,
        role: Role,
        win: bool,
        enemy: &str,
        days_ago: i64,
    ) -> PersonalMatch {
        PersonalMatch {
            match_id: format!("m{id}"),
            mode: RankedMode::SoloDuo,
            champion_id,
            champion_name: champion_name.into(),
            role,
            win,
            kills: 5,
            deaths: 4,
            assists: 7,
            cs: 180,
            damage_to_champions: 18_000,
            duration_secs: 1800,
            ended_at_unix: NOW - days_ago * DAY,
            enemy_champion_id: None,
            enemy_champion_name: Some(enemy.into()),
            patch: Some("16.24".into()),
        }
    }

    fn pool() -> Vec<PoolEntry> {
        vec![
            PoolEntry {
                champion_id: 19,
                champion_name: "Warwick".into(),
                role: Role::Jungle,
            },
            PoolEntry {
                champion_id: 254,
                champion_name: "Vi".into(),
                role: Role::Jungle,
            },
        ]
    }

    #[test]
    fn plan_names_best_worst_matchup_and_recommends() {
        let mut matches = Vec::new();
        // Warwick: 8 partidas, 5 victorias; contra Lee Sin 1 de 4.
        for i in 0..8 {
            let enemy = if i < 4 { "Lee Sin" } else { "Amumu" };
            let win = if i < 4 { i == 0 } else { true };
            matches.push(game(i, 19, "Warwick", Role::Jungle, win, enemy, 2));
        }
        // Vi: 6 partidas, 2 victorias.
        for i in 0..6 {
            matches.push(game(100 + i, 254, "Vi", Role::Jungle, i < 2, "Sejuani", 3));
        }
        let plan = learning_plan(&matches, &pool(), &[], RankedMode::SoloDuo, 600, NOW);
        assert!(plan.has_enough_data);
        assert_eq!(plan.games_in_window, 14);
        assert!(plan
            .lines
            .iter()
            .any(|l| l.contains("Warwick") && l.contains("5 de 8")));
        assert!(plan
            .lines
            .iter()
            .any(|l| l.contains("Vi") && l.contains("2 de 6")));
        assert!(plan
            .lines
            .iter()
            .any(|l| l.contains("Lee Sin") && l.contains("1 de 4")));
        // La recomendación prioriza Warwick sobre Vi con la cifra.
        assert!(plan.recommendation.contains("prioriza Warwick"));
        assert!(plan.recommendation.contains("62%"));
    }

    #[test]
    fn plan_without_sample_says_what_is_missing() {
        // Dos partidas sueltas: ningún campeón llega a 5.
        let matches = vec![
            game(1, 19, "Warwick", Role::Jungle, true, "Lee Sin", 1),
            game(2, 254, "Vi", Role::Jungle, false, "Sejuani", 2),
        ];
        let plan = learning_plan(&matches, &pool(), &[], RankedMode::SoloDuo, 12, NOW);
        assert!(!plan.has_enough_data);
        assert!(plan.recommendation.contains("2 partidas"));
        assert!(plan.recommendation.contains("n=12"));
        assert!(plan.recommendation.contains("colector"));

        // Sin pool: lo dice sin inventar.
        let plan = learning_plan(&matches, &[], &[], RankedMode::SoloDuo, 0, NOW);
        assert!(!plan.has_enough_data);
        assert!(plan.recommendation.contains("Define tu pool"));

        // Sin partidas con la pool en la ventana.
        let old = vec![game(1, 19, "Warwick", Role::Jungle, true, "Lee Sin", 60)];
        let plan = learning_plan(&old, &pool(), &[], RankedMode::SoloDuo, 600, NOW);
        assert!(!plan.has_enough_data);
        assert_eq!(plan.games_in_window, 0);
        assert!(plan.recommendation.contains("No tienes partidas"));
    }

    #[test]
    fn plan_trend_and_lp_lines_cite_figures() {
        let mut matches = Vec::new();
        // Semana anterior: CS bajo. Esta semana: CS alto. 5 y 5.
        for i in 0..5 {
            let mut g = game(i, 19, "Warwick", Role::Jungle, i % 2 == 0, "Amumu", 10);
            g.cs = 120;
            matches.push(g);
        }
        for i in 0..5 {
            let mut g = game(100 + i, 19, "Warwick", Role::Jungle, i % 2 == 0, "Amumu", 2);
            g.cs = 210;
            matches.push(g);
        }
        let snapshots = vec![
            LeagueSnapshot {
                mode: RankedMode::SoloDuo,
                tier: "GOLD".into(),
                rank: "II".into(),
                league_points: 40,
                wins: 10,
                losses: 10,
                taken_at_unix: NOW - 8 * DAY,
            },
            LeagueSnapshot {
                mode: RankedMode::SoloDuo,
                tier: "GOLD".into(),
                rank: "II".into(),
                league_points: 75,
                wins: 14,
                losses: 11,
                taken_at_unix: NOW - DAY,
            },
        ];
        let plan = learning_plan(&matches, &pool(), &snapshots, RankedMode::SoloDuo, 600, NOW);
        assert!(plan
            .lines
            .iter()
            .any(|l| l.contains("CS/min") && l.contains("mejor")));
        assert!(plan
            .lines
            .iter()
            .any(|l| l.contains("+35") && l.contains("LP en 7 días")));
    }
}
