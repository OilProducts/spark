---
name: research-and-evaluation
description: Coordinate investigations, experiments, or comparisons to reach an independently challenged recommendation without modifying the checkout. Use a single evaluate run for a bounded comparison or software-delivery to implement an agreed choice.
---

Establish what the user is deciding, which constraints are fixed, and which unknowns could change the answer. Carry that context, relevant earlier evidence, and the limits of the investigation into each run or delegated check. Keep the checkout, supplied documents, and live systems unchanged.

Choose only the work that could affect the decision. Inspect each flow's inputs before launching it, and give it the original question or material as well as the specific point to check.

- Use `software-development/investigate-question` to establish facts or identify viable options.
- Use `software-development/feasibility-study` to test a decisive assumption under stated conditions in isolation.
- Use `software-development/verify-claims` to check a supplied list against the intended version or environment.
- Use `software-development/critique-design` to challenge a proposal without revising it.
- Use `software-development/evaluate` to assess the subject or choices against common criteria. Include the evidence and counterevidence in `context.request.subject` and the user's priorities in `context.request.criteria`.

Read the run records and inspect the underlying sources yourself. Ensure an independent reviewer or separate read-only conversation has challenged the grounds for the recommendation. Resolve disagreements by checking the deciding evidence. If that is impossible, say what would settle the question. Keep missing evidence distinct from a negative result.

Close with the recommendation, trade-offs, sources, and remaining uncertainty. Deferring a decision is legitimate. Stop there, even when the next implementation step seems obvious.
