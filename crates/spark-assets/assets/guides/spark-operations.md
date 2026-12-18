# Spark Operations Guide

This guide is the packaged control-surface reference for agents operating Spark through its CLI and HTTP API.

Use it for launch, inspection, conversation, inbox, model, provider usage and connection, project, settings, human-gate, trigger, and linked environment tasks. OpenAPI remains the exhaustive schema source:

- Attractor: `/attractor/docs`, `/attractor/openapi.json`
- Workspace: `/workspace/docs`, `/workspace/openapi.json`

Control-surface contract:

- Inside the assistant runtime, the canonical Spark agent control surface is the `spark` CLI. Run `spark --help`, `spark <domain> --help`, or a subcommand's `--help` (such as `spark run start --help` or `spark conversation create --help`) for every command, its flags, and serde-verified JSON examples (including `--json`, `--context`, `--node-overrides`, `--answers`, and `--form` payloads); this guide explains when to use them.
- In a human source-checkout shell, run the same CLI commands through `cargo run -p spark-cli --bin spark --` before installing the binaries.
- Commands print the server's JSON payload; `--text` opts into a readable rendering where offered. A failure prints one JSON object on stderr with the error, the exit code (2 for usage, 3 for not found) and, for server errors, the target it called.
- The examples below use the assistant-runtime form (relying on ambient session environment variables) unless a detached, cross-project, or source-checkout example is called out explicitly.

## Choosing a surface

Within the user's authorization, honor their choice of how to work. Otherwise choose the simplest approach that fits the requested outcome, remaining uncertainty and stopping point. You can combine approaches, for example by developing a proposal in chat and asking a flow to critique it.

- **Direct chat** can handle substantial work, multi-step follow-through, and ongoing project responsibilities, particularly when collaboration or decisions made in the conversation matter to the outcome. Tailor a chat with local-owner custom instructions (`spark conversation instructions <handle> --message <text>`), read portable Markdown skills from `$SPARK_HOME/bundled/skills/<name>/SKILL.md`, and use triggers or scheduled wakeups for recurring or delayed checks.
- **Peer conversations and skills** coordinate independent work across normal chats with handles, tracked requests (`spark request create`), and bundled skills covering coordination (`delegate`, `catch-up`, `council`, `verify`, `triage`, `takeover`), multi-run software and research workflows (`bug-report`, `software-change`, `software-delivery`, `audit-remediation`, `research-and-evaluation`), and operating patterns (`coordinator`, `chief-of-staff`).
- **A single flow run** uses the workflow engine for deterministic multi-step execution, enforced human gates, isolated worktrees or reviews, and crash/retry/continue recovery. Inspect available flows with `spark flow list --text`, check inputs with `spark flow get <name> --inputs`, and launch with `spark run start`.
- **Linked environments** let you choose another machine for a conversation or flow run. Use `--environment` and the project path on that machine.


## Environment And Bootstrap

Installed or stable Spark instance:

```bash
spark-server init
spark-server serve --host 127.0.0.1 --port 8000
```

Source checkout workflow:

```bash
SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- init
SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- serve --port 8010
SPARK_API_BASE_URL=http://127.0.0.1:8010 cargo run -p spark-cli --bin spark -- flow list
```

Operational rules:

- From a source checkout, always set `SPARK_HOME` before `spark-server init` or `spark-server serve`.
- From a source checkout, always set `SPARK_API_BASE_URL` before `spark` commands that talk to a running server.
- `spark flow validate --dir <flow directory>` is local and does not require a running server.
- `SPARK_UI_DIR` overrides the served built UI directory when needed.

### Ambient Session Environment

Inside an agent session (chat or flow run), Spark pre-configures the environment so session-scoped flags default automatically:

- `SPARK_HOME` and `SPARK_API_BASE_URL`: the active Spark installation and server target.
- `SPARK_PROJECT_PATH`: default `--project` for project-scoped commands (`flow`, `run list`, `conversation list`, `conversation create`, `models`, `model-profile`, `trigger`, `settings get`, and detached `run start`), and the default `<PATH>` for `project metadata`.
- `SPARK_PROJECT_WORK_DIR`: this project's private work area (`G/work`), shared by chats and flow runs. Spark keeps no automatic chat memory; store durable notes or working files in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.
- `SPARK_CONVERSATION_HANDLE`: default `--conversation` for `run start`, `run retry`, and `run continue`, and default `--from` for `spark send`, `spark request`, and `spark conversation create --message <text>` (ignored when `--message` is omitted or `--detached` is set).
- `SPARK_RUN_ID`: set in flow runs; default `<run_id>` for `run get`, `run journal`, `run context`, zero-arg `run artifacts`, `run result`, `run checkpoint`, `run transcript`, and `run steer`.

Override or opt out of ambient defaults explicitly when needed:

- Pass `--all-projects` to `spark run list`, `spark conversation list`, `spark trigger list`, or `spark trigger issues` to ignore `SPARK_PROJECT_PATH` and list across every registered project.
- Pass `--detached` to `spark run start` or `spark run continue` to ignore `SPARK_CONVERSATION_HANDLE` and run without a conversation, or to `spark conversation create --message <text>` to send the opening message as a regular human turn instead of a `thread.message`. Detached `run start` uses `--project` or `SPARK_PROJECT_PATH`; `run continue` sends a project only when `--project` is passed and never reads `SPARK_PROJECT_PATH`.
- Pass `--workspace` to `spark settings get` to ignore `SPARK_PROJECT_PATH` and read workspace settings only.
- Pass `--project /absolute/path/to/project`, `--conversation <handle>`, `--from <handle>`, or explicit IDs in a human shell or when targeting another project or conversation.

## Discover And Validate Flows

Flows and model profiles resolve in three layers: project definitions
(`<project>/.spark/definitions`), then user definitions
(`$SPARK_HOME/definitions`, shared across all projects and never rewritten on
start), then the bundled library (`$SPARK_HOME/bundled`, rewritten on every
start). `--project` defaults to `SPARK_PROJECT_PATH` (unless `--environment` is
set); pass `--project <path>` explicitly from outside a session or for another
project (or `project_path=` on the HTTP routes). Without either, you see user
definitions over the bundled library. Every flow can be launched.

Registering a project writes nothing under `.spark/definitions`: a flow or
model profile the project has no file for resolves from user definitions
and then the bundled library. Put cross-project overrides in
`$SPARK_HOME/definitions/{flows,model-profiles}`, or copy a file into the
project's definitions to change it for one project only; the editor writes
saves to `<project>/.spark/definitions`. Assistant default instructions come
from `guides/assistant.md` (with legacy project and user `roles/assistant.md`
customizations still read for compatibility). The bundled library also holds
`$SPARK_HOME/bundled/guides` (read-only references such as this guide and the
flow authoring guide) and `$SPARK_HOME/bundled/skills` (portable Markdown
skills); both are rewritten on startup.

Use `spark model-profile list` to see the profiles available to this project
and `spark model-profile get review` to inspect one. Set `model_profile: review`
on an agent step to use its defaults. The bundled `authoring`
and `review` profiles inherit the usual model settings. Override a profile in
`$SPARK_HOME/definitions/model-profiles/` for all projects or in
`<project>/.spark/definitions/model-profiles/` for one. See the flow authoring
guide for the file format and precedence.

Spark writes nothing else into `.spark`: run history, conversations and working data
are private to the installation (see Storage, Removal And Reset). Spark runs
no Git in `.spark`; versioning the definitions is the operator's choice.

Read one flow before launching it, and validate flows you edit:

```bash
spark flow list --text
spark flow get examples/simple-linear --inputs
spark flow get examples/simple-linear --text
spark flow validate examples/simple-linear --text
spark flow validate --dir /absolute/path/to/flows/my-flow --text
```

`flow list` gives each flow's name, title and description. `flow get` prints
a flow's files (`--text` prints each under a `==> <file> <==` header), and
`--inputs` prints only the inputs its `flow.md` declares. `flow validate --dir`
checks a directory you are editing, with no server; `--project` names the
project whose definitions resolve its model profiles, which otherwise is the project
whose `.spark/definitions` holds the directory, then `SPARK_PROJECT_PATH`.

## Launch Runs

Inside a conversation, `spark run start` defaults `--conversation` to `SPARK_CONVERSATION_HANDLE`. The run executes in that conversation's project and reports back to that conversation:

```bash
spark run start --flow examples/simple-linear --summary "Inspect the repo and summarize next steps."
spark run start --flow software-development/focused-change --summary "Fix login" --input context.request.objective="Fix login timeout"
```

A detached launch starts an unowned run that shows no launch card in any chat and reports nowhere. Inside a conversation, pass `--detached` (using `SPARK_PROJECT_PATH` or an explicit `--project`); outside a conversation, `--project` (or `SPARK_PROJECT_PATH`) starts a detached run directly:

```bash
spark run start --detached --project /absolute/path/to/project --flow examples/simple-linear --summary "Inspect the repo and summarize next steps."
```

Notes:

- Give `--conversation` or `--project`, not both (`--detached` also conflicts with `--conversation`): a conversation's runs use its project. Pass `--conversation <handle>` explicitly from outside a session.
- Before launching, read the flow's inputs with `spark flow get <name> --inputs` and supply the required ones with repeatable `--input key=value` (use `key=-` to read a value from stdin) or `--context` (inline JSON, file path, or `-` for stdin), keyed by input key (for example `context.request.objective`). `--summary` describes the request; it does not populate workflow inputs.
- Every JSON flag takes inline JSON, a file path, or `-` for stdin; `--goal -` reads the goal from stdin.
- Leave the model flags out unless you need a launch-time override; the flow defaults then apply. They apply run-wide but do not change fields set by a node or its model profile. `--node-overrides` changes specific `agent_task` nodes, keyed by node id from `spark flow get <name>`; every member of a shared `runtime.session` must end up on the same provider and model. Run `spark run start --help` for flags and JSON examples.

## Recover Runs

Use the workspace recovery commands instead of calling Attractor recovery endpoints directly. They preserve conversation and project scoping and return stable JSON payloads for agents.

Retry executes a fresh attempt under the same run ID with a restored automatic-retry
allowance. Retrying a parent recovers its linked failed children and nested
descendants in place; successful children are consumed without rerunning. Existing
working directories, snapshots, lineage, and prior attempt artifacts are preserved.
`started` reports execution acceptance, not success. Continue creates a new run.

```bash
spark run retry <run_id>
spark run continue <run_id> --from run_milestone
spark run continue <run_id> --from run_milestone --flow examples/simple-linear
```

Notes:

- Only a failed run can be retried. To resume a run that completed or was canceled, continue it from a node.
- Continue runs the source run's flow snapshot; `--flow` runs that flow's current definition instead.
- Inside a conversation, `--conversation` defaults to `SPARK_CONVERSATION_HANDLE` on `retry`, and on `continue` when neither `--detached` nor `--project` is given. Pass `--conversation <handle>` explicitly from outside a session.
- When scoped to a conversation, Spark resolves the handle, validates that any explicit `--project` matches the conversation project, creates a conversation-visible `run_recovery` artifact, and publishes the updated conversation snapshot.
- The recovery artifact records the operation, source run, result run, status, project path, conversation context, continuation node and flow source, optional model/provider/reasoning overrides, and any recovery error.
- Retry records the same source and result run id. Continue records the original run as `source_run_id` and the newly created run as `result_run_id`.
- For detached continue, pass `--detached` (and omit `--project` to inherit the source run working directory, or pass `--project /absolute/path/to/project` to override it).

## Inspect Runs

```bash
spark run list
spark run list --all-projects
spark run get <run_id>
spark run events <run_id> --after 1200 --until-done
spark run journal <run_id> --limit 50
spark run journal <run_id> --limit 50 --before 1200
spark run context <run_id>
spark run artifacts <run_id>
spark run artifacts <run_id> path/to/file.txt
spark run result <run_id> --text
spark run checkpoint <run_id>
spark run transcript <run_id> --node implement --stage 3 --attempt 1 --text
spark run steer <run_id> --message "Stop refactoring; fix only the failing test."
spark run cancel <run_id>
```

- `spark run list` defaults to `SPARK_PROJECT_PATH`; pass `--project /absolute/path/to/project` for another project or `--all-projects` to list runs across all registered projects.
- `spark run get <run_id>` is the authoritative run detail.
- `spark run events` prints one JSON object per event line (`--text` prints readable lines). It stops after 30 seconds unless `--until-done` keeps it running until the run ends; `--after` skips events up to a sequence you already have.
- `spark run journal` reads durable journal entries newest first; `--limit` caps the count and `--before <seq>` loads older history.
- `spark run context` prints the run's current context.
- `spark run artifacts` lists a run's artifacts; pass an artifact `<path>` to read that file's contents.
- `spark run result` prints the run's result: `pending` while it runs, then its status, error and result body (`--text` prints them readably). `spark run checkpoint` prints the run's checkpoint.
- `spark run transcript` reads one node execution's agent transcript; take `node_id`, `stage_index` and `attempt` from an entry of the `executions` array in `spark run get <run_id>`. `--text` prints the prompt, then the response's tool calls and messages, like `spark conversation read <handle> --text`.
- `spark run steer` delivers a message to the run's live agent session, or its descendants'; pass `--node <node>` or `--target-run <run_id>` when several agents are live. It prints the JSON reply and exits non-zero when the server returns `"status": "rejected"`.
- `spark run get`, `journal`, `context`, zero-arg `artifacts`, `result`, `checkpoint`, `transcript` and `steer` default `<run_id>` to `SPARK_RUN_ID` (passing one argument to `spark run artifacts <run_id>` lists that run's artifacts, and two arguments `spark run artifacts <run_id> <path>` reads that file).
- `GET /workspace/api/live/events` is the browser/operator live delivery stream. It multiplexes observed resources: conversations use `conversation_id` with required `conversation_project_path`, runs overview uses optional active-project `runs_project_path` and omits it for all-project runs, triggers use `triggers_project_path`, and selected-run tailing uses `run_id` only after selected-run detail plus durable journal hydration establish a cursor. `run_sequence` and `conversation_revision` are reconnect/catch-up cursors, not steady-state stream identity.
- For operator-only graph-preview snapshots, query `GET /attractor/pipelines/<pipeline_id>/graph-preview`.

## Answer Pending Human Gates

Find what waits on a human across every project, or one project's:

```bash
spark inbox --text
spark inbox --project /absolute/path/to/project --text
```

`spark inbox` lists runs parked at a gate (answer with `spark run answer`), chat questions (answer with `spark conversation answer`), open user requests (answer with `spark request resolve`), and pending flow-run requests, newest first. It never reads `SPARK_PROJECT_PATH`; `--project` keeps only the items of the project with exactly that path, as `spark project list` shows it. The same list is `GET /workspace/api/attention`.

```bash
spark run questions <run_id>
spark run answer <run_id> --option approve
spark run answer <run_id> --question <question_id> --option request_fixes --note "Tighten the error handling in the retry path."
spark run answer <run_id> --text "Use the existing retry policy."
spark run answer <run_id> --form '{"action":"accept","content":{"branch":"main"}}'
```

`spark run questions` and `spark run answer` resolve descendant runs: passing a parent or root run ID lists and answers open questions from its child runs as well as the run itself. `--question <question_id>` is optional when only one question is open across that run tree; pass `--question` when more than one question is open.

Use an option's `value` (the gate's decision ID) from the question payload;
labels and keys are display only and are not accepted. The option picks the
route; it is not a feedback channel — anything other than a declared
decision ID is rejected and the gate keeps waiting. Send feedback with the
selection as `--note`. Use `--text` for a free-text question. A question with
a `form` takes one typed reply with `--form` (inline JSON, a file path, or `-`
for stdin), such as `{"action":"accept","content":{"count":0}}`,
`{"action":"decline"}` or `{"action":"cancel"}` (`--note` works with `--form`
too). Run `spark run answer --help` for examples.

The note reaches downstream nodes as the `human.gate.note` context value;
nodes that should see it declare it in `contracts.reads_context`. Each
answered gate overwrites `human.gate.note` (empty when no note was given).

## Inspect Conversations, Models, Projects, And Settings

```bash
spark conversation list --text
spark conversation list --all-projects --text
spark conversation read <handle> --last 20 --text
spark conversation read <handle> --before <cursor>
spark models --text
spark models --refresh
spark project list --text
spark project metadata --text
spark usage --text
spark connection --text
spark settings get
spark settings get --workspace
spark settings get --conversation <handle>
```

Start and control conversations:

```bash
spark conversation create --provider codex --model gpt-5.4 --effort high --mode plan
spark conversation create --message "Summarize the open issues." --provider codex --model gpt-5.4 --effort high --mode plan
spark conversation create --message -
spark conversation create --detached --message "Summarize the open issues."
spark conversation interrupt <handle>
spark conversation retry <handle>
spark conversation retry <handle> --turn <turn_id>
spark conversation delete <handle>
spark conversation settings <handle>
spark conversation settings <handle> --model gpt-5.4 --effort high
spark conversation instructions <handle> --message "Review PRs concisely."
spark conversation instructions <handle> --message -
spark conversation instructions <handle> --clear
spark conversation answer <handle> --option Approve
spark conversation answer <handle> --request <request_id> --answers '{"q1":"Approve","q2":"Use default"}'
```

- `spark conversation list` defaults to `SPARK_PROJECT_PATH`; pass `--project <path>` for another project or `--all-projects` to list conversations across all registered projects.
- `spark conversation read <handle>` reads a conversation's turns by handle (`--last <n>` for the most recent `1..=100` turns, `--before <cursor>` with an earlier response's `older_cursor`, `--text` for a readable transcript, with terminal control characters escaped). The transcript shows each tool call's command, changed files with line counts (or `diff truncated`), and an output preview; each sub-agent's type, title, status, prompt, summary and output, with its own calls marked `↳ <sub-agent>` under it; reasoning previews; and each request for user input with its questions, options and answers.
- `spark conversation create` creates a new conversation in `--project` (default `SPARK_PROJECT_PATH`, else Home), with optional `--provider`, `--model`, `--effort` and `--mode chat|plan` settings. Omit `--message` to create an idle conversation (prints `conversation_id`, `conversation_handle`, `project_path`, `chat_mode`, `settings` and `effective` so callers can message it with `spark send`; ambient `SPARK_CONVERSATION_HANDLE` is ignored when `--message` is omitted). When `--message` is given (`-` reads it from stdin and rejects empty or whitespace-only input), `--from` defaults to `SPARK_CONVERSATION_HANDLE` unless `--detached` is set: with a sender handle, Spark creates the conversation with the requested settings and delivers the opening message as a `thread.message` through its inbox (the same sender identity and batch delivery as `spark send`); with no sender (outside a session or with `--detached`), it sends a regular human user turn via `/turns` and prints the turn acceptance. Passing `--from` without `--message` or with `--detached` is a usage error.
- `spark conversation interrupt`, `retry`, `delete` and `answer` take the conversation's handle and look up its id and project. `retry` retries `--turn <turn_id>`, else the newest failed turn, reading older pages until it finds one. `answer` answers `--request <request_id>`, else the only pending request, reading older pages as needed: `--option` or `--text` answers a request that asks one question; for several, `--answers` takes an answer for every question, keyed by question id; `--form` takes a form question's reply. An answer is sent once; if its outcome is lost, check with `spark conversation read <handle> --text`.
- `spark conversation settings` prints a conversation's settings and chat mode, defaulting `<handle>` to `SPARK_CONVERSATION_HANDLE`; with `--provider`, `--model`, `--effort`, `--mode` or `--json` it changes them.
- `spark conversation instructions` sets (`--message <text>`, or `--message -` to read stdin, up to 32 KiB) or clears (`--clear`) a conversation's custom instructions by handle. This control is local-owner only (`PUT /workspace/api/conversations/{id}/instructions`); agent sessions and remote peers cannot change custom instructions. Spark maintains no automatic chat memory: keep durable notes or working state in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.
- `spark models` lists available chat models and providers (`--project` defaults to `SPARK_PROJECT_PATH`; `--refresh` re-probes harnesses instead of reusing cached results).
- `spark project list` lists registered projects. `spark project metadata` prints a directory's name, Git branch and commit; its path defaults to `SPARK_PROJECT_PATH`.
- `spark usage` prints each provider's usage windows (`claude`, `codex`, `antigravity`) and `spark connection` each provider's sign-in status (`claude`, `codex`); `--provider <name>` reads one. A provider that cannot answer keeps its error in its entry, so the others still print. When every provider it reads fails, it still prints each one's error and exits nonzero, naming each failure on stderr. Both only read; sign in from the app's settings.

Register, change and remove projects:

```bash
spark project register /absolute/path/to/project
spark project state /absolute/path/to/project --favorite true
spark project delete /absolute/path/to/project
```

- Pass the project's absolute path on the server, as `spark project list` shows it, in the server's syntax (`/srv/app` or `C:\Work\app`), because the server resolves any relative path against its own working directory.
- `spark project register` registers an existing directory.
- `spark project state` changes a registered project's favorite flag.
- `spark project delete` removes the project and its conversations from Spark, interrupting their running turns. Its directory, work area, any previous memory folders, and runs stay. The Home project cannot be removed.
- `spark settings get` prints a project's effective settings when `--project` or `SPARK_PROJECT_PATH` names one, and otherwise the workspace settings (runtime, models, agents, connections). Pass `--workspace` to read workspace settings even when `SPARK_PROJECT_PATH` is set. `--conversation <handle>` or `--client <id>` reads that conversation's or client's settings and ignores `SPARK_PROJECT_PATH`; `--conversation-id <id>` takes the conversation's project from `--project` or `SPARK_PROJECT_PATH`, which the server requires. `settings get` never reads `SPARK_CONVERSATION_HANDLE`. To update a setting, pass as `expected_revision` the `revision` of its section read at the same scope (for example `runtime.revision` from `--workspace` for `runtime`). Run `spark settings validate --help` and `spark settings set --help` for JSON payload examples.

## Manage Triggers

A trigger belongs to a project: its definition is `triggers/<id>.toml` in the project's definitions (`<project>/.spark/definitions`), and a trigger is identified by its project plus its id.

```bash
spark trigger list --text
spark trigger list --all-projects --text
spark trigger issues --text
spark trigger get <trigger_id> --text
spark trigger create --json /absolute/path/to/trigger.json
spark trigger update <trigger_id> --json /absolute/path/to/trigger-patch.json
spark trigger delete <trigger_id> --expected-revision <revision>
```

`--project` defaults to `SPARK_PROJECT_PATH`; pass `--project /absolute/path/to/project` from outside a session or for another project. Pass `--all-projects` to `spark trigger list` to list triggers across every registered project (without `--project` or `SPARK_PROJECT_PATH`, `trigger list` also covers every registered project). Update and delete name the trigger's current revision, from `spark trigger get <trigger_id>`: update as `expected_revision` in its JSON, delete as `--expected-revision`. Run `spark trigger create --help` and `spark trigger update --help` for JSON payload examples.

Trigger operation notes:

- Every create, update and delete writes the trigger's file in the project's definitions and Spark makes no Git commit. A definition edited by hand is picked up on the next tick.
- A definition makes a trigger available; it fires only once this installation activates it. Creating or updating with `enabled: true` validates the action's target, then activates; a failed activation leaves the trigger inactive with `state.activation_error`. Activation is private state and writes no definition. A definition added by hand or arriving with a clone starts inactive.
- Changing a trigger's source or action deactivates it until it is activated again; descriptive edits do not. Deleting a definition, through Spark or on disk, removes its activation and secrets, and recreating it restores neither. An unreadable or invalid definition is reported by `spark trigger issues` (which takes `--project` and `--all-projects` like `trigger list`), never treated as deleted, and never fires.
- Spark keeps private bindings with the local activation. These include a chat's conversation ID and message, and a poll source's headers. The name and schedule are visible in the project definition.
- Protected triggers reject edits and deletes through the same CLI and HTTP surfaces.
- Webhook triggers use the shared Workspace webhook ingress route and validate their secret before dispatch. Their key and secret hash live only in Spark's runtime state, never in the project's definitions; a webhook definition copied from another project has no key until its secret is regenerated.
- An action's `mode` is `static` (launch `flow_name` in the trigger's project, the default) or `conversation` (deliver to a local chat in the same project). `flow_event` triggers fire only for runs in their own project. After upgrading from an older release that used mission or standing-role triggers, rebind those triggers to a local conversation or flow before reactivating them.
- Production trigger runtime state, dispatch provenance, and live trigger events are emitted by the Rust trigger runtime. The browser/operator stream observes trigger changes through `/workspace/api/live/events` with `triggers_project_path`.

## Packaged And Container Operation

Foreground packaged runtime:

```bash
spark-server init
spark-server serve --host 127.0.0.1 --port 8000
```

Operational rules:

- Every Spark process, desktop, server and CLI alike, uses one data directory: `$SPARK_HOME` when it is set, else `~/.spark`. `spark-server --data-dir` overrides it for that server. Agents receive the server's data directory as `SPARK_HOME`, and their homes are `$SPARK_HOME/runtime/<agent>`.
- Open the one-time **Spark local UI** link printed at startup. For another browser, open the local origin and paste the current token from `$SPARK_HOME/runtime/owner.token`. Keep both private. Restarting Spark rotates the token and ends browser sessions. Desktop signs in automatically.
- Protected routes require credentials even on loopback. The human CLI reads the owner token automatically for direct local HTTP origins when no manual token or agent session is set. Owner access requires a direct loopback connection, a matching Host and no forwarding headers. Browser sessions also require a matching Origin and non-cross-site fetch metadata when present. Agents use their own session tokens. Remote callers need a paired token (see Link Environments).
- Anyone who can reach the listener can load the page and assets or read `GET /environment`. Browser sign-in, pairing and webhook ingress check their own credentials.
- Source checkouts should use `SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- init` and `SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- serve --port 8010` instead of mutating a stable packaged runtime.
## Storage, Removal And Reset

Spark stores data by owner. Below, `P` is a project's `.spark/` directory, `H`
is the data directory (`$SPARK_HOME`, default `~/.spark`) and `G` is
`H/projects/<project-id>/`. The project id derives from the project's
normalized path, so a checkout at another path is another project with its own
private history.

```text
P/definitions/{flows,model-profiles,triggers}/   authored; shareable, normally committed
H/definitions/{flows,model-profiles}/            user definitions; shared across projects, never rewritten on start
H/config/spark.toml                              installation settings
H/state.sqlite3                                  private records (SQLite files beside it)
H/state-backups/                                 private snapshots from database upgrades
H/projects/<project-id>/
  conversations/<conversation-id>/               attachments, full tool outputs, traces
  runs/<run-id>/                                 run filesystem artifacts (logs, artifacts, result, manifest)
  work/                                          durable private working files (one subdirectory per purpose)
H/runtime/{codex,claude}/                        agent homes
H/bundled/{flows,model-profiles,skills,guides}/  rewritten on every start
```

- `config/spark.toml` holds the core settings. A settings edit replaces its own section and keeps the others.
- `state.sqlite3` holds the project registry, conversations (including custom instructions and run-node transcripts), workflow runs (metadata, launch contexts, checkpoints, and run events), trigger activations and secrets, workflow milestones, and archived pre-upgrade mission and standing-role records.
- On-disk run files (`logs/`, `artifacts/`, `result/`, and `manifest.json`) live in `G/runs/<run-id>/` unless `[runtime] runs_dir` in `spark.toml` names an external root, which holds `<runs_dir>/<project-id>/<run-id>/`. Run metadata, checkpoints, and events still live in `H/state.sqlite3`.
- Every chat and flow run of a project gets `G/work` as `SPARK_PROJECT_WORK_DIR` (and runs also receive it as `internal.project_work_dir`). Keep checkouts, ledgers, and durable notes there, each purpose in its own subdirectory. A Git worktree there still depends on its source repository.
- Legacy project or user `roles/assistant.md` customizations continue to be read alongside `guides/assistant.md`, and previous `G/memory/` folders from earlier releases stay untouched on disk.
- Temporary `.spark-storage-*` and `.spark-deleting-*` entries appear beside definitions while Spark replaces or deletes them; definition listings skip them.

Removing a project (the Projects page, or `DELETE /workspace/api/projects?project_path=...`) interrupts its conversation turns, then deletes its registration and private defaults, its conversations and `G/conversations/`, and its trigger activations and secrets. It keeps the project's files, `G/work`, any previous `G/memory/` folders, every run in either runs root, the milestones and anything else under `G`. Pipelines already running continue and keep writing their run files. Registering the same path again reuses the retained work and runs; it restores no conversation or activation.

Spark automatically upgrades supported databases starting at schema 15. Each upgrade saves a private snapshot in `state-backups/` beside the database. These snapshots include credentials and history, even for records deleted later. When upgrading from earlier schemas that used standing roles or missions, Spark keeps upgraded chats with their existing IDs and histories, pauses their inboxes so you can review and resume them safely, archives the old role and mission records (including objectives), and keeps previous memory folders and user files on disk; triggers targeting retired roles or missions must be rebound to a local conversation or flow. If startup fails, keep the database, its sidecars and the backup together. Use a compatible build for unsupported schemas. Never delete user data to complete an upgrade.

For a deliberate reset, stop Spark and save authored files and uncommitted work first.

| Deleted | Consequence |
| --- | --- |
| A project's `P` | Its definitions are gone; user and bundled definitions still supply the names they have. Its private history and work survive. Its triggers stop firing and lose their activations. |
| `state.sqlite3` | Registrations, private defaults, conversations, workflow runs (metadata, checkpoints, events, and node transcripts), archived records, activations and milestones are gone. Surviving definitions never re-arm triggers; on-disk run artifacts (`logs/`, `artifacts/`, `result/`, `manifest.json`) and work files stay on disk but are not imported. |
| `G/work` (or previous `G/memory`) | Uncommitted work, in-progress ledgers or retained notes are lost, and resuming a run that used them may fail. They are data, not cache. |
| All of `H` | Also loses the installation settings, `state.sqlite3` (including all run metadata, checkpoints, events, and transcripts), default run artifacts, work, any previous memory folders, and agent homes. An external `runs_dir` survives on disk, but it holds only external filesystem artifacts (`logs/`, `artifacts/`, `result/`, `manifest.json`)—not SQLite run state—and `runs_dir` must be configured again. Startup creates fresh state and bundled assets. |

The Home project is the user's home folder, registered at startup. With the default data directory (`~/.spark`), Home's `P` is `H` itself, so `H/definitions/{flows,model-profiles}` serves as both Home's definitions and the user-level definitions layer shared across all projects; deleting `~/.spark` loses both. Home has no project settings file; its private defaults live in `state.sqlite3` like any project's.

## Custom Instructions And Skills

Conversations start from the assistant defaults in `guides/assistant.md` (resolved from project definitions, then user definitions, then `$SPARK_HOME/bundled/guides/assistant.md`; legacy project and user `roles/assistant.md` customizations are still read for compatibility).

To tailor a specific conversation for a recurring responsibility or style, the local owner can set custom instructions of up to 32 KiB:

```bash
spark conversation instructions <handle> --message "Focus on release readiness and check CI status before answering."
spark conversation instructions <handle> --message -
spark conversation instructions <handle> --clear
```

Custom instructions are local-owner only and cannot be modified by agent sessions or remote peers. Spark maintains no automatic chat memory; when a conversation needs durable notes, checklists, or working artifacts across turns, keep them in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.

For reusable workflows and collaboration techniques, read portable Markdown skills at `$SPARK_HOME/bundled/skills/<name>/SKILL.md`:

- **Coordination skills**: `delegate`, `catch-up`, `council`, `verify`, `triage`, `takeover`.
- **Multi-run workflow skills**: `audit-remediation`, `bug-report`, `research-and-evaluation`, `software-change`, `software-delivery`.
- **Operating skills**: `coordinator`, `chief-of-staff`.

Skills are plain Markdown instructions any conversation can read. Keep custom skills or project instructions outside `$SPARK_HOME/bundled/`, which Spark replaces on startup.

## Conversation inboxes

Every conversation has an inbox in the conversation store. Run reports, trigger deliveries and messages from other conversations arrive there and reach the conversation as turns: one marked batch per turn, oldest first, at most one turn in flight. An idle conversation starts a turn for a batch; a busy one takes it into the running turn when the provider accepts live input, and otherwise keeps it for the next turn. A batch is about earlier work or relays a message: it is not a new request from the user, and an agent assesses it against the user's latest instructions. A conversation delivers automatically unless its inbox is paused.

A run launched from a conversation (with `spark run start --flow <name> --summary <text>` using `SPARK_CONVERSATION_HANDLE` or an explicit `--conversation <handle>`, or an approved run request) belongs to that conversation for good: Spark records `context.spark_owner` as `{"conversation_id": ...}` at launch and replaces any owner a caller supplies. Child runs report to their root's owner. Completion, failure, cancellation, questions and recovery-decision waits each arrive once; ordinary progress does not wake anyone. A report wakes its own conversation even after the user moved on to another topic or thread; it does not move to the thread on screen. A run launched with no conversation is unowned and reports nowhere. If the owner conversation is deleted, its reports are dropped.

Message any conversation by handle (`--from` defaults to `SPARK_CONVERSATION_HANDLE`; pass `--from <your handle>` explicitly outside a session):

```sh
spark send --to <recipient handle> --message "The review flow is fixed"
spark send --to <recipient handle> --message -
```

Pass `--message -` to read multi-line message text from stdin (empty or whitespace-only stdin is rejected). The same request is `POST /workspace/api/conversations/by-handle/{recipient handle}/messages` with `{"conversation_handle": "<your handle>", "message": "<text>"}`; it answers 202 once the message is stored, not once the recipient replies. Each call is a new message, so a repeated send arrives twice. The recipient sees your handle and project and replies the same way, to your handle. Handles work across projects, and a conversation can message itself. Find a conversation's handle with `spark conversation list` and your own in your instructions.

### Coordinate through conversations

Overview groups local conversations by creation, messages and open requests. Use Agent graph to inspect a group's activity and open the responsible chat. A link records contact and can outlive the work. Only an open request indicates a response is due.

The local owner can open **Chat controls** in the graph, select chats and pause or resume automatic delivery. Pausing holds incoming events including replies and trigger deliveries. It leaves active turns, manual messages and trigger schedules alone. Resuming makes the backlog eligible for delivery. Upgraded conversations from earlier releases start with paused inboxes so you can review them before resuming. To stop active work, select the working chats and confirm **Interrupt**. This sends a stop request to each current turn. Separate runs and queued messages can still proceed. Each chat is changed separately, and the control reports failures.

For coordination or multi-step techniques, read `$SPARK_HOME/bundled/skills/<name>/SKILL.md` (see Custom Instructions And Skills). To try a new method, write your own Markdown in a place the intended participants can read and point their assignments at it. Keep custom instructions outside the bundled library, which Spark replaces on startup.

### Schedule a wakeup

A local chat can schedule a one-time message to itself. Use a future timestamp with an explicit offset or Z.

```sh
spark send --to self --at <RFC3339 timestamp> --message "Check the archive's new catalogue."
```

This creates a schedule trigger with a generic name in the project. Check its returned ID and activation. End the turn while waiting. For recurring schedules, webhooks, polls or flow events, choose **Deliver to a chat** in Triggers or provide an action such as `{"mode":"conversation","conversation_id":"<id>","message":"Check catalogue entries"}`. Only the local owner or the targeted chat can manage that binding. Imported definitions need a local target. Treat the separate external payload as data.

### Track a request between local conversations

Use a request when another local conversation owes you a response. Each request has its own ID. The recipient resolves it by sending a result, including an explanation if the objective was out of reach. The requester can withdraw it. Both actions close just that request and notify the other conversation through its inbox.

```sh
spark request create --to amber-owl --message "Check the exhibition dates against the archive."
spark send --to amber-owl --request <id> --message "The preview is private."
spark request resolve <id> --message "The public dates are 2–18 May."
spark request withdraw <id> --message "The exhibition has been postponed."
```

Use the ID from the opening message or list. Either participant can reference it in an ordinary message to the other. Messages leave the request unchanged, even after it closes. For a clarification that needs its own response, create a separate request back. For multiline text use `--message -`.

Spark includes a short summary of open requests when preparing a conversation turn. The Agent graph can show just open requests in the selected group. Inspect the full messages with the CLI.

```sh
spark request list
spark request list --to self
spark request list --from self --to amber-owl
spark request list --from amber-owl
spark request list --project .
spark request list --conversation amber-owl --all
```

List defaults to open requests involving this conversation. Outside a conversation it shows all open requests and writes require `--from <handle>`. Explicit filters replace the default scope and combine by intersection. A project or `--conversation` matches either participant. Add `--all` to include closed requests while both conversations exist.

### Ask the user for a decision

A conversation can ask a question and finish its turn. The question stays open in Inbox. Avoid asking twice when a question is already outstanding.

```sh
spark request create --to user --message "May we include the donor's name in the catalogue?"
spark request list --from self --to user
```

Only the local owner can answer, in Inbox or from the owner CLI with `spark request resolve <id> --from user --message -`. The reply goes back to the asking conversation with the question and ID. If a turn is running, the answer waits in the inbox for the next turn. A requester can withdraw an obsolete question. Snooze hides the current item from active alerts in this browser and environment until restored or updated. Snoozing leaves the request open and visible under **Show snoozed**.

## Work on a linked environment

Choose a conversation to talk with another agent, or a run for a specific flow. Use the remote project path. With `--environment`, specifying the project keeps the current conversation as the source of a run. A remote conversation uses normal peer messaging and can stay idle indefinitely.

```sh
spark environment link list
spark environment link projects <environment_id>
spark flow list --environment <environment_id> --project /absolute/path/there
spark flow get examples/simple-linear --environment <environment_id> --project /absolute/path/there --inputs
spark conversation create --environment mac --project /absolute/path/there --message "Which builds are available?"
spark conversation answer <handle> --environment mac --text "Use the signed build"
spark run start --environment mac --project /absolute/path/there --flow examples/simple-linear --summary "Check the build."
spark run get <run_id> --environment mac
spark run questions <run_id> --environment mac
spark run answer <run_id> --environment mac --option approve
spark run result <run_id> --environment mac
spark run cancel <run_id> --environment mac
```

An unreachable machine yields an error. Spark never queues or automatically resubmits a launch. If the reply is lost, check the remote list before trying again.

After acceptance the destination runs the work. The originating conversation records the destination and ID, then receives questions and outcomes through its inbox, including after a temporary disconnection or restart. Answer a remote conversation's input request using its conversation handle, and keep `--environment` on follow-up commands.

## Link Environments

Two environments link with a pairing code. On the environment to be reached,
inspect its id or create a code (which also prints its `environment_id`); on
the originating environment, add the link with that code, the other
environment's address and its id:

```bash
spark environment show
spark environment pair-code --label "Build server"
spark environment link add --origin https://build.example:8000 --expected-id <environment_id> --code <code>
spark environment link list
spark environment link projects <environment_id>
spark environment link remove <environment_id>
spark environment tokens list
spark environment tokens revoke <token_id>
```

`tokens list` shows the tokens other environments reach this one with;
`tokens revoke` cuts one off.
