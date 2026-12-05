---
type: tool
title: Prepare Workspace
config:
  exit_codes:
    '0': done
extensions:
  tool.artifacts.stderr: prepare-workspace.stderr.txt
  tool.artifacts.stdout: prepare-workspace.stdout.txt
routes:
  done:
    to: formalize
---

```sh
set -eu
mkdir -p .mathlab
rm -f .mathlab/lean-gate.log
if [ ! -f AGENTS.md ] && [ -f /opt/mathlab/workspace-template/AGENTS.md ]; then
  cp /opt/mathlab/workspace-template/AGENTS.md AGENTS.md
fi
if [ ! -f DOSSIER.md ] && [ -f /opt/mathlab/workspace-template/DOSSIER.md ]; then
  cp /opt/mathlab/workspace-template/DOSSIER.md DOSSIER.md
fi
if [ ! -d lean ]; then
  if [ ! -d /opt/mathlab/template ]; then
    echo "prepare_workspace: missing math-lab Lean template at /opt/mathlab/template (launch with execution_profile_id math-lab)" >&2
    exit 1
  fi
  cp -r /opt/mathlab/template lean
fi
git init -q 2>/dev/null || true
```
