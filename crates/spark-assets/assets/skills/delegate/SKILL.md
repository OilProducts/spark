---
name: delegate
description: Assign a bounded contribution to another Spark conversation when its context or independent work will improve the result.
---

From the project root, check `spark conversation list --text` and `spark request list --project .` for relevant experience and open assignments. Reuse the conversation that knows the work. For a fresh perspective, run `spark conversation create` and use the returned `conversation_handle`. An idle chat lets you send the assignment just once.

Use `spark request create --to <handle> --message -` when a result is due. Include the user's goal, relevant decisions, what the recipient may change, what to leave alone, evidence to return and where to stop. Share only the context needed. Name one writer per shared resource and give peers the handles of collaborators they should coordinate with directly.

For example, one researcher can verify the exhibition dates with the archive while another checks loan terms. Keep the catalogue in one person's hands. Ask each researcher for the source, exact scope and any uncertainty.

Save the returned ID. Use `spark send --to <handle> --request <id> --message -` for a correction or a question within that assignment. A message leaves it open. Continue independent work. When waiting, end the turn. Inspect the result before relying on it.

If you receive an assignment, use `spark send --to <handle> --message -` to settle shared questions directly with peers. You can delegate a distinct part when it helps. Check for an existing owner first and pass along all applicable constraints. Further delegation must respect the original authorization and the team's shared time and spending limits. Verify the contribution and reply to your requester with the combined result using `spark request resolve <id> --message -`.
