---
type: Flow
id: mission_retrospective
title: Mission Retrospective
description: Use to review how a Spark mission performed end to end across its conversation and child runs (use run-retrospective to diagnose a single flow run). Inspects the mission's recorded state, transcript, and runs, adversarially verifies the assessment, and produces targeted improvement recommendations.
schema_version: '2'
inputs:
- key: context.request.mission_id
  label: Mission ID
  type: string
  description: The mission to review.
  required: true
- key: context.request.focus
  label: Focus
  type: string
  multiline: true
  description: Optional questions, outcomes, or concerns to weight the retrospective toward.
  required: false
metadata:
  software_development:
    launcher: true
---

Review how a Spark mission ran from its recorded state, conversation, and child runs, adversarially verify the assessment, and recommend targeted improvements.
