//! TUI application state, session/turn lifecycle helpers, and pure state queries.

use anyhow::Result;
use ratatui::text::Line;
use tokio::sync::mpsc;

use huginn_agent::mcp::McpHandle;
use huginn_agent::{generate_session_title, is_title_prompt, Agent, AgentEvent, ChatMessage};
use huginn_config::{Mode, Settings};
use huginn_persist::session::{Session, SessionStore};
use huginn_proto::{self as plan, AgentState, Approval, WorkStatus};

use crate::blocks::{
    AssistantBlock, BlockKind, ErrorBlock, PermissionBlock, SystemBlock, ToolBlock, UserBlock,
};
use crate::completion::{candidates_for, Completion};
use crate::picker;
use crate::render::row_prefix_sums;
use crate::selection::{DisplayPos, Selection};
use crate::status::fmt_tokens;
use crate::Theme;

/// How long a first Esc / Ctrl+C "press again to quit" hint stays armed.
pub(crate) const QUIT_CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

/// The `[stop]` button rendered at the right edge of the status strip.
pub(crate) const STOP_BTN: &str = "[stop]";

/// Complete mutable state of the interactive TUI.
pub(crate) struct TuiState {
    pub(crate) blocks: Vec<BlockKind>,
    pub(crate) header_present: bool,
    pub(crate) log_dirty: bool,
    pub(crate) cached_log_lines: Vec<Line<'static>>,
    pub(crate) log_row_prefix: Vec<usize>,
    pub(crate) log_total_rows: usize,
    pub(crate) log_width: usize,
    pub(crate) log_gen: u64,
    pub(crate) last_rows_gen: u64,
    pub(crate) last_assistant_lines: usize,
    pub(crate) stream_patch: bool,
    pub(crate) cached_est_tokens: usize,
    pub(crate) cached_task_hint: String,
    pub(crate) expand_tool_previews: bool,
    pub(crate) messages_dirty: bool,
    pub(crate) input_dirty: bool,
    pub(crate) input: String,
    pub(crate) cursor: usize,
    pub(crate) completion: Option<Completion>,
    pub(crate) model_picker: Option<picker::ModelPicker>,
    pub(crate) status: String,
    pub(crate) iterations_max: usize,
    pub(crate) plan_pending: bool,
    pub(crate) plan_preview: Vec<String>,
    pub(crate) active_plan: Option<huginn_proto::Plan>,
    pub(crate) running: bool,
    pub(crate) mode: Mode,
    pub(crate) assistant_text: String,
    pub(crate) agent_state: AgentState,
    pub(crate) scroll: u16,
    pub(crate) auto_scroll: bool,
    pub(crate) log_max_scroll: u16,
    pub(crate) plan_scroll: u16,
    pub(crate) quit: bool,
    pub(crate) tick: u64,
    pub(crate) live_tool: Option<String>,
    pub(crate) turn_tool_count: usize,
    pub(crate) pending_question: Option<tokio::sync::oneshot::Sender<String>>,
    pub(crate) pending_question_text: Option<String>,
    pub(crate) pending_permission: Option<String>,
    pub(crate) session_messages: Vec<ChatMessage>,
    pub(crate) task_handle: Option<tokio::task::JoinHandle<anyhow::Result<Vec<ChatMessage>>>>,
    pub(crate) event_rx: Option<mpsc::Receiver<AgentEvent>>,
    pub(crate) steer_tx: Option<mpsc::UnboundedSender<String>>,
    pub(crate) pending_late_steer: Option<String>,
    pub(crate) selection: Option<Selection>,
    pub(crate) last_click: Option<(u64, DisplayPos)>,
    pub(crate) copy_status: Option<(u64, String)>,
    pub(crate) theme: Theme,
    pub(crate) follow_omarchy: bool,
    pub(crate) omarchy_mtime: Option<std::time::SystemTime>,
    pub(crate) completion_dismissed_at: Option<usize>,
    pub(crate) quit_armed: Option<std::time::Instant>,
    pub(crate) prompt_history: Vec<String>,
    pub(crate) hist_idx: usize,
    pub(crate) last_turn: Option<(Vec<ChatMessage>, String, bool)>,
    pub(crate) title_handle: Option<tokio::task::JoinHandle<Option<String>>>,
    pub(crate) mcp: Option<McpHandle>,
}

/// Build the two startup/header lines (version/model/provider and workspace/context/compact).
pub(crate) fn header_lines(
    app_name: &str,
    settings: &Settings,
    compact_at: usize,
) -> (String, String) {
    (
        format!(
            "{app_name} v{} · {} · {}",
            env!("CARGO_PKG_VERSION"),
            settings.model,
            settings.provider.name
        ),
        format!(
            "{} · context {} · compact ~{}",
            workspace_label(settings),
            fmt_tokens(settings.context_window as u64),
            fmt_tokens(compact_at as u64),
        ),
    )
}

impl TuiState {
    pub(crate) fn new(settings: &Settings, app_name: &str, compact_at: usize) -> Self {
        let (theme, follow_omarchy, omarchy_mtime) = initial_theme(&settings.theme);
        let (h0, h1) = header_lines(app_name, settings, compact_at);
        let cached_task_hint = task_hint(settings);
        Self {
            blocks: vec![
                BlockKind::System(SystemBlock::new(h0)),
                BlockKind::System(SystemBlock::new(h1)),
                BlockKind::System(SystemBlock::new(String::new())),
                BlockKind::System(SystemBlock::new(if settings.mode == Mode::Chat {
                    "chat is read-only · shift+tab to switch to agent mode · /help for commands"
                        .to_string()
                } else {
                    "describe a task to get started · /help · esc interrupts · y/n answers permission prompts".to_string()
                })),
            ],
            header_present: true,
            log_dirty: true,
            cached_log_lines: Vec::new(),
            log_row_prefix: vec![0],
            log_total_rows: 0,
            log_width: 0,
            log_gen: 0,
            last_rows_gen: 0,
            last_assistant_lines: 0,
            stream_patch: false,
            cached_est_tokens: 0,
            cached_task_hint,
            expand_tool_previews: false,
            messages_dirty: false,
            input_dirty: false,
            input: String::new(),
            cursor: 0,
            completion: None,
            model_picker: None,
            status: "ready".to_string(),
            iterations_max: settings.max_iterations,
            plan_pending: false,
            plan_preview: Vec::new(),
            active_plan: None,
            running: false,
            mode: settings.mode,
            assistant_text: String::new(),
            agent_state: AgentState::Idle,
            scroll: 0,
            auto_scroll: true,
            log_max_scroll: 0,
            plan_scroll: 0,
            quit: false,
            tick: 0,
            live_tool: None,
            turn_tool_count: 0,
            pending_question: None,
            pending_question_text: None,
            pending_permission: None,
            session_messages: Vec::new(),
            task_handle: None,
            event_rx: None,
            steer_tx: None,
            pending_late_steer: None,
            selection: None,
            last_click: None,
            copy_status: None,
            theme,
            follow_omarchy,
            omarchy_mtime,
            completion_dismissed_at: None,
            quit_armed: None,
            prompt_history: Vec::new(),
            hist_idx: 0,
            last_turn: None,
            title_handle: None,
            mcp: None,
        }
    }

    pub(crate) fn cycle_mode(&mut self) -> Mode {
        self.mode = self.mode.next();
        if !self.mode.plans_first() {
            self.plan_pending = false;
            self.plan_preview.clear();
            if matches!(
                self.agent_state,
                AgentState::AwaitingApproval | AgentState::Planning
            ) {
                self.agent_state = AgentState::Idle;
                self.status = "ready".into();
            }
        }
        self.mode
    }

    pub(crate) fn push_user(&mut self, text: impl Into<String>) {
        self.blocks
            .push(BlockKind::User(UserBlock::new(text.into())));
        self.log_dirty = true;
    }

    pub(crate) fn push_assistant(&mut self, text: impl Into<String>) {
        self.blocks
            .push(BlockKind::Assistant(AssistantBlock::new(text.into())));
        self.log_dirty = true;
    }

    pub(crate) fn push_tool(&mut self, text: impl Into<String>) {
        self.blocks
            .push(BlockKind::Tool(ToolBlock::new(text.into())));
        self.log_dirty = true;
    }

    pub(crate) fn push_system(&mut self, text: impl Into<String>) {
        self.blocks
            .push(BlockKind::System(SystemBlock::new(text.into())));
        self.log_dirty = true;
    }

    pub(crate) fn push_error(&mut self, text: impl Into<String>) {
        self.blocks
            .push(BlockKind::Error(ErrorBlock::new(text.into())));
        self.log_dirty = true;
    }

    pub(crate) fn push_permission_prompt(&mut self, command: &str) {
        self.blocks.push(BlockKind::Permission(PermissionBlock::new(
            command.to_string(),
        )));
        self.log_dirty = true;
    }

    pub(crate) fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.completion = None;
        self.input_dirty = true;
    }

    pub(crate) fn input_prompt(&self) -> &'static str {
        if self.pending_permission.is_some() {
            "▸ y/n "
        } else if self.pending_question_text.is_some() {
            "▸ "
        } else if self.plan_pending {
            "? "
        } else {
            "❯ "
        }
    }

    pub(crate) fn prompt_blocks_picker(&self) -> bool {
        self.pending_permission.is_some() || self.pending_question.is_some() || self.plan_pending
    }

    pub(crate) fn open_model_picker(
        &mut self,
        cfg: &huginn_config::ConfigFile,
        provider: &str,
        model: &str,
    ) -> bool {
        if self.prompt_blocks_picker() {
            return false;
        }
        self.model_picker = Some(picker::catalog(cfg, provider, model));
        self.completion = None;
        self.input_dirty = true;
        true
    }

    pub(crate) fn close_model_picker(&mut self) {
        if self.model_picker.take().is_some() {
            self.input_dirty = true;
        }
    }

    pub(crate) fn recompute_completion(&mut self, arg_candidates: &dyn Fn(&str) -> Vec<String>) {
        if self.model_picker.is_some() {
            self.completion = None;
            return;
        }
        let len = self.input.chars().count();
        let dismissed = matches!(self.completion_dismissed_at, Some(at) if len >= at);
        if dismissed {
            self.completion = None;
        } else {
            self.completion_dismissed_at = None;
            self.completion = candidates_for(&self.input, arg_candidates);
        }
    }

    pub(crate) fn refresh_log_rows(&mut self, width: usize) {
        let w = width.max(1);
        if self.log_gen == self.last_rows_gen
            && self.log_width == w
            && self.log_row_prefix.len() == self.cached_log_lines.len() + 1
        {
            return;
        }
        self.last_rows_gen = self.log_gen;
        self.log_width = w;
        self.log_row_prefix = row_prefix_sums(&self.cached_log_lines, w);
        self.log_total_rows = self.log_row_prefix.last().copied().unwrap_or(0);
    }

    pub(crate) fn refresh_task_hint(&mut self, settings: &Settings) {
        self.cached_task_hint = task_hint(settings);
    }

    /// Shared teardown at the end of a turn (`AgentEvent::Done` and `AgentEvent::Error`).
    pub(crate) fn finish_turn_teardown(&mut self) {
        self.assistant_text.clear();
        if self.turn_tool_count > 0 {
            self.push_tool(format!(
                "⇢ {} tool call{} this turn",
                self.turn_tool_count,
                if self.turn_tool_count == 1 { "" } else { "s" }
            ));
        }
        self.turn_tool_count = 0;
        self.live_tool = None;
        self.log_dirty = true;
    }

    /// Total number of rendered lines inside the plan panel.
    pub(crate) fn plan_total_lines(&self) -> usize {
        self.plan_preview.len()
            + usize::from(self.plan_pending || self.agent_state == AgentState::AwaitingApproval)
    }
}

/// Whether the plan panel should be visible.
pub(crate) fn show_plan(state: &TuiState) -> bool {
    !state.plan_preview.is_empty() && (state.plan_pending || state.running)
}

/// Height of the plan panel (including borders), or 0 when hidden.
pub(crate) fn plan_panel_height(state: &TuiState) -> u16 {
    if show_plan(state) {
        (state.plan_preview.len().saturating_add(2) as u16).clamp(3, 10)
    } else {
        0
    }
}

/// Count completed vs total plan steps for the status-strip progress readout.
pub(crate) fn plan_step_progress(plan: &huginn_proto::Plan) -> (usize, usize) {
    let total = plan.steps.len();
    let done = plan
        .steps
        .iter()
        .filter(|s| {
            matches!(
                s.status,
                huginn_proto::PlanStepStatus::Completed | huginn_proto::PlanStepStatus::Skipped
            )
        })
        .count();
    (done, total)
}

/// One-line goal / open-task hint for the status strip.
pub(crate) fn task_hint(settings: &Settings) -> String {
    let Some(dir) = settings.session_state_dir.as_deref() else {
        return String::new();
    };
    let todos = huginn_persist::state::load_todos_from_dir(dir);
    let goal = huginn_persist::state::load_goal_from_dir(dir);
    task_hint_line(goal.as_ref(), &todos)
}

/// Status-strip task line from an already-loaded goal and todo list.
pub(crate) fn task_hint_line(
    goal: Option<&huginn_proto::Goal>,
    todos: &[huginn_proto::TodoItem],
) -> String {
    let goal =
        goal.filter(|g| !g.description.trim().is_empty() && WorkStatus::parse(&g.status).is_open());
    let tracked: Vec<_> = todos
        .iter()
        .filter(|t| !matches!(WorkStatus::parse(&t.status), WorkStatus::Cancelled))
        .collect();
    let open: Vec<_> = tracked
        .iter()
        .filter(|t| WorkStatus::parse(&t.status).is_open())
        .collect();
    if open.is_empty() && goal.is_none() {
        return String::new();
    }
    let mut parts = Vec::new();
    if let Some(g) = goal {
        let desc = g.description.trim().replace('\n', " ");
        let desc: String = desc.chars().take(48).collect();
        parts.push(format!("goal {desc}"));
    }
    if !open.is_empty() {
        let done = tracked
            .iter()
            .filter(|t| WorkStatus::parse(&t.status).is_completed())
            .count();
        let current = open
            .iter()
            .find(|t| matches!(WorkStatus::parse(&t.status), WorkStatus::InProgress))
            .or_else(|| open.first())
            .map(|t| {
                let c = t.content.trim().replace('\n', " ");
                c.chars().take(36).collect::<String>()
            })
            .unwrap_or_default();
        parts.push(format!("tasks {done}/{} · {current}", tracked.len()));
    }
    parts.join("  ·  ")
}

/// Compact `key=value` formatting of a tool-call arg object.
pub(crate) fn format_tool_args(args: &serde_json::Value) -> String {
    const ARG_VALUE_MAX: usize = 40;
    let Some(obj) = args.as_object() else {
        let s = args.to_string();
        return s.chars().take(ARG_VALUE_MAX).collect();
    };
    if obj.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut remaining = 60usize;
    for (k, v) in obj {
        let val = match v {
            serde_json::Value::String(s) => {
                let t: String = s.chars().take(ARG_VALUE_MAX).collect();
                if s.chars().count() > ARG_VALUE_MAX {
                    format!("{t}…")
                } else {
                    t
                }
            }
            serde_json::Value::Bool(b) => b.to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Array(_) => "[..]".to_string(),
            serde_json::Value::Object(_) => "{..}".to_string(),
            serde_json::Value::Null => "null".to_string(),
        };
        if val.is_empty() {
            continue;
        }
        let piece = format!("{k}={val}");
        if remaining == 0 {
            parts.push("…".to_string());
            break;
        }
        let used = piece.chars().count();
        if used >= remaining && !parts.is_empty() {
            parts.push("…".to_string());
            break;
        }
        remaining = remaining.saturating_sub(used);
        parts.push(piece);
    }
    if parts.is_empty() {
        String::new()
    } else {
        parts.join(" ")
    }
}

/// Deactivate the tool block matching `name` (the most recent active one).
pub(crate) fn deactivate_tool(blocks: &mut [BlockKind], name: &str, preview: &str, tick: u64) {
    for b in blocks.iter_mut().rev() {
        if let BlockKind::Tool(tb) = b {
            if tb.active && (tb.name == name || tb.name.is_empty()) {
                tb.active = false;
                tb.end_tick = Some(tick);
                tb.set_preview(preview);
                return;
            }
        }
    }
    if let Some(BlockKind::Tool(tb)) = blocks.last_mut() {
        tb.active = false;
        tb.end_tick = Some(tick);
        tb.set_preview(preview);
    }
}

/// Header/status label for the session's operating surface.
pub(crate) fn workspace_label(settings: &Settings) -> String {
    if settings.scope.is_system() {
        "scope system · full machine access (sandbox root /)".to_string()
    } else {
        format!("workspace {}", settings.workspace.display())
    }
}

/// Abort any in-flight agent task and reset the UI + session to a fresh state.
pub(crate) fn reset_session(
    state: &mut TuiState,
    session: &mut Session,
    store: &SessionStore,
    settings: &mut Settings,
    app_name: &str,
    compact_at: usize,
) -> Result<()> {
    abort_current_turn(state);
    let _ = store.save_all_messages(session, &state.session_messages);
    let _ = store.update_summary(session, None);
    *session = store.create_with_provider(&settings.provider.name, &settings.model)?;
    settings.session_state_dir = Some(store.state_dir(&session.summary.id));
    state.session_messages.clear();
    state.blocks.clear();
    state.pending_question = None;
    state.pending_question_text = None;
    state.pending_permission = None;
    let (h0, h1) = header_lines(app_name, settings, compact_at);
    state.push_system(h0);
    state.push_system(h1);
    state.push_system(String::new());
    state.push_system("describe a task to get started · /help for commands".to_string());
    state.header_present = true;
    state.log_dirty = true;
    state.plan_preview.clear();
    state.plan_pending = false;
    state.active_plan = None;
    state.running = false;
    state.agent_state = AgentState::Idle;
    state.status = "ready".into();
    state.assistant_text.clear();
    state.clear_input();
    state.completion_dismissed_at = None;
    state.selection = None;
    state.live_tool = None;
    state.turn_tool_count = 0;
    state.last_turn = None;
    state.pending_late_steer = None;
    state.scroll = 0;
    state.auto_scroll = true;
    state.refresh_task_hint(settings);
    Ok(())
}

pub(crate) fn start_task(
    state: &mut TuiState,
    text: &str,
    settings: &Settings,
    store: &SessionStore,
    session: &Session,
) -> Result<()> {
    state.running = true;
    state.status = "running…".into();
    state.push_user(text.to_string());
    state.log_dirty = true;

    state.mode = settings.mode;
    let mut prompt = text.to_string();
    if settings.mode.plans_first() {
        prompt.push_str(
            "\n\nFirst propose a concise step-by-step plan. You may use read-only tools (list_dir, read_file, grep, search_code, git_status, git_diff, git_log) to inspect the workspace, but you CANNOT edit files or run shell until the plan is approved. Just list the numbered steps.",
        );
        state.agent_state = AgentState::Planning;
    }
    state.assistant_text.clear();

    let user_msg = ChatMessage::plain("user", Some(text.to_string()));
    let title_only = is_title_prompt(text);
    let preload = state.session_messages.clone();
    if !title_only {
        let _ = store.append_message(session, &user_msg);
        state.session_messages.push(user_msg);
        state.messages_dirty = true;
    }
    if !title_only && session.summary.title.is_empty() && state.title_handle.is_none() {
        let settings_for_title = settings.clone();
        let prompt_for_title = text.to_string();
        state.title_handle = Some(tokio::spawn(async move {
            generate_session_title(&settings_for_title, &prompt_for_title).await
        }));
    }

    let read_only = settings.mode.read_only();
    state.last_turn = Some((preload.clone(), prompt.clone(), read_only));
    begin_agent_turn(state, settings.clone(), preload, prompt, move |agent| {
        if read_only {
            agent.plan_only()
        } else {
            agent
        }
    });
    Ok(())
}

/// Classify a plan-approval reply.
pub(crate) fn plan_reply(text: &str) -> Option<Approval> {
    if text.trim().is_empty() {
        None
    } else {
        Some(plan::classify_approval(text))
    }
}

/// Leave plan approval without starting a turn.
pub(crate) fn dismiss_pending_plan(state: &mut TuiState) {
    state.plan_pending = false;
    state.plan_preview.clear();
    state.active_plan = None;
    state.agent_state = AgentState::Idle;
    state.status = "ready".into();
    state.input_dirty = true;
}

pub(crate) fn handle_plan_response(
    state: &mut TuiState,
    text: &str,
    settings: &Settings,
    store: &SessionStore,
    session: &Session,
) -> Result<()> {
    let Some(decision) = plan_reply(text) else {
        return Ok(());
    };
    let (prompt, approved_plan) = match decision {
        Approval::No => {
            dismiss_pending_plan(state);
            state.push_user(text.to_string());
            state.push_system("plan dismissed");
            state.log_dirty = true;
            return Ok(());
        }
        Approval::Yes => {
            state.agent_state = AgentState::Executing;
            state.status = "executing plan…".into();
            (plan::EXECUTE_PROMPT.to_string(), state.active_plan.take())
        }
        Approval::Revise(feedback) => {
            state.agent_state = AgentState::Planning;
            state.status = "revising plan…".into();
            (
                format!("Revise the plan based on this feedback:\n{feedback}"),
                None,
            )
        }
    };

    state.plan_pending = false;
    state.running = true;
    state.push_user(text.to_string());
    state.log_dirty = true;

    let user_msg = ChatMessage::plain("user", Some(prompt.clone()));
    let _ = store.append_message(session, &user_msg);
    let preload = state.session_messages.clone();
    state.session_messages.push(user_msg);
    state.messages_dirty = true;

    state.assistant_text.clear();
    begin_agent_turn(state, settings.clone(), preload, prompt, move |agent| {
        if let Some(plan) = approved_plan {
            agent.with_plan(plan)
        } else {
            agent.plan_only()
        }
    });
    Ok(())
}

/// Abort the in-flight turn and drop its event receiver.
pub(crate) fn abort_current_turn(state: &mut TuiState) {
    if let Some(handle) = state.task_handle.take() {
        handle.abort();
    }
    state.event_rx = None;
    state.steer_tx = None;
    if let Some(handle) = state.title_handle.take() {
        handle.abort();
    }
}

/// Classify a typed answer at a permission gate.
pub(crate) fn permission_allowed_answer(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || t.eq_ignore_ascii_case("y") || t.eq_ignore_ascii_case("yes")
}

/// Interrupt the running turn, persist the partial session, and reset turn state.
pub(crate) fn interrupt_running_turn(
    state: &mut TuiState,
    store: &SessionStore,
    session: &mut Session,
) {
    if state.task_handle.is_some() {
        abort_current_turn(state);
        let _ = store.save_all_messages(session, &state.session_messages);
        let _ = store.update_summary(session, None);
    }
    state.pending_question = None;
    state.pending_question_text = None;
    state.pending_permission = None;
    state.running = false;
    state.agent_state = AgentState::Idle;
    state.status = "ready".into();
    state.assistant_text.clear();
    state.live_tool = None;
    state.turn_tool_count = 0;
    state.input_dirty = true;
}

/// Bind a fresh channel to this turn and spawn the agent off the TUI thread.
pub(crate) fn begin_agent_turn(
    state: &mut TuiState,
    settings: Settings,
    messages: Vec<ChatMessage>,
    prompt: String,
    configure: impl FnOnce(Agent) -> Agent + Send + 'static,
) {
    let (tx, rx) = mpsc::channel::<AgentEvent>(128);
    let (steer_tx, steer_rx) = mpsc::unbounded_channel::<String>();
    state.event_rx = Some(rx);
    state.steer_tx = Some(steer_tx);
    let mcp = state.mcp.clone();
    state.task_handle = Some(spawn_agent_turn(
        settings, messages, prompt, tx, steer_rx, mcp, configure,
    ));
}

fn spawn_agent_turn(
    settings: Settings,
    messages: Vec<ChatMessage>,
    prompt: String,
    tx: mpsc::Sender<AgentEvent>,
    steer_rx: mpsc::UnboundedReceiver<String>,
    mcp: Option<McpHandle>,
    configure: impl FnOnce(Agent) -> Agent + Send + 'static,
) -> tokio::task::JoinHandle<anyhow::Result<Vec<ChatMessage>>> {
    tokio::spawn(async move {
        let constructed =
            tokio::task::spawn_blocking(move || Agent::with_messages(settings, messages))
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("agent construction cancelled: {e}")));
        let mut agent = match constructed {
            Ok(agent) => configure(agent.with_steer_channel(steer_rx)),
            Err(e) => {
                let _ = tx
                    .send(AgentEvent::Error(format!("failed to start agent: {e}")))
                    .await;
                return Err(e);
            }
        };
        if let Some(mcp) = mcp {
            agent = agent.with_mcp(mcp);
        }
        agent.run(&prompt, tx).await?;
        Ok(agent.messages)
    })
}

/// Resolve the startup theme. `omarchy` / `default` tracks the desktop palette.
pub(crate) fn initial_theme(name: &str) -> (Theme, bool, Option<std::time::SystemTime>) {
    if name.eq_ignore_ascii_case("omarchy") || name.eq_ignore_ascii_case("default") {
        if let Some((theme, mtime)) = Theme::read_omarchy_theme() {
            return (theme, true, Some(mtime));
        }
        return (Theme::default_theme(), true, None);
    }
    (
        Theme::by_name(name).unwrap_or_else(Theme::default_theme),
        false,
        None,
    )
}

/// The canonical name of a theme, for display in `/theme` output.
pub(crate) fn theme_name(theme: Theme) -> &'static str {
    Theme::all()
        .iter()
        .find(|(_, t)| *t == theme)
        .map(|(n, _)| *n)
        .unwrap_or("?")
}
