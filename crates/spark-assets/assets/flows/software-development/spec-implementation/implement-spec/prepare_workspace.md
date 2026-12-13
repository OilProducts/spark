---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_RUN_ID: internal.run_id
    SPARK_SPEC_PATH: context.request.spec_path
  exit_codes:
    '0': done
  output_map:
    context.spec.path: spec_path
    context.workspace.base_commit: base_commit
    context.workspace.branch: branch
    context.workspace.path: path
contracts:
  writes_context:
  - context.workspace.path
  - context.workspace.branch
  - context.workspace.base_commit
  - context.spec.path
routes:
  done:
    to: design_architecture
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "prepare_workspace: jq is required" >&2; exit 1; }
repo_root=$(git rev-parse --show-toplevel)
spec_path=$SPARK_SPEC_PATH
fail_spec() { echo "spec_path: $*" >&2; exit 1; }
[ -n "$spec_path" ] || fail_spec "must be non-empty"
# Avoid backslash escaping through Git Bash's command line and jq's Windows line endings.
backslash=$(jq -jn '[92] | implode')
case "$spec_path" in
  /*|*/|*"$backslash"*|[A-Za-z]:*) fail_spec "expected a repository-relative file: $spec_path" ;;
esac
# Reject symlinks in every component, including dangling destination links.
check_spec_path() {
  path=$1
  remaining=$spec_path
  while [ -n "$remaining" ]; do
    component=${remaining%%/*}
    case "$component" in
      ''|.|..|.git) fail_spec "unsafe path: $spec_path" ;;
    esac
    path="$path/$component"
    [ ! -L "$path" ] || fail_spec "symlink in path: $path"
    case "$remaining" in
      */*) remaining=${remaining#*/} ;;
      *) remaining='' ;;
    esac
  done
}
check_spec_path "$repo_root"
[ -f "$repo_root/$spec_path" ] && [ -r "$repo_root/$spec_path" ] ||
  fail_spec "missing or unreadable file: $spec_path"
base_commit=$(git rev-parse --verify HEAD^{commit})
in_head=0
if git cat-file -e "${base_commit}:${spec_path}" 2>/dev/null; then
  in_head=1
elif ! git check-ignore -q -- "$spec_path" 2>/dev/null; then
  fail_spec "spec file must be committed in HEAD (or gitignored) so the isolated worktree stays clean: $spec_path"
fi
branch="spark/implement-spec/${SPARK_RUN_ID}"
checkout_root="${SPARK_PROJECT_WORK_DIR}/checkouts"
worktree="${checkout_root}/${SPARK_RUN_ID}"
mkdir -p "$checkout_root"
if [ -d "$worktree" ] && git -C "$worktree" rev-parse --git-dir >/dev/null 2>&1; then
  existing=$(git -C "$worktree" rev-parse --abbrev-ref HEAD)
  if [ "$existing" != "$branch" ]; then
    echo "prepare_workspace: existing worktree $worktree is on unexpected branch $existing" >&2
    exit 1
  fi
else
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    git worktree add "$worktree" "$branch" >/dev/null
  else
    git worktree add -b "$branch" "$worktree" "$base_commit" >/dev/null
  fi
fi
if [ "$in_head" -eq 0 ]; then
  check_spec_path "$worktree"
  destination="$worktree/$spec_path"
  if [ -e "$destination" ]; then
    [ -f "$destination" ] && cmp -s "$repo_root/$spec_path" "$destination" ||
      fail_spec "checkout content conflicts with source: $spec_path"
  else
    mkdir -p "$(dirname "$destination")"
    cp "$repo_root/$spec_path" "$destination"
  fi
fi
jq -cn \
  --arg path "$worktree" \
  --arg branch "$branch" \
  --arg base_commit "$base_commit" \
  --arg spec_path "$spec_path" \
  '{path: $path, branch: $branch, base_commit: $base_commit, spec_path: $spec_path}'
```
