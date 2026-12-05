---
type: Flow
id: implement_milestone
title: Implement Milestone
description: Child subflow used internally by software-development/spec-implementation/implement-spec rather than as a top-level workflow. Decomposes the parent's active milestone into bounded items, implements, reviews, and validates each item, and records the milestone result.
schema_version: '2'
inputs:
- key: context.milestone.id
  label: Milestone ID
  type: string
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.title
  label: Milestone Title
  type: string
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.objective
  label: Milestone Objective
  type: string
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.requirement_ids
  label: Milestone Requirement IDs
  type: string[]
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.decision_ids
  label: Milestone Decision IDs
  type: string[]
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.acceptance_criteria
  label: Milestone Acceptance Criteria
  type: string[]
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.target_paths
  label: Milestone Target Paths
  type: string[]
  description: Bound by the parent spec implementation run.
  required: false
- key: context.milestone.attempts
  label: Milestone Attempts
  type: number
  description: Bound by the parent spec implementation run.
  required: false
metadata:
  software_development:
    launcher: false
    worker: true
---

Implement the bound current milestone from the active software-development runtime alias exposed at the project work area's spec-implementation/current/current-milestone.json by decomposing it into bounded items, implementing them, validating the repository, and recording a milestone result.
