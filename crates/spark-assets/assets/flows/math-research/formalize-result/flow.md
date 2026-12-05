---
type: Flow
id: formalize_result
title: Formalize Result
description: Use when a mathematical claim is already known or sketched and needs a faithful Lean 4 formalization rather than open-ended conjecture search. Builds a kernel-checked proof against pinned Mathlib with no sorry or new axioms, adversarially checks statement faithfulness, and commits the verified Lean result. Launch with execution_profile_id math-lab.
execution_lock:
  scope: project
  key: math-research
  conflict_policy: queue
schema_version: '2'
inputs:
- key: context.request.statement
  label: Statement
  type: string
  multiline: true
  description: The mathematical claim to formalize, stated precisely in informal language.
  required: true
- key: context.request.reference
  label: Reference
  type: string
  multiline: true
  description: Optional source for the result and its proof (paper, book, URL, or a proof sketch).
  required: false
metadata:
  math_research:
    launcher: true
    required_execution_profile: math-lab
---

Produce a kernel-checked Lean formalization of the requested result whose formal statement faithfully encodes the informal claim.
