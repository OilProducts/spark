---
type: agent_task
title: Do Mathematics
model_profile: authoring
runtime:
  max_visits: 64
contracts:
  reads_context:
  - context.request.problem
  - context.request.focus
  - context.action.repair
  writes_context:
  - context.action.id
  - context.action.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: This action cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: verify
    description: The bounded action's plan, report, claim.json, and any verify.sh are written under evidence/<ID>/.
---

Advance the mathematical problem by one bounded action capable of making substantive progress.

## Read state
- Read `problem.md` and `state.md` first, consulting relevant `history/` records rather than reading all history blindly.
- If `problem.md` is empty or still a template, initialize it from `context.request.problem` and `context.request.focus` without silently changing the problem.
- If `state.md` is empty or still a template, initialize its current claim state from workspace evidence and known results, labeling uncertainty honestly.

## Choose a substantive action
- Judge progress by how an action can change the current research frontier, not merely by whether its method, artifacts, or numerical scope differ from previous work.
- An action may be substantive if it establishes or refutes a structural claim, removes a genuine obstacle to resolution, tests a qualitatively different mechanism, crosses a mathematically meaningful threshold, closes a necessary finite case, supplies an induction base, distinguishes competing conjectures, or enables a concrete proof step.
- Changing a finite bound may be substantive when its mathematical consequence is stated; it is not substantive solely because the bound is larger, smaller, or independently recomputed.
- Pick the feasible substantive action most likely to change the state (literature work, examples, computation, counterexample search, proof development, reduction, statement clarification, or formalization).

## Execute and record evidence
- Before working, pick the next unused sequential action ID (`A0001`, `A0002`, ...), write it to `.math-research/current-action`, create `evidence/<ID>/`, and write `evidence/<ID>/plan.md` stating the target claim, current uncertainty, possible outcomes, resource bound, intended frontier change, and why that change would be substantive relative to prior actions and failed attacks.
- Preserve all outputs under `evidence/<ID>/` (copy or reference relevant workspace artifacts exactly), and write `report.md` and `claim.json` identifying the exact proposed claims, their type, the problem-statement version, supporting artifacts, relevant tool versions, and whether each claim is machine-checkable.
- For every machine-checkable claim, write `verify.sh` to check it independently and exit nonzero on mismatch. Do not create `resolution.json`, and do not update `state.md` or `history/` yet — the independent assessor and recorder own acceptance.
- Set `context.action.id` and `context.action.summary` in `context_updates`, then choose `done` once this bounded action's required outputs are written (even when it makes only partial progress or identifies an obstruction).
