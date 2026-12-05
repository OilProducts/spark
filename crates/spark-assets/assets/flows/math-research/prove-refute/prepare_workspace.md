---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_MAX_ROUNDS: context.request.max_rounds
  exit_codes:
    '0': done
extensions:
  tool.artifacts.stderr: prepare-workspace.stderr.txt
  tool.artifacts.stdout: prepare-workspace.stdout.txt
routes:
  done:
    to: frame_problem
---

```sh
set -eu
mkdir -p .mathlab shared prover refuter
rm -f .mathlab/round .mathlab/max-rounds .mathlab/*-gate.log prover/PROVED refuter/REFUTED
MAX_ROUNDS="${SPARK_MAX_ROUNDS:-3}"
case "$MAX_ROUNDS" in
  ''|*[!0-9]*|0|0?*)
    echo "prepare_workspace: context.request.max_rounds must be a positive integer without leading zeros, got '$MAX_ROUNDS'" >&2
    exit 1
    ;;
esac
if [ "$MAX_ROUNDS" -gt 32 ]; then
  echo "prepare_workspace: context.request.max_rounds must be at most 32 (outer loop nodes are capped at 32 visits), got '$MAX_ROUNDS'" >&2
  exit 1
fi
printf '0\n' > .mathlab/round
printf '%s\n' "$MAX_ROUNDS" > .mathlab/max-rounds
if [ ! -f AGENTS.md ] && [ -f /opt/mathlab/workspace-template/AGENTS.md ]; then
  cp /opt/mathlab/workspace-template/AGENTS.md AGENTS.md
fi
if [ ! -f DOSSIER.md ] && [ -f /opt/mathlab/workspace-template/DOSSIER.md ]; then
  cp /opt/mathlab/workspace-template/DOSSIER.md DOSSIER.md
fi
git init -q 2>/dev/null || true
```
