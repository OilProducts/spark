---
type: Flow
id: implementation_worker
title: Implementation Worker
description: Example child subflow used by examples/supervision/supervised-implementation rather than launched directly or used for real project work. Attempts a change, reviews the result, and loops until ready.
schema_version: '2'
inputs:
- key: context.request.summary
  label: Request Summary
  type: string
  multiline: true
  description: Short description of the requested change.
  required: true
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional files or directories the flow should focus on.
  required: false
- key: context.request.acceptance_criteria
  label: Acceptance Criteria
  type: string[]
  description: Optional criteria the finished work should satisfy.
  required: false
---

Attempt a repository change, review it, and keep iterating until the result is ready or the attempt fails.
