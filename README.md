# Huginn

Formerly `raven`, renamed to Huginn in 0.7.0.

My opinionated, personal coding-agent harness. A single Rust binary for
Linux (x86_64, aarch64) and Raspberry Pi, speaking plain OpenAI-compatible
`/v1/chat/completions` to whatever model endpoint I point it at. The
default provider is Grok (a Grok Build subscription after `huginn login`).
It also talks to local Ollama, Ollama Cloud, OpenRouter, OpenCode Go, or
any other OpenAI-compatible `/v1` endpoint you add in config.

Modern harnesses are getting bloated: managed auth layers, plugin
marketplaces, personality files, and telemetry that not everyone really
trusts. I didn't want any of that. I wanted to build and learn a harness
end-to-end, the agent loop, streaming, context compaction, sandboxing,
TUI, session persistence, and then work through each issue as it comes
up in real use. Huginn is that project. When something breaks, the fix
is mine to make.

<p align="center">
  <img src="assets/huginn-screenshot.png" alt="Huginn TUI, agent turn streaming in the terminal" width="720">
</p>

---

## Where it stands

I use huginn as my daily harness for the majority of real work:

- **TUI** (`huginn`): terminal driver, streaming output, slash commands,
  the model picker, permission gates, plan mode
- **Editor agent** (`huginn --acp`): ACP over stdio as an external agent
  in [Zed](https://zed.dev) and
  [Hearth](https://github.com/raythurman2386/hearth), with provider/model
  switching from the editor's picker
- **Headless** (`huginn -p "…"`): scripted or CI tasks, and as the
  backend other agents drive for debugging
- **System scope** (`huginn --system`): the same harness pointed at the
  whole machine for OS administration (Omarchy desktop management), with
  tiered shell confirmations

I still reach for other harnesses when one fits a job better, but the
loop of daily work (edit, test, fix, commit) I trust to huginn. It got
there the honest way: I set the models I want to use, leave it alone
until it fails at something, then fix that thing in the harness instead
of working around it.

**MCP:** stdio only, opt-in. Configure servers in `config.toml`
(`[mcp.servers.<name>]`) or let an ACP editor forward them on
`session/new`. Tools show up as `{name}__{tool}`. No marketplace, no
HTTP/SSE transport.

The latest release tag is **0.7.2**. That release is signed: the GitHub
Release includes `checksums.txt.sig`, so the install script and
`huginn self update` accept it (see Install). 0.7.1 added the model
picker. 0.7.0 was the rename from Raven. There is no `raven` alias, no
`RAVEN_*` fallback, and no automatic move of `~/.raven`. If you are
coming from 0.6.x, install 0.7.2 or build from source. The Ed25519
signing key is the same one as before.

---

## Install

**Linux / Raspberry Pi:** current prebuilt releases are
`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` only (a
64-bit Pi is aarch64). There is no armv7 (32-bit ARM) release binary;
that target is source-only, if it builds. macOS code paths still compile
(rlimits-only confinement) but there are no release builds for it.

```bash
# Signed install of 0.7.2. The script is bash; pipe to bash, not sh.
# Pass flags after -s -- when piping. Prefer a pinned version over a bare latest pipe.
curl -fsSL https://raw.githubusercontent.com/raythurman2386/huginn/master/install.sh | bash -s -- --version 0.7.2
```

The script detects your platform, downloads the named (or latest)
prebuilt binary from GitHub Releases, verifies the SHA-256 checksum
against a `checksums.txt` manifest that must be signed with a pinned
Ed25519 key, and installs to `~/.cargo/bin`. A missing checksum, a
missing signature, or a bad signature refuses the install.

The current latest tag is 0.7.2, and that GitHub Release is signed.
Prefer a pinned install (`--version 0.7.2`) over a bare `curl … | bash`
with no version, so a newer unsigned or broken "latest" tag cannot
surprise you. Do not pipe the script to `sh`: on Debian, Ubuntu, and
Raspberry Pi OS, `sh` is dash, and a `curl … | sh` pipe fails during
option parsing (`[[: not found`) instead of checking the signature.

Script options: `--version VERSION` (a specific release, default
latest), `--to DIR` (install directory, default `~/.cargo/bin`),
`--url URL` (artifact base URL, same as `HUGINN_RELEASE_BASE_URL`), and
`--force` (overwrite an existing binary without prompting).

Build from source with `cargo build --release` or
`cargo install --path .` (MSRV is Rust 1.88 in `Cargo.toml`; CI and local
development pin Rust 1.97 in `rust-toolchain.toml`).

To update a binary that is already installed:

```bash
huginn self update --version 0.7.2   # or v0.7.2; pinned signed release
huginn self update --rollback        # restore the previous binary from the .old backup
# huginn self update                 # latest; currently 0.7.2, which is signed
```

Self-update uses the same signature and checksum checks, in-process,
against the public key embedded in the binary (`huginn-signing-key.pub`).
Huginn never checks for updates on its own.

---

## Auth and providers

The default provider name is `grok`. Built-in presets:

| Name | Default model | Endpoint | Auth |
|---|---|---|---|
| `grok` | `grok-4.7` | `https://cli-chat-proxy.grok.com/v1` (not `api.x.ai`) | Grok Build session in `~/.grok/auth.json` |
| `openrouter` | `x-ai/grok-4.5` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` |
| `ollama` | `glm-5.3-flash:cloud` | `http://localhost:11434/v1` | `OLLAMA_API_KEY` when the host needs one |
| `opencode-go` | `deepseek-v4-flash` | `https://opencode.ai/zen/go/v1` | `OPENCODE_GO_API_KEY` |

An unknown `--provider` name falls back to the built-in `ollama` preset
with a warning, rather than refusing to start.

**Grok.** Run `huginn login` (it runs `grok login`) or `grok login`
yourself, then start huginn. Huginn reuses that SpaceXAI OIDC session.
The credential file is resolved in this order: `HUGINN_GROK_AUTH`, then
`$GROK_HOME/auth.json`, then `~/.grok/auth.json`. You can override the
proxy with `HUGINN_GROK_PROXY_BASE_URL` or `GROK_CLI_CHAT_PROXY_BASE_URL`,
or with `[providers.grok] base_url` in config. The `x-grok-client-version`
header follows `grok --version` when that version is at least `1.0.13`,
and otherwise uses `1.0.13`. `HUGINN_GROK_CLIENT_VERSION` overrides it.

**Other providers.** Set the provider-scoped env var, or `HUGINN_API_KEY`
as a universal override, or a literal `api_key` in the provider table
(once a literal `api_key` is in TOML, it wins for that provider; prefer
env vars so secrets stay out of the file). Add any other OpenAI-compatible
endpoint as `[providers.<name>]` in config. See
[docs/example.config.toml](docs/example.config.toml) and
[docs/configuration.md](docs/configuration.md).

On first run, if stdin is a TTY, there is no config yet, and you did
not pass `--model`, `--provider`, or `HUGINN_PROVIDER`, Huginn walks
you through provider and model selection. `--headless` and `--yolo` are
not special-cased; they can still start the wizard on a TTY with no
config. `--acp` and CI usually skip it because stdin is not a TTY.

### Model picker

In the TUI, Alt+M, or `/model` or `/provider` with no arguments, opens
one filterable list of every known provider's models. Arrow keys move,
typing filters, Enter applies the highlighted provider and model
together. Esc closes it. A permission, question, or plan prompt closes
the picker and keeps Enter and Esc for that prompt.

`/model <name>` switches the model on the current provider.
`/model openrouter/x-ai/grok-4.7` switches both when the prefix is a
known provider; any other slash stays a model id on the current
provider. `/provider <name>` switches the provider (and adopts that
provider's default model unless you also pass a model).

A `[providers.<name>].models` list with a real id is what `/model`
completion and the ACP model picker use. An empty list, or a workspace
overlay that is only blank strings, keeps the list underneath it. When
no curated list is set, Huginn may also ask the provider's `/models`
endpoint.

`--model` / `-m` and `--provider` override the active choice for one
CLI invocation.

---

## Quick start

```bash
# Interactive TUI (default when no task is given)
huginn

# One-shot tasks. Quotes are required for multi-word tasks:
# `huginn add a test` only captures "add". Use quotes or -p.
huginn -p "Explain the structure of this repository"
huginn "Add a README and .gitignore"

# Agent mode (default): full tools immediately, no plan step
huginn -p "Fix the failing tests"

# Plan mode: propose, approve, then execute
huginn --mode plan -p "Refactor utils"

# Skip confirmations and imply --mode agent. An explicit --mode wins.
huginn --yolo -p "Write unit tests for auth"

# Pick a provider / model for this session
huginn --provider openrouter -m x-ai/grok-4.5 -p "Task"
huginn --provider grok -p "Task"

# Sign in for the default grok provider
huginn login

# Continue a previous session
huginn --resume
huginn --resume <id>
huginn --list-sessions
huginn --export
huginn --export <id>
```

### In the editor (Zed / Hearth)

Huginn speaks Agent Client Protocol v1 over stdio (`huginn --acp`), so it
runs as an external agent inside [Zed](https://zed.dev) and
[Hearth](https://github.com/raythurman2386/hearth). It advertises a
`model` session config option listing every configured provider's
models, so you can switch from the editor's model selector. See
[docs/zed_connection.md](docs/zed_connection.md).

---

## Commands and flags

Verified against `huginn --help`, `huginn login --help`, and
`huginn self update --help`. If a flag is not in this list, Huginn does
not have it.

**Subcommands**

| Command | What it does |
|---|---|
| `huginn login` | Sign in through Grok Build (`grok login`) so the `grok` provider can use the subscription |
| `huginn self update` | Download, verify, and install the latest (or a pinned) release |
| `huginn self update --version <VERSION>` | Pin a release (`0.7.2` or `v0.7.2`). The current latest tag, 0.7.2, is signed |
| `huginn self update --rollback` | Restore the previous binary from the `.old` backup |
| `huginn help` | Print this help, or help for a subcommand |

**Arguments and options**

| Flag | What it does |
|---|---|
| `[TASK]...` | Positional task, joined with spaces. Only the first word is captured when unquoted. Use quotes or `-p`. |
| `-p, --prompt <PROMPT>` | Task prompt, alternative to positional args |
| `-m, --model <MODEL>` | Model name for this session, overrides the provider's default |
| `--effort <EFFORT>` | Reasoning effort for models that accept it: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`. Env: `HUGINN_REASONING_EFFORT` |
| `--provider <PROVIDER>` | Named provider (for example `grok`, `ollama`, `openrouter`). Env: `HUGINN_PROVIDER` |
| `-w, --workspace <WORKSPACE>` | Working directory |
| `--mode <MODE>` | `agent` (default), `plan`, or `chat` |
| `--theme <THEME>` | Color theme (built-in: `ravenwood`, `nord`, `dracula`, `solarized-dark`; `omarchy` follows the desktop palette when present) |
| `--yolo` | Skip all confirmations and imply `--mode agent`. An explicit `--mode` overrides that implied agent mode |
| `--system` | System-administration scope: sandbox rooted at `/` and a system OS-administration prompt. `confirm_shell` stays on unless `--yolo` is also passed. `--system --yolo` is accepted as explicit autonomy. Incompatible with `--acp`, `--parallel`, and `--workspace` |
| `--tui` | Force the TUI |
| `--headless` | Force headless even with no task (still requires a prompt unless you are listing or exporting sessions) |
| `--parallel <PARALLEL>...` | Run multiple focused sub-agents in parallel |
| `--rules <RULES>` | Append extra rules to the system prompt for this session |
| `--context-window <CONTEXT_WINDOW>` | Override the model context window in tokens. Env: `HUGINN_CONTEXT_WINDOW` (legacy: `OG_CONTEXT_WINDOW`) |
| `--compact-threshold <COMPACT_THRESHOLD>` | Fraction of the context window at which compaction triggers (0.0 to 1.0, default 0.75). Env: `HUGINN_COMPACT_THRESHOLD` (legacy: `OG_COMPACT_THRESHOLD`) |
| `--no-stream` | Disable streaming; use a single non-streaming request |
| `--no-verify` | Disable the enforced verification gate (the agent must run tests after edits) |
| `--resume [<RESUME>]` | Resume the most recent session, or a specific session by ID |
| `--list-sessions` | List saved sessions for this workspace |
| `--export [<EXPORT>]` | Export a session as a local Markdown/JSON bundle and exit. With no ID, exports the most recent session. Writes to `{workspace}/.huginn/exports/{id}/` unless `--export-dir` is set |
| `--export-dir <EXPORT_DIR>` | Destination directory for `--export` |
| `--acp` | Speak Agent Client Protocol v1 on stdin/stdout |
| `-h, --help` | Print help |
| `-V, --version` | Print version |

### TUI slash commands and keys

Slash commands, from the TUI registry (`/help` lists them):

| Command | Aliases | What it does |
|---|---|---|
| `/help [command]` | `/h`, `/?` | Show help, or details for one command |
| `/new` | `/n` | Save the current session and start a fresh one |
| `/clear` | `/c` | Clear the on-screen log (history is preserved) |
| `/stop` | `/s` | Interrupt the running task |
| `/model [name \| provider/model]` | `/m` | Open the picker, or switch model (and maybe provider) |
| `/provider [name]` | `/p` | Switch provider, or open the model picker |
| `/effort [level]` | `/e` | Set Grok reasoning effort |
| `/quit` | `/q`, `/exit` | Quit Huginn |
| `/theme [name]` | `/t` | Switch theme, or list themes |
| `/export [dir]` | `/x` | Export this session as a local Markdown/JSON bundle |
| `/retry` | `/r` | Re-run the last user prompt after a failed turn |
| `/loop [N]` | | Show or set the max iteration budget |
| `/steer <message>` | | Redirect the running agent; restarts the turn with your direction appended |
| `/cleanup <days> [--yes]` | `/purge` | Prune sessions older than N days (dry-run unless confirmed) |

Useful keys (not a complete map): Alt+M opens the model picker. Shift+Tab
cycles mode (agent / plan / chat) when idle and no completion popup is
open, or moves to the previous completion candidate when one is. Up/Down
on an empty input recalls previous prompts; while a completion list is
open they move the highlight. Ctrl+C interrupts a running turn; when idle,
press it again to quit. Esc is the same for the quit confirm. Ctrl+N starts
a new session.

---

## Config and paths

Precedence, highest first: CLI flag, then environment variables (a
`.env` file fills in vars that are not already set; it does not
override them), then workspace `{workspace}/.huginn/config.toml`, then
global `~/.huginn/config.toml`, then built-in defaults.

`HUGINN_` is the env prefix (`HUGINN_PROVIDER`, `HUGINN_API_KEY`,
`HUGINN_CONTEXT_WINDOW`, `HUGINN_REASONING_EFFORT`, `HUGINN_MAX_ITER`
for the per-run iteration budget, default 60, and others documented in
[docs/configuration.md](docs/configuration.md)). The legacy names
`OG_CONTEXT_WINDOW`, `OG_COMPACT_THRESHOLD`, and `OG_MAX_ITER` are
still read as fallbacks when the `HUGINN_` var is unset. There is no
`--max-iterations` flag; set `HUGINN_MAX_ITER` or `max_iterations` in
config.

Opt-in token-efficiency flags (all off by default; config keys win over
their env vars): `lean_prompt` (`HUGINN_LEAN_PROMPT`), `tool_offload`
(`HUGINN_TOOL_OFFLOAD` — advertises only the core tool set plus
`tool_schema` for loading offloaded tool schemas on demand),
`sparse_line_numbers` (`HUGINN_SPARSE_LINES`), `short_compact`
(`HUGINN_SHORT_COMPACT`), and `subagent_handoff`
(`HUGINN_SUBAGENT_HANDOFF`). See
[docs/configuration.md](docs/configuration.md#efficiency-flags).

**Global (`~/.huginn/`)**

- `config.toml`: default providers, theme, and other settings
- `.env`: optional local secrets; not overwritten onto vars already in
  the environment
- `huginn.log`: log file
- `skills/`, `plugins/`: user-level skills and Agent Plugins packages
- `system/`: sessions and memory when you run with `--system`
- `signing/`: maintainer signing material for release scripts, not
  something a normal install has to touch

**Workspace (`{workspace}/.huginn/`)**

- `config.toml`: workspace overlays
- `sessions/`: JSONL transcripts (`messages.jsonl`, `summary.json`),
  plus `debug-events.jsonl` and `last.patch`
- `MEMORY.md`: plain Markdown project memory. Up to 8,000 characters
  or 100 lines (whichever comes first) is injected into the system
  prompt. Under `lean_prompt`, or a docs/verify-oriented task, that
  budget is 3,500 characters or 50 lines. The `memory_update` tool can
  append to it. Open it, edit it, or delete it.
- `exports/`: default destination for `--export` / `/export`
- `tmp/`: sandbox `TMPDIR`
- `skills/`, `plugins/`: workspace-level skills and plugins

Grok session credentials live under `~/.grok/` (or the path described
above), not under `~/.huginn/`.

---

## Sandbox and trust

Huginn is built to work on your machine without a hidden phone-home, but
it is still an agent with a shell. Treat `--yolo` as "I mean it."

On Linux, tools that touch the filesystem are confined to the workspace
with `openat2` / `RESOLVE_BENEATH` where available, plus Landlock
(read-write under the workspace, read-only for a short list of system
paths and `$HOME`). `TMPDIR` is pinned under `{workspace}/.huginn/tmp`.
A seccomp filter blocks `AF_INET` / `AF_INET6` sockets for most
subprocesses; sanctioned test runners are exempted. Resource limits
apply on Linux and macOS. The shell tool uses a denylist, an allowlist,
and direct-exec for safe single-binary commands. Some patterns never
run, even under `--yolo`. `confirm_shell` is the interactive gate. It
stays on in `--system` unless you also pass `--yolo`. `--system --yolo`
is accepted as explicit autonomy: the sandbox is still rooted at `/`,
and shell confirmations are off. `--system` is incompatible with
`--acp`, `--parallel`, and `--workspace`.

The harness never auto-commits. Dirty work stays in the working tree
for you to review. Sub-agents can use a git worktree and apply a patch
back; you still own the commit.

This is not a VM. If you need that, run Huginn inside a container
yourself. The threat model is in [docs/security.md](docs/security.md).

---

## Headless mode

`huginn -p "…"` (or a quoted positional task) runs one task without the
TUI and exits. `--headless` forces that path even when you might
otherwise land in the TUI.

`--headless` with no prompt is a usage error
(`No task provided. Pass a prompt or run without args for TUI.`).
`--list-sessions`, `--export`, and `--acp` are the exceptions that are
valid without a prompt. `huginn login` and `huginn self update` are
subcommands and also run without a task.

Useful companions: `--yolo`, `--no-stream`, `--no-verify`, `--workspace`,
`--provider`, `--model`, `--resume`, `--parallel`, `--rules`. Output
goes to the terminal. Sessions are still written under
`.huginn/sessions/`.

---

## Release and signing verification

Release artifacts are named `huginn-{version}-{triple}` and
`huginn-{version}-{triple}.tar.gz`, with `huginn` inside the archive,
listed in `checksums.txt`. The signature file is `checksums.txt.sig`.
The pinned public key file in the repo is `huginn-signing-key.pub`.

The install script and `huginn self update` both:

1. Download `checksums.txt` and `checksums.txt.sig` from the GitHub
   Release.
2. Verify the signature against the pinned Ed25519 public key (the
   script uses `openssl pkeyutl -verify -rawin`; self-update does the
   same check in-process with `ring`).
3. Check that the artifact's SHA-256 matches the signed manifest.
4. Refuse the install or update if any of those steps fail.

The v0.7.2 GitHub Release includes `checksums.txt`, `checksums.txt.sig`,
and the x86_64 and aarch64 binaries. Those four steps succeed for 0.7.2,
for 0.7.1, for 0.7.0, and for "latest" while the latest tag is signed. A
release without `checksums.txt.sig` is refused; the install script will
not skip that check.

You can do the same checks by hand after downloading `checksums.txt`,
`checksums.txt.sig`, and the artifact from a signed release, plus
`huginn-signing-key.pub` from the repo:

```bash
openssl pkeyutl -verify -rawin \
  -in checksums.txt \
  -sigfile checksums.txt.sig \
  -pubin -inkey huginn-signing-key.pub
sha256sum -c --ignore-missing checksums.txt
```

`HUGINN_SIGNING_PUBLIC_KEY` can override the embedded key for
self-update, which is a test hook, not something a normal install
needs. `HUGINN_RELEASE_BASE_URL` (or `install.sh --url`) can point the
installer and the updater at a different release base. Maintainer
signing scripts default to `~/.huginn/signing` and are not part of a
user install.

---

## What talks to the network

Huginn does not phone home, and it does not check for updates unless you
run `huginn self update` or the install script. Session state stays in
plain files on your disk. Outbound traffic, when it happens, is:

1. Inference requests to the configured provider base URL
   (`/v1/chat/completions`, and sometimes `/models` or an Ollama
   `/api/show` when inferring a context window).
2. Optional `web_search` (DuckDuckGo by default, or a self-hosted
   SearXNG instance) and `web_fetch`.
3. Grok token refresh, when the `grok` provider is in use and the
   session in `~/.grok/auth.json` is near expiry, to
   `{oidc_issuer}/oauth2/token` (default issuer `https://auth.x.ai`).
4. Explicit self-update or install-script downloads from GitHub
   Releases.

If you want to read the code, start at `crates/huginn-agent/src/stream.rs`,
`crates/huginn-tools/src/web.rs`, `crates/huginn-config/src/grok_auth.rs`,
and `src/update.rs`.

---

## What's in the harness

| In the harness | Deliberately not in it |
|---|---|
| Streaming agent loop (OpenAI-compatible `/v1/chat/completions`) | MCP marketplace / HTTP+SSE MCP transports |
| 24 tools: `list_dir`, `read_file`, `search_replace`, `write_file`, `grep`, `run_shell`, `search_code`, `todo_write`, `goal_set`, `delegate_task`, `think`, `memory_update`, `memory_search`, `git_status`, `git_diff`, `git_log`, `apply_patch`, `run_tests`, `run_lint`, `ask_user`, `web_search`, `web_fetch`, `skill_search`, `skill_load` | Telemetry / usage tracking / phone-home |
| Document extraction (`read_file` to Markdown via `anydoc`) | Personality / "soul file". It's an agent loop, not a character |
| Workspace sandbox (path confinement, Landlock, seccomp, rlimits, dangerous-command filter) | Plugin marketplace / managed auth layer |
| Git worktree isolation for sub-agents | GUI / web frontend |
| Plan mode, skills, repo map, compaction, JSONL sessions | Cloud sync of sessions. State stays on your disk |
| ACP v1 stdio and stdio MCP | Windows / macOS release targets. Linux and Pi are the whole surface |
| ratatui TUI, model picker, and headless CLI | Multi-model routing. One model per turn, switched explicitly |

What's next (Muninn ties, scheduled jobs, multimodal input, and cleanup)
is sketched as candidates in [ROADMAP.md](ROADMAP.md), not as a promise.

---

## Documentation

| Guide | Audience | Contents |
|---|---|---|
| [ROADMAP.md](ROADMAP.md) | Users + contributors | What has shipped, open gates, and exploring ideas |
| [CHANGELOG.md](CHANGELOG.md) | Users | Release history |
| [docs/usage.md](docs/usage.md) | Users | Day-to-day workflows, plan mode, parallel sub-agents |
| [docs/configuration.md](docs/configuration.md) | Users | Config, env vars, providers, API keys, AGENTS.md |
| [docs/example.config.toml](docs/example.config.toml) | Users | Fully-commented reference config |
| [docs/zed_connection.md](docs/zed_connection.md) | Users | Connect Huginn to Zed / Hearth via ACP |
| [docs/omarchy.md](docs/omarchy.md) | Users (Omarchy Linux) | Default agent + Agents bar panel integration |
| [docs/troubleshooting.md](docs/troubleshooting.md) | Users | Common failure modes (streams, sandbox, ACP) |
| [docs/tools.md](docs/tools.md) | Users + contributors | Tool contracts, parameters, sandbox rules |
| [docs/security.md](docs/security.md) | Security reviewers | Threat model, defense layers, platform caveats |
| [docs/architecture.md](docs/architecture.md) | Contributors | Design, agent loop, compaction, sandbox |
| [docs/contributing.md](docs/contributing.md) | Contributors | Build, style, how to add a tool or event |
| [docs/testing.md](docs/testing.md) | Contributors | Test structure, coverage, mutation testing |

See also the [docs index](docs/README.md).

---

## Project layout

```
crates/
  huginn-proto/      # Messages, events, errors, plan types, TodoItem, Goal
  huginn-tokenizer/  # Pure-Rust token counter (no vocab file)
  huginn-config/     # Layered config.toml, provider presets, onboarding, Grok auth
  huginn-persist/    # JSONL sessions, session-scoped goal/todos, memory
  huginn-sandbox/    # Path confinement, Landlock/seccomp/rlimits
  huginn-tools/      # Tool implementations, git, patch, web, skills, repomap, MCP
  huginn-agent/      # Streaming loop, compaction, parallel sub-agents
  huginn-tui/        # ratatui TUI, markdown, slash commands, model picker
  huginn-acp/        # Agent Client Protocol v1 stdio adapter
  huginn-testutil/   # outer_sandbox_restrictive, home_env_lock
src/
  main.rs            # clap CLI, one binary named huginn
  runner.rs          # Headless runner
  update.rs          # Signed self-update (`huginn self update`)
evals/               # Agent evaluation suite
docs/                # Documentation
```

---

## License

MIT
