---
type: map
title: Judges
config:
  execution_field: execution
  flow_ref: judge-candidate
  id_field: id
  input_map:
    context.climb.evidence_dir: context.climb.evidence_dir
    context.judge.id: item.id
    context.request.objective: context.request.objective
    context.workspace.judge_path: item.workdir
  items_from: context.climb.judges
  max_parallel: 4
  on_item_failure: continue
  output_map:
    context.judge.findings: findings
    context.judge.score: score
  outputs_to: context.climb.judge_results
runtime:
  max_visits: 64
contracts:
  writes_context:
  - context.climb.judge_results
routes:
  done:
    to: tally
  failed:
    to: tally
  partial:
    to: tally
---
