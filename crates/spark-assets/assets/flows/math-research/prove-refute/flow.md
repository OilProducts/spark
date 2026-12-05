---
type: Flow
id: prove_refute
title: Prove or Refute
description: Use to test a precisely stated conjecture in bounded rounds when it is unclear whether it is true or false (for open-ended multi-step work, use research-program). Runs parallel Lean prover and counterexample-search branches with an arbiter each round and commits machine-checked evidence and a dossier synthesis. Launch with execution_profile_id math-lab.
execution_lock:
  scope: project
  key: math-research
  conflict_policy: queue
schema_version: '2'
inputs:
- key: context.request.conjecture
  label: Conjecture
  type: string
  multiline: true
  description: The conjecture to attack, stated precisely enough that a proof attempt and a counterexample search target the same claim.
  required: true
- key: context.request.notes
  label: Notes
  type: string
  multiline: true
  description: Optional known results, definitions, constraints, or prior-session pointers worth starting from.
  required: false
- key: context.request.max_rounds
  label: Max Rounds
  type: string
  description: Maximum number of prove/refute rounds before the session synthesizes what it has (default 3, max 32).
  required: false
  default: '3'
metadata:
  math_research:
    launcher: true
    required_execution_profile: math-lab
---

Settle the stated conjecture — prove it, refute it, or repair it — with every claim backed by a machine-checked artifact, and record what the session learned in the dossier.
