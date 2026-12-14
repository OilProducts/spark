---
type: Flow
id: critique_design
title: Critique Design
description: Use for comments on a proposal that must stay unchanged. Returns checked findings and open decisions. Use design-change to draft or revise a design, or review-change for an implementation diff.
schema_version: '2'
inputs:
- key: context.request.proposal
  label: Proposal
  type: string
  multiline: true
  description: Paste the proposed design or give the path to the document to review.
  required: true
- key: context.request.goals
  label: Goals and constraints
  type: string
  multiline: true
  description: What must the proposal achieve or preserve? Include decisions already made and any specific concerns.
  required: false
metadata:
  software_development:
    launcher: true
---

Test a supplied proposal against its stated goals and the actual repository. Leave the proposal intact.
