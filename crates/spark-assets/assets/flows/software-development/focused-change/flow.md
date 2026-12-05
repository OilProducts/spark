---
type: Flow
id: focused_change
title: Focused Change
description: Use for one well-scoped inline change, bug fix, or small feature where the approach is already clear (use implement-change when working from a design/spec artifact_path, formal acceptance criteria, or a custom base_ref). Implements the change in an isolated worktree, runs adversarial review and validation, and produces a committed branch.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: Inline description of the change, defect, or improvement.
  required: true
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: Optional constraints or non-goals.
  required: false
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to verify the change. Leave blank to let the implementer select a focused check.
  required: false
metadata:
  software_development:
    launcher: true
---

Implement one well-scoped change in an isolated worktree, verify correctness, conceptual simplicity, and scope discipline, validate, and leave a committed branch.
