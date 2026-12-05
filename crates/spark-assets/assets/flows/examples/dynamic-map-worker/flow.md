---
type: Flow
id: dynamic_map_worker
title: Dynamic Map Worker
description: Example child subflow used by examples/dynamic-map rather than launched directly or used for real project work. Processes one mapped item and returns a concise item summary.
schema_version: '2'
inputs:
- key: context.item.id
  label: Item ID
  type: string
  description: Unique identifier for this mapped item.
  required: true
- key: context.item.index
  label: Item Index
  type: number
  description: Zero-based position of this item in the parent array.
  required: false
- key: context.item.prompt
  label: Item Prompt
  type: string
  multiline: true
  description: Task description for this item.
  required: true
---

Process one mapped item and write its summary to `context.item.summary`.
