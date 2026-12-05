---
type: Flow
id: implement_milestone
title: Implement Milestone
description: Child subflow used internally by software-development/spec-implementation/implement-spec rather than as a top-level workflow. Implements, adversarially reviews, and validates one bounded milestone in the parent run's isolated worktree.
schema_version: '2'
inputs:
- key: context.workspace.path
  label: Workspace Path
  type: string
  description: Path to the parent run's isolated git worktree.
  required: true
- key: context.workspace.branch
  label: Workspace Branch
  type: string
  description: Dedicated branch checked out in the isolated git worktree.
  required: true
- key: context.workspace.base_commit
  label: Base Commit
  type: string
  description: Base commit SHA the spec run branched from.
  required: true
- key: context.spec.path
  label: Spec Path
  type: string
  description: Repo-relative path to the written specification file.
  required: true
- key: context.spec.architecture
  label: Architecture
  type: string
  multiline: true
  description: Approved architecture summary for the specification.
  required: true
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to verify the milestone. Leave blank to let the implementer select a focused check.
  required: false
- key: context.milestone.id
  label: Milestone ID
  type: string
  description: Unique identifier of the milestone to implement.
  required: true
- key: context.milestone.title
  label: Milestone Title
  type: string
  description: Short title of the milestone.
  required: true
- key: context.milestone.objective
  label: Milestone Objective
  type: string
  multiline: true
  description: Bounded implementation objective for this milestone.
  required: true
- key: context.milestone.requirement_ids
  label: Requirement IDs
  type: string[]
  description: Requirement IDs from the spec covered by this milestone.
  required: true
- key: context.milestone.acceptance_criteria
  label: Acceptance Criteria
  type: string[]
  description: Testable acceptance criteria for this milestone.
  required: true
- key: context.milestone.target_paths
  label: Target Paths
  type: string[]
  description: Repo-relative paths expected to be touched by this milestone.
  required: true
- key: context.milestone.dependency_outputs
  label: Dependency Outputs
  type: json
  description: Optional outputs collected from completed prerequisite milestones, keyed by milestone ID.
  required: false
---

Implement, adversarially review, and validate one bounded milestone in the parent run's isolated git worktree and return its summary and commit SHA.
