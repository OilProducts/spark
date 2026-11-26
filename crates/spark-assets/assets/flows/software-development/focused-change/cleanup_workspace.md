---
type: tool
title: Cleanup Workspace
config:
  env_map:
    SPARK_WORKSPACE_PATH: context.workspace.path
  exit_codes:
    '0': done
routes:
  done:
    to: done
    description: The temporary worktree is removed while the committed branch remains.
---

```sh
set -eu
git worktree remove "$SPARK_WORKSPACE_PATH"
```
