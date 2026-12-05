---
type: Flow
id: implement_spec_program
title: Implement Spec Program
description: Use for greenfield or multi-milestone implementation of a full written specification at spec_path (use implement-change for a single bounded design or change). Designs the architecture, plans a milestone DAG, runs each milestone via implement-milestone in an isolated worktree, audits conformance, and leaves a committed branch.
schema_version: '2'
inputs:
- key: context.request.spec_path
  label: Spec Path
  type: string
  description: Repo-relative path to the written specification file.
  required: true
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to verify each milestone and the cumulative implementation. Leave blank to let the implementer select a focused check.
  required: false
metadata:
  software_development:
    launcher: true
---

Implement a written specification in an isolated worktree by designing the architecture, planning and running a milestone DAG, auditing cumulative conformance, and leaving a committed branch.
