---
type: Flow
id: feasibility_study
title: Feasibility Study
description: Use when a specific approach hinges on a testable assumption. Returns a reproducible experiment and a feasible, infeasible or inconclusive verdict for the conditions examined. Use investigate-question to survey options.
schema_version: '2'
inputs:
- key: context.request.proposal
  label: Proposed approach
  type: string
  multiline: true
  description: What should be possible, and what observation would show it works?
  required: true
- key: context.request.conditions
  label: Conditions and limits
  type: string
  multiline: true
  description: Target versions, environment, representative inputs, resource limits or constraints on the experiment.
  required: false
metadata:
  software_development:
    launcher: true
---

Test the assumption that could rule out the proposed approach. Report what the experiment establishes and where it stops.
