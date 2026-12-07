---
type: tool
title: Locate Run
config:
  env_map:
    SPARK_RUNS_ROOT: internal.runs_dir
    SPARK_TARGET_RUN_ID: context.request.run_id
  exit_codes:
    '0': done
    '2': missing
  output_map:
    context.retro.run_dir: run_dir
contracts:
  writes_context:
  - context.retro.run_dir
routes:
  done:
    to: diagnose
  missing:
    to: failed
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "locate_run: jq is required" >&2; exit 1; }
# Default runs live in <project-id>/runs/<run-id>, an external runs root
# holds <project-id>/<run-id>.
run_dir=
for dir in "$SPARK_RUNS_ROOT"/*/runs/"$SPARK_TARGET_RUN_ID" "$SPARK_RUNS_ROOT"/*/"$SPARK_TARGET_RUN_ID"; do
  if [ -f "$dir/manifest.json" ]; then
    run_dir=$dir
    break
  fi
done
if [ -z "$run_dir" ]; then
  echo "run $SPARK_TARGET_RUN_ID not found under $SPARK_RUNS_ROOT" >&2
  printf '{"run_dir":null}\n'
  exit 2
fi
jq -cn --arg run_dir "$run_dir" '{run_dir: $run_dir}'
```
