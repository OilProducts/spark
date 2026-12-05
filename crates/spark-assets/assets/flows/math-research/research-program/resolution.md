---
type: tool
title: Check Resolution
config:
  decision_field: decision
runtime:
  max_visits: 64
extensions:
  tool.artifacts.stderr: resolution.stderr.txt
  tool.artifacts.stdout: resolution.stdout.txt
routes:
  budget_reached:
    to: budget_reached
  open:
    to: research
  resolved:
    to: done
---

```sh
# Prints one JSON object and exits 0 for all three decisions: resolved for a
# valid human acceptance or a candidate resolution.json with an allowed kind,
# claim ID, .verified marker, and passing verify.sh; budget_reached when still
# open and the incremented action count reaches .math-research/max-actions;
# open otherwise. Missing bash/jq, an unreadable or invalid action ID or
# budget file, max <= 0, and malformed human acceptance files exit nonzero as
# execution errors.
set -eu
for tool in bash jq; do
  command -v "$tool" >/dev/null 2>&1 || { echo "resolution: $tool is required" >&2; exit 1; }
done
ACTION="$(cat .math-research/current-action)"
case "$ACTION" in A[0-9][0-9][0-9][0-9]) ;; *) echo "Invalid action id: $ACTION" >&2; exit 1;; esac
COUNT=0
if [ -e .math-research/action-count ]; then COUNT="$(cat .math-research/action-count)"; fi
MAX=20
if [ -e .math-research/max-actions ]; then MAX="$(cat .math-research/max-actions)"; fi
for value in "$COUNT" "$MAX"; do
  case "$value" in
    ''|*[!0-9]*|0?*)
      echo "resolution: expected a nonnegative integer without leading zeros, got '$value'" >&2
      exit 1
      ;;
  esac
done
if [ "$MAX" -le 0 ]; then
  echo "resolution: .math-research/max-actions must be positive, got $MAX" >&2
  exit 1
fi
DIR="evidence/$ACTION"
HUMAN=.math-research/human-accepted-resolution.json
record_action() {
  COUNT=$((COUNT + 1))
  printf '%s\n' "$COUNT" > .math-research/action-count
}
still_open() {
  echo "$1" >&2
  record_action
  if [ "$COUNT" -ge "$MAX" ]; then
    echo "BUDGET REACHED: action $COUNT of $MAX complete; stopping cleanly." >&2
    printf '{"decision":"budget_reached"}\n'
  else
    echo "Action $COUNT of $MAX complete; continuing research." >&2
    printf '{"decision":"open"}\n'
  fi
  exit 0
}
if [ -e "$HUMAN" ]; then
  jq -e '.claim_id | type == "string" and length > 0' "$HUMAN" >/dev/null || {
    echo "resolution: $HUMAN must name a nonempty string claim_id" >&2
    exit 1
  }
  record_action
  echo "Human-accepted reviewed proof recorded." >&2
  printf '{"decision":"resolved"}\n'
  exit 0
fi
[ -e "$DIR/resolution.json" ] || still_open "Problem remains open."
[ -f "$DIR/resolution.json" ] && [ -r "$DIR/resolution.json" ] || {
  echo "resolution: cannot read $DIR/resolution.json" >&2
  exit 1
}
[ -f "$DIR/.verified" ] || still_open "Candidate resolution has no .verified marker; problem remains open."
jq -e '.kind == "certified_proof" or .kind == "verified_counterexample"' "$DIR/resolution.json" >/dev/null 2>&1 ||
  still_open "Candidate resolution has an unsupported kind; problem remains open."
jq -e '.claim_id | type == "string" and length > 0' "$DIR/resolution.json" >/dev/null 2>&1 ||
  still_open "Candidate resolution has no valid claim_id; problem remains open."
[ -f "$DIR/verify.sh" ] || still_open "Candidate resolution has no verify.sh; problem remains open."
status=0
bash "$DIR/verify.sh" >&2 || status=$?
[ "$status" -eq 0 ] || still_open "Candidate verifier exited with status $status; problem remains open."
record_action
echo "Mechanically verified resolution accepted." >&2
printf '{"decision":"resolved"}\n'
```
