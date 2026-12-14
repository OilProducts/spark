---
type: Flow
id: audit_codebase
title: Audit Codebase
description: Use to search a repository or subsystem for defects, risks and architectural issues. Independently checks findings and produces an ordered fix backlog. Use verify-claims to recheck specific findings or review-change to review a diff.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Audit Focus
  type: string
  multiline: true
  description: Optional focus areas or subsystems to weight the audit toward.
  required: false
metadata:
  software_development:
    launcher: true
---

Sweep the repository through parallel audit lenses and adversarially verify the findings. The run ends with the verified findings and an ordered fix backlog.
