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
//!
//! La recomendada es «Contra este equipo» cuando el draft la
//! justifica (hay ajuste situacional con motivo); sin enemigos
//! visibles, la Principal. Todo puro y testeable.

use crate::datadragon::ChampionProfile;
use crate::draft::{situational_plan, TeamComposition};
use crate::model::{RankedMode, Recommendation, Role};
use crate::provider::RecommendationBundle;
use crate::store::WINRATE_VARIANT_MIN_SAMPLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VariantId {
    Principal,
    VersusTeam,
    BestWinRate,
    Pro,
}

impl VariantId {
    pub fn title_es(self) -> &'static str {
        match self {
            Self::Principal => "Principal",
            Self::VersusTeam => "Contra este equipo",
            Self::BestWinRate => "Mayor winrate",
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
            source_note: None,
            variant_label: None,
            fetched_at_unix: 0,
        }
    }

    fn bundle(main: Recommendation) -> RecommendationBundle {
        RecommendationBundle {
            main,
            contrast: None,
            winrate_alternative: None,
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
