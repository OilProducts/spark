---
type: tool
title: Sync Judges
config:
  env_map:
    SPARK_BRANCH: context.workspace.branch
    SPARK_JUDGES: context.climb.judges
    SPARK_ROUND: context.climb.round
    SPARK_RUN_ID: internal.run_id
  exit_codes:
    '0': done
  output_map:
    context.climb.evidence_dir: evidence_dir
runtime:
  max_visits: 64
contracts:
  writes_context:
  - context.climb.evidence_dir
routes:
  done:
    to: judges
---

```sh
# Tracked files match the branch; ignored build output stays, so each
# judge's rebuilds are incremental. Evidence is kept per round for people
# to follow the climb; the run never deletes it.
set -eu
command -v jq >/dev/null 2>&1 || { echo "sync: jq is required" >&2; exit 1; }
evidence="${SPARK_PROJECT_WORK_DIR}/hill-climb/${SPARK_RUN_ID}/round-$((SPARK_ROUND + 1))"
workdirs=$(printf '%s' "$SPARK_JUDGES" | jq -re '
  if type != "array" or length == 0 then
    error("context.climb.judges must be a non-empty JSON array")
  else
    .[] | if (.workdir | type) != "string" or (.workdir | length) == 0 then
      error("judge workdir must be a non-empty string")
    else .workdir end
  end
')
ids=$(printf '%s' "$SPARK_JUDGES" | jq -re '
  .[] | if (.id | type) != "string" or (.id | length) == 0 then
    error("judge id must be a non-empty string")
  else .id end
')
printf '%s\n' "$workdirs" | tr -d '\r' | while IFS= read -r dir; do
  [ -n "$dir" ] || continue
  git -C "$dir" checkout --quiet --force --detach "$SPARK_BRANCH"
done
printf '%s\n' "$ids" | tr -d '\r' | while IFS= read -r id; do
  [ -n "$id" ] || continue
  mkdir -p "${evidence}/${id}"
done
jq -cn --arg evidence_dir "$evidence" '{evidence_dir: $evidence_dir}'
```
