---
type: agent_task
title: Resolve Findings
model_profile: authoring
runtime:
  session: designer
contracts:
  reads_context:
  - context.design.path
  - context.review.findings
  writes_context:
  - context.review.contested
  - context.design.summary
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: Findings cannot be resolved without unavailable input or authority; record the blocker and its evidence in notes.
  done:
    to: done
    description: All findings are settled with no substantive design changes or missing reviewer lenses requiring re-review (or re-review visits are exhausted and remaining items are recorded under Open questions).
  rereview:
    to: review
    description: Substantive design changes were made or a reviewer lens failed/did not complete, requiring another independent review round.
  unfinished:
    to: resolve
    description: Resolving findings remains in progress and can be continued in the same session.
---

When you receive review findings, fix each substantiated issue within scope. Contest a finding that conflicts with the goals, expands scope or describes an unreachable failure, citing a requirement, file and line, or reproducible result. Ask the run's owner when intent is unclear or requirements conflict. Keep each finding’s severity and the original requirements intact.

`context.review.findings` lists the reviewers' findings on the design at `context.design.path`. A finding is a required change only when the design is wrong, misses a requirement, or includes a part the request does not need. Resolve each one; record any findings you contest, each with its evidence, in `context.review.contested` (or set it to null when you contest nothing). You may decline any finding whose fix would add work beyond the request, citing the request, a stated non-goal or the project's own instructions as evidence. Decline a finding that does not name what reaches it in real use, citing that. A finding whose problem starts with "Pre-existing:" is a defect the change neither causes nor worsens: list it under Open questions as a follow-up and do not design its fix unless the request asks for it.

When a fix is needed, prefer one that narrows or deletes over one that adds a mechanism such as a lock, guard or new state. When a goal the request does not ask for is what makes a case required, narrow the goal instead. Review must not grow the design beyond the request: before choosing `rereview`, compare the design's scope with the request and cut what the request does not need. Edit the design, and do not change any other file. Add or update a Review section in the design listing each contested or declined finding with its evidence, and each escalation with its answer, so later readers do not raise them again.

Choose `rereview` if you made substantive changes to the design OR if any reviewer lens failed or did not complete (reported as a missing-lens Blocker in `context.review.findings`); otherwise choose `done`. When the `rereview` decision says its target has used all its visits, choose `done` instead, and list any unreviewed changes and any failed or incomplete reviewer lenses under Open questions as not reviewed. Record any findings you leave unresolved under Open questions. With either decision, set `context_updates` for `context.design.summary` to the problem and approach, what review changed, the contested and declined findings, and the open questions.
