---
type: Flow
id: research_program
title: Research Program
description: Use for sustained, open-ended mathematical investigation of a problem until it is mechanically resolved or reaches max_actions (rather than a single bounded session like explore-conjecture or prove-refute). Repeatedly picks the highest-value next action, assesses evidence, updates the claim state, and commits verified progress. Launch with execution_profile_id math-lab.
execution_lock:
  scope: project
  key: math-research
  conflict_policy: queue
schema_version: '2'
inputs:
- key: context.request.problem
  label: Problem
  type: string
  multiline: true
  description: The precise mathematical problem to investigate, with known constraints or results.
  required: true
- key: context.request.focus
  label: Focus
  type: string
  multiline: true
  description: Optional standing scope, resource, or methodology constraints.
  required: false
- key: context.request.max_actions
  label: Max Actions
  type: number
  description: Maximum number of research actions before stopping cleanly on budget (default 20, max 32; verify and repair_budget can run twice per action within the 64-visit loop cap).
  required: false
  default: 20
metadata:
  math_research:
    launcher: true
    required_execution_profile: math-lab
---

Improve justified knowledge about one mathematical problem until a faithful kernel-checked proof, a directly verified counterexample, or an explicitly human-accepted reviewed proof resolves it.
