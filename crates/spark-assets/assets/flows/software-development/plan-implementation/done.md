---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.plan.report` from `spark run context`. Return the handoff with its settled constraints, ordered steps, dependencies, checks and open decisions. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
