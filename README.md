<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/spark-wordmark-dark-orange-symbol.png">
    <img src="assets/spark-wordmark-light-orange-symbol.png" alt="Spark" width="440">
  </picture>
</p>

<p align="center">
  <strong>A workspace workbench for AI-assisted software delivery.</strong><br>
  Talk through the work, launch a flow, and let agents design, implement and review the change.
</p>

<p align="center">
  <img alt="Rust stable" src="https://img.shields.io/badge/Rust-stable-FF7A00?style=flat-square&logo=rust&logoColor=white&labelColor=1f2328">
  <img alt="React 19" src="https://img.shields.io/badge/React-19-FF7A00?style=flat-square&logo=react&logoColor=white&labelColor=1f2328">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-FF7A00?style=flat-square&logo=tauri&logoColor=white&labelColor=1f2328">
  <img alt="Flows written in Markdown" src="https://img.shields.io/badge/Flows-Markdown-FF7A00?style=flat-square&logo=markdown&logoColor=white&labelColor=1f2328">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/installation-and-releases.md">Installation &amp; releases</a> ·
  <a href="#how-it-fits-together">How it fits together</a> ·
  <a href="#agent-harnesses">Agent harnesses</a> ·
  <a href="#development">Development</a> ·
  <a href="docs/first-flow-tutorial.md">First flow tutorial</a>
</p>

---

Spark is a Cargo-built workspace workbench for AI-assisted software delivery. It ships the public native command names `spark` and `spark-server`, serves a React UI, and runs markdown-authored flows through Rust crates.

## Highlights

<table>
  <tr>
    <td width="33%" valign="top">
      <h3>💬 Conversation first</h3>
      Work on a project by talking to an assistant that reads the repository and launches flows for you.
    </td>
    <td width="33%" valign="top">
      <h3>🧩 Flows are markdown</h3>
      A flow is a directory with one markdown file per node: agent tasks, parallel branches, subflows and human gates.
    </td>
    <td width="33%" valign="top">
      <h3>📚 Bundled library</h3>
      Ready-made flows, model profiles, guides, and portable skills ship with Spark. A project overrides flows and profiles from <code>.spark/definitions</code>.
    </td>
  </tr>
  <tr>
    <td width="33%" valign="top">
      <h3>🤖 Your agents, your models</h3>
      Built-in Codex and Claude Code harnesses, plus any coding agent that speaks the Agent Client Protocol (ACP).
    </td>
    <td width="33%" valign="top">
      <h3>🖥️ Three ways in</h3>
      A desktop app, a server with a React UI, and the <code>spark</code> CLI, all sharing one data directory.
    </td>
    <td width="33%" valign="top">
      <h3>🛰️ Beyond a single run</h3>
      Coordinate normal conversations with custom instructions, portable skills and triggers, and start conversations or deterministic flows on linked environments.
    </td>
  </tr>
</table>

<details>
<summary><strong>Bundled flows</strong></summary>

<br>

| Family | Flows |
| --- | --- |
| `software-development` · questions and decisions | `investigate-question` · `feasibility-study` · `verify-claims` · `evaluate` · `plan-implementation` · `critique-design` |
| `software-development` · changes and reviews | `design-change` · `focused-change` · `implement-change` · `review-change` · `merge-change` · `investigate-bug` · `audit-codebase` · `spec-implementation/implement-spec` · `hill-climb` · `run-retrospective` |
| `math-research` | `research-program` · `explore-conjecture` · `prove-refute` · `formalize-result` |
| `examples` | `simple-linear` · `implement-review-loop` · `human-review-loop` · `parallel-review` · `supervision` |

</details>

Use the workflow engine when you want deterministic multi-step execution, enforced human gates, and crash/retry/continue recovery. For open-ended or multi-run work, coordinate directly in normal conversations with optional custom instructions (`spark conversation instructions <handle> --message <text>`) and portable Markdown skills (`$SPARK_HOME/bundled/skills/<name>/SKILL.md`): **software-delivery**, **software-change**, **research-and-evaluation**, **bug-report**, and **audit-remediation** guide multi-run delivery; **delegate**, **catch-up**, **council**, **verify**, **triage**, and **takeover** guide multi-chat collaboration; and **coordinator** and **chief-of-staff** cover operating patterns.

## How it fits together

```mermaid
flowchart LR
    desktop["Desktop app<br/>(embeds the server)"]
    browser["Browser<br/>React UI"]
    cli["spark CLI"]
    server["spark-server"]
    engine["Flow engine"]
    agents["Coding agents<br/>Codex · Claude Code · ACP"]
    home[("SPARK_HOME")]

    desktop --> server
    browser --> server
    cli --> server
    server --> engine
    engine --> agents
    server --- home
```

## Quick start

### Install a release (Desktop or headless)

Download a standalone installer for **Spark Desktop** (macOS Apple Silicon & Intel `.dmg`, Linux x64 `.AppImage`, Windows x64 NSIS `.exe` — each bundling the matching `spark` CLI and signed desktop updates) or a headless archive (`spark-headless-<tag>-<triple>.tar.gz` with `bin/spark-server` and `bin/spark`) from GitHub Releases.

See [Installation and Releases](docs/installation-and-releases.md) for platform install notes (macOS Gatekeeper, Linux FUSE, Windows SmartScreen), runtime prerequisites, desktop update behavior, and operator release/signing setup.

### Requirements (building from source)

| Tool | Why |
| --- | --- |
| Rust stable toolchain with Cargo | Builds the workspace |
| Node.js 20+ and npm | Builds the frontend |
| `git` on `PATH` (Git for Windows on Windows) | Bundled flow tool nodes manage branches and worktrees |
| `jq` on `PATH` | Bundled flow tool nodes read and write JSON |
| `codex` CLI on `PATH` | Codex-backed handlers and project chat flows. Sign in from **Settings → Codex connection → Connect Codex** |
| `just` | The documented convenience commands |

### Install from source

Build and install the native commands from a checkout:

```bash
cargo install --path crates/spark-cli --bin spark
cargo install --path crates/spark-server --bin spark-server
```

Initialize Spark and start the server:

```bash
spark-server init
spark-server serve --host 127.0.0.1 --port 8000
```

> [!NOTE]
> Every Spark process (the desktop app, `spark-server` and the `spark` CLI) uses one data directory: `$SPARK_HOME` when it is set, else `~/.spark`. Agents receive it as `SPARK_HOME` and keep their own homes under `$SPARK_HOME/runtime/<agent>`. See [persisted settings](docs/configuration.md) for the supported configuration scopes, revision-checked saves, and migration boundaries.

> [!TIP]
> New to flows? The [first flow tutorial](docs/first-flow-tutorial.md) walks through editing, validating and launching one.

## Agent harnesses

Codex and Claude Code are built in; sign in or configure their binaries in **Settings → Models & accounts → Agent harnesses**. To add another coding agent that speaks the Agent Client Protocol (ACP) — such as OpenCode, Antigravity (`agy`), Gemini CLI, or Goose — click **Add ACP harness** (starter templates are included), or configure `[agents.acp_harnesses.<id>]` in `$SPARK_HOME/config/spark.toml`. See [ACP harnesses](docs/configuration.md#acp-harnesses) for fields, pinned-instruction templates, and CLI updates.

For ACP harnesses, store harness-specific secrets in `[agents.acp_harnesses.<id>.env]`.

## Development

Build and launch the desktop app with the production frontend and release optimizations:

```bash
just run-release
```

### Validation

The default repository gate is:

```bash
cargo fmt --all -- --check
cargo test --workspace --all-features
npm --prefix frontend run test:unit
npm --prefix frontend run build
```

`just test` runs the full cutover validation gate: Rust formatting, Cargo tests, frontend unit tests, and the frontend production build.

Rust integration tests use grouped `contracts` and `process_contracts` targets. Focus a case with a module filter, such as `cargo test --workspace --all-features --test process_contracts llm_backend_contracts::case_name` (scoping it like the full gate reuses its build; `-p` builds a different feature set and recompiles). Debug builds retain line tables for backtraces while reducing artifact size.

### Runtime assets

Runtime package data is Rust-owned:

| Asset | Location |
| --- | --- |
| Packaged flows | [crates/spark-assets/assets/flows](crates/spark-assets/assets/flows) |
| Packaged skills | [crates/spark-assets/assets/skills](crates/spark-assets/assets/skills) |
| Packaged guides | [crates/spark-assets/assets/guides](crates/spark-assets/assets/guides) |
| Shared Rust test fixtures | [crates/test-fixtures](crates/test-fixtures) |
| Frontend source | [frontend](frontend) |

The asset crate embeds authored flows, skills, guides, icons, and the built frontend. No Python package tree, wheel, sdist, or virtual environment is part of the supported runtime or install path.
