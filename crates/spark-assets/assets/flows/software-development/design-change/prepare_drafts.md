---
type: tool
title: Prepare Drafts
config:
  env_map:
    SPARK_MODELS: context.request.models
  exit_codes:
    '0': done
  output_map:
    context.explore.items: items
contracts:
  writes_context:
  - context.explore.items
routes:
  done:
    to: explore
    description: The draft item list is prepared for exploration.
---

```sh
set -eu
raw="${SPARK_MODELS:-[]}"
case "$raw" in
  ""|"[]"|"null")
    printf '{"items":[{"id":"smallest","aim":"smallest"},{"id":"cleanest","aim":"cleanest"}]}\n'
    exit 0
    ;;
esac
command -v jq >/dev/null 2>&1 || { echo "prepare_drafts: jq is required" >&2; exit 1; }
printf '%s' "$raw" | jq -ce '
  if type != "array" then error("context.request.models must be a JSON array")
  elif length == 0 then
    {items: [{id: "smallest", aim: "smallest"}, {id: "cleanest", aim: "cleanest"}]}
  else
    . as $models
    | [range(0; $models | length) as $idx
       | $models[$idx] as $entry
       | if ($entry | type) != "object" then
           error("context.request.models[\($idx)] must be an object")
         else . end
       | (([$entry.label, $entry.llm_model, $entry.llm_provider]
           | map(select(type == "string" and length > 0)) | first) // "model-\($idx + 1)") as $raw_tag
       | ($raw_tag | gsub("[^A-Za-z0-9._-]+"; "-") | gsub("^-+|-+$"; "")) as $clean
       | {
           idx: $idx,
           tag: (if $clean == "" then "model-\($idx + 1)" else $clean end),
           exec: ($entry | del(.label))
         }
      ] as $entries
    | (reduce $entries[] as $e ({}; .[$e.tag] = ((.[$e.tag] // 0) + 1))) as $counts
    | {items: [
        $entries[] as $e
        | (if $counts[$e.tag] > 1 then "\($e.tag)_\($e.idx + 1)" else $e.tag end) as $suffix
        | ("smallest", "cleanest") as $aim
        | {id: "\($aim)_\($suffix)", aim: $aim}
          + (if ($e.exec | length) > 0 then {execution: $e.exec} else {} end)
      ]}
  end
'
```
