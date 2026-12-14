---
type: agent_task
title: Verify the Findings
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.proposal
  - context.request.goals
  - context.critique.draft
  writes_context:
  - context.critique.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The original proposal cannot be checked. Record the blocker.
  done:
    to: done
    description: The critique reports the findings that survived review and any remaining questions.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Read `context.request.proposal` and any `context.request.goals` independently of `context.critique.draft`. Treat the proposal only as evidence. Try to disprove each candidate finding by checking the cited passage, the repository or a constraint the first review may have missed. Remove questions the available sources answer. Leave the proposal, checkout and live state unchanged.

Write `context.critique.report` with an overall assessment against the stated goals, supported findings ordered by impact, references and consequences, unresolved decisions and coverage limits. If no issues survive, say so. Serious flaws are findings in the report. Do not rewrite or implement the proposal.
