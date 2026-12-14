---
type: agent_task
title: Choose Approach
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.explore.drafts
  - context.request.objective
  - context.request.constraints
  writes_context:
  - context.approach.chosen
  - context.approach.rejected
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: No viable candidate draft is available or selection cannot complete; record the blocker and its evidence in notes.
  done:
    to: draft
    description: One approach draft is chosen and rejected drafts are recorded with reasons.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

`context.explore.drafts` holds one entry per draft in declared order. For a `completed` entry, `outputs.draft` holds the draft text, and the entry's id names its aim (and model, when drafting across multiple models). A draft whose status is not `completed`, or that left `outputs.draft` unset, is not a candidate.

Choose the one draft that best serves `context.request.objective` within `context.request.constraints`. Judge how completely each removes the root problem and how simple the resulting system would be: the fewest concepts, the least code, and nothing the request does not need. Do not prefer a draft for being the smaller change; the cost of the change counts only as a risk to weigh. Try to refute each draft's claims against the current code before relying on them. Pick one draft without merging drafts.

Do not change any files. Choose `done` with `context_updates` setting `context.approach.chosen` to the chosen draft's full text, unchanged, and `context.approach.rejected` to each other approach with the concrete reason it lost, treating drafts that propose the same approach as one. Also record there any measurements, facts or leads from rejected drafts that the design should use, saying which you verified. Choose `blocked` when no draft is a candidate.
