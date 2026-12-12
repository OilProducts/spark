---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_RUN_ID: internal.run_id
  exit_codes:
    '0': done
  output_map:
    context.workspace.base_commit: base_commit
    context.workspace.branch: branch
    context.workspace.path: path
contracts:
  writes_context:
  - context.workspace.path
  - context.workspace.branch
  - context.workspace.base_commit
routes:
  done:
    to: implement
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "prepare_workspace: jq is required" >&2; exit 1; }
base_commit=$(git rev-parse --verify HEAD^{commit})
branch="spark/focused-change/${SPARK_RUN_ID}"
checkout_root="${SPARK_PROJECT_WORK_DIR}/checkouts"
worktree="${checkout_root}/${SPARK_RUN_ID}"
mkdir -p "$checkout_root"
if [ -d "$worktree" ] && git -C "$worktree" rev-parse --git-dir >/dev/null 2>&1; then
  existing=$(git -C "$worktree" rev-parse --abbrev-ref HEAD)
  if [ "$existing" != "$branch" ]; then
    echo "existing worktree $worktree is on unexpected branch $existing" >&2
    exit 1
  fi
else
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    git worktree add "$worktree" "$branch" >/dev/null
  else
    git worktree add -b "$branch" "$worktree" "$base_commit" >/dev/null
  fi
fi
jq -cn --arg path "$worktree" --arg branch "$branch" --arg base_commit "$base_commit" \
  '{path: $path, branch: $branch, base_commit: $base_commit}'
```
