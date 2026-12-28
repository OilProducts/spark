---
name: simplicity-audit
description: Use when reviewers return substantive findings on a change and you are deciding how to address them, or when you want a read-only pass to check whether a PR, module, or architecture can be simplified.
---

Perform a read-only design assessment focused on conceptual simplicity—either on a set of review findings or across a PR, module, or architecture. Do not edit repository files or GitHub state.

1. Hold scope: audit the code, boundaries, and findings in front of you against the stated goal. Do not broaden the audit into questioning whether the overall initiative should exist unless asked.
2. Look for the underlying setup: inspect the real code, callers, and dependency boundaries. Ask *"is there a conceptually simple way to address this?"* rather than *"what is the smallest patch?"* Distinguish between special-casing a symptom and adopting a cleaner invariant, state owner, or data representation that eliminates an entire class of bugs or complexity.
3. Weigh doing nothing equally: evaluate keeping the current code as-is alongside redesigns and local fixes. Recommending no change—or rejecting an unnecessary finding with concrete evidence—is a valid outcome.
4. Keep effort proportionate: focus on structural decisions, state ownership, lifecycle boundaries, and recurring failure modes. Avoid separate simplicity passes for trivial cosmetic or minor test-only nits.
5. Return advisory guidance, not approval: state the recommended path (including leaving the code unchanged when best), which findings or bug classes it eliminates, its trade-offs, and any risks it could introduce. This pass advises the implementer and is separate from independent sign-off; any redesign adopted must still go through independent review and verification.
