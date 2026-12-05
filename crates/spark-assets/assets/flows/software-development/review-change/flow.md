---
type: Flow
id: review_change
title: Review Change
description: Use for an independent code review of a specific branch or commit against its merge base without modifying code (use audit-codebase for a whole-repo sweep). Inspects the diff, adversarially verifies every finding, and produces evidence-graded review findings.
schema_version: '2'
inputs:
- key: context.request.source_ref
  label: Source Ref
  type: string
  description: Branch or commit to review; the diff is taken against its merge base with the current checkout.
  required: true
- key: context.request.objective
  label: Review Focus
  type: string
  multiline: true
  description: Optional focus areas or concerns to weight the review toward.
  required: false
metadata:
  software_development:
    launcher: true
---

Review a branch or diff with evidence-graded findings that survive an adversarial verification pass.
