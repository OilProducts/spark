---
type: tool
title: Prepare
config:
  env_map:
    SPARK_MODELS: context.request.models
    SPARK_RUN_ID: internal.run_id
  exit_codes:
    '0': done
  output_map:
    context.climb.history: history
    context.climb.judges: judges
    context.climb.round: round
    context.workspace.branch: branch
    context.workspace.path: path
contracts:
  writes_context:
  - context.workspace.path
  - context.workspace.branch
  - context.climb.judges
  - context.climb.round
  - context.climb.history
routes:
  done:
    to: sync
---

```sh
# One worktree for the climber's branch, and one detached checkout per judge
# that sync moves to the branch before every round.
set -eu
command -v jq >/dev/null 2>&1 || { echo "prepare: jq is required" >&2; exit 1; }
branch="spark/hill-climb/${SPARK_RUN_ID}"
root="${SPARK_PROJECT_WORK_DIR}/checkouts/${SPARK_RUN_ID}"
raw="${SPARK_MODELS:-[]}"
case "$raw" in
  ""|"null") raw='[]' ;;
esac
judges=$(printf '%s' "$raw" | jq -ce --arg root "$root" '
  if . == null or (type == "array" and length == 0) then
    [{id: "judge", workdir: "\($root)-judge"}]
  elif type != "array" then
    error("context.request.models must be a JSON array")
  else
    . as $models
    | [range(0; $models | length) as $idx
       | $models[$idx] as $entry
       | if ($entry | type) != "object" then
           error("context.request.models[\($idx)] must be an object")
         else . end
       | (([$entry.label, $entry.llm_model, $entry.llm_provider]
           | map(select(type == "string" and length > 0)) | first) // "model-\($idx + 1)") as $raw_tag
       | ($raw_tag | gsub("[^A-Za-z0-9._-]+"; "-") | gsub("^[-.]+|[-.]+$"; "")) as $clean
       | {
           idx: $idx,
           tag: (if $clean == "" then "model-\($idx + 1)" else $clean end),
           exec: ($entry | del(.label))
         }
      ] as $entries
    | (reduce $entries[] as $e ({}; .[$e.tag] = ((.[$e.tag] // 0) + 1))) as $counts
    | (reduce $entries[] as $e (
        {seen: {}, items: []};
        (if $counts[$e.tag] > 1 then "\($e.tag)_\($e.idx + 1)" else $e.tag end) as $base
        | (if .seen[$base] then "\($base)_\($e.idx + 1)" else $base end) as $id
        | .seen[$id] = true
        | .items += [
            {id: $id, workdir: "\($root)-judge-\($id)"}
            + (if ($e.exec | length) > 0 then {execution: $e.exec} else {} end)
          ]
      ) | .items)
  end
')
mkdir -p "${SPARK_PROJECT_WORK_DIR}/checkouts"
if ! git -C "$root" rev-parse --git-dir >/dev/null 2>&1; then
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    git worktree add "$root" "$branch" >/dev/null
  else
    git worktree add -b "$branch" "$root" HEAD >/dev/null
  fi
fi
workdirs=$(printf '%s' "$judges" | jq -r '.[].workdir')
printf '%s\n' "$workdirs" | tr -d '\r' | while IFS= read -r dir; do
  [ -n "$dir" ] || continue
  if ! git -C "$dir" rev-parse --git-dir >/dev/null 2>&1; then
    git worktree add --detach "$dir" "$branch" >/dev/null
  fi
done
jq -cn \
  --arg path "$root" \
  --arg branch "$branch" \
  --argjson judges "$judges" \
  '{path: $path, branch: $branch, judges: $judges, round: 0, history: []}'
```
