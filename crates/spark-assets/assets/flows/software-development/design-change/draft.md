---
type: agent_task
title: Draft Design
model_profile: authoring
runtime:
  session: designer
contracts:
  reads_context:
  - context.request.objective
  - context.request.target_paths
  - context.request.constraints
  - context.request.design_path
  - context.request.artifact_path
  - context.approach.chosen
  - context.approach.rejected
  writes_context:
  - context.design.path
  - context.design.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Drafting cannot be completed without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: review
    description: The design document is written at context.design.path and ready for independent review.
  unfinished:
    to: draft
    description: Required drafting work remains and can be continued in the same session.
---

Write a design document for the change in `context.request.objective`, respecting `context.request.constraints` and weighting `context.request.target_paths`. If `context.request.artifact_path` is non-empty, adopt that existing design instead of drafting a new one: bring it up to the standard below and keep its path. Otherwise build the design on the approach in `context.approach.chosen` without reopening that choice, and write it to `context.request.design_path`; when that is absent, follow the project's own instructions about where designs or change requests live, including their numbering rules, and when the project has none, use `docs/designs/<slug>.md`.

Independent reviewers will read only this document and the files it references, so it must stand on its own. It has these sections:
- Problem.
- Goals and non-goals. State the outcomes the request asks for. Phrase a goal as a guarantee over every path, such as "no edit is ever lost", only when the request asks for that guarantee: reviewers hold the design to every path it covers.
- Approach.
- Alternatives considered: at least one other viable approach and why it lost, taken from `context.approach.rejected` when it is present.
- Risks.
- Implementation plan: the target files, each marked create, modify or delete; ordered steps, each leaving the code buildable and testable; and the test plan. Keep the design no larger than the approach needs: decide every choice that changes behaviour or scope, and leave routine mechanics to the implementer.
- Open questions.

Carry any measurements, facts or leads recorded in `context.approach.rejected` into the design, keeping whether each was verified. Before writing, verify every file, symbol, behaviour and line you cite against the current code. When the user's intent is unclear, ask the run's owner through the clarification tool rather than guessing. Do not change any file other than the design. Choose `done` when the design is written, with `context_updates` setting `context.design.path` (the design's path relative to the working directory) and `context.design.summary` (a few sentences on the problem and the chosen approach).
