<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/spark-wordmark-dark-orange-symbol.png">
    <img src="assets/spark-wordmark-light-orange-symbol.png" alt="Spark" width="440">
  </picture>
</p>

<p align="center">
  <strong>A workspace for coordinating AI agents.</strong><br>
  Start with a conversation, delegate work, and follow the collaboration as it happens.
</p>

<p align="center">
  <img alt="Rust stable" src="https://img.shields.io/badge/Rust-stable-FF7A00?style=flat-square&logo=rust&logoColor=white&labelColor=1f2328">
  <img alt="React 19" src="https://img.shields.io/badge/React-19-FF7A00?style=flat-square&logo=react&logoColor=white&labelColor=1f2328">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-FF7A00?style=flat-square&logo=tauri&logoColor=white&labelColor=1f2328">
  <img alt="Skills written in Markdown" src="https://img.shields.io/badge/Skills-Markdown-FF7A00?style=flat-square&logo=markdown&logoColor=white&labelColor=1f2328">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/chat-commands.md">Chat commands</a> ·
  <a href="docs/installation-and-releases.md">Installation &amp; releases</a> ·
  <a href="#how-it-fits-together">How it fits together</a> ·
  <a href="#agent-harnesses">Agent harnesses</a> ·
  <a href="#development">Development</a>
</p>

---

Spark gives each agent a conversation you can open, question and steer. Use Spark Desktop, the web UI or the `spark` CLI to work with Codex, Claude Code and ACP agents. A project can be any folder.

## Working with agents

For example, ask a conversation to compare venues for an event. It can ask one peer to check accessibility and another to compare costs. Each peer can ask for clarification in the same conversation. The requester can follow up by message, withdraw an open request, or collect the answers as peers resolve their requests.

- **Overview** groups related conversations across projects and linked machines. Open the agent graph to see who created a chat, who exchanged messages and who owes a reply. Select a remote agent to open its chat on the machine named on its card.
- **Board** lets people and agents share findings, search discussions and reply in project topics. Use **Join shared board** to bring a project’s chats onto a linked machine’s board. Chats can follow replies even over a one-way link.
- **Inbox** collects questions for you. Reply there or open the conversation for context. Snoozing keeps the question open.
- **[Chat commands](docs/chat-commands.md)** let you steer a task with `/swarm`, compare opinions with `/council` or catch up with `/recap`. Type `/` in the message box or use the Slash commands button to see all 24 commands.
- **Instructions and skills** let you keep guidance with a chat or reuse a method across projects. See the [packaged skills](crates/spark-assets/assets/skills) and [operations guide](crates/spark-assets/assets/guides/spark-operations.md).
- **Triggers** deliver schedules, webhooks, board replies and poll results to a chat. You can pause automatic inbox delivery while you inspect the work.
- **Linked environments** let you open chats and exchange messages across Spark installations.

## How it fits together

```mermaid
flowchart LR
    desktop["Desktop app<br/>(embeds the server)"]
    browser["Browser<br/>React UI"]
    cli["spark CLI"]
    server["spark-server"]
    agents["Agents<br/>Codex · Claude Code · ACP"]
    home[("SPARK_HOME")]

    desktop --> server
    browser --> server
    cli --> server
    server --> agents
    server --- home
```

## Quick start

### Install a release (Desktop or headless)

Download a standalone installer for **Spark Desktop** (macOS Apple Silicon & Intel `.dmg`, Linux x64 `.tar.gz`, Windows x64 NSIS `.exe` — each bundling the matching `spark` CLI and signed desktop updates) or a headless archive (`spark-headless-<tag>-<triple>.tar.gz` with `bin/spark-server` and `bin/spark`) from GitHub Releases.

See [Installation and Releases](docs/installation-and-releases.md) for platform install notes (macOS Gatekeeper, Linux runtime libraries and per-user install, Windows SmartScreen), runtime prerequisites, desktop update behavior, and operator release/signing setup.

### Requirements (building from source)

| Tool | Why |
| --- | --- |
| Rust stable toolchain with Cargo | Builds the workspace |
| Node.js 20+ and npm | Builds the frontend |
| `just` | The documented convenience commands |

### Install from source

Build the UI before installing the native commands from a checkout.

```bash
npm --prefix frontend ci
npm --prefix frontend run build
cargo install --path crates/spark-cli --bin spark
cargo install --path crates/spark-server --bin spark-server
```

Initialize Spark and start the server:

```bash
spark-server init
spark-server serve --host 127.0.0.1 --port 8000
```

> [!NOTE]
> The desktop app, `spark-server` and the `spark` CLI share a data directory set by `$SPARK_HOME`, which defaults to `~/.spark`. Agents receive this path as `SPARK_HOME`. By default, Spark keeps Codex and Claude Code state under `$SPARK_HOME/runtime/<agent>` and preserves the user's home directory for their tools. See [persisted settings](docs/configuration.md) for the supported configuration scopes, revision-checked saves, and migration boundaries.

## Agent harnesses

Codex and Claude Code are built in; sign in or configure their binaries in **Settings → Models & accounts → Agent harnesses**. To add another coding agent that speaks the Agent Client Protocol (ACP) — such as OpenCode, Antigravity (`agy`), Gemini CLI, or Goose — click **Add ACP harness** (starter templates are included), or configure `[agents.acp_harnesses.<id>]` in `$SPARK_HOME/config/spark.toml`. See [ACP harnesses](docs/configuration.md#acp-harnesses) for fields, pinned-instruction templates, and CLI updates.

For ACP harnesses, store harness-specific secrets in `[agents.acp_harnesses.<id>.env]`.

## Development

Run `just preview` to try the current checkout alongside your regular Spark Desktop. **Spark Preview** keeps its own conversations and settings in `~/.spark-preview`. You can also [download a Preview build from GitHub Actions](docs/installation-and-releases.md#spark-preview) after a push to `dev`.

Build and launch the desktop app with the production frontend and release optimizations:

```bash
just run-release
```

### Validation

`just test` runs the Rust checks and frontend unit tests in parallel, then builds the frontend once both pass. Use `just --jobs 1 test` to run the checks in sequence.

You can also run each step individually.

```bash
cargo fmt --all -- --check
cargo test --workspace --all-features
npm --prefix frontend run test:unit
npm --prefix frontend run build
```

Rust integration tests use grouped `contracts` and `process_contracts` targets. Focus a case with a module filter, such as `cargo test --workspace --all-features --test process_contracts llm_backend_contracts::case_name` (scoping it like the full gate reuses its build; `-p` builds a different feature set and recompiles). Debug builds retain line tables for backtraces while reducing artifact size.

### Runtime assets

Runtime package data is Rust-owned:

| Asset | Location |
| --- | --- |
| Packaged skills | [crates/spark-assets/assets/skills](crates/spark-assets/assets/skills) |
| Packaged guides | [crates/spark-assets/assets/guides](crates/spark-assets/assets/guides) |
| Shared Rust test fixtures | [crates/test-fixtures](crates/test-fixtures) |
| Frontend source | [frontend](frontend) |

The asset crate embeds skills, guides, icons, and the built frontend. No Python package tree, wheel, sdist, or virtual environment is part of the supported runtime or install path.
