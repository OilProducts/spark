---
type: tool
title: Finish Merge
config:
  env_map:
    SPARK_INTEGRATION_PATH: context.integration.path
    SPARK_RUN_ID: internal.run_id
    SPARK_SOURCE_REF: context.request.source_ref
    SPARK_TARGET_COMMIT: context.integration.target_commit
  exit_codes:
    '0': done
  output_map:
    context.integration.merge_commit: merge_commit
contracts:
  writes_context:
  - context.integration.merge_commit
routes:
  done:
    to: done
---

```sh
set -eu
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "target checkout became dirty during integration" >&2
  exit 1
fi
current_target=$(git rev-parse HEAD)
if [ "$current_target" != "$SPARK_TARGET_COMMIT" ]; then
  echo "target moved during integration: $SPARK_TARGET_COMMIT -> $current_target" >&2
  exit 1
fi
unresolved=$(git -C "$SPARK_INTEGRATION_PATH" diff --name-only --diff-filter=U)
if [ -n "$unresolved" ]; then
  echo "unresolved merge conflicts remain:" >&2
  printf '%s\n' "$unresolved" >&2
  exit 1
fi
if ! git -C "$SPARK_INTEGRATION_PATH" diff --quiet; then
  echo "integration worktree has unstaged changes:" >&2
  git -C "$SPARK_INTEGRATION_PATH" diff --name-only >&2
  exit 1
fi
untracked=$(git -C "$SPARK_INTEGRATION_PATH" ls-files --others --exclude-standard)
if [ -n "$untracked" ]; then
  echo "integration worktree has unexpected untracked files:" >&2
  printf '%s\n' "$untracked" >&2
  exit 1
fi
git -C "$SPARK_INTEGRATION_PATH" commit -m "Merge ${SPARK_SOURCE_REF} (spark run ${SPARK_RUN_ID})" >/dev/null
merge_commit=$(git -C "$SPARK_INTEGRATION_PATH" rev-parse HEAD)
git merge --ff-only "$merge_commit" >/dev/null
git worktree remove "$SPARK_INTEGRATION_PATH"
printf '{"merge_commit":"%s"}' "$merge_commit"
```
