---
type: agent_task
title: Check the Handoff
role: adversarial-reviewer
contracts:
  reads_context:
  - context.request.objective
  - context.request.constraints
  - context.plan.draft
  writes_context:
  - context.plan.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: There is no basis to check the plan. Record the missing input.
  done:
    to: done
    description: The handoff states the executable steps and any decision still needed.
---

Check `context.plan.draft` against `context.request.objective`, any `context.request.constraints` and the repository. Walk the sequence as an implementer. Check that referenced paths and checks exist where claimed, prerequisites come first and the tests observe the outcome. Preserve the user’s decisions and remove unrequested work. Keep this review read-only.

Write `context.plan.report` as a concise handoff with the goal, settled constraints, ordered changes, dependencies and checks. Flag any step blocked by a real incompatibility, give its evidence and name the smallest decision needed to proceed. Stop at the plan.
