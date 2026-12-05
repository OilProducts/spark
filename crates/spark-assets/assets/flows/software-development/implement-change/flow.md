---
type: Flow
id: implement_change
title: Implement Change
description: Use to implement a bounded change from a design/spec artifact_path or formal contract with acceptance criteria, a custom base_ref, or validation-failure diagnosis (use focused-change for simpler inline changes, or implement-spec for multi-milestone greenfield specs). Implements in an isolated worktree, runs adversarial evaluation and validation with diagnosis on failures, and produces a committed branch.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: Inline task objective. Provide this or artifact_path.
  required: false
- key: context.request.artifact_path
  label: Artifact Path
  type: string
  description: Repository-relative task artifact. Provide this or objective.
  required: false
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional repository paths to focus the change on.
  required: false
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: Optional constraints or non-goals the implementation must respect.
  required: false
- key: context.request.acceptance_criteria
  label: Acceptance Criteria
  type: string[]
  description: Optional explicit acceptance criteria the implementation must satisfy.
  required: false
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to verify the change. Leave blank to discover a focused verification command for the scope.
  required: false
- key: context.request.base_ref
  label: Base Ref
  type: string
  description: Optional git ref to branch the isolated worktree from (defaults to HEAD).
  required: false
metadata:
  software_development:
    launcher: true
---

Implement one bounded repository change in an isolated worktree, gatekeep it against its contract, and commit the validated result.
