---
type: Flow
id: implement_review_loop
title: Implement And Review Loop
description: Example flow demonstrating an implement-and-review loop; do not use for real project work. Plans a change, implements it, reviews the result, and loops until ready.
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

Plan, implement, review, and iterate on a codebase change until it is ready.
