---
type: Flow
id: judge_candidate
title: Judge Candidate
description: Child subflow used internally by software-development/hill-climb rather than as a top-level workflow. Independently observes and scores a candidate worktree against context.request.objective, saving evidence and returning a 1-10 score with findings.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: What the candidate worktree is being judged against, including constraints and any comparison targets.
  required: true
- key: context.climb.evidence_dir
  label: Evidence Directory
  type: string
  description: Round evidence directory under which this judge saves supporting screenshots or output.
  required: true
- key: context.judge.id
  label: Judge ID
  type: string
  description: Optional identifier for this judge; evidence is saved under this subfolder of context.climb.evidence_dir.
  required: false
  default: judge
- key: context.workspace.judge_path
  label: Judge Worktree Path
  type: string
  description: Detached git worktree path containing the candidate commit to observe and score.
  required: true
---

Observe the candidate worktree against `context.request.objective`, save supporting evidence, and return a score from 1 to 10 with findings.
