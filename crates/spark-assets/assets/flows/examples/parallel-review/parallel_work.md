---
type: parallel
title: Parallel Work
config:
  branches:
  - branch_docs
  - branch_tests
  join: fan_in
  max_parallel: 2
  tolerate_branch_execution_errors: true
---
