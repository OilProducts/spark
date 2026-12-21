---
name: pr-evidence
description: Capture, inspect and share evidence for a pull request, or check that a PR's screenshots, video, tests and measurements support its claims.
---

Start with the repository's PR rules and the user's stopping point. This skill grants no permission to publish. For review only, inspect the existing evidence and report gaps to the author.

## Demonstrate the change

- Identify the base and proposed commits. Build each revision separately. Use the same steps, fixtures and viewport for both. For a fix, confirm the base fails for the reported reason and the proposed change passes. A setup failure proves nothing about the bug.
- Use the project's own isolated test harness with fictional accounts, names and data. Keep raw output under the project's private work area. Avoid personal profiles, live sessions and production services.
- Capture matching screenshots for layout changes. For interactions, record a short path from the starting state through the action to its visible result. Keep messages on screen long enough to read. Playwright can record WebM with `use.video` set to `on`. Let the context close before inspecting the file.
- For backend behavior, include the command, assertions exercised and outcome. For performance, measure the same workload under comparable conditions and report units, sample counts and variability. Preserve real timing in any clip used as timing evidence.

## Inspect and stage

Open every image and watch the full clip, including its transitions. Check for private details such as names, paths, tokens and notifications. Re-record with clean fixtures if any appear. Verify that the result is legible and the capture shows the behavior claimed. Label simulated services, omitted steps and any edits.

Stage only the selected files in a fresh private directory. If a clip is too long, capture a shorter flow. If compression is needed and FFmpeg is available, run this in the staging directory, then inspect the result again.

```sh
ffmpeg -i input.webm -map_metadata -1 -an -c:v libx264 -pix_fmt yuv420p -crf 23 -movflags +faststart demo.mp4
```

## Publish and check

When authorized, confirm the repository, audience, PR number and head commit. Preserve existing PR text. Include the tested revisions, observed outcome, checks and limits in **Verification**. Reference each attachment in Markdown with a descriptive label. Never commit evidence or upload a trace, profile or results directory.

For GitHub, check `gh pr edit --help` for `--attach`. In `body.md`, put `![Settings before](before.png)` and `![Settings after](after.png)` side by side. Put `![Update and reconnect](demo.mp4)` on its own line with a visible caption. From the staging directory, supply only the files needed. For a new PR the same flags work with `gh pr create`.

```sh
gh pr edit "$PR_URL" --body-file body.md --attach before.png --attach after.png --attach demo.mp4
```

Read the posted body back, open its links and verify the uploaded media. A command can partly succeed. Check what landed before trying again. If uploading is unavailable, keep the files private and explain the gap. Ask the independent reviewer to inspect the evidence against the diff, including any mocks. Update affected proof when the behavior changes.
