---
type: tool
title: Prepare Workspace
config:
  env_map:
    SPARK_BASE_REF: context.task.base_ref
    SPARK_RUN_ID: internal.run_id
    SPARK_TASK_ARTIFACT: context.task.artifact_path
  exit_codes:
    '0': done
  output_map:
    context.workspace.base_commit: base_commit
    context.workspace.branch: branch
    context.workspace.path: path
contracts:
  writes_context:
  - context.workspace.path
  - context.workspace.branch
  - context.workspace.base_commit
routes:
  done:
    to: implement
---

```sh
set -eu
command -v jq >/dev/null 2>&1 || { echo "prepare_workspace: jq is required" >&2; exit 1; }
repo_root=$(git rev-parse --show-toplevel)
artifact=$SPARK_TASK_ARTIFACT
fail_artifact() { echo "task artifact: $*" >&2; exit 1; }
# Reject symlinks in every component, including dangling destination links.
check_artifact_path() {
  path=$1
  remaining=$artifact
  while [ -n "$remaining" ]; do
    component=${remaining%%/*}
    case "$component" in
      ''|.|..|.git) fail_artifact "unsafe path: $artifact" ;;
    esac
    path="$path/$component"
    [ ! -L "$path" ] || fail_artifact "symlink in path: $path"
    case "$remaining" in
      */*) remaining=${remaining#*/} ;;
      *) remaining='' ;;
    esac
  done
}
if [ -n "$artifact" ]; then
  # Avoid backslash escaping through Git Bash's command line and jq's Windows line endings.
  backslash=$(jq -jn '[92] | implode')
  case "$artifact" in
    /*|*/|*"$backslash"*|[A-Za-z]:*) fail_artifact "expected a repository-relative file: $artifact" ;;
  esac
  check_artifact_path "$repo_root"
  [ -f "$repo_root/$artifact" ] && [ -r "$repo_root/$artifact" ] ||
    fail_artifact "missing or unreadable source: $artifact"
fi
base_commit=$(git rev-parse --verify "${SPARK_BASE_REF}^{commit}")
branch="spark/implement-change/${SPARK_RUN_ID}"
# Worktrees live in the project's private work area, outside the checkout
# and never inside .git: tooling such as Vite refuses to serve or resolve
# paths matching **/.git/**.
checkout_root="${SPARK_PROJECT_WORK_DIR}/checkouts"
worktree="${checkout_root}/${SPARK_RUN_ID}"
mkdir -p "$checkout_root"
if [ -d "$worktree" ] && git -C "$worktree" rev-parse --git-dir >/dev/null 2>&1; then
  existing=$(git -C "$worktree" rev-parse --abbrev-ref HEAD)
  if [ "$existing" != "$branch" ]; then
    echo "existing worktree $worktree is on unexpected branch $existing" >&2
    exit 1
  fi
else
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    git worktree add "$worktree" "$branch" >/dev/null
  else
    git worktree add -b "$branch" "$worktree" "$base_commit" >/dev/null
  fi
fi
if [ -n "$artifact" ]; then
  check_artifact_path "$worktree"
  destination="$worktree/$artifact"
  if [ -e "$destination" ]; then
    [ -f "$destination" ] && cmp -s "$repo_root/$artifact" "$destination" ||
      fail_artifact "checkout content conflicts with source: $artifact"
  else
    mkdir -p "$(dirname "$destination")"
    cp "$repo_root/$artifact" "$destination"
  fi
fi
jq -cn --arg path "$worktree" --arg branch "$branch" --arg base_commit "$base_commit" \
  '{path: $path, branch: $branch, base_commit: $base_commit}'
```
