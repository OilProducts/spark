---
type: Flow
id: supervised_implementation
title: Supervised Implementation
description: Example flow demonstrating parent-child subflow supervision; do not use for real project work. Runs the bundled implementation-worker child subflow and summarizes its success or failure.
schema_version: '2'
inputs:
- key: context.request.summary
  label: Request Summary
  type: string
  multiline: true
  description: Short description of the requested change to pass to the child worker.
  required: true
---

Run a bundled child implementation worker and summarize whether the change attempt succeeded.
