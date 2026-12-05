---
type: map
title: Process Items
config:
  flow_ref: dynamic-map-worker
  id_field: id
  input_map:
    context.item.id: item.id
    context.item.index: index
    context.item.prompt: item.prompt
  items_from: context.request.items
  max_parallel: 4
  on_item_failure: continue
  output_map:
    context.item.summary: summary
  outputs_to: context.map.results
contracts:
  writes_context:
  - context.map.results
routes:
  done:
    to: summarize
  empty:
    to: done
  failed:
    to: failed
  partial:
    to: summarize
---
