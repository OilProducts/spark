# Spark desktop and browser

The desktop runs natively with GPUI. The WebAssembly client shares its conversation, project sidebar and composer.

## Asynchronous operations

Capture the input, destination and relevant revisions when the user acts. Run checks and writes independently of the visible panel. Keep pending state, results and errors with the affected chat, request, project or setting. Block only conflicting actions. Leaving a view can cancel obsolete reads. It must let submitted writes finish without moving focus or changing another draft.

Show the last verified data while refreshing when its identity and permissions still match. Indicate when it may be stale. Check identity and revisions before applying late replies. Keep drafts on failure, report uncertain outcomes and never repeat a write automatically.

To test this rule, hold the first check for **Send** in chat A. Switch to B, send there and type another draft. Release A’s check and verify both chats. Repeat with A’s final reply held, then lost. Verify that **Stop** works for a confirmed running turn, B’s new draft stays intact and retrying A unchanged reuses its turn ID.

## Start a native window

Use Rust 1.101 or newer and the GPUI platform build dependencies. On Ubuntu the X11 build needs the development packages for XCB, xkbcommon, xkbcommon-x11, FreeType and fontconfig. From the repository root in an ordinary owner shell, with `SPARK_API_BASE_URL` unset, run

```sh
SPARK_HOME="$PWD/target/gpui-home" cargo run --locked -p spark-gpui
```

The window starts Spark’s server on a private loopback port and stops it on close. On macOS, **Spark → Quit Spark** (⌘Q) closes the window and stops the server. The **Edit** menu uses the focused control’s shortcuts. No browser build is needed. For this development build use an explicit, separate home. Startup refuses the default `~/.spark` location, a busy home and managed agent sessions. Keep this disposable example outside any data you want to retain through a `cargo clean`.

On Linux, if local agents need the matching `spark` CLI, use this launch instead. From the repository root in an owner shell with `SPARK_API_BASE_URL` unset, build both binaries from the same checkout into one native debug directory.

```sh
cargo build --locked -p spark-cli --bin spark --target-dir target/gpui-native &&
  SPARK_HOME="$PWD/target/gpui-home" cargo run --locked -p spark-gpui --target-dir target/gpui-native
```

The embedded server puts the window’s binary directory first on the agent’s `PATH`. Without `spark` beside the window, agents may find a different CLI or none. When you [attach to a development server](#attach-to-a-development-server), that server sets the agent’s `PATH`.

**Sending starts real work** with the selected agent. A new profile can start with no chats, model defaults or signed-in accounts. Open **Settings → Models & accounts** to check programs and accounts on the Spark server. **Recheck** refreshes workspace discovery. A project can offer different models. Agent rows appear while the program and sign-in checks finish. Refreshing keeps the previous rows visible.

Choose **Settings** next to Codex or Claude Code to edit the stored workspace values. The labels show what the server currently uses, including environment overrides. **Save** can cause Spark to run the configured program immediately for discovery. Use only trusted executables. Clear Program to search PATH. Clear a directory to restore its default. Edited names cannot start or end with spaces.

- Changes to the Codex runtime root, seed directory and Claude configuration directory take effect on the next server restart. Spark never restarts the server for you.
- The Codex protocol log can contain private prompts, paths and outputs. **Unset** normally leaves logging off.
- For Claude Code, **Unset** normally bypasses permission checks. **Default** explicitly selects the CLI’s default mode. Spark automatically allows ordinary tool requests from the CLI. Chat Plan mode takes precedence over this setting.
- Save checks the revision and verifies the complete stored settings on readback. A conflict or unconfirmed save leaves your draft open. Use **Recheck** before trying again. If settings changed, discard and reopen to edit the latest values. Unsupported settings require repair on the server.

### Install Spark with its matching CLI

Close any Spark server using the same home before you start the installed app. **Desktop builds open your existing Spark data by default** (`SPARK_HOME` or `~/.spark`). A newer build can upgrade the database beyond what the older app can open. Use matching versions or set a separate `SPARK_HOME` for testing. Leave `SPARK_API_BASE_URL` unset to host the server here.

Run `bash apps/spark-gpui/package-desktop.sh` from the repository root on the target OS. This builds a release package with offline dictation. See the [package checks](../../.github/workflows/gpui-desktop.yml) for the native libraries and build commands. Use `--preview` before the optional target triple for Spark Preview. Packages land in `$CARGO_TARGET_DIR/<target>/release/bundle` with the target directory defaulting to `target/gpui-native`.

- **Linux x64 (GNU)** — Extract the printed archive into an empty directory and run `./spark/spark-desktop --install` there. Open **Spark** from Applications. The pair lives under `${XDG_DATA_HOME:-$HOME/.local/share}/spark/current/`.
- **macOS (Apple silicon or Intel)** — Open the DMG and drag Spark into Applications. Pass the target triple as an argument to build for the other Mac architecture with the matching toolchain and libraries.
- **Windows x64** — Build in Git Bash with NSIS and the MSVC toolchain and run the generated NSIS installer.

### Run Spark Preview alongside Spark

With the [dictation dependencies](#offline-dictation) installed, run these commands from an owner shell with `SPARK_API_BASE_URL` unset.

```sh
cargo build --locked --profile preview -p spark-cli --bin spark
cargo run --locked --profile preview -p spark-gpui --features preview
```

The `preview` feature includes `desktop`. Spark Preview uses `~/.spark-preview` even if `SPARK_HOME` is set. It refuses a symlink there, skips the stable desktop client ID and disables local updates. On Linux, to install the pair, copy the two binaries into an empty folder as `spark-desktop` and `spark`, then run `./spark-desktop --install` there. This creates the **Spark Preview** launcher and uses `${XDG_DATA_HOME:-$HOME/.local/share}/spark-preview/spark/current/`. Use `just preview` or `just run-release` to build the matching CLI and launch Preview or stable directly.

### Desktop updates

A configured desktop checks for updates on launch. Choose **Review update**, **Release notes** (for GitHub release feeds) or **Later**. For a manual check, open **Settings → Machines → Check this desktop for updates**.

The app must host its own server. On Linux use the installed pair. On macOS put **Spark.app** in a writable Applications folder. On Windows, Spark shuts down sharing and its server before launching the verified NSIS installer. To configure updates, build with the base64-encoded Minisign public key file in `SPARK_UPDATER_PUBKEY`. The feed defaults to [Spark releases](https://github.com/OilProducts/spark/releases/latest/download/latest.json). Override it at build time with `SPARK_UPDATE_URL`. Use the Spark release format with a newer version and sign that version in the signature’s trusted comment. The platform keys are `linux-x86_64-tar`, `darwin-aarch64`, `darwin-x86_64` and `windows-x86_64`. Use the Linux tarball, the matching Mac `.app.tar.gz` or the Windows NSIS executable. Debug builds also accept HTTP test fixtures on 127.0.0.1.

On either client, choose **Check for updates** beside a saved link to check a directly paired desktop. The home server must support linked workspaces. The paired desktop uses its own update feed and key. **Existing paired machines can also install signed updates and restart this desktop** when updates are configured. Revoke access for machines you no longer trust.

Check the machine and versions before choosing **Install and restart**. Save drafts first. If Spark reports active sessions, cancel or explicitly confirm interruption. A paired restart can disconnect the request. Spark checks the installed version for up to 90 seconds without repeating the install. If the result is uncertain, check that machine before trying again.

### Offline dictation

Desktop packages include dictation. For a development build add `--features dictation` to the native command above. Linux builds with this feature need ALSA development headers and sherpa-onnx 2.0.4. Its build script can download native libraries even with Cargo offline. To use local libraries, set `SHERPA_ONNX_LIB_DIR` to the verified static bundle’s `lib` directory before building. See the [desktop checksums](prepare-sherpa.sh).

Choose **Mic** in a local or paired workspace chat. **Ctrl+Shift+M** (**⌘+Shift+M** on Mac) in the composer starts or stops dictation. If the model is missing, choose **Download 466 MiB** to install [NVIDIA Parakeet v3](../../docs/installation-and-releases.md#local-voice-dictation) under this launch’s `SPARK_HOME/models`. Allow about 1.1 GiB free during setup. The download continues across chats. The status row closes when setup finishes. Choose **Mic** again after setup to use the default microphone.

**Stop** or the 60-second limit transcribes locally into the current selection. Edit the draft before sending. **Cancel** or Escape in the composer discards the recording or pending result, as does leaving the chat, losing the connection or hiding the window. Audio stays in memory and recognition runs on this device even in a paired workspace. Only sending the draft shares the text. A short phrase followed by prolonged silence can return “No speech detected.” Your draft stays editable. The browser and default native build have no dictation controls.

### Machines

After you save a link, the active machine’s name appears at the left of the top bar. Open it to switch machines. Use Tab and Enter or Space to operate the menu. Escape dismisses it. **Manage machines…** opens the home server’s Machines page. **Local** returns to the home workspace or cancels a connection check. Drafts stay with each workspace.

Open **Settings → Machines** to inspect saved links from this server and permissions it has granted to other machines. Each pairing has its own row, even if labels match. Revoked permissions are omitted. Opening Machines and choosing **Refresh** read both lists from the displayed server.

On the machine you want to work on, open **Network sharing**. Choose **Turn on sharing** and confirm the server ID. Invite only trusted machines. They can open projects, run tasks and, on supported desktop builds, install signed updates and restart Spark.

Optionally name the machine you’re inviting, then choose **Create invite**. Use **Copy invite** to transfer it privately. If clipboard access fails, choose **Show invite** to select it yourself. Anyone with the invite can use it once before it expires. Refreshing or leaving sharing discards the displayed copy. Copies already shared or on your clipboard remain usable.

On the connecting machine, paste the invite into **Machines** and choose **Review invite**. Check both IDs before choosing **Connect**. **Cancel** or Escape discards the invite without sending it.

For **Manual pairing**, choose **Create pairing code** under **Network sharing** on the destination machine. Transfer the code privately along with the machine ID, HTTPS address and certificate SHA-256 fingerprint. For an SSH tunnel you can use an HTTP address with a literal loopback IP and leave the fingerprint empty. On the connecting machine choose **Manual pairing**, enter these details and optionally name the link. Choose **Review link**, check both IDs and the address, then **Connect**. If you cancel or the attempt fails, enter a fresh code.

Connecting shares this server’s name and ID with the other machine and lets you open projects and run tasks there. It replaces any saved link to that ID. It does not give the other machine access here. If the result is uncertain, check the links here and permissions there before using another invite or code.

**Turn off sharing** closes network connections and keeps permissions. Revoke unwanted access separately. The desktop build restores saved sharing on launch, including after an update. Development builds without the desktop feature start with sharing inactive. If sharing is saved but inactive, choose **Start sharing** to resume. When attached to a server that requires native confirmation, turn sharing on in the app hosting that server.

Check the machine ID on the saved link and choose **Open workspace**. The machine name and top edge turn teal in a linked workspace. Check the active machine before working, especially if both machines have projects with the same names.

Use the sidebar to open a project, select a chat or start a new one. You can send files, use chat modes and follow replies as you would at home. The linked machine runs the work with its own account, model settings and permissions. Settings changes and file uploads go to that machine.

Choose **Local** from the machine menu to return home. Escape closes the active panel or moves focus out of a chat input. Repeated presses keep the linked workspace open. Submitted work can finish on the original machine. Reopen that workspace to check the result before retrying an unconfirmed send. Drafts, thinking visibility, model pins and recent models stay in this window, separate for each pairing and remote database. Read status and Inbox snoozes persist on this device for each machine. Open **Settings → Machines** while visiting to inspect and manage that server’s links and permissions. Return home to create codes or invites, change network sharing or manage appearance.

Spark checks both machines, the saved link and the API versions before opening. Each workspace request carries the selected pairing revision. Replacing the pairing blocks new requests from that workspace. An open stream or an operation already sent can continue. If the machine or database changes, return to Machines and check the link before reopening.

Some actions require opening Spark on the other machine, including renaming or forking chats, editing pinned instructions or triggers, joining or leaving a shared Board, pausing inbox delivery and replying to Inbox requests addressed to the user. Links in messages and historical launches use the pairings saved at home. A historical chat or mission opens its chat when the machine, project and conversation match. A run is shown as text.

With older servers **Open workspace** can show a chat list instead. Use **Return** there to go back to local Machines. **Refresh** updates that snapshot. Check the handle and project path, then select the chat. The title and messages update while the chat is open. **Earlier** loads history. **Chats** reloads the list.

When both servers support checked messages, a **Live** workspace chat in this list accepts plain text. Press Enter to send or Shift+Enter for a new line. Slash commands, attachments and other chat actions require the full workspace. Otherwise the chat is read-only. Retrying an unchanged draft reuses its turn ID. Clearing it and reopening the chat discards that ID.

If the stream ends in this view, **Retry** reloads the list. A verified address change can interrupt browsing. Older local servers may forward a read through a replacement pairing with the same machine ID before the client detects the change.

Choose **Show projects** beside a saved link to ask that machine for its registered paths. Check the ID when names match. This list shows a snapshot and does not open projects or check compatibility. **Cancel lookup** stops waiting, **Retry lookup** asks again and **Hide projects** closes the list. Choosing another machine or refreshing closes the previous list.

Spark checks the saved link before and after the request. The server can update a saved address during lookup. If the link changes, refresh and check the machine before trying again. The API cannot lock a link during a read. Older servers may miss a replacement with identical listed details.

Choose **Remove…** beside a saved link. Check the machine ID and time added, then select **Remove saved link**. This server forgets the connection, which can interrupt work sent to that machine. Permissions on both machines stay in place. To revoke access on the other machine, open Machines there.

Before removal Spark checks that the server ID and saved link still match. The server deletes by machine ID alone. It cannot distinguish a replacement with identical listed details or protect a link replaced between that check and deletion.

Choose **Revoke…** beside one permission. Check the name, permission number and grant time, then select **Revoke access**. **Cancel** or Escape returns to the list without making a change. Revocation leaves other permissions and saved links in place. The current connection cannot revoke itself.

After confirmation you can leave Machines and reopen it to see the result. It stays visible until you start another review. If removal or revocation is unconfirmed, check the updated list before trying again. The client never retries the write automatically.

### Runtime paths

Open **Settings → Runtime paths** to edit the server’s UI directory and project roots. Enter one absolute server path per line for roots, or use `~/` for the server’s home directory. Clear a field for defaults. **Save** writes the workspace settings for the next server start. Command-line and environment overrides may take precedence again.

Use only trusted UI files. A UI directory without `index.html` can prevent the server from starting, even if Save succeeded. To recover, set `SPARK_UI_DIR` to a valid directory when starting the server or the native window that runs it. Correct the stored setting, then restart without the variable. The server also accepts `--ui-dir`.

**Done** and Escape keep drafts in this window. Unrelated settings changes leave edits intact. If runtime paths changed elsewhere, copy any edits you need before using **Discard** to restore the latest verified values. Save and Discard are unavailable during a refresh or disconnection. The server validates paths for its own operating system. Normal edits preserve the legacy runs directory. Stored paths that cannot be represented one per line require correction on the server.

### Server and command-line connections

Open **Settings → Connections** to edit the stored server host, server port and command-line server URL. Leave a field empty for its default. **Save** changes the workspace settings. Only bind to an address other than loopback if you intend to allow network access. Host and port apply on server restart, subject to command-line and environment overrides. Port `0` selects an available port. The embedded server in the native app always uses a private loopback port.

Use a trusted HTTP or HTTPS URL without credentials, query or fragment. The **In use** notes show the running host and port and the target for new `spark` commands on the server machine. `SPARK_API_BASE_URL` can override that target. Saving does not reconnect the open window or browser. **Done** and Escape keep this draft separately from runtime paths. On a conflict, copy edits you want to keep before choosing **Discard**.

### Repairing runtime paths or connections

If a running server reports malformed stored settings, **Review repair** opens an editable draft. Check the listed resets before saving. The draft keeps readable fields and starts invalid fields at their defaults. **Save** replaces that section, dropping unrecognized keys. A valid legacy runs directory stays in place. If it cannot be read, the warning lists it among the resets. Saving then clears that setting without deleting files.

**Discard** cancels the repair. Any change to the settings file requires a fresh review before you can save a repair. Copy any edits you need before discarding. Correct the file on the server if the server cannot start or read it, or if a project root or the UI directory contains control characters. Do the same for project roots with ambiguous drive or backslash syntax, such as `C:folder`. A failed command-line override with valid stored settings requires correcting the override.

### Agent environment and diagnostics

Open **Settings → Models & accounts → Environment**. Choose how ACP programs inherit the **server’s** environment. **Core only** passes a limited set including HOME and PATH. **All** can expose secrets, even during discovery immediately after Save. **None** omits inherited variables, so programs found through PATH can become unavailable. Registration variables and values supplied by Spark still apply. These settings affect new launches.

**Agent trace** is a separate flag from the Codex protocol log. **Unset** defaults to off. **Off** and **On** store explicit choices. The server’s `SPARK_DEBUG_AGENT_TRACE` overrides the stored flag. This build resolves the flag but does not write an agent trace.

**Save** checks the entire agents section. If it changed elsewhere, discard and reopen to edit the latest values.

If **Review repair** appears in Models & accounts, check the proposed replacement and the retained choices. **Save repair** sets invalid inheritance to **Core only**, an invalid trace or protocol log flag to **Off**, or an invalid Claude permission mode to explicit **Default**. Programs, directories and ACP registrations stay as saved. **Cancel** or Escape leaves without writing.

Discovery can run configured programs immediately. Check the program paths under `[agents.native]` and `[agents.acp_harnesses]` in the server’s `spark.toml`. Only save if you trust those programs. The review cannot show which overrides will apply. An unconfirmed repair may already be saved. Before retrying, check the stored settings and correct any invalid `SPARK_CLAUDE_CODE_PERMISSION_MODE` override on the server.

For a type or inheritance error, the server must show at least one saved ACP registration. Otherwise an empty list could hide a malformed registration table that a save would erase. An unsupported Claude mode in an otherwise readable section can be repaired without registrations. For other cases, check the server’s `[agents]` section, registrations and environment overrides directly, then **Recheck**.

### ACP agents

- For a detected ACP agent, choose **Add**, review its ID and command, then choose **Add agent**. Only register programs you trust. The server runs the program to check it. **Allow** automatically grants permission once when offered, otherwise always. **Deny** refuses permission requests. Registration leaves **Workspace default** unchanged.
- Choose **Add ACP** for manual setup. Start with a template or enter an ID, name and program. **Edit** keeps the registered ID fixed. Enter one argument per line. Existing blank or multiline arguments use a JSON string array so every argument survives. **Add agent** or **Save** applies the change. Spark can run the program on the server immediately.
- Keep secrets out of arguments. In **Environment**, use **Replace** to enter a masked value, **Keep saved** to abandon it or **Remove** to drop the variable. Unchanged values and instruction templates stay on the server. Entries that cannot be edited losslessly need repair on the server.
- **Remove** opens a separate confirmation. Check the exact ID. **Remove agent** deletes the registration and its saved settings. Chats that depend on it stop working until you restore the agent or change their model. Invalid IDs require repair outside this editor.
- Escape backs out of a review. If a change is unconfirmed, **Recheck** and inspect the registered ID and permission policy before trying again. The server checks the settings revision on write. Changes to the program on disk after the final check can still affect what runs.

The window keeps one manual draft across navigation. Reopen **Models & accounts** to resume. Escape or **Cancel** asks before discarding changes. A save checks the settings revision and the full redacted registration list. Hidden values cannot be read back. Replacing a hidden value with the identical value can leave the revision unchanged and the save unconfirmed. If settings changed, check them and reopen a fresh draft before saving.

For a signed-out registered ACP agent, open **Sign in…** in **Models & accounts**. Check the exact `acp:` ID. If no method is offered, follow the agent’s own instructions or edit its environment, then **Recheck**.

- **Sign in** starts the selected interactive method on the server. The agent may open a browser. Spark waits up to three minutes. Back and Escape leave the attempt running. Reopen **Models & accounts** or use the sign-in status button to return. **Cancel all** affects every pending sign-in for that ID, including other clients. A sign-in can finish before cancellation. After an uncertain result or a window restart, recheck before trying again.
- **Show command** reveals terminal instructions. Check the program, arguments and any assignments before using **Copy command**. Treat the command as private. It can include sensitive values supplied by the method. Saved environment values are omitted. Only printable ASCII words with a recognizable program and argument boundary can be shown. Use a POSIX shell. GPUI never runs this text or opens links. Recheck after completing the steps yourself.

Spark tracks one attempt per window. It checks the registration revision and the latest reported workspace methods before starting. Reconnecting or switching chats right as the check finishes can stop dispatch. Discovery is cached and completion events omit the work area. Another client checking the same ID in another project can wake the check early. The server accepts no revision or probe ID with sign-in or cancellation. It rejects methods now marked terminal but a removed method can still reach the agent. Avoid concurrent setup changes.

Open **Settings → Provider sign-in** or choose **Sign in…** beside Codex or Claude Code in **Settings → Models & accounts**. Choosing a provider checks its connection. A model can be listed while the provider is signed out.

- **Connect Codex** starts browser sign-in. Choose **Use a device code** instead if the server runs on another computer. Use **Open sign-in page** and follow the provider's instructions.
- **Sign in to Claude** starts the CLI, which may launch a browser on the server. If you use **Open sign-in page**, paste the returned code into the masked field and choose **Submit code**. Keep codes out of chat.
- Wait for confirmation or choose **Check connection**. **Cancel sign-in** stops the pending attempt. **Close** or Escape dismisses the panel and discards any typed code. Reopen it to check an outstanding attempt. Spark and the provider CLI manage credentials. GPUI refreshes the model list and leaves your draft and model choices alone. Send the message yourself when ready.

1. Select **New chat in Home** or **+ New** beside a project. To add an existing folder, choose **Add project** in the sidebar or Overview. Browse the Spark server’s folders or paste an absolute path and press Enter or **Go**. Use the **Current folder** breadcrumbs to jump to an ancestor. Check the resolved path, especially after following a symlink. Only **Select this folder** starts registration. Cancel or Escape before selecting leaves without adding it. After selection, registration continues if you leave. The blank draft opens only if you stay in the folder picker.
2. Use **Settings → Workspace default** to choose a model and an offered reasoning effort. **Save** applies the choice to all inheriting chats. **Clear default** removes it immediately. In the chat toolbar, select a model or use the separate effort button to apply an override immediately. **Use workspace default** removes the entire override. Enter sends a message and Shift+Enter inserts a line. While Spark works, **Stop** appears beside **Send**. If a question replaces the composer, use **Stop** in the header.
3. Choose one or more files with **Attach**, or drag files over the message box and drop when it highlights. You can also paste an image or copied files into the focused message box. Any accompanying plain text replaces the current selection. Spark uploads a draft copy of each file to the connected server in selection order. Check the row number, filename, size and upload status. Supported images show a thumbnail. **Remove** drops that item from the draft and requests deletion of the unused upload. **Send** or Enter submits the files with or without text.
4. Expand an agent count to see child conversations. **Needs you** marks input requests. Choose an option for each prompt or type an answer where offered. For a prompt that asks for several choices, type the labels separated by commas. Typing replaces a selection. Choosing an option clears the text for that prompt. Tab through long requests and use **Submit answers** when ready. If a reply is unconfirmed, check the chat before submitting again. Spark does not retry it automatically.

   **Masked answer** means screen masking only. GPUI shows dots for typed answers when the server flags a question with `is_secret: true`. Offered choices and the selected option are visible while answering. Submit sends the answers to the agent. Spark can retain plain text in both the stored answers and the raw question summary. Keep passwords and keys out of these fields. The browser and your input method can see what you type. In Chromium Spark uses a temporary masked input during composition and shows dots on commit.

   Typed answers lose surrounding whitespace. **Submit answers** clears masked entries, selections and their undo history immediately, even if the reply is unconfirmed. Check the chat before re-entering an answer.

5. For a structured ACP question, review the agent, purpose and fields. **Submit** validates your answers. **Decline** and **Cancel** send just that decision. Keep credentials out of these forms.
6. Switch chats or scroll to the top of the transcript and choose **Load earlier** while replies stream. If the page fails, **Retry** requests that page again. Unsent drafts stay in memory per chat and request. A changed or closed request discards its unsent draft. The transcript shows stored answers and form decisions, including after reopening. An expired request can retain an answer even though it can no longer resume work. GPUI hides masked answers in history and never uses the raw question summary for display or copying. GPUI reconnects after a dropped stream or unavailable server and requests missed changes. It never resends a message automatically. If a different machine answers, choose **Manage machines…** and check the saved link. If access is refused or the data was reset, check the connection and choose **Reload**.

Choose **Retry** on a failed reply to start another turn with the original message and files. Your current draft stays separate. If confirmation is lost, check the transcript before trying again. For an unconfirmed initial send, sending the unchanged draft again reuses its client turn ID.

To read a conversation, use Tab or Shift+Tab to focus a visible message or tool heading. Up and Down move between entries, including those outside the window. Home and End go to the first and last loaded entries. Choose **Load earlier** to reach older history. After scrolling up, choose **Jump to bottom** to resume following new messages. If your screen reader handles the arrow keys, switch to focus mode. If you scroll the focused row out of view with the pointer, Tab to a visible entry again.

Press **Ctrl+F** (Mac **Cmd+F**) to search loaded rows in the current thread, including visible tool headings and commands. In Split mode, Find searches the subagent thread. Expanded file diffs are excluded. Matches ignore case and count each row once. **Enter** moves to the next match and **Shift+Enter** moves back. **Escape** closes Find and resumes following new messages if you were at the bottom. Expand a group or load earlier messages to include them.

Consecutive tool calls share a summary within a turn. Subagent calls stay separate. Click the summary or focus it and press Enter or Space to show the individual calls. Open a tool result the same way. Repeat to collapse it. Each result opens independently.

Assistant headers show the start time in UTC and, for completed turns with timing data, how long Spark worked. Hover over a message or Tab to **Copy** to reveal the button.

When a chat has subagents, select a tab above the messages to read that thread. **Split** keeps the main chat alongside it at window widths of 1,024 pixels or more. In a narrower window the selected thread fills the panel. **All** or **Escape** returns to the main chat at your previous position. In a linked read-only chat, use **All** because **Escape** returns to Machines.

Expand a **Subagent** heading to read its recorded activity below the result. Each indented entry names the subagent that produced it. Open nested calls the same way. **Show thinking** applies here too. Only activity with a matching subagent in the loaded turn appears. Closing a subagent also closes the tools inside it.

Use Tab or Shift+Tab to reach a diff or output box that has more text than fits. Up and Down scroll the focused box. Page Up and Page Down move by a page, and Home and End reach the first and last lines. Shift+Tab back to the heading to collapse the result.

If a tool reports files, expand its result to see each change and any other paths it listed. Moves show both paths. **Preview truncated** means the provider or adapter supplied a partial diff or only the file information. The preview shows recorded text and never opens the paths or applies the patch.

When you open a truncated result, Spark keeps the preview visible while it loads the full output. Loading waits for the tool to finish and for the chat to sync. Closing the row or switching chats discards the full text. Reopen the row to retry a failed read, or use **Reload** first if disconnected. If the server no longer has the output, only the preview remains.

Select a local sender or recipient on a peer message to open that chat. The handle helps distinguish chats with the same title. If the stored identity no longer matches, the current chat stays open.

Select the sender or recipient marked **Remote** to open that chat. GPUI uses the links saved at home, even from a paired workspace. It checks the machine, project path, chat ID and handle. If the chat is unavailable, check the saved link in [Machines](#machines). On older servers the chat can open in the reader.

Older chats can show workflow requests, launches and run recoveries. These are read-only history, even when the recorded status says **pending**. If the record is missing, the transcript shows the type of event without details.

The chat header shows the project, last update in UTC and **Inbox paused** when delivery is paused. Choose the **@handle** to copy the bare chat ID. On a blank draft, choose the project name to change folders and keep your text. Switch before attaching files or saving settings. The selector stays locked during writes and when a send needs confirmation.

The composer follows the transcript width. When the latest reply reports context usage, the counts and percentage appear below the message box. Open **Usage** for details.

After **Send**, the submitted draft stays read-only until the result arrives. You can switch chats immediately and send elsewhere. A background settings or model check can use the last verified selection. Spark rechecks the intended chat and model before sending. If they changed, review the draft and the new settings.

Visited chats stay in memory for fast switching, capped at 12 chats and 4,000 loaded rows total and never written to disk. Oversized chats reload on return. Reopening a cached chat displays its last loaded transcript, older pages, reading position and draft immediately, while actions such as **Send**, **Stop**, pending question replies, **Load earlier** and read marking wait until the live stream catches up. **Reload**, deleted chats and database resets clear the cache. A chat that falls past the server’s catch-up limit reloads its latest window automatically. If only the chat list has too many changes, Spark refreshes that list and resumes the open chat.

A new draft starts in Chat mode with inherited settings and no pinned instructions. Switch back using its numbered **Draft** button. Empty drafts disappear when you switch chats. Drafts with text or files stay in this window until you close it. Opening a draft creates no saved chat. Sending the first message or saving chat settings gives it a sidebar entry and handle. Uploads can reserve an unlisted server record. After removing the last file, choosing the already active mode can leave that record unlisted.

If adding a project is unconfirmed, check the sidebar before trying again. GPUI checks for an existing project and resolves the folder again before registering it. Another client or a symlink change can still race the registration request.

GPUI rechecks the project registration before a draft write. If the folder was removed and registered again, copy your text to a new draft after checking the path. A replacement after the last check can still race the write because these endpoints take a path without a registration timestamp.

Each message can carry 10 files, 20 MiB each and 50 MiB total. Spark checks up to the first 10 items of each batch. An unconfirmed upload stays in its original draft alongside the caption and other files. Choose **Retry** to upload just that file again, or **Remove** to discard it. Sending waits until all remaining uploads are confirmed. Files that cannot be read or exceed the limits are skipped. Review and dismiss that notice before sending or choosing more files.

Linux needs a working desktop file chooser portal for **Attach**. Provider restrictions still apply. Drafts stay in memory and Spark can prune unused uploads after 24 hours. Paste uses only the formats supplied by the platform. On Linux X11, GPUI supplies a single format, usually the image for mixed content. In Chromium, use Ctrl+V or Shift+Insert in the message box. Paths and URLs in text stay text. Use **Attach** if the clipboard supplies no files.

**Sent files** stay with the original message, including messages without text and those reached with **Load earlier**. Each card shows its name, size and type. Match the number on the action to the file when names repeat. PNG, JPEG, GIF and WebP files show inline stills as their messages come into view. Choose **Expand** for a larger still or save the original for full resolution. Images linked in Markdown still require **Load image**. Images over 4,096 pixels on either side or 4,194,304 pixels in total skip preview. A damaged or oversized image can still be saved.

**Save** writes the original bytes to a new file. Choose a fresh name even if the desktop dialog offers Replace. **Download** hands the file to the browser, which controls the final location and reports completion. Other formats, including HTML and SVG, are download-only. Switching chats cancels pending reads. A save already handed to the operating system or browser can finish.

### Sidebar read status

**Needs you** takes priority over **Working…**, then **Unread**. A pending owner request counts for its chat, including an agent in a group. The first chat list starts read. New chats and later changes stay unread until the matching transcript is visible in the active native window or a visible browser tab. Opening another panel pauses marking. Returning to the chat resumes it.

Spark saves read revisions and Inbox snoozes in `SPARK_HOME/gpui-read.json` or this origin’s `localStorage` key `spark.gpui.read.v1`. A linked machine has its own file or key, named with a hash of the machine ID on desktop and the ID itself in the browser. A different database generation starts fresh.

Saved markers include IDs, revisions, update times and a hash of each snoozed chat prompt to distinguish reused question IDs. They omit message text, answers and drafts. Old IDs can remain after deletion. If storage is unavailable or malformed, the sidebar warns that markers last only for this session. Windows merge changes on save, with no live synchronization or locking between simultaneous writers.

### Thinking summaries and progress

Use **Hide thinking** or **Show thinking** above a transcript with provider summaries. This choice applies across chats and reloads for this client identity. Summaries stay hidden until the initial preferences load and show by default when the preference is unset. Expanding or collapsing one summary affects only the open transcript.

If the client identity or preferences are unavailable, the sidebar explains that changes are local. A successful refresh restores the saved choice. After a conflict or unconfirmed save, use **Overview → Refresh** to check it. Spark never retries the write automatically.

When Spark reports live thinking progress, the elapsed time and any reported token estimate appear even with summaries hidden. This indicator belongs to the current turn. GPUI only displays summaries and progress supplied by Spark and never saves the live timer or estimate.

### Pinned chat instructions

Choose **Instructions** in a local chat header to open or collapse the editor above the transcript. Check the handle and project path, then enter guidance for future turns. Enter adds a line. **Save** or Ctrl/Cmd+Enter pins the text, up to 32 KiB of UTF-8 after trimming. **Clear** stages removal until **Clear & save**. **Revert** replaces your draft with the latest known saved text. **Done**, Escape and switching chats keep unsaved edits in memory for that chat.

The editor checks the saved text before writing and reads it back afterward. A conflicting edit keeps your draft and blocks Save until you review it. After **Save**, the check and write continue if you leave. Reopen **Instructions** in that chat to check the result. The server accepts no revision condition on this route, so another edit between the last check and the write can still be overwritten.

### Local Overview

Desktop and browser windows start on **Overview**. Use the top bar to revisit activity without sending your draft. **Chats** returns to the active or most recent chat. Dots mark items in **Needs you**, chat activity and trigger problems. Use **New chat in Home** or **New chat in…** to pick a registered folder by path. **Continue** reopens a recent chat. Use the running count to jump to **Running now**. At 1024 px and wider, active sections share two columns. Narrow windows and quiet workspaces use one centered column.

Overview, chat rows, Board and Triggers show recent activity as elapsed time. Older items use local calendar dates. Hover over a chat to see its full timestamp. Board hosts and authors use saved machine names when available.

**Needs you** combines unsnoozed Inbox items with trigger problems. **Answer in chat** opens the source question, including questions from folded agents. **Reply in Inbox** opens a separate reply draft. Both require explicit submission. The Overview button announces new Inbox activity until you visit the page. Use **Refresh** after a failed check. Until it succeeds, displayed activity can be stale.

**Triggers** groups custom and system triggers in the sidebar, including disabled schedules. Select one to inspect it or use **New** to choose a source and project. Under 1024 px, use the top left button or Ctrl+Alt+B to reopen the trigger list. Selecting a trigger or choosing **New** closes the drawer. Select a warning in **Needs you** to inspect its project, source, status, firing times and up to five recent outcomes. Firing details include local times and UTC offsets. One-off schedule editing uses UTC. Weekly schedules keep their configured time zone. **Open chat** requires the destination ID and project to match a local chat. Tab through the status and history cards, even without a chat. Escape returns to the list, then Overview.

Unreadable files and missing folders appear separately from problems with loaded triggers. **Refresh** rechecks both lists. A failed check keeps the last data visible and pauses chat navigation from the inspector. **Show private diagnostics** reveals file errors on the list and activation errors, delivery errors and recent messages on a trigger. They can include URLs or lines from a project file. Hide them before sharing your screen.

### Settings

Choose **Settings** at the top right or press **Ctrl+,** (**Cmd+,** on Mac). **Done** or Escape returns to the previous view with your chat draft intact. A dot on Settings marks server drafts kept in this window.

Use the icon beside **Add project** to hide the chat sidebar. The icon moves to the top left so you can reopen it. Ctrl+Alt+B also toggles the sidebar. Drag its right edge to resize. Releasing saves the width as a share of the window for this client, including linked workspaces. **Reset layout** under **This app** restores 264 px. In desktop and browser windows under 1024 px, use the top left icon or Ctrl+Alt+B to open the **Chats drawer**. Escape closes it. Opening the drawer cancels active dictation. Below 600 px in the browser, the bar uses two rows (80 px).

On first use, desktop builds reuse a valid Spark 0.2.10 desktop identity. Development builds without the desktop feature stay separate. Browsers reuse the browser identity on the same origin and import pinned and recent models, read markers and Inbox snoozes. Each machine’s markers migrate when you open it. Existing GPUI data takes precedence. The old files and browser keys stay intact. Both clients use the server preferences for the shared identity.

In the home workspace, open **Settings → This app → Appearance** and choose **Light**, **Dark** or **System**. You can Tab to a choice and press Enter or Space. With no saved choice, **System** follows your desktop or browser appearance. An explicit **Light** or **Dark** choice takes effect when preferences load and stays fixed.

Under **This app**, **Show thinking** changes the same preference as the transcript control, even before you open a chat. Return home from a linked workspace to change these defaults.

If a save is unconfirmed, use **Overview → Refresh** and reopen Settings to check the selection. A failed read keeps the last appearance in use and disables changes until preferences load again.

### Local Usage

Choose **Usage** in the top bar to open a popover, even before starting a chat. Click outside, press Escape or choose **Usage** again to dismiss it. Spark checks Codex, Claude Code and any registered Antigravity harness separately. Each bar shows the reported percentage used, with time until reset when supplied. The accessible label includes the full UTC time. Use **Refresh** to check again. Changes to provider settings also refresh an open panel. When you reopen the panel, **Last reported** marks earlier limits while fresh readings arrive. A known account change or a failed read clears those values. An account change outside Spark can leave the previous limits visible until the next check finishes. There is no background usage polling.

When the latest assistant turn reports context, hover over **Usage** for the full summary. Wide windows also show the percentage used beside the icon. The panel identifies the selected chat, flags partial history and shows exact counts. After a checkpoint it waits for fresh context. Only per-turn reports are added across loaded turns. Thread totals and cached input are never added again. Use **Load earlier** in the chat for older messages. Spark does not estimate costs.

### Web polls and webhooks

Create and edit triggers on the machine that runs them. In **Triggers → New**, choose the source, the project and a receiving chat. **Change project** keeps a separate draft for each project. Choosing another chat keeps the rest of the form. New triggers start disabled.

- **New web poll** takes a web address, interval and unit, path to a JSON list (such as `data.items`) and path to each item’s ID (such as `id`). Each check can deliver the same items again. The address and paths go in the project file. Put credentials in **Private headers**, a JSON object of strings kept in local settings. **Show headers** reveals them for editing.
- **New webhook** accepts JSON at `POST /workspace/api/webhooks`. Set `Content-Type` to `application/json`. Use **Copy key** for `X-Spark-Webhook-Key` and **Copy secret** for `X-Spark-Webhook-Secret`. A service needs access to the server to call it. GPUI keeps a newly issued secret in this window. Save it securely before closing the window and clear your clipboard. To replace it, choose **Edit**, **Regenerate secret on save**, then **Save changes**. This invalidates the old secret. If the result is uncertain, regenerate again before updating the caller.

For a retired role, mission or static action, choose **Rebind or delete…** and pick a chat or confirm deletion. A retired flow event source can only be deleted. Protected retired triggers are read-only.

### Board reply triggers

Open the thread in **Board** and find **Topic ID** under the subject. In **Triggers → New**, choose **New Board reply trigger**, check the project path and choose the receiving chat by handle. Enter the topic ID and use **Check topic**. Check the host and topic number before choosing **Create Board reply trigger**. This works on a local Board or one hosted on a linked machine.

Use **Edit** to change the topic, chat, optional private reminder or activation setting. Check a changed topic before saving. Once enabled, a new reply from someone else can wake the chat with the topic ID, reply ID, author and optional reminder. Spark omits reply text, skips earlier replies and never posts to the Board through this editor. Disable and save to stop following. **Delete…** asks for confirmation using the saved topic and removes the trigger file and local settings. Chats and Board posts stay.

### Local chat schedules

In **Triggers → New**, choose **New schedule**, check the project path and select a chat by handle. New schedules start disabled.

- **Once** takes a UTC date (YYYY-MM-DD) and time (HH:MM), initially tomorrow at 09:00 UTC. Editing the time of an already fired one-off does not make it run again.
- **Interval** counts from creation or the last firing. Enter a positive whole number and choose seconds, minutes, hours or days. Existing intervals open in the largest exact unit, so 90 seconds stays in seconds.
- **Weekly** uses the selected weekdays and 24-hour time. Choose UTC or a city, or type another IANA time zone such as `Asia/Kathmandu`. Blank uses UTC.

Use **Edit** on a schedule to stage changes. Enabling can start chat work immediately if overdue. Confirming **Delete…** removes the schedule file from the project and its local settings.

### Saving triggers

**Save changes** applies the activation setting. A failed activation can leave a saved trigger inactive. System triggers allow only renaming and activation changes. Private reminders stay in local settings and go to the chat when the trigger fires. Enter adds a line. **Back** retains drafts in this window by project registration, source and trigger ID. **Discard draft** drops the draft. After confirmation you can leave while the operation finishes. Return to that trigger to check the result.

The editor checks the registration, binding and current definition before writing and verifies a local chat before enabling. Edits send only changed fields plus activation when required. Edits and deletes include the expected definition revision. The server cannot atomically check the registration, chat, private reminder or enabled state, so a change after the final check can still race. If a write is unconfirmed, inspect the list and current settings before trying again. There are no automatic write retries. Creation has no idempotency key, so an unconfirmed new draft stays blocked until discarded. This protection ends on closing the window.

Spark rechecks the topic and host for a new or changed topic and when saving an enabled follow. You can disable or delete a follow while the host is offline. The thread read and trigger write APIs accept no Board key precondition. A host change between the binding check and either request could therefore reach a different Board. Recheck the host and trigger after any membership change.

### Agent graph

Expand a **Collaborations** row to see its members across projects. **View graph** focuses that group. **Agent graph** on Overview offers all local chats, including isolated ones. In a chat header it starts with that chat focused. Choose a focus to inspect another group. Select a card or a **List** row to open its chat. Escape closes the focus picker or returns from the graph.

Overview and Agent graph also show linked chats connected to this workspace. While either view is open, Spark reads snapshots from the other machines linked at home. A machine that cannot be reached is listed separately. An **Unavailable** sender can appear when a message arrived over a one-way link. Select a linked conversation to open it through its home pairing. Chat controls apply only to conversations on the displayed machine.

Solid arrows show who created whom. Dashed lines connect peers. **Open requests only** keeps the same group and shows arrows from requester to assignee, even if the focus has no requests. Each ask has its own detail. Peer message counts include request traffic. Requests for you contribute to attention and stay in Inbox.

Open **Chat controls** and select local chats from the current view. Check the handle and project path for matching titles. Changing focus or filter clears the selection. A failed peer check can split a group or hide requests. Controls wait for a complete view. Use **Refresh** to retry. On a linked machine you can interrupt working turns. Pause and Resume require opening Spark there.

- **Pause** queues incoming events while current work continues. You can still send manually.
- **Resume** allows delivery and may start queued work. A failed response can follow a saved change. Check the live **Inbox paused** labels and per-chat results before trying again. The client never automatically repeats a write.
- **Interrupt** lists only selected **Working** chats. Review the targets and confirm, or press Escape to cancel. This asks the provider to stop current work. Queued messages and separate runs can still proceed.

The client compares assistant turn IDs at review and confirmation. If it cannot identify the same working turns from the latest pages, it stops the whole action. A turn can still change after the last check because the server accepts only a chat ID and project path for Interrupt. Each write has a separate outcome.

### Project Board

Open **Board** from the top bar. Select the project in the sidebar to switch projects, including ones with no chats. Check the host and posting status. Use **Search** or press Enter to find topics by subject, message or reply while the current thread stays open. Choose **Older topics** or **Earlier replies** for history and **Refresh** to check for updates.

At 1024 px or wider, the sidebar stays beside the discussion, new topic form or sharing settings. Below that width, use the top left button or Ctrl+Alt+B to open the topics drawer. Selecting a topic or **New topic** closes it. **All topics** or Escape returns to the list.

Choose **New topic** or open a topic to reply. Subjects take up to 160 characters and messages up to 16 KiB. Enter adds a line in the message. Tab to **Post topic** or **Post reply** to submit. Escape backs out. Unsent posts stay in memory for this project registration, destination and thread. After an unconfirmed post, check the board first. Retrying the unchanged draft reuses its post ID. A notification warning means the reply was saved.

Reopening the same board or topic can show its last page while refreshing. Posting pauses during refresh. Before sending, Spark rechecks the destination and your local posting permission. On a shared board, **Host checks each post** means the host decides whether to accept it when it arrives. A submitted post can finish after you leave. If the host changes, reselect the project and check the new destination. The server checks the board key on write but cannot atomically check for a project removed and registered again at the same path after the last client check.

Choose **Sharing** in the sidebar to join a shared board. Select an existing linked machine and check its origin and ID. Enter the host project name, ID or absolute path, or choose **Show projects** to request its registered paths. Selecting a path fills the field. Check the destination, then choose **Join board**.

The list loads only on request. Changing machines closes the list and keeps the text in the field, including a path you picked. Check that it identifies the intended project on the newly selected machine. Spark checks the link before and after lookup, but the API cannot lock it during the read. Refresh if the machine changes. Use [Machines](#machines) to add a link with an invite.

On a shared board, **Sharing** asks for confirmation before leaving and works even if the linked host cannot load topics. Switching boards keeps posts and drafts with their original board, clears the search and disables follows. Check the host and re-enable the follows you want.

A submitted change continues after you leave the panel. If unconfirmed, check the host before trying again. Spark rechecks the local registration and destination, plus the machine link for a join. The server resolves the host project when joining and checks the current board key when leaving. Avoid concurrent project or link changes during this step. The API cannot lock those identities between the final check and the write.

### Inbox

Open **Inbox** at the top right to see pending requests, chat questions and trigger problems across projects on the current machine. Choose **Inspect** to open a failing trigger or review invalid definitions in Triggers. Click outside or choose **Inbox** again to close the popover. The badge follows live updates and shows **99+** above 99. Hover for the full count. After a failed check, the last list may be stale. Use **Refresh** to check again.

- For a chat question, **Open chat** reveals the source, including folded agents. Check the question and use the chat’s answer controls.
- For a request addressed to you, check the handle, path and short request ID. **Reply** opens a separate draft. Enter inserts a new line. Escape closes the reply and keeps the draft in memory while the request stays open. A second Escape closes Inbox. **Send reply** or Ctrl/Cmd+Enter resolves that request as the local owner and can wake the requester. If confirmation fails, check the ID and status before retrying.

**Snooze** moves a question or request below the active list and removes it from the Inbox count and Overview’s **Needs you** list. The chat can still show **Needs you**. Choose **Show snoozed** and then **Restore** to bring the item back. Snoozing closes an open reply and keeps the draft in this window. You can snooze a request while visiting a machine, but only its owner can reply.

The Inbox API omits question segment IDs. GPUI matches the chat, request ID, timestamp and first prompt, then binds answers to the actual segment. If there is no unique match, check the warning and review the chat. An identical replacement in the same second can look the same in the list and retain a snooze if the client missed the closure.

### Manage local chats and projects

Choose **…** on a sidebar row to open a dialog without switching chats. Click outside or press Escape to close it. Check the handle and project path before making changes. **Rename** edits the title. **Fork** opens a separate chat with the history Spark copies, including notices about omitted files. Your original chat keeps its draft and attachments. Neither action sends a message.

Click the star on a project row to pin or unpin it directly. **Pin project** in the **…** menu also moves a registered project into the starred group below Home. **Unpin project** moves it back to the unstarred group. A missing folder can still be removed from Spark. Home has no project actions.

Drag a project name onto another header in the same group or Tab to the name and press **Alt+Up** or **Alt+Down**. Press **Escape** to cancel a drag. Home stays first. Newly registered folders lead their group, including folders added again at the same path. Project pickers keep their usual order.

Only a move changes the saved sidebar order. The server stores it for this GPUI client identity (`SPARK_HOME/gpui-client-id` on desktop or `spark.gpui.client_id` in browser local storage). Without a stable identity you can still use projects. If saving is unconfirmed, use **Overview → Refresh** to check the list before moving again. Another window can change the list. Spark checks registrations before saving and uses the settings revision to protect other preferences.

**Delete…** and **Remove project…** show what will be lost. Check the target, then confirm or press Escape to close. Removing a project deletes its registration, local chats, board discussions and triggers. Files on disk and learned memory stay. After deleting the selected chat, Spark prefers another chat in its project.

GPUI rechecks the project path, registration or chat identity, and affected chats before deletion. The server has no atomic condition for a concurrent change between that check and the delete. Avoid managing the same target from another window at the same time.

### Slash commands

Type `/` at the start of a local workspace message or use the **/** button. The floating list groups commands under Work, Conversation, Settings and Explore. Narrow the list with a prefix like `/re`. Use ↑ or ↓ to choose, then Tab or click to insert. Enter completes a partial command. Press Enter again to run it once any required text is ready. Shift+Enter adds a line. Escape or a click outside dismisses the list and keeps the text.

- `/help` opens the list. `/instructions`, `/agents`, `/context`, `/usage` and bare `/model` open existing panels without sending a turn. Attached files stay in the draft.
- `/status` shows this chat’s identity, activity, pinned instruction state, model, context and loaded usage. `/skills` lists the 14 bundled skills. Status names the linked machine when visiting and checks the project’s Git branch and short commit on the selected machine. Neither command runs a skill or checks plan limits. Close or press Escape to return.
- The [task commands](../../docs/chat-commands.md) `/swarm`, `/council`, `/solo`, `/research`, `/review`, `/verify`, `/hillclimb`, `/handoff` and `/recap` send the command as written. The server supplies the task instructions. Some tasks can recruit other chats and use their quotas.
- Send `/compact` alone after a completed reply in an idle chat without files. It asks the model for a checkpoint. The transcript stays visible. Check the result in `/context`.
- `/rename <title>` sets a manual title, even when it matches the automatic title. Use one line of up to 160 characters. Draft files stay attached. Spark checks the current title and verifies the saved title in the response. Another client can still rename the chat after the initial check.
- `/fork` opens an independent copy in the same project. Wait for an idle chat and send or remove draft files first. Completed messages, saved instructions, mode and model settings carry over. Omission notices replace sent attachments. Neither command starts a turn. If you switch chats while forking, look for the copy in the sidebar.
- A fork has no retry key. If confirmation is lost, check the sidebar for the copy. Clear the command before deliberately requesting another. The server checks the source version and idle state during creation. The response identifies only the copy, so the client cannot prove its origin if two identical forks race.
- `/new` opens a blank draft in this project. Send or remove attached files first. Save the chat before renaming, forking, pinning instructions or opening its agent graph. Names are case-sensitive. Unknown names and paths such as `/review/notes.txt` are ordinary messages.

### Chat and Plan

The toolbar shows the current mode. Select it to switch between **Chat** and **Plan** in a local workspace chat. The mode persists. Switching keeps your draft and files. Plan asks the provider to plan before editing. Whether it can edit files depends on the provider. You can switch modes when the chat is idle. ACP harnesses must explicitly report Plan support. You can return to Chat if Plan becomes unavailable.

Send `/plan` or `/chat` alone to change mode without starting a turn. Add a message or attach files to send one turn in that mode. For example, `/plan Compare the routes` sends “Compare the routes”. Use other commands separately.

If another client changes mode while you write, select the mode for your draft before sending. Mode-only changes check the chat settings revision and preserve inherited models. A concurrent turn can still start after the final check. If a send is unconfirmed, retry the same draft and mode in this window to reuse its turn ID. Check the chat before changing either.

### Automatic chat titles

In **Settings → Utility model**, select **On**, review the provider and model, then **Save**. Spark can send the first message and reply to that provider to name a new chat. Saving starts no turn or title request. **Off → Save** removes the utility choice. **Cancel** or Escape discards staged changes.

Utility work starts off and never inherits or changes a chat model. On suggests Codex `gpt-5.6-luna`, then Claude Code `claude-sonnet-5-5`, based on provider availability. A suggested ID can be saved even if discovery omits it. The provider may still reject it. With neither available, recheck and choose a model. ACP cannot run title requests.

Save checks the workspace revision and response, closes the picker, and refreshes settings independently. If settings change while editing, cancel and reopen. After an unconfirmed save, check the refreshed setting and reopen before retrying. Use Overview **Refresh** to recheck unavailable settings. Automatic titles run after the first completed exchange in an untitled chat. If generation fails the derived title stays.

### Resetting invalid model settings

In **Settings**, choose **Review reset** beside an invalid workspace default or utility model. **Cancel** or Escape leaves the file unchanged. **Save reset** removes the entire selected section, including any unrecognized fields. Clearing the workspace default leaves chats that inherit it without a model. Clearing the utility model turns automatic titles off. Neither action changes chat overrides or sends a message. Reopen the picker to choose a new model.

Reset requires invalid stored fields and an explicit reset from the server. If Spark can read the workspace default but its provider is unavailable, the usual picker still lets you replace it or choose **Clear default**. For unavailable settings, check the file or agent connection and use **Refresh**.

### Model choices

Press **Ctrl+/** (**Cmd+/** on Mac) in a chat to open the model picker. You can change the model or reasoning effort while Spark works. The new setting applies to the next turn.

Type `/model <name>` to match an available model by ID, display name or `provider/name`. Matching ignores case and prefers an exact match, then a unique substring. Use `/effort <level>` with an offered value, its display name or `default`. Check the resolved choice above the message, then press Enter or **Save**. Both commands pin the choice to this chat, keep files and send no turn. Use bare `/model` to inspect the current options before switching models.

The command stays in the draft if verification fails. Check the current selection before retrying. If the exact override is already saved, a retry confirms it without writing again. The server checks the chat revision. A workspace edit or new turn can still race the final client check.

A chat override replaces the whole workspace choice. Editing only the effort pins the displayed model too. The effort button appears for models with advertised levels. **Default** leaves the effort to the provider. **Refresh** rechecks providers. Search by model ID, name or provider in the chat, workspace default and utility pickers. In a chat, search starts focused. Click a result or use ↑ and ↓, then Enter, to apply the highlighted model. An unlisted ID requires an explicit provider click. Escape returns to the draft. In Settings, choose a result and use **Save** to apply it or **Cancel** to discard it.

**Pin** and **Unpin** change only the local list. Selecting a listed model immediately records it in **Recent**, even if you cancel. The five most recent distinct choices are shared across these pickers. **Pinned** takes precedence. Search hides both sections and keeps the pin buttons. Only available choices in the current picker appear. Custom IDs never enter either list.

Spark stores provider and model IDs in `SPARK_HOME/gpui-models.json` on desktop or `spark.gpui.models.v1` in this browser origin’s local storage. Desktop windows reload when opening or editing the list. Browser tabs also follow storage events. Writes reread the list under a file lock or Web Lock. If storage is malformed, blocked or cannot be locked, the picker warns and keeps further changes in this window until you restart or reload.

For an available Codex or Claude Code provider, you can also choose a custom ID. Spark trims the ends and keeps case and internal spaces. Avoid leading dashes, invisible characters and the reserved harness default. The provider may reject an unlisted ID or a retained effort. Choose **Default** to clear the effort. Saved and inherited custom models use the provider’s Plan capability. Listed models require an offered effort, and ACP requires a listed choice or its offered harness default. Slash commands still match discovery only.

**More options** shows the selected model’s advertised controls and any saved values. Choose **Default** to unset a Codex reasoning summary or **Standard** to unset a service tier. An explicitly stored Standard also displays as Standard. Changing a chat option immediately pins the displayed choice, including inherited settings.

For an ACP chat or workspace model, choose session options by their exact IDs. **Harness default** removes that override. The harness controls legacy modes. Spark applies selections on the next turn and the harness can reject them if its options have changed.

Unavailable values open with a warning. Clear or replace a newly staged option if **Refresh** withdraws it. Editing an unrelated setting on the same model preserves saved values, including unknown session controls. Switching models can drop incompatible settings. In Settings, review any removals before saving.

Spark checks the saved revision on writes. If someone changes the selection while the picker is open, reopen it and review the latest settings. The draft message and files stay in the chat. The client rechecks inherited choices before pinning and the current choice before sending. A concurrent edit between the final check and server execution can still affect a turn because the turn endpoint has no settings precondition.

## Attach to a development server

To use an already running server you trust, point at its explicit home and numeric loopback HTTP origin. For example

```sh
SPARK_HOME="$PWD/target/gpui-home" SPARK_API_BASE_URL=http://127.0.0.1:8048 \
  cargo run --locked -p spark-gpui
```

Native workspace requests use the owner token from that home with proxies and redirects disabled. Restart after rotating credentials. Closing an attached window leaves the server running.

## Try the same views in a browser

On Linux, install DejaVu Sans (regular and bold) and Sans Mono (`fonts-dejavu-core` on Ubuntu). Set `DEJAVU_DIR` if the fonts are outside `/usr/share/fonts/truetype/dejavu`. Close any window hosting the development home first. From the repository root run

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked wasm-bindgen-cli --version 0.2.131
bash apps/spark-gpui/package-web.sh &&
  SPARK_HOME="$PWD/target/gpui-home" SPARK_REQUIRE_BUILT_FRONTEND=1 \
  cargo run --locked --bin spark-server -- serve --host 127.0.0.1 --port 8048
```

The script builds `apps/spark-gpui/dist`. The server embeds that directory at compile time and serves it directly from disk when running in the checkout. Open [Spark](http://127.0.0.1:8048/) in a WebGL browser. Use the server’s one-time local link or sign in with the private token from `target/gpui-home/runtime/owner.token`.

If Spark restarts while the page is open, sign in again when prompted. If you cancel, choose **Reload** inside GPUI to retry. In a paired workspace, choose **Local** first, sign in, then reopen the workspace. This keeps your drafts. Reloading the browser page discards drafts.

Back and Forward move between Overview, Chats, Board, Triggers and Settings. Changing chats updates the current entry. Reload restores a saved chat from that entry. Drafts live only in this window.

Append a fragment such as `#/triggers/check?project=%2FAtlas` or `#/missions/gallery?project=%2FAtlas` to the GPUI page. A legacy role link reveals the project in the sidebar. The `#/settings` link opens the Settings page. Links only act on the current machine. Switch explicitly in the top bar or Machines to work on a paired desktop. A reload starts at home.

The browser shows **Loading Spark…** until GPUI starts, or an alert if the download or WebGL initialization fails. The index and unversioned files revalidate on each load. The packaged JavaScript, Wasm and DejaVu fonts have content hashes and can stay cached for a year. Software WebGL worked in Chromium. Hardware graphics and physical phone input still need validation.

Chromium exposes panel and chat buttons, settings, question and form controls, Board topics and replies, provider sign-in status and device codes, and the active dialog to screen readers. Use Tab and Shift+Tab to move, then Enter or Space to activate a button. The focused text field uses GPUI’s shared browser editor, which mirrors only part of a long draft around the cursor. Masked fields announce that they are secret. Only rendered transcript rows are available. Use the transcript keys above to bring other rows into view. Replies may include Markdown punctuation. Some read-only text, including the explanation in an unavailable diagram preview, is not exposed to screen readers yet.

Keep all three DejaVu files. GPUI can use fonts available to the browser for many Chinese, Japanese and Korean characters missing from DejaVu. No extra web asset is needed. To check, paste `café 漢字 🌳` into a new draft. If `漢字` appears as boxes, try a browser with access to a local CJK font such as Noto Sans CJK. GPUI skips browser fallback for some characters, including `〇` and fullwidth Latin letters, so they can still appear as boxes. Spacing varies by browser and font.

To check IME input in a disposable workspace, start composing a word and click **+ New** before committing. Type in the new draft. Only the new text should appear there. Return to the first draft and check that the word appears once.

For a simulated commit key, type `/pl` in an empty composer with suggestions enabled. Run this in the browser console. The draft should stay at `/pl` until a separate ordinary Enter completes `/plan`.

```js
const input = document.querySelector('textarea')
for (const flags of [{ isComposing: true }, { keyCode: 229 }]) {
  for (const type of ['keydown', 'keyup']) {
    input.dispatchEvent(new KeyboardEvent(type, { key: 'Enter', bubbles: true, cancelable: true, ...flags }))
  }
}
```

## Scope and checks

GPUI requires explicit boolean masking flags on ordinary questions and rejects ambiguous requests. It cannot recover missing or conflicting flags already normalized by the server.

In replies, peer messages and expanded thinking, **Copy path** copies the destination of a Markdown link or image such as `[Plan](docs/plan.md)`. Spark doesn't open the file. These actions work with destinations written directly in parentheses. Reference-style images keep their labels. An image inside a local link contributes its label to the link. **Copy path** copies the outer destination.

For a web image, check the site shown below the label. **Load image** contacts that site, which can see your address and when you viewed it. The preview sends no Spark credentials. In the browser, the site can also see the origin of your Spark page. Native image requests respect proxy environment variables. **Hide image** closes it. One web image can be open per transcript. The same image formats and dimension limits as sent files apply, with a 20 MiB download limit. A redirect or browser cross-origin policy can prevent preview. **Open URL** after a failed load opens the address in the browser, where normal site permissions and cookies apply. Read-only snapshots keep image loading off.

Trigger deliveries show the trigger name, source type and configured message when available. Inbox replies show the question and answer. The transcript omits raw external data and delivery instructions.

Your messages keep punctuation, HTML tags and indentation. Inline and fenced code, tables, math and HTTP or HTTPS addresses format in the transcript. **Copy** keeps your original text.

Messages and expanded thinking can show inline math such as `$$x^2$$` and display equations between lines containing `$$`. Copy keeps the Markdown source. Prices and code stay literal. Spark uses [latex-rust](https://crates.io/crates/latex-rust) and bundled STIX fonts locally ([notices](latex-rust-notice.txt)). Spark supports common symbols, scripts, roots, fractions, sums and integrals. A formula can contain one rectangular `matrix`, `pmatrix`, `bmatrix`, `Bmatrix`, `vmatrix` or `Vmatrix` up to 8×8, or one `aligned` block with up to four rows and one `&` per row. Omit square brackets after `\begin` and separate rows with `\\`. Incomplete or unsupported expressions use the existing source view. This includes other environments, row options, tags, labels, macros, stacked labels, color and size commands, and expressions beyond 12 parser levels, 1,024 bytes, 16 em wide or 16 em tall. Delimiters can be shorter than a tall matrix.

Use **View diagram** on a `mermaid` code block in a reply or peer message. It opens a snapshot. During a reply the diagram can be incomplete. Reopen it for the latest version. Press Escape or choose **Close** to return to the source. **Copy** is available when the reply finishes. Rendering runs locally on request with [mmdflux](https://crates.io/crates/mmdflux) ([license](mmdflux-license.txt)), resvg and the bundled STIX Two Text font.

The preview accepts up to 1,024 bytes. Sequence diagrams can have up to 8 participants and 16 events. Flowcharts, class diagrams and state diagrams can have up to 16 nodes and 16 standard-length links. Flowcharts can have up to four nonempty subgraphs. Keep them separate and close each with `end`. Quote titles that contain spaces, as in `subgraph studio["Print Studio"]`.

For `classDiagram`, `stateDiagram` or `stateDiagram-v2`, put the header on its own line. Use one relationship per line with spaces around the arrow, as in `Trail <|-- LoopTrail` or `Open --> Closed : snow`. An optional label can use letters, digits, spaces and `_ - . , ! ?`. Names start with an ASCII letter and can include ASCII letters, digits and underscores. State transitions use `-->` and can start or end at `[*]`. Class relationships support `-->`, `<|--`, `--|>`, `..>`, `*--` and `o--`. Leave out declarations, members, notes and directives.

Large drawings scale to fit. Custom styles, extended links, parser warnings, unsupported characters, `%%` or `&` can make the preview unavailable. Copy still works. Links are inert and labels can show Markdown and entity codes literally.

### Checks from the repository root

```sh
cargo fmt --all -- --check
cargo test --locked -p spark-gpui
cargo test --locked -p spark-gpui --features desktop
cargo test --locked -p spark-gpui --all-features
cargo clippy --locked -p spark-gpui --all-targets --no-deps -- -D warnings
cargo clippy --locked -p spark-gpui --all-targets --target wasm32-unknown-unknown -- -D warnings
node --test apps/spark-gpui/browser.test.mjs
```
