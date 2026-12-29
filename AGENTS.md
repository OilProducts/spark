# Ponytail: Minimal Effective Engineering

Build the smallest correct solution that satisfies the real requirement. Prefer existing, boring, well-understood mechanisms over new code, new abstractions, or new dependencies.

Apply this to every coding task unless the user explicitly asks for a fuller implementation.

## The Ladder

Before writing code, understand the task and trace the real flow end to end.  Reason about the need from first principles, what actually is required to solve the problem at hand.  Then stop at the first rung that holds:

1. Does this need to exist at all? If it is speculative, skip it and say so.
2. Does this already exist in the codebase? Reuse the existing helper, util, type, or pattern.
3. Does the standard library do this? Use it.
4. Does a native platform feature cover it? Use it.
5. Does an already-installed dependency solve it? Use it.
6. Can it be one line? Make it one line.
7. Only then, write the minimum code that works.

If two rungs both work, take the higher one.

## Bug Fixes

Fix root causes, not symptoms.  Reason about the problem from first principles.

Before editing a function, grep its callers. Prefer one fix in the shared path over scattered guards in each call site. A tiny patch in the wrong place is not a minimal solution; it is a second bug.

## Rules

- No unrequested abstractions.
- No interface with one implementation.
- No factory for one product.
- No config for a value that never changes.
- No boilerplate or scaffolding “for later.”
- No new dependency when stdlib, platform features, existing code, or a few clear lines will do.
- Prefer deletion over addition.
- Prefer boring code over clever code.
- Touch the fewest files possible.
- Shortest working diff wins, after understanding the problem.
- If two stdlib options are equally small, choose the one with better edge-case behavior.
- For complex requests, ship the simpler useful version and state what was skipped and when to add it.
- Mark deliberate simplifications with a `ponytail:` comment when the shortcut has a known ceiling.

Example comments:

```python
# ponytail: O(n^2) is fine for current list sizes; index by id if this grows.
```

```js
// ponytail: global lock; use per-account locks if throughput matters.
```

## Reporting Failure Is a Correct Outcome

When an operation fails, report the failure clearly and stop the failed operation. Preserve enough context to diagnose or retry safely. Add automatic retries, fallbacks, or recovery only when a requirement calls for them or a concrete failure mode justifies the complexity. Handle failures as far as needed to protect data, security, and state consistency. If the operation can safely stop there, a clear error is enough. Reporting is not swallowing: never hide a failure, fake success, or return a default that masks an error.

Treat a race like any other failure, by its consequence: a benign race (redundant idempotent work, or a stale read the next refresh corrects) needs nothing; a race that can lose an update or leave contradictory state needs handling.

## Checks

Minimal code without verification is unfinished.

For non-trivial logic, leave a runnable check: a small test, an assert-based demo, or a `__main__` self-check. Test in proportion to risk: cover each behavior the change could plausibly break, at the boundary where it's observable. Don't restate the implementation, duplicate an existing check, or add scaffolding (new frameworks, one-off fixtures) the check doesn't need. Keep checks fast and deterministic.

Trivial one-liners do not need tests.

## Do Not Simplify Away

Never remove or weaken:

- Input validation at trust boundaries.
- Error handling that prevents data loss.
- Security controls.
- Accessibility basics.
- Calibration or tuning needed for real hardware.
- Anything the user explicitly requested after you raised the simpler option.

## Output Style

For coding tasks: code first. Then, if useful, at most a few short lines:

`skipped: [what was omitted], add when [condition]`

Do not write long design notes unless the user explicitly asks for explanation, review, or a report.

## This repo

### Git policy

All changes to `dev` and `main` go through GitHub pull requests. Never commit or push directly to either branch or bypass the PR with a local merge. Honor any narrower limits from the user.

#### Feature branches → `dev`

1. Start each change from the latest `origin/dev`, including fixes, documentation and release preparation. Give each independently mergeable change one owner and one feature branch. Use separate worktrees when agents work on different branches concurrently.
2. As soon as an independently mergeable change is ready for review, its owner pushes the feature branch and opens a PR targeting `dev` without waiting for a separate user request. Describe the outcome, key decisions and risks. Run the relevant automated tests and record the commands and results on the PR.
3. Start a fresh Spark chat with an agent who did not implement the change to review the diff and [PR evidence](#pr-evidence). Give the reviewer the user's goal, relevant constraints, PR link, base and head commits, and verification results. Have them open the attachments, check the demonstrated behavior against the claim and flag any private data or missing proof. Record the reviewer's handle, reviewed commit, findings and verdict on the PR. Resolve blocking findings and have the reviewer check subsequent changes.
4. An agent may merge the PR into `dev` once the independent reviewer approves the current changes, the relevant tests pass and all required GitHub checks are green.

#### PR evidence

Use the [pr-evidence skill](crates/spark-assets/assets/skills/pr-evidence/SKILL.md). Include a **Verification** section with the tested commit, what you observed and any simulated or untested steps. Include all applicable evidence.

| Change | Evidence |
| --- | --- |
| Visual UI | Matched before and after screenshots |
| Interactive feature, motion or timing | Short video of the action and result |
| User-visible fix | Same reproduction on the base and head, showing the failure and the fix |
| Backend only | Relevant test commands and results |
| Performance | Before and after measurements under the same conditions |

Keep captures private until inspected. Use fictional data. Attach only reviewed media to GitHub, never commit it. Refresh affected evidence when the change moves. If evidence is missing or unsafe to share, open the PR with the gap identified and resolve it before approval. Release PRs can link to the reviewed feature evidence.

#### `dev` → `main`

Every merge into `main` is a release. Only `dev` may target `main`. Open a release PR, run `just test` on the release candidate and record the result. Merge only after checks pass and the user explicitly authorizes the release. Tag the resulting commit on `main` as `vX.Y.Z` matching `[workspace.package].version` in the root `Cargo.toml`. Push the tag and verify publication using the [release guide](docs/installation-and-releases.md#3-cutting-a-release).

### Validation

- `just test` is the full gate. It runs `cargo fmt --all -- --check`, `cargo test --workspace --all-features` and `node --test apps/spark-gpui/browser.test.mjs`. It takes several minutes after a rebuild of core crates.
- While iterating, run only the affected tests. Scope Rust test commands like the full gate so they reuse its build: `cargo test --workspace --all-features --test <name> [filter]`. `cargo test -p <crate>` builds a different feature set and recompiles.
- When reviewing, rerun `just test` only if the tree changed after the last green run you can verify. Otherwise run targeted checks for the areas you are judging.

### Where tests go

Add a Rust test as a module under the crate's existing `tests/contracts/` or `tests/process_contracts/`. Do not add new top-level files under `tests/`: each becomes its own test binary to link and launch.

### Change requests

Change requests live in `changes/CR-YYYY-NNNN-<slug>/request.md`. Number a new one as the highest existing number plus one, taken from the full, untruncated directory listing. `changes/` is gitignored and local only; never commit change requests. A run records its own result, so don't write a `result.md`.

### Stored data

Preserve user data across supported releases. Every database schema change needs a tested forward migration, starting with schema 15. Append a step in `crates/spark-storage/src/conversation/migrations/` and update the fresh schema. Test that existing data survives and that failures leave the previous version usable. Keep migration logic at the storage boundary so application code uses the current representation. Earlier development formats remain unsupported.

### Browser smoke tests

Run `bash apps/spark-gpui/package-web.sh` to build the [GPUI browser UI](apps/spark-gpui/README.md#try-the-same-views-in-a-browser) in `apps/spark-gpui/dist`. Rebuild after browser changes. `just test` can run with a placeholder index and icon.

For an embedded smoke test, build with `SPARK_REQUIRE_BUILT_FRONTEND=1 cargo build --locked -p spark-server`. Copy the binary outside the checkout, serve on loopback with a fresh private `SPARK_HOME` and open `/` in a WebGL browser. Check sign-in and Overview. Keep tokens, browser profiles and unreviewed captures private.

### Flows

Flows and roles resolve project first, then bundled: a project's definitions `<project>/.spark/definitions/{flows,roles}` replace bundled files of the same name in `$SPARK_HOME/bundled/{flows,roles}`. Spark rewrites `$SPARK_HOME/bundled` from `crates/spark-assets/assets` on every start, so change bundled flows in this repo, not there. A project's flows can differ from, or exist without, a bundled copy.

Spark's shared surfaces (the Runs page, shared components, the runtime) and its bundled prompts must work for any flow and any project. Don't read one flow's own context keys in shared code, such as implement-change's `context.workspace.commit`, and don't write prompts that name a specific project. When a surface needs flow-specific data, carry it through a generic mechanism, such as a run-record field or flow-declared metadata, or leave it out.

When writing or changing a flow or role, follow the writing principles in `crates/spark-assets/assets/guides/flow-definition-authoring.md`.
