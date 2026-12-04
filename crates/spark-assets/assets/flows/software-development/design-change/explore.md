---
type: map
title: Draft Approaches
config:
  execution_field: execution
  flow_ref: draft-approach
  id_field: id
  input_map:
    context.draft.aim: item.aim
    context.request.constraints: context.request.constraints
    context.request.objective: context.request.objective
    context.request.target_paths: context.request.target_paths
  items_from: context.explore.items
  max_parallel: 4
  on_item_failure: continue
  output_map:
    context.approach.draft: draft
  outputs_to: context.explore.drafts
contracts:
  writes_context:
  - context.explore.drafts
routes:
  done:
    to: choose
    description: Every draft completed; choose one approach.
  failed:
    to: failed
    description: No draft completed successfully.
  partial:
    to: choose
    description: Some drafts completed while others failed; choose among the completed drafts.
---
