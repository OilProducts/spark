# Spark Desktop Smoke

This smoke validates the Tauri desktop surface.

## Deterministic Headless Checks

Run these from the repository root:

```sh
npm --prefix frontend run build
cargo test -p spark-desktop desktop_server_serves_web_ui_from_in_process_loopback_url
cargo build -p spark-desktop --bin spark-desktop --all-features
```

The desktop server test starts the same in-process Spark HTTP server used by
the Tauri entrypoint, confirms the chosen URL is `http://127.0.0.1:<port>/`,
and verifies that the React web UI loads from that URL.

## Codex App-Server Conversation Smoke

For a deterministic Codex-backed conversation without live credentials, first
build the repo fake app-server binary, then run the ignored desktop smoke:

```sh
cargo build -p spark-agent-adapter --bin spark-agent-fake-codex-app-server
SPARK_CODEX_APP_SERVER_BIN="$PWD/target/debug/spark-agent-fake-codex-app-server" \
  cargo test -p spark-desktop desktop_server_codex_smoke_persists_codex_app_server_backend_marker -- --ignored
```

That test starts the desktop in-process server, posts a conversation turn through
`/workspace/api/conversations/<id>/turns` with `provider: "codex"`, and confirms
the persisted conversation events include `source.backend: "codex_app_server"`.

## GUI Launch Smoke

On a machine with a desktop session and WebKit/Tauri runtime dependencies:

```sh
npm --prefix frontend run build
cargo run -p spark-desktop --bin spark-desktop --all-features
```

Confirm the Spark window opens, the Projects UI renders, and Settings exposes
the desktop server section. The server URL displayed there should match the
in-process loopback URL. Enabling remote access must show the warning and, after
confirmation, persist `remote_access_enabled: true` in the app config while
indicating that restart is required for the bind-host change.

## Linux tarball installation and update

Use a disposable Linux account with two signed `.tar.gz` releases on the same
update feed (advertising `linux-x86_64-tar` and no legacy `linux-x86_64` /
`linux-x86_64-appimage` keys). Start with the older archive unpacked in a
temporary directory.

1. Run `./spark/install.sh`. Confirm it installs under
   `${XDG_DATA_HOME:-$HOME/.local/share}/spark/versions/<old>/`, switches
   `current`, writes `spark-desktop.desktop` and the `256x256` icon, and links
   `~/.local/bin/spark` when free. Remove the extracted download directory and
   launch **Spark** from the applications menu. Check the installed version
   under **Settings → System → Desktop updates** and run
   `~/.local/bin/spark --version`.
2. Choose **Restart to update**. Wait for the workspace to reopen on its own.
   Confirm both desktop and `~/.local/bin/spark --version` advanced, the
   running process's `/proc/<pid>/exe` points into
   `${XDG_DATA_HOME:-$HOME/.local/share}/spark/versions/<new>/spark-desktop`,
   `cwd` is not inside an install/mount directory, and no AppImage environment
   variables (`APPIMAGE`, `LD_LIBRARY_PATH`, `PYTHONHOME`) are set.
3. In a fresh account, launch `./spark/spark-desktop` directly without running
   `./spark/install.sh`. Confirm the workspace opens cleanly and no launcher,
   `~/.local/share/spark` install, or `~/.local/bin/spark` link was created.

## Markdown external links

In an assistant reply, activate HTTP and HTTPS links with lowercase, uppercase,
and mixed-case schemes by mouse and keyboard. Confirm they open the system browser and the Spark window stays on
the conversation. Local references (including a line suffix) must offer Copy
path without navigating; `file:`, `javascript:`, and `data:` links must be
noninteractive. The desktop capability grants only `opener:allow-open-url` for
HTTP/HTTPS, with automatic opener link interception disabled.
