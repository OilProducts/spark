---
type: Flow
id: dynamic_map
title: Dynamic Map
description: Example flow demonstrating dynamic map fan-out over a runtime item list; do not use for real project work. Runs examples/dynamic-map-worker for each item and summarizes the collected results.
schema_version: '2'
inputs:
- key: context.request.items
  label: Items
  type: json
  description: JSON array of work items, each with an `id` and `prompt` field.
  required: true
---

Fan out over a runtime list of items using a dynamic map node and summarize the per-item outputs.
