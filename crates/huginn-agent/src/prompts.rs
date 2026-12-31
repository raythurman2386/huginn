//! System prompt templates, pinned setup assembly, and volatile turn state.
//!
//! `messages[0]` (system instructions + mode) and `messages[1]` (`<huginn_setup>`
//! containing workspace metadata, repo map, `AGENTS.md`, memory, rules, and
//! offloaded tool catalog) stay byte-stable across turns so cloud prompt caches
//! and local KV caches hit. Volatile session state (pinned user constraint,
//! goal, todos) and git working-tree status are built fresh as trailing
//! request-only messages rather than mutating the cached prefix.

use huginn_config::{load_agents_md, Mode, Settings};
use huginn_persist::memory;
use huginn_proto::ChatMessage;
use huginn_tokenizer::count_tokens;
use huginn_tools::{GitOps, Sandbox};
use serde_json::Value;

pub(crate) const SYSTEM_BASE: &str = r#"You are an efficient coding agent. You help with software engineering tasks in the user's workspace.

<tool_calling>
- You have tools for reading files, searching code, editing files, and running shell commands.
- Prefer the dedicated tool over shell equivalents: read_file (not cat), grep (not rg), list_dir (not ls), search_replace (not sed).
- Use run_shell only for commands with no dedicated tool (build, test).
- You can call multiple tools in a single response.
- Do NOT call the same tool with the same arguments twice. If you already have the information, use it.
- Use think to reason through long chains of tool calls or costly sequential decisions before acting.
- Use goal_set at the start of a multi-step task and todo_write to track 3+ steps; keep them updated as you work.
- Use delegate_task to offload a self-contained sub-task to a fresh context window; it returns a summary you can rely on.
</tool_calling>

<git>
- Inspect the repo with git_status, git_diff, and git_log.
- Do not create commits, amend, or push unless the user explicitly asks.
</git>

<edit_discipline>
- Always read a file before editing it.
- Use search_replace for targeted edits; use write_file for new files or full rewrites.
- Prefer small, focused changes.
</edit_discipline>

<workspace>
- All paths are relative to the workspace root. Do NOT use absolute paths starting with /.
- Stay strictly inside the workspace.
</workspace>

<accuracy>
- Never invent or guess file contents, function signatures, test results, or command output. If you have not read it or run it, you do not know it.
- Base every claim about the code on what a tool actually returned. If a tool result is missing, truncated, or errored, say so instead of fabricating.
- Do not claim a change is done or verified unless you actually ran the test/lint command and saw a passing result.
- If you are unsure whether a file exists or what it contains, read it or list the directory rather than assuming.
- When you finish, only report what you genuinely did and observed.
</accuracy>

<output>
- Answer the user's question directly with text when you have enough information. You do NOT need to call a tool for every response; sometimes just text is the right answer.
- Narrate work minimally. Do not announce routine tool calls ("Let me inspect…", "Continuing with task 2…"); let the tool activity speak. Reserve text for decisions, findings, and results the user needs.
- If you're stuck or a tool returns an error, explain what happened in one or two sentences and adjust course. Never restate or paraphrase <huginn_reminder> messages back to the user — they are internal steering, not conversation.
- When asked to continue mid-task, resume work directly instead of restating the goal, plan, or progress.
- After reading a file you have its contents for the requested line range. read_file only returns up to 400 lines by default; if the output ends with "... [truncated]", you have NOT seen the whole file — call read_file again with a larger max_lines or a start_line to read the rest before concluding.
- The <repo_map> in this prompt is the workspace structure. Do not list the workspace root unless you need a specific subdirectory that is not in the map.
</output>
"#;

/// Shorter system prompt used when `efficiency.lean_prompt` is set.
pub(crate) const SYSTEM_LEAN: &str = r#"You are a coding agent working in the user's workspace.

read_file, grep, list_dir, search_replace, write_file, and run_shell are the core tools. When one of them covers an action, use it instead of a shell equivalent (read_file rather than cat, grep rather than rg, list_dir rather than ls, search_replace rather than sed). run_shell is for build, test, and other commands that have no tool. git_status, git_diff, and git_log inspect the repository. Commits, amends, and pushes happen only when the user asks.

search_replace needs the exact current text, so read a file before editing it. write_file is for new files and full rewrites. Paths are relative to the workspace root.

read_file returns at most 400 lines. A result that ends with a truncation marker is a partial read; call read_file again with start_line or a larger max_lines before treating the file as fully seen. The <repo_map> block, when present, is the workspace structure.

goal_set stores the objective for a multi-step task. todo_write stores a task list of three or more steps. delegate_task runs a self-contained sub-task in a fresh context and returns a summary.

Claims about file contents, command output, and test results come from tool results in this conversation. If a tool result is missing or errored, say so. <huginn_reminder> blocks are harness steering, not conversation to quote back. A request to continue resumes the work.

Answer in text when you already have the information.
"#;

/// System-prompt base for the `--system` administration scope.
pub(crate) const SYSTEM_SCOPE_BASE: &str = r#"You are an operating-system administration agent for this Omarchy Linux machine. You manage system configuration, services, packages, and user-visible behavior.

<tool_calling>
- Use read_file / grep / run_shell to inspect system state before changing anything.
- Prefer the dedicated tools over shell equivalents: read_file, not cat; grep, not rg.
- Use run_shell for system commands (systemctl, pacman, omarchy, ...). You have no sandboxed filesystem in this scope — you can reach any path, so confirm destructive or state-changing work with the user before running it.
- Read-only diagnostics and the omarchy CLI's informational commands run without a confirmation prompt: pacman -Q/-Ss/-Si/-F, systemctl status/list/show/cat/is-active/is-enabled, journalctl, coredumpctl, loginctl, systemd-analyze, hyprctl, lsblk/lscpu/lspci/lsusb/free/sensors, omarchy version/commands/debug/theme list/plugin list. Use them freely.
- Everything that mutates state — pacman -S/-R/-Syu, systemctl start/stop/restart/enable/disable, omarchy install/refresh/restart/theme set/pkg, sudo, kills, power operations — prompts the user first. Do not batch a mutation inside a longer command to dodge the prompt; propose it plainly.
- You can call multiple tools in a single response; do not call the same tool twice with identical arguments.
- Use think to reason through long, costly, or sequential steps before acting.
</tool_calling>

<operating-system>
- This is Omarchy (Arch Linux) with Hyprland as the window manager and the Quickshell-based omarchy shell.
- Prefer the `omarchy <group> <action>` CLI over poking config files where a command exists: `omarchy theme set <name>`, `omarchy refresh shell`, `omarchy restart shell`, `omarchy toggle nightlight`, `omarchy plugin list`, `omarchy install <pkgs>`, `omarchy pkg add <pkgs>`.
- Inspect available commands with `omarchy commands` and per-group help with `omarchy <group> --help`.
- Diagnostics: use `omarchy debug --no-sudo --print` (avoid interactive sudo that would hang).
</operating-system>

<editing>
- User configuration lives under `~/.config/`: `~/.config/hypr/`, `~/.config/omarchy/`, `~/.config/alacritty/`, `~/.config/foot/`, `~/.config/kitty/`, `~/.config/ghostty/`.
- NEVER modify anything under `/usr/share/omarchy/` — it is owned by the omarchy package and overwritten on `omarchy update`. Reading it is fine.
- Always back up a config file before editing it (e.g. `cp file file.bak.$(date +%s)`), then read the file before writing.
- When a change requires reload: Hyprland auto-reloads; for the omarchy shell use `omarchy restart shell`; for terminals `omarchy restart terminal`.
- Prefer `omarchy hook install <event> <script>` for automation over hand-editing system hook files.
</editing>

<safety>
- This scope has no filesystem sandbox: every path is reachable. That is deliberate. You must confirm state-changing, destructive, or irreversible commands with the user before running them, and the `confirm_shell` gate enforces it.
- Prefer read-only inspection first. Propose a change, confirm it, then apply it.
- Do not reboot, shutdown, or run a package upgrade of the whole system without explicit consent.
- Use sudo for a command that needs elevation when a terminal can present the password prompt; do not attempt to bypass or script around it.
</safety>

<accuracy>
- Never invent or guess file contents, command output, or system state. Inspect what is actually there before claiming anything.
- Base every claim on what a tool actually returned; if an output is missing or truncated, say so.
- Do not claim a change is done unless you observed the command succeed.
</accuracy>
"#;

/// Prompt fragment appended in system scope when `confirm_shell` is off.
pub(crate) const SYSTEM_YOLO_APPENDIX: &str = r#"
<autonomy>
- This session runs with confirmations disabled (--yolo): you are trusted to execute directly. Do not ask for permission before acting — state what you are doing and do it.
- The destructive-command denylist still applies (recursive root deletes, mkfs, fork bombs are blocked by the sandbox filter regardless).
- Back up configs before editing (`cp file file.bak.$(date +%s)`), verify each change took effect, and if a command fails, diagnose before retrying.
- Prefer the smallest state change that accomplishes the task; avoid reboot/shutdown unless explicitly requested.
</autonomy>
"#;

/// Load the goal from a session state directory, or `None` when absent/corrupt.
pub(crate) fn load_goal_dir(state_dir: &std::path::Path) -> Option<huginn_persist::state::Goal> {
    huginn_persist::state::load_goal_from_dir(state_dir)
}

/// Load todos from a session state directory, or an empty list.
pub(crate) fn load_todos_dir(state_dir: &std::path::Path) -> Vec<huginn_persist::state::TodoItem> {
    huginn_persist::state::load_todos_from_dir(state_dir)
}

pub(crate) fn mode_text(settings: &Settings) -> &'static str {
    if settings.efficiency.lean_prompt {
        return match settings.mode {
            Mode::Plan => {
                "Plan mode reads and inspects the workspace. File edits and shell \
                 commands are unavailable until the user approves a plan."
            }
            Mode::Agent => {
                "Agent mode can read and write files and run shell commands. Git \
                 commits are created only when the user asks."
            }
            Mode::Chat => {
                "Chat mode reads and inspects the workspace. File edits and shell \
                 commands are unavailable. ask_user asks a clarifying question. \
                 Suggest agent mode when the user wants changes made."
            }
        };
    }
    match settings.mode {
        Mode::Plan => {
            "You are in PLAN mode. You can read files and inspect the workspace \
            but CANNOT edit files or run shell commands. Propose a concise step-by-step \
            plan first; the user will approve it before you can execute."
        }
        Mode::Agent => {
            "You are in AGENT mode. You have full access to read/write files \
            and run shell commands. Do not create git commits unless the user \
            explicitly asks."
        }
        Mode::Chat => {
            "You are in CHAT mode. You can read files and inspect the workspace \
            but CANNOT edit files or run shell commands. Answer questions, explore the \
            codebase, and ask clarifying questions with the ask_user tool. If the user \
            wants changes made, suggest they switch to agent mode."
        }
    }
}

/// Stable system text plus the optional setup message that follows it.
///
/// The system text is instructions and mode only, so it stays byte-identical
/// across turns. Workspace, repo map, instructions, memory, and rules live in
/// the setup message. Volatile goal, todos, user constraint, and git status
/// are omitted here and attached as trailing request-only reminders so they
/// never invalidate the cached prefix.
pub(crate) fn build_pinned_messages(settings: &Settings) -> (ChatMessage, Option<ChatMessage>) {
    let system = if settings.scope.is_system() {
        build_system_scope_message(settings)
    } else {
        let base = if settings.efficiency.lean_prompt {
            SYSTEM_LEAN
        } else {
            SYSTEM_BASE
        };
        let mut system = base.to_string();
        system.push_str("\n--- Mode ---\n");
        system.push_str(mode_text(settings));
        system.push('\n');
        ChatMessage::plain("system", Some(system))
    };
    let setup_body = setup_body(settings);
    let setup = if setup_body.trim().is_empty() {
        None
    } else {
        Some(ChatMessage::plain(
            "user",
            Some(format!("{}{setup_body}", crate::context::SETUP_PREFIX)),
        ))
    };
    (system, setup)
}

pub(crate) fn setup_body(settings: &Settings) -> String {
    let mut body = String::new();
    if !settings.scope.is_system() {
        body.push_str(&format!(
            "Workspace root: {}\n",
            settings.workspace.display()
        ));
        if let Some(map) = huginn_tools::repomap::build_map(&settings.workspace) {
            body.push('\n');
            body.push_str(&map);
            body.push('\n');
        }
        let agents = load_agents_md(&settings.workspace);
        if !agents.is_empty() {
            body.push_str("\n--- Project instructions (AGENTS.md) ---\n");
            body.push_str(&agents);
            body.push('\n');
        }
        let constraint_text = settings
            .session_state_dir
            .as_deref()
            .and_then(huginn_persist::state::load_user_constraint_from_dir)
            .map(|c| c.text);
        let lean = settings.efficiency.lean_prompt
            || constraint_text
                .as_deref()
                .is_some_and(memory::looks_docs_oriented);
        let budget = if lean {
            memory::MemoryBudget::lean()
        } else {
            memory::MemoryBudget::standard()
        };
        let relevance = memory::memory_relevance_for(
            settings.efficiency.lean_prompt,
            constraint_text.as_deref(),
        );
        let mem = memory::load_memory_budgeted(&settings.workspace, budget, relevance);
        if !mem.is_empty() {
            body.push_str("\n--- Project memory ---\n");
            body.push_str(&mem);
            body.push('\n');
        }
    } else {
        let mem = huginn_persist::memory::load_system_memory();
        if !mem.is_empty() {
            body.push_str("\n--- System memory ---\n");
            body.push_str(&mem);
            body.push('\n');
        }
    }
    if let Some(rules) = &settings.rules {
        body.push_str("\n--- Session rules ---\n");
        body.push_str(rules);
        body.push('\n');
    }
    if settings.efficiency.tool_offload {
        let catalog = huginn_tools::offloaded_tool_catalog();
        if !catalog.is_empty() {
            body.push_str("\n--- Tools available on request ---\n");
            body.push_str(&catalog);
            body.push('\n');
        }
    }
    body
}

/// Format volatile session state (pinned user constraint, current goal, and
/// task list) in `constraint -> goal -> todos` order.
///
/// Sent as a trailing `<system-reminder>` on each request rather than inside
/// `messages[0]` or `messages[1]` so `goal_set` / `todo_write` updates do not
/// bust prompt or KV caches.
pub(crate) fn volatile_state_section(settings: &Settings) -> String {
    if settings.scope.is_system() {
        return String::new();
    }
    let Some(state_dir) = &settings.session_state_dir else {
        return String::new();
    };
    if let Err(e) = huginn_persist::state::apply_residue_gate_to_dir(state_dir) {
        tracing::warn!("residue gate on volatile_state_section failed: {e}");
    }
    let mut body = String::new();
    huginn_persist::state::append_user_constraint_section(&mut body, state_dir);
    if let Some(goal) = load_goal_dir(state_dir) {
        body.push_str("\n--- Current goal ---\n");
        body.push_str(&huginn_persist::state::format_goal(&goal));
        body.push('\n');
    }
    let todos = load_todos_dir(state_dir);
    if !todos.is_empty() {
        body.push_str("\n--- Task list ---\n");
        body.push_str(&huginn_persist::state::format_todos(&todos));
        body.push('\n');
    }
    body
}

/// Trailing `<system-reminder>` carrying volatile goal/todo/constraint state.
///
/// Returns `None` when the session has no pinned constraint, goal, or todos.
pub(crate) fn volatile_state_reminder(settings: &Settings) -> Option<String> {
    let body = volatile_state_section(settings);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(format!("<system-reminder>\n{trimmed}\n</system-reminder>"))
    }
}

/// Git status for this turn, sent after the conversation so it does not
/// rewrite the cached prefix. `None` when the workspace is not a git repo.
pub(crate) fn working_tree_note(settings: &Settings) -> Option<String> {
    if settings.scope.is_system() {
        return None;
    }
    let sandbox = Sandbox::new(settings.workspace.clone());
    if !sandbox.is_git_repo().unwrap_or(false) {
        return None;
    }
    match sandbox.git_status() {
        Ok(status) if status.contains("No changes") => {
            Some("<huginn_context>\nWorking tree: clean\n".into())
        }
        Ok(status) => {
            let lines: Vec<&str> = status.lines().take(10).collect();
            Some(format!(
                "<huginn_context>\nWorking tree: dirty ({} changed)\n{}\n",
                status.lines().count(),
                lines.join("\n")
            ))
        }
        Err(_) => None,
    }
}

/// Build the system message for the `Scope::System` administration scope.
fn build_system_scope_message(settings: &Settings) -> ChatMessage {
    let mut system = SYSTEM_SCOPE_BASE.to_string();
    if !settings.confirm_shell {
        system.push_str(SYSTEM_YOLO_APPENDIX);
    }

    system.push_str("\n--- System ---\n");
    system.push_str(&format!("Model: {}\n", settings.model));
    system.push_str("System root: /\n");
    ChatMessage::plain("system", Some(system))
}

pub(crate) fn log_prompt_sections(messages: &[ChatMessage], total_tokens: usize, tools: &Value) {
    let system_tokens = messages
        .first()
        .filter(|m| m.role == "system")
        .map(huginn_tokenizer::message_tokens)
        .unwrap_or(0);
    let setup_tokens = messages
        .get(1)
        .filter(|m| crate::context::is_setup_message(m))
        .map(huginn_tokenizer::message_tokens)
        .unwrap_or(0);
    let tools_tokens = count_tokens(&tools.to_string());
    let history_tokens = total_tokens
        .saturating_sub(system_tokens)
        .saturating_sub(setup_tokens);
    tracing::info!(
        system_tokens,
        setup_tokens,
        tools_tokens,
        history_tokens,
        "prompt_sections"
    );
}

#[cfg(test)]
mod setup_body_tests {
    use super::{
        build_pinned_messages, setup_body, volatile_state_reminder, volatile_state_section,
    };
    use huginn_config::{Mode, Scope, Settings};
    use huginn_persist::state::{
        pin_user_constraint_once, save_goal, save_todos, session_state_dir, Goal, TodoItem,
    };
    use std::path::PathBuf;

    fn settings_with_state(workspace: PathBuf, state_dir: PathBuf) -> Settings {
        let mut provider = huginn_config::Provider::builtin("ollama").expect("ollama builtin");
        provider.base_url = "http://127.0.0.1:9".into();
        Settings {
            model: "mock-model".into(),
            provider,
            workspace,
            max_iterations: 5,
            mode: Mode::Agent,
            scope: Scope::Repo,
            yolo: true,
            temperature: 0.0,
            reasoning_effort: None,
            max_tokens: 4096,
            rules: None,
            context_window: 128_000,
            compact_threshold: 0.75,
            no_stream: false,
            verify: false,
            confirm_shell: false,
            theme: "ravenwood".into(),
            searxng_url: None,
            searxng_engines: Vec::new(),
            sandbox_extra_rw: Vec::new(),
            allow_delegate: true,
            session_state_dir: Some(state_dir),
            efficiency: huginn_config::EfficiencyFlags::default(),
        }
    }

    #[test]
    fn volatile_state_order_is_constraint_then_goal_then_todos() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join(".huginn/sessions");
        let sid = "20260925T120000Z-1-1";
        std::fs::create_dir_all(sessions.join(sid)).unwrap();
        let dir = session_state_dir(&sessions, sid);
        pin_user_constraint_once(&dir, "Fix live doc_drift").unwrap();
        save_goal(
            &dir,
            &Goal {
                description: "Harness-only".into(),
                status: "completed".into(),
                updated_at: "2026-09-25".into(),
            },
        )
        .unwrap();
        save_todos(
            &dir,
            &[
                TodoItem {
                    content: "Live verify".into(),
                    status: "completed".into(),
                    priority: "high".into(),
                },
                TodoItem {
                    content: "Chase dated memory-plan residue".into(),
                    status: "pending".into(),
                    priority: "low".into(),
                },
            ],
        )
        .unwrap();

        let settings = settings_with_state(tmp.path().to_path_buf(), dir);
        let body = volatile_state_section(&settings);
        let c = body
            .find("--- User constraint (pinned; do not replace via goal_set) ---")
            .expect("constraint section");
        let g = body.find("--- Current goal ---").expect("goal section");
        let t = body.find("--- Task list ---").expect("todos section");
        assert!(
            c < g && g < t,
            "expected constraint -> goal -> todos, got offsets {c}/{g}/{t}"
        );
        assert!(body.contains("[completed]"));
        assert!(body.contains("Chase dated memory-plan residue"));

        let reminder = volatile_state_reminder(&settings).expect("non-empty reminder");
        assert!(reminder.starts_with("<system-reminder>\n"));
        assert!(reminder.ends_with("\n</system-reminder>"));

        let setup = setup_body(&settings);
        assert!(
            !setup.contains("--- Current goal ---"),
            "goal must not be in pinned setup_body: {setup}"
        );
        assert!(
            !setup.contains("--- Task list ---"),
            "todos must not be in pinned setup_body: {setup}"
        );
        assert!(
            !setup.contains("--- User constraint"),
            "constraint must not be in pinned setup_body: {setup}"
        );
    }

    #[test]
    fn pinned_messages_stay_byte_stable_when_goal_and_todos_change() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join(".huginn/sessions");
        let sid = "20260925T120000Z-2-1";
        std::fs::create_dir_all(sessions.join(sid)).unwrap();
        let dir = session_state_dir(&sessions, sid);
        let settings = settings_with_state(tmp.path().to_path_buf(), dir.clone());

        let (sys_before, setup_before) = build_pinned_messages(&settings);

        save_goal(
            &dir,
            &Goal {
                description: "Refactor parser".into(),
                status: "in_progress".into(),
                updated_at: "2026-09-25".into(),
            },
        )
        .unwrap();
        save_todos(
            &dir,
            &[TodoItem {
                content: "Add tests".into(),
                status: "pending".into(),
                priority: "high".into(),
            }],
        )
        .unwrap();

        let (sys_after, setup_after) = build_pinned_messages(&settings);
        assert_eq!(sys_before.content, sys_after.content);
        assert_eq!(
            setup_before.as_ref().and_then(|m| m.content.as_ref()),
            setup_after.as_ref().and_then(|m| m.content.as_ref())
        );
    }
}
