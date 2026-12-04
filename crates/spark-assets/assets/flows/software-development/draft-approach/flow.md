---
type: Flow
id: draft_approach
title: Draft Approach
description: Draft one approach to a change for a given aim without modifying files.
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
  description: ''
  required: false
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: ''
  required: false
- key: context.draft.aim
  label: Aim
  type: string
  description: Drafting aim, either `smallest` (smallest root-cause fix) or `cleanest` (cleanest end state).
  required: true
---

Draft one approach to the change for the requested aim (`smallest` or `cleanest`) without modifying any files.
