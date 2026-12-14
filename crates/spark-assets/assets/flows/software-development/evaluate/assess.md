---
type: agent_task
title: Apply Common Criteria
model_profile: authoring
contracts:
  reads_context:
  - context.request.subject
  - context.request.criteria
  writes_context:
  - context.evaluation.draft
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The subject or purpose cannot be determined. Explain what is missing.
  done:
    to: challenge
    description: The assessment and its evidence are ready to challenge.
---

Read `context.request.subject` and any `context.request.criteria`. Identify what would make the subject suitable for the user. Separate hard requirements from preferences. When criteria are missing, make the few necessary assumptions explicit. Use the same criteria and standard of evidence throughout. Inspect relevant sources without editing files, running a redesign or changing live state.

Record `context.evaluation.draft` with a finding per criterion, evidence, limitations, trade-offs and a provisional recommendation. For a single subject, assess it against the need. For alternatives, explain where the choice turns. Mark unavailable evidence explicitly and avoid invented scores.
