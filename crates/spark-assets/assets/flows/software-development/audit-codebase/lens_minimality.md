---
type: agent_task
title: 'Lens: Minimality'
role: adversarial-reviewer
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

Audit the repository read-only through the minimality lens, lazy like a senior developer but not negligent: dead or uncalled code, reimplemented stdlib or duplicated in-repo logic, speculative abstractions and future-proofing nothing uses, wrappers and config surfaces with one caller, and complexity that a smaller shape would serve. Weight `context.request.objective` focus areas when present. Do not change any files. Flag a finding only when the excess creates correctness risk, maintenance burden, or significant complexity — include the concrete delete-or-simplify candidate, and never propose cutting necessary validation, error handling, or safety. Record file and location, the claim, and its evidence grade. Choose `done` once this lens review is complete, whether or not it found anything, with `context_updates` setting `context.audit.lens_findings` to your complete findings (or an empty list when there are none). Choose `blocked` only when you cannot perform this lens review at all, setting `context.audit.lens_findings` to a clear record of the blocker and its evidence.
