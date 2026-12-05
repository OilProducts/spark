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
  ':!.mathlab/*.log' \
  ':!.mathlab/round' \
  ':!.mathlab/max-rounds'
if git diff --cached --quiet; then
  echo "Skipping commit: no repository changes detected."
  exit 0
fi
git commit -m "Explore: $(head -c 72 survey.md 2>/dev/null | head -1 || echo session)"
```
