---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.verification.report` from `spark run context`. Show the target, totals and every original item with its verdict, reason and evidence. Keep incidental discoveries separate. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
