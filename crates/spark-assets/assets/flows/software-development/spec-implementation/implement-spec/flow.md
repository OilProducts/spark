---
type: Flow
id: implement_spec_program
title: Implement Spec Program
description: Use for greenfield or multi-milestone implementation of a full written specification at spec_path (use implement-change for a single bounded design or change). Extracts requirements, designs architecture, plans and dispatches milestones via implement-milestone, audits conformance, and produces committed milestone deliveries covering the spec.
schema_version: '2'
inputs:
- key: context.request.spec_path
  label: Spec Path
  type: string
  description: Path to the written spec in the project repository.
  required: true
- key: context.request.spec_slug
  label: Spec Slug
  type: string
  description: Optional human-readable slug for the committed spec package under specs/. If omitted, derive one from the spec filename.
  required: false
- key: context.request.scope_hint
  label: Scope Hint
  type: string
  description: Optional section, milestone, or subset to focus on first.
  required: false
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: Optional implementation constraints or explicit non-goals.
  required: false
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional files or directories to focus on first.
  required: false
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional preferred repo-wide validation command. Milestone workers should treat it as the primary gate when it is deterministic and truthful, and use narrower checks only as supplements or when no stronger gate exists.
  required: false
metadata:
  software_development:
    launcher: true
---

Implement a written specification in the repository by turning the spec into requirements, architecture, milestones, and validated milestone deliveries until all in-scope requirements are covered or the effort is blocked.
