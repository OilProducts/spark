---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.evaluation.report` from `spark run context`. Lead with the recommendation or reason to defer. Preserve the comparison, sources, trade-offs and uncertainties that affect the decision. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
