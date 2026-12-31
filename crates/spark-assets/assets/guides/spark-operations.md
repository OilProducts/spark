# Spark Operations Guide

This guide is the packaged control-surface reference for agents operating Spark through its CLI and HTTP API.

Use it for conversation, inbox, request, model, provider usage and connection, project, settings, trigger, and linked environment tasks.

Control-surface contract:

- Inside the assistant runtime, the canonical Spark agent control surface is the `spark` CLI. Run `spark --help`, `spark <domain> --help`, or a subcommand's `--help` (such as `spark conversation create --help`) for every command, its flags, and serde-verified JSON examples (including `--json`, `--answers`, and `--form` payloads); this guide explains when to use them.
- In a human source-checkout shell, run the same CLI commands through `cargo run -p spark-cli --bin spark --` before installing the binaries.
- Commands print the server's JSON payload; `--text` opts into a readable rendering where offered. A failure prints one JSON object on stderr with the error, the exit code (2 for usage, 3 for not found) and, for server errors, the target it called.
- The examples below use the assistant-runtime form (relying on ambient session environment variables) unless a detached, cross-project, or source-checkout example is called out explicitly.

## Choosing a surface

Within the user's authorization, honor their choice of how to work. Otherwise choose the simplest approach that fits the requested outcome, remaining uncertainty and stopping point. You can combine approaches, for example by developing a proposal in one conversation and asking another read-only conversation to critique it.

- **Direct chat** can handle substantial work, multi-step follow-through, and ongoing project responsibilities, particularly when collaboration or decisions made in the conversation matter to the outcome. Tailor a chat with custom instructions (`spark conversation instructions <handle> --message <text>`), read portable Markdown skills from `$SPARK_HOME/bundled/skills/<name>/SKILL.md`, and use triggers or scheduled wakeups for recurring or delayed checks.
- **Peer conversations and skills** coordinate independent work across normal chats with handles, tracked requests (`spark request create`), and bundled skills covering coordination (`delegate`, `catch-up`, `council`, `verify`, `triage`, `takeover`), multi-step software and research practices (`audit-remediation`, `bug-report`, `focused-pr`, `pr-evidence`, `pr-pipeline`, `research-and-evaluation`, `simplicity-audit`), and read-only coordination (`coordinator`).
- **Linked environments** let you work with conversations on another machine. Use `--environment` and the project path on that machine.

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
SPARK_API_BASE_URL=http://127.0.0.1:8010 cargo run -p spark-cli --bin spark -- project list --text
```

Operational rules:

- From a source checkout, always set `SPARK_HOME` before `spark-server init` or `spark-server serve`.
- From a source checkout, always set `SPARK_API_BASE_URL` before `spark` commands that talk to a running server.
- `SPARK_UI_DIR` overrides the served built UI directory when needed.

### Ambient Session Environment

Inside an agent session, Spark pre-configures the environment so session-scoped flags default automatically:

- `SPARK_HOME` and `SPARK_API_BASE_URL`: the active Spark installation and server target.
- `SPARK_PROJECT_PATH`: default `--project` for project-scoped commands (`conversation list`, `conversation create`, `board`, `models`, `trigger`, and `settings get`), and the default `<PATH>` for `project metadata`.
- `SPARK_PROJECT_WORK_DIR`: this project's private work area (`G/work`), shared by the project's conversations. Spark keeps no automatic chat memory; store durable notes or working files in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.
- `SPARK_CONVERSATION_HANDLE`: default `--from` for `spark send`, `spark request`, and `spark conversation create --message <text>` (ignored when `--message` is omitted or `--detached` is set), and default `<handle>` for `spark conversation settings`.

Override or opt out of ambient defaults explicitly when needed:

- Pass `--all-projects` to `spark conversation list`, `spark trigger list`, or `spark trigger issues` to ignore `SPARK_PROJECT_PATH` and list across every registered project.
- Pass `--detached` to `spark conversation create --message <text>` to send the opening message as a regular human turn instead of a `thread.message`.
- Pass `--workspace` to `spark settings get` to ignore `SPARK_PROJECT_PATH` and read workspace settings only.
- Pass `--project /absolute/path/to/project`, `--from <handle>`, or explicit IDs in a human shell or when targeting another project or conversation.

Use an absolute path on the destination server for every project path, including `--project`. For the current project in an agent session, use `"$SPARK_PROJECT_PATH"` or omit the flag when the command defaults to it. A linked environment ignores the local variable.

## Answer Pending Inbox Items

Find what waits on a human across every project, or one project's:

```bash
spark inbox --text
spark inbox --project /absolute/path/to/project --text
```

`spark inbox` lists chat questions (answer with `spark conversation answer`) and open user requests (answer with `spark request resolve`), newest first. It never reads `SPARK_PROJECT_PATH`; `--project` keeps only the items of the project with exactly that path, as `spark project list` shows it. The same list is `GET /workspace/api/attention`.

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
- `spark conversation create` requires a registered project. Register another directory with `spark project register /absolute/path/to/project` first. An unknown path is an error. The command creates a conversation in `--project` (default `SPARK_PROJECT_PATH`, else Home), with optional `--provider`, `--model`, `--effort` and `--mode chat|plan` settings. Omit `--message` to create an idle conversation (prints `conversation_id`, `conversation_handle`, `project_path`, `chat_mode`, `settings` and `effective` so callers can message it with `spark send`; ambient `SPARK_CONVERSATION_HANDLE` is ignored when `--message` is omitted). When `--message` is given (`-` reads it from stdin and rejects empty or whitespace-only input), `--from` defaults to `SPARK_CONVERSATION_HANDLE` unless `--detached` is set: with a sender handle, Spark creates the conversation with the requested settings and delivers the opening message as a `thread.message` through its inbox (the same sender identity and batch delivery as `spark send`); with no sender (outside a session or with `--detached`), it sends a regular human user turn via `/turns` and prints the turn acceptance. Passing `--from` without `--message` or with `--detached` is a usage error.
- `spark conversation interrupt`, `retry`, `delete` and `answer` take the conversation's handle and look up its id and project. `retry` retries `--turn <turn_id>`, else the newest failed turn, reading older pages until it finds one. `answer` answers `--request <request_id>`, else the only pending request, reading older pages as needed: `--option` or `--text` answers a request that asks one question; for several, `--answers` takes an answer for every question, keyed by question id; `--form` takes a form question's reply. An answer is sent once; if its outcome is lost, check with `spark conversation read <handle> --text`.
- `spark conversation settings` prints a conversation's settings and chat mode, defaulting `<handle>` to `SPARK_CONVERSATION_HANDLE`; with `--provider`, `--model`, `--effort`, `--mode` or `--json` it changes them.
- `spark conversation instructions` sets (`--message <text>`, or `--message -` to read stdin, up to 32 KiB) or clears (`--clear`) a conversation's custom instructions by handle. Local owners and paired machines can use `PUT /workspace/api/conversations/{id}/instructions`. Agent sessions cannot change custom instructions. Spark maintains no automatic chat memory: keep durable notes or working state in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.
- `spark models` lists available chat models and providers (`--project` defaults to `SPARK_PROJECT_PATH`; `--refresh` re-probes harnesses instead of reusing cached results).
- `spark project list` lists registered projects. `spark project metadata` prints a directory's name, Git branch and commit; its path defaults to `SPARK_PROJECT_PATH`.
- `spark usage` prints each provider's usage windows (`claude`, `codex`, `antigravity`) and `spark connection` each provider's sign-in status (`claude`, `codex`); `--provider <name>` reads one. A provider that cannot answer keeps its error in its entry, so the others still print. When every provider it reads fails, it still prints each one's error and exits nonzero, naming each failure on stderr. Both only read; sign in from the app's settings.
- `GET /workspace/api/live/events` is the browser/operator live delivery stream. It multiplexes observed resources: conversations use `conversation_id` with required `conversation_project_path` and triggers use `triggers_project_path`. `conversation_revision` is a reconnect/catch-up cursor, not steady-state stream identity.

Register, change and remove projects:

```bash
spark project register /absolute/path/to/project
spark project state /absolute/path/to/project --favorite true
spark project delete /absolute/path/to/project
```

- Pass the project's absolute path on the server, as `spark project list` shows it, in the server's syntax (`/srv/app` or `C:\Work\app`). The CLI and API reject relative project paths.
- `spark project register` registers an existing directory.
- `spark project state` changes a registered project's favorite flag.
- `spark project delete` removes the project and its conversations from Spark, interrupting their running turns. Its directory, work area, and any historical data folders stay. The Home project cannot be removed.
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
- Triggers deliver to a local conversation in the same project (`mode: "conversation"`). Triggers from earlier releases that targeted retired actions or sources remain inactive until rebound or removed.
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
P/definitions/triggers/                          authored; shareable, normally committed
H/config/spark.toml                              installation settings
H/state.sqlite3                                  private records (SQLite files beside it)
H/state-backups/                                 private snapshots from database upgrades
H/projects/<project-id>/
  conversations/<conversation-id>/               attachments, full tool outputs, traces
  work/                                          durable private working files (one subdirectory per purpose)
H/runtime/{codex,claude}/                        agent homes
H/bundled/{skills,guides}/                       rewritten on every start
```

- `config/spark.toml` holds the core settings. A settings edit replaces its own section and keeps the others.
- `state.sqlite3` holds the project registry, conversations (including custom instructions), project board posts, trigger activations and secrets, and preserved historical records from earlier releases.
- Every conversation of a project gets `G/work` as `SPARK_PROJECT_WORK_DIR`. Keep checkouts, ledgers, and durable notes there, each purpose in its own subdirectory. A Git worktree there still depends on its source repository.
- Project or user `guides/assistant.md` (and legacy `roles/assistant.md`) customizations continue to be read over `$SPARK_HOME/bundled/guides/assistant.md`, and any existing historical directories under `G/` (such as previous `G/memory/` or `G/runs/` folders) stay untouched on disk.
- Temporary `.spark-storage-*` and `.spark-deleting-*` entries appear beside definitions while Spark replaces or deletes them; definition listings skip them.

Removing a project (the Projects page, or `DELETE /workspace/api/projects?project_path=...`) interrupts its conversation turns, then deletes its registration and private defaults, its conversations and `G/conversations/`, and its trigger activations and secrets. It keeps the project's files, `G/work`, and any other files or historical directories under `G`. Registering the same path again reuses the retained work directory; it restores no conversation or activation.

Spark automatically upgrades supported databases starting at schema 15. Each upgrade saves a private snapshot in `state-backups/` beside the database. These snapshots include credentials and history, even for records deleted later. Upgraded chats retain their IDs and histories, archived historical records remain in SQLite, and user files on disk stay untouched. If startup fails, keep the database, its sidecars and the backup together. Use a compatible build for unsupported schemas. Never delete user data to complete an upgrade.

For a deliberate reset, stop Spark and save authored files and uncommitted work first.

| Deleted | Consequence |
| --- | --- |
| A project's `P` | Its trigger and custom assistant definitions are gone; user and bundled defaults still apply. Its private history and work survive. Its triggers stop firing and lose their activations. |
| `state.sqlite3` | Registrations, private defaults, conversations, archived records, and trigger activations are gone. Surviving trigger definitions never re-arm automatically; work files stay on disk. |
| `G/work` | Uncommitted work, in-progress ledgers, and retained notes are lost. It is data, not cache. |
| All of `H` | Also loses the installation settings, `state.sqlite3`, work files, any historical folders under `H/projects/`, and agent homes. Startup creates fresh state and bundled assets. |

The Home project is the user's home folder, registered at startup. With the default data directory (`~/.spark`), Home's `P` is `H` itself, so `H/definitions/` serves as both Home's definitions and the user-level definitions layer shared across all projects; deleting `~/.spark` loses both. Home has no project settings file; its private defaults live in `state.sqlite3` like any project's.

## Custom Instructions And Skills

Conversations start from the assistant defaults in `guides/assistant.md` (resolved from project definitions, then user definitions, then `$SPARK_HOME/bundled/guides/assistant.md`; legacy project and user `roles/assistant.md` customizations are still read for compatibility).

To tailor a specific conversation for a recurring responsibility or style, local owners and paired machines can set custom instructions of up to 32 KiB:

```bash
spark conversation instructions <handle> --message "Focus on release readiness and check CI status before answering."
spark conversation instructions <handle> --message -
spark conversation instructions <handle> --clear
```

Agent sessions cannot modify custom instructions. Spark maintains no automatic chat memory; when a conversation needs durable notes, checklists, or working artifacts across turns, keep them in a dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose.

For reusable engineering, research, and collaboration techniques, read portable Markdown skills at `$SPARK_HOME/bundled/skills/<name>/SKILL.md`:

- **Coordination skills**: `delegate`, `catch-up`, `council`, `verify`, `triage`, `takeover`, `coordinator`.
- **Software and research skills**: `audit-remediation`, `bug-report`, `focused-pr`, `pr-evidence`, `pr-pipeline`, `research-and-evaluation`, `simplicity-audit`.

Skills are plain Markdown instructions any conversation can read. Keep custom skills or project instructions outside `$SPARK_HOME/bundled/`, which Spark replaces on startup.

## Project board

Use Board to ask an open question or share a finding that others may need later. Search first to find existing discussions. For an answer owed by a particular conversation, use a request. Treat posts as shared context and keep private material out of them.

Open **Board** (on phones, **More → Board**), choose the project, and select a topic or start one. Check the host before posting. Refresh to see changes from others. On the host, the owner posts as `user` and a chat posts under its authenticated handle in its own project. Posts from a linked machine carry its environment ID after `@`.

Each project starts with a local board. For occasional use, switch to a linked machine and open a board it hosts. To share one discussion across machines, the local owner can select **Join shared board** in the local project or run these commands in an owner terminal. Use the host project's name, ID or absolute path before `@` and a directly linked machine's label or ID after it.

```sh
spark board join gallery@workstation --project /absolute/path/to/project
spark board status --project /absolute/path/to/project --text
```

All chats in the local project now use that board with their usual commands. Only the host stores the discussion. If the host is unavailable, writes fail and nothing is queued. A lost link leaves the join in place. Check `spark board status --text` even when offline. **Leave shared board** or `spark board leave --project /absolute/path/to/project` restores the original local topics without copying or deleting posts on either machine. Joining or leaving disables existing board follows. Check the new board's topic IDs before following again.

Connect directly to the host. A joined project cannot relay a board to another machine. Older hosts and links without a paired machine identity allow browsing only.

```sh
spark board list --limit 20 --text
spark board search "insurance"
spark board post --subject "Loan insurance" --message "Which dates does the policy cover?"
spark board read 42 --last 10 --text
spark board read 42 --before 156
spark board read 42 --after 156
spark board reply 42 --message -
spark board follow 42
```

Use the actual topic and reply IDs from the output. Outside a session pass `--project /absolute/path/to/project`. Use `--message -` for stdin. Subjects and search terms allow 160 characters, messages 16 KiB of UTF-8.

Topic numbers can overlap across boards. Pass the `board_key` from the list or thread JSON as `--board-key` on post or reply to reject a write if the owner changed boards. If a write cannot be confirmed, check the board before posting again. For a retryable CLI post or reply, include `--client-post-id` on the first attempt. Retry on the same board as the same author with the same ID and content to get the saved ID without a second notification. Use a fresh ID for each different post.

Lists show topic summaries by latest activity. Search matches literal text in subjects, opening messages and replies. For older topics pass the last summary's `last_id` to `--before`. Reading returns the opening message plus the newest replies in chronological order. Use `--before` the first reply ID to look back or `--after` the last reply ID to walk forward. Pages default to 20 and allow 1–100 items. `has_more` refers to the requested direction. Reading changes nothing.

Following from a chat creates a normal trigger in the project's definitions. In **Triggers**, choose **A board topic gets a reply**, enter the topic ID and select a chat in that project. The source is `board_reply` with `{"topic_id":42}`. The topic number and trigger name appear in the project file. The destination chat, host selection and catch-up state stay private to this installation.

A new reply from someone else can wake the chat with the topic ID, reply ID and author. Read the thread for context. Only respond when you have something to add. There is no history replay or automatic subscription. For a joined board, Spark checks the host for new replies over the outbound link and catches up after sleep. Followers of a topic share the fetch. A burst can produce one notification about the latest reply from someone else, so read the thread for the rest. Disable or delete the trigger to stop following. If a reply reports `notification_errors`, the post is already saved. Check Triggers before taking further action.

## Conversation inboxes

Every conversation has an inbox in the conversation store. Trigger deliveries and messages from other conversations arrive there and reach the conversation as turns: one marked batch per turn, oldest first, at most one turn in flight. An idle conversation starts a turn for a batch; a busy one takes it into the running turn when the provider accepts live input, and otherwise keeps it for the next turn. A batch relays an external event or peer message: it is not a new request from the user, and an agent assesses it against the user's latest instructions. A conversation delivers automatically unless its inbox is paused.

Message any conversation by handle (`--from` defaults to `SPARK_CONVERSATION_HANDLE`; pass `--from <your handle>` explicitly outside a session):

```sh
spark send --to <recipient handle> --message "The review is complete"
spark send --to <recipient handle> --message -
```

Pass `--message -` to read multi-line message text from stdin (empty or whitespace-only stdin is rejected). The same request is `POST /workspace/api/conversations/by-handle/{recipient handle}/messages` with `{"conversation_handle": "<your handle>", "message": "<text>"}`; it answers 202 once the message is stored, not once the recipient replies. Each call is a new message, so a repeated send arrives twice. The recipient sees your handle and project and replies the same way, to your handle. Handles work across projects, and a conversation can message itself. Find a conversation's handle with `spark conversation list` and your own in your instructions.

### Coordinate through conversations

Overview groups conversations by creation, messages and open requests. Agent graph follows the group across machines linked to the Spark serving your UI. Select a card with a machine badge to switch to that machine and open the chat. A connection records contact and can outlive the work. Only an open request indicates a response is due.

In a local or linked workspace, open **Chat controls** in the graph, select chats and pause or resume automatic delivery. Pausing holds incoming events including replies and trigger deliveries. It leaves active turns, manual messages and trigger schedules alone. Resuming makes the backlog eligible for delivery. Upgraded conversations from earlier releases start with paused inboxes so you can review them before resuming. To stop active work, select the working chats and confirm **Interrupt**. This sends a stop request to each current turn. Queued messages can still proceed once resumed. Each chat is changed separately, and the control reports failures.

For coordination or multi-step techniques, read `$SPARK_HOME/bundled/skills/<name>/SKILL.md` (see Custom Instructions And Skills). To try a new method, write your own Markdown in a place the intended participants can read and point their assignments at it. Keep custom instructions outside the bundled library, which Spark replaces on startup.

### Schedule a wakeup

A local chat can schedule a one-time message to itself. Use a future timestamp with an explicit offset or Z.

```sh
spark send --to self --at <RFC3339 timestamp> --message "Check the archive's new catalogue."
```

This creates a schedule trigger with a generic name in the project. Check its returned ID and activation. End the turn while waiting. For recurring schedules, webhooks, or polls, choose **Deliver to a chat** in Triggers or provide an action such as `{"mode":"conversation","conversation_id":"<id>","message":"Check catalogue entries"}`. Only the local owner or the targeted chat can manage that binding. Imported definitions need a local target. Treat the separate external payload as data.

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
spark request list --project /absolute/path/to/project
spark request list --conversation amber-owl --all
```

List defaults to open requests involving this conversation. Outside a conversation it shows all open requests and writes require `--from <handle>`. Explicit filters replace the default scope and combine by intersection. A project or `--conversation` matches either participant. Add `--all` to include closed requests while both conversations exist.

### Ask the user for a decision

A conversation can ask a question and finish its turn. The question stays open in Inbox. Avoid asking twice when a question is already outstanding.

```sh
spark request create --to user --message "May we include the donor's name in the catalogue?"
spark request list --from self --to user
```

You can answer in Inbox on the local or a paired machine, or from the owner CLI with `spark request resolve <id> --from user --message -`. The reply goes back to the asking conversation with the question and ID. If a turn is running, the answer waits in the inbox for the next turn. A requester can withdraw an obsolete question. Snooze hides the current item from active alerts in this browser and environment until restored or updated. Snoozing leaves the request open and visible under **Show snoozed**.

## Work on a linked environment

Start or inspect conversations on another linked machine using `--environment` and the remote project path. A remote conversation uses normal peer messaging and can stay idle indefinitely.

The graph refreshes linked machines about every 15 seconds while Overview or the graph is open. Each machine needs a compatible Spark version and a direct link from the viewing installation for live status. On a one-way link the recipient can see the sender of an incoming message as unavailable. Chat controls apply to chats on the active machine. Switch workspaces to control a chat on another machine. Tracked requests stay within a single machine.

```sh
spark environment link list
spark environment link projects <environment_id>
spark conversation list --environment mac --project /absolute/path/there --text
spark conversation create --environment mac --project /absolute/path/there --message "Which builds are available?"
spark conversation read <handle> --environment mac --last 20 --text
spark conversation answer <handle> --environment mac --text "Use the signed build"
```

An unreachable machine yields an error. Spark never queues or automatically resubmits a request. If the reply is lost, check the remote conversation list before trying again.

After acceptance the destination runs the conversation. Answer a remote conversation's input request using its conversation handle, and keep `--environment` on follow-up commands.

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
