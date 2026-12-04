---
type: tool
title: Sync Judges
config:
  env_map:
    SPARK_BRANCH: context.workspace.branch
    SPARK_JUDGE_A_PATH: context.workspace.judge_a_path
    SPARK_JUDGE_B_PATH: context.workspace.judge_b_path
    SPARK_ROUND: context.climb.round
    SPARK_RUN_ID: internal.run_id
  exit_codes:
    '0': done
  output_map:
    context.climb.evidence_dir: evidence_dir
runtime:
  max_visits: 64
contracts:
  writes_context:
  - context.climb.evidence_dir
routes:
  done:
    to: judges
    description: Every judge's checkout is at the branch's latest commit and this round's evidence folder exists.
---

```sh
# Tracked files match the branch; ignored build output stays, so each
# judge's rebuilds are incremental. Evidence is kept per round for people
# to follow the climb; the run never deletes it.
set -eu
for dir in "$SPARK_JUDGE_A_PATH" "$SPARK_JUDGE_B_PATH"; do
  git -C "$dir" checkout --quiet --force --detach "$SPARK_BRANCH"
done
evidence="${SPARK_PROJECT_WORK_DIR}/hill-climb/${SPARK_RUN_ID}/round-$((SPARK_ROUND + 1))"
mkdir -p "$evidence/judge_a" "$evidence/judge_b"
printf '{"evidence_dir":"%s"}' "$evidence"
```
