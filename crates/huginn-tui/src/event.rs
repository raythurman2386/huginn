//! Input, mouse, paste, resize, and agent event handling.

use anyhow::Result;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;
use std::collections::HashSet;
use tokio::sync::mpsc;

use huginn_agent::AgentEvent;
use huginn_config::Settings;
use huginn_persist::session::{Session, SessionStore};
use huginn_proto::{self as plan, AgentState};

use crate::blocks::{BlockKind, ToolBlock};
use crate::commands;
use crate::completion::apply as apply_completion;
use crate::dispatch;
use crate::input::{
    clamp_char_boundary, delete_char_at_cursor, delete_char_before_cursor, history_recall_active,
    history_recall_down, history_recall_up, insert_char_at_cursor, kill_to_end, kill_to_start,
    kill_word_before, move_cursor_left, move_cursor_right, MAX_HISTORY, MAX_INPUT_CHARS,
};
use crate::render::prewrap_visible_indexed;
use crate::selection::{copy_to_clipboard, selection_text, word_bounds, DisplayPos, Selection};
use crate::state::{
    abort_current_turn, deactivate_tool, dismiss_pending_plan, format_tool_args,
    handle_plan_response, interrupt_running_turn, permission_allowed_answer, reset_session,
    show_plan, start_task, TuiState, QUIT_CONFIRM_WINDOW, STOP_BTN,
};
use crate::ui::compute_layout;

/// Spawn a dedicated OS thread that blocks on `crossterm::event::read()` and
/// forwards terminal events into an async Tokio channel without blocking the
/// Tokio runtime.
pub(crate) fn spawn_input_reader() -> mpsc::UnboundedReceiver<Event> {
    let (tx, rx) = mpsc::unbounded_channel();
    let _ = std::thread::Builder::new()
        .name("tui-input".into())
        .spawn(move || {
            while let Ok(ev) = event::read() {
                if tx.send(ev).is_err() {
                    break;
                }
            }
        });
    rx
}

/// Recompute slash-command completion using live `settings` and `config_file`,
/// triggering a non-blocking background fetch for live provider models when
/// completing `/model`.
pub(crate) fn refresh_completion(
    state: &mut TuiState,
    settings: &Settings,
    config_file: &huginn_config::ConfigFile,
    in_flight_fetches: &mut HashSet<String>,
    model_fetch_tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
) {
    let trimmed = state.input.trim_start();
    if trimmed.starts_with("/model ") || trimmed.starts_with("/m ") {
        crate::maybe_spawn_model_fetch(&settings.provider, in_flight_fetches, model_fetch_tx);
    }
    let arg_candidates =
        |cmd: &str| -> Vec<String> { crate::completion_arg_candidates(settings, config_file, cmd) };
    state.recompute_completion(&arg_candidates);
}

/// Handle a single terminal event. Returns `Ok(true)` if the UI loop should exit.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_terminal_event(
    ev: Event,
    state: &mut TuiState,
    settings: &mut Settings,
    config_file: &huginn_config::ConfigFile,
    store: &SessionStore,
    session: &mut Session,
    compact_at: &mut usize,
    app_name: &str,
    term_size: Rect,
    in_flight_fetches: &mut HashSet<String>,
    model_fetch_tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
) -> Result<bool> {
    match ev {
        Event::Key(key) if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat => {
            handle_key_event(
                key,
                state,
                settings,
                config_file,
                store,
                session,
                compact_at,
                app_name,
                term_size,
                in_flight_fetches,
                model_fetch_tx,
            )
            .await
        }
        Event::Paste(text) => {
            handle_paste_event(
                &text,
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
            Ok(false)
        }
        Event::Resize(_w, _h) => {
            state.input_dirty = true;
            Ok(false)
        }
        Event::Mouse(m) => {
            let chunks = compute_layout(term_size, state);
            let log_rect = chunks[1];
            handle_mouse_event(&m, state, term_size, log_rect, store, session);
            Ok(false)
        }
        _ => Ok(false),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_key_event(
    key: KeyEvent,
    state: &mut TuiState,
    settings: &mut Settings,
    config_file: &huginn_config::ConfigFile,
    store: &SessionStore,
    session: &mut Session,
    compact_at: &mut usize,
    app_name: &str,
    term_size: Rect,
    in_flight_fetches: &mut HashSet<String>,
    model_fetch_tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
) -> Result<bool> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let ctrl_c = matches!(key.code, KeyCode::Char('c')) && ctrl;

    if state.model_picker.is_some() && state.prompt_blocks_picker() {
        state.close_model_picker();
    }
    if state.model_picker.is_some() && !ctrl_c {
        let mut closed = false;
        match key.code {
            KeyCode::Esc => {
                state.model_picker = None;
                state.input_dirty = true;
                closed = true;
            }
            KeyCode::Enter => {
                dispatch::confirm_model_picker(
                    state,
                    settings,
                    store,
                    session,
                    compact_at,
                    config_file,
                )
                .await;
                closed = true;
            }
            KeyCode::Up => {
                if let Some(picker) = state.model_picker.as_mut() {
                    picker.move_up();
                }
                state.input_dirty = true;
            }
            KeyCode::Down => {
                if let Some(picker) = state.model_picker.as_mut() {
                    picker.move_down();
                }
                state.input_dirty = true;
            }
            KeyCode::Char('p' | 'P') if ctrl && !alt => {
                if let Some(picker) = state.model_picker.as_mut() {
                    picker.move_up();
                }
                state.input_dirty = true;
            }
            KeyCode::Backspace => {
                if let Some(picker) = state.model_picker.as_mut() {
                    picker.backspace();
                }
                state.input_dirty = true;
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                if let Some(picker) = state.model_picker.as_mut() {
                    picker.push_char(c);
                }
                state.input_dirty = true;
            }
            _ => {}
        }
        if closed {
            refresh_completion(
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
        }
        return Ok(false);
    }

    match key.code {
        KeyCode::Char('c') if ctrl => {
            if state.running {
                let had_question = state.pending_question.is_some();
                interrupt_running_turn(state, store, session);
                state.push_system(if had_question {
                    "✗ denied (ctrl+c)"
                } else {
                    "⏹ interrupted (ctrl+c)"
                });
                state.log_dirty = true;
            } else if state
                .quit_armed
                .is_some_and(|t| t.elapsed() <= QUIT_CONFIRM_WINDOW)
            {
                return Ok(true);
            } else {
                state.quit_armed = Some(std::time::Instant::now());
                state.push_system("press ctrl+c again to quit");
                state.log_dirty = true;
            }
        }
        KeyCode::Char('n') if ctrl && !alt => {
            reset_session(state, session, store, settings, app_name, *compact_at)?;
        }
        KeyCode::Char('o' | 'O') if ctrl && !alt => {
            state.expand_tool_previews = !state.expand_tool_previews;
            state.log_dirty = true;
        }
        KeyCode::Char('a' | 'A') if ctrl && !alt => {
            if state.pending_question.is_none() {
                state.cursor = 0;
                state.input_dirty = true;
            }
        }
        KeyCode::Char('e' | 'E') if ctrl && !alt => {
            if state.pending_question.is_none() {
                state.cursor = state.input.len();
                state.input_dirty = true;
            }
        }
        KeyCode::Char('u' | 'U') if ctrl && !alt => {
            if state.pending_question.is_some() || !state.input.is_empty() {
                kill_to_start(&mut state.input, &mut state.cursor);
                state.input_dirty = true;
                refresh_completion(
                    state,
                    settings,
                    config_file,
                    in_flight_fetches,
                    model_fetch_tx,
                );
            }
        }
        KeyCode::Char('k' | 'K') if ctrl && !alt => {
            if state.pending_question.is_some() || !state.input.is_empty() {
                kill_to_end(&mut state.input, &mut state.cursor);
                state.input_dirty = true;
                refresh_completion(
                    state,
                    settings,
                    config_file,
                    in_flight_fetches,
                    model_fetch_tx,
                );
            }
        }
        KeyCode::Char('w' | 'W') if ctrl && !alt => {
            if state.pending_question.is_some() || !state.input.is_empty() {
                kill_word_before(&mut state.input, &mut state.cursor);
                state.input_dirty = true;
                refresh_completion(
                    state,
                    settings,
                    config_file,
                    in_flight_fetches,
                    model_fetch_tx,
                );
            }
        }
        KeyCode::BackTab => {
            if !state.running && state.pending_question.is_none() {
                if let Some(comp) = state.completion.as_mut() {
                    comp.prev();
                    state.input_dirty = true;
                } else {
                    let m = state.cycle_mode();
                    settings.mode = m;
                    state.push_system(format!("mode: {}", m.label()));
                    state.log_dirty = true;
                }
            }
        }
        KeyCode::Up => {
            if let Some(comp) = state.completion.as_mut() {
                comp.prev();
                state.input_dirty = true;
            } else if history_recall_active(
                state.input.is_empty(),
                state.prompt_history.len(),
                state.hist_idx,
            ) {
                if let Some((recalled, idx)) =
                    history_recall_up(&state.prompt_history, state.hist_idx)
                {
                    state.input = recalled;
                    state.cursor = state.input.len();
                    state.hist_idx = idx;
                    state.input_dirty = true;
                } else {
                    scroll_log_by(state, 1);
                }
            } else {
                scroll_log_by(state, 1);
            }
        }
        KeyCode::Down => {
            if let Some(comp) = state.completion.as_mut() {
                comp.next();
                state.input_dirty = true;
            } else if history_recall_active(
                state.input.is_empty(),
                state.prompt_history.len(),
                state.hist_idx,
            ) {
                if let Some((recalled, idx)) =
                    history_recall_down(&state.prompt_history, state.hist_idx)
                {
                    state.input = recalled;
                    state.cursor = state.input.len();
                    state.hist_idx = idx;
                    state.input_dirty = true;
                } else {
                    scroll_log_by(state, -1);
                }
            } else {
                scroll_log_by(state, -1);
            }
        }
        KeyCode::PageUp => scroll_log_by(state, 10),
        KeyCode::PageDown => scroll_log_by(state, -10),
        KeyCode::Left => {
            if state.pending_question.is_none() {
                move_cursor_left(&state.input, &mut state.cursor);
                state.input_dirty = true;
            }
        }
        KeyCode::Right => {
            if state.pending_question.is_none() {
                move_cursor_right(&state.input, &mut state.cursor);
                state.input_dirty = true;
            }
        }
        KeyCode::Home => {
            if state.input.is_empty() {
                sync_log_max_scroll(state, term_size);
                state.scroll = state.log_max_scroll;
                state.auto_scroll = false;
                state.selection = None;
                state.input_dirty = true;
            } else if state.pending_question.is_none() {
                state.cursor = 0;
                state.input_dirty = true;
            }
        }
        KeyCode::End => {
            if state.input.is_empty() {
                state.scroll = 0;
                state.auto_scroll = true;
                state.selection = None;
                state.input_dirty = true;
            } else if state.pending_question.is_none() {
                state.cursor = state.input.len();
                state.input_dirty = true;
            }
        }
        KeyCode::Char('m' | 'M')
            if alt
                && !ctrl
                && state.pending_permission.is_none()
                && state.pending_question.is_none()
                && !state.plan_pending =>
        {
            state.open_model_picker(config_file, &settings.provider.name, &settings.model);
        }
        KeyCode::Tab => {
            if state.pending_question.is_none() {
                if let Some(comp) = state.completion.as_mut() {
                    if comp.span_holds_selected(&state.input) {
                        comp.next();
                    }
                    if let Some(cand) = comp.candidates.get(comp.selected).cloned() {
                        let (new_input, new_cursor) = apply_completion(&state.input, comp, &cand);
                        state.input = new_input;
                        state.cursor = new_cursor;
                        comp.replace_end = comp.replace_start + cand.len();
                        state.input_dirty = true;
                    }
                }
            }
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            if state.pending_permission.is_some()
                && state.input.is_empty()
                && matches!(c, 'y' | 'Y' | 'n' | 'N')
            {
                if let Some(reply) = state.pending_question.take() {
                    let allowed = permission_allowed_answer(&c.to_string());
                    let _ = reply.send(if allowed { "y" } else { "n" }.to_string());
                    state.pending_permission = None;
                    state.status = "running".into();
                    state.push_system(if allowed { "✓ allowed" } else { "✗ denied" });
                    state.log_dirty = true;
                }
                return Ok(false);
            }
            if state.pending_question.is_some() || state.input.chars().count() < MAX_INPUT_CHARS {
                insert_char_at_cursor(&mut state.input, &mut state.cursor, c);
                state.input_dirty = true;
            }
            state.hist_idx = state.prompt_history.len();
            refresh_completion(
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
        }
        KeyCode::Backspace => {
            if state.pending_question.is_some() || !state.input.is_empty() {
                delete_char_before_cursor(&mut state.input, &mut state.cursor);
                state.input_dirty = true;
            }
            refresh_completion(
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
        }
        KeyCode::Delete => {
            if state.pending_question.is_some() || !state.input.is_empty() {
                delete_char_at_cursor(&mut state.input, &mut state.cursor);
                state.input_dirty = true;
            }
            refresh_completion(
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
        }
        KeyCode::Enter if shift || alt => {
            if state.pending_question.is_none() && state.input.chars().count() < MAX_INPUT_CHARS {
                insert_char_at_cursor(&mut state.input, &mut state.cursor, '\n');
                state.input_dirty = true;
                state.hist_idx = state.prompt_history.len();
                refresh_completion(
                    state,
                    settings,
                    config_file,
                    in_flight_fetches,
                    model_fetch_tx,
                );
            }
        }
        KeyCode::Enter => {
            if let Some(comp) = state.completion.take() {
                let holds_candidate = comp
                    .candidates
                    .iter()
                    .any(|c| comp.span_holds_candidate(&state.input, c));
                if !holds_candidate {
                    if let Some(candidate) = comp.candidates.get(comp.selected) {
                        let (new_input, new_cursor) =
                            apply_completion(&state.input, &comp, candidate);
                        state.input = new_input;
                        state.cursor = new_cursor;
                        state.input_dirty = true;
                    }
                    return Ok(false);
                }
            }
            let is_permission = state.pending_permission.is_some();
            if state.input.trim().is_empty() && !is_permission {
                return Ok(false);
            }
            let text = state.input.trim().to_string();
            state.clear_input();
            state.scroll = 0;
            state.auto_scroll = true;
            state.selection = None;
            state.turn_tool_count = 0;
            state.live_tool = None;

            if let Some(pc) = commands::parse(&text) {
                dispatch::dispatch_slash_command(
                    state,
                    &pc,
                    settings,
                    store,
                    session,
                    compact_at,
                    config_file,
                )
                .await?;
                return Ok(false);
            }

            if let Some(reply) = state.pending_question.take() {
                let answer = if state.pending_permission.is_some() {
                    let allowed = permission_allowed_answer(&text);
                    state.push_system(if allowed { "✓ allowed" } else { "✗ denied" });
                    if allowed {
                        "y".to_string()
                    } else {
                        "n".to_string()
                    }
                } else if text.is_empty() {
                    "n".to_string()
                } else {
                    text.clone()
                };
                let _ = reply.send(answer.clone());
                state.pending_question_text = None;
                state.pending_permission = None;
                state.status = "running".into();
                state.push_system(format!("→ answered: {answer}"));
                state.log_dirty = true;
                return Ok(false);
            }

            if state.running {
                match state.steer_tx.clone() {
                    Some(tx) => {
                        if tx.send(text.clone()).is_ok() {
                            state.push_user(text);
                            state.log_dirty = true;
                            return Ok(false);
                        }
                        state.pending_late_steer = Some(text);
                        return Ok(false);
                    }
                    None => {
                        state.pending_late_steer = Some(text);
                        return Ok(false);
                    }
                }
            }

            if !text.is_empty() {
                state.prompt_history.push(text.clone());
                if state.prompt_history.len() > MAX_HISTORY {
                    state.prompt_history.remove(0);
                }
            }
            state.hist_idx = state.prompt_history.len();
            if state.plan_pending {
                handle_plan_response(state, &text, settings, store, session)?;
            } else {
                start_task(state, &text, settings, store, session)?;
            }
        }
        KeyCode::Esc => {
            if state.completion.take().is_some() {
                state.completion_dismissed_at = Some(state.input.chars().count());
                state.input_dirty = true;
            } else if state.selection.take().is_some() {
                state.input_dirty = true;
            } else if let Some(reply) = state.pending_question.take() {
                let was_permission = state.pending_permission.is_some();
                let _ = reply.send("n".to_string());
                state.pending_question_text = None;
                state.pending_permission = None;
                state.status = if state.running {
                    "running".into()
                } else {
                    "ready".into()
                };
                state.push_system(if was_permission {
                    "✗ denied"
                } else {
                    "question dismissed"
                });
                state.log_dirty = true;
            } else if state.running {
                interrupt_running_turn(state, store, session);
                state.push_system("⏹ interrupted (esc)");
                state.log_dirty = true;
            } else if state.plan_pending {
                dismiss_pending_plan(state);
                state.push_system("plan dismissed");
                state.log_dirty = true;
            } else if state
                .quit_armed
                .is_some_and(|t| t.elapsed() <= QUIT_CONFIRM_WINDOW)
            {
                return Ok(true);
            } else {
                state.quit_armed = Some(std::time::Instant::now());
                state.push_system("press esc again to quit");
                state.log_dirty = true;
            }
        }
        _ => {}
    }

    Ok(false)
}

fn handle_paste_event(
    text: &str,
    state: &mut TuiState,
    settings: &Settings,
    config_file: &huginn_config::ConfigFile,
    in_flight_fetches: &mut HashSet<String>,
    model_fetch_tx: &mpsc::UnboundedSender<(String, Vec<String>)>,
) {
    if state.model_picker.is_some() && state.prompt_blocks_picker() {
        state.close_model_picker();
    }
    if state.model_picker.is_some() {
        if let Some(picker) = state.model_picker.as_mut() {
            for c in text.chars().filter(|c| !c.is_control()) {
                picker.push_char(c);
            }
        }
        state.input_dirty = true;
    } else if state.pending_question.is_none() {
        let remaining = MAX_INPUT_CHARS.saturating_sub(state.input.chars().count());
        let pasted: String = text
            .chars()
            .filter(|c| *c != '\r')
            .take(remaining)
            .collect();
        if !pasted.is_empty() {
            let at = clamp_char_boundary(&state.input, state.cursor);
            state.input.insert_str(at, &pasted);
            state.cursor = at + pasted.len();
            state.input_dirty = true;
            state.hist_idx = state.prompt_history.len();
            refresh_completion(
                state,
                settings,
                config_file,
                in_flight_fetches,
                model_fetch_tx,
            );
        }
    }
}

/// Handle one [`AgentEvent`] from the currently running turn.
pub(crate) async fn handle_agent_event(
    ev: AgentEvent,
    state: &mut TuiState,
    settings: &Settings,
    store: &SessionStore,
    session: &mut Session,
) -> Result<()> {
    match ev {
        AgentEvent::TextDelta(t) => {
            state.assistant_text.push_str(&t);
            if let Some(BlockKind::Assistant(a)) = state.blocks.last_mut() {
                a.push_chunk(&t);
                state.stream_patch = true;
            } else {
                state.push_assistant(t);
            }
            if state.auto_scroll {
                state.scroll = 0;
            }
        }
        AgentEvent::Steered(text) => {
            state.push_system(format!("→ steered: {text}"));
            state.log_dirty = true;
        }
        AgentEvent::ToolStart { name, args } => {
            if name == "run_shell" {
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                    let snippet: String = cmd.chars().take(500).collect();
                    let _ = store.log_event(session, "shell", &snippet);
                }
            } else if name == "web_search" || name == "web_fetch" {
                let arg = args
                    .get("query")
                    .or_else(|| args.get("url"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let snippet: String = arg.chars().take(500).collect();
                let _ = store.log_event(session, &name, &snippet);
            }
            let args_str = format_tool_args(&args);
            let snip: String = args_str.chars().take(60).collect();
            let label = format!("⇢ {name}({snip})");
            state.live_tool = Some(label.clone());
            state.turn_tool_count += 1;
            state.status = "running".into();
            let tb = ToolBlock::start(name, label);
            state.blocks.push(BlockKind::Tool(tb));
            state.log_dirty = true;
        }
        AgentEvent::ToolEnd { name, preview } => {
            state.status = "running".into();
            deactivate_tool(&mut state.blocks, &name, &preview, state.tick);
            state.live_tool = state.blocks.iter().rev().find_map(|b| match b {
                BlockKind::Tool(tb) if tb.active => Some(tb.text().to_string()),
                _ => None,
            });
            state.refresh_task_hint(settings);
            state.log_dirty = true;
        }
        AgentEvent::Iteration(n) => {
            state.status = format!("thinking… (iter {n}/{})", state.iterations_max);
            let _ = store.log_event(
                session,
                "iteration",
                &format!("iter {n}/{}", state.iterations_max),
            );
            state.input_dirty = true;
        }
        AgentEvent::Subagent { iter } => {
            state.status = format!("delegated sub-task running… (sub-iter {iter})");
            let _ = store.log_event(session, "subagent", &format!("sub-agent iter {iter}"));
            state.input_dirty = true;
        }
        AgentEvent::Compacted {
            before_tokens,
            after_tokens,
            note,
        } => {
            let line = if note.is_empty() {
                format!("⟳ compacted ~{before_tokens} → ~{after_tokens} tokens")
            } else {
                format!("⟳ compacted ~{before_tokens} → ~{after_tokens} tokens — {note}")
            };
            state.push_system(line);
            state.log_dirty = true;
        }
        AgentEvent::Retry { attempt, delay_ms } => {
            state.push_system(format!("⟳ retry {attempt}/3 in {delay_ms}ms"));
            state.log_dirty = true;
        }
        AgentEvent::VerifyRequired => {
            state.push_system("⟳ verify required — re-running to enforce run_tests".to_string());
            state.log_dirty = true;
        }
        AgentEvent::RecoveryPatch { path, reason } => {
            state.push_system(format!(
                "⚠ recovery patch → {path} ({reason})  ·  git apply {path}"
            ));
            state.log_dirty = true;
        }
        AgentEvent::Checkpoint(msgs) => {
            if !msgs.is_empty() {
                state.session_messages = msgs;
                state.messages_dirty = true;
                let _ = store.save_all_messages(session, &state.session_messages);
            }
        }
        AgentEvent::SessionTitle(title) => {
            if session.summary.title.is_empty() {
                let _ = store.update_summary(session, Some(title));
            }
        }
        AgentEvent::PlanProgress(plan) => {
            state.plan_preview = plan::format_plan(&plan)
                .lines()
                .map(|s| s.to_string())
                .collect();
            state.active_plan = Some(plan);
            state.input_dirty = true;
        }
        AgentEvent::AskUser { question, reply } => {
            state.push_system(format!("❓ {question}"));
            state.log_dirty = true;
            state.pending_question = Some(reply);
            state.pending_question_text = Some(question);
            state.pending_permission = None;
            state.close_model_picker();
            state.status = "awaiting answer".into();
            state.clear_input();
            state.scroll = 0;
        }
        AgentEvent::AskPermission { command, reply } => {
            state.push_permission_prompt(&command);
            state.pending_question = Some(reply);
            state.pending_question_text = None;
            state.pending_permission = Some(command);
            state.close_model_picker();
            state.status = "permission required".into();
            state.clear_input();
            state.scroll = 0;
        }
        AgentEvent::Done => {
            state.pending_question = None;
            state.pending_question_text = None;
            state.pending_permission = None;
            if let Some(handle) = state.task_handle.take() {
                if let Ok(Ok(msgs)) = handle.await {
                    if !msgs.is_empty() || state.session_messages.is_empty() {
                        state.session_messages = msgs;
                        state.messages_dirty = true;
                        let _ = store.save_all_messages(session, &state.session_messages);
                        let _ = store.update_summary(session, None);
                        if store.snapshot_patch(session).unwrap_or(false) {
                            state.push_system(format!(
                                "diff snapshot → .huginn/sessions/{}/last.patch",
                                session.summary.id
                            ));
                        }
                    }
                }
            }
            state.event_rx = None;

            if state.mode.plans_first() && state.agent_state == AgentState::Planning {
                let plan = plan::parse_plan(&state.assistant_text);
                state.active_plan = Some(plan.clone());
                state.plan_preview = plan::format_plan(&plan)
                    .lines()
                    .map(|s| s.to_string())
                    .collect();
                state.push_system(String::new());
                state.push_system("plan ready — approve or revise below");
                state.plan_pending = true;
                state.close_model_picker();
                state.agent_state = AgentState::AwaitingApproval;
                state.status = "awaiting plan approval".into();
            } else {
                state.plan_preview.clear();
                state.status = "ready".into();
                state.agent_state = AgentState::Idle;
            }
            state.running = false;
            state.steer_tx = None;
            if let Some(last) = state.pending_late_steer.take() {
                if state.mode.plans_first() && state.agent_state == AgentState::AwaitingApproval {
                    state.push_system(format!(
                        "note: your message arrived after the turn \
                         finished — send it again to apply: {last}"
                    ));
                } else {
                    start_task(state, &last, settings, store, session)?;
                }
            }
            state.finish_turn_teardown();
            state.refresh_task_hint(settings);
        }
        AgentEvent::Error(e) => {
            state.pending_question = None;
            state.pending_question_text = None;
            state.pending_permission = None;
            abort_current_turn(state);
            state.push_error(e);
            state.plan_preview.clear();
            state.status = "ready".into();
            state.agent_state = AgentState::Idle;
            state.running = false;
            state.finish_turn_teardown();
            state.refresh_task_hint(settings);
        }
    }
    Ok(())
}

/// Recompute [`TuiState::log_max_scroll`] from the current terminal layout.
pub(crate) fn sync_log_max_scroll(state: &mut TuiState, size: Rect) {
    let chunks = compute_layout(size, state);
    let log_rect = chunks[1];
    let content_width = (log_rect.width.saturating_sub(4) as usize).max(1);
    let log_h = log_rect.height.saturating_sub(1) as usize;
    state.refresh_log_rows(content_width);
    state.log_max_scroll = state
        .log_total_rows
        .saturating_sub(log_h)
        .min(usize::from(u16::MAX)) as u16;
}

/// Adjust log scroll by `delta` rows (positive = toward older content / up).
/// Invalidates any active viewport-relative mouse selection when scroll moves.
pub(crate) fn scroll_log_by(state: &mut TuiState, delta: i32) {
    let max = state.log_max_scroll;
    let cur = state.scroll.min(max);
    let prev = state.scroll;
    if delta >= 0 {
        state.scroll = cur.saturating_add(delta as u16).min(max);
        state.auto_scroll = false;
    } else {
        state.scroll = cur.saturating_sub((-delta) as u16);
        if state.scroll == 0 {
            state.auto_scroll = true;
        }
    }
    if state.scroll != prev {
        state.selection = None;
    }
    state.input_dirty = true;
}

/// Map a terminal mouse position to a display-line coordinate inside the log
/// content region (excluding borders, including the bottom border row).
pub(crate) fn mouse_to_display_pos(m: &MouseEvent, log_rect: Rect) -> Option<DisplayPos> {
    if m.row < log_rect.top() || m.row >= log_rect.bottom().saturating_sub(1) {
        return None;
    }
    if m.column < log_rect.left() || m.column >= log_rect.right() {
        return None;
    }
    let left = log_rect.left() + 2;
    let col = m.column.saturating_sub(left) as usize;
    let row = m.row.saturating_sub(log_rect.top()) as usize;
    Some(DisplayPos { row, col })
}

fn current_display(state: &mut TuiState, log_rect: Rect) -> (Vec<Line<'static>>, u16) {
    let content_width = (log_rect.width.saturating_sub(4)) as usize;
    let log_h = log_rect.height.saturating_sub(1) as usize;
    state.refresh_log_rows(content_width.max(1));
    prewrap_visible_indexed(
        &state.cached_log_lines,
        &state.log_row_prefix,
        content_width.max(1),
        state.scroll as usize,
        log_h,
    )
}

pub(crate) fn handle_mouse_event(
    m: &MouseEvent,
    state: &mut TuiState,
    size: Rect,
    log_rect: Rect,
    store: &SessionStore,
    session: &mut Session,
) {
    match m.kind {
        MouseEventKind::ScrollUp => {
            let chunks = compute_layout(size, state);
            if show_plan(state) && m.row >= chunks[2].top() && m.row < chunks[2].bottom() {
                let plan_visible_h = chunks[2].height.saturating_sub(2) as usize;
                let max_plan_scroll = state
                    .plan_total_lines()
                    .saturating_sub(plan_visible_h)
                    .min(usize::from(u16::MAX)) as u16;
                state.plan_scroll = state.plan_scroll.saturating_add(1).min(max_plan_scroll);
                state.input_dirty = true;
            } else {
                scroll_log_by(state, 3);
            }
        }
        MouseEventKind::ScrollDown => {
            let chunks = compute_layout(size, state);
            if show_plan(state) && m.row >= chunks[2].top() && m.row < chunks[2].bottom() {
                state.plan_scroll = state.plan_scroll.saturating_sub(1);
                state.input_dirty = true;
            } else {
                scroll_log_by(state, -3);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let chunks = compute_layout(size, state);
            let status_rect = chunks[3];
            if state.running
                && m.row == status_rect.y
                && m.column >= status_rect.right().saturating_sub(STOP_BTN.len() as u16)
            {
                interrupt_running_turn(state, store, session);
                state.push_system("⏹ stopped (click)");
                state.log_dirty = true;
                return;
            }

            if let Some(display_pos) = mouse_to_display_pos(m, log_rect) {
                let (display, _offset) = current_display(state, log_rect);
                if let Some((last_tick, last_pos)) = state.last_click {
                    if state.tick.wrapping_sub(last_tick) < 30
                        && last_pos.row == display_pos.row
                        && (last_pos.col as isize - display_pos.col as isize).abs() <= 2
                    {
                        if let Some(ws) = word_bounds(&display, display_pos) {
                            state.selection = Some(ws);
                            state.copy_status = None;
                        }
                    } else {
                        state.selection = Some(Selection::new(display_pos, display_pos));
                        state.copy_status = None;
                    }
                } else {
                    state.selection = Some(Selection::new(display_pos, display_pos));
                    state.copy_status = None;
                }
                state.last_click = Some((state.tick, display_pos));
                state.input_dirty = true;
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if let Some(display_pos) = mouse_to_display_pos(m, log_rect) {
                if let Some(sel) = state.selection.as_mut() {
                    sel.extend(display_pos);
                    state.copy_status = None;
                    state.input_dirty = true;
                }
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if let Some(sel) = state.selection {
                let (display, _offset) = current_display(state, log_rect);
                let text = selection_text(&display, sel);
                if !text.is_empty() {
                    let n = text.chars().count();
                    let copied = copy_to_clipboard(&text);
                    let msg = match copied {
                        Some(_) => format!("copied {n} chars"),
                        None => format!("selected {n} chars (no clipboard tool)"),
                    };
                    state.copy_status = Some((state.tick, msg));
                } else {
                    state.selection = None;
                }
                state.input_dirty = true;
            }
        }
        _ => {}
    }
}
