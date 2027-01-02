//! Variantes de build (v0.8): varias opciones con su información y
//! una recomendada según el equipo contrario visible.
//!
//! Tres variantes objetivo, cada una solo si los datos la sostienen:
//! - **Principal**: la que manda según la regla de fuente (local
//!   n≥500 o OP.GG), tal cual.
//! - **Contra este equipo**: la adaptación situacional promovida a
//!   variante completa. Solo con picks enemigos visibles y al menos
//!   un ajuste real; nunca una copia de la principal.
//! - **Pro** (v0.9): build de competición profesional desde
//!   Leaguepedia, solo con muestra reciente y build completa.
//! - **Mayor winrate**: alternativa real con mejor winrate ajustado
//!   (shrinkage) y muestra suficiente, desde el colector local. De
//!   OP.GG no se construye: su payload trae la build principal y
//!   opciones por hueco, no variantes completas con winrate, y no se
//!   inventan estadísticas. Sin datos, no aparece y se dice por qué.
//! - **Challenger** (v0.17): build de OP.GG filtrada a Challenger,
//!   solo si difiere de la principal y con muestra mínima (n≥100);
//!   nunca recomendada automática, es para probar.
//! - **Experimental** (v0.16): off-meta descubierto desde los datos.
//!   Una pieza poco jugada (pick/cuota <15 % o como mucho la mitad
//!   que la principal, y nunca ≥35 %) con muestra suficiente
//!   (OP.GG n≥1000, tu bracket n≥50) y winrate ajustado igual o
//!   mejor que la principal. Desde la v0.18 también compite
//!   Coachless.gg: opción rara con WPA claramente positivo
//!   (≥+0,5 y mejor que la principal del hueco) y n≥1000 en
//!   Emerald+. Solo cambia la pieza que la fuente sostiene,
//!   etiquetada; nunca es la recomendada automática.
//!
//! La recomendada es «Contra este equipo» cuando el draft la
//! justifica (hay ajuste situacional con motivo); sin enemigos
//! visibles, la Principal. Todo puro y testeable.

use crate::datadragon::ChampionProfile;
use crate::draft::{situational_plan, TeamComposition};
use crate::model::{is_boots, OffMetaCandidate, RankedMode, Recommendation, Role};
use crate::provider::RecommendationBundle;
use crate::store::WINRATE_VARIANT_MIN_SAMPLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VariantId {
    Principal,
    VersusTeam,
    BestWinRate,
    Experimental,
    Challenger,
    Pro,
}

impl VariantId {
    pub fn title_es(self) -> &'static str {
        match self {
            Self::Principal => "Principal",
            Self::VersusTeam => "Contra este equipo",
            Self::BestWinRate => "Mayor winrate",
            Self::Experimental => "Experimental",
            Self::Challenger => "Challenger",
            Self::Pro => "Pro",
        }
    }

    /// Etiqueta que viaja en la recomendación (nombres de página/set).
    /// La principal no lleva etiqueta.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Principal => None,
            Self::VersusTeam => Some("Contra este equipo"),
            Self::BestWinRate => Some("Mayor winrate"),
            Self::Experimental => Some("Experimental"),
            Self::Challenger => Some("Challenger"),
            Self::Pro => Some("Pro"),
        }
    }
}

/// Una opción de build completa, lista para mostrar y aplicar.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildVariant {
    pub id: VariantId,
    pub title: &'static str,
    /// Una línea: cuándo elegirla.
    pub when_es: String,
    pub recommended: bool,
    /// Por qué es la recomendada, en una línea (solo si lo es).
    pub recommend_reason: Option<String>,
    /// Qué cambia respecto a la principal (vacío en la principal).
    pub changes: Vec<String>,
    pub recommendation: Recommendation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantSet {
    pub variants: Vec<BuildVariant>,
    /// Por qué no hay variante «Mayor winrate», para un sitio
    /// secundario de la UI. `None` si la variante existe.
    pub missing_winrate_note: Option<String>,
    /// Por qué no hay variante «Experimental», para el plegable de
    /// fuente. `None` si la variante existe.
    pub missing_off_meta_note: Option<String>,
}

impl VariantSet {
    pub fn recommended(&self) -> &BuildVariant {
        self.variants
            .iter()
            .find(|variant| variant.recommended)
            .unwrap_or(&self.variants[0])
    }

    pub fn get(&self, id: VariantId) -> Option<&BuildVariant> {
        self.variants.iter().find(|variant| variant.id == id)
    }
}

/// Winrate ajustado (shrinkage, prior de 50) de una recomendación con
/// winrate y muestra conocidos.
pub fn adjusted_win_rate(rec: &Recommendation) -> Option<f64> {
    let rate = rec.win_rate?;
    let sample = rec.sample_size? as f64;
    Some((rate * sample + 25.0) / (sample + 50.0))
}

/// ¿La build aplicable difiere de verdad? (runas, hechizos u objetos).
fn build_differs(a: &Recommendation, b: &Recommendation) -> bool {
    a.rune_ids != b.rune_ids
        || a.spell_ids != b.spell_ids
        || a.starter_item_ids != b.starter_item_ids
        || a.purchase_sequence() != b.purchase_sequence()
        || a.situational_item_ids != b.situational_item_ids
}

/// Qué cambia de `variant` respecto a `main`, en frases cortas con
/// nombres de objeto. Vacío si no cambia nada aplicable.
pub fn describe_changes(
    main: &Recommendation,
    variant: &Recommendation,
    item_name_of: impl Fn(i64) -> String,
) -> Vec<String> {
    let mut changes = Vec::new();
    if variant.rune_ids != main.rune_ids {
        let different = variant
            .rune_ids
            .iter()
            .zip(&main.rune_ids)
            .filter(|(a, b)| a != b)
            .count()
            + variant.rune_ids.len().abs_diff(main.rune_ids.len());
        changes.push(format!(
            "página de runas distinta ({different} runa(s) cambian)"
        ));
    }
    if variant.spell_ids != main.spell_ids {
        changes.push("hechizos distintos".to_string());
    }
    if variant.boots() != main.boots() {
        match (main.boots(), variant.boots()) {
            (Some(old), Some(new)) => changes.push(format!(
                "{} en vez de {}",
                item_name_of(new),
                item_name_of(old)
            )),
            (None, Some(new)) => changes.push(format!("botas: {}", item_name_of(new))),
            (Some(old), None) => changes.push(format!("sin {}", item_name_of(old))),
            (None, None) => {}
        }
    }
    let main_core = main.core_without_boots();
    let variant_core = variant.core_without_boots();
    for id in &variant_core {
        if !main_core.contains(id) {
            changes.push(format!("+ {}", item_name_of(*id)));
        }
    }
    for id in &main_core {
        if !variant_core.contains(id) {
            changes.push(format!("− {}", item_name_of(*id)));
        }
    }
    for id in &variant.situational_item_ids {
        if !main.situational_item_ids.contains(id) && !variant_core.contains(id) {
            changes.push(format!("+ {} (situacional)", item_name_of(*id)));
        }
    }
    changes
}

/// Umbrales de la variante Experimental (v0.16), documentados:
/// rara = pick/cuota <15 % o ≤ mitad que la principal comparable,
/// con techo del 35 % para no llamar off-meta a lo habitual;
/// muestra OP.GG n≥1000 (sus poblaciones son enormes) y local n≥50
/// (la misma vara que «Mayor winrate»).
pub const OFF_META_MAX_PICK_RATE: f64 = 0.35;
pub const OFF_META_RARE_PICK_RATE: f64 = 0.15;
pub const OFF_META_OPGG_MIN_SAMPLE: u64 = 1000;
pub const OFF_META_LOCAL_MIN_SAMPLE: u64 = 50;

/// Muestra mínima de la variante Challenger (v0.17): por debajo, la
/// build de ese tier es ruido de unas pocas partidas.
pub const CHALLENGER_MIN_SAMPLE: u64 = 100;

fn off_meta_is_rare(candidate: &OffMetaCandidate) -> bool {
    let Some(pick) = candidate.pick_rate else {
        return false;
    };
    pick < OFF_META_MAX_PICK_RATE
        && (pick < OFF_META_RARE_PICK_RATE
            || candidate
                .principal_pick_rate
                .map(|principal| pick <= principal / 2.0)
                .unwrap_or(false))
}

fn off_meta_min_sample(candidate: &OffMetaCandidate) -> u64 {
    if candidate.source.is_local() {
        OFF_META_LOCAL_MIN_SAMPLE
    } else {
        OFF_META_OPGG_MIN_SAMPLE
    }
}

/// Aplica el cambio que la candidata sostiene sobre la principal.
/// `None` si no cambia nada aplicable (ya es lo que llevas).
fn apply_off_meta(main: &Recommendation, candidate: &OffMetaCandidate) -> Option<Recommendation> {
    let mut rec = main.clone();
    if let Some(starter) = candidate.starter_item_id {
        // Inicio alternativo (Coachless): sustituye el primer objeto
        // inicial y conserva pociones/centinelas de la principal.
        if rec.starter_item_ids.first() == Some(&starter) {
            return None;
        }
        if let Some(first) = rec.starter_item_ids.first_mut() {
            *first = starter;
        } else {
            rec.starter_item_ids = vec![starter];
        }
    } else if !candidate.spell_ids.is_empty() {
        if rec.spell_ids == candidate.spell_ids {
            return None;
        }
        rec.spell_ids = candidate.spell_ids.clone();
    } else if candidate.rune_ids.len() == 9 {
        rec.rune_ids = candidate.rune_ids.clone();
        if let Some(style) = candidate.primary_style_id {
            rec.primary_style_id = style;
        }
        if let Some(style) = candidate.sub_style_id {
            rec.sub_style_id = style;
        }
    } else if candidate.core_item_ids.len() == 1 {
        // Primer objeto alternativo: sustituye el primero del núcleo
        // y conserva el resto de la principal.
        let item = candidate.core_item_ids[0];
        if is_boots(item) {
            rec.boots_item_id = Some(item);
        } else if let Some(first) = rec.core_item_ids.first_mut() {
            *first = item;
        } else {
            rec.core_item_ids = vec![item];
        }
        rec.situational_item_ids.retain(|id| *id != item);
    } else if !candidate.core_item_ids.is_empty() {
        rec.core_item_ids = candidate.core_item_ids.clone();
        rec.purchase_order_ids = Vec::new();
        let core = rec.core_without_boots();
        let boots = rec.boots();
        rec.situational_item_ids
            .retain(|id| !core.contains(id) && Some(*id) != boots);
    } else {
        let item = candidate.item_id?;
        if is_boots(item) {
            // Botas alternativas (Coachless): ocupan el hueco de botas.
            if rec.boots() == Some(item) {
                return None;
            }
            rec.boots_item_id = Some(item);
            rec.purchase_order_ids = Vec::new();
            rec.situational_item_ids.retain(|id| *id != item);
            rec.normalize_purchase_order();
            if !build_differs(main, &rec) {
                return None;
            }
            rec.sample_size = Some(candidate.sample_size);
            rec.win_rate = Some(candidate.win_rate);
            rec.source = candidate.source;
            rec.coachless_url = candidate.source_url.clone();
            rec.off_meta_candidates = Vec::new();
            return Some(rec);
        }
        if rec.core_without_boots().contains(&item) {
            return None;
        }
        match candidate.slot {
            // Alternativa de hueco OP.GG (v0.17): ocupa su hueco de
            // compra. Si el núcleo principal no llega a ese hueco
            // (suele traer tres objetos), se añade como siguiente
            // objeto; si llega, sustituye el de esa posición.
            Some(slot) => {
                let index = usize::from(slot.saturating_sub(1));
                let mut core = rec.core_without_boots();
                if index < core.len() {
                    core[index] = item;
                } else {
                    core.push(item);
                }
                rec.core_item_ids = core;
                rec.purchase_order_ids = Vec::new();
            }
            // Objeto final raro de tu bracket: entra en el núcleo en
            // lugar del último objeto principal.
            None => {
                if let Some(last) = rec.core_item_ids.last_mut() {
                    *last = item;
                } else {
                    rec.core_item_ids = vec![item];
                }
            }
        }
        rec.situational_item_ids.retain(|id| *id != item);
    }
    rec.normalize_purchase_order();
    if !build_differs(main, &rec) {
        return None;
    }
    rec.sample_size = Some(candidate.sample_size);
    rec.win_rate = Some(candidate.win_rate);
    rec.source = candidate.source;
    rec.coachless_url = candidate.source_url.clone();
    rec.off_meta_candidates = Vec::new();
    Some(rec)
}

fn off_meta_source_label(candidate: &OffMetaCandidate) -> &'static str {
    match candidate.source {
        crate::model::RecommendationSource::Local => "tu bracket (colector local)",
        crate::model::RecommendationSource::Coachless => "Coachless.gg (WPA, Emerald+)",
        _ => "OP.GG",
    }
}

/// ¿La candidata rinde según la métrica de su fuente? Coachless
/// manda por WPA (positivo claro y mejor que la principal del
/// hueco); el resto, por winrate ajustado contra la referencia.
fn off_meta_performs(candidate: &OffMetaCandidate, main_adjusted: Option<f64>) -> bool {
    if let Some(wpa) = candidate.wpa {
        return wpa >= crate::coachless::COACHLESS_MIN_WPA
            && candidate
                .principal_wpa
                .map(|principal| wpa >= principal + crate::coachless::COACHLESS_MIN_WPA_EDGE)
                .unwrap_or(true);
    }
    match candidate.principal_adjusted_win_rate.or(main_adjusted) {
        Some(reference) => candidate.adjusted_win_rate() >= reference - 1e-9,
        None => candidate.adjusted_win_rate() >= 0.5,
    }
}

fn off_meta_figures(candidate: &OffMetaCandidate) -> String {
    if let (Some(wpa), Some(pick)) = (candidate.wpa, candidate.pick_rate) {
        return format!(
            "jugada en el {:.1}% · WPA {:+.2} · {:.1}% WR · n={}",
            pick * 100.0,
            wpa,
            candidate.win_rate * 100.0,
            candidate.sample_size
        );
    }
    match candidate.pick_rate {
        Some(pick) => format!(
            "jugada en el {:.1}% · {:.1}% WR · n={}",
            pick * 100.0,
            candidate.win_rate * 100.0,
            candidate.sample_size
        ),
        None => format!(
            "{:.1}% WR · n={}",
            candidate.win_rate * 100.0,
            candidate.sample_size
        ),
    }
}

/// Construye las variantes desde el bundle y el draft visible.
///
/// `enemy` es la composición enemiga visible (vacía si aún no hay
/// picks o no hay selección); `item_name_of`/`is_item` vienen de
/// Data Dragon. No hace red: todo sale del bundle ya obtenido.
pub fn build_variants(
    bundle: &RecommendationBundle,
    own_profile: Option<&ChampionProfile>,
    enemy: &TeamComposition,
    pro: Option<&Recommendation>,
    champion_name_of: impl Fn(i64) -> String,
    item_name_of: impl Fn(i64) -> String,
    is_item: impl Fn(i64) -> bool,
) -> VariantSet {
    let main = &bundle.main;
    let mut variants = vec![BuildVariant {
        id: VariantId::Principal,
        title: VariantId::Principal.title_es(),
        when_es: format!(
            "La habitual: {}",
            if main.source.is_local() {
                "tu colector local"
            } else {
                "OP.GG"
            }
        ),
        recommended: true,
        recommend_reason: None,
        changes: Vec::new(),
        recommendation: main.clone(),
    }];

    // Contra este equipo: solo con enemigos visibles y ajuste real.
    let plan = situational_plan(main, own_profile, enemy, &champion_name_of, &is_item);
    if let Some(plan) = plan {
        let mut rec = plan.variant;
        rec.variant_label = VariantId::VersusTeam.label().map(str::to_string);
        let changes = describe_changes(main, &rec, &item_name_of);
        if !changes.is_empty() {
            // La recomendada pasa a ser la adaptada, con el motivo del
            // primer ajuste en una línea.
            variants[0].recommended = false;
            let reason = plan
                .adjustments
                .first()
                .map(|adjustment| adjustment.reason.clone());
            variants.push(BuildVariant {
                id: VariantId::VersusTeam,
                title: VariantId::VersusTeam.title_es(),
                when_es: "Adaptada a la composición rival visible".to_string(),
                recommended: true,
                recommend_reason: reason,
                changes,
                recommendation: rec,
            });
        }
    }

    // Mayor winrate: candidatos reales (alternativa local del colector
    // y, si el contraste es local, el propio contraste). Debe diferir
    // de la principal, tener muestra suficiente y ganar en winrate
    // ajustado. Sin candidato cualificado, no aparece.
    let main_adjusted = adjusted_win_rate(main);
    let mut candidates: Vec<&Recommendation> = Vec::new();
    if let Some(alternative) = &bundle.winrate_alternative {
        candidates.push(alternative);
    }
    if let Some(contrast) = &bundle.contrast {
        if contrast.source.is_local() {
            candidates.push(contrast);
        }
    }
    let qualified = candidates
        .into_iter()
        .filter(|candidate| {
            candidate.sample_size.unwrap_or(0) >= WINRATE_VARIANT_MIN_SAMPLE
                && build_differs(main, candidate)
                && match (adjusted_win_rate(candidate), main_adjusted) {
                    (Some(candidate_rate), Some(main_rate)) => candidate_rate > main_rate,
                    (Some(_), None) => true,
                    _ => false,
                }
        })
        .max_by(|a, b| {
            adjusted_win_rate(a)
                .unwrap_or(0.0)
                .partial_cmp(&adjusted_win_rate(b).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

    let missing_winrate_note = match qualified {
        Some(candidate) => {
            let mut rec = candidate.clone();
            rec.variant_label = VariantId::BestWinRate.label().map(str::to_string);
            let changes = describe_changes(main, &rec, &item_name_of);
            variants.push(BuildVariant {
                id: VariantId::BestWinRate,
                title: VariantId::BestWinRate.title_es(),
                when_es: "La página local con mejor winrate ajustado".to_string(),
                recommended: false,
                recommend_reason: None,
                changes,
                recommendation: rec,
            });
            None
        }
        None => Some(
            "Sin variante de mayor winrate: aún no hay muestra local suficiente \
             (el colector la construirá con tus partidas del parche)."
                .to_string(),
        ),
    };

    // Experimental (v0.16): off-meta desde los datos. Candidatas de
    // la principal y del contraste (cada una etiquetada con su
    // fuente); cualifica la rara con muestra y winrate ajustado
    // igual o mejor que la principal. Si OP.GG y tu bracket dan
    // candidata, manda la de mayor muestra y la otra se menciona.
    // Nunca recomendada: es para probar, no para el auto-aplicar.
    let mut off_meta_candidates: Vec<&OffMetaCandidate> = main.off_meta_candidates.iter().collect();
    if let Some(contrast) = &bundle.contrast {
        off_meta_candidates.extend(contrast.off_meta_candidates.iter());
    }
    let mut qualified_off_meta: Vec<(&OffMetaCandidate, Recommendation)> = off_meta_candidates
        .into_iter()
        .filter(|candidate| {
            candidate.sample_size >= off_meta_min_sample(candidate)
                && off_meta_is_rare(candidate)
                && off_meta_performs(candidate, main_adjusted)
        })
        .filter_map(|candidate| apply_off_meta(main, candidate).map(|rec| (candidate, rec)))
        .collect();
    // Mayor muestra primero; desempate por winrate ajustado.
    qualified_off_meta.sort_by(|a, b| {
        b.0.sample_size.cmp(&a.0.sample_size).then_with(|| {
            b.0.adjusted_win_rate()
                .partial_cmp(&a.0.adjusted_win_rate())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    let missing_off_meta_note = if qualified_off_meta.is_empty() {
        Some(
            "Sin variante Experimental: sin off-meta con muestra suficiente \
             (poco jugada y rindiendo en OP.GG, en Coachless o en tu bracket)."
                .to_string(),
        )
    } else {
        let (candidate, mut rec) = qualified_off_meta.remove(0);
        let rest = &qualified_off_meta;
        {
            rec.variant_label = VariantId::Experimental.label().map(str::to_string);
            let mixed = if candidate.source != main.source {
                format!(
                    " El cambio viene de {}; el resto es la principal.",
                    off_meta_source_label(candidate)
                )
            } else {
                String::new()
            };
            rec.source_note = Some(format!(
                "Off-meta de {}: {} ({}). Criterio: poco jugada \
                 (<15% o mitad que la principal) y rindiendo según su \
                 fuente (winrate ajustado o WPA de Coachless).{mixed}",
                off_meta_source_label(candidate),
                candidate.detail,
                off_meta_figures(candidate)
            ));
            let mut when_es = format!(
                "Para probar: {} de {}, {}.",
                candidate.detail,
                off_meta_source_label(candidate),
                off_meta_figures(candidate)
            );
            // La otra fuente también tenía candidata: se menciona,
            // no se mezcla en esta build.
            if let Some((other, _)) = rest
                .iter()
                .find(|(other, _)| other.source != candidate.source)
            {
                when_es.push_str(&format!(
                    " También hay candidata de {} ({}, {}), no elegida por menor muestra.",
                    off_meta_source_label(other),
                    other.detail,
                    off_meta_figures(other)
                ));
            }
            let changes = describe_changes(main, &rec, &item_name_of);
            variants.push(BuildVariant {
                id: VariantId::Experimental,
                title: VariantId::Experimental.title_es(),
                when_es,
                recommended: false,
                recommend_reason: None,
                changes,
                recommendation: rec,
            });
            None
        }
    };

    // Challenger (v0.17): la build que OP.GG agrega solo de
    // Challenger. Muestra mínima porque en campeones poco jugados
    // ese tier puede tener un puñado de partidas (Warwick jungla:
    // core con play=2 al verificarlo) y eso no es una build, es
    // ruido. Nunca recomendada automática: es para probar, esté tu
    // bracket donde esté.
    if let Some(challenger) = &bundle.challenger {
        if challenger.sample_size.unwrap_or(0) >= CHALLENGER_MIN_SAMPLE
            && build_differs(main, challenger)
        {
            let mut rec = challenger.clone();
            rec.variant_label = VariantId::Challenger.label().map(str::to_string);
            rec.off_meta_candidates = Vec::new();
            let figures = match (rec.win_rate, rec.sample_size) {
                (Some(rate), Some(n)) => format!("{:.1}% WR · n={n}", rate * 100.0),
                (_, Some(n)) => format!("n={n}"),
                _ => "sin muestra publicada".to_string(),
            };
            rec.source_note = Some(format!(
                "Build de Challenger según OP.GG ({figures}), frente a la \
                 principal de todos los tiers. Para probar: en tu bracket \
                 puede no rendir igual."
            ));
            let changes = describe_changes(main, &rec, &item_name_of);
            variants.push(BuildVariant {
                id: VariantId::Challenger,
                title: VariantId::Challenger.title_es(),
                when_es: format!("Lo que construyen los Challenger: {figures}. Para probar."),
                recommended: false,
                recommend_reason: None,
                changes,
                recommendation: rec,
            });
        }
    }

    // Pro: solo si Leaguepedia dio una build completa y reciente
    // (la cualificación vive en leaguepedia::build_pro_recommendation)
    // y difiere de la principal. Nunca es la recomendada automática:
    // el draft manda (Contra este equipo) o la Principal.
    if let Some(pro) = pro {
        if build_differs(main, pro) {
            let mut rec = pro.clone();
            rec.variant_label = VariantId::Pro.label().map(str::to_string);
            let changes = describe_changes(main, &rec, &item_name_of);
            variants.push(BuildVariant {
                id: VariantId::Pro,
                title: VariantId::Pro.title_es(),
                when_es: "Lo que se juega en competición profesional".to_string(),
                recommended: false,
                recommend_reason: None,
                changes,
                recommendation: rec,
            });
        }
    }

    VariantSet {
        variants,
        missing_winrate_note,
        missing_off_meta_note,
    }
}

/// Clave de una aplicación: campeón+rol+modo+fuente+variante.
pub type ApplyKey = (i64, Role, RankedMode, String, VariantId);

pub fn apply_key(rec: &Recommendation, variant: VariantId) -> ApplyKey {
    (
        rec.champion_id,
        rec.role,
        rec.mode,
        rec.source.label_es().to_string(),
        variant,
    )
}

/// Decisión pura del auto-aplicar con variantes (v0.8):
///
/// - aplica la variante **recomendada**, no la última tocada si el
///   draft cambió;
/// - una vez por clave (campeón+rol+modo+fuente+variante);
/// - si el usuario ya aplicó a mano en esta selección
///   (`manual_applied` con el mismo campeón/rol/modo), el automático
///   no sobrescribe su elección aunque cambie la recomendada.
pub fn auto_apply_variant(
    set: &VariantSet,
    auto_applied: Option<&ApplyKey>,
    manual_applied: Option<&ApplyKey>,
) -> Option<VariantId> {
    let recommended = set.recommended();
    let key = apply_key(&recommended.recommendation, recommended.id);
    if let Some(manual) = manual_applied {
        if manual.0 == key.0 && manual.1 == key.1 && manual.2 == key.2 {
            return None;
        }
    }
    if auto_applied == Some(&key) {
        return None;
    }
    Some(recommended.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::analyze_composition;
    use crate::model::RecommendationSource;

    fn rec(source: RecommendationSource, win_rate: f64, sample: u64) -> Recommendation {
        Recommendation {
            champion_id: 19,
            champion_name: "Warwick".into(),
            role: Role::Jungle,
            source,
            patch: Some("16.24".into()),
            win_rate: Some(win_rate),
            sample_size: Some(sample),
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            spell_ids: vec![4, 11],
            starter_item_ids: vec![1102],
            core_item_ids: vec![6631, 3153, 6333],
            boots_item_id: Some(3111),
            purchase_order_ids: vec![6631, 3111, 3153, 6333],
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

    fn bundle(main: Recommendation) -> RecommendationBundle {
        RecommendationBundle {
            main,
            contrast: None,
            winrate_alternative: None,
            challenger: None,
            decision_note: String::new(),
        }
    }

    fn profile(tags: &[&str], attack: i64, magic: i64, defense: i64) -> ChampionProfile {
        ChampionProfile {
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            attack,
            magic,
            defense,
        }
    }

    fn physical_enemy() -> TeamComposition {
        // Físico con curación (Darius): botas de armadura + anti-curación.
        analyze_composition(&[266, 145, 64, 122, 90], |id| match id {
            266 => Some(profile(&["Fighter"], 9, 1, 4)),
            145 => Some(profile(&["Marksman"], 9, 2, 5)),
            64 => Some(profile(&["Fighter"], 8, 3, 5)),
            122 => Some(profile(&["Fighter", "Tank"], 8, 2, 5)),
            90 => Some(profile(&["Mage"], 2, 9, 2)),
            _ => None,
        })
    }

    fn build(bundle: &RecommendationBundle, enemy: &TeamComposition) -> VariantSet {
        let own = profile(&["Fighter", "Tank"], 7, 3, 6);
        build_variants(
            bundle,
            Some(&own),
            enemy,
            None,
            |id| format!("C{id}"),
            |id| format!("Objeto {id}"),
            |_| true,
        )
    }

    #[test]
    fn only_principal_without_enemies_or_local_sample() {
        let set = build(
            &bundle(rec(RecommendationSource::Opgg, 0.51, 100_000)),
            &TeamComposition::default(),
        );
        assert_eq!(set.variants.len(), 1);
        assert_eq!(set.recommended().id, VariantId::Principal);
        assert!(set
            .missing_winrate_note
            .as_deref()
            .unwrap()
            .contains("muestra local"));
    }

    #[test]
    fn versus_team_appears_and_is_recommended_with_reason() {
        let set = build(
            &bundle(rec(RecommendationSource::Opgg, 0.51, 100_000)),
            &physical_enemy(),
        );
        let versus = set.get(VariantId::VersusTeam).expect("variante VS");
        assert!(versus.recommended);
        assert_eq!(set.recommended().id, VariantId::VersusTeam);
        assert!(versus
            .recommend_reason
            .as_deref()
            .unwrap()
            .contains("físico"));
        assert_eq!(
            versus.recommendation.variant_label.as_deref(),
            Some("Contra este equipo")
        );
        // Cambios legibles: botas sustituidas y anti-curación añadida.
        assert!(versus
            .changes
            .iter()
            .any(|change| change.contains("Objeto 3047 en vez de Objeto 3111")));
        assert!(versus
            .changes
            .iter()
            .any(|change| change.contains("situacional")));
        assert!(!set.get(VariantId::Principal).unwrap().recommended);
    }

    #[test]
    fn versus_team_absent_when_no_adjustment_applies() {
        // Equilibrado, sin curación/supresión/tanques: nada que adaptar.
        let enemy = analyze_composition(&[64, 103, 145], |id| match id {
            64 => Some(profile(&["Fighter"], 8, 3, 5)),
            103 => Some(profile(&["Mage"], 3, 8, 4)),
            145 => Some(profile(&["Marksman"], 8, 3, 5)),
            _ => None,
        });
        let set = build(&bundle(rec(RecommendationSource::Opgg, 0.51, 1000)), &enemy);
        assert!(set.get(VariantId::VersusTeam).is_none());
        assert_eq!(set.recommended().id, VariantId::Principal);
    }

    #[test]
    fn best_winrate_needs_sample_difference_and_better_adjusted() {
        let main = rec(RecommendationSource::Opgg, 0.51, 100_000);

        // Alternativa local con muestra y mejor WR ajustado: entra.
        let mut alternative = rec(RecommendationSource::Local, 0.56, 300);
        alternative.rune_ids[0] = 8010;
        let mut with_alt = bundle(main.clone());
        with_alt.winrate_alternative = Some(alternative.clone());
        let set = build(&with_alt, &TeamComposition::default());
        let best = set.get(VariantId::BestWinRate).expect("variante WR");
        assert_eq!(best.recommendation.sample_size, Some(300));
        assert!(best.changes.iter().any(|c| c.contains("runas")));
        assert!(set.missing_winrate_note.is_none());
        // Sin enemigos, la recomendada sigue siendo la principal.
        assert_eq!(set.recommended().id, VariantId::Principal);

        // Muestra insuficiente: fuera.
        let mut small = alternative.clone();
        small.sample_size = Some(49);
        let mut with_small = bundle(main.clone());
        with_small.winrate_alternative = Some(small);
        assert!(build(&with_small, &TeamComposition::default())
            .get(VariantId::BestWinRate)
            .is_none());

        // Idéntica a la principal: fuera (no es una opción distinta).
        let mut same = alternative.clone();
        same.rune_ids = main.rune_ids.clone();
        let mut with_same = bundle(main.clone());
        with_same.winrate_alternative = Some(same);
        assert!(build(&with_same, &TeamComposition::default())
            .get(VariantId::BestWinRate)
            .is_none());

        // Peor winrate ajustado: fuera.
        let mut worse = alternative;
        worse.win_rate = Some(0.48);
        let mut with_worse = bundle(main);
        with_worse.winrate_alternative = Some(worse);
        assert!(build(&with_worse, &TeamComposition::default())
            .get(VariantId::BestWinRate)
            .is_none());
    }

    #[test]
    fn local_contrast_can_be_best_winrate() {
        let mut contrast = rec(RecommendationSource::Local, 0.57, 200);
        contrast.core_item_ids = vec![6631, 3153, 3065];
        contrast.purchase_order_ids = vec![6631, 3111, 3153, 3065];
        let mut bundle = bundle(rec(RecommendationSource::Opgg, 0.51, 100_000));
        bundle.contrast = Some(contrast);
        let set = build(&bundle, &TeamComposition::default());
        assert!(set.get(VariantId::BestWinRate).is_some());
    }

    #[test]
    fn pro_variant_only_when_different_and_never_auto_recommended() {
        let bundle = bundle(rec(RecommendationSource::Opgg, 0.51, 100_000));
        let own = profile(&["Fighter", "Tank"], 7, 3, 6);
        let mut pro = rec(crate::model::RecommendationSource::Pro, 0.75, 4);
        pro.core_item_ids = vec![6631, 3153, 3065];
        pro.purchase_order_ids = vec![6631, 3111, 3153, 3065];
        let set = build_variants(
            &bundle,
            Some(&own),
            &TeamComposition::default(),
            Some(&pro),
            |id| format!("C{id}"),
            |id| format!("Objeto {id}"),
            |_| true,
        );
        let pro_variant = set.get(VariantId::Pro).expect("variante Pro");
        assert!(!pro_variant.recommended);
        assert_eq!(set.recommended().id, VariantId::Principal);
        assert_eq!(
            pro_variant.recommendation.variant_label.as_deref(),
            Some("Pro")
        );

        // Idéntica a la principal: no es una opción distinta.
        let same = rec(crate::model::RecommendationSource::Pro, 0.75, 4);
        let set = build_variants(
            &bundle,
            Some(&own),
            &TeamComposition::default(),
            Some(&same),
            |id| format!("C{id}"),
            |id| format!("Objeto {id}"),
            |_| true,
        );
        assert!(set.get(VariantId::Pro).is_none());
    }

    fn off_meta_candidate(
        source: RecommendationSource,
        pick: f64,
        sample: u64,
        win_rate: f64,
    ) -> OffMetaCandidate {
        OffMetaCandidate {
            source,
            detail: "página de runas poco jugada en OP.GG".into(),
            pick_rate: Some(pick),
            principal_pick_rate: Some(0.5),
            sample_size: sample,
            win_rate,
            primary_style_id: Some(8000),
            sub_style_id: Some(8200),
            rune_ids: vec![8010, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            core_item_ids: Vec::new(),
            item_id: None,
            slot: None,
            principal_adjusted_win_rate: None,
            wpa: None,
            principal_wpa: None,
            starter_item_id: None,
            spell_ids: Vec::new(),
            source_url: None,
        }
    }

    #[test]
    fn experimental_rare_and_performing_enters_never_recommended() {
        let mut main = rec(RecommendationSource::Opgg, 0.51, 100_000);
        main.off_meta_candidates = vec![off_meta_candidate(
            RecommendationSource::Opgg,
            0.07,
            1500,
            0.53,
        )];
        let set = build(&bundle(main), &TeamComposition::default());
        let exp = set.get(VariantId::Experimental).expect("variante EXP");
        assert!(!exp.recommended);
        assert_eq!(set.recommended().id, VariantId::Principal);
        assert_eq!(
            exp.recommendation.variant_label.as_deref(),
            Some("Experimental")
        );
        assert_eq!(exp.recommendation.rune_ids[0], 8010);
        assert_eq!(exp.recommendation.sample_size, Some(1500));
        assert!(exp.when_es.contains("7.0%"), "{}", exp.when_es);
        assert!(exp.when_es.contains("n=1500"), "{}", exp.when_es);
        assert!(set.missing_off_meta_note.is_none());
        // El auto-aplicar jamás la elige: aplica la principal.
        assert_eq!(
            auto_apply_variant(&set, None, None),
            Some(VariantId::Principal)
        );
    }

    #[test]
    fn experimental_absent_without_rare_performing_sample() {
        // Rara pero no rinde.
        let mut main = rec(RecommendationSource::Opgg, 0.51, 100_000);
        main.off_meta_candidates = vec![off_meta_candidate(
            RecommendationSource::Opgg,
            0.07,
            1500,
            0.48,
        )];
        let set = build(&bundle(main.clone()), &TeamComposition::default());
        assert!(set.get(VariantId::Experimental).is_none());
        assert!(set
            .missing_off_meta_note
            .as_deref()
            .unwrap()
            .contains("sin off-meta con muestra suficiente"));

        // Rinde pero muestra OP.GG insuficiente.
        main.off_meta_candidates = vec![off_meta_candidate(
            RecommendationSource::Opgg,
            0.07,
            999,
            0.56,
        )];
        assert!(build(&bundle(main.clone()), &TeamComposition::default())
            .get(VariantId::Experimental)
            .is_none());

        // Rinde pero no es rara (pick alto, más de la mitad que la principal).
        main.off_meta_candidates = vec![off_meta_candidate(
            RecommendationSource::Opgg,
            0.40,
            5000,
            0.56,
        )];
        assert!(build(&bundle(main), &TeamComposition::default())
            .get(VariantId::Experimental)
            .is_none());
    }

    #[test]
    fn experimental_bigger_sample_wins_and_other_source_is_mentioned() {
        // OP.GG y tu bracket dan candidata: manda la de mayor muestra
        // (OP.GG) y la local se menciona sin mezclarse en la build.
        let mut main = rec(RecommendationSource::Opgg, 0.51, 100_000);
        main.off_meta_candidates = vec![off_meta_candidate(
            RecommendationSource::Opgg,
            0.07,
            1500,
            0.53,
        )];
        let mut contrast = rec(RecommendationSource::Local, 0.52, 800);
        let mut local_candidate = off_meta_candidate(RecommendationSource::Local, 0.08, 80, 0.56);
        local_candidate.detail = "página de runas poco frecuente en tu bracket".into();
        local_candidate.rune_ids[0] = 8005;
        contrast.off_meta_candidates = vec![local_candidate];
        let mut bundle = bundle(main);
        bundle.contrast = Some(contrast);
        let set = build(&bundle, &TeamComposition::default());
        let exp = set.get(VariantId::Experimental).expect("variante EXP");
        assert_eq!(exp.recommendation.rune_ids[0], 8010);
        assert!(exp.when_es.contains("tu bracket"), "{}", exp.when_es);
        assert!(exp.when_es.contains("menor muestra"), "{}", exp.when_es);
    }

    #[test]
    fn experimental_local_item_replaces_last_core() {
        let mut main = rec(RecommendationSource::Local, 0.51, 800);
        main.off_meta_candidates = vec![OffMetaCandidate {
            source: RecommendationSource::Local,
            detail: "objeto final poco frecuente en tu bracket".into(),
            pick_rate: Some(0.06),
            principal_pick_rate: Some(0.9),
            sample_size: 60,
            win_rate: 0.57,
            primary_style_id: None,
            sub_style_id: None,
            rune_ids: Vec::new(),
            core_item_ids: Vec::new(),
            item_id: Some(3065),
            slot: None,
            principal_adjusted_win_rate: None,
            wpa: None,
            principal_wpa: None,
            starter_item_id: None,
            spell_ids: Vec::new(),
            source_url: None,
        }];
        let set = build(&bundle(main), &TeamComposition::default());
        let exp = set.get(VariantId::Experimental).expect("variante EXP");
        assert_eq!(exp.recommendation.core_item_ids, vec![6631, 3153, 3065]);
        assert!(exp.when_es.contains("tu bracket"), "{}", exp.when_es);
    }

    #[test]
    fn experimental_from_opgg_slot_works_without_collector_or_draft() {
        // Selector manual: sin draft ni colector, la alternativa de
        // cuarto objeto de OP.GG basta. Cualifica contra la opción
        // principal de su hueco (0.55 ajustado), aunque el winrate
        // global de la principal sea mayor.
        let mut main = rec(RecommendationSource::Opgg, 0.60, 100_000);
        main.off_meta_candidates = vec![OffMetaCandidate {
            source: RecommendationSource::Opgg,
            detail: "cuarto objeto poco jugado en OP.GG".into(),
            pick_rate: Some(0.08),
            principal_pick_rate: Some(0.26),
            sample_size: 2000,
            win_rate: 0.60,
            primary_style_id: None,
            sub_style_id: None,
            rune_ids: Vec::new(),
            core_item_ids: Vec::new(),
            item_id: Some(3089),
            slot: Some(4),
            principal_adjusted_win_rate: Some(0.55),
            wpa: None,
            principal_wpa: None,
            starter_item_id: None,
            spell_ids: Vec::new(),
            source_url: None,
        }];
        let set = build(&bundle(main.clone()), &TeamComposition::default());
        let exp = set
            .get(VariantId::Experimental)
            .expect("variante EXP de hueco");
        // El núcleo principal trae tres objetos: el cuarto se añade.
        assert_eq!(
            exp.recommendation.core_item_ids,
            vec![6631, 3153, 6333, 3089]
        );
        assert!(exp.when_es.contains("cuarto objeto"), "{}", exp.when_es);
        assert!(!exp.recommended);

        // Si no iguala a la principal de su hueco, no entra aunque
        // supere el winrate global.
        main.off_meta_candidates[0].principal_adjusted_win_rate = Some(0.62);
        let set = build(&bundle(main), &TeamComposition::default());
        assert!(set.get(VariantId::Experimental).is_none());
    }

    #[test]
    fn experimental_from_coachless_wpa_competes_by_sample() {
        // Coachless (v0.18): segundo objeto raro con WPA +1,62 frente
        // a +0,15 de la principal del hueco, n=1416. Gana a la
        // candidata OP.GG de menor muestra y la menciona sin mezclar.
        let mut main = rec(RecommendationSource::Opgg, 0.51, 100_000);
        main.off_meta_candidates = vec![
            off_meta_candidate(RecommendationSource::Opgg, 0.07, 1200, 0.53),
            OffMetaCandidate {
                source: RecommendationSource::Coachless,
                detail: "Objeto 2510 como segundo objeto poco jugado".into(),
                pick_rate: Some(0.0124),
                principal_pick_rate: Some(0.3941),
                sample_size: 1416,
                win_rate: 0.5619,
                primary_style_id: None,
                sub_style_id: None,
                rune_ids: Vec::new(),
                core_item_ids: Vec::new(),
                item_id: Some(2510),
                slot: Some(2),
                principal_adjusted_win_rate: None,
                wpa: Some(1.616),
                principal_wpa: Some(0.153),
                starter_item_id: None,
                spell_ids: Vec::new(),
                source_url: Some("https://coachless.gg/builds/warwick?role=jungle".into()),
            },
        ];
        let set = build(&bundle(main.clone()), &TeamComposition::default());
        let exp = set.get(VariantId::Experimental).expect("variante EXP");
        assert!(!exp.recommended);
        assert_eq!(exp.recommendation.core_item_ids, vec![6631, 2510, 6333]);
        assert_eq!(exp.recommendation.source, RecommendationSource::Coachless);
        assert!(exp.when_es.contains("Coachless"), "{}", exp.when_es);
        assert!(exp.when_es.contains("WPA +1.62"), "{}", exp.when_es);
        assert!(exp.when_es.contains("OP.GG"), "{}", exp.when_es);
        assert_eq!(
            exp.recommendation.coachless_url.as_deref(),
            Some("https://coachless.gg/builds/warwick?role=jungle")
        );
        // WPA que no supera a la principal del hueco: fuera, aunque
        // el winrate observado sea alto.
        main.off_meta_candidates[1].principal_wpa = Some(1.5);
        main.off_meta_candidates.remove(0);
        let set = build(&bundle(main), &TeamComposition::default());
        assert!(set.get(VariantId::Experimental).is_none());
    }

    #[test]
    fn challenger_variant_differs_equal_and_small_sample() {
        // Difiere y con muestra: entra, nunca recomendada.
        let mut bundle = bundle(rec(RecommendationSource::Opgg, 0.51, 100_000));
        let mut challenger = rec(RecommendationSource::Opgg, 0.54, 850);
        challenger.core_item_ids = vec![6631, 3053, 3153];
        challenger.purchase_order_ids = vec![6631, 3111, 3053, 3153];
        bundle.challenger = Some(challenger.clone());
        let set = build(&bundle, &TeamComposition::default());
        let ch = set.get(VariantId::Challenger).expect("variante Challenger");
        assert!(!ch.recommended);
        assert_eq!(set.recommended().id, VariantId::Principal);
        assert_eq!(
            ch.recommendation.variant_label.as_deref(),
            Some("Challenger")
        );
        assert!(ch.when_es.contains("n=850"), "{}", ch.when_es);
        assert_eq!(
            auto_apply_variant(&set, None, None),
            Some(VariantId::Principal)
        );

        // Igual que la principal: no es una opción distinta.
        bundle.challenger = Some(rec(RecommendationSource::Opgg, 0.54, 850));
        assert!(build(&bundle, &TeamComposition::default())
            .get(VariantId::Challenger)
            .is_none());

        // Muestra diminuta (el caso real Warwick): ruido, fuera.
        challenger.sample_size = Some(16);
        bundle.challenger = Some(challenger);
        assert!(build(&bundle, &TeamComposition::default())
            .get(VariantId::Challenger)
            .is_none());

        // Sin datos Challenger: no aparece y no se inventa.
        bundle.challenger = None;
        assert!(build(&bundle, &TeamComposition::default())
            .get(VariantId::Challenger)
            .is_none());
    }

    #[test]
    fn auto_apply_picks_recommended_once_and_respects_manual() {
        let set = build(
            &bundle(rec(RecommendationSource::Opgg, 0.51, 100_000)),
            &physical_enemy(),
        );
        // Aplica la recomendada (VS), no la principal.
        assert_eq!(
            auto_apply_variant(&set, None, None),
            Some(VariantId::VersusTeam)
        );
        // Ya auto-aplicada esa clave: no repite.
        let versus = set.get(VariantId::VersusTeam).unwrap();
        let key = apply_key(&versus.recommendation, VariantId::VersusTeam);
        assert_eq!(auto_apply_variant(&set, Some(&key), None), None);
        // El usuario aplicó la principal a mano: el auto no sobrescribe
        // aunque la recomendada sea otra.
        let principal = set.get(VariantId::Principal).unwrap();
        let manual = apply_key(&principal.recommendation, VariantId::Principal);
        assert_eq!(auto_apply_variant(&set, None, Some(&manual)), None);
        // Una aplicación manual de otro campeón no bloquea esta selección.
        let mut other = manual.clone();
        other.0 = 103;
        assert_eq!(
            auto_apply_variant(&set, None, Some(&other)),
            Some(VariantId::VersusTeam)
        );
    }
}
