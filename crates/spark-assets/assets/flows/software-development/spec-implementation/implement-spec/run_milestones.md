---
type: map
title: Run Milestones
config:
  depends_on_field: depends_on
  flow_ref: implement-milestone
  id_field: id
  input_map:
    context.milestone.acceptance_criteria: item.acceptance_criteria
    context.milestone.dependency_outputs: dependency_outputs
    context.milestone.id: item.id
    context.milestone.objective: item.objective
    context.milestone.requirement_ids: item.requirement_ids
    context.milestone.target_paths: item.target_paths
    context.milestone.title: item.title
    context.request.validation_command: context.request.validation_command
    context.spec.architecture: context.spec.architecture
    context.spec.path: context.spec.path
    context.workspace.base_commit: context.workspace.base_commit
    context.workspace.branch: context.workspace.branch
    context.workspace.path: context.workspace.path
  items_from: context.spec.milestones
  max_parallel: 1
  on_item_failure: fail_fast
  output_map:
    context.milestone.commit: commit
    context.milestone.summary: summary
  outputs_to: context.spec.milestone_results
runtime:
  max_visits: 4
contracts:
  writes_context:
  - context.spec.milestone_results
routes:
  done:
    to: final_conformance_audit
  empty:
    to: final_conformance_audit
  failed:
    to: failed
---
