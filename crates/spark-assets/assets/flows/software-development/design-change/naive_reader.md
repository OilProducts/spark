---
type: agent_task
title: 'Review: Naive Reader'
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.design.path
  writes_context:
  - context.review.lens_findings
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: This lens review cannot be performed at all; record the blocker and its evidence in notes.
  done:
    to: fan_in
    description: This lens review is complete and its findings are recorded in context.review.lens_findings.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the design and its references (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Under review: a design document, through one lens only. Read the design as a capable engineer new to this part of the project would, using only the design and the files it links. Flag undefined terms, assumed knowledge, and anything such an engineer could not follow.

Read the design at `context.design.path` and the files it references; judge it against the project's own instructions too. Do not change any files, and never ask clarification questions (the design must stand on its own, so a question you would ask is itself a finding).

For any failure claim, name what reaches it in real use (a user action or real component input, not a synthetic call sequence) and what breaks; a reachable rare case counts if it loses data, leaves the system stuck, or weakens security. Report any pre-existing code defect that the change neither causes nor worsens as a Nit whose problem starts with "Pre-existing:".

Report a finding only when the design is wrong, contradicts the code, or cannot be followed as written — never for extra hardening, cases, tests, or safeguards. Record each finding with severity (Blocker, Major, or Nit), design section heading, problem, evidence checked, and smallest fix. Choose `done` once complete with `context_updates` setting `context.review.lens_findings` to your findings (or `[]` if none); choose `blocked` only if you cannot perform this review at all.
