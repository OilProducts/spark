---
type: Flow
id: investigate_bug
title: Investigate Bug
description: Use when a bug's root cause or safe fix is unknown and must be verified before editing code (for a defect with a known fix, go straight to focused-change or implement-change). Reproduces and diagnoses the defect, adversarially verifies the diagnosis and repair plan without shipping code, and produces a verified diagnosis and repair plan.
schema_version: '2'
inputs:
- key: context.request.objective
  label: Bug Report
  type: string
  multiline: true
  description: The observed defect, including reproduction hints and expected behavior when known.
  required: true
- key: context.request.target_paths
  label: Target Paths
  type: string[]
  description: Optional repository paths or subsystems to focus the investigation on.
  required: false
- key: context.request.validation_command
  label: Validation Command
  type: string
  description: Optional shell command to carry into the repair plan for verifying the fix.
  required: false
metadata:
  software_development:
    launcher: true
---

Investigate a reported defect, adversarially verify the diagnosis, propose a repair plan, and adversarially verify the plan. The run ends with the verified diagnosis and plan.
