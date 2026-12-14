---
type: agent_task
title: Challenge the Recommendation
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.subject
  - context.request.criteria
  - context.evaluation.draft
  writes_context:
  - context.evaluation.report
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The evaluation cannot be checked at all. Record the reason.
  done:
    to: done
    description: The report states what can be recommended, including when the evidence is insufficient.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Challenge `context.evaluation.draft` against `context.request.subject` and any `context.request.criteria`. Check the sources that decide the recommendation. Test the strongest case against it and look for options judged by different standards. Keep the review read-only.

Write `context.evaluation.report` with the recommendation warranted after that challenge, the comparison against each criterion, decisive evidence, trade-offs and remaining uncertainty. Explain which observation or priority would change the answer. If the evidence leaves a tie or supports no option, say so. Stop at the recommendation.
