# Huginn roadmap

**Goal:** Keep Huginn a lean *mini* harness: one `huginn` binary and a small
Cargo workspace. That workspace is a compile and ownership boundary, not
Grok Build's layout and not a 60-crate monorepo. Design decisions stay
grounded in `xai-org/grok-build` patterns and in cross-agent research
(Aider, Goose, Cline, Continue), without copying their sprawl.

Huginn is at **0.7.x** (current tag **0.7.2**). The mini-harness rework that
closed at 0.2.6 is long shipped. So is a lot of work that landed after the
old "Next (polish, 0.3)" checklist. This file describes what is already in
the tree, which of those old 0.3 gate items are still open, and some
rough ideas for what might come next. Those ideas are candidates, not
commitments.

**Guiding principles:**
- Zero dead code, zero `unreachable!()`, comprehensive offline tests. `unsafe`
  is allowed only where the platform requires it (Linux `pre_exec`), each
  block carrying a sound SAFETY comment.
- Clean full transitions. Do not leave fallback flags or conditional cruft
  behind.
- Focused conventional commits (`feat:`/`fix:`/`perf:`/`chore:`), one per
  logical change.
- Every change: `cargo test --workspace`, then
  `cargo clippy --workspace --all-targets -- -D warnings`, then
  `cargo fmt --all`. Install with `cargo install --path . --force` only when
  you want the new binary on the machine.
- `mini` means: borrow grok-build's *patterns*, not its monorepo sprawl.
  One binary. The crates (`huginn-proto`, `huginn-tokenizer`,
  `huginn-config`, `huginn-persist`, `huginn-sandbox`, `huginn-tools`,
  `huginn-agent`, `huginn-tui`, `huginn-acp`, `huginn-testutil`) are
  ownership boundaries, not new product surfaces.

**Reference roots (read before a large change):**
- grok-build: `crates/codegen/`
  - tools: `xai-grok-tools/src/implementations/`
  - memory: `xai-grok-memory/src/`
  - agent/session: `xai-grok-agent/`, `xai-chat-state/`
  - codebase graph: `xai-codebase-graph/`
  - sampler/http: `xai-grok-sampler/src/shared_http.rs`
- skill refs: `rust-llm-agent-harness` to
  `references/coding-agent-architecture-research.md`,
  `references/grok-build-architecture.md`,
  `references/claude-code-architecture.md`.

---

## Shipped (through 0.7.2)

### 0.2.6: the mini-harness

The rework against Grok Build closed in 0.2.6. The pieces below landed in
that pass and are still the core of the binary.

**Agent loop and context**
- Streaming agent loop: OpenAI-compatible `/v1/chat/completions`, incremental
  SSE parsing, non-streaming fallback (`--no-stream`).
- Plan mode: parse, approve, revise, execute, with a read-only plan toolset.
- Context management: a pure-Rust token estimator, context-window inference,
  automatic compaction, and compaction thrashing protection.
- Session export: `/export` and `--export` write a local Markdown/JSON bundle.
- Stall and verify recovery: blank-response retry (capped), enforced-verify
  gate after edits (`--no-verify` turns it off), repeated-failure detection.
- Long-horizon task management: session-scoped goal and todos,
  `delegate_task` (depth-1 sub-agents), `think`, goal-aware reminders.
- Parallel sub-agents: `--parallel`.

**Tools (24)**
`list_dir`, `read_file`, `search_replace`, `write_file`, `grep`, `run_shell`,
`search_code`, `todo_write`, `goal_set`, `delegate_task`, `think`,
`memory_update`, `memory_search`, `git_status`, `git_diff`, `git_log`,
`apply_patch`, `run_tests`, `run_lint`, `ask_user`, `web_search`,
`web_fetch`, `skill_search`, `skill_load`.

- `read_file` can convert common office and document formats to Markdown
  through the `anydoc` engine.
- `web_search` is keyless DuckDuckGo by default, with an optional self-hosted
  SearXNG backend and DDG fallback.
- Skills: `SKILL.md` discovery under `.huginn/skills/` and `~/.huginn/skills/`,
  plus Agent Plugins v1.0.0 packages from `.huginn/plugins/` and
  `~/.huginn/plugins/`.
- Repo symbol map for large workspaces, and `.huginn/MEMORY.md` injected
  (up to 8,000 characters or 100 lines, or 3,500 / 50 under
  `lean_prompt` or a docs-oriented task) with `memory_search` keyword
  recall.
- Git tools are inspect-only. Sub-agents can use worktree isolation and apply
  a patch back to the parent tree. The harness never auto-commits.

**Sandbox and safety**
- Path confinement (`openat2` / `RESOLVE_BENEATH` on Linux).
- Landlock filesystem confinement on Linux, `TMPDIR` pinned under
  `.huginn/tmp`.
- seccomp network block on Linux, with sanctioned test-runner exemptions.
- Resource limits, shell denylist/allowlist, `confirm_shell`, and
  never-execute patterns even under `--yolo`.

**Config, providers, sessions, TUI**
- Named providers and `[providers.<name>]` in config. `--provider` and
  `/provider` switch endpoint, auth, and default model as one unit.
- Layered config: CLI, then env (including values loaded from `.env` without
  overwriting a var already in the environment), then workspace
  `.huginn/config.toml`, then global `~/.huginn/config.toml`, then built-in
  defaults.
- JSONL session persistence, `--resume`, `--list-sessions`, `--export`.
- ACP v1 stdio (`huginn --acp`) and stdio MCP (`[mcp.servers]`).
- ratatui TUI with slash commands, streaming, and the later polish work.

**Eval suite**
- Layer A: offline fake-model harness (`cargo test eval_suite`).
- Layer B/C: live fixtures in `evals/`. See `docs/testing.md`.

### 0.3.0 through 0.6.x

0.3.0 shipped the TUI polish program (tool-call blocks, keyhint footer,
prompt history, unicode-width scrolling, and related fixes). Releases
through 0.6.x added a lot of daily-driver work on top of that, including
the Grok subscription provider, ACP and stdio MCP, Omarchy theme follow,
a per-request token usage ledger, session-scoped goals and todos, and
the split into a small Cargo workspace (still one binary). The full
record is in [CHANGELOG.md](CHANGELOG.md).

### 0.7.0: Raven is now Huginn

A clean rename with no compatibility layer: no `raven` alias, no `RAVEN_*`
fallback, no automatic move of `~/.raven`. State lives in `~/.huginn` and
`{workspace}/.huginn`. Environment variables use the `HUGINN_` prefix.
`raven self update` from 0.6.x cannot reach 0.7; install fresh with
`install.sh`. Release signatures use the same Ed25519 key as before
(`huginn-signing-key.pub` has the same bytes as the old
`raven-signing-key.pub`).

The default named provider is `grok`.

### 0.7.1: model picker

Alt+M, or `/model` and `/provider` with no arguments, opens one filterable
list of every known provider's models. Enter applies the highlighted
provider and model together. `/model openrouter/x-ai/grok-4.7` still
switches both when the prefix is a known provider. A
`[providers.<name>].models` list with a real id replaces the live `/models`
catalog for completion and the ACP picker; an empty list keeps the list
underneath it.

### 0.7.2

The v0.7.2 GitHub Release is signed (`checksums.txt.sig` was uploaded after
the release workflow). v0.7.1's missing signature was added to that
existing release as well. README and `install.sh` examples pin
`--version 0.7.2`. A bare latest install and a self-update from 0.7.1 to
0.7.2 both verified (Signature OK, Checksum OK).

The current git tag is `v0.7.2`. Master may be a few commits ahead of
that tag (docs follow-up) without a new version bump.

---

## Open release-gate items

These are the leftover items from the old "Next (polish, 0.3)" checklist.
0.3.0 already shipped. Items are marked verified only when someone actually
checked them for this rewrite, not because the original note said they were
implemented.

- [ ] **A4**: Stream mid-response failure keeps partial assistant text and a
  one-line "stream interrupted" hint, with a pointer to `--no-stream`.
  The troubleshooting page documents this, but this rewrite did not include a
  live run that forces a mid-stream drop. Still an open live-verification
  item.
- [x] **A6**: `huginn --help` and the README install snippets match the
  current version and flags. Flags and help were re-checked against
  `huginn --help` / `huginn self update --help` / `huginn login --help`.
  v0.7.2 is published and signed. The README and `install.sh` usage() pin
  `--version 0.7.2`, still prefer a pinned install over a bare latest
  pipe, and still pipe to `bash`, not `sh`. A throwaway-HOME proof of a
  bare latest install printed Signature OK, Checksum OK, and
  `huginn 0.7.2`. A 0.7.1 install in the same setup self-updated to 0.7.2
  with the same checks.
- [x] **F1**: This roadmap stays in a Done / Next / Non-goals shape, and
  does not describe shipped features as future work.
- [x] **F2**: [docs/troubleshooting.md](docs/troubleshooting.md) covers
  stream decode / "stream interrupted" errors, sandbox denies, SearXNG
  falling back to DuckDuckGo, and a basic ACP connection failure. Verified
  by reading that page.
- [ ] **E3**: Re-run the eval suite after prompt or tool changes that could
  affect pass rate. Not run as part of this rewrite.
- [x] **G3**: The [CHANGELOG.md](CHANGELOG.md) **0.3.0** section exists and
  is written in user language (TUI polish and fixes, not only internals).
  Shipped with 0.3.0 on 2026-08-20.
- [ ] **G4**: Run Huginn on a real repo for a full session without a
  "I don't trust this" moment. That is a judgment call for Raymond, not
  something this rewrite can tick.

---

## Next and Exploring

Nothing in this section is scheduled or promised. These are rough ideas
from daily use, written down so they can be discussed and either taken up
or dropped.

### (a) Muninn integration (candidate)

[Muninn](https://github.com/raythurman2386/muninn) is Raymond's local-first
Markdown vault (0.12.x at the time of this note). A vault is a folder of
`.md` files. Links are `[[Note]]`, `[[Note|alias]]`, or `[[Note#heading]]`.
Notes may start with a YAML frontmatter block between `---` lines. Muninn's
own reader is intentionally flat: `key: value`, quoted scalars, `- item`
lists, and `[a, b]` flow lists. Nested maps are ignored. Common keys
include `tags` and, for a board, `kanban-plugin`. Tags also appear in the
body. Attachments are ordinary non-Markdown files next to notes
(`![[pic.png]]` is an embed, not a second note). A locked note is a
`MUNINN-NOTE-LOCK` ciphertext envelope, not readable Markdown, until it is
unlocked in Muninn. App settings live in `~/.config/muninn/`, not in the
vault.

Muninn already declined a built-in MCP server
([issue 114](https://github.com/raythurman2386/muninn/issues/114)): the
vault is a folder of files, so a local tool can read it directly. Any
Huginn tie-in should start from that fact, not from a new protocol.

Three shapes worth discussing:

1. **Vault as memory or notes context.** Point Huginn at a vault (or a
   subfolder), inject selected notes into the prompt (by tag, wikilink
   neighborhood, or search), and optionally write memories back as new
   `.md` files with flat frontmatter (`tags`, maybe a `source: huginn`
   key). This could sit beside, or eventually replace parts of, the
   existing `.huginn/MEMORY.md` file.
2. **Open a task from a note.** A note, or a card on a Muninn kanban
   board, becomes a headless or TUI task. A tag, a frontmatter key, or a
   dedicated lane could mark the work. Huginn might later write a short
   status or a link back onto that note.
3. **Write session summaries into the vault.** `--export` already writes a
   local Markdown/JSON bundle under `{workspace}/.huginn/exports/`. A
   variant could write a dated note into the vault, with wikilinks to
   related notes, so a day's work shows up in Muninn's graph.

Open questions: which vault, and how is the path configured? Which notes
are in scope on a given turn, so the prompt does not swallow the whole
folder? What happens if Huginn would write to a locked note? Does Huginn
need to understand wikilinks, or is "plain Markdown files in a folder"
enough? Is the workspace sandbox rooted at the git repo, the vault, or
both? Should writes be opt-in per session?

### (b) Scheduled jobs (candidate)

The idea is a cron-style trigger that wakes Huginn headless and runs a
task at a set time: a daily review, a reminder, a repo chore.

Two design options:

1. **A systemd user timer (or cron) plus `huginn --headless`.** The
   schedule lives outside the binary. A unit runs something like
   `huginn --headless -w /path/to/workspace -p "…"`. Logs go to the
   journal or a file the unit already knows about. This adds little or no
   harness code, stays in line with "one binary, no daemon," and is the
   better first experiment.
2. **A built-in scheduler.** A `[[jobs]]` table in `config.toml` (cron
   expression, workspace, prompt, provider, maybe a `--yolo` flag) and
   either `huginn schedule` as a long-running process or an in-process
   timer. This would be convenient, but it overlaps the existing non-goal
   "Background task pool / kill-task supervisor." If this shape is taken
   up, that non-goal needs an explicit revisit rather than a silent drop.
   Logging would probably live under `~/.huginn/jobs/` or still in
   journald.

Sandbox and trust: a timer runs as the user, with the same workspace
sandbox as a manual headless run. Putting `--yolo` or `--system` on a
timer is a large trust decision and should stay opt-in and obvious.
Credentials already on disk (`~/.grok/auth.json`, provider keys in env or
config) would be used the same way they are today. A job that can write
the workspace, or a vault, needs a clear record of what it did.

### (c) Multimodal image input (candidate)

Huginn's `ChatMessage` stores `content` as an optional string. The request
JSON has no image parts. There is no TUI path to paste a screenshot or
attach an image file to the model. `read_file` can turn office documents
into Markdown; that is not the same as sending pixels to a vision model.

The built-in providers all speak OpenAI-compatible `/v1/chat/completions`.
On the OpenAI-style wire format, vision models typically accept
`content` as an array of text and `image_url` parts (often a
`data:image/…;base64,…` URL). In principle:

- **OpenRouter** documents image parts for vision-capable models, including
  xAI Grok models routed through OpenRouter.
- **Ollama's** OpenAI-compatible endpoint accepts images for vision models
  that the local (or cloud) daemon actually serves.
- **Grok** 4.x models are vision-capable on xAI's own API. Huginn talks to
  the CLI chat proxy at `https://cli-chat-proxy.grok.com/v1`, not
  `api.x.ai`. This rewrite did not verify that the proxy accepts image
  parts.
- **OpenCode Go** was not checked for image input. Do not assume it.

Work to make this real would include a content-parts message type, a way
to paste or attach an image in the TUI (and maybe a path flag in
headless), token accounting, and session persistence for those parts.
Until that exists, pointing Huginn at a vision model still only sends
text.

### (d) Cleanup (candidates noticed while reading the code)

- `fetch_live_provider_models` still builds a `reqwest::blocking` client.
  The TUI, onboarding, and ACP call it from an async context. That is the
  same class of bug as the Grok token-refresh panic, even when a curated
  model list means the live fetch is not always on the hot path.
- The built-in OpenRouter `default_model` is still `x-ai/grok-4.5`, while
  0.7.1 says builtin grok and OpenRouter fallbacks start at `grok-4.7`.
  Worth aligning the default with the curated list, or documenting the
  difference on purpose.
- Two allowed `cargo audit` warnings remain: `chrono` 0.4.45
  (RUSTSEC-2026-0543, unmaintained) and `ttf-parser` 0.25.1
  (RUSTSEC-2026-0192, unmaintained).
- A few integration tests still assume the real `$HOME` when they detect
  a test runner, so a fully isolated `HOME` is not a clean `cargo test`
  today.
- Some pages under `docs/` may still lag the 0.7 rename or current flags.
  This rewrite covers README and this roadmap; the rest of `docs/` is a
  follow-up pass, not a claim that every page was re-verified.

---

## Non-goals (explicit, YAGNI for a mini harness)

These are real grok-build features but would bloat Huginn past "mini". The
workspace split does not add them.

- In-tree CDP / Browser Use
- MCP marketplace (stdio MCP is supported; no catalog/UI)
- Full VM / container isolation (run Huginn inside a container yourself if
  you need it)
- NFS-safe SQLite journaling: Huginn is local-only
- sqlite-vec embeddings / MMR / dream consolidation: keyword recall covers
  the need
- Rhai workflow engine + deterministic journal: over-engineered for a
  per-turn agent
- Background task pool / kill-task supervisor: `spawn_blocking` + `/stop`
  covers the mini case. A built-in always-on job scheduler (Exploring (b)
  option 2) would bump into this; an external systemd timer would not.
- Full official `agent-client-protocol` crate: Huginn ships a thin v1
  stdio adapter (`huginn --acp`) with stdio MCP
- Large TUI redesign unless a checklist item requires a small split
- New protocols beyond fixing ACP if something is broken

Scheduled jobs and Muninn integration do not, by themselves, require
dropping a non-goal. Multimodal image input does not either. If a later
design needs an in-process background scheduler, call that out and revisit
the non-goal in the same change.

---

## Cross-cutting: performance budget

Every new tool and every phase must re-run the phase-timing live check:
`RUST_LOG=info` against a cloud model must show `pre_http_ms < 100` on a
reasonable history. If a phase regresses the hot path (per-turn
tokenization, map gen, memory scan), gate the new work behind the size
checks and re-profile. Grok-build's own sampler reuses one pooled client;
Huginn's per-`Agent` client is already correct (one per turn, never
per-iteration).

## Execution order and gating

1. Do checklist or candidate items on purpose, one at a time. Each should
   be independently committable and testable.
2. After each item: `cargo test` + clippy + fmt, then a **live run**
   against a model you actually use.
3. Update this file when an item ships or is dropped, and keep the
   non-goals honest if a new design conflicts with one of them.
