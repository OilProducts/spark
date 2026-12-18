---
name: catch-up
description: Recover commitments and decisions after a long absence, compaction or an interrupted Spark conversation.
---

Start with the latest user instructions. Use `spark request list --to self` for what you owe and `spark request list --from self` for what you are waiting on, including questions for the user. The short reminder can omit requests. Compare with `spark request list --all` if a response seems missing.

For each consequential gap, read the relevant exchange with `spark conversation read <handle> --last 10 --text`. Use JSON for exact IDs and earlier pages if needed. Check the work itself. An old question can have a newer answer. A closed request can report a failed attempt.

Resume one independent next step within scope. Reference the original request when correcting a misunderstanding. Avoid issuing a duplicate assignment or asking the user again for an existing decision. If blocked, state what is outstanding and end the turn.
