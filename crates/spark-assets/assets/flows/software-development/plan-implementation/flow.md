---
type: Flow
id: plan_implementation
title: Plan Implementation
description: Use when the approach is settled and the remaining question is how to sequence the work. Returns a short plan grounded in the repository. Use design-change for open design choices or implement-change when ready to code.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Agreed approach
  type: string
  multiline: true
  description: Describe the outcome and decisions already made, or point to an agreed proposal.
  required: true
- key: context.request.constraints
  label: Constraints and checks
  type: string
  multiline: true
  description: Scope limits, dependencies, required checks or earlier attempts the plan should account for.
  required: false
metadata:
  software_development:
    launcher: true
---

Turn agreed decisions into the smallest sequence of changes and checks another person can carry out. Leave implementation to a separate request.
