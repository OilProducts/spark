---
type: Flow
id: design_change
title: Design Change
description: Use to choose an approach and write a reviewed design, or to revise a design at artifact_path. Use critique-design for read-only feedback. For an agreed approach use plan-implementation if sequencing is unclear, or focused-change or implement-change to build it.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Objective
  type: string
  multiline: true
  description: The change wanted, as the requester stated it, with the relevant decisions, constraints and prior attempts the requester knows of.
  required: true
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional repository paths to weight design exploration toward.
  required: false
- key: context.request.constraints
  label: Constraints
  type: string[]
  description: Optional constraints or non-goals the design must respect.
  required: false
- key: context.request.design_path
  label: Design Path
  type: string
  description: Where to write the design. Defaults to where the project's instructions keep designs, else docs/designs/<slug>.md.
  required: false
- key: context.request.artifact_path
  label: Artifact Path
  type: string
  description: An existing design to review and revise in place. Use critique-design to leave the file unchanged.
  required: false
  default: ''
- key: context.request.models
  label: Models
  type: json
  description: Optional list of model execution objects ({ label?, llm_provider, llm_model, reasoning_effort? }) to draft approaches across multiple models. When unset or empty, both aims draft on the default model.
  required: false
  default: []
metadata:
  software_development:
    launcher: true
---

Draft competing approaches with two aims (optionally across multiple models), choose one, write it up as a design, review it with isolated single-lens reviewers, and resolve the findings in the author's session, re-reviewing up to twice if anything changed. The run ends with a design at a known path, listing any changes no reviewer saw under Open questions.
