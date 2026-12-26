---
name: triage
description: Sort many incoming Spark messages and requests into decisions, actionable work and dependencies.
---

Read the current user direction, `spark request list --to self` and `spark request list --from self`. To investigate a shared bottleneck, narrow by project with `spark request list --project "$SPARK_PROJECT_PATH"` or by a specific handle. Work from IDs and the actual deliverables. Similar wording can represent different obligations.

Handle the decision that unblocks the most authorized work first. Answer from existing evidence where possible. If a decision belongs to the user, check for an existing question before asking once with `spark request create --to user --message -`. Give enough context to decide, including the consequence of waiting.

Close your incoming requests with `spark request resolve <id> --message -` and a checkable result or an honest account of the limitation. Withdraw an obsolete outgoing request with `spark request withdraw <id> --message -`. Withdrawal does not stop a running action. Confirm a stop separately before assigning a replacement.
