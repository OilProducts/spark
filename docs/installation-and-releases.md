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
  - When a release is built without Apple Developer signing and notarization secrets, CI ad-hoc seals the bundle with `codesign` so Apple Silicon Gatekeeper does not report it as damaged, but macOS will still warn that the developer cannot be verified on first launch.
  - To open an unnotarized build: try opening **Spark.app**, dismiss the prompt, open **System Settings → Privacy & Security**, and click **Open Anyway**. Alternatively, remove the quarantine attribute after verifying the download checksum: `xattr -dr com.apple.quarantine /Applications/Spark.app`.
- **Linux (per-user `.tar.gz` archive):**
  - Spark Desktop uses xkbcommon X11, fontconfig and ALSA. Make sure they are installed before installing or updating Spark:
    - Ubuntu 24.04+ / Debian 13+: `sudo apt-get update && sudo apt-get install -y libxkbcommon-x11-0 libfontconfig1 libasound2t64`
    - Ubuntu 22.04 / Debian 12: `sudo apt-get update && sudo apt-get install -y libxkbcommon-x11-0 libfontconfig1 libasound2`
    - Fedora: `sudo dnf install libxkbcommon-x11 fontconfig alsa-lib`
    - Arch: `sudo pacman -S libxkbcommon-x11 fontconfig alsa-lib`
  - Unpack the downloaded archive and run the per-user installer:
    ```bash
    # Optional: verify checksum
    sha256sum -c Spark_*_linux_x86_64.tar.gz.sha256

    tar -xzf Spark_*_linux_x86_64.tar.gz
    ./spark/install.sh
    ```
  - `./spark/install.sh` checks shared-library prerequisites before modifying anything, stages the matching `spark-desktop` and `spark` pair under `${XDG_DATA_HOME:-$HOME/.local/share}/spark/versions/<version>/`, switches `${XDG_DATA_HOME:-$HOME/.local/share}/spark/current` atomically, and installs the **Spark** launcher and icon into your applications menu. Once installed, you can delete the downloaded tarball and extracted `spark/` folder.
  - To run directly without installing a launcher or CLI link, launch `./spark/spark-desktop` from the extracted folder. The built-in updater is disabled for uninstalled copies. Run `./spark/install.sh` to enable updates or replace the extracted copy manually.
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

Spark Desktop runs GPUI natively. The headless server includes the GPUI WebAssembly app for browsers with WebGL. Both packages include skills and guides and run without a build toolchain or source checkout. Install at least one agent CLI on `PATH` or configure it in **Overview → Models & accounts**. Spark supports Codex, Claude Code 2.1.281+ and ACP-compatible agents.

On macOS and Linux, Spark Desktop hydrates its process `PATH` at startup from your interactive login shell (`-ilc`, bounded by a 2-second deadline) merged with standard user/Homebrew directories (`/opt/homebrew/bin`, `/opt/homebrew/sbin`, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`), so tools configured in `~/.zprofile`, `~/.zshrc`, or `~/.bashrc` work when launched from Finder, Spotlight, Dock, or a desktop launcher.

## Spark Preview

Keep Spark Desktop open while you try a change. Run `just preview` at the root of a checkout to build and open that branch, or download a build on another computer.

1. In [GitHub Actions → Spark Preview](https://github.com/OilProducts/spark/actions/workflows/preview.yml), open the successful `dev` run for the commit you want.
2. Download the artifact for your platform and unzip it. Choose `aarch64` for Apple Silicon or `x86_64` for Intel Macs, Linux or Windows.
3. On macOS, drag **Spark Preview.app** from the DMG into Applications. On Windows, manually uninstall any Tauri-based Spark Preview before installing the GPUI Preview. Leave your regular Spark installation in place. On Linux, unpack `Spark-Preview_*_linux_x86_64.tar.gz` and run `./spark/spark-desktop` directly. To install a Preview launcher, run `./spark/spark-desktop --install` from the extracted archive.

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

Open the one-time local link printed by the server or visit [Spark](http://127.0.0.1:8000/) and paste the private owner token from `$SPARK_HOME/runtime/owner.token`. Each archive includes the matching `bin/spark` CLI. `bin/spark-server` serves the embedded GPUI Wasm app at `/` without a separate UI directory. Upgrade by downloading and unpacking the newer archive.

## Desktop updates and stored data

Spark Desktop checks the public `latest.json` feed at launch and verifies packages with its embedded signing key. Choose **Review update**, **Release notes** or **Later**. For a manual check, open **Overview → Machines → Check this desktop for updates**. Use the installed pair on Linux or a writable Applications folder on macOS. On Windows the app stops sharing and closes its server before launching the verified NSIS installer.

Save drafts and check the machine and version before choosing **Install and restart**. If Spark reports active sessions, wait for them to finish or explicitly choose **Interrupt and restart**.

### Update a linked workstation

In **Overview → Machines**, choose **Check for updates** beside the directly paired desktop. The workstation uses its own feed and key. Confirm the machine and version as above. A restart can disconnect the request. Spark checks the installed version for up to 90 seconds without repeating the installation. If verification times out, check the workstation before trying again.

Both machines need a version supporting linked updates. For 0.2.7 and earlier, upgrade locally once. The controls appear only for a directly connected, compatible Desktop target with signed updates configured. Preview and headless servers cannot install updates this way.

Pair only machines you trust. An existing machine-bound pairing grants this access too. Only the local owner can initiate an update through the link. Agents and other linked machines cannot relay the command. To withdraw access, revoke the pairing in **Overview → Machines** on the workstation.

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

### 1. Release feed

The desktop reads [latest.json](https://github.com/OilProducts/spark/releases/latest/download/latest.json) and downloads updates over HTTPS without credentials. Keep both the feed and packages publicly readable. Never embed GitHub tokens or signing secrets. For a separate feed, set `SPARK_UPDATE_URL` when building the desktop and publish packages at the URLs recorded in the manifest. The workflow currently publishes to this public repository.

### 2. Provisioning signing keys and GitHub secrets/variables

Keep the existing Minisign key pair so installed clients can verify updates. For a new feed, generate a key pair offline with `minisign -G -s spark.key -p spark.pub`. Store both files safely. Encode each complete file, including its header, as single-line base64. Never commit the private key.

| Kind | Name | Required | Purpose |
| --- | --- | --- | --- |
| Secret | `TAURI_SIGNING_PRIVATE_KEY` | Yes | Base64 private key file used by `updater.py` |
| Secret | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | If key is encrypted | Passphrase for `TAURI_SIGNING_PRIVATE_KEY` |
| Variable | `SPARK_UPDATER_PUBKEY` | Yes | Base64 public key file embedded in release builds and used to verify signatures |
| Secret | `APPLE_CERTIFICATE` | Optional | Base64-encoded Developer ID Application `.p12` certificate (when unset, CI uses ad hoc signing) |
| Secret | `APPLE_CERTIFICATE_PASSWORD` | Optional | Password for `APPLE_CERTIFICATE` |
| Secret | `APPLE_SIGNING_IDENTITY` | Optional | Developer ID Application identity string |
| Secret | `APPLE_ID` | Optional | Apple ID for notarization |
| Secret | `APPLE_PASSWORD` | Optional | App-specific password for notarization |
| Secret | `APPLE_TEAM_ID` | Optional | Apple Developer Team ID |
| Secret | `WINDOWS_CERTIFICATE` | Optional | Base64-encoded Authenticode `.pfx` certificate (imported into `Cert:\CurrentUser\My` in CI and used by `signtool` to sign the NSIS installer) |
| Secret | `WINDOWS_CERTIFICATE_PASSWORD` | Optional | Password for `WINDOWS_CERTIFICATE` (required whenever `WINDOWS_CERTIFICATE` is set) |

### 3. Cutting a release

1. On a feature branch from `dev`, bump `[workspace.package].version` in the root `Cargo.toml` (for example, `0.2.0`). Refresh `Cargo.lock` and add `docs/releases/vX.Y.Z.md`. The desktop, CLI and server inherit the workspace version. Merge the preparation PR into `dev` after automated checks and independent review under the [Git policy](../AGENTS.md#git-policy).
2. Open a GitHub release PR from `dev` into `main`. Record the version, candidate commit and `just test` result on the PR. If the candidate tree changes, repeat the gate. Every merge into `main` is a release and requires explicit authorization from the user.
3. Once the user authorizes the release and checks pass, merge the release PR on GitHub. Set `merge_sha` to the resulting commit on `main` and `candidate_sha` to the tested commit. Verify the workspace version and replace the example tag below. Push only the tag.
   ```bash
   git fetch origin main &&
   git merge-base --is-ancestor "$merge_sha" origin/main &&
   git diff --quiet "$candidate_sha" "$merge_sha" &&
   git tag v0.2.0 "$merge_sha" &&
   git push origin refs/tags/v0.2.0
   ```
4. Follow the **Release** workflow through publication.
   - `prepare-release` checks the tag, version and signing inputs. It creates or reuses a draft with the release notes.
   - `desktop` runs [the native packaging workflow](../.github/workflows/gpui-desktop.yml). [package-desktop.sh](../apps/spark-gpui/package-desktop.sh) pairs GPUI with the CLI for Linux x64, both Mac architectures and Windows x64. Windows uses [windows-installer.nsi](../apps/spark-gpui/windows-installer.nsi). The jobs upload build artifacts for signing.
   - `web-ui` builds the GPUI Wasm distribution once on Linux. Both `headless` jobs download it and set `SPARK_REQUIRE_BUILT_FRONTEND=1` to embed it. They check binary versions and upload the Linux x64 and macOS Apple Silicon archives and checksums to the draft.
   - `publish` checks the Linux checksum and both DMGs. [updater.py](../apps/spark-gpui/updater.py) signs and verifies the two Mac app archives, Linux archive and Windows installer using Minisign, checks each key ID and version and writes `latest.json`. The job uploads the desktop files, checks both headless archives and checksums are present, rejects AppImages and compares downloaded desktop assets and manifest byte for byte before publishing.
5. Verify that the release is public at the expected tag. Check both headless archives and checksums, both DMGs, the Linux archive, Windows installer and the four signed packages listed in `latest.json`. Confirm the public feed reports the released version and links to that tag.

### 4. Recovering from a failed release

Check the job log and the release state before retrying. If the release is already public, verify its files and feed before taking further action. Never move a published tag.

For a draft, correct missing credentials or runner problems and rerun the failed jobs for the same tag. If artifacts have expired, rerun the entire workflow. The workflow reuses the draft and replaces matching files. For unexpected files, inspect the draft and remove only confirmed stale assets before retrying. A source change needs a new reviewed release candidate. Repeat the publication checks after recovery.
