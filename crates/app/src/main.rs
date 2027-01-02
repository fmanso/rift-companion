#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rift_core::backup::{apply_pending_restore, export_backup, stage_restore};
use rift_core::cache::RecommendationCache;
use rift_core::coachless::{
    coachless_data_cached, should_fetch_coachless, CoachlessCache, CoachlessClient,
};
use rift_core::collector::{neighboring_brackets, Collector, CollectorConfig, CollectorProgress};
use rift_core::components::component_route;
use rift_core::coverage::{
    auto_collect_decision, coverage_report, pool_needs_neighbor_seeds, AutoCollectDecision,
    AutoCollectInputs, AUTO_COLLECT_INTERVAL_SECS, AUTO_COLLECT_RETRY_SECS,
};
use rift_core::datadragon::{cache_icon, DataDragon, Tooltip};
use rift_core::diag::DiagLog;
use rift_core::diagnostics::{build_diagnostics_report, DiagnosticsInput};
use rift_core::draft::{
    analyze_composition, composition_gap, rank_pool_picks, suggest_bans, MatchupEvidence,
    PoolChampionData,
};
use rift_core::lcu::LcuClient;
use rift_core::leaguepedia::{
    aggregate_pro_stats, build_pro_recommendation, LeaguepediaClient, ProCache, ProChampionStats,
    LEAGUEPEDIA_ATTRIBUTION,
};
use rift_core::learning::learning_plan;
use rift_core::matchup::matchup_detail;
use rift_core::meta::LaneMeta;
use rift_core::model::{
    patch_of_version, ranked_gate, ChampSelectState, ChampionRef, DraftPhase, OffMetaCandidate,
    QueueInfo, RankedGate, RankedMode, Recommendation, Role,
};
use rift_core::patchnotes::{load_patch_snapshots, patch_notes, PatchSnapshot};
use rift_core::postgame::{
    bracket_comparison_lines, format_gold, PostGameAnalysis, MIN_BRACKET_SAMPLE,
};
use rift_core::preset::load_presets;
use rift_core::provider::{CompositeProvider, RecommendationBundle, RecommendationProvider};
use rift_core::riot::{
    is_apex_tier, riot_client_if_configured, tier_label_es, ChampionMastery, LeagueEntry, Platform,
    RiotAccount, RiotClient, DIVISIONS, PLATFORMS, TIERS,
};
use rift_core::secrets::{
    delete_fandom_bot_password, delete_riot_api_key, load_fandom_bot_password, load_riot_api_key,
    store_fandom_bot_password, store_riot_api_key,
};
use rift_core::session::{
    day_stats, evaluate_guardrails, lp_series, net_lp_today, pool_panel, LeagueSnapshot,
    NetLpReference, PersonalMatch,
};
use rift_core::settings::{
    normalize_font_scale_percent, parse_pool_text, pool_to_text, AppSettings,
};
use rift_core::store::{CollectorRunPoolSample, CollectorRunRecord, Store};
#[cfg(target_os = "windows")]
use rift_core::update::{download_and_stage_update, replacement_script};
use rift_core::update::{
    fetch_latest_release, should_check_for_update, update_notice, LatestRelease,
};
use rift_core::variants::{
    apply_key, auto_apply_variant, build_variants, ApplyKey, VariantId, VariantSet,
};
use slint::{Image, ModelRc, SharedString, VecModel};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

const PRESETS_EXAMPLE: &str = include_str!("../../../assets/presets.example.json");

/// Tu perfil de Riot ya cargado (cuenta, rango, maestrías).
#[derive(Clone)]
struct Profile {
    account: RiotAccount,
    platform: Platform,
    entries: Vec<LeagueEntry>,
    masteries: Vec<ChampionMastery>,
}

impl Profile {
    fn entry(&self, mode: RankedMode) -> Option<&LeagueEntry> {
        self.entries.iter().find(|entry| entry.mode() == Some(mode))
    }

    fn mastery(&self, champion_id: i64) -> Option<&ChampionMastery> {
        self.masteries
            .iter()
            .find(|mastery| mastery.champion_id == champion_id)
    }
}

/// Por qué se pidió detener la tanda en curso del colector.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CollectorStopReason {
    Manual,
    Disabled,
    BusyPhase,
    MissingRequirements,
}

#[derive(Default)]
struct AppState {
    dd: Option<Arc<DataDragon>>,
    provider: Option<Arc<CompositeProvider>>,
    recommendation: Option<Recommendation>,
    /// Bundle completo de la última recomendación (principal, contraste
    /// y alternativa local) para construir las variantes sin refetch.
    bundle: Option<RecommendationBundle>,
    /// Variantes de build actuales y la elegida (v0.8).
    variants: Option<VariantSet>,
    selected_variant: Option<VariantId>,
    /// El usuario eligió variante a mano en esta selección: el
    /// recálculo por draft no le cambia la selección.
    variant_user_chose: bool,
    /// Recomendación de la otra fuente (contraste etiquetado).
    contrast: Option<Recommendation>,
    showing_contrast: bool,
    /// El contraste ya es la variante «Mayor winrate»: no se ofrece
    /// además como toggle en el plegable de fuente.
    contrast_is_variant: bool,
    decision_note: String,
    settings: AppSettings,
    riot: Option<RiotClient>,
    has_api_key: bool,
    profile: Option<Profile>,
    profile_loading: bool,
    profile_error: Option<String>,
    /// Instantáneas de liga guardadas en local (sesión y gráfica).
    snapshots: Vec<LeagueSnapshot>,
    /// Resúmenes de tus partidas ranked, cacheados en SQLite.
    personal_matches: Vec<PersonalMatch>,
    personal_loading: bool,
    /// Análisis postpartida (v0.12): partida elegida entre las últimas
    /// 5, análisis calculado/cacheado y estado de carga.
    postgame_selected_match_id: Option<String>,
    postgame_analysis: Option<PostGameAnalysis>,
    postgame_loading_for: Option<String>,
    postgame_error: String,
    /// Modo de la gráfica de LP y del panel de pool.
    session_mode: RankedMode,
    /// Último intento de instantánea (cadencia periódica de 15 min).
    last_snapshot_attempt_unix: i64,
    snapshot_refreshing: bool,
    /// Aviso del guardarraíl visible en esta sesión de la app.
    guardrail_alert: String,
    store: Option<Arc<Store>>,
    collector_stop: Arc<AtomicBool>,
    collector_progress: Arc<Mutex<CollectorProgress>>,
    /// La tanda en curso la lanzó el programador automático.
    collector_automatic: bool,
    collector_stop_reason: Option<CollectorStopReason>,
    /// La última tanda automática se pausó por selección/partida.
    collector_paused_for_phase: bool,
    /// Próximo intento automático programado (reintento tras pausa).
    next_auto_collect_at_unix: Option<i64>,
    /// Último texto de estado automático pintado, para no repintar
    /// cada segundo desde el polling.
    auto_collect_status_text: String,
    manual_mode: bool,
    manual_champion: Option<ChampionRef>,
    manual_role: Role,
    auto_champion: Option<ChampionRef>,
    auto_role: Role,
    /// Último modo ranked confirmado; la selección manual lo reutiliza.
    current_mode: RankedMode,
    queue: Option<QueueInfo>,
    phase: String,
    /// Puerta solo-rankeds cerrada: aviso visible, sin peticiones ni aplicar.
    blocked_message: Option<String>,
    enemy_lane_champion_id: Option<i64>,
    last_fetch_key: Option<(i64, Role, RankedMode)>,
    /// Última sesión de selección vista (draft completo).
    draft_state: Option<ChampSelectState>,
    /// Firma del draft ya pintado, para no recalcular en cada polling.
    draft_signature: String,
    /// Peticiones nuevas a OP.GG que quedan en esta selección para el
    /// asistente de draft (la caché y el dato local no gastan).
    draft_fetch_budget: usize,
    /// Combinación ya auto-aplicada: no se repite.
    auto_applied_key: Option<ApplyKey>,
    /// Combinación aplicada a mano en esta selección: el automático
    /// no sobrescribe la elección del usuario.
    manual_applied_key: Option<ApplyKey>,
    /// Meta (v0.9): rol mostrado y tier list descargada/cacheada.
    meta_role: Role,
    meta: Option<LaneMeta>,
    meta_loading: bool,
    meta_error: Option<String>,
    /// Pro (v0.9): resumen por campeón de la pool y variante Pro de la
    /// recomendación actual, si Leaguepedia la sostiene.
    pro_stats: Vec<ProChampionStats>,
    pro_loading: bool,
    pro_status: String,
    pro_rec: Option<Recommendation>,
    pro_fetch_key: Option<(i64, Role)>,
    /// Coachless (v0.18): candidatas WPA de la recomendación actual
    /// y la clave ya pedida, para no repetir la petición en cada poll.
    coachless_candidates: Vec<OffMetaCandidate>,
    coachless_fetch_key: Option<(i64, Role)>,
    /// Fotos de Data Dragon del parche actual y el anterior (v0.15)
    /// para las notas de parche de tu pool, y nota si no se pudieron
    /// cargar.
    patch_snapshots: Option<(PatchSnapshot, Option<PatchSnapshot>)>,
    patch_notes_note: String,
    /// Enlace a la release nueva si hay aviso de actualización (v0.11).
    update_url: Option<String>,
    /// Release nueva completa (v0.13): asset verificado para el
    /// botón «Descargar e instalar».
    update_release: Option<LatestRelease>,
    /// Ventana oculta en la bandeja (no minimizada): el atajo global
    /// y la bandeja la restauran; is_visible también es false al
    /// minimizar, por eso se lleva aparte.
    window_hidden_to_tray: bool,
    has_fandom_password: bool,
}

/// Máximo de peticiones nuevas a OP.GG por selección para el draft.
const MAX_DRAFT_FETCHES: usize = 3;

struct Paths {
    cache_dir: PathBuf,
    config_dir: PathBuf,
    data_dir: PathBuf,
}

impl Paths {
    fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    fn collector_db(&self) -> PathBuf {
        self.data_dir.join("collector.db")
    }
}

fn app_paths() -> Paths {
    if let Some(dirs) = directories::ProjectDirs::from("dev", "fmanso", "RiftCompanion") {
        Paths {
            cache_dir: dirs.cache_dir().to_path_buf(),
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
        }
    } else {
        let base = std::env::temp_dir().join("rift-companion");
        Paths {
            cache_dir: base.join("cache"),
            config_dir: base.join("config"),
            data_dir: base.join("data"),
        }
    }
}

/// Contexto compartido por callbacks y tareas: estado, rutas, log y runtime.
#[derive(Clone)]
struct AppCtx {
    state: Arc<Mutex<AppState>>,
    paths: Arc<Paths>,
    log: Arc<DiagLog>,
    handle: tokio::runtime::Handle,
}

impl AppCtx {
    fn save_settings(&self) {
        let settings = self.state.lock().unwrap().settings.clone();
        if let Err(e) = settings.save(&self.paths.settings_file()) {
            self.log
                .log(&format!("no se pudieron guardar los ajustes: {e}"));
        }
    }
}

fn platform_from_label(label: &str) -> Option<Platform> {
    PLATFORMS.iter().find(|p| p.label_es == label).copied()
}

fn tier_from_label(label: &str) -> Option<&'static str> {
    TIERS
        .iter()
        .find(|tier| tier_label_es(tier) == label)
        .copied()
}

fn collector_mode_label(mode: RankedMode) -> &'static str {
    mode.label_es()
}

fn collector_mode_from_label(label: &str) -> RankedMode {
    if label == RankedMode::Flex.label_es() {
        RankedMode::Flex
    } else {
        RankedMode::SoloDuo
    }
}

fn role_from_label(label: &str) -> Role {
    Role::all_known()
        .into_iter()
        .find(|role| role.label_es() == label)
        .unwrap_or(Role::Mid)
}

fn phase_label_es(phase: &str) -> String {
    match phase {
        "ChampSelect" => "En selección de campeón".to_string(),
        "Lobby" => "En la sala".to_string(),
        "Matchmaking" => "Buscando partida".to_string(),
        "ReadyCheck" => "Partida encontrada".to_string(),
        "InProgress" => "Partida en curso".to_string(),
        "EndOfGame" => "Fin de la partida".to_string(),
        "None" => "Cliente abierto, sin partida".to_string(),
        other => format!("Fase del cliente: {other}"),
    }
}

fn shard_label(id: i64) -> &'static str {
    match id {
        5001 => "Vida escalada",
        5002 => "Armadura",
        5003 => "Resistencia mágica",
        5005 => "Velocidad de ataque",
        5007 => "Aceleración de habilidades",
        5008 => "Fuerza adaptable",
        5010 => "Velocidad de movimiento",
        5011 => "Vida",
        5013 => "Tenacidad",
        _ => "Fragmento",
    }
}

#[derive(Clone)]
struct IconPayload {
    label: String,
    path: Option<PathBuf>,
    /// Número de paso en la secuencia de compra ("" si no es un paso).
    step: String,
    /// Tooltip de objeto/runa/hechizo (v0.15), si Data Dragon lo da.
    tooltip: Option<Tooltip>,
}

#[derive(Clone)]
struct MatchupPayload {
    label: String,
    detail: String,
    path: Option<PathBuf>,
    highlighted: bool,
}

struct RecommendationPayload {
    champion_name: String,
    champion_initial: String,
    champion_icon: Option<PathBuf>,
    role_label: String,
    source_badge: String,
    winrate_label: String,
    skill_order_label: String,
    skill_sequence_label: String,
    has_opgg_url: bool,
    source_link_label: String,
    runes: Vec<IconPayload>,
    spells: Vec<IconPayload>,
    starter: Vec<IconPayload>,
    purchase: Vec<IconPayload>,
    components: Vec<IconPayload>,
    component_lines: Vec<String>,
    situational: Vec<IconPayload>,
    weak_counters: Vec<MatchupPayload>,
    strong_counters: Vec<MatchupPayload>,
    synergies: Vec<MatchupPayload>,
}

fn matchup_items(payloads: &[MatchupPayload]) -> ModelRc<MatchupItem> {
    let items: Vec<MatchupItem> = payloads
        .iter()
        .map(|payload| {
            let (icon, has_icon) = match &payload.path {
                Some(path) => match Image::load_from_path(path) {
                    Ok(image) => (image, true),
                    Err(_) => (Image::default(), false),
                },
                None => (Image::default(), false),
            };
            MatchupItem {
                icon,
                label: SharedString::from(payload.label.as_str()),
                detail: SharedString::from(payload.detail.as_str()),
                has_icon,
                highlighted: payload.highlighted,
            }
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn icon_items(payloads: &[IconPayload]) -> ModelRc<IconItem> {
    let items: Vec<IconItem> = payloads
        .iter()
        .map(|payload| {
            let (icon, has_icon) = match &payload.path {
                Some(path) => match Image::load_from_path(path) {
                    Ok(image) => (image, true),
                    Err(_) => (Image::default(), false),
                },
                None => (Image::default(), false),
            };
            let tooltip = payload.tooltip.as_ref();
            IconItem {
                icon,
                label: SharedString::from(payload.label.as_str()),
                has_icon,
                step: SharedString::from(payload.step.as_str()),
                tooltip_title: SharedString::from(
                    tooltip.map(|t| t.title.as_str()).unwrap_or_default(),
                ),
                tooltip_subtitle: SharedString::from(
                    tooltip
                        .map(|t| {
                            if t.spanish || t.subtitle.is_empty() {
                                t.subtitle.clone()
                            } else {
                                format!("{} · en inglés", t.subtitle)
                            }
                        })
                        .unwrap_or_default()
                        .as_str(),
                ),
                tooltip_stats: SharedString::from(
                    tooltip
                        .map(|t| t.stats.join("\n"))
                        .unwrap_or_default()
                        .as_str(),
                ),
                tooltip_body: SharedString::from(
                    tooltip.map(|t| t.body.as_str()).unwrap_or_default(),
                ),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

async fn icon_payload(
    cache_dir: &Path,
    url: Option<String>,
    file_name: String,
    label: String,
) -> IconPayload {
    icon_payload_with_tooltip(cache_dir, url, file_name, label, None).await
}

async fn icon_payload_with_tooltip(
    cache_dir: &Path,
    url: Option<String>,
    file_name: String,
    label: String,
    tooltip: Option<Tooltip>,
) -> IconPayload {
    let path = match url {
        Some(url) => cache_icon(cache_dir, &url, &file_name).await,
        None => None,
    };
    IconPayload {
        label,
        path,
        step: String::new(),
        tooltip,
    }
}

async fn build_payload(
    rec: &Recommendation,
    dd: &DataDragon,
    cache_dir: &Path,
    enemy_lane_champion_id: Option<i64>,
) -> RecommendationPayload {
    let champion_icon = match dd.champion_icon_url(rec.champion_id) {
        Some(url) => {
            cache_icon(
                cache_dir,
                &url,
                &format!("champion-{}.png", rec.champion_id),
            )
            .await
        }
        None => None,
    };

    let mut runes = Vec::new();
    for (index, id) in rec.rune_ids.iter().enumerate() {
        let label = dd
            .rune_name_display(*id)
            .map(str::to_string)
            .unwrap_or_else(|| shard_label(*id).to_string());
        let label = if index == 0 {
            match dd.style_name_display(rec.primary_style_id) {
                Some(style) => format!("{style}: {label}"),
                None => label,
            }
        } else if index == 4 {
            match dd.style_name_display(rec.sub_style_id) {
                Some(style) => format!("{style}: {label}"),
                None => label,
            }
        } else {
            label
        };
        runes.push(
            icon_payload_with_tooltip(
                cache_dir,
                dd.rune_icon_url(*id),
                format!("rune-{id}.png"),
                label,
                dd.rune_tooltip(*id),
            )
            .await,
        );
    }

    let mut spells = Vec::new();
    for id in &rec.spell_ids {
        let label = dd.spell_name_display(*id).unwrap_or("Hechizo").to_string();
        spells.push(
            icon_payload_with_tooltip(
                cache_dir,
                dd.spell_icon_url(*id),
                format!("spell-{id}.png"),
                label,
                dd.spell_tooltip(*id),
            )
            .await,
        );
    }

    // Orden de compra realista: primer objeto, botas, resto del núcleo.
    let purchase_ids = rec.purchase_sequence();
    let mut item_payloads = Vec::new();
    for ids in [
        &rec.starter_item_ids,
        &purchase_ids,
        &rec.situational_item_ids,
    ] {
        let mut payloads = Vec::new();
        for id in ids {
            let label = dd.item_name_display(*id).unwrap_or("Objeto").to_string();
            payloads.push(
                icon_payload_with_tooltip(
                    cache_dir,
                    Some(dd.item_icon_url(*id)),
                    format!("item-{id}.png"),
                    label,
                    dd.item_tooltip(*id),
                )
                .await,
            );
        }
        item_payloads.push(payloads);
    }
    let mut item_payloads = item_payloads.into_iter();
    let starter = item_payloads.next().unwrap_or_default();
    let mut purchase = item_payloads.next().unwrap_or_default();
    for (index, payload) in purchase.iter_mut().enumerate() {
        payload.step = (index + 1).to_string();
    }
    let situational = item_payloads.next().unwrap_or_default();

    // Ruta de componentes (v0.14) de la build mostrada: precios y
    // componentes desde Data Dragon, escenarios de vuelta a base.
    let route = component_route(rec, |id| dd.item_info(id));
    let component_lines = route.lines_es(|id| {
        dd.item_name_display(id)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Objeto {id}"))
    });
    let mut components = Vec::new();
    for step in &route.components {
        let label = format!(
            "{} · {} g",
            dd.item_name_display(step.item_id).unwrap_or("Objeto"),
            step.gold_total
        );
        components.push(
            icon_payload_with_tooltip(
                cache_dir,
                Some(dd.item_icon_url(step.item_id)),
                format!("item-{}.png", step.item_id),
                label,
                dd.item_tooltip(step.item_id),
            )
            .await,
        );
    }

    let winrate_label = match (rec.win_rate, rec.sample_size) {
        (Some(rate), Some(sample)) => format!("{:.1}% WR · {sample} partidas", rate * 100.0),
        (Some(rate), None) => format!("{:.1}% WR", rate * 100.0),
        _ => String::new(),
    };
    let source_badge = if rec.source.is_local() {
        // La local siempre etiquetada con parche y muestra.
        format!(
            "Local · parche {} · n={} · {}",
            rec.patch.as_deref().unwrap_or("?"),
            rec.sample_size.unwrap_or(0),
            rec.mode.label_es()
        )
    } else {
        match &rec.patch {
            Some(patch) => format!(
                "{} · {} · parche {patch}",
                rec.source.label_es(),
                rec.mode.label_es()
            ),
            None => format!("{} · {}", rec.source.label_es(), rec.mode.label_es()),
        }
    };

    let mut weak_counters = Vec::new();
    for entry in &rec.weak_counters {
        let icon = icon_payload(
            cache_dir,
            dd.champion_icon_url(entry.champion_id),
            format!("champion-{}.png", entry.champion_id),
            entry.champion_name.clone(),
        )
        .await;
        weak_counters.push(MatchupPayload {
            label: entry.champion_name.clone(),
            detail: format!("{:.0}% · {} partidas", entry.win_rate * 100.0, entry.play),
            path: icon.path,
            highlighted: enemy_lane_champion_id == Some(entry.champion_id),
        });
    }
    let mut strong_counters = Vec::new();
    for entry in &rec.strong_counters {
        let icon = icon_payload(
            cache_dir,
            dd.champion_icon_url(entry.champion_id),
            format!("champion-{}.png", entry.champion_id),
            entry.champion_name.clone(),
        )
        .await;
        strong_counters.push(MatchupPayload {
            label: entry.champion_name.clone(),
            detail: format!("{:.0}% · {} partidas", entry.win_rate * 100.0, entry.play),
            path: icon.path,
            highlighted: enemy_lane_champion_id == Some(entry.champion_id),
        });
    }
    let mut synergies = Vec::new();
    for entry in &rec.synergies {
        let icon = icon_payload(
            cache_dir,
            dd.champion_icon_url(entry.champion_id),
            format!("champion-{}.png", entry.champion_id),
            entry.champion_name.clone(),
        )
        .await;
        synergies.push(MatchupPayload {
            label: entry.champion_name.clone(),
            detail: format!(
                "{} · {:.0}% · {}",
                entry.position.label_es(),
                entry.win_rate * 100.0,
                entry.play
            ),
            path: icon.path,
            highlighted: false,
        });
    }

    RecommendationPayload {
        champion_name: rec.champion_name.clone(),
        champion_initial: rec
            .champion_name
            .chars()
            .next()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".to_string()),
        champion_icon,
        role_label: rec.role.label_es().to_string(),
        source_badge,
        winrate_label,
        skill_order_label: rec.skill_order.join("  →  "),
        skill_sequence_label: rec.skill_sequence.join(" "),
        has_opgg_url: rec.coachless_url.is_some() || rec.opgg_url.is_some(),
        source_link_label: if rec.coachless_url.is_some() {
            "Ver en Coachless".to_string()
        } else {
            "Ver en OP.GG".to_string()
        },
        runes,
        spells,
        starter,
        purchase,
        components,
        component_lines,
        situational,
        weak_counters,
        strong_counters,
        synergies,
    }
}

fn apply_payload(ui: &AppWindow, payload: RecommendationPayload) {
    ui.set_champion_name(SharedString::from(payload.champion_name.as_str()));
    ui.set_champion_initial(SharedString::from(payload.champion_initial.as_str()));
    match &payload.champion_icon {
        Some(path) => match Image::load_from_path(path) {
            Ok(image) => {
                ui.set_champion_icon(image);
                ui.set_has_champion_icon(true);
            }
            Err(_) => ui.set_has_champion_icon(false),
        },
        None => ui.set_has_champion_icon(false),
    }
    ui.set_role_label(SharedString::from(payload.role_label.as_str()));
    ui.set_source_badge(SharedString::from(payload.source_badge.as_str()));
    ui.set_winrate_label(SharedString::from(payload.winrate_label.as_str()));
    ui.set_skill_order_label(SharedString::from(payload.skill_order_label.as_str()));
    ui.set_skill_sequence_label(SharedString::from(payload.skill_sequence_label.as_str()));
    ui.set_has_opgg_url(payload.has_opgg_url);
    ui.set_source_link_label(SharedString::from(payload.source_link_label.as_str()));
    ui.set_rune_items(icon_items(&payload.runes));
    // Dos filas en la UI: rama principal (4) y secundaria + estadísticas.
    let split = payload.runes.len().min(4);
    ui.set_rune_primary_items(icon_items(&payload.runes[..split]));
    ui.set_rune_secondary_items(icon_items(&payload.runes[split..]));
    ui.set_spell_items(icon_items(&payload.spells));
    ui.set_starter_items(icon_items(&payload.starter));
    ui.set_purchase_items(icon_items(&payload.purchase));
    ui.set_component_items(icon_items(&payload.components));
    ui.set_component_lines(ModelRc::new(VecModel::from(
        payload
            .component_lines
            .iter()
            .map(|line| SharedString::from(line.as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_situational_items(icon_items(&payload.situational));
    ui.set_weak_counters(matchup_items(&payload.weak_counters));
    ui.set_strong_counters(matchup_items(&payload.strong_counters));
    ui.set_synergies(matchup_items(&payload.synergies));
    ui.set_can_apply(true);
}

fn set_status(weak: &slint::Weak<AppWindow>, message: String) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_status_message(SharedString::from(message.as_str()));
    });
}

/// Resumen de una línea de la recomendación de contraste.
fn contrast_summary(rec: &Recommendation, dd: &DataDragon) -> String {
    let source = if rec.source.is_local() {
        "Local".to_string()
    } else {
        rec.source.label_es().to_string()
    };
    let core_names: Vec<String> = rec
        .purchase_sequence()
        .iter()
        .map(|id| dd.item_name_display(*id).unwrap_or("Objeto").to_string())
        .collect();
    format!(
        "Contraste {source} · parche {} · n={} · winrate {} · compra: {}",
        rec.patch.as_deref().unwrap_or("?"),
        rec.sample_size
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".to_string()),
        rec.win_rate
            .map(|rate| format!("{:.1}%", rate * 100.0))
            .unwrap_or_else(|| "?".to_string()),
        core_names.join(", ")
    )
}

fn contrast_button_label(showing_contrast: bool, contrast: Option<&Recommendation>) -> String {
    match (showing_contrast, contrast) {
        (false, Some(rec)) => {
            if rec.source.is_local() {
                "Ver la local (contraste)".to_string()
            } else {
                "Ver la de OP.GG (contraste)".to_string()
            }
        }
        (true, _) => "Volver a la principal".to_string(),
        (false, None) => String::new(),
    }
}

/// Pinta en la UI el bloque de fuente/contraste según el estado.
fn paint_source_block(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (note, contrast_text, button_label, has_contrast) = {
        let guard = ctx.state.lock().unwrap();
        let contrast_text = match (&guard.contrast, &guard.dd) {
            (Some(rec), Some(dd)) => contrast_summary(rec, dd),
            _ => String::new(),
        };
        (
            guard.decision_note.clone(),
            contrast_text,
            contrast_button_label(guard.showing_contrast, guard.contrast.as_ref()),
            guard.contrast.is_some() && !guard.contrast_is_variant,
        )
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_source_note(SharedString::from(note.as_str()));
        ui.set_has_contrast(has_contrast);
        ui.set_contrast_text(SharedString::from(contrast_text.as_str()));
        ui.set_contrast_button_label(SharedString::from(button_label.as_str()));
    });
}

/// IDs del bloque «Componentes» para aplicar esta build (v0.14),
/// desde Data Dragon. Sin datos de precios, lista vacía y el item
/// set queda como siempre.
fn component_block_ids(ctx: &AppCtx, rec: &Recommendation) -> Vec<i64> {
    let dd = {
        let guard = ctx.state.lock().unwrap();
        guard.dd.clone()
    };
    match dd {
        Some(dd) => component_route(rec, |id| dd.item_info(id)).block_item_ids(),
        None => Vec::new(),
    }
}

/// Pinta el matchup en detalle contra el rival de línea (v0.14).
/// Solo en selección ranked con rival conocido y recomendación:
/// fuera de ahí la tarjeta no ocupa sitio. Evidencias etiquetadas
/// sin mezclar: agregado local del cruce, counter de OP.GG y tu
/// historial personal contra ese campeón.
fn paint_matchup(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let snapshot = {
        let guard = ctx.state.lock().unwrap();
        if guard.phase != "ChampSelect" || guard.blocked_message.is_some() || guard.manual_mode {
            None
        } else {
            match (
                guard.dd.clone(),
                guard.recommendation.clone(),
                guard.enemy_lane_champion_id,
            ) {
                (Some(dd), Some(rec), Some(enemy_id)) => Some((
                    dd,
                    rec,
                    enemy_id,
                    guard.bundle.clone(),
                    guard.store.clone(),
                    guard.personal_matches.clone(),
                )),
                _ => None,
            }
        }
    };
    let Some((dd, rec, enemy_id, bundle, store, matches)) = snapshot else {
        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.set_has_matchup(false);
            ui.set_matchup_title(SharedString::from(""));
            ui.set_matchup_headline(SharedString::from(""));
            ui.set_matchup_lines(ModelRc::new(VecModel::<SharedString>::default()));
        });
        return;
    };
    let enemy_name = dd
        .champion(enemy_id)
        .map(|champion| champion.name.clone())
        .unwrap_or_else(|| format!("Campeón {enemy_id}"));
    let local = match (&store, patch_of_version(&dd.version)) {
        (Some(store), Some(patch)) => {
            store.matchup_aggregate(rec.champion_id, rec.role, rec.mode, &patch, enemy_id)
        }
        _ => Default::default(),
    };
    let opgg_counter = bundle.as_ref().and_then(|bundle| {
        std::iter::once(&bundle.main)
            .chain(bundle.contrast.iter())
            .filter(|candidate| !candidate.source.is_local())
            .flat_map(|candidate| {
                candidate
                    .weak_counters
                    .iter()
                    .chain(candidate.strong_counters.iter())
            })
            .find(|counter| counter.champion_id == enemy_id)
            .cloned()
    });
    let personal_games: Vec<&PersonalMatch> = matches
        .iter()
        .filter(|game| {
            game.mode == rec.mode
                && game.champion_id == rec.champion_id
                && game.role == rec.role
                && game.enemy_champion_id == Some(enemy_id)
        })
        .collect();
    let personal = (!personal_games.is_empty()).then(|| {
        (
            personal_games.len() as u64,
            personal_games.iter().filter(|game| game.win).count() as u64,
        )
    });
    let detail = matchup_detail(
        &enemy_name,
        &local,
        opgg_counter.as_ref(),
        personal,
        |id| {
            dd.rune_name_display(id)
                .map(str::to_string)
                .unwrap_or_else(|| shard_label(id).to_string())
        },
        |id| {
            dd.item_name_display(id)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Objeto {id}"))
        },
    );
    let title = format!("Tu línea · {} vs {}", rec.champion_name, enemy_name);
    let headline = detail.headline;
    let lines: Vec<SharedString> = detail
        .lines
        .iter()
        .map(|line| SharedString::from(line.as_str()))
        .collect();
    let _ = weak.upgrade_in_event_loop(move |ui| {
        if ui.get_unsupported_mode() {
            ui.set_has_matchup(false);
            return;
        }
        ui.set_has_matchup(true);
        ui.set_matchup_title(SharedString::from(title.as_str()));
        ui.set_matchup_headline(SharedString::from(headline.as_str()));
        ui.set_matchup_lines(ModelRc::new(VecModel::from(lines)));
    });
}

/// Meta corta de una variante para su tarjeta: fuente y WR/muestra.
fn variant_meta(rec: &Recommendation) -> String {
    let source = if rec.source.is_local() {
        "Local"
    } else if matches!(rec.source, rift_core::model::RecommendationSource::Preset) {
        "Preset"
    } else if matches!(rec.source, rift_core::model::RecommendationSource::Pro) {
        "Leaguepedia"
    } else {
        "OP.GG"
    };
    match (rec.win_rate, rec.sample_size) {
        (Some(rate), Some(sample)) => format!("{source} · {:.1}% WR · n={sample}", rate * 100.0),
        (Some(rate), None) => format!("{source} · {:.1}% WR", rate * 100.0),
        _ => source.to_string(),
    }
}

/// Reconstruye las variantes de build desde el bundle guardado y el
/// draft visible, sin red. Respeta la variante elegida a mano; si no
/// hubo elección manual, la seleccionada es la recomendada (así el
/// auto-aplicar sigue al draft). Pinta selector, nota y la build de
/// la variante seleccionada.
fn rebuild_variants(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let snapshot = {
        let guard = ctx.state.lock().unwrap();
        let (Some(bundle), Some(dd)) = (guard.bundle.clone(), guard.dd.clone()) else {
            return;
        };
        let enemy_ids: Vec<i64> = guard
            .draft_state
            .as_ref()
            .map(|draft| {
                draft
                    .enemy_picks
                    .iter()
                    .map(|pick| pick.champion_id)
                    .collect()
            })
            .unwrap_or_default();
        (
            bundle,
            dd,
            enemy_ids,
            guard.selected_variant,
            guard.variant_user_chose,
            guard.enemy_lane_champion_id,
            guard.pro_rec.clone(),
            guard.coachless_candidates.clone(),
            guard.coachless_fetch_key,
        )
    };
    let (
        mut bundle,
        dd,
        enemy_ids,
        previous_selected,
        user_chose,
        enemy_lane,
        pro_rec,
        coachless_candidates,
        coachless_fetch_key,
    ) = snapshot;
    // Las candidatas Coachless compiten en la Experimental junto a
    // las de OP.GG/local, sin mezclarse: cada una lleva su fuente.
    if coachless_fetch_key == Some((bundle.main.champion_id, bundle.main.role)) {
        bundle.main.off_meta_candidates.extend(coachless_candidates);
    }
    let pro_rec = pro_rec
        .filter(|rec| rec.champion_id == bundle.main.champion_id && rec.role == bundle.main.role);
    let enemy_comp = analyze_composition(&enemy_ids, |id| dd.champion_profile(id).cloned());
    let set = build_variants(
        &bundle,
        dd.champion_profile(bundle.main.champion_id),
        &enemy_comp,
        pro_rec.as_ref(),
        |id| {
            dd.champion(id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| format!("Campeón {id}"))
        },
        |id| dd.item_name_display(id).unwrap_or("Objeto").to_string(),
        |id| dd.is_item(id),
    );
    let selected_id = match (user_chose, previous_selected) {
        (true, Some(id)) if set.get(id).is_some() => id,
        _ => set.recommended().id,
    };
    let selected = set.get(selected_id).unwrap().clone();
    // El contraste local que ya es la variante Mayor winrate no se
    // ofrece además como toggle: sería duplicar la misma opción.
    let contrast_is_variant = match (&bundle.contrast, set.get(VariantId::BestWinRate)) {
        (Some(contrast), Some(best)) => {
            contrast.source.is_local()
                && best.recommendation.rune_ids == contrast.rune_ids
                && best.recommendation.purchase_sequence() == contrast.purchase_sequence()
        }
        _ => false,
    };
    let items: Vec<VariantItem> = set
        .variants
        .iter()
        .map(|variant| VariantItem {
            title: SharedString::from(variant.title),
            meta: SharedString::from(variant_meta(&variant.recommendation).as_str()),
            recommended: variant.recommended,
            selected: variant.id == selected_id,
        })
        .collect();
    let mut note_parts = vec![selected.when_es.clone()];
    if let Some(reason) = &selected.recommend_reason {
        note_parts.push(format!("Recomendada: {reason}"));
    }
    if !selected.changes.is_empty() {
        note_parts.push(format!("Cambia: {}", selected.changes.join(" · ")));
    }
    let variant_note = note_parts.join(" — ");
    let missing_note = set.missing_winrate_note.clone().unwrap_or_default();
    let missing_off_meta_note = set.missing_off_meta_note.clone().unwrap_or_default();
    {
        let mut guard = ctx.state.lock().unwrap();
        guard.variants = Some(set);
        guard.selected_variant = Some(selected_id);
        guard.recommendation = Some(selected.recommendation.clone());
        guard.contrast_is_variant = contrast_is_variant;
    }
    let cache_dir = ctx.paths.cache_dir.clone();
    let rec = selected.recommendation;
    let ctx2 = ctx.clone();
    let weak2 = weak.clone();
    ctx.handle.clone().spawn(async move {
        let payload = build_payload(&rec, &dd, &cache_dir, enemy_lane).await;
        let _ = weak2.upgrade_in_event_loop(move |ui| {
            ui.set_variant_items(ModelRc::new(VecModel::from(items)));
            ui.set_variant_note(SharedString::from(variant_note.as_str()));
            ui.set_missing_winrate_note(SharedString::from(missing_note.as_str()));
            ui.set_missing_off_meta_note(SharedString::from(missing_off_meta_note.as_str()));
            if !ui.get_unsupported_mode() {
                apply_payload(&ui, payload);
            }
        });
        paint_source_block(&ctx2, &weak2);
        paint_matchup(&ctx2, &weak2);
        maybe_auto_apply(&ctx2, &weak2);
    });
}

/// Campeón y modo actuales para la tarjeta personal.
fn current_champion_mode(state: &AppState) -> (Option<ChampionRef>, RankedMode) {
    let champion = state
        .recommendation
        .as_ref()
        .map(|rec| ChampionRef {
            id: rec.champion_id,
            key: String::new(),
            name: rec.champion_name.clone(),
        })
        .or_else(|| {
            if state.manual_mode {
                state.manual_champion.clone()
            } else {
                state.auto_champion.clone()
            }
        });
    (champion, state.current_mode)
}

/// Texto de la tarjeta personal con lo que haya en el estado.
fn personal_text(state: &AppState) -> String {
    if !state.has_api_key {
        return String::new(); // La UI muestra la invitación a configurar.
    }
    if let Some(error) = &state.profile_error {
        return format!("No se pudo cargar tu perfil: {error}");
    }
    let Some(profile) = &state.profile else {
        return "Cargando tu perfil de Riot…".to_string();
    };
    let (champion, mode) = current_champion_mode(state);
    let mut lines = vec![format!(
        "{}#{} · {}",
        profile.account.game_name, profile.account.tag_line, profile.platform.label_es
    )];
    match profile.entry(mode) {
        Some(entry) => {
            let wr = entry
                .win_rate()
                .map(|rate| {
                    format!(
                        " · {:.0}% en {} partidas",
                        rate * 100.0,
                        entry.wins + entry.losses
                    )
                })
                .unwrap_or_default();
            lines.push(format!("{}: {}{wr}", mode.label_es(), entry.label_es()));
        }
        None => lines.push(format!("{}: sin rango todavía", mode.label_es())),
    }
    if let Some(champion) = &champion {
        match profile.mastery(champion.id) {
            Some(mastery) => lines.push(format!(
                "Maestría con {}: nivel {} · {} puntos",
                champion.name, mastery.level, mastery.points
            )),
            None => lines.push(format!("Sin maestría registrada con {}", champion.name)),
        }
        let mine: Vec<&PersonalMatch> = state
            .personal_matches
            .iter()
            .filter(|m| m.mode == mode)
            .collect();
        let with_champion: Vec<&&PersonalMatch> = mine
            .iter()
            .filter(|m| m.champion_id == champion.id)
            .collect();
        if !with_champion.is_empty() {
            let wins = with_champion.iter().filter(|m| m.win).count();
            let kills: i64 = with_champion.iter().map(|m| m.kills).sum();
            let deaths: i64 = with_champion.iter().map(|m| m.deaths).sum();
            let assists: i64 = with_champion.iter().map(|m| m.assists).sum();
            let cs: i64 = with_champion.iter().map(|m| m.cs).sum();
            let duration: i64 = with_champion.iter().map(|m| m.duration_secs).sum();
            let kda = (kills + assists) as f64 / deaths.max(1) as f64;
            let cs_min = if duration > 0 {
                cs as f64 / (duration as f64 / 60.0)
            } else {
                0.0
            };
            lines.push(format!(
                "Tú con {} en {} (últimas {} partidas de la cola): {} victorias ({:.0}%) · KDA {:.2} · {:.1} CS/min",
                champion.name,
                mode.label_es(),
                mine.len(),
                wins,
                wins as f64 / with_champion.len() as f64 * 100.0,
                kda,
                cs_min
            ));
        } else if state.personal_loading {
            lines.push("Cargando tus últimas partidas…".to_string());
        } else if !mine.is_empty() {
            lines.push(format!(
                "Sin partidas recientes con {} en {}",
                champion.name,
                mode.label_es()
            ));
        }
    }
    lines.join("\n")
}

fn paint_personal(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let text = {
        let guard = ctx.state.lock().unwrap();
        personal_text(&guard)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_personal_text(SharedString::from(text.as_str()));
    });
}

/// Etiqueta del bracket del colector según perfil y ajustes.
fn bracket_label(state: &AppState) -> String {
    let mode =
        RankedMode::from_queue_id(state.settings.collector_queue_id).unwrap_or(RankedMode::SoloDuo);
    if let Some(profile) = &state.profile {
        if let Some(entry) = profile.entry(mode) {
            let division = if is_apex_tier(&entry.tier) {
                "I".to_string()
            } else {
                entry.rank.clone()
            };
            return format!(
                "Bracket del colector: tu rango {} {} en {} (automático). \
                 Los selectores de abajo son el respaldo sin rango o sin clave.",
                tier_label_es(&entry.tier),
                division,
                mode.label_es()
            );
        }
    }
    format!(
        "Bracket del colector: respaldo manual {} {} en {}. \
         Con clave y rango, se usará tu rango real.",
        tier_label_es(&state.settings.collector_tier),
        state.settings.collector_division,
        mode.label_es()
    )
}

fn paint_bracket(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let label = {
        let guard = ctx.state.lock().unwrap();
        bracket_label(&guard)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_collector_bracket_label(SharedString::from(label.as_str()));
    });
}

/// Carga tu perfil de Riot una sola vez (cuenta, rango, maestrías).
/// Identidad: cliente LCU si está abierto (con autodetección de región),
/// si no el Riot ID manual de ajustes. Sin clave no se llama a nada.
fn ensure_profile(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    {
        let mut guard = ctx.state.lock().unwrap();
        if guard.riot.is_none() || guard.profile.is_some() || guard.profile_loading {
            return;
        }
        guard.profile_loading = true;
        guard.profile_error = None;
    }
    paint_personal(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let result = load_profile(&ctx).await;
        let entries = {
            let mut guard = ctx.state.lock().unwrap();
            guard.profile_loading = false;
            match result {
                Ok(profile) => {
                    let entries = profile.entries.clone();
                    guard.profile = Some(profile);
                    guard.profile_error = None;
                    Some(entries)
                }
                Err(error) => {
                    guard.profile_error = Some(error);
                    None
                }
            }
        };
        if let Some(entries) = entries {
            // Instantánea de arranque: la referencia del LP de hoy.
            record_snapshots(&ctx, &entries);
        }
        paint_personal(&ctx, &weak);
        paint_bracket(&ctx, &weak);
        paint_session(&ctx, &weak);
        ensure_personal_data(&ctx, &weak);
    });
}

async fn load_profile(ctx: &AppCtx) -> Result<Profile, String> {
    let (riot, settings) = {
        let guard = ctx.state.lock().unwrap();
        (
            guard.riot.clone().ok_or("sin clave de Riot configurada")?,
            guard.settings.clone(),
        )
    };

    // Identidad y región: primero el cliente, luego el respaldo manual.
    let mut platform = Platform::from_id(&settings.platform_id).unwrap_or_default();
    let mut identity: Option<(String, String)> = None;
    if let Ok(client) = LcuClient::connect() {
        if let Some(region) = client.region().await {
            if let Some(detected) = Platform::from_lcu_region(&region) {
                platform = detected;
            }
        }
        if let Ok(summoner) = client.current_summoner().await {
            if !summoner.tag_line.is_empty() {
                identity = Some((summoner.game_name.clone(), summoner.tag_line.clone()));
            }
        }
    }
    let (name, tag) = identity.unwrap_or_else(|| {
        (
            settings.riot_id_name.trim().to_string(),
            settings
                .riot_id_tag
                .trim()
                .trim_start_matches('#')
                .to_string(),
        )
    });
    if name.is_empty() || tag.is_empty() {
        return Err("abre el cliente de League o escribe tu Riot ID en los ajustes".to_string());
    }

    // Si la plataforma detectada difiere, se recrea el cliente y se guarda.
    let riot = if riot.platform() != platform {
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.settings.platform_id = platform.id.to_string();
            guard.riot =
                riot_client_if_configured(load_riot_api_key().ok().flatten().as_deref(), platform);
        }
        ctx.save_settings();
        ctx.state
            .lock()
            .unwrap()
            .riot
            .clone()
            .ok_or("no se pudo recrear el cliente de Riot")?
    } else {
        riot
    };

    let account = riot
        .account_by_riot_id(&name, &tag)
        .await
        .map_err(|e| e.to_string())?;
    let entries = riot
        .league_entries_by_puuid(&account.puuid)
        .await
        .map_err(|e| e.to_string())?;
    let masteries = riot
        .champion_masteries(&account.puuid)
        .await
        .map_err(|e| e.to_string())?;
    ctx.log.log(&format!(
        "perfil de Riot cargado: {}#{} en {}",
        account.game_name, account.tag_line, platform.id
    ));
    Ok(Profile {
        account,
        platform,
        entries,
        masteries,
    })
}

/// Inicio y fin del día natural local en segundos Unix.
fn local_day_range() -> (i64, i64) {
    let today = chrono::Local::now().date_naive();
    let midnight = |date: chrono::NaiveDate| {
        date.and_hms_opt(0, 0, 0)
            .and_then(|naive| naive.and_local_timezone(chrono::Local).earliest())
            .map(|dt| dt.timestamp())
            .unwrap_or(0)
    };
    let start = midnight(today);
    // Mañana a medianoche local: correcto también en cambios de hora.
    let end = today.succ_opt().map(midnight).unwrap_or(start + 86_400);
    (start, end)
}

fn format_local_time(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn format_local_date(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%d/%m").to_string())
        .unwrap_or_default()
}

/// Recarga instantáneas y partidas personales desde el SQLite local al
/// estado en memoria. Sin red: se usa al arrancar y tras guardar datos.
fn reload_local_session_data(ctx: &AppCtx) {
    let store = ctx.state.lock().unwrap().store.clone();
    let Some(store) = store else { return };
    let since = rift_core::model::now_unix() as i64 - 40 * 86_400;
    let snapshots = store.snapshots(None, since);
    let personal = store.personal_matches(300);
    let mut guard = ctx.state.lock().unwrap();
    guard.snapshots = snapshots;
    guard.personal_matches = personal;
}

/// Guarda instantáneas de las entradas de liga actuales (deduplicadas
/// en el almacén) y actualiza la cadencia periódica.
fn record_snapshots(ctx: &AppCtx, entries: &[LeagueEntry]) {
    let store = ctx.state.lock().unwrap().store.clone();
    let now = rift_core::model::now_unix() as i64;
    if let Some(store) = store {
        for entry in entries {
            if let Some(snapshot) = LeagueSnapshot::from_entry(entry, now) {
                if store.record_snapshot(&snapshot) {
                    ctx.log.log(&format!(
                        "instantánea de liga guardada: {} {}",
                        snapshot.mode.label_es(),
                        snapshot.label_es()
                    ));
                }
            }
        }
    }
    ctx.state.lock().unwrap().last_snapshot_attempt_unix = now;
    reload_local_session_data(ctx);
}

/// Evalúa el guardarraíl con los datos de hoy. El aviso se marca en el
/// almacén para que salga una vez por umbral y día, aunque reinicies.
fn update_guardrail(ctx: &AppCtx) {
    let (day_start, day_end) = local_day_range();
    let (alerts, store) = {
        let guard = ctx.state.lock().unwrap();
        let stats = day_stats(&guard.personal_matches, day_start, day_end);
        (
            evaluate_guardrails(
                &stats,
                guard.settings.guardrail_loss_streak,
                guard.settings.guardrail_games_today,
            ),
            guard.store.clone(),
        )
    };
    let mut messages = Vec::new();
    for alert in alerts {
        let already = store
            .as_ref()
            .map(|store| store.guardrail_alert_shown(day_start, alert.kind(), alert.threshold()))
            .unwrap_or(false);
        if !already {
            if let Some(store) = &store {
                store.mark_guardrail_alert(day_start, alert.kind(), alert.threshold());
            }
            ctx.log
                .log(&format!("guardarraíl alcanzado: {}", alert.message_es()));
            messages.push(alert.message_es());
        }
    }
    if !messages.is_empty() {
        ctx.state.lock().unwrap().guardrail_alert = messages.join("\n");
    }
}

/// Pinta el plan de aprendizaje semanal (v0.15) desde tus datos
/// locales: partidas, pool, LP y muestra del colector.
fn paint_learning_plan(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (lines, recommendation) = {
        let guard = ctx.state.lock().unwrap();
        let mode = guard.session_mode;
        let collector_sample = match (&guard.store, &guard.dd) {
            (Some(store), Some(dd)) => match patch_of_version(&dd.version) {
                Some(patch) => guard
                    .settings
                    .pool
                    .iter()
                    .map(|entry| {
                        store.observation_count(entry.champion_id, entry.role, mode, &patch)
                    })
                    .sum(),
                None => 0,
            },
            _ => 0,
        };
        let plan = learning_plan(
            &guard.personal_matches,
            &guard.settings.pool,
            &guard.snapshots,
            mode,
            collector_sample,
            rift_core::model::now_unix() as i64,
        );
        (plan.lines, plan.recommendation)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_learning_lines(ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_learning_recommendation(SharedString::from(recommendation.as_str()));
    });
}

/// Pinta las notas de parche de tu pool (v0.15): solo si el parche
/// cambió y no las descartaste para este parche.
fn paint_patch_notes(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (show, title, lines, note) = {
        let guard = ctx.state.lock().unwrap();
        match &guard.patch_snapshots {
            None => (false, String::new(), Vec::new(), String::new()),
            Some((current, previous)) => {
                if guard.settings.dismissed_patch_notes == current.patch {
                    (false, String::new(), Vec::new(), String::new())
                } else {
                    let pool_ids: Vec<i64> = guard
                        .settings
                        .pool
                        .iter()
                        .map(|entry| entry.champion_id)
                        .collect();
                    let (item_ids, rune_ids) = match &guard.recommendation {
                        Some(rec) => (rec.all_item_ids(), rec.rune_ids.clone()),
                        None => (Vec::new(), Vec::new()),
                    };
                    let title = format!("Cambios del parche {} para tu pool", current.patch);
                    match previous {
                        Some(previous) => {
                            let lines =
                                patch_notes(previous, current, &pool_ids, &item_ids, &rune_ids);
                            let note = if lines.is_empty() {
                                format!(
                                    "Sin cambios en tu pool ni en tu build actual entre {} y {}.",
                                    previous.patch, current.patch
                                )
                            } else if item_ids.is_empty() {
                                "Objetos y runas se comparan cuando tengas una build recomendada."
                                    .to_string()
                            } else {
                                String::new()
                            };
                            (true, title, lines, note)
                        }
                        None => (
                            true,
                            title,
                            Vec::new(),
                            if guard.patch_notes_note.is_empty() {
                                "Sin datos del parche anterior (ni caché ni red): no se puede comparar."
                                    .to_string()
                            } else {
                                guard.patch_notes_note.clone()
                            },
                        ),
                    }
                }
            }
        }
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_show_patch_notes(show);
        ui.set_patch_notes_title(SharedString::from(title.as_str()));
        ui.set_patch_notes_lines(ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_patch_notes_note(SharedString::from(note.as_str()));
    });
}

/// Descarga (con caché por versión) las fotos del parche actual y el
/// anterior para tu pool y pinta las notas. En segundo plano: nunca
/// bloquea la selección.
fn ensure_patch_notes(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let pool_keys: Vec<String> = {
        let guard = ctx.state.lock().unwrap();
        if guard.patch_snapshots.is_some() {
            // Soltar el mutex antes de pintar: paint_* vuelve a bloquearlo
            // y el hilo se quedaría esperando a sí mismo (app congelada).
            drop(guard);
            paint_patch_notes(ctx, weak);
            return;
        }
        match &guard.dd {
            Some(dd) => guard
                .settings
                .pool
                .iter()
                .filter_map(|entry| dd.champion(entry.champion_id).map(|c| c.key.clone()))
                .collect(),
            None => return,
        }
    };
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        match load_patch_snapshots(&ctx.paths.cache_dir, &pool_keys).await {
            Ok(snapshots) => {
                ctx.log.log(&format!(
                    "notas de parche: foto {} contra {}",
                    snapshots.0.patch,
                    snapshots
                        .1
                        .as_ref()
                        .map(|p| p.patch.as_str())
                        .unwrap_or("sin anterior")
                ));
                ctx.state.lock().unwrap().patch_snapshots = Some(snapshots);
            }
            Err(e) => {
                ctx.log.log(&format!("notas de parche no cargadas: {e}"));
                ctx.state.lock().unwrap().patch_notes_note =
                    format!("Sin datos del parche anterior: {e}");
            }
        }
        paint_patch_notes(&ctx, &weak);
    });
}

/// Pinta sesión de hoy, gráfica de LP y panel de pool desde el estado.
fn paint_session(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (day_start, day_end) = local_day_range();
    let (
        session_text,
        session_lines,
        mode_label,
        graph_commands,
        graph_note,
        graph_max,
        graph_min,
        pool_note,
        pool_lines,
        guardrail_alert,
    ) = {
        let guard = ctx.state.lock().unwrap();
        let stats = day_stats(&guard.personal_matches, day_start, day_end);
        let streak_text = match stats.streak {
            0 => "sin racha".to_string(),
            n if n > 0 => format!("racha de {n} victoria(s)"),
            n => format!("racha de {} derrota(s)", -n),
        };
        let mut lines = vec![format!(
            "{}V–{}D hoy · {streak_text}",
            stats.wins, stats.losses
        )];
        for mode in [RankedMode::SoloDuo, RankedMode::Flex] {
            let net = net_lp_today(&guard.snapshots, mode, day_start);
            let latest_label = guard
                .snapshots
                .iter()
                .rfind(|s| s.mode == mode)
                .map(|s| s.label_es());
            let text = match (net.delta, net.reference) {
                (Some(delta), NetLpReference::BeforeToday) => {
                    format!("{}: {delta:+} LP hoy", mode.label_es())
                }
                (Some(delta), NetLpReference::FirstToday) => {
                    format!("{}: {delta:+} LP desde que abriste la app", mode.label_es())
                }
                _ => String::new(),
            };
            if !text.is_empty() || latest_label.is_some() {
                lines.push(match (text.is_empty(), latest_label) {
                    (false, Some(label)) => format!("{text} · ahora {label}"),
                    (false, None) => text,
                    (true, Some(label)) => format!("{}: ahora {label}", mode.label_es()),
                    (true, None) => unreachable!(),
                });
            }
        }
        if !guard.has_api_key {
            lines.push("Sin clave de Riot: datos locales sin actualizar.".to_string());
        } else if guard.personal_loading {
            lines.push("Actualizando tus partidas recientes…".to_string());
        }
        let session_text = lines.join("\n");
        let session_lines: Vec<SharedString> = stats
            .games_today
            .iter()
            .take(8)
            .map(|game| {
                let result = if game.win { "Victoria" } else { "Derrota" };
                let enemy = game
                    .enemy_champion_name
                    .as_deref()
                    .map(|name| format!(" vs {name}"))
                    .unwrap_or_default();
                SharedString::from(
                    format!(
                        "{} · {} con {} {}{} ({}) · {}/{}/{} · {} min",
                        format_local_time(game.ended_at_unix),
                        result,
                        game.champion_name,
                        game.role.label_es(),
                        enemy,
                        game.mode.label_es(),
                        game.kills,
                        game.deaths,
                        game.assists,
                        (game.duration_secs / 60).max(0),
                    )
                    .as_str(),
                )
            })
            .collect();

        // Gráfica de LP del modo elegido, últimos 30 días.
        let mode = guard.session_mode;
        let since = rift_core::model::now_unix() as i64 - 30 * 86_400;
        let series = lp_series(&guard.snapshots, mode, since);
        let (graph_commands, graph_note, graph_max, graph_min) = if series.len() < 2 {
            (String::new(), String::new(), String::new(), String::new())
        } else {
            let min_value = series.iter().map(|p| p.1).min().unwrap_or(0);
            let max_value = series.iter().map(|p| p.1).max().unwrap_or(0);
            let span = (max_value - min_value).max(40) as f64;
            let first_at = series.first().map(|p| p.0).unwrap_or(since);
            let last_at = series.last().map(|p| p.0).unwrap_or(since);
            let time_span = (last_at - first_at).max(3600) as f64;
            let commands = series
                .iter()
                .enumerate()
                .map(|(index, (at, value, _))| {
                    let x = 4.0 + (*at - first_at) as f64 / time_span * 212.0;
                    let y = 36.0 - (*value - min_value) as f64 / span * 32.0;
                    format!("{} {x:.1} {y:.1}", if index == 0 { "M" } else { "L" })
                })
                .collect::<Vec<_>>()
                .join(" ");
            // Etiquetas del eje: extremos y cambios de tier/división.
            let mut tier_changes: Vec<String> = Vec::new();
            let mut previous_label = String::new();
            for (at, _, label) in &series {
                let rank_part = label.split('·').next().unwrap_or(label).trim();
                if rank_part != previous_label {
                    tier_changes.push(format!("{} {rank_part}", format_local_date(*at)));
                    previous_label = rank_part.to_string();
                }
            }
            let max_label = series
                .iter()
                .max_by_key(|p| p.1)
                .map(|p| format!("Máx: {} ({})", p.2, format_local_date(p.0)))
                .unwrap_or_default();
            let min_label = series
                .iter()
                .min_by_key(|p| p.1)
                .map(|p| format!("Mín: {} ({})", p.2, format_local_date(p.0)))
                .unwrap_or_default();
            (
                commands,
                format!("Cambios de rango: {}", tier_changes.join(" → ")),
                max_label,
                min_label,
            )
        };

        // Panel de tu pool en el modo elegido.
        let pool: Vec<(i64, String, Role)> = guard
            .settings
            .pool
            .iter()
            .map(|entry| (entry.champion_id, entry.champion_name.clone(), entry.role))
            .collect();
        let (pool_note, pool_lines) = if pool.is_empty() {
            (String::new(), Vec::new())
        } else if !guard.has_api_key && guard.personal_matches.is_empty() {
            (
                "Configura tu clave de Riot en Ajustes.".to_string(),
                Vec::new(),
            )
        } else {
            let panel = pool_panel(&guard.personal_matches, &pool, mode);
            let lines = panel
                .iter()
                .map(|entry| {
                    if entry.games == 0 {
                        return SharedString::from(
                            format!(
                                "{} {}: sin partidas recientes en {}",
                                entry.champion_name,
                                entry.role.label_es(),
                                mode.label_es()
                            )
                            .as_str(),
                        );
                    }
                    let matchup = |label: &str, m: &Option<(String, u64, u64)>| {
                        m.as_ref().map(|(name, games, wins)| {
                            format!(
                                " · {label} vs {name}: {wins}/{games} (muestra pequeña)"
                            )
                        })
                        .unwrap_or_default()
                    };
                    SharedString::from(
                        format!(
                            "{} {}: {} partidas · {:.0}% victorias · KDA {:.2} · {:.1} CS/min · {:.0} daño/min{}{}",
                            entry.champion_name,
                            entry.role.label_es(),
                            entry.games,
                            entry.win_rate().unwrap_or(0.0) * 100.0,
                            entry.kda().unwrap_or(0.0),
                            entry.cs_per_min().unwrap_or(0.0),
                            entry.damage_per_min().unwrap_or(0.0),
                            matchup("mejor", &entry.best_matchup),
                            matchup("peor", &entry.worst_matchup),
                        )
                        .as_str(),
                    )
                })
                .collect::<Vec<_>>();
            (String::new(), lines)
        };

        (
            session_text,
            session_lines,
            mode.label_es().to_string(),
            graph_commands,
            graph_note,
            graph_max,
            graph_min,
            pool_note,
            pool_lines,
            guard.guardrail_alert.clone(),
        )
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_session_text(SharedString::from(session_text.as_str()));
        ui.set_session_lines(ModelRc::new(VecModel::from(session_lines)));
        ui.set_session_mode_label(SharedString::from(mode_label.as_str()));
        ui.set_lp_graph_commands(SharedString::from(graph_commands.as_str()));
        ui.set_lp_graph_note(SharedString::from(graph_note.as_str()));
        ui.set_lp_graph_max_label(SharedString::from(graph_max.as_str()));
        ui.set_lp_graph_min_label(SharedString::from(graph_min.as_str()));
        ui.set_pool_panel_note(SharedString::from(pool_note.as_str()));
        ui.set_pool_panel_lines(ModelRc::new(VecModel::from(pool_lines)));
        ui.set_guardrail_alert(SharedString::from(guardrail_alert.as_str()));
    });
    paint_postgame_analysis(ctx, weak);
    paint_learning_plan(ctx, weak);
    paint_patch_notes(ctx, weak);
}

/// Etiqueta corta de una partida para el selector postpartida.
fn postgame_match_label(game: &PersonalMatch) -> String {
    format!(
        "{} · {} · {} {}",
        game.champion_name,
        if game.win { "V" } else { "D" },
        format_local_date(game.ended_at_unix),
        format_local_time(game.ended_at_unix),
    )
}

/// Pinta la tarjeta de análisis postpartida (v0.12) desde el estado:
/// selector de las últimas 5, gráfica de oro, lectura y detalle.
fn paint_postgame_analysis(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (
        labels,
        selected_index,
        title,
        note,
        reading,
        lane_lines,
        objective_lines,
        bracket_lines,
        bracket_note,
        graph_commands,
        zero_commands,
        marks_commands,
        max_label,
        min_label,
        final_label,
    ) = {
        let guard = ctx.state.lock().unwrap();
        let recent: Vec<&PersonalMatch> = guard.personal_matches.iter().take(5).collect();
        let labels: Vec<SharedString> = recent
            .iter()
            .map(|game| SharedString::from(postgame_match_label(game).as_str()))
            .collect();
        let selected_index = guard
            .postgame_selected_match_id
            .as_ref()
            .and_then(|id| recent.iter().position(|game| &game.match_id == id))
            .unwrap_or(0) as i32;
        let selected = recent.get(selected_index as usize).copied();
        let analysis = guard.postgame_analysis.as_ref().filter(|analysis| {
            selected
                .map(|game| game.match_id == analysis.match_id)
                .unwrap_or(false)
        });

        let title = match (selected, analysis) {
            (Some(game), _) => format!(
                "{} {} · {} · {} · {} min",
                game.champion_name,
                game.role.label_es(),
                if game.win { "Victoria" } else { "Derrota" },
                game.mode.label_es(),
                (game.duration_secs / 60).max(0),
            ),
            _ => String::new(),
        };
        let note = if recent.is_empty() {
            if guard.has_api_key {
                "Sin partidas ranked recientes todavía.".to_string()
            } else {
                "Configura tu clave de Riot en Ajustes para analizar tus partidas.".to_string()
            }
        } else if analysis.is_some() {
            String::new()
        } else if guard.postgame_loading_for.is_some() {
            "Descargando la timeline de la partida…".to_string()
        } else if !guard.postgame_error.is_empty() {
            guard.postgame_error.clone()
        } else if !guard.has_api_key {
            "Sin clave de Riot no se puede descargar la timeline.".to_string()
        } else {
            "Timeline no disponible para esta partida.".to_string()
        };

        if let Some(analysis) = analysis {
            let reading: Vec<SharedString> = analysis
                .reading
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect();
            let mut lane_lines: Vec<SharedString> = analysis
                .lane_snapshots
                .iter()
                .map(|snapshot| {
                    SharedString::from(
                        format!(
                            "Min {} · oro {} · CS {} · XP {}",
                            snapshot.minute,
                            format_gold(snapshot.gold_diff),
                            format_gold(snapshot.cs_diff),
                            format_gold(snapshot.xp_diff),
                        )
                        .as_str(),
                    )
                })
                .collect();
            let minutes = |list: &[i64]| {
                if list.is_empty() {
                    "—".to_string()
                } else {
                    list.iter()
                        .map(|minute| format!("{minute}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            };
            lane_lines.push(SharedString::from(
                format!(
                    "Asesinatos: {} · Muertes: {}",
                    minutes(&analysis.kill_minutes),
                    minutes(&analysis.death_minutes),
                )
                .as_str(),
            ));
            let objective_lines: Vec<SharedString> = analysis
                .objectives
                .iter()
                .map(|objective| {
                    SharedString::from(
                        format!(
                            "{}' {} · {}",
                            objective.minute,
                            objective.label,
                            if objective.mine { "tu equipo" } else { "rival" },
                        )
                        .as_str(),
                    )
                })
                .collect();

            // Comparación con tu bracket local del mismo parche.
            let patch = analysis.patch.clone().or_else(|| {
                guard
                    .dd
                    .as_ref()
                    .and_then(|dd| patch_of_version(&dd.version))
            });
            let (bracket_lines, bracket_note) = match (&guard.store, &patch) {
                (Some(store), Some(patch)) => {
                    let bracket = store.bracket_stats(
                        analysis.champion_id,
                        analysis.role,
                        analysis.mode,
                        patch,
                    );
                    match bracket_comparison_lines(analysis, &bracket) {
                        Some(lines) => (
                            lines
                                .iter()
                                .map(|line| SharedString::from(line.as_str()))
                                .collect::<Vec<_>>(),
                            format!(
                                "Bracket local: {} {} en el parche {patch} (n={}).",
                                analysis.champion_name,
                                analysis.role.label_es(),
                                bracket.games,
                            ),
                        ),
                        None => (
                            Vec::new(),
                            format!(
                                "Bracket local: n={} de {} {} en el parche {patch}; \
                                 hacen falta {MIN_BRACKET_SAMPLE} para comparar. \
                                 El colector lo irá llenando.",
                                bracket.games,
                                analysis.champion_name,
                                analysis.role.label_es(),
                            ),
                        ),
                    }
                }
                _ => (
                    Vec::new(),
                    "Bracket local: sin parche de referencia para comparar.".to_string(),
                ),
            };

            // Gráfica de diferencia de oro (viewbox 220×40 como la de LP).
            let max_minute = analysis
                .gold_diff_series
                .last()
                .map(|p| p.0)
                .unwrap_or(1)
                .max(1) as f64;
            let max_abs = analysis
                .gold_diff_max
                .abs()
                .max(analysis.gold_diff_min.abs())
                .max(1_000) as f64;
            let x_of = |minute: i64| 4.0 + minute as f64 / max_minute * 212.0;
            let y_of = |diff: i64| 20.0 - diff as f64 / max_abs * 16.0;
            let graph_commands = analysis
                .gold_diff_series
                .iter()
                .enumerate()
                .map(|(index, (minute, diff))| {
                    format!(
                        "{} {:.1} {:.1}",
                        if index == 0 { "M" } else { "L" },
                        x_of(*minute),
                        y_of(*diff)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let zero_commands = format!("M 4 {:.1} L 216 {:.1}", y_of(0), y_of(0));
            // Marcas de objetivos: tick abajo si es tuyo, arriba si es rival.
            let marks_commands = analysis
                .objectives
                .iter()
                .map(|objective| {
                    let x = x_of(objective.minute);
                    if objective.mine {
                        format!("M {x:.1} 34 L {x:.1} 38")
                    } else {
                        format!("M {x:.1} 2 L {x:.1} 6")
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");

            (
                labels,
                selected_index,
                title,
                note,
                reading,
                lane_lines,
                objective_lines,
                bracket_lines,
                bracket_note,
                graph_commands,
                zero_commands,
                marks_commands,
                format!("Máx {}", format_gold(analysis.gold_diff_max)),
                format!("Mín {}", format_gold(analysis.gold_diff_min)),
                format!("Final {}", format_gold(analysis.gold_diff_final)),
            )
        } else {
            (
                labels,
                selected_index,
                title,
                note,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            )
        }
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_postgame_match_labels(ModelRc::new(VecModel::from(labels)));
        ui.set_postgame_selected_index(selected_index);
        ui.set_postgame_analysis_title(SharedString::from(title.as_str()));
        ui.set_postgame_analysis_note(SharedString::from(note.as_str()));
        ui.set_postgame_reading_lines(ModelRc::new(VecModel::from(reading)));
        ui.set_postgame_lane_lines(ModelRc::new(VecModel::from(lane_lines)));
        ui.set_postgame_objective_lines(ModelRc::new(VecModel::from(objective_lines)));
        ui.set_postgame_bracket_lines(ModelRc::new(VecModel::from(bracket_lines)));
        ui.set_postgame_bracket_note(SharedString::from(bracket_note.as_str()));
        ui.set_gold_graph_commands(SharedString::from(graph_commands.as_str()));
        ui.set_gold_zero_commands(SharedString::from(zero_commands.as_str()));
        ui.set_gold_marks_commands(SharedString::from(marks_commands.as_str()));
        ui.set_gold_max_label(SharedString::from(max_label.as_str()));
        ui.set_gold_min_label(SharedString::from(min_label.as_str()));
        ui.set_gold_final_label(SharedString::from(final_label.as_str()));
    });
}

/// Asegura el análisis de la partida elegida (o la última): primero la
/// caché local; si no está y hay clave y perfil, descarga detalle y
/// timeline una vez y guarda el análisis derivado.
fn ensure_postgame_analysis(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (match_id, riot, puuid, store) = {
        let mut guard = ctx.state.lock().unwrap();
        let Some(game) = guard
            .personal_matches
            .iter()
            .find(|game| {
                guard
                    .postgame_selected_match_id
                    .as_ref()
                    .map(|id| id == &game.match_id)
                    .unwrap_or(false)
            })
            .or_else(|| guard.personal_matches.first())
            .cloned()
        else {
            drop(guard);
            paint_postgame_analysis(ctx, weak);
            return;
        };
        if guard.postgame_selected_match_id.is_none() {
            guard.postgame_selected_match_id = Some(game.match_id.clone());
        }
        if guard
            .postgame_analysis
            .as_ref()
            .map(|analysis| analysis.match_id == game.match_id)
            .unwrap_or(false)
            || guard.postgame_loading_for.as_deref() == Some(game.match_id.as_str())
        {
            drop(guard);
            paint_postgame_analysis(ctx, weak);
            return;
        }
        // Caché local primero: funciona también sin clave.
        if let Some(cached) = guard
            .store
            .as_ref()
            .and_then(|store| store.postgame_analysis(&game.match_id))
        {
            guard.postgame_analysis = Some(cached);
            guard.postgame_error.clear();
            drop(guard);
            paint_postgame_analysis(ctx, weak);
            return;
        }
        let (Some(riot), Some(profile)) = (guard.riot.clone(), guard.profile.clone()) else {
            drop(guard);
            paint_postgame_analysis(ctx, weak);
            return;
        };
        guard.postgame_loading_for = Some(game.match_id.clone());
        guard.postgame_error.clear();
        (
            game.match_id.clone(),
            riot,
            profile.account.puuid.clone(),
            guard.store.clone(),
        )
    };
    paint_postgame_analysis(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let result = async {
            let detail = riot.match_detail(&match_id).await?;
            let timeline = riot.match_timeline(&match_id).await?;
            Ok::<_, rift_core::riot::RiotError>((detail, timeline))
        }
        .await;
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.postgame_loading_for = None;
            match result {
                Ok((detail, timeline)) => {
                    match rift_core::postgame::analyze_postgame(&detail, &timeline, &puuid) {
                        Some(analysis) => {
                            if let Some(store) = &store {
                                store.record_postgame_analysis(&analysis);
                            }
                            ctx.log.log(&format!(
                                "análisis postpartida calculado y cacheado: {match_id}"
                            ));
                            guard.postgame_analysis = Some(analysis);
                            guard.postgame_error.clear();
                        }
                        None => {
                            guard.postgame_error =
                                "La timeline de esta partida no trae datos utilizables."
                                    .to_string();
                        }
                    }
                }
                Err(e) => {
                    ctx.log
                        .log(&format!("análisis postpartida no cargado: {e}"));
                    guard.postgame_error = format!("No se pudo descargar la timeline: {e}");
                }
            }
        }
        paint_postgame_analysis(&ctx, &weak);
    });
}

/// Descarga tus últimas 50 partidas de cada modo ranked que no estén ya
/// en la caché local. Sin clave o sin perfil no se llama a nada.
fn ensure_personal_data(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (riot, puuid, store) = {
        let mut guard = ctx.state.lock().unwrap();
        if guard.riot.is_none() || guard.profile.is_none() || guard.personal_loading {
            return;
        }
        guard.personal_loading = true;
        (
            guard.riot.clone().unwrap(),
            guard.profile.as_ref().unwrap().account.puuid.clone(),
            guard.store.clone(),
        )
    };
    paint_session(ctx, weak);
    paint_personal(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        for mode in [RankedMode::SoloDuo, RankedMode::Flex] {
            let ids = match riot.match_ids(&puuid, mode, 0, 50).await {
                Ok(ids) => ids,
                Err(e) => {
                    ctx.log
                        .log(&format!("historial {} no cargado: {e}", mode.label_es()));
                    continue;
                }
            };
            let mut downloaded = 0usize;
            for id in &ids {
                let cached = store
                    .as_ref()
                    .map(|store| store.has_personal_match(id))
                    .unwrap_or(false);
                if cached {
                    continue;
                }
                match riot.match_detail(id).await {
                    Ok(detail) => {
                        if let (Some(store), Some(personal)) =
                            (&store, PersonalMatch::from_detail(&detail, &puuid))
                        {
                            store.record_personal_match(&personal);
                            downloaded += 1;
                        }
                    }
                    Err(e) => {
                        ctx.log
                            .log(&format!("partida personal {id} no cargada: {e}"));
                    }
                }
            }
            if downloaded > 0 {
                ctx.log.log(&format!(
                    "partidas personales nuevas guardadas ({}): {downloaded}",
                    mode.label_es()
                ));
            }
            reload_local_session_data(&ctx);
            update_guardrail(&ctx);
            paint_session(&ctx, &weak);
            paint_personal(&ctx, &weak);
        }
        ctx.state.lock().unwrap().personal_loading = false;
        paint_session(&ctx, &weak);
        paint_personal(&ctx, &weak);
        ensure_postgame_analysis(&ctx, &weak);
    });
}

/// Refresca tus entradas de liga, guarda instantánea y repinta.
/// Se usa al terminar una partida y cada 15 minutos con la app abierta.
fn refresh_league_snapshot(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (riot, puuid) = {
        let mut guard = ctx.state.lock().unwrap();
        if guard.riot.is_none() || guard.profile.is_none() || guard.snapshot_refreshing {
            return;
        }
        guard.snapshot_refreshing = true;
        guard.last_snapshot_attempt_unix = rift_core::model::now_unix() as i64;
        (
            guard.riot.clone().unwrap(),
            guard.profile.as_ref().unwrap().account.puuid.clone(),
        )
    };
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        match riot.league_entries_by_puuid(&puuid).await {
            Ok(entries) => {
                if let Some(profile) = ctx.state.lock().unwrap().profile.as_mut() {
                    profile.entries = entries.clone();
                }
                record_snapshots(&ctx, &entries);
            }
            Err(e) => {
                ctx.log
                    .log(&format!("instantánea de liga no refrescada: {e}"));
            }
        }
        ctx.state.lock().unwrap().snapshot_refreshing = false;
        paint_personal(&ctx, &weak);
        paint_bracket(&ctx, &weak);
        paint_session(&ctx, &weak);
    });
}

/// Rol principal de la pool (el más repetido) para la tier list.
fn main_pool_role(settings: &AppSettings) -> Role {
    let mut best = Role::Jungle;
    let mut best_count = 0;
    for role in Role::all_known() {
        let count = settings.pool.iter().filter(|e| e.role == role).count();
        if count > best_count {
            best_count = count;
            best = role;
        }
    }
    best
}

/// Pinta la tarjeta Meta desde el estado (pool destacada con ★).
fn paint_meta(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (role_label, lines, changes, note) = {
        let guard = ctx.state.lock().unwrap();
        let pool_ids: Vec<i64> = guard
            .settings
            .pool
            .iter()
            .filter(|entry| entry.role == guard.meta_role)
            .map(|entry| entry.champion_id)
            .collect();
        let format_entry = |entry: &rift_core::meta::TierEntry, pool: bool| {
            format!(
                "{}{} · {} · #{} · {:.1}% WR · {:.1}% pick",
                if pool { "★ " } else { "" },
                entry.champion_name,
                entry.tier_label(),
                entry.rank,
                entry.win_rate * 100.0,
                entry.pick_rate * 100.0
            )
        };
        let (lines, changes, note) = match &guard.meta {
            Some(meta) => {
                let mut lines: Vec<String> = meta
                    .entries
                    .iter()
                    .filter(|entry| pool_ids.contains(&entry.champion_id))
                    .map(|entry| format_entry(entry, true))
                    .collect();
                lines.extend(
                    meta.entries
                        .iter()
                        .filter(|entry| !pool_ids.contains(&entry.champion_id))
                        .take(10)
                        .map(|entry| format_entry(entry, false)),
                );
                let age_hours =
                    (rift_core::model::now_unix().saturating_sub(meta.fetched_at_unix)) / 3600;
                let note = format!(
                    "Parche {} · Datos: OP.GG · {} · ★ = tu pool",
                    meta.patch.as_deref().unwrap_or("?"),
                    if age_hours == 0 {
                        "actualizado hace menos de 1 h".to_string()
                    } else {
                        format!("actualizado hace {age_hours} h")
                    }
                );
                (lines, meta.patch_changes.clone(), note)
            }
            None => (
                Vec::new(),
                Vec::new(),
                guard
                    .meta_error
                    .clone()
                    .unwrap_or_else(|| "Descargando tier list de OP.GG…".to_string()),
            ),
        };
        (guard.meta_role.label_es().to_string(), lines, changes, note)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_meta_role_label(SharedString::from(role_label.as_str()));
        ui.set_meta_lines(ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_meta_changes(ModelRc::new(VecModel::from(
            changes
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_meta_note(SharedString::from(note.as_str()));
    });
}

/// Descarga (o sirve de caché 24 h) la tier list del rol mostrado.
fn ensure_meta(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (role, provider, pool_ids) = {
        let mut guard = ctx.state.lock().unwrap();
        if guard.meta_loading || guard.provider.is_none() {
            drop(guard);
            paint_meta(ctx, weak);
            return;
        }
        guard.meta_loading = true;
        let pool_ids = guard
            .settings
            .pool
            .iter()
            .filter(|entry| entry.role == guard.meta_role)
            .map(|entry| entry.champion_id)
            .collect::<Vec<_>>();
        (guard.meta_role, guard.provider.clone().unwrap(), pool_ids)
    };
    paint_meta(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let result = provider.lane_meta(role, &pool_ids).await;
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.meta_loading = false;
            match result {
                Ok(meta) => {
                    if guard.meta_role == role {
                        if !meta.patch_changes.is_empty() {
                            ctx.log.log(&format!(
                                "meta: cambios de parche para tu pool: {}",
                                meta.patch_changes.join(" · ")
                            ));
                        }
                        guard.meta = Some(meta);
                        guard.meta_error = None;
                    }
                }
                Err(e) => {
                    ctx.log.log(&format!("meta no descargado: {e}"));
                    guard.meta_error = Some(format!("Sin tier list: {e}"));
                }
            }
        }
        paint_meta(&ctx, &weak);
    });
}

/// Pinta la tarjeta Pro de la pool.
fn paint_pro(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (lines, note) = {
        let guard = ctx.state.lock().unwrap();
        let lines: Vec<String> = guard
            .pro_stats
            .iter()
            .map(|stats| {
                let items: Vec<&str> = stats
                    .top_items
                    .iter()
                    .take(3)
                    .map(|(name, _)| name.as_str())
                    .collect();
                format!(
                    "{} {} · {} partidas pro · {:.0}% WR · {} · parche {} · {}",
                    stats.champion_name,
                    stats.role.label_es(),
                    stats.games,
                    stats.win_rate().unwrap_or(0.0) * 100.0,
                    stats.keystone.as_deref().unwrap_or("sin clave"),
                    stats.latest_patch.as_deref().unwrap_or("?"),
                    items.join(", ")
                )
            })
            .collect();
        let note = if guard.pro_status.is_empty() {
            format!("{LEAGUEPEDIA_ATTRIBUTION} · caché local de días.")
        } else {
            guard.pro_status.clone()
        };
        (lines, note)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_pro_lines(ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|line| SharedString::from(line.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_pro_note(SharedString::from(note.as_str()));
    });
}

/// Cliente Leaguepedia con login si hay credenciales guardadas.
/// Devuelve (cliente, anónimo). El login fallido no bloquea: se sigue
/// en anónimo y se dice en el estado.
async fn leaguepedia_client(ctx: &AppCtx) -> (Option<LeaguepediaClient>, bool, Option<String>) {
    let (username, has_password) = {
        let guard = ctx.state.lock().unwrap();
        (
            guard.settings.fandom_username.clone(),
            guard.has_fandom_password,
        )
    };
    let mut client = match LeaguepediaClient::new() {
        Ok(client) => client,
        Err(e) => return (None, true, Some(e.to_string())),
    };
    if username.trim().is_empty() || !has_password {
        return (Some(client), true, None);
    }
    match load_fandom_bot_password() {
        Ok(Some(password)) => match client.login(username.trim(), &password).await {
            Ok(()) => (Some(client), false, None),
            Err(e) => {
                ctx.log
                    .log(&format!("login Leaguepedia falló, sigo anónimo: {e}"));
                (Some(client), true, Some(e.to_string()))
            }
        },
        _ => (Some(client), true, None),
    }
}

/// Filas pro de un campeón+rol: caché fresca primero; si no, una
/// consulta espaciada y a caché. Si la red falla, caché caducada.
async fn pro_rows(
    ctx: &AppCtx,
    client: &mut Option<LeaguepediaClient>,
    anonymous: bool,
    champion: &ChampionRef,
    role: Role,
) -> Result<(Vec<rift_core::leaguepedia::ProGameRow>, bool), String> {
    let cache = ProCache::new(ctx.paths.cache_dir.join("leaguepedia"));
    let now = rift_core::model::now_unix();
    if let Some((rows, cached_anonymous)) = cache.load_fresh(champion.id, role, now) {
        return Ok((rows, cached_anonymous));
    }
    let Some(client) = client.as_mut() else {
        return cache
            .load_any(champion.id, role)
            .ok_or_else(|| "sin cliente Leaguepedia ni caché".to_string());
    };
    match client.champion_rows(&champion.name, role, 50).await {
        Ok(rows) => {
            let _ = cache.save(champion.id, role, &rows, anonymous);
            Ok((rows, anonymous))
        }
        Err(e) => cache
            .load_any(champion.id, role)
            .ok_or_else(|| e.to_string()),
    }
}

/// Resumen pro de la pool en segundo plano (consultas espaciadas;
/// con caché fresca no hay red).
fn ensure_pro_pool(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (pool, dd) = {
        let mut guard = ctx.state.lock().unwrap();
        if guard.pro_loading || guard.dd.is_none() || guard.settings.pool.is_empty() {
            drop(guard);
            paint_pro(ctx, weak);
            return;
        }
        guard.pro_loading = true;
        (guard.settings.pool.clone(), guard.dd.clone().unwrap())
    };
    paint_pro(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let (mut client, anonymous, login_error) = leaguepedia_client(&ctx).await;
        let mut stats = Vec::new();
        let mut first_error: Option<String> = login_error;
        for entry in &pool {
            let Some(champion) = dd.champion(entry.champion_id).cloned() else {
                continue;
            };
            match pro_rows(&ctx, &mut client, anonymous, &champion, entry.role).await {
                Ok((rows, row_anonymous)) => {
                    if let Some(stat) =
                        aggregate_pro_stats(&rows, &champion, entry.role, row_anonymous)
                    {
                        stats.push(stat);
                    }
                }
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.pro_loading = false;
            if !stats.is_empty() {
                guard.pro_stats = stats;
            }
            guard.pro_status = match (&first_error, anonymous) {
                (Some(error), _) => format!("{error} · {LEAGUEPEDIA_ATTRIBUTION}."),
                (None, true) => format!("Modo anónimo (caché 7 días). {LEAGUEPEDIA_ATTRIBUTION}."),
                (None, false) => format!("Con tu cuenta de Fandom. {LEAGUEPEDIA_ATTRIBUTION}."),
            };
        }
        paint_pro(&ctx, &weak);
    });
}

/// Variante Pro para la recomendación actual, si Leaguepedia la
/// sostiene. Una consulta cacheada por campeón+rol; al llegar se
/// reconstruyen las variantes sin refetch de la principal.
fn ensure_pro_current(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (champion, role, mode, dd, principal) = {
        let mut guard = ctx.state.lock().unwrap();
        let (Some(bundle), Some(dd)) = (guard.bundle.clone(), guard.dd.clone()) else {
            return;
        };
        let key = (bundle.main.champion_id, bundle.main.role);
        if guard.pro_fetch_key == Some(key) {
            return;
        }
        guard.pro_fetch_key = Some(key);
        let champion = ChampionRef {
            id: bundle.main.champion_id,
            key: String::new(),
            name: bundle.main.champion_name.clone(),
        };
        (
            champion,
            bundle.main.role,
            bundle.main.mode,
            dd,
            bundle.main.clone(),
        )
    };
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let (mut client, anonymous, _) = leaguepedia_client(&ctx).await;
        match pro_rows(&ctx, &mut client, anonymous, &champion, role).await {
            Ok((rows, _)) => {
                let pro = build_pro_recommendation(
                    &rows,
                    &champion,
                    role,
                    mode,
                    &dd,
                    Some(&principal),
                    rift_core::model::now_unix(),
                );
                if let Some(pro) = pro {
                    ctx.log.log(&format!(
                        "variante Pro disponible: {} ({} partidas pro)",
                        pro.champion_name,
                        pro.sample_size.unwrap_or(0)
                    ));
                    {
                        let mut guard = ctx.state.lock().unwrap();
                        // Solo si sigue siendo el campeón en pantalla.
                        if guard.bundle.as_ref().map(|bundle| bundle.main.champion_id)
                            == Some(champion.id)
                        {
                            guard.pro_rec = Some(pro);
                        }
                    }
                    rebuild_variants(&ctx, &weak);
                }
            }
            Err(e) => {
                ctx.log.log(&format!("datos pro no obtenidos: {e}"));
            }
        }
    });
}

/// Pide en segundo plano las opciones WPA de Coachless para la
/// recomendación actual (v0.18) y reconstruye variantes al llegar,
/// como la Pro. Con el ajuste desactivado no se le pide nada; si
/// Coachless falla o no hay candidata, la Experimental sale de las
/// demás fuentes o no sale, sin inventar.
fn ensure_coachless_current(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (champion_id, champion_key, role, dd, principal) = {
        let mut guard = ctx.state.lock().unwrap();
        if !should_fetch_coachless(&guard.settings) {
            return;
        }
        let (Some(bundle), Some(dd)) = (guard.bundle.clone(), guard.dd.clone()) else {
            return;
        };
        let key = (bundle.main.champion_id, bundle.main.role);
        if guard.coachless_fetch_key == Some(key) {
            return;
        }
        guard.coachless_fetch_key = Some(key);
        let champion_key = dd
            .champion(bundle.main.champion_id)
            .map(|champion| champion.key.clone())
            .unwrap_or_else(|| bundle.main.champion_name.clone());
        (
            bundle.main.champion_id,
            champion_key,
            bundle.main.role,
            dd,
            bundle.main.clone(),
        )
    };
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let Ok(client) = CoachlessClient::new() else {
            return;
        };
        let cache = CoachlessCache::new(ctx.paths.cache_dir.join("coachless"));
        let Some(data) = coachless_data_cached(&client, &cache, champion_id, role).await else {
            ctx.log
                .log("Coachless no devolvió datos; la Experimental sigue con las demás fuentes");
            return;
        };
        let candidates = data.candidates(
            &principal,
            &champion_key,
            |id| dd.item_name_display(id).unwrap_or("Objeto").to_string(),
            |id| dd.spell_name_display(id).unwrap_or("Hechizo").to_string(),
        );
        ctx.log.log(&format!(
            "Coachless {}: {} candidata(s) WPA para la Experimental",
            data.patch,
            candidates.len()
        ));
        {
            let mut guard = ctx.state.lock().unwrap();
            // Solo si sigue siendo el campeón en pantalla y el ajuste
            // sigue activado.
            if guard.settings.use_coachless
                && guard
                    .bundle
                    .as_ref()
                    .map(|bundle| (bundle.main.champion_id, bundle.main.role))
                    == Some((champion_id, role))
            {
                guard.coachless_candidates = candidates;
            } else {
                return;
            }
        }
        rebuild_variants(&ctx, &weak);
    });
}

/// Pide la recomendación para el campeón/rol activos (manual o detectado).
fn fetch_recommendation(ctx: &AppCtx, weak: slint::Weak<AppWindow>, force: bool) {
    let (champion, role, mode, provider) = {
        let mut guard = ctx.state.lock().unwrap();
        // Puerta solo-rankeds: con partida activa no ranked no se pide nada,
        // ni siquiera en modo manual.
        if let Some(message) = &guard.blocked_message {
            let message = message.clone();
            drop(guard);
            set_status(&weak, message);
            return;
        }
        let (champion, role) = if guard.manual_mode {
            (guard.manual_champion.clone(), guard.manual_role)
        } else {
            (guard.auto_champion.clone(), guard.auto_role)
        };
        let (Some(champion), Some(provider)) = (champion, guard.provider.clone()) else {
            return;
        };
        let mode = guard.current_mode;
        let key = (champion.id, role, mode);
        if !force && guard.last_fetch_key == Some(key) {
            return;
        }
        guard.last_fetch_key = Some(key);
        (champion, role, mode, provider)
    };

    ctx.log.log(&format!(
        "recomendación pedida: {} {} {}",
        champion.name,
        role.label_es(),
        mode.label_es()
    ));
    set_status(
        &weak,
        format!("Buscando recomendación para {}…", champion.name),
    );
    let ctx = ctx.clone();
    ctx.handle.clone().spawn(async move {
        match provider.recommendation(&champion, role, mode).await {
            Ok(bundle) => {
                ctx.log.log(&format!(
                    "recomendación obtenida: {} ({}) · {}",
                    bundle.main.champion_name,
                    bundle.main.source.label_es(),
                    bundle.decision_note
                ));
                {
                    let mut guard = ctx.state.lock().unwrap();
                    guard.recommendation = Some(bundle.main.clone());
                    guard.contrast = bundle.contrast.clone();
                    guard.showing_contrast = false;
                    guard.decision_note = bundle.decision_note.clone();
                    guard.bundle = Some(bundle);
                    guard.selected_variant = None;
                    guard.variant_user_chose = false;
                    guard.pro_rec = None;
                    guard.pro_fetch_key = None;
                    guard.coachless_candidates = Vec::new();
                    guard.coachless_fetch_key = None;
                }
                set_status(
                    &weak,
                    "Recomendación lista. Pulsa «Aplicar al cliente» cuando quieras.".into(),
                );
                paint_source_block(&ctx, &weak);
                ensure_profile(&ctx, &weak);
                ensure_personal_data(&ctx, &weak);
                paint_personal(&ctx, &weak);
                refresh_draft(&ctx, &weak);
                rebuild_variants(&ctx, &weak);
                ensure_pro_current(&ctx, &weak);
                ensure_coachless_current(&ctx, &weak);
            }
            Err(e) => {
                ctx.log.log(&format!("recomendación fallida: {e}"));
                {
                    let mut guard = ctx.state.lock().unwrap();
                    guard.last_fetch_key = None;
                }
                set_status(&weak, e.to_string());
            }
        }
    });
}

/// Abre una URL conocida (OP.GG, Coachless, Leaguepedia o la release)
/// en el navegador. Nunca una URL arbitraria de una respuesta de red.
fn open_opgg_url(url: &str) {
    if !url.starts_with("https://op.gg/")
        && !url.starts_with("https://coachless.gg/builds/")
        && !url.starts_with("https://lol.fandom.com/")
        && !url.starts_with("https://github.com/fmanso/rift-companion/releases/")
    {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Fecha y hora local cortas para estados del colector.
fn format_unix_short(unix: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|dt| dt.format("%d/%m %H:%M").to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn format_unix_time(unix: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// Pinta el panel de cobertura de la pool (Ajustes → Colector local):
/// muestra del parche, barras hacia n=50 y n=500, parche anterior y
/// estimación de tandas con el ritmo observado.
fn paint_coverage(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (note, items) = {
        let guard = ctx.state.lock().unwrap();
        let (Some(store), Some(dd)) = (&guard.store, &guard.dd) else {
            return;
        };
        let Some(patch) = patch_of_version(&dd.version) else {
            return;
        };
        let mode = RankedMode::from_queue_id(guard.settings.collector_queue_id)
            .unwrap_or(RankedMode::SoloDuo);
        let report = coverage_report(store, &guard.settings.pool, mode, &patch);
        let last = match (report.last_collected_unix, report.last_run_new_matches) {
            (Some(finished), Some(new_matches)) => format!(
                " · última tanda {} (+{new_matches})",
                format_unix_short(finished)
            ),
            _ => " · sin tandas registradas".to_string(),
        };
        let note = format!(
            "Parche {} · {} · {} partidas del parche · {} en total{last}",
            report.patch,
            mode.label_es(),
            report.patch_processed_matches,
            report.total_processed_matches
        );
        let items: Vec<CoverageItem> = report
            .entries
            .iter()
            .map(|entry| {
                let mut parts = vec![format!("n={}/500", entry.sample)];
                if entry.winrate_reached() {
                    parts.push("Mayor winrate ✓".to_string());
                } else {
                    parts.push(format!("Mayor winrate {}/50", entry.sample));
                }
                if let Some((previous_patch, previous_sample)) = &entry.previous_patch {
                    parts.push(format!(
                        "parche {previous_patch}: n={previous_sample} (no suma)"
                    ));
                }
                if !entry.local_reached() {
                    match entry.estimated_batches_to_local {
                        Some(batches) => {
                            parts.push(format!("~{batches} tandas para 500 al ritmo observado"))
                        }
                        None => parts.push("sin ritmo observado para estimar".to_string()),
                    }
                }
                CoverageItem {
                    title: SharedString::from(
                        format!(
                            "{} {}",
                            entry.entry.champion_name,
                            entry.entry.role.label_es()
                        )
                        .as_str(),
                    ),
                    detail: SharedString::from(parts.join(" · ").as_str()),
                    local_progress: entry.local_progress() as f32,
                    winrate_progress: entry.winrate_progress() as f32,
                }
            })
            .collect();
        (note, items)
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_coverage_note(SharedString::from(note.as_str()));
        ui.set_coverage_items(ModelRc::new(VecModel::from(items)));
    });
}

/// Texto discreto del estado automático, calculado desde el estado y
/// la última tanda registrada.
fn auto_collect_status_text(state: &AppState) -> String {
    if !state.settings.auto_collect {
        return "Automático apagado.".to_string();
    }
    let running = state.collector_progress.lock().unwrap().running;
    if running {
        return if state.collector_automatic {
            "Automático en marcha…".to_string()
        } else {
            "Colector manual en marcha; el automático espera.".to_string()
        };
    }
    if !state.has_api_key {
        return "Automático en espera: falta tu clave de Riot.".to_string();
    }
    if state.settings.pool.is_empty() {
        return "Automático en espera: define tu pool.".to_string();
    }
    if state.dd.is_none() {
        return "Automático en espera: cargando datos…".to_string();
    }
    if state.store.is_none() {
        return "Automático en espera: almacén local no disponible.".to_string();
    }
    if state.profile.is_none() && state.profile_error.is_none() {
        return "Automático en espera: cargando tu perfil…".to_string();
    }
    let now = rift_core::model::now_unix() as i64;
    let last_run = state
        .store
        .as_ref()
        .and_then(|store| store.latest_collector_run());
    let decision = auto_collect_decision(AutoCollectInputs {
        enabled: true,
        has_api_key: true,
        pool_empty: false,
        running: false,
        phase: &state.phase,
        now_unix: now,
        last_finished_unix: last_run
            .as_ref()
            .map(|run| run.finished_at_unix)
            .or_else(|| {
                state
                    .store
                    .as_ref()
                    .and_then(|store| store.latest_processed_match_seen_at())
            }),
        next_attempt_unix: state.next_auto_collect_at_unix,
    });
    let last_text = match &last_run {
        Some(run) => format!(
            "Última tanda {} (+{}).",
            format_unix_short(run.finished_at_unix),
            run.new_matches
        ),
        None => match state
            .store
            .as_ref()
            .and_then(|store| store.latest_processed_match_seen_at())
        {
            Some(seen_at) => format!("Última recolección {}.", format_unix_short(seen_at)),
            None => "Sin tandas todavía.".to_string(),
        },
    };
    match decision {
        AutoCollectDecision::Start => format!("{last_text} Próxima tanda: ahora."),
        AutoCollectDecision::Wait { next_at_unix, .. } => {
            format!("{last_text} Próxima ~{}.", format_unix_time(next_at_unix))
        }
        AutoCollectDecision::BusyPhase => {
            format!("{last_text} En pausa durante selección/partida.")
        }
        _ => last_text,
    }
}

fn paint_auto_collect_status(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let text = {
        let mut guard = ctx.state.lock().unwrap();
        let text = auto_collect_status_text(&guard);
        if guard.auto_collect_status_text == text {
            return;
        }
        guard.auto_collect_status_text = text.clone();
        text
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_auto_collect_status(SharedString::from(text.as_str()));
    });
}

/// Detiene la tanda automática en curso por el motivo dado. La manual
/// nunca se toca desde el programador.
fn stop_auto_collector(ctx: &AppCtx, reason: CollectorStopReason) {
    let mut guard = ctx.state.lock().unwrap();
    if !guard.collector_automatic
        || !guard.collector_progress.lock().unwrap().running
        || guard.collector_stop_reason.is_some()
    {
        return;
    }
    guard.collector_stop_reason = Some(reason);
    guard.collector_stop.store(true, Ordering::Relaxed);
    drop(guard);
    ctx.log.log(match reason {
        CollectorStopReason::BusyPhase => {
            "colector automático pausado: selección o partida en curso"
        }
        CollectorStopReason::Disabled => "colector automático detenido: ajuste desactivado",
        CollectorStopReason::MissingRequirements => {
            "colector automático detenido: falta clave o pool"
        }
        CollectorStopReason::Manual => "colector detenido por el usuario",
    });
}

/// Programador del colector automático. Se llama desde el polling del
/// cliente (1 s) y al cambiar ajustes; la decisión pura de cadencia
/// vive en `rift_core::coverage`. Nunca arranca sin ajuste, sin clave,
/// sin pool, durante selección/partida ni con otra tanda en marcha.
fn maybe_auto_collect(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let snapshot = {
        let guard = ctx.state.lock().unwrap();
        let running = guard.collector_progress.lock().unwrap().running;
        (
            guard.settings.auto_collect,
            guard.has_api_key,
            guard.settings.pool.is_empty(),
            running,
            guard.collector_automatic,
            guard.phase.clone(),
            guard.dd.is_some(),
            guard.profile.is_some() || guard.profile_error.is_some(),
            guard.profile_loading || guard.personal_loading,
            guard.next_auto_collect_at_unix,
            guard.store.as_ref().and_then(|store| {
                store
                    .latest_collector_run()
                    .map(|run| run.finished_at_unix)
                    .or_else(|| store.latest_processed_match_seen_at())
            }),
        )
    };
    let (
        enabled,
        has_key,
        pool_empty,
        running,
        automatic_running,
        phase,
        has_dd,
        profile_ready,
        interactive_loading,
        next_attempt,
        last_finished,
    ) = snapshot;

    if running {
        if automatic_running {
            if !enabled {
                stop_auto_collector(ctx, CollectorStopReason::Disabled);
            } else if !has_key || pool_empty {
                stop_auto_collector(ctx, CollectorStopReason::MissingRequirements);
            } else if rift_core::coverage::phase_blocks_auto_collect(&phase) {
                stop_auto_collector(ctx, CollectorStopReason::BusyPhase);
            }
        }
        paint_auto_collect_status(ctx, weak);
        return;
    }

    // Sin Data Dragon no se conoce el parche; sin perfil se esperaría
    // a conocer tu bracket real en vez de muestrear el de respaldo.
    // Las cargas interactivas (perfil, tus partidas) van primero.
    if enabled && has_key && !pool_empty && (!has_dd || !profile_ready || interactive_loading) {
        if has_key && !profile_ready {
            ensure_profile(ctx, weak);
        }
        paint_auto_collect_status(ctx, weak);
        return;
    }

    let now = rift_core::model::now_unix() as i64;
    let decision = auto_collect_decision(AutoCollectInputs {
        enabled,
        has_api_key: has_key,
        pool_empty,
        running,
        phase: &phase,
        now_unix: now,
        last_finished_unix: last_finished,
        next_attempt_unix: next_attempt,
    });
    match decision {
        AutoCollectDecision::Start => {
            ctx.log.log("colector automático: toca tanda por cadencia");
            if !start_collector(ctx, weak, true) {
                ctx.state.lock().unwrap().next_auto_collect_at_unix =
                    Some(now + AUTO_COLLECT_RETRY_SECS);
                ctx.log
                    .log("colector automático: no se pudo arrancar; reintento en 2 minutos");
            }
        }
        AutoCollectDecision::Wait { next_at_unix, .. } => {
            ctx.state.lock().unwrap().next_auto_collect_at_unix = Some(next_at_unix);
        }
        _ => {}
    }
    paint_auto_collect_status(ctx, weak);
}

/// Estado inicial del colector: cobertura acumulada de la pool en el
/// parche actual, sin arrancar nada.
fn paint_collector_status(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    paint_coverage(ctx, weak);
    paint_auto_collect_status(ctx, weak);
    let text = {
        let guard = ctx.state.lock().unwrap();
        let (Some(store), Some(dd)) = (&guard.store, &guard.dd) else {
            return;
        };
        let Some(patch) = patch_of_version(&dd.version) else {
            return;
        };
        let mode = RankedMode::from_queue_id(guard.settings.collector_queue_id)
            .unwrap_or(RankedMode::SoloDuo);
        if guard.settings.pool.is_empty() {
            format!(
                "Pool vacía. Añade tus campeones y pulsa «Guardar pool». \
                 Partidas en tu almacén local: {}.",
                store.processed_matches()
            )
        } else {
            let counts: Vec<String> = guard
                .settings
                .pool
                .iter()
                .map(|entry| {
                    format!(
                        "{} {}: n={}",
                        entry.champion_name,
                        entry.role.label_es(),
                        store.observation_count(entry.champion_id, entry.role, mode, &patch)
                    )
                })
                .collect();
            format!(
                "Muestra local en el parche {patch} ({}): {}. \
                 Con n≥500 por campeón, la recomendación local manda sobre OP.GG.",
                mode.label_es(),
                counts.join(" · ")
            )
        }
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        if !ui.get_collector_running() {
            ui.set_collector_status(SharedString::from(text.as_str()));
        }
    });
}

/// Firma del draft visible: si no cambia, no se recalcula el asistente.
fn draft_signature(state: &AppState, draft: &ChampSelectState) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}",
        draft.draft_phase,
        draft.ally_ban_ids,
        draft.enemy_ban_ids,
        draft.ally_picks,
        draft.enemy_picks,
        draft.local_role,
        state.current_mode.slug(),
        state.recommendation.as_ref().map(|rec| rec.champion_id),
    )
}

/// Evidencia de counters de un campeón de la pool desde el bundle
/// (principal y contraste) más los matchups locales. Sin duplicar
/// rival: el dato local manda sobre OP.GG para el mismo matchup.
fn pool_counter_evidence(
    provider: &CompositeProvider,
    bundle: Option<&rift_core::provider::RecommendationBundle>,
    champion_id: i64,
    role: Role,
    mode: RankedMode,
) -> Vec<MatchupEvidence> {
    let mut evidence: Vec<MatchupEvidence> = provider.local_matchups(champion_id, role, mode);
    if let Some(bundle) = bundle {
        for rec in std::iter::once(&bundle.main).chain(bundle.contrast.iter()) {
            if rec.source.is_local() {
                continue; // ya viene de local_matchups con su muestra
            }
            for counter in &rec.weak_counters {
                if !evidence
                    .iter()
                    .any(|entry| entry.opponent_id == counter.champion_id)
                {
                    evidence.push(MatchupEvidence {
                        opponent_id: counter.champion_id,
                        win_rate: counter.win_rate,
                        games: counter.play,
                        source: "OP.GG",
                    });
                }
            }
        }
    }
    evidence
}

/// Recalcula el asistente de draft si el draft visible cambió.
/// Reutiliza caché de 12 h y dato local; como máximo
/// MAX_DRAFT_FETCHES peticiones nuevas a OP.GG por selección.
fn refresh_draft(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let snapshot = {
        let mut guard = ctx.state.lock().unwrap();
        let Some(draft) = guard.draft_state.clone() else {
            return;
        };
        if guard.phase != "ChampSelect" || guard.blocked_message.is_some() {
            return;
        }
        let signature = draft_signature(&guard, &draft);
        if signature == guard.draft_signature {
            return;
        }
        guard.draft_signature = signature;
        let (Some(dd), Some(provider)) = (guard.dd.clone(), guard.provider.clone()) else {
            return;
        };
        (
            draft,
            dd,
            provider,
            guard.settings.pool.clone(),
            guard.current_mode,
            guard.profile.is_some(),
            guard.personal_matches.clone(),
        )
    };
    let (draft, dd, provider, pool, mode, has_profile, matches) = snapshot;
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        // Pool ordenada: primero tu rol (ranking y baneos de tu línea).
        let mut entries = pool.clone();
        entries.sort_by_key(|entry| entry.role != draft.local_role);
        let mut pool_data: Vec<PoolChampionData> = Vec::new();
        let mut without_data = 0usize;
        for entry in &entries {
            let Some(champion) = dd.champion(entry.champion_id).cloned() else {
                continue;
            };
            let mut bundle = provider.cached_bundle(&champion, entry.role, mode);
            if bundle.is_none() {
                let budget_left = {
                    let mut guard = ctx.state.lock().unwrap();
                    if guard.draft_fetch_budget > 0 {
                        guard.draft_fetch_budget -= 1;
                        true
                    } else {
                        false
                    }
                };
                if budget_left {
                    bundle = provider
                        .recommendation(&champion, entry.role, mode)
                        .await
                        .ok();
                }
            }
            if bundle.is_none() {
                without_data += 1;
            }
            let weak_counters = pool_counter_evidence(
                &provider,
                bundle.as_ref(),
                entry.champion_id,
                entry.role,
                mode,
            )
            .into_iter()
            .filter(|evidence| evidence.win_rate < 0.5)
            .collect::<Vec<_>>();
            let lane_matchup = draft.enemy_lane_champion_id.and_then(|enemy_id| {
                let local = provider
                    .local_matchups(entry.champion_id, entry.role, mode)
                    .into_iter()
                    .find(|evidence| evidence.opponent_id == enemy_id);
                local.or_else(|| {
                    bundle.as_ref().and_then(|bundle| {
                        std::iter::once(&bundle.main)
                            .chain(bundle.contrast.iter())
                            .filter(|rec| !rec.source.is_local())
                            .flat_map(|rec| {
                                rec.weak_counters.iter().chain(rec.strong_counters.iter())
                            })
                            .find(|counter| counter.champion_id == enemy_id)
                            .map(|counter| MatchupEvidence {
                                opponent_id: enemy_id,
                                win_rate: counter.win_rate,
                                games: counter.play,
                                source: "OP.GG",
                            })
                    })
                })
            });
            let ally_ids: HashSet<i64> = draft
                .ally_picks
                .iter()
                .filter(|pick| !pick.is_local)
                .map(|pick| pick.champion_id)
                .collect();
            let ally_synergies = bundle
                .as_ref()
                .map(|bundle| {
                    std::iter::once(&bundle.main)
                        .chain(bundle.contrast.iter())
                        .flat_map(|rec| rec.synergies.iter())
                        .filter(|synergy| ally_ids.contains(&synergy.champion_id))
                        .map(|synergy| (synergy.champion_id, synergy.win_rate, synergy.play))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let personal = has_profile.then(|| {
                let mine: Vec<&PersonalMatch> = matches
                    .iter()
                    .filter(|m| m.mode == mode && m.champion_id == entry.champion_id)
                    .collect();
                (
                    mine.len() as u64,
                    mine.iter().filter(|m| m.win).count() as u64,
                )
            });
            pool_data.push(PoolChampionData {
                champion_id: entry.champion_id,
                champion_name: entry.champion_name.clone(),
                role: entry.role,
                weak_counters,
                lane_matchup,
                ally_synergies,
                personal,
                profile: dd.champion_profile(entry.champion_id).cloned(),
            });
        }

        let excluded: HashSet<i64> = draft
            .ally_ban_ids
            .iter()
            .chain(draft.enemy_ban_ids.iter())
            .chain(draft.ally_champion_ids.iter())
            .chain(draft.enemy_champion_ids.iter())
            .copied()
            .collect();
        let name_of = |id: i64| {
            dd.champion(id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| format!("Campeón {id}"))
        };
        let bans = suggest_bans(&pool_data, &excluded, name_of, 5);

        let ally_ids: Vec<i64> = draft
            .ally_picks
            .iter()
            .filter(|pick| !pick.is_local)
            .map(|pick| pick.champion_id)
            .collect();
        let enemy_ids: Vec<i64> = draft
            .enemy_picks
            .iter()
            .map(|pick| pick.champion_id)
            .collect();
        let profile_of = |id: i64| dd.champion_profile(id).cloned();
        let ally_comp = analyze_composition(&ally_ids, profile_of);
        let enemy_comp = analyze_composition(&enemy_ids, profile_of);
        let enemy_lane_name = draft.enemy_lane_champion_id.map(name_of);
        let ranking = rank_pool_picks(
            &pool_data,
            draft.local_role,
            &ally_comp,
            enemy_lane_name.as_deref(),
        );
        // Hueco principal de tu equipo (v0.14), incluyendo tu pick
        // si ya elegiste; candidatos: tu pool en tu rol, sin lo ya
        // baneado o elegido.
        let ally_all_ids: Vec<i64> = draft
            .ally_picks
            .iter()
            .map(|pick| pick.champion_id)
            .collect();
        let ally_all_comp = analyze_composition(&ally_all_ids, profile_of);
        let gap_pool: Vec<(i64, String, Option<rift_core::datadragon::ChampionProfile>)> =
            pool_data
                .iter()
                .filter(|entry| {
                    entry.role == draft.local_role && !excluded.contains(&entry.champion_id)
                })
                .map(|entry| {
                    (
                        entry.champion_id,
                        entry.champion_name.clone(),
                        entry.profile.clone(),
                    )
                })
                .collect();
        let gap_line =
            composition_gap(&ally_all_ids, &ally_all_comp, &gap_pool).unwrap_or_default();

        let draft_note = if pool.is_empty() {
            "Define tu pool en «Colector local» para recibir sugerencias de baneo y ranking de pick."
                .to_string()
        } else if without_data > 0 {
            format!(
                "{without_data} campeón(es) de tu pool sin datos en caché y sin presupuesto de peticiones en esta selección; se completarán en próximas selecciones."
            )
        } else {
            String::new()
        };
        let ranking_lines: Vec<SharedString> = ranking
            .iter()
            .map(|entry| {
                let components: Vec<String> = entry
                    .components
                    .iter()
                    .map(|component| match component.points {
                        Some(points) => format!(
                            "{} {:+.1} ({})",
                            component.label, points, component.detail
                        ),
                        None => format!("{} sin datos ({})", component.label, component.detail),
                    })
                    .collect();
                SharedString::from(
                    format!(
                        "{} · {:.1} pts — {}",
                        entry.champion_name,
                        entry.score,
                        components.join(" · ")
                    )
                    .as_str(),
                )
            })
            .collect();
        let mut ban_payloads = Vec::new();
        for suggestion in &bans {
            let icon = icon_payload(
                &ctx.paths.cache_dir,
                dd.champion_icon_url(suggestion.champion_id),
                format!("champion-{}.png", suggestion.champion_id),
                suggestion.champion_name.clone(),
            )
            .await;
            ban_payloads.push(MatchupPayload {
                label: suggestion.champion_name.clone(),
                detail: suggestion.reasons.join("; "),
                path: icon.path,
                highlighted: false,
            });
        }
        let phase_label = draft.draft_phase.label_es().to_string();
        let comp_ally = ally_comp.summary_es(name_of);
        let comp_enemy = enemy_comp.summary_es(name_of);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if ui.get_unsupported_mode() {
                return;
            }
            ui.set_show_draft(true);
            ui.set_draft_phase_label(SharedString::from(phase_label.as_str()));
            ui.set_draft_note(SharedString::from(draft_note.as_str()));
            ui.set_draft_gap_line(SharedString::from(gap_line.as_str()));
            ui.set_ban_suggestions(matchup_items(&ban_payloads));
            ui.set_pick_ranking(ModelRc::new(VecModel::from(ranking_lines)));
            ui.set_comp_ally_text(SharedString::from(comp_ally.as_str()));
            ui.set_comp_enemy_text(SharedString::from(comp_enemy.as_str()));
        });
        // El draft cambió: las variantes (y la recomendada) se
        // recalculan desde el bundle guardado, sin refetch.
        rebuild_variants(&ctx, &weak);
    });
}

/// Aplica la variante recomendada automáticamente si el ajuste está
/// activo y se cumplen todas las condiciones: selección ranked, fase
/// de pick (nunca baneos), campeón detectado = recomendación, y esa
/// combinación no se ha aplicado ya y el usuario no aplicó a mano en
/// esta selección. Una vez por campeón+rol+modo+fuente+variante.
fn maybe_auto_apply(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (rec, variant_title) = {
        let mut guard = ctx.state.lock().unwrap();
        if !guard.settings.auto_apply
            || guard.manual_mode
            || guard.phase != "ChampSelect"
            || guard.blocked_message.is_some()
        {
            return;
        }
        let Some(draft) = &guard.draft_state else {
            return;
        };
        if !matches!(
            draft.draft_phase,
            DraftPhase::Pick | DraftPhase::Finalization
        ) {
            return;
        }
        let Some(set) = guard.variants.clone() else {
            return;
        };
        // La variante recomendada según el draft, no la última tocada.
        let Some(variant_id) = auto_apply_variant(
            &set,
            guard.auto_applied_key.as_ref(),
            guard.manual_applied_key.as_ref(),
        ) else {
            return;
        };
        let variant = set.get(variant_id).unwrap().clone();
        let rec = variant.recommendation.clone();
        // Solo si la recomendación es del campeón que tienes elegido.
        if guard.auto_champion.as_ref().map(|c| c.id) != Some(rec.champion_id) {
            return;
        }
        guard.auto_applied_key = Some(apply_key(&rec, variant_id));
        (rec, variant.title)
    };
    ctx.log.log(&format!(
        "auto-aplicar variante {variant_title}: {} {} ({})",
        rec.champion_name,
        rec.mode.label_es(),
        rec.source.label_es()
    ));
    let component_ids = component_block_ids(ctx, &rec);
    let ctx = ctx.clone();
    let weak = weak.clone();
    let _ = weak.upgrade_in_event_loop(|ui| ui.set_busy(true));
    ctx.handle.clone().spawn(async move {
        let message = match LcuClient::connect() {
            Ok(client) => format!(
                "Aplicado automáticamente ({variant_title}): {}",
                client
                    .apply_with_components(&rec, &component_ids)
                    .await
                    .summary_es()
            ),
            Err(e) => format!("Auto-aplicar no pudo conectar con el cliente: {e}"),
        };
        ctx.log.log(&format!("auto-aplicar resultado: {message}"));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            ui.set_status_message(SharedString::from(message.as_str()));
        });
    });
}

/// Al terminar una partida, pide el resumen de fin de partida al cliente
/// y lo pinta frente a la build recomendada. Si el endpoint no da datos,
/// se omite la tarjeta y queda constancia en el log.
fn fetch_postgame(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        // El bloque de fin de partida tarda unos segundos en estar listo.
        let mut summary = None;
        for attempt in 0..5 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            if let Ok(client) = LcuClient::connect() {
                summary = client.end_of_game().await;
                if summary.is_some() {
                    break;
                }
            }
        }
        let Some(summary) = summary else {
            ctx.log
                .log("fin de partida sin datos del endpoint LCU; tarjeta omitida");
            return;
        };
        let text = {
            let guard = ctx.state.lock().unwrap();
            let champion_name = summary
                .champion_id
                .and_then(|id| guard.dd.as_ref().and_then(|dd| dd.champion(id)))
                .map(|c| c.name.clone())
                .unwrap_or_else(|| summary.champion_name.clone());
            let result = match summary.win {
                Some(true) => "Victoria",
                Some(false) => "Derrota",
                None => "Partida terminada",
            };
            let mut lines = vec![format!(
                "{result} con {champion_name}: {}/{}/{} · {} CS{} · {} de daño a campeones",
                summary.kills,
                summary.deaths,
                summary.assists,
                summary.cs(),
                summary
                    .cs_per_min()
                    .map(|cs| format!(" ({cs:.1}/min)"))
                    .unwrap_or_default(),
                summary.damage_to_champions
            )];
            if let (Some(rec), Some(dd)) = (&guard.recommendation, &guard.dd) {
                let owned: Vec<String> = summary
                    .item_ids
                    .iter()
                    .map(|id| dd.item_name_display(*id).unwrap_or("Objeto").to_string())
                    .collect();
                let sequence = rec.purchase_sequence();
                let matched = sequence
                    .iter()
                    .filter(|id| summary.item_ids.contains(id))
                    .count();
                lines.push(format!(
                    "Tu build final: {}. De la recomendada ({}) llevabas {matched}/{} objetos del orden de compra.",
                    owned.join(", "),
                    rec.source.label_es(),
                    sequence.len()
                ));
            }
            lines.join("\n")
        };
        ctx.log.log("resumen de fin de partida mostrado");
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_postgame_text(SharedString::from(text.as_str()));
            ui.set_show_postgame(true);
        });
    });
}

/// Muestra la ventana (desde bandeja o atajo) y la desminimiza.
fn show_window(ctx: &AppCtx, ui: &AppWindow) {
    ctx.state.lock().unwrap().window_hidden_to_tray = false;
    ui.window().set_minimized(false);
    if let Err(e) = ui.show() {
        ctx.log.log(&format!("no se pudo mostrar la ventana: {e}"));
    }
}

/// Oculta la ventana en la bandeja: la app sigue viva (colector
/// automático incluido) y el event loop se mantiene por el icono.
fn hide_window_to_tray(ctx: &AppCtx, ui: &AppWindow) {
    ctx.state.lock().unwrap().window_hidden_to_tray = true;
    if let Err(e) = ui.hide() {
        ctx.log.log(&format!("no se pudo ocultar la ventana: {e}"));
        ctx.state.lock().unwrap().window_hidden_to_tray = false;
    }
}

/// Salir de verdad: termina el event loop aunque la bandeja siga
/// visible. Es la única salida cuando «minimizar a la bandeja» está
/// activo y se cierra la ventana.
fn quit_app(ctx: &AppCtx) {
    ctx.log.log("salida pedida desde la bandeja");
    if let Err(e) = slint::quit_event_loop() {
        ctx.log
            .log(&format!("no se pudo salir del event loop: {e}"));
    }
}

/// Estado de copia/diagnóstico en la tarjeta de Ajustes (v0.13).
fn set_backup_status(weak: &slint::Weak<AppWindow>, text: String) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_backup_status(SharedString::from(text.as_str()));
    });
}

/// Copia consistente de la base del colector a un temporal, para
/// exportar o para la copia previa a una restauración. Sin almacén
/// abierto se usa el archivo tal cual si existe.
fn consistent_db_copy(ctx: &AppCtx, dest: &Path) -> Option<PathBuf> {
    let store = ctx.state.lock().unwrap().store.clone();
    match store {
        Some(store) => match store.vacuum_into(dest) {
            Ok(()) => Some(dest.to_path_buf()),
            Err(e) => {
                ctx.log
                    .log(&format!("copia consistente de la base fallida: {e}"));
                None
            }
        },
        None => {
            let db = ctx.paths.collector_db();
            db.is_file().then_some(db)
        }
    }
}

/// Exportar copia (v0.13): ajustes, pool y base local en un zip sin
/// claves, en `config/backups/`. La ruta queda en el campo de
/// restauración para poder reutilizarla o moverla.
fn export_backup_clicked(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let settings = ctx.state.lock().unwrap().settings.clone();
    let backups_dir = ctx.paths.config_dir.join("backups");
    let dest = backups_dir.join(format!(
        "rift-companion-backup-{}.zip",
        rift_core::model::now_unix()
    ));
    let temp_db = backups_dir.join(format!(".export-db-{}.db", std::process::id()));
    let _ = std::fs::create_dir_all(&backups_dir);
    let db_copy = consistent_db_copy(ctx, &temp_db);
    let result = export_backup(
        &settings,
        db_copy.as_deref(),
        &dest,
        env!("CARGO_PKG_VERSION"),
    );
    if db_copy.as_deref() == Some(temp_db.as_path()) {
        let _ = std::fs::remove_file(&temp_db);
    }
    match result {
        Ok(()) => {
            ctx.log.log("copia de seguridad exportada");
            let path_text = dest.to_string_lossy().into_owned();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_backup_path(SharedString::from(path_text.as_str()));
                ui.set_backup_status(SharedString::from(
                    format!("Copia guardada en {path_text}").as_str(),
                ));
            });
        }
        Err(e) => {
            ctx.log.log(&format!("exportar copia falló: {e}"));
            set_backup_status(weak, format!("No se pudo exportar la copia: {e}"));
        }
    }
}

/// Restaurar copia (v0.13): valida el archivo, guarda copia previa
/// automática de lo actual y deja la restauración preparada para el
/// próximo arranque (la base está abierta en esta sesión).
fn import_backup_clicked(ctx: &AppCtx, weak: &slint::Weak<AppWindow>, raw_path: &str) {
    let backup_path = PathBuf::from(raw_path.trim().trim_matches('"'));
    if backup_path.as_os_str().is_empty() {
        set_backup_status(weak, "Escribe la ruta de la copia a restaurar.".into());
        return;
    }
    let settings = ctx.state.lock().unwrap().settings.clone();
    let backups_dir = ctx.paths.config_dir.join("backups");
    let _ = std::fs::create_dir_all(&backups_dir);
    let temp_db = backups_dir.join(format!(".pre-restore-db-{}.db", std::process::id()));
    let db_copy = consistent_db_copy(ctx, &temp_db);
    let result = stage_restore(
        &backup_path,
        &ctx.paths.config_dir,
        &ctx.paths.data_dir,
        &settings,
        db_copy.as_deref(),
        env!("CARGO_PKG_VERSION"),
    );
    if db_copy.as_deref() == Some(temp_db.as_path()) {
        let _ = std::fs::remove_file(&temp_db);
    }
    match result {
        Ok(staged) => {
            ctx.log.log(&format!(
                "restauración preparada desde copia de la v{}; copia previa en {}",
                staged.info.app_version,
                staged.pre_restore_backup.display()
            ));
            set_backup_status(
                weak,
                format!(
                    "Copia de la v{} validada. Se aplicará al reiniciar la app. \
                     Copia previa de lo actual: {}",
                    staged.info.app_version,
                    staged.pre_restore_backup.display()
                ),
            );
        }
        Err(e) => {
            ctx.log.log(&format!("restaurar copia falló: {e}"));
            set_backup_status(weak, format!("No se pudo restaurar: {e}"));
        }
    }
}

/// Copiar diagnóstico (v0.13): informe breve sin secretos al
/// portapapeles; si el portapapeles no responde, archivo en config.
fn copy_diagnostics_clicked(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let input = {
        let guard = ctx.state.lock().unwrap();
        let connection = if guard.blocked_message.is_some() {
            "cliente abierto, modo no soportado".to_string()
        } else if guard.phase.is_empty() {
            "sin cliente detectado".to_string()
        } else {
            "conectado al cliente".to_string()
        };
        let phase_queue = match (&guard.queue, guard.phase.is_empty()) {
            (Some(queue), _) => format!(
                "{} · {}",
                guard.phase,
                queue.name.as_deref().unwrap_or("cola desconocida")
            ),
            (None, false) => guard.phase.clone(),
            (None, true) => String::new(),
        };
        let data_dragon = guard
            .dd
            .as_ref()
            .map(|dd| dd.version.clone())
            .unwrap_or_default();
        let mut sources = Vec::new();
        if let Some(rec) = &guard.recommendation {
            sources.push((
                "Recomendación".to_string(),
                format!(
                    "{} · parche {} · n={} · {}",
                    rec.source.label_es(),
                    rec.patch.as_deref().unwrap_or("?"),
                    rec.sample_size
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "?".into()),
                    format_unix_short(rec.fetched_at_unix as i64)
                ),
            ));
        }
        if let Some(meta) = &guard.meta {
            sources.push((
                "Meta OP.GG".to_string(),
                format!(
                    "{} campeones · parche {} · {}",
                    meta.entries.len(),
                    meta.patch.as_deref().unwrap_or("?"),
                    format_unix_short(meta.fetched_at_unix as i64)
                ),
            ));
        }
        if !guard.pro_status.is_empty() {
            sources.push(("Pro Leaguepedia".to_string(), guard.pro_status.clone()));
        }
        let collector = guard
            .store
            .as_ref()
            .and_then(|store| store.latest_collector_run())
            .map(|run| {
                format!(
                    "última tanda {} · {} partidas nuevas · parche {}",
                    format_unix_short(run.finished_at_unix),
                    run.new_matches,
                    run.patch
                )
            })
            .unwrap_or_else(|| "sin tandas registradas".to_string());
        let settings = &guard.settings;
        let settings_summary = format!(
            "plataforma {}, pool {} campeones, auto-aplicar {}, colector automático {}, \
             clave Riot {}, bot password {}, letra {} %",
            settings.platform_id,
            settings.pool.len(),
            if settings.auto_apply { "sí" } else { "no" },
            if settings.auto_collect { "sí" } else { "no" },
            if guard.has_api_key {
                "guardada"
            } else {
                "sin guardar"
            },
            if guard.has_fandom_password {
                "guardada"
            } else {
                "sin guardar"
            },
            settings.normalized_font_scale_percent()
        );
        DiagnosticsInput {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            connection,
            phase_queue,
            data_dragon,
            sources,
            collector,
            settings_summary,
        }
    };
    let report = build_diagnostics_report(&input, ctx.log.path(), 40);
    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(report.clone())) {
        Ok(()) => {
            ctx.log.log("diagnóstico copiado al portapapeles");
            set_backup_status(
                weak,
                "Diagnóstico copiado. Pégalo donde pidas ayuda.".into(),
            );
        }
        Err(e) => {
            let dest = ctx.paths.config_dir.join("diagnostico.txt");
            match std::fs::write(&dest, &report) {
                Ok(()) => {
                    ctx.log.log(&format!(
                        "portapapeles no disponible ({e}); diagnóstico en archivo"
                    ));
                    set_backup_status(
                        weak,
                        format!(
                            "No se pudo copiar; diagnóstico guardado en {}",
                            dest.display()
                        ),
                    );
                }
                Err(write_error) => {
                    set_backup_status(
                        weak,
                        format!("No se pudo copiar ni guardar el diagnóstico: {write_error}"),
                    );
                }
            }
        }
    }
}

/// Descargar e instalar la actualización (v0.13). En Windows:
/// descarga verificada (origen, tamaño y SHA-256), script de
/// sustitución con copia .bak y relanzado, y la app se cierra para
/// que el script la reemplace. Fuera de Windows, abre la release.
fn install_update_clicked(ctx: &AppCtx, #[allow(unused_variables)] weak: &slint::Weak<AppWindow>) {
    let release = ctx.state.lock().unwrap().update_release.clone();
    let Some(release) = release else {
        return;
    };
    #[cfg(not(target_os = "windows"))]
    {
        open_opgg_url(&release.html_url);
        ctx.log
            .log("actualización en un clic solo en Windows; release abierta en el navegador");
    }
    #[cfg(target_os = "windows")]
    {
        let ctx = ctx.clone();
        let weak = weak.clone();
        let _ = weak.upgrade_in_event_loop(|ui| ui.set_update_installing(true));
        ctx.handle.clone().spawn(async move {
            let current_exe = match std::env::current_exe() {
                Ok(path) => path,
                Err(e) => {
                    ctx.log
                        .log(&format!("actualización: sin ruta del ejecutable: {e}"));
                    let _ = weak.upgrade_in_event_loop(|ui| ui.set_update_installing(false));
                    return;
                }
            };
            let staging_dir = current_exe
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| ctx.paths.config_dir.clone());
            match download_and_stage_update(&release, &staging_dir).await {
                Ok(staged) => {
                    ctx.log.log(&format!(
                        "actualización {} descargada y verificada (sha256 {})",
                        staged.tag, staged.sha256
                    ));
                    let script_path = ctx.paths.config_dir.join("update-replace.ps1");
                    let script =
                        replacement_script(std::process::id(), &current_exe, &staged.staged_exe);
                    if let Err(e) = std::fs::write(&script_path, script) {
                        ctx.log
                            .log(&format!("actualización: script no escrito: {e}"));
                        let _ = weak.upgrade_in_event_loop(|ui| ui.set_update_installing(false));
                        return;
                    }
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    let spawned = std::process::Command::new("powershell")
                        .args([
                            "-NoProfile",
                            "-ExecutionPolicy",
                            "Bypass",
                            "-File",
                            &script_path.to_string_lossy(),
                        ])
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn();
                    match spawned {
                        Ok(_) => {
                            ctx.log.log(
                                "actualización preparada: la app se cierra y el script \
                                 sustituye el ejecutable y la relanza",
                            );
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_update_text(SharedString::from(
                                    "Actualizando… la app se reiniciará sola.",
                                ));
                            });
                            // Salir de verdad para que el script pueda
                            // sustituir el ejecutable (la bandeja no debe
                            // mantener vivo el proceso).
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => {
                            ctx.log
                                .log(&format!("actualización: script no lanzado: {e}"));
                            let _ =
                                weak.upgrade_in_event_loop(|ui| ui.set_update_installing(false));
                        }
                    }
                }
                Err(e) => {
                    ctx.log.log(&format!("actualización fallida: {e}"));
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_update_installing(false);
                        ui.set_update_text(SharedString::from(
                            format!("No se pudo descargar la actualización: {e}").as_str(),
                        ));
                    });
                }
            }
        });
    }
}

/// Comprobación de actualización al arrancar (v0.11): como mucho una
/// vez al día, sin clave y sin descargar nada. Si la red falla,
/// silencio en la UI y nota en el registro.
fn maybe_check_for_update(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let now = rift_core::model::now_unix() as i64;
    {
        let mut guard = ctx.state.lock().unwrap();
        if !should_check_for_update(
            guard.settings.check_updates,
            guard.settings.last_update_check_unix,
            now,
        ) {
            return;
        }
        // La marca se pone antes de consultar: un fallo de red no
        // debe convertir cada arranque en otra petición.
        guard.settings.last_update_check_unix = now;
    }
    ctx.save_settings();
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        match fetch_latest_release().await {
            Ok(release) => {
                if let Some(notice) = update_notice(env!("CARGO_PKG_VERSION"), &release) {
                    ctx.log.log(&format!(
                        "actualización disponible: {} ({})",
                        release.tag, release.html_url
                    ));
                    {
                        let mut guard = ctx.state.lock().unwrap();
                        guard.update_url = Some(release.html_url.clone());
                        guard.update_release = Some(release);
                    }
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_update_text(SharedString::from(notice.as_str()));
                    });
                } else {
                    ctx.log.log(&format!(
                        "sin actualización: última release {}",
                        release.tag
                    ));
                }
            }
            Err(e) => {
                ctx.log
                    .log(&format!("comprobación de actualización fallida: {e}"));
            }
        }
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let startup_started = std::time::Instant::now();
    let ui = AppWindow::new()?;
    let paths = Arc::new(app_paths());
    std::fs::create_dir_all(&paths.cache_dir)?;
    std::fs::create_dir_all(&paths.config_dir)?;
    std::fs::create_dir_all(&paths.data_dir)?;

    let log = Arc::new(DiagLog::new(paths.config_dir.join("rift-companion.log")));
    log.log(&format!(
        "arranque de Rift Companion {}",
        env!("CARGO_PKG_VERSION")
    ));

    // Posición de ventana recordada entre sesiones.
    let window_path = paths.config_dir.join("window.json");
    if let Ok(content) = std::fs::read_to_string(&window_path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
            if let (Some(x), Some(y)) = (
                value.get("x").and_then(serde_json::Value::as_i64),
                value.get("y").and_then(serde_json::Value::as_i64),
            ) {
                ui.window()
                    .set_position(slint::PhysicalPosition::new(x as i32, y as i32));
            }
        }
    }
    let window_timer = slint::Timer::default();
    {
        let weak = ui.as_weak();
        let window_path = window_path.clone();
        let last = Arc::new(Mutex::new(None::<(i32, i32)>));
        window_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                if let Some(ui) = weak.upgrade() {
                    if ui.window().is_maximized() || ui.window().is_minimized() {
                        return;
                    }
                    let pos = ui.window().position();
                    let current = (pos.x, pos.y);
                    let mut guard = last.lock().unwrap();
                    if *guard != Some(current) {
                        *guard = Some(current);
                        let _ = std::fs::write(
                            &window_path,
                            format!("{{\"x\":{},\"y\":{}}}", current.0, current.1),
                        );
                    }
                }
            },
        );
    }

    // Restauración preparada en la sesión anterior (v0.13): se aplica
    // antes de cargar ajustes y de abrir el almacén del colector.
    match apply_pending_restore(&paths.config_dir, &paths.data_dir) {
        Ok(true) => log.log("copia de seguridad restaurada al arrancar"),
        Ok(false) => {}
        Err(e) => log.log(&format!("restauración pendiente no aplicada: {e}")),
    }

    // Presets editables: se crea el archivo con el ejemplo la primera vez.
    let presets_path = paths.config_dir.join("presets.json");
    if !presets_path.exists() {
        let _ = std::fs::write(&presets_path, PRESETS_EXAMPLE);
    }

    // Ajustes, clave de Riot (almacén del sistema) y almacén del colector.
    let settings = AppSettings::load(&paths.settings_file());
    let platform = Platform::from_id(&settings.platform_id).unwrap_or_default();
    let (riot, has_api_key, key_status) = match load_riot_api_key() {
        Ok(Some(key)) => {
            let client = riot_client_if_configured(Some(&key), platform);
            (client, true, String::new())
        }
        Ok(None) => (None, false, String::new()),
        Err(e) => {
            log.log(&format!("clave de Riot no leída: {e}"));
            (None, false, e.to_string())
        }
    };
    let store = match Store::open(&paths.collector_db()) {
        Ok(store) => Some(Arc::new(store)),
        Err(e) => {
            log.log(&format!("almacén del colector no abierto: {e}"));
            None
        }
    };

    let has_fandom_password = matches!(load_fandom_bot_password(), Ok(Some(_)));
    let state = Arc::new(Mutex::new(AppState {
        manual_role: Role::Mid,
        auto_role: Role::Unknown,
        meta_role: main_pool_role(&settings),
        settings: settings.clone(),
        riot,
        has_api_key,
        has_fandom_password,
        store,
        ..Default::default()
    }));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();
    let ctx = AppCtx {
        state: state.clone(),
        paths: paths.clone(),
        log: log.clone(),
        handle: handle.clone(),
    };

    ui.set_role_names(ModelRc::new(VecModel::from(
        Role::all_known()
            .iter()
            .map(|role| SharedString::from(role.label_es()))
            .collect::<Vec<_>>(),
    )));
    ui.set_selected_role_name(SharedString::from(Role::Mid.label_es()));
    ui.set_status_message(SharedString::from("Cargando datos de Data Dragon…"));

    // Propiedades de ajustes y colector desde lo guardado.
    ui.set_platform_names(ModelRc::new(VecModel::from(
        PLATFORMS
            .iter()
            .map(|p| SharedString::from(p.label_es))
            .collect::<Vec<_>>(),
    )));
    ui.set_selected_platform_name(SharedString::from(platform.label_es));
    ui.set_riot_id_name(SharedString::from(settings.riot_id_name.as_str()));
    ui.set_riot_id_tag(SharedString::from(settings.riot_id_tag.as_str()));
    ui.set_has_api_key(has_api_key);
    if !key_status.is_empty() {
        ui.set_settings_status(SharedString::from(key_status.as_str()));
    }
    ui.set_pool_text(SharedString::from(pool_to_text(&settings.pool).as_str()));
    ui.set_fandom_username(SharedString::from(settings.fandom_username.as_str()));
    ui.set_has_fandom_password(has_fandom_password);
    ui.set_auto_apply(settings.auto_apply);
    ui.set_auto_collect(settings.auto_collect);
    ui.set_check_updates(settings.check_updates);
    ui.set_use_coachless(settings.use_coachless);
    let font_scale_percent = settings.normalized_font_scale_percent();
    ui.set_font_scale(font_scale_percent as f32 / 100.0);
    ui.set_font_scale_label(SharedString::from(
        format!("{font_scale_percent} %").as_str(),
    ));
    ui.set_minimize_to_tray(settings.minimize_to_tray);
    ui.set_global_hotkey(settings.global_hotkey);
    ui.set_guardrail_loss_input(SharedString::from(
        settings.guardrail_loss_streak.to_string().as_str(),
    ));
    ui.set_guardrail_games_input(SharedString::from(
        settings.guardrail_games_today.to_string().as_str(),
    ));
    ui.set_tier_names(ModelRc::new(VecModel::from(
        TIERS
            .iter()
            .map(|tier| SharedString::from(tier_label_es(tier).as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_selected_tier_name(SharedString::from(
        tier_label_es(&settings.collector_tier).as_str(),
    ));
    ui.set_division_names(ModelRc::new(VecModel::from(
        DIVISIONS
            .iter()
            .map(|division| SharedString::from(*division))
            .collect::<Vec<_>>(),
    )));
    ui.set_selected_division_name(SharedString::from(settings.collector_division.as_str()));
    ui.set_collector_mode_names(ModelRc::new(VecModel::from(vec![
        SharedString::from(RankedMode::SoloDuo.label_es()),
        SharedString::from(RankedMode::Flex.label_es()),
    ])));
    let collector_mode =
        RankedMode::from_queue_id(settings.collector_queue_id).unwrap_or(RankedMode::SoloDuo);
    ui.set_selected_collector_mode_name(SharedString::from(collector_mode_label(collector_mode)));
    paint_bracket(&ctx, &ui.as_weak());
    paint_personal(&ctx, &ui.as_weak());
    // Sesión y gráfica desde lo guardado en local, antes de cualquier red.
    reload_local_session_data(&ctx);
    update_guardrail(&ctx);
    paint_session(&ctx, &ui.as_weak());
    ensure_postgame_analysis(&ctx, &ui.as_weak());
    maybe_check_for_update(&ctx, &ui.as_weak());

    // Inicialización: Data Dragon, proveedor y lista de campeones.
    {
        let ctx = ctx.clone();
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        handle.spawn(async move {
            match DataDragon::load(&paths.cache_dir).await {
                Ok(dd) => {
                    log.log(&format!("Data Dragon cargado (versión {})", dd.version));
                    let dd = Arc::new(dd);
                    let presets =
                        load_presets(&paths.config_dir.join("presets.json")).unwrap_or_default();
                    let store = state.lock().unwrap().store.clone();
                    let provider = CompositeProvider::new(
                        RecommendationCache::new(paths.cache_dir.join("recommendations")),
                        presets,
                        dd.clone(),
                    )
                    .ok()
                    .map(|provider| {
                        let provider = provider.with_meta_cache(rift_core::meta::MetaCache::new(
                            paths.cache_dir.join("meta"),
                        ));
                        match store {
                            Some(store) => Arc::new(provider.with_store(store)),
                            None => Arc::new(provider),
                        }
                    });

                    let champion_names: Vec<SharedString> = dd
                        .champions
                        .iter()
                        .map(|c| SharedString::from(c.name.as_str()))
                        .collect();
                    let default_champion = dd
                        .champion_id_by_name("Ahri")
                        .and_then(|id| dd.champion(id).cloned())
                        .or_else(|| dd.champions.first().cloned());

                    {
                        let mut guard = state.lock().unwrap();
                        guard.dd = Some(dd);
                        guard.provider = provider;
                        guard.manual_champion = default_champion.clone();
                    }

                    let default_name = default_champion.map(|c| c.name).unwrap_or_default();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_champion_names(ModelRc::new(VecModel::from(champion_names)));
                        ui.set_selected_champion_name(SharedString::from(default_name.as_str()));
                        ui.set_status_message(SharedString::from(
                            "Listo. Entra en una Ranked o activa la selección manual.",
                        ));
                    });
                    // Con clave guardada, tu perfil se carga en segundo plano
                    // y el colector muestra la muestra ya acumulada.
                    ensure_profile(&ctx, &weak);
                    paint_collector_status(&ctx, &weak);
                    maybe_auto_collect(&ctx, &weak);
                    ensure_meta(&ctx, &weak);
                    ensure_patch_notes(&ctx, &weak);
                    ensure_pro_pool(&ctx, &weak);
                }
                Err(e) => {
                    log.log(&format!("Data Dragon falló: {e}"));
                    set_status(
                        &weak,
                        format!("No se pudo cargar Data Dragon (¿sin conexión?): {e}"),
                    );
                }
            }
        });
    }

    // Polling del cliente: 1 s, solo lectura. La puerta solo-rankeds manda:
    // con sala/partida activa no ranked se avisa y no se pide nada.
    {
        let ctx = ctx.clone();
        let state = state.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        handle.clone().spawn(async move {
            let mut was_connected = false;
            let mut previous_phase = String::new();
            loop {
                // Instantánea periódica como máximo cada 15 minutos con la
                // app abierta (1 petición, con limitador), haya o no cliente.
                {
                    let guard = state.lock().unwrap();
                    let now = rift_core::model::now_unix() as i64;
                    if guard.profile.is_some()
                        && guard.last_snapshot_attempt_unix > 0
                        && now - guard.last_snapshot_attempt_unix >= 15 * 60
                    {
                        drop(guard);
                        refresh_league_snapshot(&ctx, &weak);
                    }
                }
                let result = async {
                    let client = LcuClient::connect()?;
                    client.champ_select_state().await
                }
                .await;

                match result {
                    Ok(champ_select) => {
                        if !was_connected {
                            log.log("conectado al cliente de League");
                            // Con cliente abierto se puede autodetectar
                            // región e identidad para tu perfil.
                            ensure_profile(&ctx, &weak);
                        }
                        if champ_select.phase == "EndOfGame"
                            && previous_phase != "EndOfGame"
                            && matches!(
                                previous_phase.as_str(),
                                "InProgress" | "GameStart" | "Reconnect" | "ChampSelect"
                            )
                        {
                            fetch_postgame(&ctx, &weak);
                            // Instantánea y sesión tras la partida: match-v5
                            // tarda unos segundos en publicar el resultado.
                            let ctx_after = ctx.clone();
                            let weak_after = weak.clone();
                            handle.spawn(async move {
                                tokio::time::sleep(Duration::from_secs(20)).await;
                                refresh_league_snapshot(&ctx_after, &weak_after);
                                ensure_personal_data(&ctx_after, &weak_after);
                            });
                        }
                        if champ_select.phase == "ChampSelect" && previous_phase != "ChampSelect" {
                            {
                                let mut guard = state.lock().unwrap();
                                guard.draft_fetch_budget = MAX_DRAFT_FETCHES;
                                guard.draft_signature = String::new();
                                guard.variant_user_chose = false;
                                guard.manual_applied_key = None;
                            }
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_show_postgame(false);
                            });
                        }
                        if champ_select.phase != "ChampSelect"
                            && previous_phase == "ChampSelect"
                        {
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_show_draft(false);
                                ui.set_draft_phase_label(SharedString::from(""));
                                ui.set_draft_gap_line(SharedString::from(""));
                                ui.set_has_matchup(false);
                            });
                        }
                        previous_phase = champ_select.phase.clone();
                        let gate = ranked_gate(&champ_select.phase, champ_select.queue.as_ref());
                        let (enemy_names, changed, lane_changed, blocked) = {
                            let mut guard = state.lock().unwrap();
                            let dd = guard.dd.clone();
                            let enemy_names: Vec<SharedString> = champ_select
                                .enemy_champion_ids
                                .iter()
                                .map(|id| {
                                    let name = dd
                                        .as_ref()
                                        .and_then(|dd| dd.champion(*id))
                                        .map(|c| c.name.clone())
                                        .unwrap_or_else(|| format!("Campeón {id}"));
                                    SharedString::from(name.as_str())
                                })
                                .collect();
                            let auto_champion = champ_select
                                .local_champion_id
                                .and_then(|id| dd.as_ref().and_then(|dd| dd.champion(id).cloned()));
                            let mut changed = guard.auto_champion != auto_champion
                                || guard.auto_role != champ_select.local_role;
                            guard.auto_champion = auto_champion;
                            guard.auto_role = champ_select.local_role;
                            let lane_changed = guard.enemy_lane_champion_id
                                != champ_select.enemy_lane_champion_id;
                            guard.enemy_lane_champion_id = champ_select.enemy_lane_champion_id;
                            if guard.queue != champ_select.queue {
                                if let Some(queue) = &champ_select.queue {
                                    log.log(&format!(
                                        "cola detectada: {} ({:?})",
                                        queue.display_name(),
                                        queue.queue_id
                                    ));
                                }
                                guard.queue = champ_select.queue.clone();
                                changed = true;
                            }
                            guard.phase = champ_select.phase.clone();
                            guard.draft_state = Some(champ_select.clone());
                            let blocked = match &gate {
                                RankedGate::Ranked(mode) => {
                                    if guard.current_mode != *mode {
                                        guard.current_mode = *mode;
                                        changed = true;
                                    }
                                    None
                                }
                                RankedGate::Manual => None,
                                RankedGate::Blocked(message) => Some(message.clone()),
                            };
                            if guard.blocked_message != blocked {
                                if let Some(message) = &blocked {
                                    log.log(&format!("modo no soportado: {message}"));
                                }
                                guard.blocked_message = blocked.clone();
                                guard.last_fetch_key = None;
                            }
                            (enemy_names, changed, lane_changed, blocked)
                        };
                        let phase = phase_label_es(&champ_select.phase);
                        let queue_label = champ_select
                            .queue
                            .as_ref()
                            .map(|q| format!("Cola: {}", q.display_name()))
                            .unwrap_or_default();
                        let weak_ui = weak.clone();
                        let blocked_ui = blocked.clone();
                        let _ = weak_ui.upgrade_in_event_loop(move |ui| {
                            ui.set_client_connected(true);
                            ui.set_connection_status(SharedString::from(
                                "Conectado al cliente de League",
                            ));
                            ui.set_phase_label(SharedString::from(phase.as_str()));
                            ui.set_queue_label(SharedString::from(queue_label.as_str()));
                            ui.set_enemy_picks(ModelRc::new(VecModel::from(enemy_names)));
                            match &blocked_ui {
                                Some(message) => {
                                    ui.set_unsupported_mode(true);
                                    ui.set_unsupported_message(SharedString::from(
                                        message.as_str(),
                                    ));
                                    ui.set_can_apply(false);
                                    ui.set_status_message(SharedString::from(message.as_str()));
                                }
                                None => ui.set_unsupported_mode(false),
                            }
                        });
                        was_connected = true;
                        if blocked.is_none() && champ_select.phase == "ChampSelect" {
                            refresh_draft(&ctx, &weak);
                        }
                        if blocked.is_none() && changed {
                            fetch_recommendation(&ctx, weak.clone(), false);
                        } else if blocked.is_none() && lane_changed {
                            // Solo cambia el destacado del counter de tu línea:
                            // se repinta la recomendación sin volver a pedirla.
                            let (rec, dd) = {
                                let guard = state.lock().unwrap();
                                (guard.recommendation.clone(), guard.dd.clone())
                            };
                            if let (Some(rec), Some(dd)) = (rec, dd) {
                                let cache_dir = ctx.paths.cache_dir.clone();
                                let weak = weak.clone();
                                let lane = champ_select.enemy_lane_champion_id;
                                handle.spawn(async move {
                                    let payload =
                                        build_payload(&rec, &dd, &cache_dir, lane).await;
                                    let _ = weak.upgrade_in_event_loop(move |ui| {
                                        if !ui.get_unsupported_mode() {
                                            apply_payload(&ui, payload);
                                        }
                                    });
                                });
                            }
                        }
                    }
                    Err(_) => {
                        if was_connected {
                            log.log("cliente de League desconectado");
                            {
                                let mut guard = state.lock().unwrap();
                                guard.blocked_message = None;
                                guard.queue = None;
                                guard.phase = String::new();
                            }
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_client_connected(false);
                                ui.set_connection_status(SharedString::from(
                                    "Cliente de League no detectado",
                                ));
                                ui.set_phase_label(SharedString::from(""));
                                ui.set_queue_label(SharedString::from(""));
                                ui.set_unsupported_mode(false);
                                ui.set_show_draft(false);
                                ui.set_draft_phase_label(SharedString::from(""));
                                ui.set_draft_gap_line(SharedString::from(""));
                                ui.set_has_matchup(false);
                                ui.set_enemy_picks(ModelRc::new(
                                    VecModel::<SharedString>::default(),
                                ));
                            });
                            was_connected = false;
                        } else {
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_client_connected(false);
                                ui.set_connection_status(SharedString::from(
                                    "Cliente de League no detectado. Ábrelo o usa la selección manual.",
                                ));
                            });
                        }
                    }
                }
                // Programador automático: arranca por cadencia fuera de
                // selección/partida y pausa la tanda si entras en una.
                maybe_auto_collect(&ctx, &weak);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    // Temporizador de progreso del colector: pinta el avance y, al
    // terminar una tanda, refresca la recomendación (la muestra local
    // puede haber cruzado el umbral).
    let collector_timer = slint::Timer::default();
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        let was_running = Arc::new(Mutex::new(false));
        collector_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(500),
            move || {
                let progress = ctx
                    .state
                    .lock()
                    .unwrap()
                    .collector_progress
                    .lock()
                    .unwrap()
                    .clone();
                let mut previous = was_running.lock().unwrap();
                if progress.running || *previous {
                    let summary = progress.summary_es();
                    let running = progress.running;
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_collector_running(running);
                        ui.set_collector_status(SharedString::from(summary.as_str()));
                    });
                    if *previous && !progress.running {
                        paint_coverage(&ctx, &weak);
                        paint_auto_collect_status(&ctx, &weak);
                        // Si la tanda se pausó por selección/partida no se
                        // pide recomendación nueva: la actual ya está y
                        // no hay que competir con la selección en curso.
                        if !ctx.state.lock().unwrap().collector_paused_for_phase {
                            fetch_recommendation(&ctx, weak.clone(), true);
                        }
                    }
                }
                *previous = progress.running;
            },
        );
    }

    // Callbacks de la interfaz.
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_champion_selected(move |name| {
            {
                let mut guard = ctx.state.lock().unwrap();
                if let Some(dd) = guard.dd.clone() {
                    if let Some(id) = dd.champion_id_by_name(name.as_str()) {
                        guard.manual_champion = dd.champion(id).cloned();
                    }
                }
            }
            fetch_recommendation(&ctx, weak.clone(), false);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_role_selected(move |label| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.manual_role = role_from_label(label.as_str());
            }
            fetch_recommendation(&ctx, weak.clone(), false);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_manual_mode_changed(move |manual| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.manual_mode = manual;
                guard.last_fetch_key = None;
            }
            fetch_recommendation(&ctx, weak.clone(), true);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_refresh_clicked(move || {
            fetch_recommendation(&ctx, weak.clone(), true);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_apply_clicked(move || {
            // Aplica la variante seleccionada (guard.recommendation ya
            // es su build) y marca la elección manual para que el
            // automático no la sobrescriba en esta selección.
            let (recommendation, variant_id, blocked) = {
                let guard = ctx.state.lock().unwrap();
                (
                    guard.recommendation.clone(),
                    guard.selected_variant.unwrap_or(VariantId::Principal),
                    guard.blocked_message.clone(),
                )
            };
            if let Some(message) = blocked {
                set_status(&weak, message);
                return;
            }
            let Some(rec) = recommendation else {
                set_status(&weak, "Todavía no hay recomendación que aplicar.".into());
                return;
            };
            let variant_title = variant_id.title_es();
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.manual_applied_key = Some(apply_key(&rec, variant_id));
            }
            ctx.log.log(&format!(
                "aplicar pedido variante {variant_title}: {} {} ({})",
                rec.champion_name,
                rec.mode.label_es(),
                rec.source.label_es()
            ));
            let component_ids = component_block_ids(&ctx, &rec);
            let weak = weak.clone();
            let log = ctx.log.clone();
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_busy(true));
            ctx.handle.spawn(async move {
                let message = match LcuClient::connect() {
                    Ok(client) => format!(
                        "Aplicada ({variant_title}): {}",
                        client
                            .apply_with_components(&rec, &component_ids)
                            .await
                            .summary_es()
                    ),
                    Err(e) => format!("No se pudo conectar con el cliente: {e}"),
                };
                log.log(&format!("aplicar resultado: {message}"));
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_busy(false);
                    ui.set_status_message(SharedString::from(message.as_str()));
                });
            });
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_open_opgg_clicked(move || {
            let url = {
                let guard = ctx.state.lock().unwrap();
                guard
                    .recommendation
                    .as_ref()
                    .and_then(|rec| rec.coachless_url.clone().or_else(|| rec.opgg_url.clone()))
                    .or_else(|| guard.contrast.as_ref().and_then(|rec| rec.opgg_url.clone()))
            };
            if let Some(url) = url {
                open_opgg_url(&url);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_toggle_contrast_clicked(move || {
            let (rec, dd, enemy_lane) = {
                let mut guard = ctx.state.lock().unwrap();
                let Some(contrast) = guard.contrast.take() else {
                    return;
                };
                let current = guard.recommendation.replace(contrast);
                guard.contrast = current;
                guard.showing_contrast = !guard.showing_contrast;
                (
                    guard.recommendation.clone(),
                    guard.dd.clone(),
                    guard.enemy_lane_champion_id,
                )
            };
            paint_source_block(&ctx, &weak);
            if let (Some(rec), Some(dd)) = (rec, dd) {
                let cache_dir = ctx.paths.cache_dir.clone();
                let weak = weak.clone();
                ctx.handle.spawn(async move {
                    let payload = build_payload(&rec, &dd, &cache_dir, enemy_lane).await;
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if !ui.get_unsupported_mode() {
                            apply_payload(&ui, payload);
                        }
                    });
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_open_settings_clicked(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_show_settings(true);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_auto_apply_changed(move |enabled| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.auto_apply = enabled;
            }
            ctx.save_settings();
            ctx.log.log(&format!(
                "aplicar automáticamente {}",
                if enabled { "activado" } else { "desactivado" }
            ));
            if enabled {
                maybe_auto_apply(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_auto_collect_changed(move |enabled| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.auto_collect = enabled;
                if enabled {
                    // Al activarlo, la cadencia se evalúa desde la última
                    // tanda registrada: si fue hace >45 min, arranca ya.
                    guard.next_auto_collect_at_unix = None;
                }
            }
            ctx.save_settings();
            ctx.log.log(&format!(
                "recolectar automáticamente {}",
                if enabled { "activado" } else { "desactivado" }
            ));
            if enabled {
                maybe_auto_collect(&ctx, &weak);
            } else {
                stop_auto_collector(&ctx, CollectorStopReason::Disabled);
                paint_auto_collect_status(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_session_mode_selected(move |label| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.session_mode = collector_mode_from_label(label.as_str());
            }
            paint_session(&ctx, &weak);
        });
    }

    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_dismiss_patch_notes_clicked(move || {
            {
                let mut guard = ctx.state.lock().unwrap();
                if let Some((current, _)) = &guard.patch_snapshots {
                    guard.settings.dismissed_patch_notes = current.patch.clone();
                }
            }
            ctx.save_settings();
            paint_patch_notes(&ctx, &weak);
        });
    }
    // El tooltip (v0.17) se posiciona y oculta en el propio markup
    // Slint: ancla junto al icono y retardo anti-parpadeo.
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_postgame_match_selected(move |index| {
            {
                let mut guard = ctx.state.lock().unwrap();
                if let Some(game) = guard.personal_matches.get(index.max(0) as usize) {
                    let match_id = game.match_id.clone();
                    if guard.postgame_selected_match_id.as_deref() != Some(match_id.as_str()) {
                        guard.postgame_selected_match_id = Some(match_id);
                        guard.postgame_error.clear();
                    }
                }
            }
            ensure_postgame_analysis(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_save_guardrail_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let parse = |value: SharedString| value.trim().parse::<u32>().unwrap_or(0).min(50);
            let loss = parse(ui.get_guardrail_loss_input());
            let games = parse(ui.get_guardrail_games_input());
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.guardrail_loss_streak = loss;
                guard.settings.guardrail_games_today = games;
                // Si se apaga o cambia el umbral, el aviso visible se retira
                // y se reevalúa con los nuevos valores.
                guard.guardrail_alert = String::new();
            }
            ctx.save_settings();
            ui.set_guardrail_loss_input(SharedString::from(loss.to_string().as_str()));
            ui.set_guardrail_games_input(SharedString::from(games.to_string().as_str()));
            ctx.log.log(&format!(
                "guardarraíl guardado: derrotas seguidas {loss}, partidas hoy {games} (0 = apagado)"
            ));
            update_guardrail(&ctx);
            paint_session(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_variant_selected(move |index| {
            // Cambiar de variante no refetchea: se reconstruye desde el
            // bundle guardado y se pinta la build elegida.
            {
                let mut guard = ctx.state.lock().unwrap();
                if let Some(set) = &guard.variants {
                    if let Some(variant) = set.variants.get(index as usize) {
                        guard.selected_variant = Some(variant.id);
                        guard.variant_user_chose = true;
                    }
                }
            }
            rebuild_variants(&ctx, &weak);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_about_clicked(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_show_about(!ui.get_show_about());
            }
        });
    }

    // --- Ajustes de la API de Riot ---
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_save_api_key_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let key = ui.get_api_key_input().to_string();
            if key.trim().is_empty() {
                ui.set_settings_status(SharedString::from("Escribe primero la clave de Riot."));
                return;
            }
            match store_riot_api_key(&key) {
                Ok(()) => {
                    let platform = {
                        let mut guard = ctx.state.lock().unwrap();
                        let platform =
                            Platform::from_id(&guard.settings.platform_id).unwrap_or_default();
                        guard.riot = riot_client_if_configured(Some(&key), platform);
                        guard.has_api_key = true;
                        guard.profile = None;
                        guard.profile_error = None;
                        platform
                    };
                    ctx.log.log(&format!(
                        "clave de Riot guardada en el almacén del sistema ({})",
                        platform.id
                    ));
                    ui.set_api_key_input(SharedString::from(""));
                    ui.set_has_api_key(true);
                    ui.set_settings_status(SharedString::from(
                        "Clave guardada en el almacén de credenciales del sistema.",
                    ));
                    ensure_profile(&ctx, &weak);
                    paint_personal(&ctx, &weak);
                }
                Err(e) => {
                    ui.set_settings_status(SharedString::from(e.to_string().as_str()));
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_delete_api_key_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            match delete_riot_api_key() {
                Ok(()) => {
                    {
                        let mut guard = ctx.state.lock().unwrap();
                        guard.riot = None;
                        guard.has_api_key = false;
                        guard.profile = None;
                        guard.profile_error = None;
                    }
                    ctx.log.log("clave de Riot borrada del almacén del sistema");
                    ui.set_has_api_key(false);
                    ui.set_settings_status(SharedString::from("Clave borrada."));
                    paint_personal(&ctx, &weak);
                    paint_bracket(&ctx, &weak);
                    paint_session(&ctx, &weak);
                    maybe_auto_collect(&ctx, &weak);
                }
                Err(e) => {
                    ui.set_settings_status(SharedString::from(e.to_string().as_str()));
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_platform_selected(move |label| {
            if let Some(platform) = platform_from_label(label.as_str()) {
                {
                    let mut guard = ctx.state.lock().unwrap();
                    guard.settings.platform_id = platform.id.to_string();
                    guard.profile = None;
                    if guard.has_api_key {
                        guard.riot = riot_client_if_configured(
                            load_riot_api_key().ok().flatten().as_deref(),
                            platform,
                        );
                    }
                }
                ctx.save_settings();
                ensure_profile(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_test_connection_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let typed_key = ui.get_api_key_input().to_string();
            let manual_name = ui.get_riot_id_name().to_string();
            let manual_tag = ui.get_riot_id_tag().to_string();
            let selected_platform =
                platform_from_label(ui.get_selected_platform_name().as_str()).unwrap_or_default();
            ui.set_settings_status(SharedString::from("Probando conexión con Riot…"));

            let ctx = ctx.clone();
            let weak = weak.clone();
            ctx.handle.clone().spawn(async move {
                let status = test_riot_connection(
                    &ctx,
                    &weak,
                    typed_key,
                    manual_name,
                    manual_tag,
                    selected_platform,
                )
                .await;
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_settings_status(SharedString::from(status.as_str()));
                });
                paint_personal(&ctx, &weak);
                paint_bracket(&ctx, &weak);
            });
        });
    }

    // --- Meta y Leaguepedia (v0.9) ---
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_meta_role_selected(move |label| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.meta_role = role_from_label(label.as_str());
                guard.meta = None;
                guard.meta_error = None;
            }
            ensure_meta(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_save_fandom_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let username = ui.get_fandom_username().to_string();
            let password = ui.get_fandom_password_input().to_string();
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.fandom_username = username.trim().to_string();
            }
            ctx.save_settings();
            if password.trim().is_empty() {
                ui.set_leaguepedia_status(SharedString::from(
                    "Usuario guardado. Escribe la bot password para guardarla también.",
                ));
                return;
            }
            match store_fandom_bot_password(&password) {
                Ok(()) => {
                    ctx.state.lock().unwrap().has_fandom_password = true;
                    ctx.log
                        .log("bot password de Fandom guardada en el almacén del sistema");
                    ui.set_fandom_password_input(SharedString::from(""));
                    ui.set_has_fandom_password(true);
                    ui.set_leaguepedia_status(SharedString::from(
                        "Bot password guardada en el almacén de credenciales del sistema.",
                    ));
                    ensure_pro_pool(&ctx, &weak);
                }
                Err(e) => {
                    ui.set_leaguepedia_status(SharedString::from(e.to_string().as_str()));
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_delete_fandom_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            match delete_fandom_bot_password() {
                Ok(()) => {
                    ctx.state.lock().unwrap().has_fandom_password = false;
                    ctx.log
                        .log("bot password de Fandom borrada del almacén del sistema");
                    ui.set_has_fandom_password(false);
                    ui.set_leaguepedia_status(SharedString::from(
                        "Bot password borrada. Se sigue en modo anónimo.",
                    ));
                }
                Err(e) => {
                    ui.set_leaguepedia_status(SharedString::from(e.to_string().as_str()));
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_test_fandom_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let username = ui.get_fandom_username().to_string();
            let typed = ui.get_fandom_password_input().to_string();
            ui.set_leaguepedia_status(SharedString::from("Probando conexión con Leaguepedia…"));
            let ctx = ctx.clone();
            let weak = weak.clone();
            ctx.handle.clone().spawn(async move {
                let password = if typed.trim().is_empty() {
                    load_fandom_bot_password().ok().flatten()
                } else {
                    Some(typed)
                };
                let status = match (username.trim().is_empty(), password) {
                    (false, Some(password)) => match LeaguepediaClient::new() {
                        Ok(mut client) => match client.login(username.trim(), &password).await {
                            Ok(()) => {
                                // Solo se guarda si el login funciona.
                                match store_fandom_bot_password(&password) {
                                    Ok(()) => {
                                        {
                                            let mut guard = ctx.state.lock().unwrap();
                                            guard.settings.fandom_username =
                                                username.trim().to_string();
                                            guard.has_fandom_password = true;
                                        }
                                        ctx.save_settings();
                                        let weak2 = weak.clone();
                                        let _ = weak2.upgrade_in_event_loop(|ui| {
                                            ui.set_has_fandom_password(true);
                                            ui.set_fandom_password_input(SharedString::from(""));
                                        });
                                        "Conexión correcta: login de bot password aceptado y guardado."
                                            .to_string()
                                    }
                                    Err(e) => e.to_string(),
                                }
                            }
                            Err(e) => e.to_string(),
                        },
                        Err(e) => e.to_string(),
                    },
                    _ => "Escribe tu usuario de Fandom y la bot password para probar. \
                          Sin ellos se usa el modo anónimo."
                        .to_string(),
                };
                ctx.log.log("prueba de conexión Leaguepedia terminada");
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_leaguepedia_status(SharedString::from(status.as_str()));
                });
                ensure_pro_pool(&ctx, &weak);
            });
        });
    }
    {
        ui.on_open_leaguepedia_help_clicked(move || {
            open_opgg_url("https://lol.fandom.com/wiki/Special:BotPasswords");
        });
    }

    // --- Colector local ---
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_save_pool_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_pool_text().to_string();
            let dd = ctx.state.lock().unwrap().dd.clone();
            let Some(dd) = dd else {
                ui.set_collector_status(SharedString::from(
                    "Espera a que cargue Data Dragon para validar la pool.",
                ));
                return;
            };
            let (entries, errors) = parse_pool_text(&text, |name| {
                dd.champion_id_by_name(name)
                    .and_then(|id| dd.champion(id).map(|c| (c.id, c.name.clone())))
            });
            if !errors.is_empty() {
                ui.set_collector_status(SharedString::from(errors.join("\n").as_str()));
                return;
            }
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.pool = entries.clone();
            }
            ctx.save_settings();
            ctx.log
                .log(&format!("pool guardada: {} campeones", entries.len()));
            ui.set_pool_text(SharedString::from(pool_to_text(&entries).as_str()));
            paint_collector_status(&ctx, &weak);
            paint_session(&ctx, &weak);
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.meta_role = main_pool_role(&guard.settings.clone());
            }
            ensure_meta(&ctx, &weak);
            ensure_pro_pool(&ctx, &weak);
            maybe_auto_collect(&ctx, &weak);
            ctx.state.lock().unwrap().draft_signature = String::new();
            refresh_draft(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_propose_pool_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let proposal = {
                let guard = ctx.state.lock().unwrap();
                match (&guard.profile, &guard.dd) {
                    (Some(profile), Some(dd)) => {
                        let mut lines = Vec::new();
                        for mastery in profile.masteries.iter().take(6) {
                            let Some(champion) = dd.champion(mastery.champion_id) else {
                                continue;
                            };
                            // Rol real si aparece en tus partidas recientes;
                            // si no, Central como marcador a ajustar.
                            let role = guard
                                .personal_matches
                                .iter()
                                .find(|m| {
                                    m.champion_id == mastery.champion_id
                                        && m.role != Role::Unknown
                                })
                                .map(|m| m.role)
                                .unwrap_or(Role::Mid);
                            lines.push(format!("{} {}", champion.name, role.label_es()));
                        }
                        Some(lines.join("\n"))
                    }
                    _ => None,
                }
            };
            match proposal {
                Some(text) if !text.is_empty() => {
                    ui.set_pool_text(SharedString::from(text.as_str()));
                    ui.set_collector_status(SharedString::from(
                        "Propuesta desde tu maestría: ajusta los roles si hace falta y pulsa «Guardar pool».",
                    ));
                }
                _ => {
                    ui.set_collector_status(SharedString::from(
                        "Necesito tu perfil de Riot cargado (clave + Probar conexión) para proponer la pool.",
                    ));
                    ensure_profile(&ctx, &weak);
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_tier_selected(move |label| {
            if let Some(tier) = tier_from_label(label.as_str()) {
                ctx.state.lock().unwrap().settings.collector_tier = tier.to_string();
                ctx.save_settings();
                paint_bracket(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_division_selected(move |label| {
            ctx.state.lock().unwrap().settings.collector_division = label.to_string();
            ctx.save_settings();
            paint_bracket(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_collector_mode_selected(move |label| {
            let mode = collector_mode_from_label(label.as_str());
            ctx.state.lock().unwrap().settings.collector_queue_id = mode.queue_id();
            ctx.save_settings();
            paint_bracket(&ctx, &weak);
            paint_collector_status(&ctx, &weak);
            maybe_auto_collect(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_collector_start_clicked(move || {
            start_collector(&ctx, &weak, false);
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_collector_stop_clicked(move || {
            {
                let mut guard = ctx.state.lock().unwrap();
                if guard.collector_progress.lock().unwrap().running {
                    guard.collector_stop_reason = Some(CollectorStopReason::Manual);
                }
                guard.collector_stop.store(true, Ordering::Relaxed);
            }
            ctx.log.log("detención del colector pedida");
        });
    }

    // --- Distribución y escritorio (v0.11) ---
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_open_update_clicked(move || {
            let url = ctx.state.lock().unwrap().update_url.clone();
            if let Some(url) = url {
                open_opgg_url(&url);
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_update_text(SharedString::from(""));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dismiss_update_clicked(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_update_text(SharedString::from(""));
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_check_updates_changed(move |enabled| {
            ctx.state.lock().unwrap().settings.check_updates = enabled;
            ctx.save_settings();
            ctx.log.log(&format!(
                "buscar actualizaciones {}",
                if enabled { "activado" } else { "desactivado" }
            ));
            if enabled {
                maybe_check_for_update(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_use_coachless_changed(move |enabled| {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.settings.use_coachless = enabled;
                if !enabled {
                    // Desactivado: fuera candidatas y ninguna petición más.
                    guard.coachless_candidates = Vec::new();
                    guard.coachless_fetch_key = None;
                }
            }
            ctx.save_settings();
            ctx.log.log(&format!(
                "Coachless para la Experimental {}",
                if enabled { "activado" } else { "desactivado" }
            ));
            rebuild_variants(&ctx, &weak);
            if enabled {
                ensure_coachless_current(&ctx, &weak);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_install_update_clicked(move || {
            install_update_clicked(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_export_backup_clicked(move || {
            export_backup_clicked(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_import_backup_clicked(move || {
            let raw_path = weak
                .upgrade()
                .map(|ui| ui.get_backup_path().to_string())
                .unwrap_or_default();
            import_backup_clicked(&ctx, &weak, &raw_path);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_copy_diagnostics_clicked(move || {
            copy_diagnostics_clicked(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_font_scale_selected(move |label| {
            let percent = normalize_font_scale_percent(
                label
                    .trim()
                    .trim_end_matches('%')
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(100),
            );
            ctx.state.lock().unwrap().settings.font_scale_percent = percent;
            ctx.save_settings();
            ctx.log.log(&format!("tamaño de letra {percent} %"));
            if let Some(ui) = weak.upgrade() {
                ui.set_font_scale(percent as f32 / 100.0);
                ui.set_font_scale_label(SharedString::from(format!("{percent} %").as_str()));
            }
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_minimize_to_tray_changed(move |enabled| {
            ctx.state.lock().unwrap().settings.minimize_to_tray = enabled;
            ctx.save_settings();
            ctx.log.log(&format!(
                "minimizar a la bandeja {}",
                if enabled { "activado" } else { "desactivado" }
            ));
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_minimize_clicked(move || {
            if let Some(ui) = weak.upgrade() {
                if ctx.state.lock().unwrap().settings.minimize_to_tray {
                    hide_window_to_tray(&ctx, &ui);
                } else {
                    ui.window().set_minimized(true);
                }
            }
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_close_clicked(move || {
            if ctx.state.lock().unwrap().settings.minimize_to_tray {
                if let Some(ui) = weak.upgrade() {
                    hide_window_to_tray(&ctx, &ui);
                }
            } else {
                quit_app(&ctx);
            }
        });
    }
    {
        // Cierre desde el sistema (Alt+F4, barra de tareas): mismo
        // criterio que el botón. Sin el ajuste, salir de verdad aunque
        // el icono de bandeja mantendría vivo el event loop.
        let ctx = ctx.clone();
        ui.window().on_close_requested(move || {
            if ctx.state.lock().unwrap().settings.minimize_to_tray {
                ctx.state.lock().unwrap().window_hidden_to_tray = true;
                slint::CloseRequestResponse::HideWindow
            } else {
                quit_app(&ctx);
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    // Bandeja del sistema nativa de Slint: mismo event loop, sin
    // coordinar un bucle Win32 aparte. Si el escritorio no ofrece
    // bandeja, la app sigue igual y queda nota en el registro.
    let tray = match AppTray::new() {
        Ok(tray) => {
            {
                let ctx = ctx.clone();
                let weak = ui.as_weak();
                tray.on_open_requested(move || {
                    if let Some(ui) = weak.upgrade() {
                        show_window(&ctx, &ui);
                    }
                });
            }
            {
                let ctx = ctx.clone();
                tray.on_quit_requested(move || quit_app(&ctx));
            }
            if let Err(e) = tray.show() {
                log.log(&format!("bandeja del sistema no disponible: {e}"));
            }
            Some(tray)
        }
        Err(e) => {
            log.log(&format!("bandeja del sistema no creada: {e}"));
            None
        }
    };

    // Atajo global Ctrl+Alt+R (solo Windows): el manager se crea en el
    // hilo principal, que es el del event loop Win32 de Slint, y los
    // eventos se drenan con un temporizador sin bloquear la UI.
    #[cfg(windows)]
    let hotkey_manager = {
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};
        use global_hotkey::GlobalHotKeyManager;
        use std::cell::RefCell;
        use std::rc::Rc;

        let hotkey = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyR);
        let manager: Rc<RefCell<Option<GlobalHotKeyManager>>> =
            Rc::new(RefCell::new(match GlobalHotKeyManager::new() {
                Ok(manager) => Some(manager),
                Err(e) => {
                    log.log(&format!("atajo global no disponible: {e}"));
                    None
                }
            }));
        let set_registered = {
            let manager = manager.clone();
            let log = log.clone();
            move |enabled: bool| {
                let guard = manager.borrow();
                let Some(manager) = guard.as_ref() else {
                    return;
                };
                let result = if enabled {
                    manager.register(hotkey)
                } else {
                    manager.unregister(hotkey)
                };
                match result {
                    Ok(()) => log.log(&format!(
                        "atajo global Ctrl+Alt+R {}",
                        if enabled { "registrado" } else { "liberado" }
                    )),
                    Err(e) => log.log(&format!(
                        "atajo global Ctrl+Alt+R no {}: {e} (¿lo usa otra app?)",
                        if enabled { "registrado" } else { "liberado" }
                    )),
                }
            }
        };
        if settings.global_hotkey {
            set_registered(true);
        }
        {
            let ctx = ctx.clone();
            let set_registered = set_registered.clone();
            ui.on_global_hotkey_changed(move |enabled| {
                ctx.state.lock().unwrap().settings.global_hotkey = enabled;
                ctx.save_settings();
                set_registered(enabled);
            });
        }
        let hotkey_timer = slint::Timer::default();
        {
            let ctx = ctx.clone();
            let weak = ui.as_weak();
            hotkey_timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(150),
                move || {
                    use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
                    while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                        if event.state != HotKeyState::Pressed {
                            continue;
                        }
                        if let Some(ui) = weak.upgrade() {
                            let hidden = ctx.state.lock().unwrap().window_hidden_to_tray;
                            if hidden || ui.window().is_minimized() {
                                show_window(&ctx, &ui);
                            } else {
                                hide_window_to_tray(&ctx, &ui);
                            }
                        }
                    }
                },
            );
        }
        // El temporizador y el manager viven hasta que termina main.
        (manager, hotkey_timer)
    };
    #[cfg(not(windows))]
    {
        let ctx = ctx.clone();
        ui.on_global_hotkey_changed(move |enabled| {
            ctx.state.lock().unwrap().settings.global_hotkey = enabled;
            ctx.save_settings();
            ctx.log
                .log("atajo global guardado; solo funciona en Windows");
        });
    }

    ui.show()?;
    log.log(&format!(
        "ventana visible en {} ms desde el arranque",
        startup_started.elapsed().as_millis()
    ));
    slint::run_event_loop()?;
    drop(tray);
    #[cfg(windows)]
    drop(hotkey_manager);
    log.log("cierre de Rift Companion");
    Ok(())
}

/// Prueba de conexión con Riot: autodetecta región e identidad desde el
/// cliente si está abierto, resuelve la cuenta y, si la clave tecleada
/// funciona, la guarda en el almacén del sistema.
async fn test_riot_connection(
    ctx: &AppCtx,
    weak: &slint::Weak<AppWindow>,
    typed_key: String,
    manual_name: String,
    manual_tag: String,
    selected_platform: Platform,
) -> String {
    let key = if typed_key.trim().is_empty() {
        match load_riot_api_key() {
            Ok(Some(key)) => key,
            Ok(None) => return "No hay clave: escribe tu clave de Riot primero.".to_string(),
            Err(e) => return e.to_string(),
        }
    } else {
        typed_key.trim().to_string()
    };

    let mut platform = selected_platform;
    let mut identity: Option<(String, String)> = None;
    if let Ok(client) = LcuClient::connect() {
        if let Some(region) = client.region().await {
            if let Some(detected) = Platform::from_lcu_region(&region) {
                platform = detected;
            }
        }
        if let Ok(summoner) = client.current_summoner().await {
            if !summoner.tag_line.is_empty() {
                identity = Some((summoner.game_name, summoner.tag_line));
            }
        }
    }
    let (name, tag) = identity.unwrap_or_else(|| {
        (
            manual_name.trim().to_string(),
            manual_tag.trim().trim_start_matches('#').to_string(),
        )
    });
    if name.is_empty() || tag.is_empty() {
        return "Abre el cliente de League o escribe tu Riot ID (nombre y TAG).".to_string();
    }

    let Some(client) = riot_client_if_configured(Some(&key), platform) else {
        return "La clave está vacía.".to_string();
    };
    let account = match client.account_by_riot_id(&name, &tag).await {
        Ok(account) => account,
        Err(e) => return e.to_string(),
    };
    let entries = client
        .league_entries_by_puuid(&account.puuid)
        .await
        .unwrap_or_default();
    let solo = entries
        .iter()
        .find(|entry| entry.mode() == Some(RankedMode::SoloDuo))
        .map(|entry| entry.label_es())
        .unwrap_or_else(|| "sin rango Solo/Dúo".to_string());

    // La clave funciona: se guarda en el almacén del sistema y se adopta.
    if let Err(e) = store_riot_api_key(&key) {
        return format!(
            "Conexión correcta ({}#{} en {}), pero la clave no se pudo guardar: {e}",
            account.game_name, account.tag_line, platform.label_es
        );
    }
    {
        let mut guard = ctx.state.lock().unwrap();
        guard.settings.platform_id = platform.id.to_string();
        guard.settings.riot_id_name = manual_name.trim().to_string();
        guard.settings.riot_id_tag = manual_tag.trim().trim_start_matches('#').to_string();
        guard.riot = Some(client);
        guard.has_api_key = true;
        guard.profile = None;
        guard.profile_error = None;
    }
    ctx.save_settings();
    ctx.log.log(&format!(
        "conexión con Riot probada: {}#{} en {}",
        account.game_name, account.tag_line, platform.id
    ));
    let platform_label = platform.label_es;
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_has_api_key(true);
        ui.set_api_key_input(SharedString::from(""));
        ui.set_selected_platform_name(SharedString::from(platform_label));
    });
    ensure_profile(ctx, weak);
    format!(
        "Conexión correcta: {}#{} en {} · Solo/Dúo: {solo}. Clave guardada en el almacén del sistema.",
        account.game_name, account.tag_line, platform.label_es
    )
}

/// Arranca una tanda del colector, manual (botón) o automática
/// (programador, solo con el ajuste activado). Sin clave o sin pool
/// no hace nada y devuelve `false`.
fn start_collector(ctx: &AppCtx, weak: &slint::Weak<AppWindow>, automatic: bool) -> bool {
    let (riot, store, config, before_samples) = {
        let mut guard = ctx.state.lock().unwrap();
        if guard.collector_progress.lock().unwrap().running {
            return false;
        }
        let Some(riot) = guard.riot.clone() else {
            drop(guard);
            if !automatic {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_collector_status(SharedString::from(
                        "El colector necesita tu clave de Riot: configúrala en «Ajustes de la API de Riot».",
                    ));
                    ui.set_show_settings(true);
                });
            }
            return false;
        };
        let Some(store) = guard.store.clone() else {
            drop(guard);
            if !automatic {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_collector_status(SharedString::from(
                        "No se pudo abrir el almacén local del colector.",
                    ));
                });
            }
            return false;
        };
        if guard.settings.pool.is_empty() {
            drop(guard);
            if !automatic {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_collector_status(SharedString::from(
                        "Define primero tu pool (Campeón Rol por línea) y pulsa «Guardar pool».",
                    ));
                });
            }
            return false;
        }
        let Some(dd) = guard.dd.clone() else {
            drop(guard);
            if !automatic {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_collector_status(SharedString::from(
                        "Espera a que cargue Data Dragon para saber el parche actual.",
                    ));
                });
            }
            return false;
        };
        let Some(patch) = patch_of_version(&dd.version) else {
            return false;
        };
        let mode = RankedMode::from_queue_id(guard.settings.collector_queue_id)
            .unwrap_or(RankedMode::SoloDuo);
        // Bracket: tu rango real si hay perfil; si no, el respaldo manual.
        let (tier, division) = guard
            .profile
            .as_ref()
            .and_then(|profile| profile.entry(mode))
            .map(|entry| {
                let division = if is_apex_tier(&entry.tier) {
                    "I".to_string()
                } else {
                    entry.rank.clone()
                };
                (entry.tier.clone(), division)
            })
            .unwrap_or_else(|| {
                (
                    guard.settings.collector_tier.clone(),
                    guard.settings.collector_division.clone(),
                )
            });
        // Con poca cobertura se abren semillas de divisiones vecinas;
        // con la pool cubierta, solo el bracket propio.
        let report = coverage_report(&store, &guard.settings.pool, mode, &patch);
        let neighbor_brackets = if pool_needs_neighbor_seeds(&report) {
            neighboring_brackets(&tier, &division)
        } else {
            Vec::new()
        };
        let before_samples: Vec<CollectorRunPoolSample> = report
            .entries
            .iter()
            .map(|entry| CollectorRunPoolSample {
                champion_id: entry.entry.champion_id,
                role: entry.entry.role,
                sample_before: entry.sample,
                sample_after: entry.sample,
            })
            .collect();
        let config = CollectorConfig {
            mode,
            tier,
            division,
            patch,
            pool: guard.settings.pool.clone(),
            neighbor_brackets,
            max_seeds: 60,
            matches_per_seed: 20,
            max_new_matches: 200,
        };
        guard.collector_stop.store(false, Ordering::Relaxed);
        guard.collector_automatic = automatic;
        guard.collector_stop_reason = None;
        guard.collector_paused_for_phase = false;
        (riot, store, config, before_samples)
    };

    ctx.log.log(&format!(
        "colector {} iniciado: {} {} {} parche {} pool {} campeones{}",
        if automatic { "automático" } else { "manual" },
        config.mode.label_es(),
        config.tier,
        config.division,
        config.patch,
        config.pool.len(),
        if config.neighbor_brackets.is_empty() {
            String::new()
        } else {
            format!(
                " · semillas también de {}",
                config
                    .neighbor_brackets
                    .iter()
                    .map(|(tier, division)| format!("{tier} {division}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    ));
    let (progress_arc, stop) = {
        let guard = ctx.state.lock().unwrap();
        (
            guard.collector_progress.clone(),
            guard.collector_stop.clone(),
        )
    };
    {
        let mut progress = progress_arc.lock().unwrap();
        *progress = CollectorProgress {
            running: true,
            message: "Arrancando el colector…".to_string(),
            ..Default::default()
        };
    }
    let _ = weak.upgrade_in_event_loop(|ui| {
        ui.set_collector_running(true);
        ui.set_collector_status(SharedString::from("Arrancando el colector…"));
    });
    paint_auto_collect_status(ctx, weak);

    let started_at = rift_core::model::now_unix() as i64;
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let collector = Collector::new(riot, store.clone(), stop.clone());
        let progress_for_callback = progress_arc.clone();
        let result = collector
            .run(&config, move |progress| {
                *progress_for_callback.lock().unwrap() = progress.clone();
            })
            .await;
        let progress = match result {
            Ok(progress) => progress,
            Err(e) => {
                ctx.log.log(&format!("colector con error: {e}"));
                let mut progress = progress_arc.lock().unwrap();
                progress.running = false;
                progress.errors += 1;
                progress.message = format!("El colector se detuvo con un error: {e}");
                progress.clone()
            }
        };
        let finished_at = rift_core::model::now_unix() as i64;
        let after_samples: Vec<CollectorRunPoolSample> = before_samples
            .iter()
            .map(|sample| CollectorRunPoolSample {
                sample_after: store.observation_count(
                    sample.champion_id,
                    sample.role,
                    config.mode,
                    &config.patch,
                ),
                ..sample.clone()
            })
            .collect();
        store.record_collector_run(
            &CollectorRunRecord {
                automatic,
                mode: config.mode,
                patch: config.patch.clone(),
                started_at_unix: started_at,
                finished_at_unix: finished_at,
                new_matches: progress.matches_processed as u64,
                skipped_matches: progress.matches_skipped as u64,
                errors: progress.errors as u64,
                stopped: stop.load(Ordering::Relaxed),
            },
            &after_samples,
        );
        {
            let mut guard = ctx.state.lock().unwrap();
            let stop_reason = guard.collector_stop_reason;
            guard.collector_automatic = false;
            guard.collector_stop_reason = None;
            if automatic {
                if stop_reason == Some(CollectorStopReason::BusyPhase) {
                    // Pausa, no tanda completa: reintento corto tras la
                    // selección/partida en vez de esperar la cadencia.
                    guard.collector_paused_for_phase = true;
                    guard.next_auto_collect_at_unix = Some(finished_at + AUTO_COLLECT_RETRY_SECS);
                } else {
                    guard.next_auto_collect_at_unix =
                        Some(finished_at + AUTO_COLLECT_INTERVAL_SECS);
                }
            }
        }
        ctx.log.log(&format!(
            "colector {} terminado: {} partidas nuevas, {} descartadas, {} errores",
            if automatic { "automático" } else { "manual" },
            progress.matches_processed,
            progress.matches_skipped,
            progress.errors
        ));
        paint_coverage(&ctx, &weak);
        paint_auto_collect_status(&ctx, &weak);
    });
    true
}
