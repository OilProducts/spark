---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.feasibility.report` from `spark run context`. Preserve the verdict, conditions, reproduction steps, observations and untested limits. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
