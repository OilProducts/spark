---
type: Flow
id: focused_change
title: Focused Change
description: Implement one well-scoped change in an isolated worktree, verify correctness, conceptual simplicity, and scope discipline, validate, and leave a committed branch.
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
defaults:
  llm_provider: claude-code
  llm_model: claude-opus-5-5[1m]
  reasoning_effort: high
metadata:
  software_development:
    launcher: true
---

Implement one well-scoped change in an isolated worktree, verify correctness, conceptual simplicity, and scope discipline, validate, and leave a committed branch.
