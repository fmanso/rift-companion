//! Ruta de componentes por vueltas a base (v0.14).
//!
//! La build elegida ya dice el orden de objetos completos; esto baja
//! un nivel: qué componentes comprar del primer objeto y de las botas
//! según el oro con el que vuelvas a base. Precios y componentes
//! salen de Data Dragon (`item.json`); un objeto sin datos de precio
//! comprable queda fuera, sin inventar cifras.
//!
//! La prioridad es el componente más caro primero (es el que más
//! cuesta reunir después y el que más estadísticas da por vuelta),
//! con las botas básicas (1001) como compra barata que casi siempre
//! cabe. Los escenarios de oro son referencias de recall típicas,
//! no una promesa de cuánto oro tendrás.

use crate::datadragon::ItemInfo;
use crate::model::{is_boots, Recommendation};

/// Botas básicas: componente de todas las botas tier 2.
pub const BASIC_BOOTS_ID: i64 = 1001;

/// Oros de referencia para escenarios de vuelta a base.
pub const RECALL_GOLD_SCENARIOS: [i64; 3] = [450, 900, 1300];

/// Un componente comprable de la ruta, con su precio total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentStep {
    pub item_id: i64,
    pub gold_total: i64,
    /// Objeto completo al que pertenece (primer objeto o botas).
    pub for_item_id: i64,
}

/// Qué comprar si vuelves a base con cierto oro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallScenario {
    pub gold: i64,
    pub buy_item_ids: Vec<i64>,
    pub spent: i64,
    pub leftover: i64,
    /// `true` si con ese oro ya completas el primer objeto.
    pub completes_first_item: bool,
}

/// Ruta de componentes de la build elegida.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComponentRoute {
    pub first_item_id: Option<i64>,
    pub first_item_gold: Option<i64>,
    pub boots_id: Option<i64>,
    pub boots_gold: Option<i64>,
    /// Componentes directos del primer objeto y de las botas, en
    /// orden de prioridad de compra (más caro primero, botas básicas
    /// al final como relleno barato). Sin duplicados.
    pub components: Vec<ComponentStep>,
    pub scenarios: Vec<RecallScenario>,
    /// Qué priorizar si vas por detrás (defensivo temprano o botas
    /// básicas), si la ruta lo sostiene.
    pub behind_item_id: Option<i64>,
    /// Qué priorizar si vas por delante (componente caro o completar).
    pub ahead_item_id: Option<i64>,
}

impl ComponentRoute {
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }

    /// IDs para el bloque «Componentes» del item set aplicado, en
    /// orden de prioridad. Vacío si no hay ruta.
    pub fn block_item_ids(&self) -> Vec<i64> {
        self.components.iter().map(|step| step.item_id).collect()
    }

    /// Líneas cortas para la UI: componentes con precio, escenarios
    /// de oro y prioridad por delante/por detrás. Nombres vía
    /// `name_of` (Data Dragon); sin datos, lista vacía.
    pub fn lines_es(&self, name_of: impl Fn(i64) -> String) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut lines = Vec::new();
        let parts: Vec<String> = self
            .components
            .iter()
            .map(|step| format!("{} ({} g)", name_of(step.item_id), step.gold_total))
            .collect();
        let mut head = format!("Componentes: {}", parts.join(" · "));
        if let (Some(first), Some(gold)) = (self.first_item_id, self.first_item_gold) {
            head.push_str(&format!(" → {} ({gold} g)", name_of(first)));
        }
        if let (Some(boots), Some(gold)) = (self.boots_id, self.boots_gold) {
            head.push_str(&format!(" · {} ({gold} g)", name_of(boots)));
        }
        lines.push(head);
        for scenario in &self.scenarios {
            if scenario.buy_item_ids.is_empty() {
                lines.push(format!(
                    "Con {} g: guarda el oro, nada de la ruta cabe sin malgastar",
                    scenario.gold
                ));
                continue;
            }
            let buys: Vec<String> = scenario
                .buy_item_ids
                .iter()
                .map(|id| name_of(*id))
                .collect();
            let completes = if scenario.completes_first_item {
                " (completas el primer objeto)"
            } else {
                ""
            };
            lines.push(format!(
                "Con {} g: {} — {} g, te sobran {}{}",
                scenario.gold,
                buys.join(" + "),
                scenario.spent,
                scenario.leftover,
                completes
            ));
        }
        if let Some(behind) = self.behind_item_id {
            lines.push(format!(
                "Si vas por detrás: prioriza {} antes que daño",
                name_of(behind)
            ));
        }
        if let Some(ahead) = self.ahead_item_id {
            if Some(ahead) != self.behind_item_id {
                lines.push(format!(
                    "Si vas por delante: {} cuanto antes",
                    name_of(ahead)
                ));
            }
        }
        lines
    }
}

fn purchasable_info<'a>(
    info_of: &impl Fn(i64) -> Option<&'a ItemInfo>,
    id: i64,
) -> Option<&'a ItemInfo> {
    info_of(id).filter(|info| info.purchasable && info.gold_total > 0)
}

/// Construye la ruta desde la recomendación elegida. Solo entran el
/// primer objeto de la secuencia de compra y las botas: son las dos
/// compras que se deciden en las primeras vueltas a base.
pub fn component_route<'a>(
    rec: &Recommendation,
    info_of: impl Fn(i64) -> Option<&'a ItemInfo>,
) -> ComponentRoute {
    let sequence = rec.purchase_sequence();
    let boots_id = rec.boots();
    let first_item_id = sequence.iter().copied().find(|id| !is_boots(*id));
    let first_info = first_item_id.and_then(|id| purchasable_info(&info_of, id));
    let boots_info = boots_id.and_then(|id| purchasable_info(&info_of, id));

    let mut components: Vec<ComponentStep> = Vec::new();
    for (target, info) in [(first_item_id, first_info), (boots_id, boots_info)] {
        let (Some(target), Some(info)) = (target, info) else {
            continue;
        };
        for component_id in &info.from {
            if components.iter().any(|step| step.item_id == *component_id) {
                continue;
            }
            if let Some(component) = purchasable_info(&info_of, *component_id) {
                components.push(ComponentStep {
                    item_id: *component_id,
                    gold_total: component.gold_total,
                    for_item_id: target,
                });
            }
        }
    }
    // Prioridad: componente más caro primero; las botas básicas, que
    // son baratas y casi siempre caben, quedan como relleno al final
    // aunque su precio las pusiera en medio.
    components.sort_by(|a, b| {
        let basic = |step: &ComponentStep| step.item_id == BASIC_BOOTS_ID;
        basic(a)
            .cmp(&basic(b))
            .then_with(|| b.gold_total.cmp(&a.gold_total))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });

    let scenarios = RECALL_GOLD_SCENARIOS
        .iter()
        .map(|gold| scenario_for(*gold, first_item_id, first_info, &components))
        .collect();

    // Por detrás: el componente defensivo más barato de la ruta; si
    // no hay, las botas básicas (movilidad para esquivar y rotar).
    let behind_item_id = components
        .iter()
        .filter(|step| {
            info_of(step.item_id)
                .map(|info| info.is_defensive())
                .unwrap_or(false)
        })
        .min_by_key(|step| step.gold_total)
        .map(|step| step.item_id)
        .or_else(|| {
            components
                .iter()
                .find(|step| step.item_id == BASIC_BOOTS_ID)
                .map(|step| step.item_id)
        });
    // Por delante: el componente más caro (primero en la prioridad),
    // que es el que adelanta el pico de poder del primer objeto.
    let ahead_item_id = components.first().map(|step| step.item_id);

    ComponentRoute {
        first_item_id,
        first_item_gold: first_info.map(|info| info.gold_total),
        boots_id,
        boots_gold: boots_info.map(|info| info.gold_total),
        components,
        scenarios,
        behind_item_id,
        ahead_item_id,
    }
}

fn scenario_for(
    gold: i64,
    first_item_id: Option<i64>,
    first_info: Option<&ItemInfo>,
    components: &[ComponentStep],
) -> RecallScenario {
    // Si el oro ya completa el primer objeto, eso manda sobre
    // comprar componentes sueltos.
    if let (Some(first), Some(info)) = (first_item_id, first_info) {
        if gold >= info.gold_total && info.gold_total > 0 {
            return RecallScenario {
                gold,
                buy_item_ids: vec![first],
                spent: info.gold_total,
                leftover: gold - info.gold_total,
                completes_first_item: true,
            };
        }
    }
    // Greedy por prioridad: entra lo que quepa sin pasarse. No se
    // compra un componente del primer objeto si ya no cabe ninguno
    // útil y solo quedan rellenos caros para el oro dado: el greedy
    // con la lista ordenada ya deja fuera lo que no cabe.
    let mut remaining = gold;
    let mut buy = Vec::new();
    for step in components {
        if step.gold_total <= remaining {
            buy.push(step.item_id);
            remaining -= step.gold_total;
        }
    }
    RecallScenario {
        gold,
        spent: gold - remaining,
        leftover: remaining,
        buy_item_ids: buy,
        completes_first_item: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RankedMode, RecommendationSource, Role};
    use std::collections::HashMap;

    fn info(id: i64, total: i64, from: &[i64], tags: &[&str]) -> ItemInfo {
        ItemInfo {
            id,
            name: format!("Objeto {id}"),
            gold_total: total,
            gold_base: total / 3,
            purchasable: true,
            from: from.to_vec(),
            into: Vec::new(),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
        }
    }

    fn catalog() -> HashMap<i64, ItemInfo> {
        // Ahri: Luden (2850) desde Lost Chapter (1200) + Blasting
        // Wand (850); Sorcerer's Shoes (1100) desde botas básicas.
        [
            info(6655, 2850, &[3802, 1026], &["SpellDamage"]),
            info(3802, 1200, &[1052, 1027], &["SpellDamage", "Mana"]),
            info(1026, 850, &[], &["SpellDamage"]),
            info(3020, 1100, &[1001], &["Boots"]),
            info(1001, 300, &[], &["Boots"]),
            info(3157, 3250, &[3191, 2420], &["Armor"]),
            info(3191, 1600, &[1029, 1052], &["Armor", "SpellDamage"]),
            info(1029, 300, &[], &["Armor"]),
        ]
        .into_iter()
        .map(|item| (item.id, item))
        .collect()
    }

    fn rec(core: Vec<i64>, boots: Option<i64>) -> Recommendation {
        Recommendation {
            champion_id: 103,
            champion_name: "Ahri".into(),
            role: Role::Mid,
            source: RecommendationSource::Opgg,
            patch: None,
            win_rate: None,
            sample_size: None,
            primary_style_id: 8200,
            sub_style_id: 8300,
            rune_ids: vec![8214, 8226, 8210, 8237, 8347, 8304, 5005, 5008, 5001],
            spell_ids: vec![4, 12],
            starter_item_ids: vec![1056],
            core_item_ids: core,
            boots_item_id: boots,
            purchase_order_ids: Vec::new(),
            situational_item_ids: vec![],
            skill_order: vec!["Q".into()],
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
    fn route_orders_components_by_price_with_basic_boots_last() {
        let catalog = catalog();
        let route = component_route(&rec(vec![6655], Some(3020)), |id| catalog.get(&id));
        let ids: Vec<i64> = route.components.iter().map(|step| step.item_id).collect();
        // Lost Chapter (1200) → Blasting Wand (850) → botas básicas.
        assert_eq!(ids, vec![3802, 1026, 1001]);
        assert_eq!(route.first_item_gold, Some(2850));
        assert_eq!(route.boots_gold, Some(1100));
        assert_eq!(route.block_item_ids(), ids);
        assert_eq!(route.ahead_item_id, Some(3802));
        // Sin componente defensivo, por detrás tocan botas básicas.
        assert_eq!(route.behind_item_id, Some(1001));
    }

    #[test]
    fn recall_scenarios_spend_gold_without_overspending() {
        let catalog = catalog();
        let route = component_route(&rec(vec![6655], Some(3020)), |id| catalog.get(&id));
        let by_gold = |gold: i64| {
            route
                .scenarios
                .iter()
                .find(|scenario| scenario.gold == gold)
                .unwrap()
                .clone()
        };
        // 450: solo caben las botas básicas.
        assert_eq!(by_gold(450).buy_item_ids, vec![1001]);
        assert_eq!(by_gold(450).leftover, 150);
        // 900: Blasting Wand; Lost Chapter (1200) no cabe.
        assert_eq!(by_gold(900).buy_item_ids, vec![1026]);
        // 1300: Lost Chapter y sobran 100.
        assert_eq!(by_gold(1300).buy_item_ids, vec![3802]);
        assert_eq!(by_gold(1300).spent, 1200);
        for scenario in &route.scenarios {
            assert!(scenario.spent <= scenario.gold);
            assert_eq!(scenario.spent + scenario.leftover, scenario.gold);
        }
    }

    #[test]
    fn defensive_component_is_the_behind_priority() {
        let catalog = catalog();
        // Primer objeto Zhonya: Seeker's Armguard (1600, armadura).
        let route = component_route(&rec(vec![3157], Some(3020)), |id| catalog.get(&id));
        assert_eq!(route.behind_item_id, Some(3191));
        assert_eq!(route.ahead_item_id, Some(3191));
    }

    #[test]
    fn items_without_price_data_stay_out_of_the_route() {
        let catalog = catalog();
        // 9999 no está en el catálogo; 2420 (componente de Zhonya)
        // tampoco: la ruta solo trae lo que Data Dragon sostiene.
        let route = component_route(&rec(vec![9999], Some(3020)), |id| catalog.get(&id));
        assert_eq!(route.first_item_gold, None);
        let ids: Vec<i64> = route.components.iter().map(|step| step.item_id).collect();
        assert_eq!(ids, vec![1001]);

        let empty = component_route(&rec(vec![9999], None), |id| catalog.get(&id));
        assert!(empty.is_empty());
        assert!(empty.lines_es(|id| id.to_string()).is_empty());
        assert!(empty.block_item_ids().is_empty());
    }

    #[test]
    fn lines_name_components_scenarios_and_priorities() {
        let catalog = catalog();
        let route = component_route(&rec(vec![6655], Some(3020)), |id| catalog.get(&id));
        let lines = route.lines_es(|id| format!("Objeto {id}"));
        assert!(lines[0].contains("Objeto 3802 (1200 g)"));
        assert!(lines[0].contains("Objeto 6655 (2850 g)"));
        assert!(lines.iter().any(|line| line.starts_with("Con 1300 g:")));
        assert!(lines.iter().any(|line| line.contains("por detrás")));
        assert!(lines.iter().any(|line| line.contains("por delante")));
    }
}
