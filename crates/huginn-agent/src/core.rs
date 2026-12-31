//! The [`Agent`] struct, its constructors, and the `run()` orchestration loop.
//!
//! The heavy lifting is split across sibling modules:
//! - [`super::prompts`] — system prompt templates, pinned setup, and volatile turn state.
//! - [`super::http`] — HTTP retry, 400-fallback, compat caches, and wire serialization.
//! - [`super::stream`] — streaming/non-streaming response processing.
//! - [`super::tools_exec`] — tool dispatch and result bookkeeping.
//! - [`super::loop_control`] — stall/verify recovery, reminders, max-iter wrap-up.
//! - [`super::parallel`] — parallel sub-agents.

use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use tokio::sync::mpsc;

use crate::context::{compact_if_needed_llm, history_tokens};
use huginn_config::{Mode, Settings};
use huginn_proto::{AgentEvent, ChatMessage, FunctionCall, Plan, ToolCall};
use huginn_tokenizer::{append_usage_jsonl, count_tokens, UsageCalibration, MSG_OVERHEAD};
use huginn_tools::mcp::McpHandle;
use huginn_tools::{tool_definitions, Sandbox};

use super::http::{
    completion_body, load_reasoning_replay, load_usage_supported, shared_http_client,
    strip_reasoning_fields,
};
use super::loop_control::{compute_reminders, summarize_request, verify_plateau_should_stop};
use super::prompts::{
    build_pinned_messages, load_goal_dir, load_todos_dir, log_prompt_sections,
    volatile_state_reminder, working_tree_note,
};
use super::stream::ParsedCompletion;
#[cfg(test)]
use super::stream::{process_non_stream_json, process_stream_text};

const STREAM_INTERRUPTED_HINT: &str = "\n\n[stream interrupted — retry or use --no-stream]";

enum IterationOutcome {
    Continue,
    Finished,
}

static TOOL_DEFS: OnceLock<serde_json::Value> = OnceLock::new();

/// Test-only completion source: a closure that returns the raw completion
/// body (SSE text, or JSON when `no_stream`) for a given outgoing request
/// body. Used to drive the agent loop offline without HTTP.
#[cfg(test)]
pub(crate) type CompletionSource = Box<dyn FnMut(&Value) -> String + Send + Sync + 'static>;

fn cached_tool_definitions() -> &'static serde_json::Value {
    TOOL_DEFS.get_or_init(tool_definitions)
}

/// Clamp `max_tokens` so `prompt_tokens + max_tokens + margin <= context_window`.
///
/// Pure helper (no I/O) so the clamp math is unit-testable offline. A floor of
/// 256 tokens is always reserved so the model can still produce a reply even
/// when the context is nearly full.
pub(crate) fn clamp_max_tokens(
    max_tokens: u32,
    prompt_tokens: usize,
    context_window: usize,
    margin: usize,
) -> u32 {
    let remaining = context_window
        .saturating_sub(prompt_tokens)
        .saturating_sub(margin);
    max_tokens.min(remaining.max(256) as u32)
}

/// Stateful streaming coding agent.
///
/// Owns the conversation history, a workspace [`Sandbox`], and an HTTP client.
/// Construct via [`Agent::new`]; drive via [`Agent::run`].
pub struct Agent {
    /// Active runtime settings (model, provider, workspace, limits, mode).
    pub settings: Settings,
    /// Workspace-confined tool sandbox.
    pub sandbox: Sandbox,
    /// Persisted conversation history (`messages[0]` is always the system prompt).
    pub messages: Vec<ChatMessage>,
    /// Cache of tool results keyed by `name:args` to avoid redundant calls.
    pub(crate) tool_cache: HashMap<String, String>,
    /// When true, the request advertises only read-only tools so the model
    /// can gather context but physically cannot write files or run shell.
    pub(crate) plan_only: bool,
    pub(crate) client: reqwest::Client,
    /// Holds lint feedback to surface as a reminder on the *next* request.
    pub(crate) pending_lint: Option<String>,
    /// Holds a verify-required reminder to surface on the *next* request.
    pub(crate) pending_verify: Option<String>,
    /// Set when the model dispatched `run_tests` this turn (verification done).
    pub(crate) verified: bool,
    /// Number of times the enforced-verify gate has re-run this turn (capped at 3).
    pub(crate) verify_attempts: u32,
    /// Set to true when a file-editing tool runs, signalling that the repo map
    /// in the setup message may be stale.
    pub(crate) repo_map_stale: bool,
    /// Whether the turn-level auto-lint pass already ran (`Some(ran)`) or is
    /// still available (`None`).
    pub(crate) lint_ran: Option<bool>,
    /// Tracks consecutive identical failing tool calls to detect degenerate loops.
    pub(crate) consecutive_failure_key: Option<(String, String)>,
    pub(crate) consecutive_failure_count: usize,
    /// Holds a repeated-failure reminder to surface on the *next* request.
    pub(crate) pending_repeated_failure: Option<String>,
    /// Number of consecutive blank model turns handled this run.
    pub(crate) blank_attempts: u32,
    /// Holds a blank-response reminder to surface on the *next* request.
    pub(crate) pending_blank: Option<String>,
    /// Mid-turn directions queued while this turn was running (TUI steering).
    pub(crate) pending_steer: Vec<String>,
    /// Inbound steering channel (TUI-only).
    pub(crate) steer_rx: Option<tokio::sync::mpsc::UnboundedReceiver<String>>,
    /// Optional plan being executed.
    pub(crate) plan: Option<Plan>,
    /// Index into `plan.steps` of the step currently being executed.
    pub(crate) current_step: usize,
    /// Consecutive compactions that failed to shrink the history.
    pub(crate) compact_thrash_count: u32,
    /// Running correction of the token estimator against real provider usage.
    pub(crate) calibration: UsageCalibration,
    /// Git status for the current user turn, appended after history.
    pub(crate) turn_context: Option<String>,
    /// Whether to replay `reasoning_content` on later requests.
    pub(crate) reasoning_replay: bool,
    /// Whether the provider tolerates `stream_options.include_usage`.
    pub(crate) usage_supported: bool,
    /// Test-only completion source.
    #[cfg(test)]
    pub(crate) completion_source: Option<CompletionSource>,
    /// Optional MCP tools attached for this turn (session-scoped handle).
    pub(crate) mcp: Option<McpHandle>,
    /// Directory holding this session's goal/todo state.
    pub(crate) state_dir: Option<PathBuf>,
}

impl Agent {
    /// Create a new agent, seeding the system message (index 0) and stable
    /// setup message (index 1). The workspace must exist.
    pub fn new(settings: Settings) -> Result<Self> {
        settings.ensure_workspace()?;
        let sandbox = Sandbox::with_scope(settings.workspace.clone(), settings.scope);
        let sandbox = Sandbox {
            extra_rw: settings.sandbox_extra_rw.clone(),
            sparse_lines: settings.efficiency.sparse_line_numbers,
            ..sandbox
        };
        let (system, setup) = build_pinned_messages(&settings);
        let mut messages = vec![system];
        if let Some(setup) = setup {
            messages.push(setup);
        }
        let usage_supported = load_usage_supported(settings.base_url());
        let reasoning_replay = load_reasoning_replay(settings.base_url());
        let state_dir = settings.session_state_dir.clone();
        Ok(Self {
            settings,
            sandbox,
            messages,
            tool_cache: HashMap::new(),
            plan_only: false,
            pending_lint: None,
            pending_verify: None,
            verified: false,
            verify_attempts: 0,
            repo_map_stale: false,
            lint_ran: None,
            consecutive_failure_key: None,
            consecutive_failure_count: 0,
            pending_repeated_failure: None,
            blank_attempts: 0,
            pending_blank: None,
            pending_steer: Vec::new(),
            steer_rx: None,
            plan: None,
            current_step: 0,
            compact_thrash_count: 0,
            calibration: UsageCalibration::default(),
            turn_context: None,
            reasoning_replay,
            usage_supported,
            #[cfg(test)]
            completion_source: None,
            mcp: None,
            state_dir,
            client: shared_http_client()?,
        })
    }

    /// Attach MCP tools discovered for this session.
    pub fn with_mcp(mut self, mcp: McpHandle) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// Restrict this agent to the read-only toolset for a plan-proposal turn.
    pub fn plan_only(mut self) -> Self {
        self.plan_only = true;
        self
    }

    /// Attach the inbound steering channel (TUI-only).
    pub fn with_steer_channel(mut self, rx: tokio::sync::mpsc::UnboundedReceiver<String>) -> Self {
        self.steer_rx = Some(rx);
        self
    }

    /// Queue a mid-turn direction from the user (steering).
    pub fn steer(&mut self, message: impl Into<String>) {
        self.pending_steer.push(message.into());
    }

    fn drain_steer_channel(&mut self) {
        let Some(rx) = self.steer_rx.as_mut() else {
            return;
        };
        while let Ok(text) = rx.try_recv() {
            self.pending_steer.push(text);
        }
    }

    fn take_pending_steer(&mut self) -> Vec<ChatMessage> {
        self.pending_steer
            .drain(..)
            .map(|text| ChatMessage::plain("user", Some(format!("[steer] {text}"))))
            .collect()
    }

    /// Attach a plan to this agent so step statuses are updated during
    /// execution and emitted as [`AgentEvent::PlanProgress`] events.
    pub fn with_plan(mut self, plan: Plan) -> Self {
        self.plan = Some(plan);
        self.settings.mode = Mode::Agent;
        self.install_pinned_prompt();
        self
    }

    /// Create an agent with preloaded messages (for session resume).
    pub fn with_messages(settings: Settings, preload: Vec<ChatMessage>) -> Result<Self> {
        let mut agent = Agent::new(settings)?;
        for msg in preload {
            if msg.role == "system" || crate::context::is_setup_message(&msg) {
                continue;
            }
            agent.messages.push(msg);
        }
        Ok(agent)
    }

    /// Replace the system message and the setup message when their text changed.
    ///
    /// Identical text is left in place so the cached prefix stays byte-identical.
    pub(crate) fn install_pinned_prompt(&mut self) {
        let (system, setup) = build_pinned_messages(&self.settings);
        let system_same =
            self.messages.first().and_then(|m| m.content.as_ref()) == system.content.as_ref();
        if !system_same {
            self.replace_system_message(system);
        }
        match (
            &setup,
            self.messages.get(1).map(crate::context::is_setup_message),
        ) {
            (Some(new_setup), Some(true)) => {
                if self.messages[1].content != new_setup.content {
                    self.messages[1] = new_setup.clone();
                }
            }
            (Some(new_setup), _) => {
                let insert_at =
                    usize::from(self.messages.first().is_some_and(|m| m.role == "system"));
                self.messages.insert(insert_at, new_setup.clone());
            }
            (None, Some(true)) => {
                self.messages.remove(1);
            }
            (None, _) => {}
        }
    }

    pub(crate) fn replace_system_message(&mut self, msg: ChatMessage) {
        if let Some(first) = self.messages.first_mut() {
            *first = msg;
        } else {
            self.messages.push(msg);
        }
    }

    /// Test-only: install a scripted completion source so `run()` drives the
    /// loop offline without HTTP.
    #[cfg(test)]
    pub(crate) fn with_completion_source(mut self, source: CompletionSource) -> Self {
        self.completion_source = Some(source);
        self
    }

    /// Test-only: return the current trailing `<system-reminder>` for volatile
    /// session state (constraint, goal, todos), if any.
    #[cfg(test)]
    pub(crate) fn volatile_state_reminder(&self) -> Option<String> {
        volatile_state_reminder(&self.settings)
    }

    /// The tool definitions to advertise in the next request.
    pub(crate) fn tools_value(&self) -> serde_json::Value {
        let tools = if self.settings.efficiency.tool_offload {
            huginn_tools::offloaded_tool_definitions(self.plan_only, self.settings.mode)
        } else if self.plan_only {
            match self.settings.mode {
                Mode::Chat => huginn_tools::chat_tool_definitions(),
                _ => huginn_tools::plan_tool_definitions(),
            }
        } else {
            cached_tool_definitions().clone()
        };
        let tools = if self.settings.allow_delegate {
            tools
        } else {
            let Some(arr) = tools.as_array() else {
                return tools;
            };
            let filtered: Vec<serde_json::Value> = arr
                .iter()
                .filter(|tool| {
                    !matches!(
                        tool.get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|n| n.as_str()),
                        Some("delegate_task" | "goal_set" | "todo_write")
                    )
                })
                .cloned()
                .collect();
            serde_json::Value::Array(filtered)
        };
        match &self.mcp {
            Some(mcp) => huginn_tools::mcp::merge_tool_defs(tools, mcp, self.plan_only),
            None => tools,
        }
    }

    /// Run one full agent turn (may include multiple tool rounds). Yields events.
    pub async fn run(&mut self, user_text: &str, tx: mpsc::Sender<AgentEvent>) -> Result<()> {
        if super::title::is_title_prompt(user_text) {
            return self.run_title_prompt(user_text, &tx).await;
        }

        self.messages
            .push(ChatMessage::plain("user", Some(user_text.to_string())));

        if let Some(dir) = self.settings.session_state_dir.clone() {
            if let Err(e) = huginn_persist::state::pin_user_constraint_once(&dir, user_text) {
                tracing::warn!("failed to pin user constraint: {e}");
            }
        }

        self.verified = false;
        self.verify_attempts = 0;
        self.blank_attempts = 0;
        self.lint_ran = None;
        let mut edited_any = false;

        if self.repo_map_stale {
            huginn_tools::repomap::invalidate(&self.settings.workspace);
            self.repo_map_stale = false;
            self.install_pinned_prompt();
        }
        self.turn_context = working_tree_note(&self.settings);

        let result = self.run_loop(user_text, tx, &mut edited_any).await;

        self.drain_steer_channel();
        for msg in self.take_pending_steer() {
            self.messages.push(msg);
        }

        result
    }

    async fn run_loop(
        &mut self,
        _user_text: &str,
        tx: mpsc::Sender<AgentEvent>,
        edited_any: &mut bool,
    ) -> Result<()> {
        for iter in 0..self.settings.max_iterations {
            match self.run_single_iteration(&tx, iter, edited_any).await? {
                IterationOutcome::Continue => continue,
                IterationOutcome::Finished => return Ok(()),
            }
        }

        self.finish_with_summary(&tx).await?;
        Ok(())
    }

    async fn run_title_prompt(
        &mut self,
        user_text: &str,
        tx: &mpsc::Sender<AgentEvent>,
    ) -> Result<()> {
        let mut body = super::title::title_request_body(
            &self.settings.model,
            user_text,
            !self.settings.no_stream,
            self.settings.auxiliary_effort(),
        );
        if !self.settings.no_stream && self.usage_supported {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(effort) = self.settings.auxiliary_effort() {
            body["reasoning_effort"] = json!(effort);
        }
        let url = format!(
            "{}/chat/completions",
            self.settings.base_url().trim_end_matches('/')
        );

        let parsed: ParsedCompletion = {
            #[cfg(test)]
            {
                if let Some(source) = self.completion_source.as_mut() {
                    let raw = source(&body);
                    if self.settings.no_stream {
                        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                        super::stream::process_non_stream_json(&v, tx).await
                    } else {
                        super::stream::process_stream_text(&raw, tx).await
                    }
                } else {
                    match self.send_with_retry(&url, &mut body, tx).await {
                        Ok(resp) => {
                            if self.settings.no_stream {
                                self.process_non_stream(resp, tx).await
                            } else {
                                self.process_stream(resp, tx).await
                            }
                        }
                        Err(_) => ParsedCompletion::default(),
                    }
                }
            }
            #[cfg(not(test))]
            {
                match self.send_with_retry(&url, &mut body, tx).await {
                    Ok(resp) => {
                        if self.settings.no_stream {
                            self.process_non_stream(resp, tx).await
                        } else {
                            self.process_stream(resp, tx).await
                        }
                    }
                    Err(_) => ParsedCompletion::default(),
                }
            }
        };

        let mut title = super::title::sanitize_title(&parsed.content);
        if title.is_empty() {
            title = super::title::fallback_title(user_text);
            let _ = tx.send(AgentEvent::TextDelta(title.clone())).await;
        }
        let _ = tx.send(AgentEvent::SessionTitle(title)).await;
        let _ = tx.send(AgentEvent::Done).await;
        Ok(())
    }

    async fn run_single_iteration(
        &mut self,
        tx: &mpsc::Sender<AgentEvent>,
        iter: usize,
        edited_any: &mut bool,
    ) -> Result<IterationOutcome> {
        let _ = tx.send(AgentEvent::Iteration(iter + 1)).await;
        let t_iter = std::time::Instant::now();
        let mut edited = false;

        if let Some(ref mut plan) = self.plan {
            huginn_proto::advance_step(plan, &mut self.current_step, false, false);
            let _ = tx.send(AgentEvent::PlanProgress(plan.clone())).await;
        }

        let goal = self
            .settings
            .session_state_dir
            .as_deref()
            .and_then(load_goal_dir);
        let todos = self
            .settings
            .session_state_dir
            .as_deref()
            .map(load_todos_dir)
            .unwrap_or_default();
        if let Some((name, n)) = verify_plateau_should_stop(&self.messages, goal.as_ref(), &todos) {
            tracing::info!(tool = %name, streak = n, "verify plateau force-finalize");
            self.finish_with_verify_plateau(tx, &name, n).await?;
            return Ok(IterationOutcome::Finished);
        }

        let mut reminders = compute_reminders(&self.messages, iter, goal.as_ref(), &todos);
        self.drain_steer_channel();
        for msg in self.take_pending_steer() {
            if let Some(text) = msg.content.clone() {
                let _ = tx.send(AgentEvent::Steered(text)).await;
            }
            self.messages.push(msg);
        }
        if let Some(lint) = self.pending_lint.take() {
            reminders.push(lint);
        }
        if let Some(v) = self.pending_verify.take() {
            reminders.push(v);
        }
        if let Some(f) = self.pending_repeated_failure.take() {
            reminders.push(f);
        }
        if let Some(b) = self.pending_blank.take() {
            reminders.push(b);
        }

        let client = self.client.clone();
        let base_url = self.settings.base_url().to_string();
        let model = self.settings.model.clone();
        let api_key = self.settings.api_key().map(str::to_string);
        let request_headers = self.settings.provider.request_headers.clone();
        let compact_effort = self.settings.auxiliary_effort().map(str::to_string);
        let short_compact = self.settings.efficiency.short_compact;
        const MAX_COMPACT_THRASH: u32 = 3;
        let compact_paused =
            self.compact_thrash_count >= MAX_COMPACT_THRASH && !iter.is_multiple_of(4);
        if !compact_paused {
            let transcript_dir = self.sandbox.huginn_dir().join("compact");
            if let Some(report) = compact_if_needed_llm(
                &mut self.messages,
                self.settings.context_window,
                self.settings.compact_threshold,
                Some(&self.calibration),
                Some(&transcript_dir),
                Some(self.sandbox.workspace.as_path()),
                move |middle| {
                    Box::pin(summarize_request(
                        client.clone(),
                        base_url.clone(),
                        model.clone(),
                        api_key.clone(),
                        request_headers.clone(),
                        super::loop_control::SummarizeOptions {
                            reasoning_effort: compact_effort.clone(),
                            short_prompt: short_compact,
                        },
                        middle,
                    ))
                },
            )
            .await
            {
                if report.after_tokens >= report.before_tokens {
                    self.compact_thrash_count += 1;
                } else {
                    self.compact_thrash_count = 0;
                }
                let _ = tx
                    .send(AgentEvent::Compacted {
                        before_tokens: report.before_tokens,
                        after_tokens: report.after_tokens,
                        note: report.note,
                    })
                    .await;
            }
        }

        let state_reminder = volatile_state_reminder(&self.settings);
        let state_tokens = state_reminder
            .as_ref()
            .map(|s| count_tokens(s) + MSG_OVERHEAD)
            .unwrap_or(0);
        let reminder_tokens: usize = reminders
            .iter()
            .map(|r| {
                count_tokens(&format!("<huginn_reminder>\n{r}\n</huginn_reminder>")) + MSG_OVERHEAD
            })
            .sum();
        let context_tokens = self
            .turn_context
            .as_ref()
            .map(|t| count_tokens(t) + MSG_OVERHEAD)
            .unwrap_or(0);
        let raw_est =
            history_tokens(&self.messages) + state_tokens + reminder_tokens + context_tokens;
        let prompt_est = self.calibration.correct(raw_est);
        let margin = 64usize;
        let clamped_max = clamp_max_tokens(
            self.settings.max_tokens,
            prompt_est,
            self.settings.context_window,
            margin,
        );

        let mut request_messages: Vec<ChatMessage> = self.messages.clone();
        if let Some(note) = &self.turn_context {
            request_messages.push(ChatMessage::plain("user", Some(note.clone())));
        }
        if let Some(state_msg) = state_reminder {
            request_messages.push(ChatMessage::plain("user", Some(state_msg)));
        }
        for text in &reminders {
            request_messages.push(ChatMessage::plain(
                "user",
                Some(format!("<huginn_reminder>\n{text}\n</huginn_reminder>")),
            ));
        }
        let tools = self.tools_value();
        if tracing::enabled!(tracing::Level::INFO) {
            log_prompt_sections(&request_messages, raw_est, &tools);
        }
        let mut body = completion_body(
            &self.settings.model,
            &tools,
            &request_messages,
            self.settings.temperature_json(),
            clamped_max,
            !self.settings.no_stream,
        );
        if !self.reasoning_replay {
            strip_reasoning_fields(&mut body);
        }

        if !self.settings.no_stream && self.usage_supported {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(effort) = &self.settings.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }

        let url = format!(
            "{}/chat/completions",
            self.settings.base_url().trim_end_matches('/')
        );

        tracing::info!(
            "iter={} pre_http_ms={} history_msgs={}",
            iter + 1,
            t_iter.elapsed().as_millis(),
            self.messages.len()
        );

        let t_send = std::time::Instant::now();
        #[cfg(test)]
        let (send_ms, stream_ms, parsed): (u128, u128, ParsedCompletion) =
            if let Some(source) = self.completion_source.as_mut() {
                let raw = source(&body);
                let send_ms = t_send.elapsed().as_millis();
                let t_stream = std::time::Instant::now();
                let parsed = if self.settings.no_stream {
                    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                    process_non_stream_json(&v, tx).await
                } else {
                    process_stream_text(&raw, tx).await
                };
                (send_ms, t_stream.elapsed().as_millis(), parsed)
            } else {
                let resp = match self.send_with_retry(&url, &mut body, tx).await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx.send(AgentEvent::Error(e.to_string())).await;
                        return Ok(IterationOutcome::Finished);
                    }
                };
                let send_ms = t_send.elapsed().as_millis();
                let t_stream = std::time::Instant::now();
                let parsed = if self.settings.no_stream {
                    self.process_non_stream(resp, tx).await
                } else {
                    self.process_stream(resp, tx).await
                };
                (send_ms, t_stream.elapsed().as_millis(), parsed)
            };
        #[cfg(not(test))]
        let (send_ms, stream_ms, parsed): (u128, u128, ParsedCompletion) = {
            let resp = match self.send_with_retry(&url, &mut body, tx).await {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(AgentEvent::Error(e.to_string())).await;
                    return Ok(IterationOutcome::Finished);
                }
            };
            let send_ms = t_send.elapsed().as_millis();
            let t_stream = std::time::Instant::now();
            let parsed = if self.settings.no_stream {
                self.process_non_stream(resp, tx).await
            } else {
                self.process_stream(resp, tx).await
            };
            (send_ms, t_stream.elapsed().as_millis(), parsed)
        };
        tracing::info!(
            "iter={} send_http_ms={} (model={})",
            iter + 1,
            send_ms,
            self.settings.model
        );

        tracing::info!(
            "iter={} stream_ms={} content_chars={} tool_calls={} finish_reason={:?}",
            iter + 1,
            stream_ms,
            parsed.content.chars().count(),
            parsed.tool_acc.len(),
            parsed.finish_reason
        );

        if let Some(u) = parsed.usage {
            self.calibration.observe(raw_est, u.prompt_tokens as usize);
            tracing::info!(
                iter = iter + 1,
                prompt = u.prompt_tokens,
                cached = u.cached_tokens,
                uncached = u.uncached_input(),
                completion = u.completion_tokens,
                reasoning = u.reasoning_tokens,
                "request_usage"
            );
            if let Some(dir) = &self.settings.session_state_dir {
                append_usage_jsonl(dir, &self.settings.model, &u);
            }
        }

        let iter_usage = parsed.usage;
        let iter_reasoning = if parsed.reasoning.is_empty() {
            None
        } else {
            Some(parsed.reasoning.clone())
        };
        if iter_reasoning.is_none()
            && self.reasoning_replay
            && self.settings.reasoning_effort.is_some()
            && self.messages.iter().any(|m| m.reasoning_content.is_some())
        {
            tracing::warn!(
                "reasoning items missing: a previous assistant message carried \
                 reasoning_content and this response did not"
            );
        }

        if let Some(err) = parsed.error {
            let msg = if parsed.finish_reason.as_deref() == Some("length") {
                format!("{err} (finish_reason=length; response may be truncated)")
            } else {
                err
            };
            if !parsed.content.trim().is_empty() {
                let partial = parsed.content;
                let _ = tx
                    .send(AgentEvent::TextDelta(STREAM_INTERRUPTED_HINT.to_string()))
                    .await;
                self.messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: Some(format!("{partial}{STREAM_INTERRUPTED_HINT}")),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: iter_reasoning.clone(),
                    usage: iter_usage,
                });
                let _ = tx.send(AgentEvent::Done).await;
                return Ok(IterationOutcome::Finished);
            }
            let _ = tx.send(AgentEvent::Error(msg)).await;
            return Ok(IterationOutcome::Finished);
        }

        if parsed.finish_reason.as_deref() == Some("length") && !parsed.tool_acc.is_empty() {
            let incomplete = parsed.tool_acc.values().any(|(_, _, args)| {
                if args.trim().is_empty() {
                    return true;
                }
                serde_json::from_str::<Value>(args).is_err()
            });
            if incomplete {
                let _ = tx
                    .send(AgentEvent::Error(
                        "Completion truncated (finish_reason=length) with incomplete tool call arguments"
                            .into(),
                    ))
                    .await;
                return Ok(IterationOutcome::Finished);
            }
        }

        let content_buf = parsed.content;
        let tool_acc = parsed.tool_acc;
        let content_blank = content_buf.trim().is_empty();

        let assistant = ChatMessage {
            role: "assistant".into(),
            content: if content_buf.is_empty() {
                None
            } else {
                Some(content_buf)
            },
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: iter_reasoning,
            usage: iter_usage,
        };

        if tool_acc.is_empty() {
            self.drain_steer_channel();
            if !self.pending_steer.is_empty() {
                self.pending_blank = None;
                self.pending_verify = None;
                self.messages.push(assistant);
                for msg in self.take_pending_steer() {
                    if let Some(text) = msg.content.clone() {
                        let _ = tx.send(AgentEvent::Steered(text)).await;
                    }
                    self.messages.push(msg);
                }
                return Ok(IterationOutcome::Continue);
            }
            if self
                .handle_no_tool_calls(tx, assistant, content_blank, *edited_any)
                .await?
            {
                return Ok(IterationOutcome::Continue);
            }
            return Ok(IterationOutcome::Finished);
        }

        let mut tcs = Vec::new();
        for (_idx, (id, name, arguments)) in tool_acc {
            tcs.push(ToolCall {
                id: if id.is_empty() {
                    format!("call_{}", tcs.len())
                } else {
                    id
                },
                type_: "function".into(),
                function: FunctionCall { name, arguments },
            });
        }

        self.execute_tool_calls(tx, tcs, assistant, &mut edited, edited_any)
            .await?;
        Ok(IterationOutcome::Continue)
    }
}
