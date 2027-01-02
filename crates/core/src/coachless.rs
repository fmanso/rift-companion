//! Coachless.gg como fuente experimental (v0.18): opciones por hueco
//! ordenadas por WPA (Win Probability Added) desde partidas Emerald+.
//!
//! Coachless publica, para cada campeón+rol, las opciones de cada
//! hueco (inicio, 1.º/2.º/3.º/4.º+ objeto, botas y hechizos) con su
//! WPA —cuánto sube la probabilidad de victoria al elegir esa opción
//! frente a lo esperado antes de comprarla, corrigiendo el sesgo de
//! «se compra cuando ya vas ganando»—, su cuota de uso y su muestra.
//! Es justo la señal para descubrir off-meta que rinde sin esperar a
//! que el colector local acumule muestra.
//!
//! Endpoints públicos sin credenciales de su API no oficial
//! (`api.coachless.gg`), los mismos que usan proyectos comunitarios
//! abiertos (lol-autobuild, coachless-mcp): `GetPatches`,
//! `GetGlobalItemStatistics` por hueco y
//! `GetGlobalSummonerSpellStatistics`. Sin cookies ni cuentas; las
//! funciones Pro de pago (matchup, multiparche, skill order) no se
//! piden. Caché larga de 24 h por campeón+rol, atribución visible
//! «Datos: Coachless.gg (WPA, Emerald+)» y degradación a nada si la
//! API falla o cambia: la Experimental simplemente no sale de aquí.
//!
//! Forma real verificada el 2027-01-02 con Warwick jungla, parche
//! 16.24, Emerald+: cada opción trae `itemId`/`summonerSpell`,
//! `wpaOverall` (puntos), `occurrence`, `occurrenceRelative`
//! (porcentaje del hueco) y `winrateObserved` (porcentaje). El
//! endpoint de builds recomendadas tardó demasiado en responder en
//! esa prueba, así que no se usa: los huecos bastan y son la señal.

use crate::error::{CoreError, CoreResult};
use crate::model::{now_unix, OffMetaCandidate, Recommendation, RecommendationSource, Role};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

/// Caché de Coachless: 24 h por campeón+rol. El WPA de un parche no
/// cambia por horas y la API es un favor, no un derecho.
pub const COACHLESS_TTL_SECS: u64 = 24 * 3600;
/// Muestra mínima de una opción Coachless para ser candidata
/// Experimental: sus poblaciones Emerald+ son enormes, como OP.GG.
pub const COACHLESS_MIN_SAMPLE: u64 = 1000;
/// WPA mínimo «claramente positivo» (puntos de probabilidad).
pub const COACHLESS_MIN_WPA: f64 = 0.5;
/// Ventaja mínima de WPA sobre la opción principal del mismo hueco.
pub const COACHLESS_MIN_WPA_EDGE: f64 = 0.3;

const API_BASE: &str = "https://api.coachless.gg/api";
/// Tiers Emerald+ en la numeración de Coachless (0=Hierro … 9=Challenger).
const EMERALD_PLUS_TIERS: &[i64] = &[5, 6, 7, 8, 9];

/// Hueco de compra que Coachless puntúa por separado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoachlessSlot {
    Starter,
    First,
    Second,
    Boots,
    Third,
    FourthPlus,
    Spells,
}

impl CoachlessSlot {
    fn label_es(self) -> &'static str {
        match self {
            Self::Starter => "objeto inicial",
            Self::First => "primer objeto",
            Self::Second => "segundo objeto",
            Self::Boots => "botas",
            Self::Third => "tercer objeto",
            Self::FourthPlus => "cuarto objeto",
            Self::Spells => "hechizo",
        }
    }

    /// Posición en el núcleo (sin botas) que ocupa el hueco, si aplica.
    fn core_index(self) -> Option<usize> {
        match self {
            Self::First => Some(0),
            Self::Second => Some(1),
            Self::Third => Some(2),
            Self::FourthPlus => Some(3),
            _ => None,
        }
    }
}

/// Una opción de un hueco con su WPA, cuota y muestra.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoachlessOption {
    pub id: i64,
    /// WPA en puntos de probabilidad de victoria.
    pub wpa: f64,
    pub occurrence: u64,
    /// Cuota dentro del hueco, 0..1 (en hechizos, sobre el total de
    /// hechizos elegidos: dos por partida).
    pub share: f64,
    /// Winrate observado 0..1, si la API lo da.
    pub win_rate: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoachlessSlotData {
    pub slot: CoachlessSlot,
    pub options: Vec<CoachlessOption>,
}

/// Datos Coachless de un campeón+rol, listos para cachear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoachlessData {
    pub champion_id: i64,
    pub role: Role,
    /// Parche de Coachless del que salen los datos («16.24»).
    pub patch: String,
    pub fetched_at_unix: u64,
    pub slots: Vec<CoachlessSlotData>,
}

impl CoachlessData {
    pub fn is_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.fetched_at_unix) < COACHLESS_TTL_SECS
    }

    /// Página pública del campeón en Coachless, para enlazarla.
    pub fn page_url(&self, champion_key: &str) -> String {
        coachless_page_url(champion_key, self.role)
    }

    /// Candidatas off-meta desde el WPA: opción poco jugada (misma
    /// rareza que la v0.16, la decide `variants`), muestra
    /// suficiente, WPA claramente positivo y mejor que la opción
    /// principal del mismo hueco. Solo cambia esa pieza; el resto
    /// de la build es la principal y la nota lo etiqueta. Como
    /// mucho dos candidatas por hueco, las de mayor WPA.
    pub fn candidates(
        &self,
        main: &Recommendation,
        champion_key: &str,
        item_name_of: impl Fn(i64) -> String,
        spell_name_of: impl Fn(i64) -> String,
    ) -> Vec<OffMetaCandidate> {
        let url = self.page_url(champion_key);
        let mut out = Vec::new();
        for slot_data in &self.slots {
            let principal_id = principal_id_for(slot_data.slot, main);
            let principal =
                principal_id.and_then(|id| slot_data.options.iter().find(|option| option.id == id));
            let mut slot_candidates: Vec<&CoachlessOption> = slot_data
                .options
                .iter()
                .filter(|option| {
                    option.occurrence >= COACHLESS_MIN_SAMPLE
                        && option.wpa >= COACHLESS_MIN_WPA
                        && Some(option.id) != principal_id
                        // En hechizos, Flash y Smite no se sustituyen:
                        // la candidata reemplaza el hechizo flexible.
                        && (slot_data.slot != CoachlessSlot::Spells
                            || !main.spell_ids.contains(&option.id))
                        && match principal {
                            Some(principal) => {
                                option.wpa >= principal.wpa + COACHLESS_MIN_WPA_EDGE
                            }
                            None => true,
                        }
                })
                .collect();
            slot_candidates.sort_by(|a, b| {
                b.wpa
                    .partial_cmp(&a.wpa)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for option in slot_candidates.into_iter().take(2) {
                let (detail, starter_item_id, spell_ids, item_id, slot) = match slot_data.slot {
                    CoachlessSlot::Starter => (
                        format!("{} de inicio poco jugado", item_name_of(option.id)),
                        Some(option.id),
                        Vec::new(),
                        None,
                        None,
                    ),
                    CoachlessSlot::Spells => {
                        let Some(spells) = spell_variant(main, option.id) else {
                            continue;
                        };
                        (
                            format!("{} poco jugado", spell_name_of(option.id)),
                            None,
                            spells,
                            None,
                            None,
                        )
                    }
                    CoachlessSlot::Boots => (
                        format!("{} poco jugadas", item_name_of(option.id)),
                        None,
                        Vec::new(),
                        Some(option.id),
                        None,
                    ),
                    slot => (
                        format!(
                            "{} como {} poco jugado",
                            item_name_of(option.id),
                            slot.label_es()
                        ),
                        None,
                        Vec::new(),
                        Some(option.id),
                        slot.core_index().map(|index| (index + 1) as u8),
                    ),
                };
                out.push(OffMetaCandidate {
                    source: RecommendationSource::Coachless,
                    detail,
                    pick_rate: Some(option.share),
                    principal_pick_rate: principal.map(|p| p.share),
                    sample_size: option.occurrence,
                    win_rate: option.win_rate.unwrap_or(0.5),
                    primary_style_id: None,
                    sub_style_id: None,
                    rune_ids: Vec::new(),
                    core_item_ids: Vec::new(),
                    item_id,
                    slot,
                    principal_adjusted_win_rate: None,
                    wpa: Some(option.wpa),
                    principal_wpa: principal.map(|p| p.wpa),
                    starter_item_id,
                    spell_ids,
                    source_url: Some(url.clone()),
                });
            }
        }
        out
    }
}

/// ID de la opción que la build principal ya lleva en ese hueco.
fn principal_id_for(slot: CoachlessSlot, main: &Recommendation) -> Option<i64> {
    match slot {
        CoachlessSlot::Starter => main.starter_item_ids.first().copied(),
        CoachlessSlot::Boots => main.boots(),
        CoachlessSlot::Spells => None,
        slot => slot
            .core_index()
            .and_then(|index| main.core_without_boots().get(index).copied()),
    }
}

/// Hechizos de la variante: la candidata sustituye el hechizo
/// flexible de la principal. Flash (4) y Smite (11) no se tocan;
/// si ambos son intocables, no hay variante de hechizo.
fn spell_variant(main: &Recommendation, candidate: i64) -> Option<Vec<i64>> {
    if main.spell_ids.contains(&candidate) {
        return None;
    }
    let mut spells = main.spell_ids.clone();
    let flexible = spells.iter().position(|id| *id != 4 && *id != 11)?;
    spells[flexible] = candidate;
    Some(spells)
}

/// URL pública de la página de builds del campeón en Coachless.
pub fn coachless_page_url(champion_key: &str, role: Role) -> String {
    let slug: String = champion_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let role_param = match role {
        Role::Top => "top",
        Role::Jungle => "jungle",
        Role::Mid => "mid",
        Role::Adc => "adc",
        Role::Support => "support",
        Role::Unknown => "jungle",
    };
    format!("https://coachless.gg/builds/{slug}?role={role_param}")
}

fn role_id(role: Role) -> Option<i64> {
    match role {
        Role::Top => Some(0),
        Role::Jungle => Some(1),
        Role::Mid => Some(2),
        Role::Adc => Some(3),
        Role::Support => Some(4),
        Role::Unknown => None,
    }
}

/// Parsea la lista de opciones de un hueco tal como la devuelve la
/// API (`itemId` o `summonerSpell`, `wpaOverall`, `occurrence`,
/// `occurrenceRelative` en porcentaje y `winrateObserved`).
pub fn parse_options(payload: &Value, id_field: &str) -> Vec<CoachlessOption> {
    let Some(rows) = payload.as_array() else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get(id_field)?.as_i64()?;
            let occurrence = row.get("occurrence")?.as_u64()?;
            Some(CoachlessOption {
                id,
                wpa: row.get("wpaOverall").and_then(Value::as_f64).unwrap_or(0.0),
                occurrence,
                share: row
                    .get("occurrenceRelative")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    / 100.0,
                win_rate: row
                    .get("winrateObserved")
                    .and_then(Value::as_f64)
                    .map(|rate| rate / 100.0),
            })
        })
        .collect()
}

/// Caché en disco de los datos Coachless, un archivo por campeón+rol.
#[derive(Debug, Clone)]
pub struct CoachlessCache {
    dir: PathBuf,
}

impl CoachlessCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn file(&self, champion_id: i64, role: Role) -> PathBuf {
        self.dir
            .join(format!("{champion_id}-{}.json", role.label_es()))
    }

    pub fn load(&self, champion_id: i64, role: Role) -> Option<CoachlessData> {
        let content = std::fs::read_to_string(self.file(champion_id, role)).ok()?;
        let data: CoachlessData = serde_json::from_str(&content).ok()?;
        (data.champion_id == champion_id && data.role == role).then_some(data)
    }

    pub fn save(&self, data: &CoachlessData) {
        if std::fs::create_dir_all(&self.dir).is_ok() {
            if let Ok(content) = serde_json::to_string(data) {
                let _ = std::fs::write(self.file(data.champion_id, data.role), content);
            }
        }
    }
}

/// Cliente de la API pública de Coachless. Sin cookies ni cuentas:
/// solo los endpoints públicos de huecos y hechizos.
pub struct CoachlessClient {
    http: reqwest::Client,
    base_url: String,
}

impl CoachlessClient {
    pub fn new() -> CoreResult<Self> {
        Self::with_base_url(API_BASE.to_string())
    }

    /// Base alternativa para tests de degradación (endpoint muerto).
    pub fn with_base_url(base_url: String) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(0)
            .user_agent(concat!("RiftCompanion/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http, base_url })
    }

    async fn post_json(&self, path: &str, payload: &Value) -> CoreResult<Value> {
        let response = self
            .http
            .post(format!("{}{path}", self.base_url))
            .json(payload)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(CoreError::msg(format!(
                "Coachless respondió {} en {path}",
                response.status()
            )));
        }
        Ok(response.json().await?)
    }

    /// Último parche con datos en Coachless («16.24» y su selector).
    async fn latest_patch(&self) -> CoreResult<(String, Value)> {
        let response = self
            .http
            .get(format!("{}/ChampionWinprob/GetPatches", self.base_url))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(CoreError::msg(format!(
                "Coachless respondió {} al pedir parches",
                response.status()
            )));
        }
        let payload: Value = response.json().await?;
        let latest = payload
            .as_array()
            .and_then(|patches| {
                patches.iter().max_by_key(|patch| {
                    (
                        patch.get("major").and_then(Value::as_i64).unwrap_or(0),
                        patch.get("patch").and_then(Value::as_i64).unwrap_or(0),
                    )
                })
            })
            .ok_or_else(|| CoreError::msg("Coachless no devolvió parches"))?;
        let major = latest.get("major").and_then(Value::as_i64).unwrap_or(0);
        let patch = latest.get("patch").and_then(Value::as_i64).unwrap_or(0);
        Ok((
            format!("{major}.{patch}"),
            json!({ "major": major, "patch": patch }),
        ))
    }

    /// Datos por hueco de un campeón+rol en Emerald+, último parche.
    /// Las peticiones van en paralelo: son siete huecos y en
    /// selección no se puede esperar a que vayan en serie. Si un
    /// hueco falla, se omite; si fallan todos, error y la app sigue
    /// sin Coachless.
    pub async fn champion_data(&self, champion_id: i64, role: Role) -> CoreResult<CoachlessData> {
        let role_id =
            role_id(role).ok_or_else(|| CoreError::msg("Coachless necesita un rol conocido"))?;
        let (patch_label, patch) = self.latest_patch().await?;
        let filters = json!({
            "leagueTiers": EMERALD_PLUS_TIERS,
            "role": role_id,
            "patch": patch,
            "championIds": [champion_id],
        });
        let item_payload = |item_type: i64, slots: Option<&[i64]>| {
            let mut payload = json!({
                "commonFilters": filters,
                "itemType": item_type,
                "keystone": null,
                "starterId": null,
                "firstPurchaseId": null,
                "firstLegendaryId": null,
                "secondLegendaryId": null,
                "loadFirstEpicPurchase": false,
                "includeSupportItems": true,
            });
            if let Some(slots) = slots {
                payload["itemSlots"] = json!(slots);
            }
            payload
        };
        // Tipos de objeto de Coachless: 6 inicio, 1 legendarios por
        // hueco de compra, 2 botas (verificado en lol-autobuild).
        let starter_payload = item_payload(6, None);
        let first_payload = item_payload(1, Some(&[1]));
        let second_payload = item_payload(1, Some(&[2]));
        let boots_payload = item_payload(2, None);
        let third_payload = item_payload(1, Some(&[3]));
        let fourth_payload = item_payload(1, Some(&[4, 5, 6]));
        let spells_payload = json!({ "commonFilters": filters, "pairedSpell": null });
        let items_path = "/ChampionWinprob/GetGlobalItemStatistics";
        let (starter, first, second, boots, third, fourth, spells) = tokio::join!(
            self.post_json(items_path, &starter_payload),
            self.post_json(items_path, &first_payload),
            self.post_json(items_path, &second_payload),
            self.post_json(items_path, &boots_payload),
            self.post_json(items_path, &third_payload),
            self.post_json(items_path, &fourth_payload),
            self.post_json(
                "/ChampionWinprob/GetGlobalSummonerSpellStatistics",
                &spells_payload
            ),
        );
        let raw_slots = [
            (CoachlessSlot::Starter, starter, "itemId"),
            (CoachlessSlot::First, first, "itemId"),
            (CoachlessSlot::Second, second, "itemId"),
            (CoachlessSlot::Boots, boots, "itemId"),
            (CoachlessSlot::Third, third, "itemId"),
            (CoachlessSlot::FourthPlus, fourth, "itemId"),
            (CoachlessSlot::Spells, spells, "summonerSpell"),
        ];
        let mut slots = Vec::new();
        let mut last_error = None;
        for (slot, result, id_field) in raw_slots {
            match result {
                Ok(payload) => {
                    let options = parse_options(&payload, id_field);
                    if !options.is_empty() {
                        slots.push(CoachlessSlotData { slot, options });
                    }
                }
                Err(error) => last_error = Some(error),
            }
        }
        if slots.is_empty() {
            return Err(
                last_error.unwrap_or_else(|| CoreError::msg("Coachless no devolvió huecos"))
            );
        }
        Ok(CoachlessData {
            champion_id,
            role,
            patch: patch_label,
            fetched_at_unix: now_unix(),
            slots,
        })
    }
}

/// Datos Coachless con caché de 24 h: fresca manda; si la red falla
/// se sirve la caducada (el WPA de ayer sigue diciendo algo y la
/// nota lleva el parche); sin nada, `None` y la app sigue igual.
pub async fn coachless_data_cached(
    client: &CoachlessClient,
    cache: &CoachlessCache,
    champion_id: i64,
    role: Role,
) -> Option<CoachlessData> {
    let cached = cache.load(champion_id, role);
    if let Some(data) = &cached {
        if data.is_fresh(now_unix()) {
            return cached;
        }
    }
    match client.champion_data(champion_id, role).await {
        Ok(data) => {
            cache.save(&data);
            Some(data)
        }
        Err(_) => cached,
    }
}

/// Puerta del ajuste (v0.18): con «Usar Coachless para la
/// Experimental» desactivado no se le pide nada a Coachless.
pub fn should_fetch_coachless(settings: &crate::settings::AppSettings) -> bool {
    settings.use_coachless
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RankedMode;

    /// Filas reales de la prueba consolidada del 2027-01-02
    /// (Warwick jungla, parche 16.24, Emerald+), recortadas.
    fn fixture() -> CoachlessData {
        let second = parse_options(
            &json!([
                {"itemId":3153,"wpaOverall":0.153,"occurrence":44876,"occurrenceRelative":39.41,"winrateObserved":52.31},
                {"itemId":6631,"wpaOverall":-0.22,"occurrence":21586,"occurrenceRelative":18.96,"winrateObserved":52.52},
                {"itemId":2510,"wpaOverall":1.616,"occurrence":1416,"occurrenceRelative":1.24,"winrateObserved":56.19},
                {"itemId":3087,"wpaOverall":3.612,"occurrence":233,"occurrenceRelative":0.2,"winrateObserved":55.84}
            ]),
            "itemId",
        );
        let starter = parse_options(
            &json!([
                {"itemId":1102,"wpaOverall":-0.228,"occurrence":80716,"occurrenceRelative":64.32,"winrateObserved":50.92},
                {"itemId":1101,"wpaOverall":0.497,"occurrence":28527,"occurrenceRelative":22.73,"winrateObserved":51.7}
            ]),
            "itemId",
        );
        CoachlessData {
            champion_id: 19,
            role: Role::Jungle,
            patch: "16.24".to_string(),
            fetched_at_unix: 1_700_000_000,
            slots: vec![
                CoachlessSlotData {
                    slot: CoachlessSlot::Starter,
                    options: starter,
                },
                CoachlessSlotData {
                    slot: CoachlessSlot::Second,
                    options: second,
                },
            ],
        }
    }

    fn main_rec() -> Recommendation {
        Recommendation {
            champion_id: 19,
            champion_name: "Warwick".to_string(),
            role: Role::Jungle,
            source: RecommendationSource::Opgg,
            patch: Some("16.24".to_string()),
            win_rate: Some(0.51),
            sample_size: Some(173_535),
            primary_style_id: 8000,
            sub_style_id: 8200,
            rune_ids: vec![8008, 9111, 9104, 8299, 8232, 8234, 5005, 5008, 5001],
            spell_ids: vec![4, 11],
            starter_item_ids: vec![1102, 2003],
            core_item_ids: vec![6631, 3153, 6333],
            boots_item_id: Some(3047),
            purchase_order_ids: vec![6631, 3047, 3153, 6333],
            situational_item_ids: vec![3065],
            skill_order: vec!["W".into(), "Q".into(), "E".into()],
            skill_sequence: Vec::new(),
            mode: RankedMode::SoloDuo,
            weak_counters: Vec::new(),
            strong_counters: Vec::new(),
            synergies: Vec::new(),
            opgg_url: None,
            coachless_url: None,
            source_note: None,
            variant_label: None,
            off_meta_candidates: Vec::new(),
            fetched_at_unix: 0,
        }
    }

    #[test]
    fn parses_real_coachless_rows() {
        let data = fixture();
        let second = &data.slots[1].options;
        assert_eq!(second.len(), 4);
        let rare = second.iter().find(|o| o.id == 2510).unwrap();
        assert!((rare.wpa - 1.616).abs() < 1e-9);
        assert_eq!(rare.occurrence, 1416);
        assert!((rare.share - 0.0124).abs() < 1e-9);
        assert!((rare.win_rate.unwrap() - 0.5619).abs() < 1e-9);
    }

    #[test]
    fn rare_positive_wpa_becomes_candidate() {
        let data = fixture();
        let candidates = data.candidates(
            &main_rec(),
            "Warwick",
            |id| format!("Objeto {id}"),
            |id| format!("Hechizo {id}"),
        );
        // 2510: rara (1,2 %), n=1416, WPA +1,62 frente a +0,15 de la
        // principal en ese hueco. 3087 no llega a la muestra mínima y
        // el starter 1101 no es raro ni llega al WPA mínimo.
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.source, RecommendationSource::Coachless);
        assert_eq!(candidate.item_id, Some(2510));
        assert_eq!(candidate.slot, Some(2));
        assert!((candidate.wpa.unwrap() - 1.616).abs() < 1e-9);
        assert!((candidate.principal_wpa.unwrap() - 0.153).abs() < 1e-9);
        assert_eq!(
            candidate.source_url.as_deref(),
            Some("https://coachless.gg/builds/warwick?role=jungle")
        );
    }

    #[test]
    fn no_candidate_when_wpa_does_not_beat_principal() {
        let mut data = fixture();
        // Si la principal del hueco ya rinde en WPA, lo raro no entra.
        data.slots[1].options[0].wpa = 2.0;
        let candidates = data.candidates(
            &main_rec(),
            "Warwick",
            |id| format!("Objeto {id}"),
            |id| format!("Hechizo {id}"),
        );
        assert!(candidates.is_empty());
    }

    #[test]
    fn spell_candidate_replaces_flexible_spell_only() {
        let mut main = main_rec();
        main.spell_ids = vec![4, 14];
        let data = CoachlessData {
            slots: vec![CoachlessSlotData {
                slot: CoachlessSlot::Spells,
                options: vec![
                    CoachlessOption {
                        id: 4,
                        wpa: 0.08,
                        occurrence: 119_325,
                        share: 0.4754,
                        win_rate: Some(0.5124),
                    },
                    CoachlessOption {
                        id: 14,
                        wpa: -0.56,
                        occurrence: 925,
                        share: 0.0037,
                        win_rate: Some(0.5086),
                    },
                    CoachlessOption {
                        id: 6,
                        wpa: 0.9,
                        occurrence: 4_729,
                        share: 0.0188,
                        win_rate: Some(0.55),
                    },
                ],
            }],
            ..fixture()
        };
        let candidates = data.candidates(
            &main,
            "Warwick",
            |id| format!("Objeto {id}"),
            |id| format!("Hechizo {id}"),
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].spell_ids, vec![4, 6]);
        // Con Flash+Smite no hay hechizo flexible que sustituir.
        let candidates = data.candidates(
            &main_rec(),
            "Warwick",
            |id| format!("Objeto {id}"),
            |id| format!("Hechizo {id}"),
        );
        assert!(candidates.is_empty());
    }

    #[test]
    fn disabled_setting_never_queries_coachless() {
        let mut settings = crate::settings::AppSettings::default();
        assert!(should_fetch_coachless(&settings));
        settings.use_coachless = false;
        assert!(!should_fetch_coachless(&settings));
    }

    #[tokio::test]
    async fn dead_endpoint_degrades_to_cache_or_nothing() {
        let dir = std::env::temp_dir().join(format!("rift-coachless-test-{}", std::process::id()));
        let cache = CoachlessCache::new(dir.clone());
        let client = CoachlessClient::with_base_url("http://127.0.0.1:9".to_string()).unwrap();
        // Sin caché y sin red: nada, sin panic.
        assert!(coachless_data_cached(&client, &cache, 19, Role::Jungle)
            .await
            .is_none());
        // Con caché caducada: se sirve la caducada.
        let mut stale = fixture();
        stale.fetched_at_unix = 0;
        cache.save(&stale);
        let served = coachless_data_cached(&client, &cache, 19, Role::Jungle)
            .await
            .expect("caché caducada");
        assert_eq!(served.patch, "16.24");
        let _ = std::fs::remove_dir_all(dir);
    }
}
