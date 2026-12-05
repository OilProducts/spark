---
type: tool
title: Cleanup Workspace
config:
  env_map:
    SPARK_WORKSPACE_PATH: context.workspace.path
  exit_codes:
    '0': done
  output_map:
    context.workspace.commit: commit
contracts:
  writes_context:
  - context.workspace.commit
routes:
  done:
    to: done
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "cleanup_workspace: jq is required" >&2; exit 1; }
[ -d "$SPARK_WORKSPACE_PATH" ] || { echo "cleanup_workspace: worktree not found: $SPARK_WORKSPACE_PATH" >&2; exit 1; }
dirty=$(git -C "$SPARK_WORKSPACE_PATH" status --porcelain)
if [ -n "$dirty" ]; then
  echo "cleanup_workspace: worktree has uncommitted or untracked changes:" >&2
  printf '%s\n' "$dirty" >&2
  exit 1
fi
commit=$(git -C "$SPARK_WORKSPACE_PATH" rev-parse HEAD)
git worktree remove "$SPARK_WORKSPACE_PATH" >/dev/null
jq -cn --arg commit "$commit" '{commit: $commit}'
```
