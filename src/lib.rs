//! Library crate for Huginn — exposes the core modules so benchmarks and
//! integration tests can import them. The binary (`main.rs`) re-exports the
//! same modules via `use huginn::...`.

/// ACP v1 stdio adapter. Re-exported from `huginn-acp`.
pub mod acp {
    pub use huginn_acp::*;
}

/// Streaming agent loop, compaction, and parallel sub-agents. Re-exported from `huginn-agent`.
pub mod agent {
    pub use huginn_agent::*;
}

/// Slash-command registry for the TUI. Re-exported from `huginn-tui`.
pub mod commands {
    pub use huginn_tui::commands::*;
}

/// Configuration: `Settings`, environment defaults, named providers, and Grok auth.
/// Re-exported from `huginn-config`.
pub mod config {
    pub use huginn_config::*;
}

/// Context compaction and the live context-window probe. Re-exported from `huginn-agent`.
pub mod context {
    pub use huginn_agent::context::*;
}

/// Typed errors for the agent loop. Re-exported from `huginn-proto`.
pub mod error {
    pub use huginn_proto::{cap_http_body, AgentError, ToolError};
}

/// Stdio MCP client. Re-exported from `huginn-tools`. Server specs live in `huginn-config`.
pub mod mcp {
    pub use huginn_tools::mcp::*;
}

/// Project memory — cross-session Markdown memory files. Re-exported from `huginn-persist`.
pub mod memory {
    pub use huginn_persist::memory::*;
}

/// Structured plan mode. Re-exported from `huginn-proto`.
pub mod plan {
    pub use huginn_proto::{
        advance_step, classify_approval, format_plan, parse_plan, AgentState, Approval, Plan,
        PlanStep, PlanStepStatus, EXECUTE_PROMPT,
    };
}

/// Agent plugin manifests and their stdio MCP specs. Re-exported from `huginn-tools`.
pub mod plugins {
    pub use huginn_tools::plugins::*;
}

/// Regex repo map injected into the setup prompt. Re-exported from `huginn-tools`.
pub mod repomap {
    pub use huginn_tools::repomap::*;
}

pub mod runner;

/// Session persistence — save/load conversation history as JSONL. Re-exported from `huginn-persist`.
pub mod session {
    pub use huginn_persist::session::*;
}

/// Local skill discovery and loading. Re-exported from `huginn-tools`.
pub mod skills {
    pub use huginn_tools::skills::*;
}

/// Persistent agent state — todos, the current goal, and the pinned user constraint.
/// Re-exported from `huginn-persist`.
pub mod state {
    pub use huginn_persist::state::*;
}

/// Pure-Rust token estimator, usage meters, and pricing. Re-exported from `huginn-tokenizer`.
pub mod tokenizer {
    pub use huginn_tokenizer::*;
}

/// Workspace tools, dispatch, and the sandbox re-exports. Re-exported from `huginn-tools`.
pub mod tools {
    pub use huginn_tools::*;
}

/// Ratatui interface. Re-exported from `huginn-tui`.
pub mod tui {
    pub use huginn_tui::*;
}

pub mod update;

/// Web search and fetch. Re-exported from `huginn-tools`.
pub mod web {
    pub use huginn_tools::web::*;
}

/// Shared test utilities (also used by integration tests in `tests/`).
/// Re-exported from `huginn-testutil`.
pub mod testutil {
    pub use huginn_testutil::*;
}
