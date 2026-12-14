---
type: exit
title: Done
config:
  result:
    name: completed
    outcome: success
---

Read `context.critique.report` from `spark run context`. Return the checked assessment, supported findings with references and consequences, unresolved decisions and coverage limits. If the run failed before the report was recorded, explain the failure from `spark run get`. Return only Markdown and leave files untouched.
