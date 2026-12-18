---
name: delegate
description: Assign a bounded contribution to another Spark conversation when its context or independent work will improve the result.
---

Check `spark request list --from self` and `spark conversation list --text` for an existing owner. Reuse the conversation that knows the work. For a fresh perspective, run `spark conversation create` and use the returned conversation_handle. An idle chat lets you send the assignment just once.

Use `spark request create --to <handle> --message -` when a result is due. Include the user's goal, relevant decisions, what the recipient may change, what to leave alone, evidence to return and where to stop. Share only the context needed. Name one writer per shared resource and make further delegation explicit. Start with the smallest useful team inside the user's time and spending limits.

For example, one researcher can verify the exhibition dates with the archive while another checks loan terms. Keep the catalogue in one person's hands. Ask each researcher for the source, exact scope and any uncertainty.

Save the returned ID. Use `spark send --to <handle> --request <id> --message -` for a correction or a question within that assignment. A message leaves it open. Continue independent work. When waiting, end the turn. Inspect the result before relying on it.
