---
type: Flow
id: audit_codebase
title: Audit Codebase
description: Use to audit a repository or subsystem for defects, risks, and architectural issues rather than reviewing one branch diff (use review-change for a specific branch). Sweeps the codebase through parallel audit lenses, adversarially verifies each finding, and produces verified findings with an ordered fix backlog.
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
