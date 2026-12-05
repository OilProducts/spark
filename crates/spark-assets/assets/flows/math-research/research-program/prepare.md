---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_MAX_ACTIONS: context.request.max_actions
  exit_codes:
    '0': done
extensions:
  tool.artifacts.stderr: prepare.stderr.txt
  tool.artifacts.stdout: prepare.stdout.txt
routes:
  done:
    to: research
---

```sh
set -eu
mkdir -p .math-research history evidence
rm -f .math-research/current-action .math-research/repair-used .math-research/action-count .math-research/max-actions
MAX_ACTIONS="${SPARK_MAX_ACTIONS:-20}"
case "$MAX_ACTIONS" in
  ''|*[!0-9]*|0|0?*)
    echo "prepare: context.request.max_actions must be a positive integer without leading zeros, got '$MAX_ACTIONS'" >&2
    exit 1
    ;;
esac
if [ "$MAX_ACTIONS" -gt 32 ]; then
  echo "prepare: context.request.max_actions must be at most 32 (loop nodes allow 64 visits and verify/repair_budget may run twice per action), got '$MAX_ACTIONS'" >&2
  exit 1
fi
printf '0\n' > .math-research/action-count
printf '%s\n' "$MAX_ACTIONS" > .math-research/max-actions
if [ ! -f AGENTS.md ] && [ -f /opt/mathlab/workspace-template/AGENTS.md ]; then
  cp /opt/mathlab/workspace-template/AGENTS.md AGENTS.md
fi
if [ ! -f problem.md ] && [ -f /opt/mathlab/workspace-template/problem.md ]; then
  cp /opt/mathlab/workspace-template/problem.md problem.md
fi
if [ ! -f state.md ] && [ -f /opt/mathlab/workspace-template/state.md ]; then
  cp /opt/mathlab/workspace-template/state.md state.md
fi
touch problem.md state.md
git init -q 2>/dev/null || true
```
