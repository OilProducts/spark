# Installation and Releases

Spark ships as native desktop installers (**Spark Desktop**) and standalone headless server/CLI archives (**`spark-server` + `spark`**). Every release is built from a versioned Git tag (`vX.Y.Z`) matching `[workspace.package].version` in the root `Cargo.toml`.

## Installing Spark Desktop

Download the installer for your platform from the GitHub Releases page:

| Platform | Architecture | Installer |
| --- | --- | --- |
| macOS | Apple Silicon (`aarch64-apple-darwin`) | `Spark_<version>_aarch64.dmg` |
| macOS | Intel (`x86_64-apple-darwin`) | `Spark_<version>_x64.dmg` |
| Linux | x64 (`x86_64-unknown-linux-gnu`) | `Spark_<version>_linux_x86_64.tar.gz` |
| Windows | x64 (`x86_64-pc-windows-msvc`) | `Spark_<version>_x64-setup.exe` |

### Platform notes

- **macOS (Gatekeeper / unnotarized builds):**
  - Open the `.dmg` and drag **Spark.app** into `/Applications`.
  - When a release is built without Apple Developer signing and notarization secrets, CI ad-hoc seals the bundle (`signingIdentity: "-"`) so Apple Silicon Gatekeeper does not report it as damaged, but macOS will still warn that the developer cannot be verified on first launch.
  - To open an unnotarized build: try opening **Spark.app**, dismiss the prompt, open **System Settings → Privacy & Security**, and click **Open Anyway**. Alternatively, remove the quarantine attribute after verifying the download checksum: `xattr -dr com.apple.quarantine /Applications/Spark.app`.
- **Linux (per-user `.tar.gz` archive):**
  - Spark Desktop uses your system's WebKitGTK 4.1, GTK 3, and ALSA libraries directly (no AppImage or FUSE runtime). Make sure they are installed before installing or updating Spark:
    - Ubuntu 24.04+ / Debian 13+: `sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-0 libasound2t64`
    - Ubuntu 22.04 / Debian 12: `sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-0 libasound2`
    - Fedora: `sudo dnf install webkit2gtk4.1 alsa-lib`
    - Arch: `sudo pacman -S webkit2gtk-4.1 alsa-lib`
  - Unpack the downloaded archive and run the per-user installer:
    ```bash
    # Optional: verify checksum
    sha256sum -c Spark_*_linux_x86_64.tar.gz.sha256

    tar -xzf Spark_*_linux_x86_64.tar.gz
    ./spark/install.sh
    ```
  - `./spark/install.sh` checks shared-library prerequisites before modifying anything, stages the matching `spark-desktop` and `spark` pair under `${XDG_DATA_HOME:-$HOME/.local/share}/spark/versions/<version>/`, switches `${XDG_DATA_HOME:-$HOME/.local/share}/spark/current` atomically, and installs the **Spark** launcher and icon into your applications menu. Once installed, you can delete the downloaded tarball and extracted `spark/` folder.
  - To run directly without installing a launcher or CLI link, launch `./spark/spark-desktop` from the extracted folder. Uninstalled copies check for updates but require an installed copy (or manual replacement) to apply them.
  - Running `just run-release` from source leaves the applications menu unchanged.
  - Linux archives are built on Ubuntu 22.04 for broad glibc compatibility.
  - **Migrating from a legacy Linux AppImage (0.2.9 and earlier):** Legacy AppImages continue to run and are never served `.tar.gz` bundles by the update feed. To switch to the per-user archive, install the runtime libraries above and run `./spark/install.sh` once from the extracted archive. The installer keeps `~/.spark` data, unrelated `~/.local/bin/spark` binaries, and custom `.desktop` files intact, updates only the Spark-managed launcher and managed `~/.local/bin/spark` symlink, and leaves `~/Applications/Spark.AppImage` untouched so you can remove it after confirming the new install works.
- **Windows (SmartScreen):**
  - Run `Spark_<version>_x64-setup.exe`.
  - Until Windows Authenticode signing secrets are provisioned, Microsoft Defender SmartScreen may display an "Unknown publisher" prompt; choose **More info → Run anyway** after verifying the release source.

### Local voice dictation

In a Spark Desktop chat, select the microphone. Choose **Download** to install NVIDIA Parakeet once on this device (466 MiB download, about 640 MiB installed). Allow about 1.1 GiB free during setup. Downloading does not start the microphone.

Select the microphone again to record and once more to stop, or press **Ctrl+Shift+M** (**⌘⇧M** on Mac) in the composer. Each recording stops after 60 seconds. **Escape** cancels. Check the text in the draft, especially file paths and commands, before pressing Send.

Spark transcribes offline on the device with the microphone, even in a linked chat. Audio stays in memory and is discarded after transcription or cancellation. Changing chats or leaving the view discards pending dictation. The browser interface has no Spark microphone button.

The model is [NVIDIA Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Spark uses the [sherpa-onnx INT8 conversion](https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models) in `$SPARK_HOME/models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8`.

### Bundled `spark` CLI and terminal `PATH`

Spark Desktop bundles the matching `spark` CLI beside `spark-desktop`:

- **macOS:** `/Applications/Spark.app/Contents/MacOS/spark`
- **Linux:** `${XDG_DATA_HOME:-$HOME/.local/share}/spark/current/spark` (beside `spark-desktop` in each version directory)
- **Windows:** `<install_dir>\spark.exe`

Agents launched by Spark Desktop automatically find this bundled `spark` binary on `PATH` and receive `SPARK_API_BASE_URL` and `SPARK_HOME`. Installing Spark Desktop does **not** modify your personal login shell `PATH`.

On Linux, `./spark/install.sh` adds `~/.local/bin/spark` pointing to `${XDG_DATA_HOME:-$HOME/.local/share}/spark/current/spark` if that name is free (or updates a Spark-managed symlink from an earlier AppImage install). Atomic `current` switches during updates keep desktop and CLI versions aligned, while unrelated commands and links in `~/.local/bin/spark` are left alone. Include `~/.local/bin` in your shell `PATH` to use it. For a separate CLI installation, unpack the standalone headless archive below.

### Runtime prerequisites

Spark Desktop and `spark-server` embed the React UI and bundled skills and guides, so you do **not** need Rust, Node.js, or a source checkout to run Spark. Install at least one agent CLI on `PATH` or configure it in **Settings → Models & accounts → Agent harnesses**. Spark supports Codex, Claude Code 2.1.281+ and ACP-compatible agents.

On macOS and Linux, Spark Desktop hydrates its process `PATH` at startup from your interactive login shell (`-ilc`, bounded by a 2-second deadline) merged with standard user/Homebrew directories (`/opt/homebrew/bin`, `/opt/homebrew/sbin`, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`), so tools configured in `~/.zprofile`, `~/.zshrc`, or `~/.bashrc` work when launched from Finder, Spotlight, Dock, or a desktop launcher.

## Spark Preview

Keep Spark Desktop open while you try a change. Run `just preview` at the root of a checkout to build and open that branch, or download a build on another computer.

1. In [GitHub Actions → Spark Preview](https://github.com/OilProducts/spark/actions/workflows/preview.yml), open the successful `dev` run for the commit you want.
2. Download the artifact for your platform and unzip it. Choose `aarch64` for Apple Silicon or `x86_64` for Intel Macs, Linux or Windows.
3. On macOS, drag **Spark Preview.app** from the DMG into Applications. On Windows, run the Preview installer. On Linux, unpack `Spark-Preview_*_linux_x86_64.tar.gz` and run `./spark-preview/spark-preview` directly. Preview skips the Linux launcher installation.

Look for the purple icon and **Preview** label. Each build includes its matching CLI for agents. Preview starts fresh and reuses `~/.spark-preview` across launches, even if the shell has `SPARK_HOME` set. Choose a model and sign in as needed. Close Preview before switching builds. A newer build can upgrade the Preview database.

Both apps can edit the same project files. Use a separate folder or Git worktree for experiments that should leave your checkout untouched.

Pushes to `dev` produce artifacts for 14 days. Preview builds skip release signing, notarization and automatic updates. Replace Preview manually to try a newer build. The regular Spark update feed is unchanged.

## Installing standalone headless binaries (`spark-server` + `spark`)

Headless archives are published for Linux x64 (`x86_64-unknown-linux-gnu`) and macOS Apple Silicon (`aarch64-apple-darwin`):

```bash
# Verify checksum (use `shasum -a 256 -c` on macOS)
sha256sum -c spark-headless-vX.Y.Z-<triple>.tar.gz.sha256

# Unpack into a prefix such as ~/.local
tar -xzf spark-headless-vX.Y.Z-<triple>.tar.gz -C ~/.local

# Confirm versions and start the server
spark --version
spark-server --version
spark-server init
spark-server serve --host 127.0.0.1 --port 8000
```

Each headless archive embeds the production frontend and bundled assets directly in `bin/spark-server` and includes the matching `bin/spark` CLI. Headless installations do not include a self-updater; upgrade by downloading and unpacking the newer archive.

## Desktop updates and stored data

- Spark Desktop uses Tauri 2's updater to check `latest.json` and verify signed updates. The machine being updated uses its own release feed and signing key configuration.
- When an update is available, the local Desktop app shows a banner with **Restart to update**, **Release notes**, and **Remind me later**. You can also check and install manually under **Settings → System → Desktop updates**.
- On Windows, Spark downloads and verifies the update in the background before showing the banner. Choosing **Restart to update** runs the installer silently and reopens Spark. Other platforms download when you choose to restart.
- Spark checks for active sessions before installing and asks for confirmation if restarting would interrupt work.

### Update a linked workstation

1. On the laptop, select the workstation's tab in Spark Desktop or the local browser UI. Open **Settings → System → Desktop updates** and choose **Check for updates**.
2. Select **Restart to update** and confirm the workstation name and version. If the workstation has active sessions, wait for them to finish or explicitly choose **Interrupt and restart**.
3. Stay in **Settings** on the workstation tab until Spark reconnects and verifies the installed version. Leaving Settings clears the progress message. A dropped connection can mean the installer has already started. Spark never repeats the installation automatically. If verification times out, check the workstation's version before trying again.

Both machines need a version supporting linked updates. For 0.2.7 and earlier, upgrade locally once. The controls appear only for a directly connected, compatible Desktop target with signed updates configured. Preview and headless servers cannot install updates this way.

Pair only machines you trust. An existing machine-bound pairing grants this access too. Only the local owner can initiate an update through the link. Agents and other linked machines cannot relay the command. To withdraw access, revoke the pairing under **Settings → System → Machines** on the workstation.

### Database upgrades and recovery

Desktop and `spark-server` upgrade `$SPARK_HOME/state.sqlite3` automatically at startup. Schema 15 is the oldest supported version. You can skip releases. Spark makes one private SQLite backup for the whole upgrade, applies each step in order and checks integrity before committing. Fresh databases and ordinary restarts need no backup.

Schema 16 keeps your conversations, runs, projects, and paired remotes. It archives old delegation records in `archived_delegations_in` and `archived_delegations_out`. Finish outstanding delegations before upgrading. Spark no longer submits or tracks them. Upgrade peers to compatible versions to use the new remote commands.

Schema 17 retires standing roles, missions, and playbooks in favor of normal conversations, custom instructions, and portable skills. Former roles and missions keep their conversation IDs and histories. Their inboxes start paused. An upgrade notice in each chat shows the old objective or memory location. Review the model and pin any instructions you want to keep before resuming delivery. Other chats retain their previous inbox settings. Old standing-role and mission records (including objectives, playbook snapshots, closure reasons, and control history) are archived in `archived_standing_roles` and `archived_missions`. Triggers that previously targeted missions or standing roles need to be rebound to a local conversation. Previous memory folders (`$SPARK_HOME/projects/<project-id>/memory/`) and all user and work files remain untouched on disk, and legacy project or user `roles/assistant.md` customizations continue to be read alongside `guides/assistant.md`.

Schema 18 adds the project board. Topics and replies live in the local state database and are removed with their project. Existing chat history and open requests are unchanged.

Schema 19 adds shared board settings and optional post IDs for safe retries. Existing projects keep their local boards and follows. Upgrade both machines to share a board. Joining or leaving preserves the original discussions and disables previous board follows so they cannot fire on an unrelated topic with the same number.

Schema 20 lets Spark save alternate addresses for paired machines. Existing links keep their settings and credentials. If Spark can’t find a machine after its address changes, pair it again with a fresh invite.

Schema 21 records when you last sent a message directly in each chat. Spark uses existing messages to recover this time during the upgrade. Chats without a direct message use their creation time for sidebar ordering.

### Moving from a build with workflows

Finish or cancel outstanding runs on the old build before upgrading. This build has no workflow engine, editor or run controls. It leaves existing records, files and project or user definitions in place. Historical notices remain in chat. Spark no longer resumes old runs or delivers pending run reports. A legacy `runtime.runs_dir` entry can remain in your settings.

Triggers that used to start flows are inactive. Choose a chat in the same project before enabling a supported trigger again. Triggers based on a flow event have no event source and must be replaced. Upgrade linked installations together to use the new protocol.

### Backups

Backups live in `state-backups/state-v<schema>-<uuid>.sqlite3` beside the database. Keep them private. They contain conversation history and credentials, including pairing tokens. Allow space for a full copy. Spark keeps each backup until you remove it. Settings, attachments, run files and other data outside SQLite need separate backups.

- **If a backup fails**, check free space and permissions, then restart Spark. Migration starts only after the backup succeeds.
- **If a migration fails**, Spark rolls back the changes. Keep the database and the backup named in the error. Fix the reported problem and restart, or reopen the original database with the previous build.
- **If Spark rejects the schema**, use a build that supports it. Spark refuses newer databases and development schemas below 15. Never reset the database to complete an upgrade.
- **To restore a pre-upgrade snapshot**, stop every Spark process using the home. Move the current `state.sqlite3` and any `-wal`, `-shm` or `-journal` sidecars together to a safe, private location. Copy the chosen backup into place as `state.sqlite3` with owner-only permissions. Start a compatible build. The restored database contains only work saved by the time of the snapshot. Keep the newer files until you have verified the result.

---

## Operator guide: release pipeline and signing setup

Releases are driven by [`.github/workflows/release.yml`](../.github/workflows/release.yml) on pushes of tags matching `v*`.

### 1. Public vs. private release feed visibility

Tauri's desktop updater fetches `latest.json` and platform update bundles **unauthenticated** over HTTPS. **Never embed a GitHub token or signing secret in the application binary or config.**

- **Public repository (`OilProducts/spark` is public):** Releases and `latest.json` live directly on `OilProducts/spark`, and the workflow works out of the box with the default `GITHUB_TOKEN` and `https://github.com/${{ github.repository }}/releases/latest/download/latest.json`.
- **Private repository (`OilProducts/spark` stays private):** End-user installs receive HTTP 404 when fetching `latest.json` from a private repo. Create a dedicated **public** releases-only repository (for example, `OilProducts/spark-releases`), **initialize it with at least one commit on its default branch** (GitHub cannot create tags/releases on an empty repository), provision a CI-only fine-grained PAT (`RELEASES_REPO_TOKEN` with `Contents: Read and write` scoped only to that public releases repo), and make these exact edits in `.github/workflows/release.yml`:
  1. Replace `GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}` with `GH_TOKEN: ${{ secrets.RELEASES_REPO_TOKEN }}` in `prepare-release`, the Linux upload step of `desktop`, `headless`, and `publish`. On macOS and Windows, pass `GITHUB_TOKEN: ${{ secrets.RELEASES_REPO_TOKEN }}` to `tauri-apps/tauri-action@v1`.
  2. Set a target repo env var (e.g., `RELEASE_REPO=OilProducts/spark-releases`) and pass it to every GitHub release API/CLI call:
     - In `prepare-release`, list, create and update drafts under `repos/${RELEASE_REPO}/releases`. Keep `generate-notes` pointed at `${GITHUB_REPOSITORY}` so commit and PR notes come from the source repo.
     - `desktop` (`tauri-action@v1` on macOS/Windows and `gh release upload` on Linux): add `owner: OilProducts` and `repo: spark-releases` under `tauri-action`'s `with:`, change the Linux `gh release upload` `--repo` flag to `--repo "${RELEASE_REPO}"`, and point `plugins.updater.endpoints` in the generated overlay to `https://github.com/OilProducts/spark-releases/releases/latest/download/latest.json`.
     - `headless`: add `--repo "${RELEASE_REPO}"` to `gh release upload`.
     - `publish`: use `repos/${RELEASE_REPO}/releases/${RELEASE_ID}` and change `gh release upload` `--repo` to `--repo "${RELEASE_REPO}"` for `latest.json`.

### 2. Provisioning signing keys and GitHub secrets/variables

Generate an offline Ed25519/minisign updater signing keypair once using Tauri CLI:

```bash
cargo tauri signer generate -w ~/.tauri/spark-updater.key
```

Store the generated keypair safely (never commit the private key):

| Kind | Name | Required | Purpose |
| --- | --- | --- | --- |
| Secret | `TAURI_SIGNING_PRIVATE_KEY` | Yes | Contents of `~/.tauri/spark-updater.key` used by `tauri-action` to sign updater bundles |
| Secret | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | If key is encrypted | Passphrase for `TAURI_SIGNING_PRIVATE_KEY` |
| Variable | `SPARK_UPDATER_PUBKEY` | Yes | Contents of `~/.tauri/spark-updater.key.pub` embedded into `plugins.updater.pubkey` in release builds |
| Secret | `APPLE_CERTIFICATE` | Optional | Base64-encoded Developer ID Application `.p12` certificate (when unset, CI ad-hoc seals with `signingIdentity: "-"`) |
| Secret | `APPLE_CERTIFICATE_PASSWORD` | Optional | Password for `APPLE_CERTIFICATE` |
| Secret | `APPLE_SIGNING_IDENTITY` | Optional | Developer ID Application identity string |
| Secret | `APPLE_ID` | Optional | Apple ID for notarization |
| Secret | `APPLE_PASSWORD` | Optional | App-specific password for notarization |
| Secret | `APPLE_TEAM_ID` | Optional | Apple Developer Team ID |
| Secret | `WINDOWS_CERTIFICATE` | Optional | Base64-encoded Authenticode `.pfx` certificate (imported into `Cert:\CurrentUser\My` in CI and passed via `bundle.windows.certificateThumbprint`) |
| Secret | `WINDOWS_CERTIFICATE_PASSWORD` | Optional | Password for `WINDOWS_CERTIFICATE` (required whenever `WINDOWS_CERTIFICATE` is set) |

### 3. Cutting a release

1. On a feature branch from `dev`, bump `[workspace.package].version` in the root `Cargo.toml` (for example, `0.2.0`). `apps/spark-desktop/tauri.conf.json` reads this single version automatically, and `spark --version` / `spark-server --version` inherit it. Merge the preparation PR into `dev` after automated checks and independent review under the [Git policy](../AGENTS.md#git-policy).
2. Open a GitHub release PR from `dev` into `main`. Record the version, candidate commit and `just test` result on the PR. If the candidate tree changes, repeat the gate. Every merge into `main` is a release and requires explicit authorization from the user.
3. Once the user authorizes the release and checks pass, merge the release PR on GitHub. Set `merge_sha` to the resulting commit on `main` and `candidate_sha` to the tested commit. Verify the workspace version and replace the example tag below. Push only the tag.
   ```bash
   git fetch origin main &&
   git merge-base --is-ancestor "$merge_sha" origin/main &&
   git diff --quiet "$candidate_sha" "$merge_sha" &&
   git tag v0.2.0 "$merge_sha" &&
   git push origin refs/tags/v0.2.0
   ```
4. Wait for the **Release** workflow to finish:
   - `prepare-release` verifies `Cargo.toml` matches the tag, checks signing inputs, and creates (or reuses) a single draft release with generated release notes.
   - `desktop` builds all four targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`) with `SPARK_REQUIRE_BUILT_FRONTEND=1`, bundles `spark`, signs updater bundles (using `tauri-action` on macOS/Windows and `package-linux.sh` + `tauri signer sign --app-version` on Linux), and uploads assets to the draft release.
   - `headless` builds and uploads the Linux x64 and macOS Apple Silicon `.tar.gz` + `.sha256` archives.
   - `publish` merges the signed Linux `linux-x86_64-tar` entry into `latest.json`, validates that `latest.json` contains all four platform keys (`darwin-aarch64`, `darwin-x86_64`, `linux-x86_64-tar`, `windows-x86_64`) with non-empty `url`, matching `signature`, and `notes` while forbidding legacy `linux-x86_64` / `linux-x86_64-appimage` keys, verifies every expected installer/updater/headless asset is attached, and only then flips `draft=false`.

### 4. Recovering from a failed `publish` gate

If the `publish` gate fails (for example, if two parallel `desktop` matrix legs raced while updating `latest.json` and dropped one platform key), the release remains safely in **draft** state:

1. Check the `publish` job log to see which platform key or asset is missing.
2. Re-run the `desktop` matrix leg for the missing platform (or re-run failed jobs); `tauri-action` re-uploads its assets and re-merges its platform entry into `latest.json` on the existing draft release.
3. Re-run the `publish` job.
4. If the draft state is corrupted, delete the draft release in GitHub Releases and re-run the entire workflow for the same tag (`prepare-release` creates a clean draft automatically).
