//! Matchup en detalle (v0.14): tu campeón contra el rival de línea.
//!
//! Lógica pura sobre tres evidencias etiquetadas, sin mezclarlas:
//! el agregado local del colector para ese cruce concreto, el
//! counter de OP.GG si el rival aparece en su lista, y tu historial
//! personal contra ese campeón. Lo que no tiene muestra suficiente
//! no se muestra como cifra: se dice que falta muestra.

use crate::model::CounterEntry;
use crate::store::{CountedOption, MatchupAggregate, RunePage};

/// Muestra local mínima para que el winrate del cruce mande sobre
/// OP.GG (el mismo umbral que los counters locales del draft).
pub const LOCAL_MATCHUP_MIN_SAMPLE: u64 = 30;
/// Muestra mínima de observaciones con timeline para enseñar las
/// diferencias medias al 15.
pub const LANE_DIFF_MIN_SAMPLE: u64 = 10;
/// Muestra mínima de una página de runas o primer objeto dentro del
/// cruce para recomendarlo: por debajo es anécdota.
pub const MATCHUP_OPTION_MIN_SAMPLE: u64 = 20;

/// Detalle listo para pintar: titular corto y líneas de detalle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchupDetail {
    /// «44% WR · n=1.204 · OP.GG» o «Sin datos de este cruce todavía».
    pub headline: String,
    pub lines: Vec<String>,
    /// Hay alguna evidencia que enseñar (si no, la tarjeta ni sale
    /// o sale solo con el titular honesto).
    pub has_evidence: bool,
}

fn signed(value: f64, unit: &str) -> String {
    format!("{value:+.0} {unit}")
}

/// Mejor opción por winrate ajustado (shrinkage prior 50) entre las
/// que llegan a la muestra mínima. Empate: más partidas.
fn best_option<T>(options: &[CountedOption<T>]) -> Option<&CountedOption<T>> {
    options
        .iter()
        .filter(|option| option.games >= MATCHUP_OPTION_MIN_SAMPLE)
        .max_by(|a, b| {
            a.adjusted_win_rate()
                .partial_cmp(&b.adjusted_win_rate())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.games.cmp(&b.games))
        })
}

/// Construye el detalle del cruce. `local` es el agregado del
/// colector para este rival (puede venir vacío), `opgg` el counter
/// de OP.GG si el rival está en su lista, `personal` tu historial
/// (partidas, victorias) con este campeón contra ese rival.
/// `rune_name_of`/`item_name_of` resuelven nombres (Data Dragon).
pub fn matchup_detail(
    enemy_name: &str,
    local: &MatchupAggregate,
    opgg: Option<&CounterEntry>,
    personal: Option<(u64, u64)>,
    rune_name_of: impl Fn(i64) -> String,
    item_name_of: impl Fn(i64) -> String,
) -> MatchupDetail {
    let mut lines = Vec::new();
    let mut has_evidence = false;

    // Titular: manda el dato local con muestra; si no, OP.GG; si
    // tampoco, se dice. La muestra local pequeña se menciona como
    // nota, no como cifra principal.
    let headline = if local.games >= LOCAL_MATCHUP_MIN_SAMPLE {
        has_evidence = true;
        format!(
            "{:.0}% WR contra {} · n={} · local",
            local.win_rate().unwrap_or(0.0) * 100.0,
            enemy_name,
            local.games
        )
    } else if let Some(counter) = opgg {
        has_evidence = true;
        format!(
            "{:.0}% WR contra {} · n={} · OP.GG",
            counter.win_rate * 100.0,
            enemy_name,
            counter.play
        )
    } else if local.games > 0 {
        format!(
            "Muestra local pequeña contra {}: n={} (hacen falta {})",
            enemy_name, local.games, LOCAL_MATCHUP_MIN_SAMPLE
        )
    } else {
        format!("Sin datos de este cruce contra {enemy_name} todavía")
    };
    if local.games > 0 && local.games < LOCAL_MATCHUP_MIN_SAMPLE && opgg.is_some() {
        lines.push(format!(
            "Tu colector aún tiene n={} en este cruce: manda OP.GG",
            local.games
        ));
    }

    // Diferencias medias al 15 desde timelines del colector.
    if local.lane_games >= LANE_DIFF_MIN_SAMPLE {
        if let (Some(gold), Some(cs), Some(xp)) = (
            local.avg_gold_diff_15,
            local.avg_cs_diff_15,
            local.avg_xp_diff_15,
        ) {
            has_evidence = true;
            lines.push(format!(
                "Al 15 contra {}: {} · {} · {} (media local, n={})",
                enemy_name,
                signed(gold, "oro"),
                signed(cs, "CS"),
                signed(xp, "XP"),
                local.lane_games
            ));
        }
    }

    // Página de runas que mejor rinde en este cruce.
    if let Some(page) = best_option(&local.rune_pages) {
        has_evidence = true;
        lines.push(format!(
            "Runas en este cruce: {} · {:.0}% WR en n={} (local)",
            rune_page_label(&page.value, &rune_name_of),
            page.win_rate() * 100.0,
            page.games
        ));
    }

    // Primer objeto completo que mejor rinde en este cruce.
    if let Some(item) = best_option(&local.first_items) {
        has_evidence = true;
        lines.push(format!(
            "Primer objeto en este cruce: {} · {:.0}% WR en n={} (local)",
            item_name_of(item.value),
            item.win_rate() * 100.0,
            item.games
        ));
    }

    // Tu historial personal contra ese campeón.
    if let Some((games, wins)) = personal {
        if games > 0 {
            has_evidence = true;
            lines.push(format!(
                "Tú contra {}: {}V-{}D en tus últimas partidas de la cola",
                enemy_name,
                wins,
                games - wins
            ));
        }
    }

    MatchupDetail {
        headline,
        lines,
        has_evidence,
    }
}

/// Etiqueta corta de una página: runa clave + segunda rama si se
/// conoce por su primera runa secundaria. Sin nombres, IDs.
fn rune_page_label(page: &RunePage, rune_name_of: &impl Fn(i64) -> String) -> String {
    match page.rune_ids.first() {
        Some(keystone) => rune_name_of(*keystone),
        None => "página sin clave".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(keystone: i64, games: u64, wins: u64) -> CountedOption<RunePage> {
        CountedOption {
            value: RunePage {
                primary_style_id: 8000,
                sub_style_id: 8200,
                rune_ids: vec![keystone, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            },
            games,
            wins,
        }
    }

    fn counter(win_rate: f64, play: u64) -> CounterEntry {
        CounterEntry {
            champion_id: 64,
            champion_name: "Lee Sin".into(),
            play,
            win_rate,
        }
    }

    #[test]
    fn local_sample_wins_headline_and_shows_lane_and_options() {
        let local = MatchupAggregate {
            games: 120,
            wins: 66,
            lane_games: 40,
            avg_gold_diff_15: Some(320.0),
            avg_cs_diff_15: Some(6.0),
            avg_xp_diff_15: Some(-150.0),
            rune_pages: vec![page(8008, 80, 48), page(8010, 40, 18)],
            first_items: vec![
                CountedOption {
                    value: 6631,
                    games: 70,
                    wins: 42,
                },
                CountedOption {
                    value: 3153,
                    games: 50,
                    wins: 24,
                },
            ],
        };
        let detail = matchup_detail(
            "Lee Sin",
            &local,
            Some(&counter(0.44, 5000)),
            Some((5, 3)),
            |id| format!("Runa {id}"),
            |id| format!("Objeto {id}"),
        );
        assert!(detail.has_evidence);
        assert!(detail.headline.contains("55% WR"), "{}", detail.headline);
        assert!(detail.headline.contains("local"));
        assert!(detail
            .lines
            .iter()
            .any(|line| line.contains("+320 oro") && line.contains("-150 XP")));
        assert!(detail
            .lines
            .iter()
            .any(|line| line.contains("Runa 8008") && line.contains("n=80")));
        assert!(detail.lines.iter().any(|line| line.contains("Objeto 6631")));
        assert!(detail.lines.iter().any(|line| line.contains("3V-2D")));
    }

    #[test]
    fn small_local_sample_defers_to_opgg_and_hides_thin_options() {
        let local = MatchupAggregate {
            games: 12,
            wins: 9,
            lane_games: 4,
            avg_gold_diff_15: Some(900.0),
            avg_cs_diff_15: Some(20.0),
            avg_xp_diff_15: Some(500.0),
            // 12 partidas: por debajo del mínimo de opción (20).
            rune_pages: vec![page(8008, 12, 10)],
            first_items: vec![CountedOption {
                value: 6631,
                games: 12,
                wins: 10,
            }],
        };
        let detail = matchup_detail(
            "Lee Sin",
            &local,
            Some(&counter(0.44, 5000)),
            None,
            |id| format!("Runa {id}"),
            |id| format!("Objeto {id}"),
        );
        assert!(detail.headline.contains("OP.GG"), "{}", detail.headline);
        assert!(detail.headline.contains("44%"));
        // Ni diferencias al 15 (n=4) ni opciones (n=12) se enseñan.
        assert!(!detail.lines.iter().any(|line| line.contains("Al 15")));
        assert!(!detail.lines.iter().any(|line| line.contains("Runas en")));
        assert!(!detail
            .lines
            .iter()
            .any(|line| line.contains("Primer objeto")));
        assert!(detail.lines.iter().any(|line| line.contains("n=12")));
    }

    #[test]
    fn no_evidence_says_so_without_inventing() {
        let detail = matchup_detail(
            "Lee Sin",
            &MatchupAggregate::default(),
            None,
            Some((0, 0)),
            |id| id.to_string(),
            |id| id.to_string(),
        );
        assert!(!detail.has_evidence);
        assert!(detail.headline.contains("Sin datos"));
        assert!(detail.lines.is_empty());
    }

    #[test]
    fn adjusted_win_rate_beats_raw_streak() {
        // 19/20 (95% crudo) no llega al mínimo; entre las que llegan,
        // manda el ajustado: 60/100 supera a 21/40.
        let local = MatchupAggregate {
            games: 200,
            wins: 100,
            rune_pages: vec![page(8008, 100, 60), page(8010, 40, 21)],
            ..Default::default()
        };
        let detail = matchup_detail(
            "Lee Sin",
            &local,
            None,
            None,
            |id| format!("Runa {id}"),
            |id| id.to_string(),
        );
        assert!(detail.lines.iter().any(|line| line.contains("Runa 8008")));
    }
}
