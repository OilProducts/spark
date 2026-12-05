---
type: tool
title: Validate
config:
  decision_field: decision
  env_map:
    SPARK_VALIDATION_COMMAND: context.validation.command
    SPARK_WORKSPACE_PATH: context.workspace.path
  output_map:
    context.milestone.commit: commit
    context.validation.command_exit_code: command_exit_code
    context.validation.command_output: command_output
contracts:
  writes_context:
  - context.validation.command_exit_code
  - context.validation.command_output
  - context.milestone.commit
routes:
  passed:
    to: done
  rejected:
    to: implement
---

```sh
# Prints one JSON object and exits 0 for both decisions: passed when the
# validation command exits 0 and the worktree is clean, rejected for any
# nonzero command status. Any nonzero exit of this wrapper (workspace, jq,
# empty command, dirty tree after validation, log allocation, read or removal
# failure) is an execution error, not a validation result.
set -eu
command -v jq >/dev/null 2>&1 || { echo "validate: jq is required" >&2; exit 1; }
[ -n "$(printf '%s' "$SPARK_VALIDATION_COMMAND" | tr -d '[:space:]')" ] || {
  echo "validate: validation command must be non-empty" >&2
  exit 1
}
cd "$SPARK_WORKSPACE_PATH"
log=$(mktemp)
tail_log=$(mktemp)
trap 'rm -f "$log" "$tail_log"' EXIT
status=0
sh -ec "$SPARK_VALIDATION_COMMAND" >"$log" 2>&1 || status=$?
if [ "$status" -eq 0 ]; then
  dirty=$(git status --porcelain)
  if [ -n "$dirty" ]; then
    echo "validate: worktree has uncommitted or untracked changes after validation:" >&2
    printf '%s\n' "$dirty" >&2
    exit 1
  fi
  decision=passed
  limit=2000
  commit=$(git rev-parse HEAD)
else
  decision=rejected
  limit=20000
  commit=
fi
tail -c "$limit" "$log" >"$tail_log"
result=$(jq -Rsc --arg decision "$decision" --argjson code "$status" --arg commit "$commit" \
  '{decision: $decision, command_exit_code: $code, command_output: ., commit: (if $commit == "" then null else $commit end)}' <"$tail_log")
rm -f "$log" "$tail_log"
printf '%s\n' "$result"
```
