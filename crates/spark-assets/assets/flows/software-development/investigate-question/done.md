---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.investigation.report` from `spark run context`. Give the checked answer with its sources, any inferences and the remaining unknowns. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
