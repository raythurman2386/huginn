//! Interactive TUI — Grok Build–inspired layout for Huginn.

use anyhow::Result;
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use huginn_agent::context::history_tokens;
use huginn_config::Settings;
use huginn_persist::session::{Session, SessionStore};

mod blocks;
pub mod commands;
mod completion;
mod dispatch;
mod event;
mod input;
mod markdown;
mod picker;
mod render;
mod selection;
mod state;
mod status;
mod terminal;
mod theme;
mod ui;

pub use theme::Theme;

use blocks::BlockKind;
use render::{
    has_active_glimmer, message_to_block, render_assistant_lines, render_blocks_with_options,
};
use state::{
    begin_agent_turn, interrupt_running_turn, reset_session, theme_name, TuiState,
    QUIT_CONFIRM_WINDOW,
};

static MODEL_COMPLETION_CACHE: OnceLock<Mutex<HashMap<String, Option<Vec<String>>>>> =
    OnceLock::new();

fn provider_cache_key(provider: &huginn_config::Provider) -> String {
    format!(
        "{}|{}|{}",
        provider.name,
        provider.base_url,
        provider.api_key.as_deref().unwrap_or_default()
    )
}

fn cached_provider_models(provider: &huginn_config::Provider) -> Option<Vec<String>> {
    let cache = MODEL_COMPLETION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = provider_cache_key(provider);
    cache
        .lock()
        .ok()
        .and_then(|map| map.get(&key).cloned())
        .flatten()
}

pub(crate) fn store_provider_models(key: String, models: Vec<String>) {
    let cache = MODEL_COMPLETION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let value = if models.is_empty() {
        None
    } else {
        Some(models)
    };
    if let Ok(mut map) = cache.lock() {
        map.insert(key, value);
    }
}

pub(crate) fn maybe_spawn_model_fetch(
    provider: &huginn_config::Provider,
    in_flight: &mut HashSet<String>,
    tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
) {
    let key = provider_cache_key(provider);
    let cache = MODEL_COMPLETION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if cache.lock().ok().is_some_and(|map| map.contains_key(&key)) {
        return;
    }
    if !in_flight.insert(key.clone()) {
        return;
    }
    let provider = provider.clone();
    let tx = tx.clone();
    tokio::spawn(async move {
        let models = huginn_config::fetch_live_provider_models_async(&provider).await;
        let _ = tx.send((key, models));
    });
}

/// Argument completion candidates for slash commands that accept a value.
pub fn completion_arg_candidates(
    settings: &Settings,
    config_file: &huginn_config::ConfigFile,
    cmd: &str,
) -> Vec<String> {
    match cmd {
        "theme" => {
            let mut names = vec!["omarchy".to_string()];
            names.extend(Theme::all().iter().map(|(n, _)| n.to_string()));
            names
        }
        "effort" => ["none", "minimal", "low", "medium", "high", "xhigh"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        "provider" => huginn_config::known_provider_names(config_file),
        "model" => {
            let mut preferred = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            let mut push_unique = |value: &str| {
                if !value.trim().is_empty() && seen.insert(value.to_string()) {
                    preferred.push(value.to_string());
                }
            };

            for value in [
                settings.model.as_str(),
                settings.provider.default_model.as_str(),
            ] {
                push_unique(value);
            }
            if let Some(cfg) = config_file.providers.get(&settings.provider.name) {
                if let Some(model) = &cfg.default_model {
                    push_unique(model);
                }
            }
            if let Some(curated) =
                huginn_config::curated_models(config_file, &settings.provider.name)
            {
                for name in curated {
                    push_unique(&name);
                }
                return preferred;
            }
            if let Some(cached) = cached_provider_models(&settings.provider) {
                for name in cached {
                    push_unique(&name);
                }
            }
            for candidate in huginn_config::fallback_models(&settings.provider.name) {
                push_unique(&candidate);
            }
            for candidate in huginn_config::DEFAULT_FALLBACK_MODELS {
                push_unique(candidate);
            }

            preferred
        }
        _ => Vec::new(),
    }
}

/// Run the interactive Ratatui interface until the user quits.
pub async fn run_tui(
    mut settings: Settings,
    config_file: huginn_config::ConfigFile,
    resume_session: Option<Session>,
) -> Result<()> {
    let workspace = settings.workspace.clone();
    let native = config_file.mcp.specs();
    let mcp = tokio::task::spawn_blocking(move || {
        let specs =
            huginn_agent::mcp::merge_specs(huginn_agent::plugins::mcp_specs(&workspace), native);
        huginn_agent::mcp::connect_specs(&specs)
    })
    .await
    .unwrap_or(None);

    let (mut term_guard, mut terminal) = terminal::TerminalGuard::enter()?;

    let mut compact_at = ((settings.context_window - settings.context_window / 8) as f32
        * settings.compact_threshold) as usize;

    let app_name = "huginn";

    let store = SessionStore::for_settings(&settings)?;
    let mut session = if let Some(s) = resume_session {
        s
    } else {
        store.create_with_provider(&settings.provider.name, &settings.model)?
    };
    let resumed_len = session.messages.len();
    let resumed = resumed_len > 0;

    settings.session_state_dir = Some(store.state_dir(&session.summary.id));

    let mut state = TuiState::new(&settings, app_name, compact_at);
    if let Some(mcp) = mcp {
        let names = mcp.server_names().join(", ");
        state.push_system(format!("mcp: {names} ({} tools)", mcp.tool_count()));
        state.mcp = Some(mcp);
    }
    if resumed {
        state.push_system(format!(
            "resumed session {} ({resumed_len} messages)",
            session.summary.id,
        ));
        state.session_messages = session.messages.clone();
        state.messages_dirty = true;
        for msg in &session.messages {
            if let Some(block) = message_to_block(msg) {
                state.blocks.push(block);
            }
        }
        state.push_system(String::new());
        state.log_dirty = true;
    }

    const MAX_LOG_ENTRIES: usize = 2000;
    const DRAW_INTERVAL: Duration = Duration::from_millis(60);
    const OMARCHY_POLL_INTERVAL: Duration = Duration::from_millis(1500);

    let mut last_draw = Instant::now() - DRAW_INTERVAL;
    let mut input_rx = event::spawn_input_reader();
    let (model_fetch_tx, mut model_fetch_rx) = mpsc::unbounded_channel::<(String, Vec<String>)>();
    let mut in_flight_fetches: HashSet<String> = HashSet::new();

    let mut anim_tick = tokio::time::interval(DRAW_INTERVAL);
    anim_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut omarchy_tick = tokio::time::interval(OMARCHY_POLL_INTERVAL);
    omarchy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    'ui: loop {
        if state.blocks.len() > MAX_LOG_ENTRIES {
            let drop = state.blocks.len() - MAX_LOG_ENTRIES;
            state.blocks.drain(..drop);
            state.header_present = false;
            state.log_dirty = true;
        }

        let glimmer_active = has_active_glimmer(&state.blocks, state.tick);
        let animating = state.running
            || state.live_tool.is_some()
            || glimmer_active
            || state.pending_question.is_some()
            || state
                .copy_status
                .as_ref()
                .is_some_and(|(start, _)| state.tick.wrapping_sub(*start) < 50)
            || state
                .quit_armed
                .is_some_and(|t| t.elapsed() <= QUIT_CONFIRM_WINDOW);

        let immediate_draw = state.log_dirty || state.input_dirty || state.messages_dirty;
        let throttled_due =
            (state.stream_patch || animating) && last_draw.elapsed() >= DRAW_INTERVAL;

        if immediate_draw || throttled_due {
            if state.log_dirty {
                let (rendered, tail) = render_blocks_with_options(
                    &state.blocks,
                    state.tick,
                    state.theme,
                    state.expand_tool_previews,
                );
                state.cached_log_lines = rendered;
                state.log_gen += 1;
                state.last_assistant_lines = tail;
                state.log_dirty = false;
                state.stream_patch = false;
            } else if state.stream_patch {
                let tail_text = state
                    .blocks
                    .iter()
                    .rev()
                    .find_map(|b| match b {
                        BlockKind::Assistant(a) => Some(a.text()),
                        _ => None,
                    })
                    .unwrap_or("");
                let new_tail = render_assistant_lines(tail_text, state.theme);
                let new_tail_len = new_tail.len();
                state.cached_log_lines.truncate(
                    state
                        .cached_log_lines
                        .len()
                        .saturating_sub(state.last_assistant_lines),
                );
                state.cached_log_lines.extend(new_tail);
                state.log_gen += 1;
                state.last_assistant_lines = new_tail_len;
                state.stream_patch = false;
            }

            if state.messages_dirty {
                state.cached_est_tokens = history_tokens(&state.session_messages);
                state.messages_dirty = false;
            }

            terminal::draw_synchronized(&mut terminal, |f| {
                ui::draw_ui(f, app_name, &settings, &mut state);
            })?;
            state.input_dirty = false;
            last_draw = Instant::now();
        }

        if state.title_handle.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(handle) = state.title_handle.take() {
                if let Ok(Some(title)) = handle.await {
                    if session.summary.title.is_empty() {
                        let _ = store.update_summary(&mut session, Some(title));
                    }
                }
            }
        }

        if state.quit {
            break 'ui;
        }

        let need_anim_tick = animating || state.stream_patch;
        let follow_omarchy = state.follow_omarchy;

        tokio::select! {
            maybe_ev = input_rx.recv() => {
                let Some(first) = maybe_ev else {
                    break 'ui;
                };
                let term_size: Rect = terminal.size().unwrap_or_default().into();
                if event::handle_terminal_event(
                    first,
                    &mut state,
                    &mut settings,
                    &config_file,
                    &store,
                    &mut session,
                    &mut compact_at,
                    app_name,
                    term_size,
                    &mut in_flight_fetches,
                    &model_fetch_tx,
                ).await? {
                    break 'ui;
                }
                while let Ok(ev) = input_rx.try_recv() {
                    let term_size: Rect = terminal.size().unwrap_or_default().into();
                    if event::handle_terminal_event(
                        ev,
                        &mut state,
                        &mut settings,
                        &config_file,
                        &store,
                        &mut session,
                        &mut compact_at,
                        app_name,
                        term_size,
                        &mut in_flight_fetches,
                        &model_fetch_tx,
                    ).await? {
                        break 'ui;
                    }
                    if state.quit {
                        break 'ui;
                    }
                }
            }
            maybe_agent = async {
                match state.event_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(first) = maybe_agent {
                    let mut batch = vec![first];
                    if let Some(rx) = state.event_rx.as_mut() {
                        while let Ok(ev) = rx.try_recv() {
                            batch.push(ev);
                        }
                    }
                    for ev in batch {
                        event::handle_agent_event(ev, &mut state, &settings, &store, &mut session).await?;
                    }
                } else {
                    state.event_rx = None;
                }
            }
            Some((key, models)) = model_fetch_rx.recv() => {
                in_flight_fetches.remove(&key);
                store_provider_models(key, models);
                let trimmed = state.input.trim_start();
                if trimmed.starts_with("/model ") || trimmed.starts_with("/m ") {
                    event::refresh_completion(
                        &mut state,
                        &settings,
                        &config_file,
                        &mut in_flight_fetches,
                        &model_fetch_tx,
                    );
                    state.input_dirty = true;
                }
            }
            _ = anim_tick.tick(), if need_anim_tick => {
                if animating {
                    state.tick = state.tick.wrapping_add(1);
                    if has_active_glimmer(&state.blocks, state.tick) {
                        state.log_dirty = true;
                    }
                }
            }
            _ = omarchy_tick.tick(), if follow_omarchy => {
                if let Some(mtime) = crate::theme::omarchy_colors_mtime() {
                    if state.omarchy_mtime != Some(mtime) {
                        if let Some((theme, mtime)) = Theme::read_omarchy_theme() {
                            state.omarchy_mtime = Some(mtime);
                            if state.theme != theme {
                                state.theme = theme;
                                state.log_dirty = true;
                            }
                        }
                    }
                }
            }
        }
    }

    let _ = store.save_all_messages(&session, &state.session_messages);
    let _ = store.snapshot_patch(&session);
    term_guard.restore();
    Ok(())
}

#[cfg(test)]
mod tests;
