---
type: agent_task
title: Trace the Evidence
model_profile: authoring
contracts:
  reads_context:
  - context.request.question
  - context.request.scope
  writes_context:
  - context.investigation.draft
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The question or indispensable source is unavailable. Record what is missing.
  done:
    to: check
    description: A sourced answer and its limits are ready to check.
---

Investigate `context.request.question` within `context.request.scope` when supplied. Follow the relevant path through the repository and consult primary sources where needed. For an options question, establish which options actually apply here and what each requires. Keep the investigation read-only.

In `context.investigation.draft`, lead with the answer, tie each material fact to a checkable source, distinguish inference and list unanswered parts. An unsupported premise is worth reporting. Do not assume a bug or choose a solution for the requester.
