---
name: pr-pipeline
description: Use when an effort (such as a large feature or migration) is too large for one pull request and needs to be split into multiple focused, independently mergeable PRs progressing in parallel.
---

Deliver a large change as a sequence of focused, independently mergeable pull requests. Establish the overall goal, constraints, stopping point, and merge authority before starting.

1. Slice into focused PRs: break the effort into small, coherent, independently mergeable changes rather than growing one monolithic branch. Keep each slice reviewable on its own and safe to land on the target branch without breaking existing behavior.
2. Separate milestone tracking from PR lists: track high-level milestones separately from individual PRs and discovered bugs so splitting a milestone into smaller PRs does not make the finish line appear to move. Keep local tracking notes under `$SPARK_PROJECT_WORK_DIR/` rather than in the checkout (or in the team's issue tracker when shared), with one owner responsible for updating the tracker and performing merges.
3. Pipeline independent slices across worktrees: while one PR is in review, start the next independent slice on its own branch in a separate Git worktree under `$SPARK_PROJECT_WORK_DIR/`. Assign one sole writer per worktree and explicit, non-overlapping file ownership (`delegate` when running slices concurrently); keep shared glue minimal and clearly owned.
4. Run every PR through `focused-pr`: execute each slice under the `focused-pr` skill rather than relaxing review, simplicity checks, or same-SHA sign-off across the series.
5. Rebase and validate as slices land: after an earlier PR merges, rebase or update dependent branches onto the latest base commit, re-run affected checks, and have reviewers recheck the updated head before merging. Once the final slice lands, verify the combined result against the overall goal.
6. Report state and respect authority: summarize what has merged (with commits and PRs), what is in review, what is active in parallel, and any discovered gaps or decisions needed from the user. This skill grants no merge or release authority beyond the user's request.
