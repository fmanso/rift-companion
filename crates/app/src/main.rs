#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rift_core::cache::RecommendationCache;
use rift_core::collector::{Collector, CollectorConfig, CollectorProgress};
use rift_core::datadragon::{cache_icon, DataDragon};
use rift_core::diag::DiagLog;
use rift_core::lcu::LcuClient;
use rift_core::model::{
    patch_of_version, ranked_gate, ChampionRef, QueueInfo, RankedGate, RankedMode, Recommendation,
    Role,
};
use rift_core::preset::load_presets;
use rift_core::provider::{CompositeProvider, RecommendationProvider};
use rift_core::riot::{
    is_apex_tier, personal_champion_stats, riot_client_if_configured, tier_label_es,
    ChampionMastery, LeagueEntry, MatchDetail, Platform, RiotAccount, RiotClient, DIVISIONS,
    PLATFORMS, TIERS,
};
use rift_core::secrets::{delete_riot_api_key, load_riot_api_key, store_riot_api_key};
use rift_core::settings::{parse_pool_text, pool_to_text, AppSettings};
use rift_core::store::Store;
use slint::{Image, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, HashSet};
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

#[derive(Default)]
struct AppState {
    dd: Option<Arc<DataDragon>>,
    provider: Option<Arc<CompositeProvider>>,
    recommendation: Option<Recommendation>,
    /// Recomendación de la otra fuente (contraste etiquetado).
    contrast: Option<Recommendation>,
    showing_contrast: bool,
    decision_note: String,
    settings: AppSettings,
    riot: Option<RiotClient>,
    has_api_key: bool,
    profile: Option<Profile>,
    profile_loading: bool,
    profile_error: Option<String>,
    matches_by_mode: HashMap<RankedMode, Vec<MatchDetail>>,
    matches_loading: HashSet<RankedMode>,
    store: Option<Arc<Store>>,
    collector_stop: Arc<AtomicBool>,
    collector_progress: Arc<Mutex<CollectorProgress>>,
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
}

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
    runes: Vec<IconPayload>,
    spells: Vec<IconPayload>,
    starter: Vec<IconPayload>,
    core: Vec<IconPayload>,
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
            IconItem {
                icon,
                label: SharedString::from(payload.label.as_str()),
                has_icon,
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
    let path = match url {
        Some(url) => cache_icon(cache_dir, &url, &file_name).await,
        None => None,
    };
    IconPayload { label, path }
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
            .rune_name(*id)
            .map(str::to_string)
            .unwrap_or_else(|| shard_label(*id).to_string());
        let label = if index == 0 {
            match dd.style_name(rec.primary_style_id) {
                Some(style) => format!("{style}: {label}"),
                None => label,
            }
        } else if index == 4 {
            match dd.style_name(rec.sub_style_id) {
                Some(style) => format!("{style}: {label}"),
                None => label,
            }
        } else {
            label
        };
        runes.push(
            icon_payload(
                cache_dir,
                dd.rune_icon_url(*id),
                format!("rune-{id}.png"),
                label,
            )
            .await,
        );
    }

    let mut spells = Vec::new();
    for id in &rec.spell_ids {
        let label = dd.spell_name(*id).unwrap_or("Hechizo").to_string();
        spells.push(
            icon_payload(
                cache_dir,
                dd.spell_icon_url(*id),
                format!("spell-{id}.png"),
                label,
            )
            .await,
        );
    }

    let mut item_payloads = Vec::new();
    for ids in [
        &rec.starter_item_ids,
        &rec.core_item_ids,
        &rec.situational_item_ids,
    ] {
        let mut payloads = Vec::new();
        for id in ids {
            let label = dd.item_name(*id).unwrap_or("Objeto").to_string();
            payloads.push(
                icon_payload(
                    cache_dir,
                    Some(dd.item_icon_url(*id)),
                    format!("item-{id}.png"),
                    label,
                )
                .await,
            );
        }
        item_payloads.push(payloads);
    }
    let mut item_payloads = item_payloads.into_iter();

    let winrate_label = match (rec.win_rate, rec.sample_size) {
        (Some(rate), Some(sample)) => format!("Win rate {:.1}% · {sample} partidas", rate * 100.0),
        (Some(rate), None) => format!("Win rate {:.1}%", rate * 100.0),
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
        role_label: format!("Rol: {}", rec.role.label_es()),
        source_badge,
        winrate_label,
        skill_order_label: rec.skill_order.join("  →  "),
        skill_sequence_label: rec.skill_sequence.join(" "),
        has_opgg_url: rec.opgg_url.is_some(),
        runes,
        spells,
        starter: item_payloads.next().unwrap_or_default(),
        core: item_payloads.next().unwrap_or_default(),
        situational: item_payloads.next().unwrap_or_default(),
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
    ui.set_rune_items(icon_items(&payload.runes));
    ui.set_spell_items(icon_items(&payload.spells));
    ui.set_starter_items(icon_items(&payload.starter));
    ui.set_core_items(icon_items(&payload.core));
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
        .core_item_ids
        .iter()
        .map(|id| dd.item_name(*id).unwrap_or("Objeto").to_string())
        .collect();
    format!(
        "Contraste {source} · parche {} · n={} · winrate {} · núcleo: {}",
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
            guard.contrast.is_some(),
        )
    };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_source_note(SharedString::from(note.as_str()));
        ui.set_has_contrast(has_contrast);
        ui.set_contrast_text(SharedString::from(contrast_text.as_str()));
        ui.set_contrast_button_label(SharedString::from(button_label.as_str()));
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
        if let Some(matches) = state.matches_by_mode.get(&mode) {
            let stats = personal_champion_stats(matches, &profile.account.puuid, champion.id, mode);
            if stats.games > 0 {
                lines.push(format!(
                    "Tú con {} en {} (últimas {} partidas de la cola): {} victorias ({:.0}%) · KDA {:.2} · {:.1} CS/min",
                    champion.name,
                    mode.label_es(),
                    matches.len(),
                    stats.wins,
                    stats.win_rate().unwrap_or(0.0) * 100.0,
                    stats.kda().unwrap_or(0.0),
                    stats.cs_per_min().unwrap_or(0.0)
                ));
            } else {
                lines.push(format!(
                    "Sin partidas recientes con {} en {}",
                    champion.name,
                    mode.label_es()
                ));
            }
        } else if state.matches_loading.contains(&mode) {
            lines.push("Cargando tus últimas partidas…".to_string());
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
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.profile_loading = false;
            match result {
                Ok(profile) => {
                    guard.profile = Some(profile);
                    guard.profile_error = None;
                }
                Err(error) => {
                    guard.profile_error = Some(error);
                }
            }
        }
        paint_personal(&ctx, &weak);
        paint_bracket(&ctx, &weak);
        ensure_recent_matches(&ctx, &weak);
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

/// Descarga tus últimas partidas del modo actual si aún no están.
fn ensure_recent_matches(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (riot, puuid, mode) = {
        let mut guard = ctx.state.lock().unwrap();
        let mode = guard.current_mode;
        if guard.riot.is_none()
            || guard.profile.is_none()
            || guard.matches_by_mode.contains_key(&mode)
            || guard.matches_loading.contains(&mode)
        {
            return;
        }
        guard.matches_loading.insert(mode);
        (
            guard.riot.clone().unwrap(),
            guard.profile.as_ref().unwrap().account.puuid.clone(),
            mode,
        )
    };
    paint_personal(ctx, weak);
    let ctx = ctx.clone();
    let weak = weak.clone();
    ctx.handle.clone().spawn(async move {
        let result: Result<Vec<MatchDetail>, String> = async {
            let ids = riot
                .match_ids(&puuid, mode, 0, 30)
                .await
                .map_err(|e| e.to_string())?;
            let mut matches = Vec::new();
            for id in &ids {
                match riot.match_detail(id).await {
                    Ok(detail) => matches.push(detail),
                    Err(e) => {
                        ctx.log
                            .log(&format!("partida reciente {id} no cargada: {e}"));
                    }
                }
            }
            Ok(matches)
        }
        .await;
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.matches_loading.remove(&mode);
            match result {
                Ok(matches) => {
                    guard.matches_by_mode.insert(mode, matches);
                }
                Err(error) => {
                    guard.profile_error = Some(error);
                }
            }
        }
        paint_personal(&ctx, &weak);
    });
}

/// Pide la recomendación para el campeón/rol activos (manual o detectado).
fn fetch_recommendation(ctx: &AppCtx, weak: slint::Weak<AppWindow>, force: bool) {
    let (champion, role, mode, enemy_lane, provider, dd) = {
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
        let (Some(champion), Some(provider), Some(dd)) =
            (champion, guard.provider.clone(), guard.dd.clone())
        else {
            return;
        };
        let mode = guard.current_mode;
        let key = (champion.id, role, mode);
        if !force && guard.last_fetch_key == Some(key) {
            return;
        }
        guard.last_fetch_key = Some(key);
        (
            champion,
            role,
            mode,
            guard.enemy_lane_champion_id,
            provider,
            dd,
        )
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
                let payload =
                    build_payload(&bundle.main, &dd, &ctx.paths.cache_dir, enemy_lane).await;
                {
                    let mut guard = ctx.state.lock().unwrap();
                    guard.recommendation = Some(bundle.main);
                    guard.contrast = bundle.contrast;
                    guard.showing_contrast = false;
                    guard.decision_note = bundle.decision_note;
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    apply_payload(&ui, payload);
                    ui.set_status_message(SharedString::from(
                        "Recomendación lista. Pulsa «Aplicar al cliente» cuando quieras.",
                    ));
                });
                paint_source_block(&ctx, &weak);
                ensure_profile(&ctx, &weak);
                ensure_recent_matches(&ctx, &weak);
                paint_personal(&ctx, &weak);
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

/// Abre una URL https://op.gg/ en el navegador por defecto.
fn open_opgg_url(url: &str) {
    if !url.starts_with("https://op.gg/") {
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

/// Estado inicial del colector: muestra acumulada de la pool en el
/// parche actual, sin arrancar nada.
fn paint_collector_status(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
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
                    .map(|id| dd.item_name(*id).unwrap_or("Objeto").to_string())
                    .collect();
                let matched = rec
                    .core_item_ids
                    .iter()
                    .filter(|id| summary.item_ids.contains(id))
                    .count();
                lines.push(format!(
                    "Tu build final: {}. De la recomendada ({}) llevabas {matched}/{} objetos núcleo.",
                    owned.join(", "),
                    rec.source.label_es(),
                    rec.core_item_ids.len()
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ui = AppWindow::new()?;
    let paths = Arc::new(app_paths());
    std::fs::create_dir_all(&paths.cache_dir)?;
    std::fs::create_dir_all(&paths.config_dir)?;
    std::fs::create_dir_all(&paths.data_dir)?;

    let log = Arc::new(DiagLog::new(paths.config_dir.join("rift-companion.log")));
    log.log("arranque de Rift Companion 0.4");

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

    let state = Arc::new(Mutex::new(AppState {
        manual_role: Role::Mid,
        auto_role: Role::Unknown,
        settings: settings.clone(),
        riot,
        has_api_key,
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
                    .map(|provider| match store {
                        Some(store) => Arc::new(provider.with_store(store)),
                        None => Arc::new(provider),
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
                        }
                        if champ_select.phase == "ChampSelect" && previous_phase != "ChampSelect" {
                            let _ = weak.upgrade_in_event_loop(|ui| {
                                ui.set_show_postgame(false);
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
                        ctx.log.log(&format!(
                            "colector terminado: {} partidas nuevas, {} descartadas, {} errores",
                            progress.matches_processed, progress.matches_skipped, progress.errors
                        ));
                        fetch_recommendation(&ctx, weak.clone(), true);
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
            let (recommendation, blocked) = {
                let guard = ctx.state.lock().unwrap();
                (guard.recommendation.clone(), guard.blocked_message.clone())
            };
            if let Some(message) = blocked {
                set_status(&weak, message);
                return;
            }
            let Some(rec) = recommendation else {
                set_status(&weak, "Todavía no hay recomendación que aplicar.".into());
                return;
            };
            ctx.log.log(&format!(
                "aplicar pedido: {} {} ({})",
                rec.champion_name,
                rec.mode.label_es(),
                rec.source.label_es()
            ));
            let weak = weak.clone();
            let log = ctx.log.clone();
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_busy(true));
            ctx.handle.spawn(async move {
                let message = match LcuClient::connect() {
                    Ok(client) => client.apply(&rec).await.summary_es(),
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
                    .and_then(|rec| rec.opgg_url.clone())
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
                        guard.matches_by_mode.clear();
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
                        guard.matches_by_mode.clear();
                    }
                    ctx.log.log("clave de Riot borrada del almacén del sistema");
                    ui.set_has_api_key(false);
                    ui.set_settings_status(SharedString::from("Clave borrada."));
                    paint_personal(&ctx, &weak);
                    paint_bracket(&ctx, &weak);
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
                    guard.matches_by_mode.clear();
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
                                .matches_by_mode
                                .values()
                                .flat_map(|matches| matches.iter())
                                .filter_map(|detail| {
                                    detail.participant(&profile.account.puuid)
                                })
                                .find(|p| {
                                    p.champion_id == mastery.champion_id
                                        && p.role != Role::Unknown
                                })
                                .map(|p| p.role)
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
        });
    }
    {
        let ctx = ctx.clone();
        let weak = ui.as_weak();
        ui.on_collector_start_clicked(move || {
            start_collector(&ctx, &weak);
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_collector_stop_clicked(move || {
            ctx.state
                .lock()
                .unwrap()
                .collector_stop
                .store(true, Ordering::Relaxed);
            ctx.log.log("detención del colector pedida");
        });
    }

    ui.run()?;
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
        guard.matches_by_mode.clear();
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

/// Arranca una tanda del colector. Nunca se llama solo: únicamente desde
/// el botón. Sin clave o sin pool, avisa y no hace nada.
fn start_collector(ctx: &AppCtx, weak: &slint::Weak<AppWindow>) {
    let (riot, store, config) = {
        let guard = ctx.state.lock().unwrap();
        if guard.collector_progress.lock().unwrap().running {
            return;
        }
        let Some(riot) = guard.riot.clone() else {
            drop(guard);
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_collector_status(SharedString::from(
                    "El colector necesita tu clave de Riot: configúrala en «Ajustes de la API de Riot».",
                ));
                ui.set_show_settings(true);
            });
            return;
        };
        let Some(store) = guard.store.clone() else {
            drop(guard);
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_collector_status(SharedString::from(
                    "No se pudo abrir el almacén local del colector.",
                ));
            });
            return;
        };
        if guard.settings.pool.is_empty() {
            drop(guard);
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_collector_status(SharedString::from(
                    "Define primero tu pool (Campeón Rol por línea) y pulsa «Guardar pool».",
                ));
            });
            return;
        }
        let Some(dd) = guard.dd.clone() else {
            drop(guard);
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_collector_status(SharedString::from(
                    "Espera a que cargue Data Dragon para saber el parche actual.",
                ));
            });
            return;
        };
        let Some(patch) = patch_of_version(&dd.version) else {
            return;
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
        let config = CollectorConfig {
            mode,
            tier,
            division,
            patch,
            pool: guard.settings.pool.clone(),
            max_seeds: 60,
            matches_per_seed: 20,
            max_new_matches: 200,
        };
        guard.collector_stop.store(false, Ordering::Relaxed);
        (riot, store, config)
    };

    ctx.log.log(&format!(
        "colector iniciado por el usuario: {} {} {} parche {} pool {} campeones",
        config.mode.label_es(),
        config.tier,
        config.division,
        config.patch,
        config.pool.len()
    ));
    let progress_arc = ctx.state.lock().unwrap().collector_progress.clone();
    let stop = ctx.state.lock().unwrap().collector_stop.clone();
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

    let ctx = ctx.clone();
    ctx.handle.clone().spawn(async move {
        let collector = Collector::new(riot, store, stop);
        let progress_for_callback = progress_arc.clone();
        let result = collector
            .run(&config, move |progress| {
                *progress_for_callback.lock().unwrap() = progress.clone();
            })
            .await;
        if let Err(e) = result {
            let mut progress = progress_arc.lock().unwrap();
            progress.running = false;
            progress.message = format!("El colector se detuvo con un error: {e}");
            ctx.log.log(&format!("colector con error: {e}"));
        }
    });
}
