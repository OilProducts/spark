---
type: Flow
id: draft_approach
title: Draft Approach
description: Child subflow used internally by software-development/design-change rather than as a top-level workflow. Drafts one competing design approach for a given aim (smallest or cleanest) without modifying repository files and returns the draft text.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: The change wanted, as the requester stated it.
  required: true
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional repository paths to weight the design exploration toward.
  required: false
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: Optional constraints or non-goals the approach must respect.
  required: false
- key: context.draft.aim
  label: Aim
  type: string
  description: Drafting aim, either `smallest` (smallest root-cause fix) or `cleanest` (cleanest end state).
  required: true
---

Draft one approach to the change for the requested aim (`smallest` or `cleanest`) without modifying any files.
