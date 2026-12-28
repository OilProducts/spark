---
name: delegate
description: Assign a bounded task or independent review to another Spark conversation.
---

Check `spark conversation list --text` and `spark request list --project "$SPARK_PROJECT_PATH"` for work already underway and who owns it. For each unrelated task or independent review, run `spark conversation create` without a message and send the assignment once to the returned `conversation_handle`. Reuse a chat only for follow-ups on its assignment, such as rechecking fixes from the same review.

Use `spark request create --to <handle> --message -` when a result is due. Make the request self-contained. A fresh chat needs the user's goal, relevant decisions and constraints, where to find the work, what it may change, what evidence to return and where to stop. For an independent review, point to the exact work and the criteria for judging it. Let the reviewer reach their own verdict. When running multiple independent reviews in parallel, instruct each reviewer not to read other reviews, comments, or verdicts and not to sub-delegate, so each judgment stays independent. Name one writer per shared resource and give peers the handles of collaborators they should coordinate with directly.

For example, one researcher can verify the exhibition dates with the archive while another checks loan terms. Keep the catalogue in one person's hands. Ask each researcher for the source, exact scope and any uncertainty.

Save the returned ID. Use `spark send --to <handle> --request <id> --message -` for a correction or a question within that assignment. A message leaves it open. Continue independent work. When waiting, end the turn. Inspect the result before relying on it.

If you receive an assignment, use `spark send --to <handle> --message -` to settle shared questions directly with peers. You can delegate a distinct part when it helps. Check for an existing owner first and pass along all applicable constraints. Further delegation must respect the original authorization and the team's shared time and spending limits. Verify the contribution and reply to your requester with the combined result using `spark request resolve <id> --message -`.
