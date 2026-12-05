---
type: Flow
id: hill_climb
title: Hill Climb
description: Use for iterative quality or rubric optimization against a measurable target_score out of 10 rather than a one-pass functional change (use focused-change or implement-change for standard fixes and features). Iterates in an isolated worktree against independent judges across up to max_rounds and produces a committed branch meeting the target score or an honest stop report.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: What to improve and for whom, with any constraints the changes must keep and any other work to compare against.
  required: true
- key: context.request.target_score
  label: Target Score
  type: number
  description: Every judge must score the work at or above this, out of 10.
  required: true
- key: context.request.max_rounds
  label: Max Rounds
  type: number
  description: Rounds of judging before the run stops without reaching the target.
  required: true
---

Improve the work in an isolated worktree until every judge scores it at or above the target, or stop honestly when the rounds run out.
