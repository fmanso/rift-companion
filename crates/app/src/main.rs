#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rift_core::cache::RecommendationCache;
use rift_core::datadragon::{cache_icon, DataDragon};
use rift_core::diag::DiagLog;
use rift_core::lcu::LcuClient;
use rift_core::model::{
    ranked_gate, ChampionRef, QueueInfo, RankedGate, RankedMode, Recommendation, Role,
};
use rift_core::preset::load_presets;
use rift_core::provider::{CompositeProvider, RecommendationProvider};
use slint::{Image, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

const PRESETS_EXAMPLE: &str = include_str!("../../../assets/presets.example.json");

#[derive(Default)]
struct AppState {
    dd: Option<Arc<DataDragon>>,
    provider: Option<Arc<CompositeProvider>>,
    recommendation: Option<Recommendation>,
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
}

fn app_paths() -> Paths {
    if let Some(dirs) = directories::ProjectDirs::from("dev", "fmanso", "RiftCompanion") {
        Paths {
            cache_dir: dirs.cache_dir().to_path_buf(),
            config_dir: dirs.config_dir().to_path_buf(),
        }
    } else {
        let base = std::env::temp_dir().join("rift-companion");
        Paths {
            cache_dir: base.join("cache"),
            config_dir: base.join("config"),
        }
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
    let source_badge = match &rec.patch {
        Some(patch) => format!(
            "{} · {} · parche {patch}",
            rec.source.label_es(),
            rec.mode.label_es()
        ),
        None => format!("{} · {}", rec.source.label_es(), rec.mode.label_es()),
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

/// Pide la recomendación para el campeón/rol activos (manual o detectado).
fn fetch_recommendation(
    runtime: &tokio::runtime::Handle,
    state: &Arc<Mutex<AppState>>,
    paths: &Arc<Paths>,
    log: &Arc<DiagLog>,
    weak: slint::Weak<AppWindow>,
    force: bool,
) {
    let (champion, role, mode, enemy_lane, provider, dd) = {
        let mut guard = state.lock().unwrap();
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

    log.log(&format!(
        "recomendación pedida: {} {} {}",
        champion.name,
        role.label_es(),
        mode.label_es()
    ));
    set_status(
        &weak,
        format!("Buscando recomendación para {}…", champion.name),
    );
    let state = state.clone();
    let paths = paths.clone();
    let log = log.clone();
    runtime.spawn(async move {
        match provider.recommendation(&champion, role, mode).await {
            Ok(rec) => {
                log.log(&format!(
                    "recomendación obtenida: {} ({})",
                    rec.champion_name,
                    rec.source.label_es()
                ));
                let payload = build_payload(&rec, &dd, &paths.cache_dir, enemy_lane).await;
                {
                    let mut guard = state.lock().unwrap();
                    guard.recommendation = Some(rec);
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    apply_payload(&ui, payload);
                    ui.set_status_message(SharedString::from(
                        "Recomendación lista. Pulsa «Aplicar al cliente» cuando quieras.",
                    ));
                });
            }
            Err(e) => {
                log.log(&format!("recomendación fallida: {e}"));
                {
                    let mut guard = state.lock().unwrap();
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ui = AppWindow::new()?;
    let paths = Arc::new(app_paths());
    std::fs::create_dir_all(&paths.cache_dir)?;
    std::fs::create_dir_all(&paths.config_dir)?;

    let log = Arc::new(DiagLog::new(paths.config_dir.join("rift-companion.log")));
    log.log("arranque de Rift Companion 0.2");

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

    let state = Arc::new(Mutex::new(AppState {
        manual_role: Role::Mid,
        auto_role: Role::Unknown,
        ..Default::default()
    }));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();

    ui.set_role_names(ModelRc::new(VecModel::from(
        Role::all_known()
            .iter()
            .map(|role| SharedString::from(role.label_es()))
            .collect::<Vec<_>>(),
    )));
    ui.set_selected_role_name(SharedString::from(Role::Mid.label_es()));
    ui.set_status_message(SharedString::from("Cargando datos de Data Dragon…"));

    // Inicialización: Data Dragon, proveedor y lista de campeones.
    {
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
                    let provider = CompositeProvider::new(
                        RecommendationCache::new(paths.cache_dir.join("recommendations")),
                        presets,
                        dd.clone(),
                    )
                    .ok()
                    .map(Arc::new);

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
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        handle.clone().spawn(async move {
            let mut was_connected = false;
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
                        }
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
                            fetch_recommendation(
                                &handle,
                                &state,
                                &paths,
                                &log,
                                weak.clone(),
                                false,
                            );
                        } else if blocked.is_none() && lane_changed {
                            // Solo cambia el destacado del counter de tu línea:
                            // se repinta la recomendación sin volver a pedirla.
                            let (rec, dd) = {
                                let guard = state.lock().unwrap();
                                (guard.recommendation.clone(), guard.dd.clone())
                            };
                            if let (Some(rec), Some(dd)) = (rec, dd) {
                                let paths = paths.clone();
                                let weak = weak.clone();
                                let lane = champ_select.enemy_lane_champion_id;
                                handle.spawn(async move {
                                    let payload =
                                        build_payload(&rec, &dd, &paths.cache_dir, lane).await;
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

    // Callbacks de la interfaz.
    {
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        ui.on_champion_selected(move |name| {
            {
                let mut guard = state.lock().unwrap();
                if let Some(dd) = guard.dd.clone() {
                    if let Some(id) = dd.champion_id_by_name(name.as_str()) {
                        guard.manual_champion = dd.champion(id).cloned();
                    }
                }
            }
            fetch_recommendation(&handle, &state, &paths, &log, weak.clone(), false);
        });
    }
    {
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        ui.on_role_selected(move |label| {
            {
                let mut guard = state.lock().unwrap();
                guard.manual_role = role_from_label(label.as_str());
            }
            fetch_recommendation(&handle, &state, &paths, &log, weak.clone(), false);
        });
    }
    {
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        ui.on_manual_mode_changed(move |manual| {
            {
                let mut guard = state.lock().unwrap();
                guard.manual_mode = manual;
                guard.last_fetch_key = None;
            }
            fetch_recommendation(&handle, &state, &paths, &log, weak.clone(), true);
        });
    }
    {
        let state = state.clone();
        let paths = paths.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        ui.on_refresh_clicked(move || {
            fetch_recommendation(&handle, &state, &paths, &log, weak.clone(), true);
        });
    }
    {
        let state = state.clone();
        let log = log.clone();
        let weak = ui.as_weak();
        let handle = handle.clone();
        ui.on_apply_clicked(move || {
            let (recommendation, blocked) = {
                let guard = state.lock().unwrap();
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
            log.log(&format!(
                "aplicar pedido: {} {}",
                rec.champion_name,
                rec.mode.label_es()
            ));
            let weak = weak.clone();
            let log = log.clone();
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_busy(true));
            handle.spawn(async move {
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
        let state = state.clone();
        ui.on_open_opgg_clicked(move || {
            let url = {
                let guard = state.lock().unwrap();
                guard
                    .recommendation
                    .as_ref()
                    .and_then(|rec| rec.opgg_url.clone())
            };
            if let Some(url) = url {
                open_opgg_url(&url);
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

    ui.run()?;
    log.log("cierre de Rift Companion");
    Ok(())
}
