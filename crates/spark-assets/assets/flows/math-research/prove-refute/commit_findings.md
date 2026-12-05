---
type: tool
title: Commit Findings
config:
  exit_codes:
    '0': done
extensions:
  tool.artifacts.stderr: commit-findings.stderr.txt
  tool.artifacts.stdout: commit-findings.stdout.txt
routes:
  done:
    to: done
---

```sh
set -eu
git add -A -- . \
  ':!.mathlab/round' \
  ':!.mathlab/max-rounds' \
  ':!.mathlab/*-gate.log' \
  ':!prover/PROVED' \
  ':!refuter/REFUTED'
if git diff --cached --quiet; then
  echo "Skipping commit: no repository changes detected."
  exit 0
fi
git commit -m "ProveRefute: $(head -c 72 shared/statement.md 2>/dev/null | head -1 || echo session)"
```
