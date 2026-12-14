---
type: Flow
id: investigate_question
title: Investigate Question
description: Use for an open question about how something works or which options exist. Returns an answer with sources and unknowns. Use investigate-bug for a defect or evaluate for a recommendation against criteria.
schema_version: '2'
inputs:
- key: context.request.question
  label: Question
  type: string
  multiline: true
  description: What do you want to understand? Include any prior decisions, observations or attempts.
  required: true
- key: context.request.scope
  label: Scope and sources
  type: string
  multiline: true
  description: Relevant paths, versions, references or boundaries for the investigation.
  required: false
metadata:
  software_development:
    launcher: true
---

Answer the question from evidence and independently check the answer. Stop before choosing a design or making changes.
