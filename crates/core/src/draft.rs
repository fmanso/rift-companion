//! Asistente de draft (v0.5): sugerencias de baneo, ranking de pick de
//! tu pool, análisis de composición y ajustes situacionales de build.
//!
//! Todo es lógica pura y transparente: cada puntuación se desglosa en
//! componentes con su motivo y su muestra, y lo que no tiene datos se
//! dice («sin datos») en vez de inventarse. Las estimaciones de
//! composición son heurísticas desde Data Dragon (tags e info
//! ataque/magia/defensa) más tablas pequeñas y explícitas de curación,
//! supresión y CC duro; se etiquetan como heurística en la interfaz.

use crate::datadragon::ChampionProfile;
pub use crate::model::BOOT_IDS;
use crate::model::{is_boots, Recommendation, Role};
use std::collections::{HashMap, HashSet};

/// Campeones con curación fuerte (propia o al equipo) que justifican
/// anti-curación. Tabla explícita y pequeña, mantenida a mano.
pub const STRONG_HEALING_IDS: &[i64] = &[
    16,  // Soraka
    350, // Yuumi
    267, // Nami
    37,  // Sona
    902, // Milio
    235, // Senna
    44,  // Taric
    147, // Seraphine
    40,  // Janna
    266, // Aatrox
    8,   // Vladimir
    36,  // Dr. Mundo
    154, // Zac
    19,  // Warwick
    233, // Briar
    517, // Sylas
    50,  // Swain
    420, // Illaoi
    122, // Darius
];

/// Supresión y capturas que un QSS/velo puede responder.
pub const SUPPRESSION_IDS: &[i64] = &[
    90,  // Malzahar
    19,  // Warwick
    72,  // Skarner
    6,   // Urgot
    223, // Tahm Kench (devorar)
];

/// CC duro de captura/iniciación (heurística para composición y velo).
pub const HARD_CC_IDS: &[i64] = &[
    32,  // Amumu
    89,  // Leona
    111, // Nautilus
    412, // Thresh
    53,  // Blitzcrank
    25,  // Morgana
    99,  // Lux
    22,  // Ashe
    113, // Sejuani
    154, // Zac
    497, // Rakan
    12,  // Alistar
    3,   // Galio
    127, // Lissandra
    1,   // Annie
    45,  // Veigar
    4,   // Twisted Fate
    80,  // Pantheon
    875, // Sett
    526, // Rell
];

/// Campeones con engage claro (iniciar pelea) para el hueco de
/// composición. Tabla explícita y pequeña, como las demás.
pub const ENGAGE_IDS: &[i64] = &[
    32,  // Amumu
    89,  // Leona
    111, // Nautilus
    113, // Sejuani
    154, // Zac
    497, // Rakan
    12,  // Alistar
    526, // Rell
    516, // Ornn
    54,  // Malphite
    59,  // Jarvan IV
    254, // Vi
    875, // Sett
    3,   // Galio
    777, // Yone
];

fn strong_healing(id: i64) -> bool {
    STRONG_HEALING_IDS.contains(&id)
}

fn hard_cc(id: i64) -> bool {
    HARD_CC_IDS.contains(&id)
}

pub const BOOTS_ARMOR: i64 = 3047; // Plated Steelcaps
pub const BOOTS_MAGIC_RESIST: i64 = 3111; // Mercury's Treads
pub const ITEM_MORELLONOMICON: i64 = 3165;
pub const ITEM_MORTAL_REMINDER: i64 = 3033;
pub const ITEM_THORNMAIL: i64 = 3075;
pub const ITEM_EXECUTIONERS_CALLING: i64 = 3123;
pub const ITEM_QSS: i64 = 3140; // Quicksilver Sash
pub const ITEM_MERCURIAL_SCIMITAR: i64 = 3139;
pub const ITEM_BANSHEES_VEIL: i64 = 3102;
pub const ITEM_MIKAELS_BLESSING: i64 = 3222;
pub const ITEM_VOID_STAFF: i64 = 3135;
pub const ITEM_LORD_DOMINIKS: i64 = 3036;

/// Evidencia de matchup: winrate de tu campeón contra un rival concreto.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchupEvidence {
    pub opponent_id: i64,
    /// Winrate de tu campeón contra el rival (0..1).
    pub win_rate: f64,
    pub games: u64,
    /// Etiqueta de fuente: «local» u «OP.GG».
    pub source: &'static str,
}

/// Datos de un campeón de tu pool para el asistente de draft.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolChampionData {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    /// Counters débiles conocidos (local n≥30 y/o OP.GG), sin duplicar
    /// rival: si hay ambos, manda el local.
    pub weak_counters: Vec<MatchupEvidence>,
    /// Matchup contra el enemigo de tu línea, si ya se conoce.
    pub lane_matchup: Option<MatchupEvidence>,
    /// Sinergias con aliados visibles: (aliado, winrate, partidas).
    pub ally_synergies: Vec<(i64, f64, u64)>,
    /// Tu winrate personal reciente: (partidas, victorias).
    pub personal: Option<(u64, u64)>,
    pub profile: Option<ChampionProfile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BanSuggestion {
    pub champion_id: i64,
    pub champion_name: String,
    /// Puntos de amenaza: suma de (50 − WR%) ponderada por confianza.
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Sugiere baneos desde los counters débiles de tu pool.
///
/// Excluye campeones ya baneados/elegidos (`excluded`) y los de tu
/// propia pool. La puntuación es transparente: por cada campeón de tu
/// pool al que el candidato countera suma `(50 − WR%) × n/(n+100)`,
/// así una muestra grande pesa más que una anécdota.
pub fn suggest_bans(
    pool: &[PoolChampionData],
    excluded: &HashSet<i64>,
    name_of: impl Fn(i64) -> String,
    limit: usize,
) -> Vec<BanSuggestion> {
    let pool_ids: HashSet<i64> = pool.iter().map(|entry| entry.champion_id).collect();
    let mut by_candidate: HashMap<i64, (f64, Vec<(f64, String)>)> = HashMap::new();
    for entry in pool {
        for counter in &entry.weak_counters {
            if counter.win_rate >= 0.5
                || excluded.contains(&counter.opponent_id)
                || pool_ids.contains(&counter.opponent_id)
            {
                continue;
            }
            let confidence = counter.games as f64 / (counter.games as f64 + 100.0);
            let points = (0.5 - counter.win_rate) * 100.0 * confidence;
            let reason = format!(
                "counter de tu {} {}: {:.0}% WR en n={} ({})",
                entry.champion_name,
                entry.role.label_es().to_ascii_lowercase(),
                counter.win_rate * 100.0,
                counter.games,
                counter.source
            );
            let slot = by_candidate.entry(counter.opponent_id).or_default();
            slot.0 += points;
            slot.1.push((points, reason));
        }
    }
    let mut suggestions: Vec<BanSuggestion> = by_candidate
        .into_iter()
        .map(|(champion_id, (score, mut reasons))| {
            reasons.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            BanSuggestion {
                champion_id,
                champion_name: name_of(champion_id),
                score,
                reasons: reasons.into_iter().map(|(_, reason)| reason).collect(),
            }
        })
        .collect();
    suggestions.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.champion_name.cmp(&b.champion_name))
    });
    suggestions.truncate(limit);
    suggestions
}

/// Un componente de la puntuación de pick, con su motivo.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoreComponent {
    pub label: String,
    /// Puntos que suma/resta; `None` = sin datos (no inventa).
    pub points: Option<f64>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickRankingEntry {
    pub champion_id: i64,
    pub champion_name: String,
    pub role: Role,
    /// Base 50 + componentes con datos.
    pub score: f64,
    pub components: Vec<ScoreComponent>,
}

/// Análisis heurístico de una composición visible.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TeamComposition {
    pub champion_ids: Vec<i64>,
    /// Reparto estimado de daño físico 0..1 (media de pesos).
    pub physical_share: Option<f64>,
    pub frontline_count: usize,
    pub tank_count: usize,
    pub hard_cc_count: usize,
    pub healing_ids: Vec<i64>,
    pub suppression_ids: Vec<i64>,
}

impl TeamComposition {
    pub fn magic_share(&self) -> Option<f64> {
        self.physical_share.map(|physical| 1.0 - physical)
    }

    /// Resumen legible, etiquetado como heurística por quien lo pinta.
    pub fn summary_es(&self, name_of: impl Fn(i64) -> String) -> String {
        if self.champion_ids.is_empty() {
            return "Sin picks visibles todavía.".to_string();
        }
        let damage = match self.physical_share {
            Some(physical) => format!(
                "daño ~{:.0}% físico / ~{:.0}% mágico",
                physical * 100.0,
                (1.0 - physical) * 100.0
            ),
            None => "daño sin estimar".to_string(),
        };
        let mut parts = vec![
            damage,
            format!("frontline {}", self.frontline_count),
            format!("CC duro {}", self.hard_cc_count),
        ];
        if !self.healing_ids.is_empty() {
            let names: Vec<String> = self.healing_ids.iter().map(|id| name_of(*id)).collect();
            parts.push(format!("curación fuerte: {}", names.join(", ")));
        }
        if !self.suppression_ids.is_empty() {
            let names: Vec<String> = self.suppression_ids.iter().map(|id| name_of(*id)).collect();
            parts.push(format!("supresión: {}", names.join(", ")));
        }
        parts.join(" · ")
    }
}

pub fn analyze_composition(
    champion_ids: &[i64],
    profile_of: impl Fn(i64) -> Option<ChampionProfile>,
) -> TeamComposition {
    let mut composition = TeamComposition {
        champion_ids: champion_ids.to_vec(),
        ..Default::default()
    };
    let mut physical_sum = 0.0;
    let mut profiled = 0usize;
    for id in champion_ids {
        if let Some(profile) = profile_of(*id) {
            physical_sum += profile.physical_weight();
            profiled += 1;
            if profile.is_frontline() {
                composition.frontline_count += 1;
            }
            if profile.is_tank() {
                composition.tank_count += 1;
            }
        }
        if hard_cc(*id) {
            composition.hard_cc_count += 1;
        }
        if strong_healing(*id) {
            composition.healing_ids.push(*id);
        }
        if SUPPRESSION_IDS.contains(id) {
            composition.suppression_ids.push(*id);
        }
    }
    if profiled > 0 {
        composition.physical_share = Some(physical_sum / profiled as f64);
    }
    composition
}

/// Hueco principal de tu composición visible (v0.14): una línea
/// con lo que más falta —frontline, daño mágico/físico, engage o CC
/// duro— y si algún campeón de tu pool lo cubre. Heurística desde
/// Data Dragon y las tablas explícitas; `None` si aún hay pocos
/// picks visibles para juzgar o no falta nada claro.
///
/// `ally_ids` incluye tu pick si ya elegiste. `pool` son candidatos
/// (id, nombre, perfil) ya filtrados a tu rol y no baneados/elegidos.
pub fn composition_gap(
    ally_ids: &[i64],
    ally: &TeamComposition,
    pool: &[(i64, String, Option<ChampionProfile>)],
) -> Option<String> {
    // Con menos de 3 picks visibles, cualquier «hueco» es ruido.
    if ally_ids.len() < 3 {
        return None;
    }
    let has_engage = ally_ids.iter().any(|id| ENGAGE_IDS.contains(id));
    // Prioridad: sin frontline no hay quien aguante; luego el daño
    // de un solo tipo se contrarresta con una resistencia; engage y
    // CC deciden cómo empiezan las peleas.
    type CoversGap = Box<dyn Fn(i64, &ChampionProfile) -> bool>;
    let gap: Option<(&str, CoversGap)> = if ally.frontline_count == 0 {
        Some((
            "frontline",
            Box::new(|_, profile: &ChampionProfile| profile.is_frontline()),
        ))
    } else if ally
        .physical_share
        .map(|share| share >= 0.7)
        .unwrap_or(false)
    {
        Some((
            "daño mágico",
            Box::new(|_, profile: &ChampionProfile| profile.physical_weight() < 0.5),
        ))
    } else if ally
        .physical_share
        .map(|share| share <= 0.3)
        .unwrap_or(false)
    {
        Some((
            "daño físico",
            Box::new(|_, profile: &ChampionProfile| profile.physical_weight() > 0.5),
        ))
    } else if !has_engage {
        Some(("engage", Box::new(|id, _| ENGAGE_IDS.contains(&id))))
    } else if ally.hard_cc_count == 0 {
        Some(("CC duro", Box::new(|id, _| hard_cc(id))))
    } else {
        None
    };
    let (label, covers) = gap?;
    let covering: Vec<&str> = pool
        .iter()
        .filter(|(id, _, profile)| {
            profile
                .as_ref()
                .map(|profile| covers(*id, profile))
                .unwrap_or(false)
        })
        .map(|(_, name, _)| name.as_str())
        .collect();
    Some(if covering.is_empty() {
        format!("A tu equipo le falta {label} (heurística); nadie de tu pool lo cubre")
    } else {
        format!(
            "A tu equipo le falta {label} (heurística); de tu pool lo cubre: {}",
            covering.join(", ")
        )
    })
}

/// Ordena tu pool para tu rol con puntuación desglosada.
///
/// Base 50. Matchup de línea ±20, sinergia con aliados ±10, tu
/// winrate personal ±15 y encaje de composición ±10 (heurística),
/// cada uno ponderado por su muestra. Sin datos, el componente se
/// muestra como «sin datos» y suma 0.
pub fn rank_pool_picks(
    pool: &[PoolChampionData],
    role: Role,
    ally_composition: &TeamComposition,
    enemy_lane_name: Option<&str>,
) -> Vec<PickRankingEntry> {
    let mut entries: Vec<PickRankingEntry> = pool
        .iter()
        .filter(|entry| entry.role == role)
        .map(|entry| {
            let mut components = Vec::new();

            // Matchup contra el enemigo de tu línea.
            match (&entry.lane_matchup, enemy_lane_name) {
                (Some(evidence), Some(enemy)) => {
                    let confidence = evidence.games as f64 / (evidence.games as f64 + 100.0);
                    let points = (evidence.win_rate - 0.5) * 40.0 * confidence;
                    components.push(ScoreComponent {
                        label: "Matchup".to_string(),
                        points: Some(points),
                        detail: format!(
                            "vs {enemy}: {:.0}% WR en n={} ({})",
                            evidence.win_rate * 100.0,
                            evidence.games,
                            evidence.source
                        ),
                    });
                }
                (_, Some(enemy)) => components.push(ScoreComponent {
                    label: "Matchup".to_string(),
                    points: None,
                    detail: format!("sin datos contra {enemy}"),
                }),
                (_, None) => components.push(ScoreComponent {
                    label: "Matchup".to_string(),
                    points: None,
                    detail: "el enemigo de tu línea aún no eligió".to_string(),
                }),
            }

            // Sinergia con aliados visibles.
            if entry.ally_synergies.is_empty() {
                components.push(ScoreComponent {
                    label: "Sinergia".to_string(),
                    points: None,
                    detail: "sin datos con los aliados visibles".to_string(),
                });
            } else {
                let mut weighted = 0.0;
                let mut weight = 0.0;
                for (_, win_rate, games) in &entry.ally_synergies {
                    let confidence = *games as f64 / (*games as f64 + 100.0);
                    weighted += (win_rate - 0.5) * 20.0 * confidence;
                    weight += 1.0;
                }
                let points = weighted / weight;
                components.push(ScoreComponent {
                    label: "Sinergia".to_string(),
                    points: Some(points),
                    detail: format!(
                        "con {} aliado(s) visible(s), media de sinergias conocidas",
                        entry.ally_synergies.len()
                    ),
                });
            }

            // Tu winrate personal reciente.
            match entry.personal {
                Some((games, wins)) if games > 0 => {
                    let win_rate = wins as f64 / games as f64;
                    let confidence = games as f64 / (games as f64 + 5.0);
                    let points = (win_rate - 0.5) * 30.0 * confidence;
                    components.push(ScoreComponent {
                        label: "Tú".to_string(),
                        points: Some(points),
                        detail: format!(
                            "tu WR reciente {:.0}% en {} partidas",
                            win_rate * 100.0,
                            games
                        ),
                    });
                }
                _ => components.push(ScoreComponent {
                    label: "Tú".to_string(),
                    points: None,
                    detail: "sin partidas recientes con él (o sin clave de Riot)".to_string(),
                }),
            }

            // Encaje de composición (heurística Data Dragon).
            components.push(comp_fit_component(entry, ally_composition));

            let score = 50.0
                + components
                    .iter()
                    .filter_map(|component| component.points)
                    .sum::<f64>();
            PickRankingEntry {
                champion_id: entry.champion_id,
                champion_name: entry.champion_name.clone(),
                role: entry.role,
                score,
                components,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.champion_name.cmp(&b.champion_name))
    });
    entries
}

fn comp_fit_component(
    entry: &PoolChampionData,
    ally_composition: &TeamComposition,
) -> ScoreComponent {
    let label = "Composición (heurística)".to_string();
    let Some(profile) = &entry.profile else {
        return ScoreComponent {
            label,
            points: None,
            detail: "sin perfil de Data Dragon".to_string(),
        };
    };
    if ally_composition.champion_ids.is_empty() {
        return ScoreComponent {
            label,
            points: None,
            detail: "aún no hay aliados visibles".to_string(),
        };
    }
    let mut points = 0.0;
    let mut reasons = Vec::new();
    if let Some(physical) = ally_composition.physical_share {
        let candidate_physical = profile.physical_weight();
        if physical >= 0.65 && candidate_physical < 0.5 {
            points += 4.0;
            reasons.push("aporta daño mágico a un equipo físico".to_string());
        } else if physical <= 0.35 && candidate_physical > 0.5 {
            points += 4.0;
            reasons.push("aporta daño físico a un equipo mágico".to_string());
        } else if physical >= 0.75 && candidate_physical > 0.6 {
            points -= 3.0;
            reasons.push("el equipo ya es casi todo físico".to_string());
        } else if physical <= 0.25 && candidate_physical < 0.4 {
            points -= 3.0;
            reasons.push("el equipo ya es casi todo mágico".to_string());
        }
    }
    if ally_composition.frontline_count == 0 && profile.is_frontline() {
        points += 4.0;
        reasons.push("da la frontline que falta".to_string());
    }
    if ally_composition.hard_cc_count == 0 && hard_cc(entry.champion_id) {
        points += 2.0;
        reasons.push("aporta CC duro".to_string());
    }
    let detail = if reasons.is_empty() {
        "encaje neutro con lo visible".to_string()
    } else {
        reasons.join("; ")
    };
    ScoreComponent {
        label,
        points: Some(points),
        detail,
    }
}

/// Un ajuste situacional concreto sobre la recomendación principal.
#[derive(Debug, Clone, PartialEq)]
pub struct SituationalAdjustment {
    pub item_id: i64,
    /// Objeto al que sustituye en el núcleo (botas), si aplica.
    pub replaces_item_id: Option<i64>,
    pub reason: String,
}

/// Variante situacional: qué cambia y la recomendación resultante.
/// La base no se toca ni se mezclan fuentes: mismos runas/hechizos,
/// botas cambiadas en el núcleo y situacionales priorizados.
#[derive(Debug, Clone, PartialEq)]
pub struct SituationalPlan {
    pub adjustments: Vec<SituationalAdjustment>,
    pub variant: Recommendation,
}

/// Calcula ajustes según la composición enemiga visible.
///
/// Reglas (heurísticas etiquetadas en la UI):
/// - botas de armadura si el daño enemigo es ≥65 % físico, de
///   resistencia mágica si es ≥65 % mágico (con ≥3 picks visibles);
/// - anti-curación si hay curación fuerte enemiga;
/// - QSS/velo si hay supresión, o velo si hay ≥3 CC duros de captura;
/// - penetración si hay ≥2 tanques enemigos.
///
/// Los IDs se validan con `is_item` (Data Dragon); lo que no exista
/// en el parche se descarta.
pub fn situational_plan(
    base: &Recommendation,
    own_profile: Option<&ChampionProfile>,
    enemy: &TeamComposition,
    name_of: impl Fn(i64) -> String,
    is_item: impl Fn(i64) -> bool,
) -> Option<SituationalPlan> {
    if enemy.champion_ids.is_empty() {
        return None;
    }
    let own_physical = own_profile
        .map(|profile| profile.physical_weight())
        .unwrap_or(0.5);
    let own_is_tank = own_profile
        .map(|profile| profile.is_tank())
        .unwrap_or(false);
    let mut adjustments: Vec<SituationalAdjustment> = Vec::new();
    let mut variant = base.clone();
    variant.normalize_purchase_order();

    // Botas según el reparto de daño enemigo.
    if enemy.champion_ids.len() >= 3 {
        if let Some(physical) = enemy.physical_share {
            let wanted = if physical >= 0.65 {
                Some((
                    BOOTS_ARMOR,
                    format!(
                        "botas de armadura: el daño enemigo es ~{:.0}% físico (heurística)",
                        physical * 100.0
                    ),
                ))
            } else if physical <= 0.35 {
                Some((
                    BOOTS_MAGIC_RESIST,
                    format!(
                        "botas de resistencia mágica y tenacidad: el daño enemigo es ~{:.0}% mágico (heurística)",
                        (1.0 - physical) * 100.0
                    ),
                ))
            } else {
                None
            };
            if let Some((boots, reason)) = wanted {
                if is_item(boots) && variant.boots() != Some(boots) {
                    // Sustitución en la misma posición de la secuencia de
                    // compra; si no había botas, tras el primer objeto.
                    let replaced = variant.boots();
                    variant.boots_item_id = Some(boots);
                    variant.core_item_ids.retain(|id| !is_boots(*id));
                    if let Some(old) = replaced {
                        for id in variant.purchase_order_ids.iter_mut() {
                            if *id == old {
                                *id = boots;
                            }
                        }
                    }
                    variant.normalize_purchase_order();
                    adjustments.push(SituationalAdjustment {
                        item_id: boots,
                        replaces_item_id: replaced,
                        reason,
                    });
                }
            }
        }
    }

    let mut situational_front: Vec<i64> = Vec::new();
    let mut add_situational =
        |item_id: i64, reason: String, adjustments: &mut Vec<SituationalAdjustment>| {
            if is_item(item_id)
                && !variant.core_item_ids.contains(&item_id)
                && !variant.situational_item_ids.contains(&item_id)
                && !situational_front.contains(&item_id)
            {
                situational_front.push(item_id);
                adjustments.push(SituationalAdjustment {
                    item_id,
                    replaces_item_id: None,
                    reason,
                });
            }
        };

    // Anti-curación.
    if !enemy.healing_ids.is_empty() {
        let names: Vec<String> = enemy.healing_ids.iter().map(|id| name_of(*id)).collect();
        let item = if own_is_tank {
            ITEM_THORNMAIL
        } else if own_physical < 0.5 {
            ITEM_MORELLONOMICON
        } else if base.role == Role::Support {
            ITEM_EXECUTIONERS_CALLING
        } else {
            ITEM_MORTAL_REMINDER
        };
        add_situational(
            item,
            format!("anti-curación contra {}", names.join(", ")),
            &mut adjustments,
        );
    }

    // QSS / velo contra supresión o mucho CC de captura.
    if !enemy.suppression_ids.is_empty() {
        let names: Vec<String> = enemy
            .suppression_ids
            .iter()
            .map(|id| name_of(*id))
            .collect();
        let item = if base.role == Role::Support && own_physical < 0.5 {
            ITEM_MIKAELS_BLESSING
        } else if own_physical < 0.5 {
            ITEM_BANSHEES_VEIL
        } else if own_is_tank {
            ITEM_QSS
        } else {
            ITEM_MERCURIAL_SCIMITAR
        };
        add_situational(
            item,
            format!("respuesta a la supresión de {}", names.join(", ")),
            &mut adjustments,
        );
    } else if enemy.hard_cc_count >= 3 && own_physical < 0.5 {
        add_situational(
            ITEM_BANSHEES_VEIL,
            format!(
                "velo contra {} fuentes de CC duro de captura (heurística)",
                enemy.hard_cc_count
            ),
            &mut adjustments,
        );
    }

    // Penetración contra tanques.
    if enemy.tank_count >= 2 {
        let item = if own_physical < 0.5 {
            ITEM_VOID_STAFF
        } else {
            ITEM_LORD_DOMINIKS
        };
        add_situational(
            item,
            format!("penetración contra {} tanques enemigos", enemy.tank_count),
            &mut adjustments,
        );
    }

    if adjustments.is_empty() {
        return None;
    }
    let mut situational = situational_front;
    situational.extend(variant.situational_item_ids.iter().copied());
    variant.situational_item_ids = situational;
    variant.source_note = Some(
        "Variante situacional de la recomendación principal: mismos runas y hechizos, \
         ajustes por la composición enemiga visible (heurística)."
            .to_string(),
    );
    Some(SituationalPlan {
        adjustments,
        variant,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RankedMode, RecommendationSource};

    fn profile(tags: &[&str], attack: i64, magic: i64, defense: i64) -> ChampionProfile {
        ChampionProfile {
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            attack,
            magic,
            defense,
        }
    }

    fn pool_entry(id: i64, name: &str, role: Role) -> PoolChampionData {
        PoolChampionData {
            champion_id: id,
            champion_name: name.to_string(),
            role,
            weak_counters: Vec::new(),
            lane_matchup: None,
            ally_synergies: Vec::new(),
            personal: None,
            profile: None,
        }
    }

    fn counter(opponent: i64, win_rate: f64, games: u64) -> MatchupEvidence {
        MatchupEvidence {
            opponent_id: opponent,
            win_rate,
            games,
            source: "OP.GG",
        }
    }

    #[test]
    fn ban_suggestions_exclude_banned_picked_and_own_pool() {
        let mut warwick = pool_entry(19, "Warwick", Role::Jungle);
        warwick.weak_counters = vec![
            counter(64, 0.44, 1200),  // Lee Sin: counter fuerte
            counter(104, 0.46, 300),  // Graves
            counter(157, 0.40, 5000), // Yasuo: ya baneado
            counter(103, 0.42, 800),  // Ahri: de tu pool
            counter(11, 0.55, 900),   // Master Yi: no es counter
        ];
        let mut ahri = pool_entry(103, "Ahri", Role::Mid);
        ahri.weak_counters = vec![counter(64, 0.47, 600), counter(238, 0.45, 2000)];
        let pool = vec![warwick, ahri];
        let excluded: HashSet<i64> = [157, 266].into_iter().collect();
        let names = |id: i64| match id {
            64 => "Lee Sin".to_string(),
            104 => "Graves".to_string(),
            238 => "Zed".to_string(),
            other => format!("Campeón {other}"),
        };
        let suggestions = suggest_bans(&pool, &excluded, names, 5);
        let ids: Vec<i64> = suggestions.iter().map(|s| s.champion_id).collect();
        // Lee Sin countera a dos de tu pool: primero. Yasuo y Ahri fuera.
        assert_eq!(ids, vec![64, 238, 104]);
        assert_eq!(suggestions[0].reasons.len(), 2);
        assert!(suggestions[0].reasons[0].contains("Warwick"));
        assert!(suggestions[0].reasons[0].contains("44%"));
        assert!(suggestions[0].score > suggestions[1].score);
    }

    #[test]
    fn pick_ranking_breaks_down_components_and_marks_missing_data() {
        let mut warwick = pool_entry(19, "Warwick", Role::Jungle);
        warwick.lane_matchup = Some(MatchupEvidence {
            opponent_id: 64,
            win_rate: 0.56,
            games: 400,
            source: "local",
        });
        warwick.personal = Some((10, 7));
        warwick.profile = Some(profile(&["Fighter", "Tank"], 7, 3, 6));
        let mut vi = pool_entry(254, "Vi", Role::Jungle);
        vi.profile = Some(profile(&["Fighter"], 8, 3, 5));
        let mut ahri = pool_entry(103, "Ahri", Role::Mid);
        ahri.personal = Some((20, 15));

        let ally = analyze_composition(&[145, 412], |id| match id {
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            412 => Some(profile(&["Support"], 4, 6, 6)),
            _ => None,
        });
        let ranking = rank_pool_picks(&[warwick, vi, ahri], Role::Jungle, &ally, Some("Lee Sin"));
        // Solo tu rol: Ahri (central) no entra en el ranking de jungla.
        assert_eq!(ranking.len(), 2);
        assert_eq!(ranking[0].champion_name, "Warwick");
        assert!(ranking[0].score > 50.0);
        let matchup = &ranking[0].components[0];
        assert!(matchup.points.unwrap() > 0.0);
        assert!(matchup.detail.contains("Lee Sin"));
        // Vi no tiene datos de matchup ni personales: se dice, no se inventa.
        let vi_entry = &ranking[1];
        assert_eq!(vi_entry.components[0].points, None);
        assert!(vi_entry.components[0].detail.contains("sin datos"));
        assert_eq!(vi_entry.components[2].points, None);
    }

    #[test]
    fn composition_heuristics_damage_frontline_healing_suppression() {
        let profiles = |id: i64| match id {
            266 => Some(profile(&["Fighter"], 8, 3, 4)),
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            16 => Some(profile(&["Support", "Mage"], 2, 7, 5)),
            90 => Some(profile(&["Mage"], 2, 9, 2)),
            111 => Some(profile(&["Tank", "Support"], 4, 6, 7)),
            _ => None,
        };
        let enemy = analyze_composition(&[266, 145, 16, 90, 111], profiles);
        assert_eq!(enemy.healing_ids, vec![266, 16]); // Aatrox y Soraka
        assert_eq!(enemy.suppression_ids, vec![90]);
        assert_eq!(enemy.tank_count, 1);
        assert!(enemy.frontline_count >= 1);
        assert!(enemy.hard_cc_count >= 1); // Nautilus
        let summary = enemy.summary_es(|id| format!("C{id}"));
        assert!(summary.contains("curación fuerte: C266, C16"));
        assert!(summary.contains("supresión: C90"));

        let empty = analyze_composition(&[], profiles);
        assert_eq!(empty.physical_share, None);
        assert!(empty.summary_es(|id| id.to_string()).contains("Sin picks"));
    }

    #[test]
    fn composition_gap_names_main_hole_and_pool_cover() {
        // Tres picks físicos sin frontline: manda la frontline.
        let profiles = |id: i64| match id {
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            64 => Some(profile(&["Fighter", "Assassin"], 8, 3, 5)),
            157 => Some(profile(&["Fighter", "Assassin"], 8, 2, 4)),
            _ => None,
        };
        let ally_ids = vec![145, 64, 157];
        let ally = analyze_composition(&ally_ids, profiles);
        let pool = vec![
            (
                19,
                "Warwick".to_string(),
                Some(profile(&["Fighter", "Tank"], 7, 3, 6)),
            ),
            (
                103,
                "Ahri".to_string(),
                Some(profile(&["Mage", "Assassin"], 3, 8, 4)),
            ),
        ];
        let gap = composition_gap(&ally_ids, &ally, &pool).unwrap();
        assert!(gap.contains("frontline"), "{gap}");
        assert!(gap.contains("Warwick"), "{gap}");
        assert!(!gap.contains("Ahri"), "{gap}");

        // Con frontline y daño repartido pero sin engage ni CC duro
        // en la tabla: el hueco es engage.
        let profiles2 = |id: i64| match id {
            36 => Some(profile(&["Tank", "Fighter"], 5, 5, 7)),
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            103 => Some(profile(&["Mage"], 3, 8, 4)),
            _ => None,
        };
        let ally_ids2 = vec![36, 145, 103];
        let ally2 = analyze_composition(&ally_ids2, profiles2);
        let gap2 = composition_gap(&ally_ids2, &ally2, &[]).unwrap();
        assert!(gap2.contains("engage"), "{gap2}");
        assert!(gap2.contains("nadie de tu pool"), "{gap2}");

        // Pocos picks: no se juzga.
        let ally3 = analyze_composition(&[145, 64], profiles);
        assert!(composition_gap(&[145, 64], &ally3, &pool).is_none());

        // Equipo completo: frontline, engage, CC y daño mixto.
        let profiles4 = |id: i64| match id {
            111 => Some(profile(&["Tank", "Support"], 4, 6, 7)),
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            103 => Some(profile(&["Mage"], 3, 8, 4)),
            _ => None,
        };
        let ally_ids4 = vec![111, 145, 103];
        let ally4 = analyze_composition(&ally_ids4, profiles4);
        assert!(composition_gap(&ally_ids4, &ally4, &pool).is_none());
    }

    fn base_rec() -> Recommendation {
        Recommendation {
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
            source: RecommendationSource::Opgg,
            patch: Some("16.24".into()),
            win_rate: Some(0.51),
            sample_size: Some(1000),
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            spell_ids: vec![4, 11],
            starter_item_ids: vec![1102],
            core_item_ids: vec![6631, 3153, 3111], // núcleo con botas MR
            boots_item_id: None,
            purchase_order_ids: Vec::new(),
            situational_item_ids: vec![3065],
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
    fn situational_boots_antiheal_and_qss_rules() {
        // Enemigo físico con curación (Darius) y supresión (Malzahar):
        // Warwick físico/tanque -> botas de armadura, Thornmail, QSS.
        let profiles = |id: i64| match id {
            266 => Some(profile(&["Fighter"], 9, 1, 4)),
            145 => Some(profile(&["Marksman"], 9, 2, 5)),
            64 => Some(profile(&["Fighter", "Assassin"], 8, 3, 5)),
            122 => Some(profile(&["Fighter", "Tank"], 8, 2, 5)),
            90 => Some(profile(&["Mage"], 2, 9, 2)),
            _ => None,
        };
        let enemy = analyze_composition(&[266, 145, 64, 122, 90], profiles);
        assert!(enemy.physical_share.unwrap() >= 0.65);
        let own = profile(&["Fighter", "Tank"], 7, 3, 6);
        let plan = situational_plan(
            &base_rec(),
            Some(&own),
            &enemy,
            |id| format!("C{id}"),
            |_| true,
        )
        .expect("debe haber ajustes");
        let items: Vec<i64> = plan.adjustments.iter().map(|a| a.item_id).collect();
        assert!(items.contains(&BOOTS_ARMOR));
        assert!(items.contains(&ITEM_THORNMAIL));
        assert!(items.contains(&ITEM_QSS));
        // Las botas sustituyen a las MR en el núcleo; la base no cambia.
        assert_eq!(plan.variant.boots_item_id, Some(BOOTS_ARMOR));
        assert!(!plan.variant.core_item_ids.contains(&BOOTS_ARMOR));
        // Las botas sustituidas quedan tras el primer objeto, no al final.
        assert_eq!(plan.variant.purchase_order_ids[1], BOOTS_ARMOR);
        let boots = plan
            .adjustments
            .iter()
            .find(|a| a.item_id == BOOTS_ARMOR)
            .unwrap();
        assert_eq!(boots.replaces_item_id, Some(BOOTS_MAGIC_RESIST));
        // Anti-curación y QSS van delante en situacionales.
        assert_eq!(plan.variant.situational_item_ids[0], ITEM_THORNMAIL);
        assert!(plan.variant.situational_item_ids.contains(&ITEM_QSS));
        assert!(plan.variant.situational_item_ids.contains(&3065));
    }

    #[test]
    fn situational_magic_boots_and_penetration_for_mage() {
        let mut rec = base_rec();
        rec.champion_id = 103;
        rec.champion_name = "Ahri".into();
        rec.role = Role::Mid;
        rec.core_item_ids = vec![6655, 3020]; // botas de penetración mágica
        let profiles = |id: i64| match id {
            90 => Some(profile(&["Mage"], 2, 9, 2)),
            134 => Some(profile(&["Mage"], 2, 9, 3)),
            111 => Some(profile(&["Tank", "Support"], 4, 6, 7)),
            113 => Some(profile(&["Tank", "Fighter"], 5, 6, 7)),
            267 => Some(profile(&["Support", "Mage"], 3, 7, 4)),
            _ => None,
        };
        let enemy = analyze_composition(&[90, 134, 111, 113, 267], profiles);
        let own = profile(&["Mage", "Assassin"], 3, 8, 4);
        let plan = situational_plan(&rec, Some(&own), &enemy, |id| format!("C{id}"), |_| true)
            .expect("debe haber ajustes");
        let items: Vec<i64> = plan.adjustments.iter().map(|a| a.item_id).collect();
        assert_eq!(plan.variant.boots_item_id, Some(BOOTS_MAGIC_RESIST));
        assert!(items.contains(&ITEM_MORELLONOMICON)); // Nami cura
        assert!(items.contains(&ITEM_BANSHEES_VEIL)); // Malzahar suprime
        assert!(items.contains(&ITEM_VOID_STAFF)); // dos tanques
    }

    #[test]
    fn situational_none_without_enemies_or_adjustments_and_validates_items() {
        let own = profile(&["Fighter", "Tank"], 7, 3, 6);
        let empty = analyze_composition(&[], |_| None);
        assert!(situational_plan(
            &base_rec(),
            Some(&own),
            &empty,
            |id| id.to_string(),
            |_| true
        )
        .is_none());

        // Composición equilibrada sin curación/supresión/tanques: nada.
        let profiles = |id: i64| match id {
            64 => Some(profile(&["Fighter", "Assassin"], 8, 3, 5)),
            103 => Some(profile(&["Mage"], 3, 8, 4)),
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            _ => None,
        };
        let enemy = analyze_composition(&[64, 103, 145], profiles);
        assert!(situational_plan(
            &base_rec(),
            Some(&own),
            &enemy,
            |id| id.to_string(),
            |_| true
        )
        .is_none());

        // Si Data Dragon no conoce el objeto, el ajuste se descarta.
        let healing = analyze_composition(&[16], |_| Some(profile(&["Support"], 2, 7, 5)));
        assert!(situational_plan(
            &base_rec(),
            Some(&own),
            &healing,
            |id| id.to_string(),
            |_| false
        )
        .is_none());
    }
}
