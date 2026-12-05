---
type: Flow
id: merge_change
title: Merge Change
description: Use to integrate a verified branch or commit into the current clean local target checkout with an explicit merge commit. Resolves conflicts if needed, runs validation whenever conflicts occurred or the target moved past the merge base, and produces a validated merge commit on the target branch.
execution_lock:
  scope: project
  key: software-development-integration
  conflict_policy: queue
schema_version: '2'
inputs:
- key: context.request.source_ref
  label: Source Ref
  type: string
  description: Branch or commit to integrate into the current target checkout.
  required: true
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to validate the merged tree when conflicts occurred or the target moved past the merge base. Leave blank to discover the project validation command automatically.
  required: false
  default: ''
metadata:
  software_development:
    launcher: true
---

Integrate a completed Spark branch into a clean local target using an explicit merge commit, validating whenever conflicts were resolved or the target moved past the merge base, and skipping validation only when the merged tree is the source tree already tested.
