---
type: Flow
id: verify_claims
title: Verify Claims
description: Use to check a fixed list of claims or prior findings against a particular target. Returns evidence and a verdict for every item. Use audit-codebase for a fresh search or review-change for a diff.
schema_version: '2'
inputs:
- key: context.request.claims
  label: Claims or prior findings
  type: string
  multiline: true
  description: List the items to check, or give the path or run ID of the source report. Include any original identifiers.
  required: true
- key: context.request.target
  label: Verification target
  type: string
  multiline: true
  description: Revision, build, environment or artifact to verify. Defaults to the current checkout.
  required: false
metadata:
  software_development:
    launcher: true
---

Independently account for every supplied item at the requested target, keeping incidental discoveries separate.
