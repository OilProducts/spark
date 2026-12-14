---
type: Flow
id: evaluate
title: Evaluate
description: Use to assess how well something meets a need or recommend among options using common criteria. Returns a comparison, trade-offs and a challenged recommendation. Use investigate-question to discover options or feasibility-study to test one.
schema_version: '2'
inputs:
- key: context.request.subject
  label: Subject or choices
  type: string
  multiline: true
  description: What are you assessing, for whom, and what decision should this inform? Include any options or evidence already gathered.
  required: true
- key: context.request.criteria
  label: Criteria and constraints
  type: string
  multiline: true
  description: What matters to the decision? Identify hard requirements, priorities and any trade-offs already accepted.
  required: false
metadata:
  software_development:
    launcher: true
---

Assess the subject against the same criteria throughout. Explain which decision the evidence supports, if any.
