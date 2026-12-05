---
type: tool
title: Commit Result
config:
  exit_codes:
    '0': done
extensions:
  tool.artifacts.stderr: commit-result.stderr.txt
  tool.artifacts.stdout: commit-result.stdout.txt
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
git commit -m "Formalize: $(head -c 72 .mathlab/theorems.txt 2>/dev/null | head -1 || echo result)"
```
