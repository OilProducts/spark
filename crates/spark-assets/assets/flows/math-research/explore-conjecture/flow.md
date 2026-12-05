---
type: Flow
id: explore_conjecture
title: Explore Conjecture
description: Use when an open mathematical problem or conjecture needs computational exploration before committing to a proof or refutation (unlike prove-refute or formalize-result). Surveys the problem, runs solver experiments in math-lab, verifies certificates, and commits adversarially reviewed findings. Launch with execution_profile_id math-lab.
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
  description: The open problem or conjecture to explore, with any known constraints or prior results worth starting from.
  required: true
- key: context.request.focus
  label: Focus
  type: string
  multiline: true
  description: Optional focus for this session (a case, a bound, a construction family, a computational budget).
  required: false
metadata:
  math_research:
    launcher: true
    required_execution_profile: math-lab
---

Produce verified computational evidence and honestly-labeled findings about the stated problem.
