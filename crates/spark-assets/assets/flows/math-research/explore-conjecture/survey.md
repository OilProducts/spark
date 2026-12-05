---
type: agent_task
title: Survey
contracts:
  reads_context:
  - context.request.problem
  - context.request.focus
  writes_context:
  - context.survey.summary
  - context.survey.plan
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Survey cannot complete without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: experiment
    description: survey.md and the experiment plan are written and ready for experimentation.
---

Survey the problem stated in `context.request.problem` (narrowed by `context.request.focus` when present) without running experiments yet.

- Read `DOSSIER.md` first per `AGENTS.md` dossier discipline: do not re-derive results it records, and do not re-run attacks it records as failed without a new reason.
- Restate the problem precisely and record what is known — including whether the problem or nearby cases are already resolved in the literature, labeled per `AGENTS.md` rules.
- Design a small set of concrete computational experiments the installed engines can run (SAT via `cadical`/`kissat` with DRAT certificates, SMT via `z3`/`cvc5`, graph enumeration via `nauty-geng`, number theory via `PARI/GP`, optimization via `CBC`/`CSDP`, or bespoke Python/C programs).
- Write the survey and experiment plan to `survey.md`, set `context.survey.summary` and `context.survey.plan` in `context_updates`, and choose `done`.
