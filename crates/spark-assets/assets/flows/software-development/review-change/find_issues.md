---
type: agent_task
title: Find Issues
model_profile: review
runtime:
  isolated: true
contracts:
  reads_context:
  - context.request.source_ref
  - context.request.objective
  writes_context:
  - context.findings.list
  - context.findings.scope
  response: decision_envelope
routes:
  blocked:
    to: failed
    description: The review cannot be performed, such as when source_ref cannot be resolved; record the blocker and its evidence in notes.
  done:
    to: verify_findings
    description: The initial review pass is complete with findings and scope recorded for verification.
---

Try to disprove each critical claim independently. Cite what you reproduced or inspected directly (strong evidence) or traced through the source (medium). Accept a claim only when that evidence suffices. Reports and a lack of observed failures are weak evidence. Keep any check you cannot substantiate open.

Review the change named by `context.request.source_ref` without modifying any files. Resolve the diff for `context.request.source_ref`: when the ref diverges from `HEAD` (a branch or unmerged commit), diff against `git merge-base HEAD <ref>`; when it is a single commit already reachable from `HEAD` (so the merge base equals the commit itself), diff that commit against its first parent (`<ref>^1..<ref>`). Then reconstruct the change's apparent contract: what it sets out to do, its acceptance criteria, and constraints it must not break. Judge the actual diff and repository state, not commit messages or summaries. Weight `context.request.objective` focus areas when present. Look for: correctness defects on the real execution path, partial implementations, dead or uncalled code, mocks masquerading as functionality, hardcoded happy paths, regressions in adjacent surfaces, cut validation or safety, and minimality problems (speculative abstraction, reinvented stdlib or existing code, future-proofing beyond the task) — flagging minimality only when it creates risk, behavior change, or significant complexity. For every finding record: the file and location, the defect claim, how it fails concretely, and its evidence grade. Choose `done` when the review is complete, whether or not it found issues, with `context_updates` setting `context.findings.list` (the findings with locations, claims, and evidence grades) and `context.findings.scope` (the resolved ref, diff base, and files reviewed). Choose `blocked` only when you cannot perform the review at all, such as when the ref cannot be resolved.
