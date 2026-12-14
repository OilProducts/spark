---
type: agent_task
title: 'Lens: Safety & Security'
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.objective
  writes_context:
  - context.audit.lens_findings
  response: decision_envelope
routes:
  blocked:
    to: fan_in
    description: This lens cannot complete its review; record the blocker and its evidence in context.audit.lens_findings so sibling lenses still finish.
  done:
    to: fan_in
    description: This lens review is complete and its findings are recorded in context.audit.lens_findings.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Audit the repository read-only through the safety and security lens: injection and path-traversal surfaces, secrets handling, data-loss hazards, destructive operations without guards, trust boundaries crossed without validation, and unsafe defaults. Weight `context.request.objective` focus areas when present. Do not change any files. For every finding record the file and location, the defect claim, the concrete scenario in which it fails, and its evidence grade. Report only findings you can anchor to specific code. Choose `done` once this lens review is complete, whether or not it found anything, with `context_updates` setting `context.audit.lens_findings` to your complete findings (or an empty list when there are none). Choose `blocked` only when you cannot perform this lens review at all, setting `context.audit.lens_findings` to a clear record of the blocker and its evidence.
