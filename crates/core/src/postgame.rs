//! Análisis postpartida profundo (v0.12): timeline de tu partida,
//! lectura breve por reglas y comparación con tu bracket local.
//!
//! Todo es lógica pura sobre el detalle y la timeline ya descargados:
//! sin red y sin UI. La lectura solo afirma lo que los datos muestran
//! (diferencias de oro, muertes por minuto, objetivos); nunca inventa
//! causas ni consejos genéricos de coach. El análisis calculado se
//! guarda en el SQLite local sin PUUIDs, para no repedir la timeline.

use crate::model::{RankedMode, Role};
use crate::riot::{MatchDetail, MatchTimeline};
use serde::{Deserialize, Serialize};

/// Foto tuya contra tu rival de línea en un minuto clave.
/// Diferencias con signo: positivo = vas por delante.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LaneSnapshot {
    pub minute: i64,
    pub gold_diff: i64,
    pub cs_diff: i64,
    pub xp_diff: i64,
    pub my_gold: i64,
}

/// Objetivo de equipo con su minuto (dragón, barón, torre…).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveEvent {
    pub minute: i64,
    pub label: String,
    /// True si se lo llevó tu equipo.
    pub mine: bool,
    /// Es dragón (para contar rachas en la lectura).
    pub is_dragon: bool,
}

/// Análisis completo de una partida tuya, listo para pintar y para
/// guardar en la caché local. Sin PUUIDs de nadie.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PostGameAnalysis {
    pub match_id: String,
    pub mode: RankedMode,
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    pub win: bool,
    pub duration_secs: i64,
    pub patch: Option<String>,
    /// Diferencia de oro de equipos por minuto (minuto, diferencia).
    /// Positivo = tu equipo por delante.
    pub gold_diff_series: Vec<(i64, i64)>,
    pub gold_diff_max: i64,
    pub gold_diff_min: i64,
    pub gold_diff_final: i64,
    /// Tú contra tu rival de línea al 10/15/20 y al final.
    pub lane_snapshots: Vec<LaneSnapshot>,
    pub enemy_champion_name: Option<String>,
    /// Minutos de tus asesinatos y de tus muertes.
    pub kill_minutes: Vec<i64>,
    pub death_minutes: Vec<i64>,
    pub objectives: Vec<ObjectiveEvent>,
    /// Lectura breve por reglas (3-5 líneas).
    pub reading: Vec<String>,
    // Tus métricas de la partida, para comparar con tu bracket.
    pub cs_per_min: f64,
    pub damage_per_min: f64,
    pub kda: f64,
    pub gold_at_15: Option<i64>,
}

impl PostGameAnalysis {
    pub fn lane_at(&self, minute: i64) -> Option<&LaneSnapshot> {
        self.lane_snapshots.iter().find(|s| s.minute == minute)
    }
}

/// Formatea oro con signo y separador de miles: +1.240 / −350.
pub fn format_gold(value: i64) -> String {
    let sign = if value < 0 { "−" } else { "+" };
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(ch);
    }
    format!("{sign}{grouped}")
}

fn objective_label(event: &crate::riot::TimelineEvent) -> Option<(String, bool)> {
    match event.kind.as_str() {
        "ELITE_MONSTER_KILL" => {
            let (label, is_dragon) = match event.monster_type.as_str() {
                "DRAGON" => (
                    match event.monster_sub_type.as_str() {
                        "FIRE_DRAGON" => "Dragón infernal",
                        "EARTH_DRAGON" => "Dragón de montaña",
                        "WATER_DRAGON" => "Dragón oceánico",
                        "AIR_DRAGON" => "Dragón de las nubes",
                        "HEXTECH_DRAGON" => "Dragón hextech",
                        "CHEMTECH_DRAGON" => "Dragón quimtech",
                        "ELDER_DRAGON" => "Dragón anciano",
                        _ => "Dragón",
                    },
                    true,
                ),
                "BARON_NASHOR" => ("Barón", false),
                "RIFTHERALD" => ("Heraldo", false),
                "HORDE" => ("Larvas del vacío", false),
                "ATAKHAN" => ("Atakhan", false),
                _ => return None,
            };
            Some((label.to_string(), is_dragon))
        }
        "BUILDING_KILL" => match event.building_type.as_str() {
            "TOWER_BUILDING" => Some(("Torre".to_string(), false)),
            "INHIBITOR_BUILDING" => Some(("Inhibidor".to_string(), false)),
            _ => None,
        },
        _ => None,
    }
}

/// Analiza tu partida desde su detalle y su timeline. `None` si no
/// estás en la partida o la timeline no trae frames utilizables.
pub fn analyze_postgame(
    detail: &MatchDetail,
    timeline: &MatchTimeline,
    puuid: &str,
) -> Option<PostGameAnalysis> {
    let mode = RankedMode::from_queue_id(detail.queue_id)?;
    let me = detail.participant(puuid)?;
    let my_participant_id = timeline.participant_id_of(puuid)?;
    if timeline.frames.is_empty() {
        return None;
    }
    let team_of_participant = |participant_id: i64| -> Option<i64> {
        let puuid = timeline.puuid_of(participant_id)?;
        detail.participant(puuid).map(|p| p.team_id)
    };

    // Diferencia de oro de equipos por frame.
    let mut gold_diff_series: Vec<(i64, i64)> = Vec::new();
    for frame in &timeline.frames {
        let mut diff = 0i64;
        let mut counted = 0usize;
        for participant in &frame.participants {
            match team_of_participant(participant.participant_id) {
                Some(team) if team == me.team_id => {
                    diff += participant.total_gold;
                    counted += 1;
                }
                Some(_) => {
                    diff -= participant.total_gold;
                    counted += 1;
                }
                None => {}
            }
        }
        if counted > 0 {
            gold_diff_series.push((frame.timestamp_ms / 60_000, diff));
        }
    }
    if gold_diff_series.is_empty() {
        return None;
    }
    let gold_diff_max = gold_diff_series.iter().map(|p| p.1).max().unwrap_or(0);
    let gold_diff_min = gold_diff_series.iter().map(|p| p.1).min().unwrap_or(0);
    let gold_diff_final = gold_diff_series.last().map(|p| p.1).unwrap_or(0);

    // Tú contra tu rival de línea en minutos clave y al final.
    let enemy = detail.lane_opponent(me);
    let enemy_participant_id = enemy.and_then(|p| timeline.participant_id_of(&p.puuid));
    let duration_min = (detail.game_duration_secs / 60).max(0);
    let mut lane_snapshots = Vec::new();
    let mut snapshot_minutes: Vec<i64> = [10, 15, 20]
        .into_iter()
        .filter(|minute| *minute <= duration_min)
        .collect();
    if duration_min > 0 && !snapshot_minutes.contains(&duration_min) {
        snapshot_minutes.push(duration_min);
    }
    if let Some(enemy_id) = enemy_participant_id {
        for minute in snapshot_minutes {
            let Some(frame) = timeline.frame_at_minute(minute) else {
                continue;
            };
            let (Some(mine), Some(theirs)) = (
                frame.participant(my_participant_id),
                frame.participant(enemy_id),
            ) else {
                continue;
            };
            lane_snapshots.push(LaneSnapshot {
                minute,
                gold_diff: mine.total_gold - theirs.total_gold,
                cs_diff: mine.cs - theirs.cs,
                xp_diff: mine.xp - theirs.xp,
                my_gold: mine.total_gold,
            });
        }
    }
    let gold_at_15 = timeline
        .frame_at_minute(15)
        .filter(|_| duration_min >= 15)
        .and_then(|frame| frame.participant(my_participant_id))
        .map(|p| p.total_gold);

    // Tus asesinatos, tus muertes y los objetivos de equipo.
    let mut kill_minutes = Vec::new();
    let mut death_minutes = Vec::new();
    let mut objectives = Vec::new();
    for event in &timeline.events {
        let minute = event.timestamp_ms / 60_000;
        match event.kind.as_str() {
            "CHAMPION_KILL" => {
                if event.killer_id == my_participant_id {
                    kill_minutes.push(minute);
                }
                if event.victim_id == my_participant_id {
                    death_minutes.push(minute);
                }
            }
            "ELITE_MONSTER_KILL" | "BUILDING_KILL" => {
                let Some((label, is_dragon)) = objective_label(event) else {
                    continue;
                };
                // Equipo que se lo llevó: killerTeamId si vino; en
                // edificios, el equipo del que lo tiró (teamId del
                // evento es el dueño del edificio destruido).
                let taker_team = if event.killer_team_id != 0 {
                    Some(event.killer_team_id)
                } else if event.killer_id != 0 {
                    team_of_participant(event.killer_id)
                } else if event.building_type.is_empty() {
                    None
                } else {
                    Some(if event.team_id == me.team_id {
                        -1 // lo tiró el rival: no es mi equipo
                    } else {
                        me.team_id
                    })
                };
                let Some(taker_team) = taker_team else {
                    continue;
                };
                objectives.push(ObjectiveEvent {
                    minute,
                    label,
                    mine: taker_team == me.team_id,
                    is_dragon,
                });
            }
            _ => {}
        }
    }

    let minutes = (detail.game_duration_secs as f64 / 60.0).max(1.0);
    let mut analysis = PostGameAnalysis {
        match_id: detail.match_id.clone(),
        mode,
        champion_id: me.champion_id,
        champion_name: me.champion_name.clone(),
        role: me.role,
        win: me.win,
        duration_secs: detail.game_duration_secs,
        patch: detail.patch.clone(),
        gold_diff_series,
        gold_diff_max,
        gold_diff_min,
        gold_diff_final,
        lane_snapshots,
        enemy_champion_name: enemy.map(|p| p.champion_name.clone()),
        kill_minutes,
        death_minutes,
        objectives,
        reading: Vec::new(),
        cs_per_min: me.cs() as f64 / minutes,
        damage_per_min: me.damage_to_champions as f64 / minutes,
        kda: (me.kills + me.assists) as f64 / me.deaths.max(1) as f64,
        gold_at_15,
    };
    analysis.reading = reading_lines(&analysis);
    Some(analysis)
}

/// Lectura breve por reglas: solo hechos de los datos, sin causas
/// inventadas. Entre 1 y 5 líneas, las más relevantes primero.
pub fn reading_lines(analysis: &PostGameAnalysis) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();

    // Salida de línea: oro contra tu rival al 15 (o al 10 si fue corta).
    if let Some(snapshot) = analysis.lane_at(15).or_else(|| analysis.lane_at(10)) {
        let rival = analysis
            .enemy_champion_name
            .as_deref()
            .map(|name| format!(" contra {name}"))
            .unwrap_or_default();
        lines.push(format!(
            "Al {} ibas {} de oro{} ({} de CS).",
            snapshot.minute,
            format_gold(snapshot.gold_diff),
            rival,
            format_gold(snapshot.cs_diff),
        ));
    }

    // Muertes tempranas: hecho, sin atribuir causa.
    let early_deaths = analysis
        .death_minutes
        .iter()
        .filter(|minute| **minute < 14)
        .count();
    if early_deaths >= 3 {
        lines.push(format!("Moriste {early_deaths} veces antes del 14."));
    } else {
        let early_kills = analysis
            .kill_minutes
            .iter()
            .filter(|minute| **minute < 14)
            .count();
        if early_kills >= 3 {
            lines.push(format!("Sumaste {early_kills} asesinatos antes del 14."));
        }
    }

    // Dragones: racha rival o reparto.
    let dragons: Vec<&ObjectiveEvent> =
        analysis.objectives.iter().filter(|o| o.is_dragon).collect();
    let my_dragons = dragons.iter().filter(|o| o.mine).count();
    let enemy_dragons = dragons.len() - my_dragons;
    // Racha más larga de dragones seguidos del rival.
    let mut best_streak: Vec<&ObjectiveEvent> = Vec::new();
    let mut current: Vec<&ObjectiveEvent> = Vec::new();
    for dragon in &dragons {
        if dragon.mine {
            current.clear();
        } else {
            current.push(dragon);
            if current.len() > best_streak.len() {
                best_streak = current.clone();
            }
        }
    }
    if best_streak.len() >= 3 {
        lines.push(format!(
            "El rival se llevó {} dragones seguidos entre el {} y el {}.",
            best_streak.len(),
            best_streak.first().map(|o| o.minute).unwrap_or(0),
            best_streak.last().map(|o| o.minute).unwrap_or(0),
        ));
    } else if !dragons.is_empty() {
        lines.push(format!(
            "Dragones: {my_dragons} para tu equipo, {enemy_dragons} para el rival."
        ));
    }

    // Barón: quién se llevó el primero.
    if let Some(baron) = analysis.objectives.iter().find(|o| o.label == "Barón") {
        lines.push(format!(
            "El primer Barón fue {} al {}.",
            if baron.mine {
                "para tu equipo"
            } else {
                "para el rival"
            },
            baron.minute
        ));
    }

    // Giro de la partida según la diferencia de oro y el resultado.
    if analysis.win && analysis.gold_diff_min <= -3_000 {
        lines.push(format!(
            "Remontada: llegasteis a ir {} de oro y ganasteis.",
            format_gold(analysis.gold_diff_min)
        ));
    } else if !analysis.win && analysis.gold_diff_max >= 3_000 {
        lines.push(format!(
            "Llegasteis a ir {} de oro y se escapó.",
            format_gold(analysis.gold_diff_max)
        ));
    }

    if lines.is_empty() {
        lines.push(format!(
            "Diferencia de oro final: {} para {}.",
            format_gold(analysis.gold_diff_final.abs()),
            if analysis.gold_diff_final >= 0 {
                "tu equipo"
            } else {
                "el rival"
            }
        ));
    }
    lines.truncate(5);
    lines
}

/// Medias de tu bracket local para un campeón+rol+modo+parche, desde
/// las observaciones del colector. `games` es la muestra con
/// estadísticas; el oro al 15 puede tener menos (solo timelines).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BracketStats {
    pub games: u64,
    pub cs_per_min: f64,
    pub damage_per_min: f64,
    pub kda: f64,
    pub gold_at_15: Option<f64>,
    pub gold_at_15_games: u64,
}

/// Muestra mínima del bracket para comparar: por debajo, la media es
/// ruido y la comparación se omite diciendo por qué.
pub const MIN_BRACKET_SAMPLE: u64 = 50;

/// Líneas de comparación tú contra tu bracket, o `None` si la muestra
/// local no llega al mínimo.
pub fn bracket_comparison_lines(
    analysis: &PostGameAnalysis,
    bracket: &BracketStats,
) -> Option<Vec<String>> {
    if bracket.games < MIN_BRACKET_SAMPLE {
        return None;
    }
    let mut lines = vec![
        format!(
            "CS/min: tú {:.1} · bracket {:.1}",
            analysis.cs_per_min, bracket.cs_per_min
        ),
        format!(
            "Daño/min: tú {:.0} · bracket {:.0}",
            analysis.damage_per_min, bracket.damage_per_min
        ),
        format!("KDA: tú {:.2} · bracket {:.2}", analysis.kda, bracket.kda),
    ];
    if let (Some(mine), Some(theirs)) = (analysis.gold_at_15, bracket.gold_at_15) {
        if bracket.gold_at_15_games >= MIN_BRACKET_SAMPLE {
            lines.push(format!(
                "Oro al 15: tú {} · bracket {}",
                format_gold(mine).trim_start_matches('+'),
                format_gold(theirs.round() as i64).trim_start_matches('+'),
            ));
        }
    }
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::riot::{parse_match_detail, parse_match_timeline};
    use serde_json::json;

    fn detail_fixture() -> MatchDetail {
        let mut participants = Vec::new();
        for i in 1..=10 {
            let team = if i <= 5 { 100 } else { 200 };
            let role = ["TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY"][(i - 1) % 5];
            participants.push(json!({
                "puuid": format!("p{i}"),
                "championId": if i == 2 { 19 } else if i == 7 { 64 } else { 100 + i },
                "championName": if i == 2 { "Warwick" } else if i == 7 { "LeeSin" } else { "Otro" },
                "teamId": team,
                "teamPosition": role,
                "win": team == 100,
                "kills": if i == 2 { 8 } else { 2 },
                "deaths": if i == 2 { 4 } else { 3 },
                "assists": if i == 2 { 10 } else { 4 },
                "totalMinionsKilled": 40,
                "neutralMinionsKilled": 170,
                "totalDamageDealtToChampions": 21000,
                "summoner1Id": 4, "summoner2Id": 11,
                "item0": 6631, "item1": 0, "item2": 0, "item3": 0,
                "item4": 0, "item5": 0, "item6": 3364,
                "perks": {"statPerks": {"defense": 5001, "flex": 5008, "offense": 5005},
                          "styles": []}
            }));
        }
        parse_match_detail(&json!({
            "metadata": {"matchId": "EUW1_7000000002"},
            "info": {
                "queueId": 420,
                "gameVersion": "16.24.613.1234",
                "gameDuration": 1800,
                "gameCreation": 1767225600000i64,
                "gameEndTimestamp": 1767227400000i64,
                "participants": participants
            }
        }))
        .unwrap()
    }

    fn frame(minute: i64, my_gold: i64, enemy_gold: i64, team_extra: i64) -> serde_json::Value {
        // Yo soy el participante 2 (Warwick), mi rival el 7 (Lee Sin).
        // El resto de mi equipo suma `team_extra` sobre el rival.
        let mut participant_frames = serde_json::Map::new();
        for i in 1..=10 {
            let gold = match i {
                2 => my_gold,
                7 => enemy_gold,
                1 | 3 | 4 | 5 => 5_000 + team_extra,
                _ => 5_000,
            };
            participant_frames.insert(
                i.to_string(),
                json!({
                    "participantId": i,
                    "totalGold": gold,
                    "minionsKilled": if i == 2 { 30 } else if i == 7 { 25 } else { 80 },
                    "jungleMinionsKilled": if i == 2 { 90 } else if i == 7 { 70 } else { 0 },
                    "xp": if i == 2 { 6_500 } else if i == 7 { 6_000 } else { 5_000 },
                    "level": 9
                }),
            );
        }
        json!({
            "timestamp": minute * 60_000,
            "participantFrames": participant_frames,
            "events": []
        })
    }

    fn timeline_fixture() -> MatchTimeline {
        let participants: Vec<_> = (1..=10)
            .map(|i| json!({"participantId": i, "puuid": format!("p{i}")}))
            .collect();
        let mut frames = vec![
            frame(0, 500, 500, 0),
            frame(10, 4_200, 3_900, 100),
            frame(15, 6_800, 6_380, -200),
            frame(20, 9_000, 8_700, 300),
            frame(30, 14_000, 12_500, 800),
        ];
        frames[1]["events"] = json!([
            {"type": "CHAMPION_KILL", "timestamp": 5 * 60_000, "killerId": 2, "victimId": 7},
            {"type": "CHAMPION_KILL", "timestamp": 7 * 60_000, "killerId": 7, "victimId": 2},
            {"type": "CHAMPION_KILL", "timestamp": 9 * 60_000, "killerId": 7, "victimId": 2}
        ]);
        frames[2]["events"] = json!([
            {"type": "CHAMPION_KILL", "timestamp": 13 * 60_000, "killerId": 7, "victimId": 2},
            {"type": "BUILDING_KILL", "timestamp": 12 * 60_000, "killerId": 2,
             "teamId": 200, "buildingType": "TOWER_BUILDING"}
        ]);
        frames[3]["events"] = json!([
            {"type": "ELITE_MONSTER_KILL", "timestamp": 18 * 60_000, "killerId": 7,
             "killerTeamId": 200, "monsterType": "DRAGON", "monsterSubType": "FIRE_DRAGON"},
            {"type": "ELITE_MONSTER_KILL", "timestamp": 23 * 60_000, "killerId": 7,
             "killerTeamId": 200, "monsterType": "DRAGON", "monsterSubType": "EARTH_DRAGON"}
        ]);
        frames[4]["events"] = json!([
            {"type": "ELITE_MONSTER_KILL", "timestamp": 28 * 60_000, "killerId": 7,
             "killerTeamId": 200, "monsterType": "DRAGON", "monsterSubType": "WATER_DRAGON"},
            {"type": "ELITE_MONSTER_KILL", "timestamp": 27 * 60_000, "killerId": 2,
             "killerTeamId": 100, "monsterType": "BARON_NASHOR"}
        ]);
        parse_match_timeline(&json!({
            "info": {"participants": participants, "frames": frames}
        }))
    }

    #[test]
    fn analyzes_gold_lane_objectives_and_kills() {
        let analysis = analyze_postgame(&detail_fixture(), &timeline_fixture(), "p2").unwrap();
        assert_eq!(analysis.champion_name, "Warwick");
        assert!(analysis.win);
        // Serie de oro: al 15, yo +420 pero mi equipo va por detrás
        // (420 - 4×200 = -380).
        assert_eq!(
            analysis
                .gold_diff_series
                .iter()
                .find(|(minute, _)| *minute == 15)
                .map(|p| p.1),
            Some(-380)
        );
        assert!(analysis.gold_diff_final > 0);
        let at15 = analysis.lane_at(15).unwrap();
        assert_eq!(at15.gold_diff, 420);
        assert_eq!(at15.cs_diff, 25);
        assert_eq!(at15.xp_diff, 500);
        assert_eq!(analysis.gold_at_15, Some(6_800));
        assert_eq!(analysis.kill_minutes, vec![5]);
        assert_eq!(analysis.death_minutes, vec![7, 9, 13]);
        // Objetivos con equipo correcto, torre incluida (teamId era el
        // dueño, la tiré yo).
        let tower = analysis
            .objectives
            .iter()
            .find(|o| o.label == "Torre")
            .unwrap();
        assert!(tower.mine);
        assert_eq!(tower.minute, 12);
        assert_eq!(
            analysis.objectives.iter().filter(|o| o.is_dragon).count(),
            3
        );
        assert!(analysis
            .objectives
            .iter()
            .any(|o| o.label == "Barón" && o.mine && o.minute == 27));
    }

    #[test]
    fn reading_lines_state_facts_only() {
        let analysis = analyze_postgame(&detail_fixture(), &timeline_fixture(), "p2").unwrap();
        let reading = analysis.reading.join("\n");
        assert!(
            reading.contains("Al 15 ibas +420 de oro contra LeeSin"),
            "{reading}"
        );
        assert!(
            reading.contains("Moriste 3 veces antes del 14"),
            "{reading}"
        );
        assert!(
            reading.contains("3 dragones seguidos entre el 18 y el 28"),
            "{reading}"
        );
        assert!(
            reading.contains("primer Barón fue para tu equipo al 27"),
            "{reading}"
        );
        assert!(analysis.reading.len() <= 5);
    }

    #[test]
    fn bracket_comparison_needs_sample() {
        let analysis = analyze_postgame(&detail_fixture(), &timeline_fixture(), "p2").unwrap();
        let small = BracketStats {
            games: 49,
            cs_per_min: 6.5,
            damage_per_min: 650.0,
            kda: 3.0,
            gold_at_15: Some(6_500.0),
            gold_at_15_games: 49,
        };
        assert!(bracket_comparison_lines(&analysis, &small).is_none());
        let enough = BracketStats {
            games: 120,
            gold_at_15_games: 80,
            ..small
        };
        let lines = bracket_comparison_lines(&analysis, &enough).unwrap();
        assert_eq!(lines.len(), 4);
        assert!(
            lines[0].contains("CS/min: tú 7.0 · bracket 6.5"),
            "{lines:?}"
        );
        assert!(
            lines[3].contains("Oro al 15: tú 6.800 · bracket 6.500"),
            "{lines:?}"
        );
        // Oro al 15 sin muestra propia suficiente: esa línea se omite.
        let no_gold = BracketStats {
            gold_at_15_games: 10,
            ..enough
        };
        assert_eq!(
            bracket_comparison_lines(&analysis, &no_gold).unwrap().len(),
            3
        );
    }

    #[test]
    fn format_gold_groups_thousands() {
        assert_eq!(format_gold(420), "+420");
        assert_eq!(format_gold(1240), "+1.240");
        assert_eq!(format_gold(-350), "−350");
        assert_eq!(format_gold(0), "+0");
    }
}
