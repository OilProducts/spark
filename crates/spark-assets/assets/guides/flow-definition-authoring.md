# Spark Flow Authoring Guide

A Spark flow is a directory with one markdown file per node, following the
Open Knowledge Format (OKF) v0.2: each file has YAML frontmatter, a markdown
body, and a required `type`. The flow's name is the directory's path relative
to the flows root, with no extension, for example `examples/simple-linear`.
YAML flow files are not loaded.

## Writing Principles

Apply these whenever you write or change a flow or skill.

1. **Trust the agent with the method.** Say what outcome you want and how you'll know it's done. Leave the method to the agent unless getting it wrong would be costly.

2. **Match the guard to the real risk.** A risk is real when you can name what triggers it and what it costs. A guard has a cost too, so don't guard against risk the work doesn't carry.

3. **Keep the record in the run.** The run is the audit trail. Produce artifacts only when the artifact is the deliverable.

4. **Separate making from checking.** Whoever produces the work shouldn't be the one who accepts it. Checks should try to disprove claims, including the unstated claim that nothing else broke, not add work of their own.

5. **Hold scope.** Do what the request needs and don't build beyond it. This applies to authors and reviewers alike.

6. **Stop honestly.** When something needs human judgment, stop and say so instead of guessing, and never quietly lower a bar to get to done.

## Where Flows Live

Flows and model profiles resolve through three roots in order.

1. The project's definitions in `<project>/.spark/definitions/`.
2. User definitions in `$SPARK_HOME/definitions/`, shared across projects.
3. The read-only bundled library in `$SPARK_HOME/bundled/`. Spark rewrites
   it on every start. Its `guides/` and `skills/` directories hold read-only
   references and portable Markdown skills.

Each root can contain `flows/` and `model-profiles/`. Assistant default
instructions come from `guides/assistant.md` (legacy project and user
`roles/assistant.md` customizations are still read for compatibility).
The first matching definition wins as a whole. Without a project, lookup
starts with user definitions. Every flow can be launched.

Editor saves write the changed files into the project's definitions; Spark
runs no Git there, and versioning them is the operator's choice. Saving a
bundled flow first copies it into the definitions. Deleting a project copy
reveals the next matching flow; bundled flows cannot be deleted.

Flows keep durable working data (checkouts, ledgers, generated scripts) in
the project's private work area, outside the project: Spark supplies it to
every run of the project, root and child alike, as the context binding
`internal.project_work_dir` and to every tool and agent shell as
`SPARK_PROJECT_WORK_DIR`.
Each flow uses its own subdirectory, such as `checkouts/` or
`spec-implementation/`. An agent node that needs the path declares
`internal.project_work_dir` in `contracts.reads_context`. The area outlives
runs and project removal; Spark never cleans it, so a flow that creates
something there removes it when it is done with it. Write nothing for this
into the project's `.spark/` and no ignore file. A Git worktree there still
belongs to its source repository: it stays usable only while that repository
does, and moving it breaks it.

Spark assembles a flow's directory into one `FlowDefinition`. The editor's
structured mode loads and saves that form as JSON, and the server writes it
into the directory, rewriting only the files that changed. The
editor's file view shows and saves the flow's files with their exact text.

## Minimal Flow

```
examples/minimal/
  flow.md
  start.md
  plan.md
  done.md
  failed.md
```

`flow.md`:

```markdown
---
type: Flow
id: simple_linear
title: Simple Linear Workflow
description: Plan, implement, and summarize a small change.
schema_version: '2'
---

Inspect the repository, make one targeted improvement, and summarize it.
```

`start.md`:

```markdown
---
type: start
title: Start
routes:
  next:
    to: plan
    description: Enter the first workflow step.
---
```

`plan.md`:

```markdown
---
type: agent_task
title: Plan
contracts:
  response: decision_envelope
routes:
  done:
    to: done
    description: The plan is complete and recorded.
  unfinished:
    to: plan
    description: Required planning work remains and can be continued in the same session.
  blocked:
    to: failed
    description: Planning cannot complete without unavailable input or authority; record the blocker in notes.
---

Inspect the repository and plan the work. Choose `done` once the plan is
complete. Respond with ONLY a JSON decision envelope.
```

`done.md`:

```markdown
---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---
```

`failed.md`:

```markdown
---
type: exit
title: Failed
config:
  result:
    name: blocked
    outcome: failure
---
```

## flow.md

`type: Flow`, plus the flow-level fields:

- `id`: stable flow id, using letters, digits, `_`, or `-`.
- `title` and `description`: catalog metadata shown by `spark flow list --text`.
  Write `description` as a concise 1–3 sentence decision entry that tells a
  caller *when* to choose the flow (including key contrasts with sibling flows,
  and explicitly marking internal child subflows or example flows at the start
  so callers do not pick them for top-level work) alongside what it does and
  what it produces.
- `schema_version`: required; the only accepted value is `'2'`. A missing
  version or `'1'` is rejected.
- `inputs`: launch inputs with `key`, `label`, `type`, `description`, `required`,
  and optional `default`. Mark a `string` written over several lines, such as
  a bug report or an objective, `multiline: true`: the launch form gives it a
  text box. Other strings, such as a path or a version, get one line.
- `defaults`: common model, provider, reasoning, and retry defaults.
- `metadata` and `extensions`: compatibility and experimental metadata.

The body is the flow's goal.

## Node Files

Each node is `<node id>.md`. Node ids use letters, digits, `_`, or `-`; `flow`,
`index`, and `log` are reserved.

- `type` is the node kind: `start`, `exit`, `agent_task`, `human_gate`,
  `switch`, `parallel`, `fan_in`, `tool`, `subflow`, or `map`.
- `title` is the node label.
- `description`, `config`, `runtime`, `contracts`, `manager`, `retry`,
  `execution`, `ui`, and `extensions` keep the `FlowNode` field names
  and shapes. `config` holds the kind's settings without `kind` (the `type`
  sets it) and without the field the body carries.
- `routes` maps each decision the node can produce to its transition (see
  Decisions and Routes). `exit` and `parallel` nodes have no routes.
- `model_profile` selects model defaults for an `agent_task` (see Model Profiles).

The body depends on the kind:

- `agent_task` and `human_gate`: the prompt.
- `exit`: its `result_summary_prompt`.
- `tool`: exactly one fenced code block holding the command.
- Every other kind: empty. The loader rejects text it would otherwise ignore.

`index.md` and `log.md` are OKF-reserved and ignored. Any other file or
directory, hidden ones included, is an error.

## Context Keys

A run's context is a flat map of dotted keys, and every key is literal: no
shorthand (`review.summary` never means `context.review.summary`), no
nested-object lookup and no trimming. A flow owns every `context.*` key;
Spark owns every other key.

- A flow writes only `context.*` keys: its `inputs`,
  `contracts.writes_context`, tool `output_map` destinations, subflow
  `output_map` parent keys and map `config.outputs_to`.
- A node reads through `contracts.reads_context`, a switch's `config.on`,
  tool `env_map` values, `runtime.workdir_from`,
  `manager.child_workdir_from`, subflow `input_map` values, map
  `config.items_from`, `context.*` entries in map `config.input_map`, and the
  keys in `manager.stop_condition`. It may read `context.*` keys and the Spark
  keys below; every other Spark key is private.
- Every `context.*` key a node reads needs a possible source: a flow input,
  or a write on a node that can run before it. A parallel branch's writes
  are visible only later in that branch, never to a sibling, the join or
  anything after it. A node's own write counts only when a loop can bring
  execution back to it.

Validation names the node, field and key of every violation.

| Data | Readable Spark keys |
| --- | --- |
| Run identity and directories | `internal.run_id`, `internal.root_run_id`, `internal.run_workdir`, `internal.runs_dir`, `internal.project_work_dir` |
| Parallel results | `parallel.results` |
| Latest human response | `human.gate.selected`, `human.gate.label`, `human.gate.note` |
| Latest tool result | `tool.output`, `tool.exit_code` |
| Child run telemetry | `stack.child.run_id`, `stack.child.status`, `stack.child.outcome`, `stack.child.outcome_reason_code`, `stack.child.outcome_reason_message`, `stack.child.active_stage`, `stack.child.completed_nodes`, `stack.child.route_trace`, `stack.child.failure_reason`, `stack.child.failure_kind`, `stack.child.retry_count`, `stack.child.retry_counts`, `stack.child.artifact_count`, `stack.child.event_count`, `stack.child.checkpoint_timestamp`, `stack.child.latest_event_at`, `stack.child.started_at`, `stack.child.ended_at`, `stack.child.intervention`, `stack.child.intervention_status`, `stack.child.intervention_delivery_mode`, `stack.child.intervention_reason` |

## Decisions and Routes

A node that completes produces exactly one decision, and `routes` declares
every decision it may produce. `routes` is a YAML map, never a list:

```yaml
routes:
  ready:
    to: validate
    description: The review is complete and no blocking issue remains under this node's stated acceptance criteria.
  fix:
    to: implement
    description: The completed review found concrete defects requiring another implementation pass; record actionable findings.
```

- Each key is a decision ID matching `[a-z][a-z0-9_]*`; duplicate keys are a
  parse error.
- Each entry has `to`, an existing node id. `description` is required
  (nonempty) on `agent_task` and `human_gate` nodes, where it steers the
  agent or explains the human choice, and optional on other node kinds.
  Optional `label` is display text and optional `extensions` is presentation
  metadata; neither affects routing. Several decisions may target one node.
- Optional `clears_context` lists flow-owned `context.*` keys (non-empty, no
  surrounding whitespace, no duplicates) that the runtime removes from the
  active context immediately after selecting that route and before entering
  the target node. Use it on loop-back or branch-reset routes to clear stale
  state without needing a separate tool node. Keys in `clears_context` do not
  count as write sources for context-reachability analysis and do not need to
  appear in the source node's `contracts.writes_context`.
- There are no conditions, weights, fallback or default routes. The runtime
  looks the decision up in the map; a decision missing from the map fails the
  run with `no_matching_route`.

Where each decision comes from depends on the kind:

| Kind | Decision |
|---|---|
| `start` | Built-in `next`, its only route. |
| `agent_task` | The agent's decision envelope. |
| `tool` | The exit-code map or the JSON decision field (see Tool Decisions). |
| `switch` | A context value compared with declared cases (see Switches). |
| `human_gate` | The person's choice; the routes are the choices. |
| `parallel` | None; the fork enters its join (see Parallel Branches). |
| `fan_in` | Built-in `next`, its only route. |
| `subflow` | The child's result, mapped through `config.results` (see Subflows). |
| `map` | Built-in `done`, `empty`, `partial`, or `failed` (see Dynamic Map). |
| `exit` | None; it ends the run with its declared result. |

### Agent Decisions

An `agent_task` sets `contracts.response: decision_envelope`. The agent
answers with one JSON object:

```json
{"decision": "ready", "context_updates": {"context.review.summary": "..."}, "notes": "..."}
```

Only `decision` is required. `context_updates` follows the node's
`contracts.writes_context`, and `notes` carries the evidence for the decision.
Any other key, a missing or undeclared decision, or malformed JSON is a
contract error; the runtime asks the agent to repair it within the bounded
repair attempts, then fails the node. Plain text never counts as a decision.

The runtime appends the response contract and the node's decisions, each with
its target and description, to the prompt. Write the prompt around the
decision IDs, for example "choose `fix` when the review found blocking
defects", and keep its acceptance criteria and context contract.

A negative judgment such as `fix`, `rejected` or `gaps` is a completed
execution with an ordinary decision. Give every agent an honest inability
decision, conventionally `blocked` to a failure exit, and distinguish it from
a completed review that found defects. A bounded step with work genuinely left
may choose `unfinished` back to itself.

### Execution Errors

Provider and transport errors, spawn failures, timeouts and exhausted response
repair are execution errors, never decisions: no route handles them. Retryable
errors retry under the node's retry settings; otherwise the node fails and the
run fails with its evidence. Long-running work stays inside the invocation:
the agent waits for and polls the commands it starts instead of answering
early.

## Exits

An exit has no routes and declares the run's result in `config.result`:
`name` uses the decision ID syntax and `outcome` is `success` or `failure`. A
flow may have several exits; exits sharing a name must agree on outcome.
Reaching an exit completes the run with that outcome, so a completed run with
outcome `failure` is not a success. Every non-exit node must have a path to an
exit, and a node without a route to follow never ends the run successfully.

The bundled flows expose two results: `completed` (`success`) from their done
exit and `blocked` (`failure`) from `failed.md`. Context values never override
the reached exit's result.

## Model Profiles

Use a model profile when several steps should share a
model choice. A file such as `model-profiles/review.md` has an empty body.

```markdown
---
type: ModelProfile
title: Review
provider: claude-code
model: claude-opus-5-5[1m]
reasoning_effort: high
---
```

Only `type` is required. The optional fields are `title`, `description`,
`provider`, `model`, `reasoning_effort`, `reasoning_summary`, `service_tier`
and `session_config` (ACP controls). Use a name beginning with a letter or
underscore, followed by letters, digits, underscores or hyphens. The bundled
`authoring` and `review` profiles leave all settings inherited. To customize
one across projects, put the file in `$SPARK_HOME/definitions/model-profiles/`.

On a workflow step, keep instructions in the prompt. Use `runtime.isolated`
when sharing a provider session would compromise independent judgment.

```yaml
type: agent_task
title: Review the change
model_profile: review
runtime:
  isolated: true
```

An unknown profile fails validation. Spark records the selected file's hash
in the run manifest. Retries and snapshot continuations keep the original
profile settings. New launches and continuations by flow name read the
current definition.

### Model precedence

A run resolves each agent node's settings once, at launch, from these layers,
highest first: the launch's override for the node (`node_overrides`), the node
(`node.execution`), a `type: map` item's flat `execution_field` override (for
`map` child runs only), the model profile, the launch request, the flow's `defaults`,
then the workspace settings.
The node's harness is the highest layer's `llm_provider`. A
child flow or continuation resolves again with its own flow's `defaults`. The
layer that selects the harness owns the selection whole: its model, reasoning
effort, service tier and other controls. Layers below it contribute nothing,
even when they name the same harness, so a node that names a harness without
a model gets no model from below. Layers above it that select no harness
adjust it: each of their settings applies over the owner's, and one naming a
model drops the owner's service tier unless it sets its own.

## Writing independent reviews

Write the review instructions in the step's prompt. Name what is under
review, which evidence the reviewer can inspect, what would disprove the
claim, and how to report an incomplete check. A reviewer's session should
start fresh on every visit. Set `runtime.isolated: true` and give it the
original request and the work to check through `contracts.reads_context`.
A model profile alone has no effect on the prompt or session.

For example, a change review might ask the reviewer to try to reproduce
a reported fix at the nominated commit, cite the test output or source
path supporting each conclusion, and report anything it could not verify.
A passing summary from the author still needs independent verification.

In a revision loop, tell the author how to fix, contest with checkable
evidence, or escalate each finding without changing the requirements.
Tell the reviewer to recheck contested evidence and withdraw disproved
findings. Declare the context keys for both directions and bound the loop.

## Conversation Instructions And Skills

Conversations use default assistant instructions from `guides/assistant.md`
(legacy project and user `roles/assistant.md` customizations are still read
for compatibility), optional per-conversation custom instructions set by the
local owner (`spark conversation instructions <handle> --message <text>` or
`--clear`, up to 32 KiB, with no automatic memory; keep durable notes in a
dedicated subdirectory under `$SPARK_PROJECT_WORK_DIR` per purpose), and
portable Markdown skills in `$SPARK_HOME/bundled/skills/<name>/SKILL.md`
(including `coordinator`, `chief-of-staff`, coordination skills, and multi-run
workflow skills). The workflow engine handles deterministic execution, enforced
human gates, and crash/retry/continue recovery.

Workflow nodes reject `role`. When updating a custom flow, move the relevant
instructions into each step, use `model_profile: authoring` or
`model_profile: review` for shared model choices and set `runtime.isolated`
on steps that require a fresh session. Remove `runtime.session` from those
steps. A profile file uses `provider` and `model` in place of the execution
fields `llm_provider` and `llm_model`.

## Sessions

Every `agent_task` node runs in a fresh provider session unless it sets
`runtime.session: <name>` (letters, digits, `_`, or `-`). Nodes with the same
session name continue one provider session, including a node re-entered in a
loop: the node's prompt, with its frame, is sent as the next
turn of that conversation.

```yaml
runtime:
  session: implementer
```

- In a root run, a session belongs to the run. In a child run, it belongs to
  the parent's subflow node: re-entering the same subflow node continues the
  child's sessions, and different subflow nodes never share one. Continues,
  retries and crash recovery keep sessions.
- Claude Code resumes the session (`--resume`), Codex resumes a persistent
  thread, and native providers reload the saved history from
  `<run dir>/sessions/<scope>/<name>.json`. When a stored session cannot be
  resumed, the node starts a fresh one and records a `continuity_reset` event.
- A launch fails unless every node sharing a session resolves the same
  provider and model (after aliases, profiles, overrides and
  inheritance), and a node whose provider differs from the one its session
  started with fails. Two nodes may not run in one session at once, so do not
  share a session across parallel branches.
- `runtime.isolated: true` requires a fresh session on every visit. Setting
  `runtime.session` on an isolated step fails validation, regardless of model.
  This concerns conversation history only. The step still sees its declared
  context and working directory.
- `session` and `isolated` are only allowed on `agent_task` nodes. The former `fidelity` and
  `thread_id` settings are rejected.

An `agent_task` node runs its agent in the run's working directory unless it
sets `runtime.workdir_from: <context key>`. The agent then runs in the
directory that key names, under the same rules as a subflow's
`manager.child_workdir_from` (see Subflows); a value that does not resolve
fails the node before the agent starts. `workdir_from` is only allowed on
`agent_task` nodes.

```yaml
runtime:
  workdir_from: context.workspace.path
```

Nodes sharing a session should use the same directory: Claude Code keys its
stored sessions by working directory, so a session resumed from a different
directory starts fresh with a `continuity_reset` event.

## Execution Locks

`flow.md` may declare an execution lock. Runs whose locks resolve to the same
identity queue and execute one at a time:

```yaml
execution_lock:
  scope: project
  key: software-development-integration
  conflict_policy: queue
```

`scope` must be `project`: identity comes from the repository containing the
run's working directory, so linked git worktrees share one lock. `key` must be
non-empty. `conflict_policy` is `queue`, the default. Child runs inherit their
parent's lock.

## Run Manifests

Each run records the files it used in `artifacts/flow/files.json`:

```json
{
  "files": {"org/flows/<flow>/<node>.md": "<sha256>", "bundled/model-profiles/<name>.md": "<sha256>"},
  "spark_version": "<version>",
  "sessions": {"implementer": ["work"]}
}
```

`sessions` lists the nodes of each
named session in the flow as launched, and is omitted when there are none. Launches, `flow_name` continues and
subflow children compute their own manifest; snapshot continues keep the
source run's.

## Tool Context Bindings

Tool nodes compose with context through two optional `config` maps:

- `env_map` binds context keys into named environment variables, so
  commands consume context without shell interpolation. Every binding must
  name a key that holds a non-null value or the node fails before the
  command runs.
- `output_map` parses the command's stdout as JSON and maps dotted paths
  inside it into `context.*` keys, each declared in
  `contracts.writes_context`. Commands used with `output_map` must print only
  JSON on stdout (redirect noisy tooling to `/dev/null` or stderr).

Every tool node also sets `tool.output` and `tool.exit_code` to its latest
result.

`prepare_workspace.md`:

````markdown
---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_RUN_ID: internal.run_id
  exit_codes:
    '0': done
  output_map:
    context.workspace.path: path
contracts:
  writes_context:
  - context.workspace.path
routes:
  done:
    to: implement
    description: The workspace is ready at the recorded path.
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "prepare_workspace: jq is required" >&2; exit 1; }
mkdir -p "${SPARK_PROJECT_WORK_DIR}/checkouts"
worktree="${SPARK_PROJECT_WORK_DIR}/checkouts/${SPARK_RUN_ID}"
git worktree add -b "spark/task/${SPARK_RUN_ID}" "$worktree" >/dev/null
jq -cn --arg path "$worktree" '{path: $path}'
```
````

## Tool Decisions

A tool node declares exactly one decision adapter in `config`:

- `exit_codes` maps exit codes (decimal integer keys) to declared decisions,
  as in `prepare_workspace.md` above. Every declared decision must be selected
  by some code. An unmapped exit code or signal is an execution error with
  the exit code and stderr as evidence.
- `decision_field` names a top-level field of the single JSON object the
  command prints on stdout; its string value is the decision. The command
  must exit 0: any nonzero exit, missing field, malformed output or undeclared
  value is an execution error.

A validation step that reports both results as decisions uses the JSON mode,
so only its wrapper's own failures are errors:

````markdown
---
type: tool
title: Validate
config:
  decision_field: decision
  env_map:
    SPARK_VALIDATION_COMMAND: context.task.validation_command
    SPARK_WORKSPACE_PATH: context.workspace.path
  output_map:
    context.validation.command_exit_code: command_exit_code
contracts:
  writes_context:
  - context.validation.command_exit_code
routes:
  passed:
    to: finalize_commit
    description: The configured repository validation command returned zero and its evidence was captured.
  rejected:
    to: diagnose_validation
    description: That command returned nonzero; diagnose the captured output before further implementation.
---

```sh
set -eu
cd "$SPARK_WORKSPACE_PATH"
status=0
sh -ec "$SPARK_VALIDATION_COMMAND" >/dev/null 2>&1 || status=$?
if [ "$status" -eq 0 ]; then decision=passed; else decision=rejected; fi
printf '{"decision":"%s","command_exit_code":%d}\n' "$decision" "$status"
```
````

Document the exit codes a script expects. Do not map every nonzero status to
a domain decision when that would hide setup errors: a `rejected` decision
should mean only that the check did not pass.

## Switches

A `switch` node routes on context data without running a command or an
agent. It reads `config.on` once, compares it with `config.cases` by exact
equality, and selects `config.otherwise` for any other present scalar:

```yaml
type: switch
title: Check Conflicts
config:
  cases:
    '0': clean
  on: context.integration.conflict_count
  otherwise: conflicts
routes:
  clean:
    to: finish_merge
    description: Integration preparation completed and the staged merge has zero unresolved conflicts.
  conflicts:
    to: resolve_conflicts
    description: Integration preparation completed and the staged merge contains unresolved conflicts.
```

- Case keys are JSON scalars: `'0'` is the number 0, `'true'` the boolean
  true, and `'"ready"'` the string ready (the string "0" is `'"0"'`). There is
  no truthiness or type coercion; null, arrays, objects and duplicate values
  (such as `0` and `0.0`) are rejected.
- `otherwise` is required. A missing key or a non-scalar value is an
  execution error, never `otherwise`.
- Each case and `otherwise` names a declared decision, and every declared
  decision is used by one of them.
- `on` is the switch's declared read, so it needs a source like any other
  read (see Context Keys).
- A switch writes no context. Computations belong in a tool.

## Human Gates

A `human_gate` node's routes are its choices: each `label` is the displayed
text and the key is the answer's value. The body is the question.

```markdown
---
type: human_gate
title: Human Review
routes:
  approve:
    to: ship
    description: The proposal is approved for shipping.
    label: Approve
  request_fixes:
    to: revise
    description: The proposal needs revision; record the reviewer's feedback.
    label: Request Fixes
  stop:
    to: failed
    description: Stop this workflow without approving the proposal.
    label: Stop Run
---

Review the proposed change. Approve it, request fixes, or stop the run.
```

The gate waits until a person picks a declared choice; an answer that names
none is rejected and the gate keeps waiting. A timeout never approves. Route a
stop choice to a failure exit; external cancellation still aborts the run.

## Run Result Summaries

Result summaries are enabled by default for root runs and disabled by default
for child runs (`subflow` and `map` children). Each exit node's optional
`config.result_summary` controls this per exit:

- Omitted (`None`): enabled for root runs, disabled for child runs.
- `result_summary: false`: disables summarization when the run reaches this
  exit (for example, when the raw artifact from the last step is already the
  deliverable, or to suppress summarization on a root exit).
- `result_summary: true`: forces summarization even on a child run.

```markdown
---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
  result_summary: false
---
```

When a run reaches an exit with summarization enabled — or fails with an
unhandled execution error, in which case the first non-disabled exit by node id
counts (unless every exit disables summarization) — the runtime executes one
summarizer agent whose working directory is the run's artifact root. It inspects
SQLite-backed run state via `spark run get`, `spark run checkpoint`, `spark run
journal`, and `spark run transcript` (each defaulting to `$SPARK_RUN_ID`) and
reads on-disk files under `logs/` (per-execution `prompt.md`, `response.md`,
and `status.json` under `logs/<node>/executions/…`, plus `tool_output.txt`) and
`artifacts/` directly; its markdown response becomes the run result shown in the
Runs view. The exit node's body, when present, overrides the default
instructions. A summarizer failure never fails the run; the result falls back to
the exit predecessor's response with the error recorded.

## Subflows

A `subflow` node's `config.flow_ref` names another flow directory. It resolves
relative to the directory that contains the parent flow's directory, so
`software-development/implement-change` would refer to
`software-development/workers/child` as `workers/child`.
The resulting name resolves through the roots like any flow, so a project copy
of a bundled child replaces it.

A subflow's child run normally inherits the parent's working directory, or an
authored static `manager.child_workdir`. To bind the child to a directory
produced by an earlier node, use `manager.child_workdir_from` with a context
key. The runtime validates that the resolved directory exists and is either
inside the run's working directory or a linked git worktree of the same
repository. Declaring both `child_workdir` and `child_workdir_from` fails the
node. Run working directories are immutable once a run starts; to run a single
agent step in another workspace, use the agent_task's `runtime.workdir_from`
(see Sessions) instead of a child run.

The child starts from the parent's context, with `config.input_map`
(`child_key: parent_key`) copying parent values into child keys. To hand child
values back, `config.output_map` (`child_key: parent_key`) copies each listed
child key into the parent when the child run ends, whether it succeeded or
failed; a listed child key that is absent clears the parent key. Every
`parent_key` must be listed in the subflow node's `contracts.writes_context`.
`stack.child.*` reports the child's status.

`config.results` maps each terminal result name the child can reach to a
local decision, and `routes` declares exactly those decisions. Every child
result must be mapped and every local decision used; several results may map
to one decision. Validation checks the mapping against the resolved child.

```yaml
config:
  flow_ref: workers/child
  results:
    completed: child_completed
    blocked: child_blocked
  output_map:
    context.task.summary: context.implementation.summary
contracts:
  writes_context:
  - context.implementation.summary
routes:
  child_completed:
    to: review
    description: The child reached completed; review its artifacts.
  child_blocked:
    to: review
    description: The child reached blocked; audit its evidence before continuing.
```

A child that reaches a failure exit has still completed, with its named
result. A child that fails with an execution, routing or contract error fails
the parent with the child's reason; it never maps to a result.

`implement.md`:

```markdown
---
type: agent_task
title: Implement
model_profile: authoring
runtime:
  workdir_from: context.workspace.path
contracts:
  response: decision_envelope
routes:
  ready_for_review:
    to: evaluate
    description: The implementation pass is complete and ready for independent review.
  unfinished:
    to: implement
    description: Required implementation work remains and can be continued in the same session.
  blocked:
    to: failed
    description: The task cannot be completed without unavailable input or authority; record the blocker in notes.
---

Implement the task in the current working directory. Choose `ready_for_review`
once the pass is committed. Respond with ONLY a JSON decision envelope.
```

## Parallel Branches

A `parallel` node forks into the branch entry nodes in `config.branches` and
names its paired `fan_in` in `config.join`. It has no routes.

```yaml
type: parallel
title: Review Design
config:
  branches:
  - codebase_check
  - critic
  - naive_reader
  join: fan_in
  max_parallel: 3
  tolerate_branch_execution_errors: true
```

- Each branch runs from its entry node under the same decision, error, retry
  and visit rules as the root. A branch ends when one of its routes reaches
  the paired join; the join itself runs once in the parent after every branch
  settles, and routes on with `next`.
- A branch may also end at a failure exit. Success exits inside a branch,
  routes that bypass the join, overlapping branch interiors and nested forks
  are rejected.
- A branch that reaches a failure exit stops the fork: running siblings are
  canceled, the join does not run, and the run completes with that exit's
  result.
- Any branch execution error fails the run by default. With
  `tolerate_branch_execution_errors: true`, provider, transport, spawn,
  timeout and exhausted-repair errors are recorded and the join still runs.
  Routing errors, `visit_limit_reached` and failure exits are never tolerated.

Branch contexts are never merged into the parent. Successors of the join read
`parallel.results`: one entry per declared branch, in declaration order, with
`id` (the branch entry node), `index`, `status` (`completed`, `error`,
`terminal_result` or `canceled`), that branch's own `context`, and an `error`
record for errors. Branches may therefore write the same key without
overwriting each other. A node that synthesizes branch work reads each
completed entry's `context` and reports missing or failed branches instead of
counting them as covered. Branches themselves start without `parallel.results`,
so an entry never contains an earlier fork's results.

## Dynamic Map

A `map` node fans out over a runtime JSON array in parent context, running one
child flow per item and writing the ordered results back to `config.outputs_to`.
Unlike `parallel`, the item count and dependencies come from context at runtime
rather than fixed branches in the flow definition.

```yaml
type: map
title: Run Tasks
config:
  flow_ref: workers/task
  items_from: context.tasks
  outputs_to: context.task_results
  max_parallel: 2
  id_field: id
  depends_on_field: depends_on
  execution_field: execution
  on_item_failure: continue
  input_map:
    context.task.id: item.id
    context.task.title: item.title
    context.task.index: index
    context.task.deps: dependency_outputs
    context.repo.branch: context.repo.branch
  output_map:
    context.worker.summary: summary
contracts:
  writes_context:
  - context.task_results
routes:
  done:
    to: synthesize
    description: Every item child run succeeded.
  empty:
    to: done
    description: The input array was empty; nothing to run.
  partial:
    to: synthesize
    description: Some items succeeded and others failed or were skipped.
  failed:
    to: failed
    description: No item completed successfully.
```

Required `config` fields:

- `flow_ref`: child flow reference, resolved relative to the parent flow's
  directory like `subflow`.
- `items_from`: `context.*` key holding a JSON array (must have an upstream
  source; a missing or non-array value fails the node).
- `outputs_to`: `context.*` key where the ordered result array is written (must
  be listed in `contracts.writes_context`).

Optional `config` fields:

- `max_parallel`: positive integer concurrency cap (default `4`). Set `1` to run
  items strictly sequentially in array order; values greater than `1` run ready
  items concurrently up to the cap.
- `id_field`: item object field carrying a unique, non-empty string ID per item.
- `depends_on_field`: item object field carrying an array of dependency item IDs
  (requires `id_field`). Items run as a DAG once every declared dependency has
  completed successfully; unknown IDs, self-dependencies, duplicates, or cycles
  fail the node before any child launches.
- `execution_field`: item object field holding an optional per-item execution
  override object (`llm_provider`, `llm_model`, `reasoning_effort`,
  `reasoning_summary`, `service_tier`, `session_config`, and `node_overrides`
  keyed by child node ID). The item's flat execution fields resolve above a
  child node's model profile and below `node.execution` and `node_overrides`
  (`node_overrides > node.execution > map_item_execution > profile > launch_request > flow.defaults > workspace`).
- `on_item_failure`: `fail_fast` (default) cancels in-flight siblings and skips
  unstarted items on the first failure; `continue` keeps scheduling ready items
  and marks transitive dependents of failed items `skipped`.
- `input_map`: maps child `context.*` keys to item or parent sources. Supported
  sources are `item` (whole item value), `item.<path>` (dotted field path on an
  item object; missing paths are omitted), `index` (0-based array index),
  `dependency_outputs` (object keyed by dependency item ID mapping to each
  dependency's extracted `outputs`; requires `depends_on_field`), and
  `context.*` (parent context key, validated as a declared read).
- `output_map`: maps child `context.*` keys to field names extracted into each
  item record's `outputs` object.

Each entry written to `outputs_to` matches the original `items_from` order and
records `index`, optional `id`, `status` (`completed`, `failed`, `skipped`, or
`canceled`), `outcome`, optional `run_id`, optional `failure_reason`, and
`outputs`.

Allowed routes on a `map` node:

- `done` (required): every item succeeded; also taken when `items_from` is empty
  and `empty` is not declared, or when some items succeeded under `continue` and
  `partial` is not declared.
- `empty` (optional): `items_from` is `[]` (writes `[]` to `outputs_to`).
- `partial` (optional, allowed only when `on_item_failure: continue`): some
  items succeeded while others failed or were skipped (or all failed when
  `failed` is not declared).
- `failed` (optional): an item failed under `fail_fast`, or zero items succeeded
  under `continue`. When neither `failed` (nor `partial` under `continue`) is
  declared, the node fails with an execution error.

## Loops and Visit Limits

A visit is one entry into a node through routing. Every node may be visited
32 times per run; `runtime.max_visits` sets its own limit. Counts cover the
whole run: crash recovery, retries and continues keep them. A child run counts
its own nodes, and each fork invocation counts its branch nodes from zero.

The runtime selects the decision's route, then checks its target's visits. A
target that has used all its visits fails the run with
`visit_limit_reached`, naming the node, decision, target, count and limit; the
runtime never picks a different route instead. Agents still see every
decision, with exhausted targets marked as ending the run, so a visit limit
never changes what an honest decision is.

A loop limited to three diagnosis passes fails on the fourth rejection:

```yaml
# validate.md
routes:
  passed:
    to: finalize_commit
    description: ...
  rejected:
    to: diagnose_validation
    description: ...
# diagnose_validation.md
runtime:
  max_visits: 3
```

To continue at a limit rather than fail, make the choice an explicit decision
in the prompt, for example a reviewer that chooses between `rereview` and
`done`, and size `max_visits` so the honest decisions fit.

### Author and Isolated Reviewers

The bundled `software-development/design-change` flow combines dynamic map drafts,
sessions, isolated reviewers and a visit limit:

- `prepare_drafts` builds `context.explore.items`: two items (`smallest` and
  `cleanest`) inheriting the authoring profile when `context.request.models` is
  unset or empty, or two per entry with per-item `execution` overrides when
  `context.request.models` is provided. `explore` (`type: map`) runs
  `software-development/draft-approach` for each item in parallel using the
  `authoring` profile, writing short approaches to `context.explore.drafts`
  without changing any files.
- `choose` starts fresh with the `review` profile and picks one draft
  from `context.explore.drafts` against the request, recording why the others
  lost and any facts from them the design should use. `route_request` skips
  `prepare_drafts`, `explore`, and `choose` when `context.request.artifact_path`
  names an existing design.
- `draft` and `resolve` use the `authoring` profile and share `session: designer`,
  so the author keeps everything it learned while drafting.
- A `parallel` node, `review`, forks into branches with the `review` profile
  and `runtime.isolated: true`. Each reviews through one lens and reads
  the document's path, never the author's reasoning. `critic`, `readiness` and
  `zoom_out` also read the request and constraints to judge fit, while
  `codebase_check` and `naive_reader` read only the document, which has to stand
  on its own. Each reviewer chooses `done` to the join
  and writes its complete findings to `context.review.lens_findings`, which
  lands in its own `parallel.results` entry. A response reaches later nodes
  only through the keys it writes.
- `review` tolerates branch execution errors, so a reviewer whose provider
  fails is recorded rather than failing the run.
- `synthesize`, after the `fan_in`, merges the reviewers' findings from
  `parallel.results` into one list without judging them again, and reports a
  branch that did not complete as a Blocker under its lens.
- `resolve` fixes each finding, contests it with checkable evidence, or asks
  the owner, then chooses `rereview` (back to `review`) or `done`. `review`
  sets `max_visits: 3`. Once `rereview` is marked out of visits, `resolve`
  chooses `done` and lists the unreviewed changes under Open questions;
  choosing `rereview` anyway fails the run with `visit_limit_reached`.

The approach is adapted from the elephant/goldfish model
([google/elephant-goldfish-model](https://github.com/google/elephant-goldfish-model),
Apache-2.0): an author who holds the context, reviewers who judge the
document without the author's reasoning, findings settled by fix, contest or escalation, and a bounded
re-review.

## Validation

Validate a flow directory before launching:

```bash
spark flow validate --dir <project>/.spark/definitions/flows/examples/my-flow --text
```

Validation assembles the directory into a `FlowDefinition`, applies semantic
rules, and then verifies the runtime graph derived from the typed model. It
checks decision IDs and descriptions, route targets, each kind's decision
domain, exit results, tool, switch, subflow and map mappings, fork structure,
reachability from start and a path from every node to an exit. Removed
settings — `condition` and `weight` on routes, `conditional` nodes,
`runtime.error_policy`, `allow_partial`, `auto_status`, `goal_gate`,
`retry_target`, `fallback_retry_target`, `join_policy`, `join_k`,
`join_quorum` and human gate `config.decisions` — are rejected, not ignored,
and `context.workflow_outcome` has no effect on how a run ends.
A directory inside `<project>/.spark/definitions` resolves model profiles
through project definitions, then user definitions, then the bundled library; `--project <path>` names the
project for a directory elsewhere. `spark flow validate <name> --project <path>`
validates a stored flow as that project resolves it.
