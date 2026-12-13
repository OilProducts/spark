---
type: tool
title: Clean Up
config:
  decision_field: decision
  env_map:
    SPARK_JUDGES: context.climb.judges
    SPARK_OUTCOME: context.climb.outcome
routes:
  exhausted:
    to: unmet
  passed:
    to: done
---

```sh
# The climber's worktree stays for review; the judges' checkouts are removed.
set -eu
command -v jq >/dev/null 2>&1 || { echo "cleanup: jq is required" >&2; exit 1; }
workdirs=$(printf '%s' "$SPARK_JUDGES" | jq -re '
  if type != "array" then
    error("context.climb.judges must be a JSON array")
  else
    .[] | .workdir // empty
  end
')
printf '%s\n' "$workdirs" | tr -d '\r' | while IFS= read -r dir; do
  [ -n "$dir" ] || continue
  if git -C "$dir" rev-parse --git-dir >/dev/null 2>&1; then
    git worktree remove --force "$dir" >&2
  fi
done
jq -cn --arg decision "$SPARK_OUTCOME" '{decision: $decision}'
```
