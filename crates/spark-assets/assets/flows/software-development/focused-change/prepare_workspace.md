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
    context.workspace.source_dirty: source_dirty
contracts:
  writes_context:
  - context.workspace.path
  - context.workspace.branch
  - context.workspace.base_commit
  - context.workspace.source_dirty
routes:
  done:
    to: implement
    description: The isolated worktree is ready at the recorded path and branch.
---

```sh
set -eu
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
dirty=false
if [ -n "$(git status --porcelain)" ]; then dirty=true; fi
printf '{"path":"%s","branch":"%s","base_commit":"%s","source_dirty":%s}' \
  "$worktree" "$branch" "$base_commit" "$dirty"
```
