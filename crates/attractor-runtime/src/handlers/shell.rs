//! Shell commands for tools and hooks: POSIX shell resolution, process-group
//! ownership on record in the run root, and stopping what a dead executor left.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use spark_common::background_command;

use super::HandlerRuntime;
use crate::paths::RunRootPaths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShellOutput {
    pub(super) exit_code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) timed_out: bool,
    pub(super) interrupted: bool,
}

/// Runs a tool's or hook's command under durable ownership, stoppable by `stop`.
/// With no durable owner it could outlive a crash undiscoverably, so it does not
/// start. The owner goes only once the command has ended and settled.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_owned_shell_command(
    runtime: &HandlerRuntime,
    command: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    env: BTreeMap<String, String>,
    stdin_text: Option<String>,
    stop: &mut dyn FnMut() -> bool,
    report_cleanup: &dyn Fn(&str),
) -> std::io::Result<ShellOutput> {
    let can_stop = runtime.cancel.is_some() || runtime.run_paths.is_some();
    runtime
        .run_paths
        .as_ref()
        .map_or(Ok(None), ToolOwner::start)
        .and_then(|owner| {
            run_shell_command(
                &runtime.run_id,
                command,
                cwd,
                timeout,
                env,
                stdin_text,
                can_stop.then_some(stop),
                owner.as_ref().map(|owner| (owner, report_cleanup)),
            )
        })
}

/// Resolves the POSIX shell used by flow `type: tool` nodes. On Unix this is
/// `sh`; on Windows it locates Git for Windows' `bash.exe` / `sh.exe` (via
/// `SPARK_SH`, `CLAUDE_CODE_GIT_BASH_PATH`, `PATH`, beside `git.exe`, or
/// standard Git install paths), using the legacy WSL `bash.exe` only when no
/// Git Bash is installed.
pub fn resolve_posix_shell() -> std::io::Result<PathBuf> {
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from("sh"))
    }
    #[cfg(windows)]
    {
        let env_override = std::env::var_os("SPARK_SH")
            .or_else(|| std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH"))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut standard = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(key) {
                standard.push(PathBuf::from(base).join("Git").join("bin").join("bash.exe"));
            }
        }
        if let Some(base) = std::env::var_os("LocalAppData") {
            standard.push(
                PathBuf::from(base)
                    .join("Programs")
                    .join("Git")
                    .join("bin")
                    .join("bash.exe"),
            );
        }
        // Every sh, then every bash, so a native shell after the WSL launcher
        // is found; every git, so a Git install after another's shim is found.
        resolve_posix_shell_from(
            env_override.as_deref(),
            ["sh", "bash"]
                .into_iter()
                .flat_map(|name| every_on_path(&path, name)),
            every_on_path(&path, "git"),
            &standard,
        )
    }
}

/// Every `name` on `path` in order, each entry taken whole, so a quoted
/// directory holding `;` keeps its program. Lazy, so a search stops at its
/// choice.
#[cfg_attr(not(windows), allow(dead_code))]
fn every_on_path<'a>(
    path: &'a std::ffi::OsStr,
    name: &'a str,
) -> impl Iterator<Item = PathBuf> + 'a {
    std::env::split_paths(path).filter_map(move |directory| {
        spark_agent_adapter::process_env::find_executable_in_directories(name, [directory])
    })
}

/// The first of: the explicit override, a native shell from `path_shells`,
/// Git Bash beside any of `git_paths`, a standard install, then the WSL
/// launcher. Each source is searched only when everything before it is
/// missing.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_posix_shell_from(
    env_override: Option<&Path>,
    path_shells: impl IntoIterator<Item = PathBuf>,
    git_paths: impl IntoIterator<Item = PathBuf>,
    standard_paths: &[PathBuf],
) -> std::io::Result<PathBuf> {
    if let Some(path) = env_override {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "Configured POSIX shell '{}' does not exist (from SPARK_SH / CLAUDE_CODE_GIT_BASH_PATH).",
                path.display()
            ),
        ));
    }
    let mut wsl = None;
    for shell in path_shells.into_iter().filter(|path| path.is_file()) {
        if !is_wsl_launcher(&shell) {
            return Ok(shell);
        }
        wsl.get_or_insert(shell);
    }
    // `git.exe` sits up to three levels inside its install, as in
    // `cmd\git.exe` or `ucrt64\bin\git.exe`: each is searched nearest first.
    for git in git_paths {
        for git_root in git.ancestors().skip(1).take(3) {
            for segments in [
                &["bin", "bash.exe"][..],
                &["bin", "sh.exe"][..],
                &["usr", "bin", "bash.exe"][..],
                &["usr", "bin", "sh.exe"][..],
            ] {
                let candidate = segments
                    .iter()
                    .fold(git_root.to_path_buf(), |path, seg| path.join(seg));
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    for candidate in standard_paths {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    // Only the WSL launcher is left, which runs commands inside Linux.
    if let Some(path) = wsl {
        return Ok(path);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "A POSIX shell (sh/bash) is required to run tool nodes on Windows. Install Git for Windows or set SPARK_SH (or CLAUDE_CODE_GIT_BASH_PATH) to bash.exe.",
    ))
}

/// Whether `shell` is Windows' legacy WSL launcher, `bash.exe` in System32,
/// Sysnative or WindowsApps, which runs commands inside Linux, where Windows
/// paths such as `C:\repo` do not resolve.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_wsl_launcher(shell: &Path) -> bool {
    let named = |name: Option<&std::ffi::OsStr>, names: &[&str]| {
        name.and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| names.iter().any(|known| name.eq_ignore_ascii_case(known)))
    };
    named(shell.file_name(), &["bash.exe"])
        && named(
            shell.parent().and_then(Path::file_name),
            &["System32", "Sysnative", "WindowsApps"],
        )
}

/// Runs `command`, draining stdout and stderr concurrently so a chatty
/// command never blocks on a full pipe, and kills it, with its descendants, at
/// `timeout` or when `stop` answers true. The command ends when its shell has
/// exited and its output has closed, so a descendant still holding the output
/// keeps it running and stoppable. The shell stays unreaped until then, which
/// keeps its group's ID from being reused when no `owner` holds it. An `owner`
/// supplies the output, so a stop finds whoever still holds it, and a stop does
/// not return until that has settled, however long a failing discovery takes:
/// the owner's record and everything above this wait, so nothing is published,
/// and a crash meanwhile leaves the record for recovery. Its problems go to the
/// given report.
#[allow(clippy::too_many_arguments)]
fn run_shell_command(
    run_id: &str,
    command: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    env: BTreeMap<String, String>,
    stdin_text: Option<String>,
    mut stop: Option<&mut dyn FnMut() -> bool>,
    owner: Option<(&ToolOwner, &dyn Fn(&str))>,
) -> std::io::Result<ShellOutput> {
    let mut command_line = background_command(resolve_posix_shell()?);
    // Its own process group, so a timeout or cancellation stops every
    // descendant, not just the shell.
    spark_agent_adapter::process_env::configure_process_group(&mut command_line);
    #[cfg(unix)]
    if let Some((owner, _)) = owner {
        use std::os::unix::process::CommandExt;
        command_line.process_group(owner.group as i32);
    }
    let script = match owner {
        Some((owner, _)) => format!("{}\n{command}", owner.open_marker_command()),
        None => command.to_string(),
    };
    // An unlinked file, not a pipe: nothing to write as the command runs, so a
    // command that never reads its input cannot block its own stop or output.
    let stdin = match stdin_text {
        Some(text) => {
            let mut file = tempfile::tempfile()?;
            file.write_all(text.as_bytes())?;
            file.rewind()?;
            Stdio::from(file)
        }
        None => Stdio::null(),
    };
    let (out_reader, out_writer, err_reader, err_writer) = match owner {
        Some((owner, _)) => {
            let (out_reader, out_writer) = owner.open_output("out")?;
            let (err_reader, err_writer) = owner.open_output("err")?;
            (
                Some(out_reader),
                Stdio::from(out_writer),
                Some(err_reader),
                Stdio::from(err_writer),
            )
        }
        None => (None, Stdio::piped(), None, Stdio::piped()),
    };
    command_line
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .envs(&env)
        // Install server-owned credentials last, including for hooks.
        .envs(spark_agent_adapter::process_env::session_environment(
            env.get("PATH")
                .cloned()
                .or_else(|| std::env::var("PATH").ok())
                .as_deref(),
            Some(spark_agent_adapter::AgentSession::Run(run_id.to_string())),
        ))
        .env(spark_common::project::RUN_ID_ENV, run_id)
        .env_remove(spark_common::project::CONVERSATION_HANDLE_ENV)
        .env_remove(spark_common::project::MISSION_ID_ENV)
        .stdin(stdin)
        .stdout(out_writer)
        .stderr(err_writer);
    // It goes with the spawn, since it keeps copies of the write ends, which
    // would hold the output open.
    let mut child = spark_agent_adapter::process_env::spawn_process_group(command_line)?;

    if timeout.is_none() && stop.is_none() {
        let output = child.wait_with_output()?;
        return Ok(shell_output_from_process(output, false, false));
    }

    let drain = |mut pipe: Option<Box<dyn std::io::Read + Send>>| {
        let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = bytes.clone();
        let reader = thread::spawn(move || {
            let mut chunk = [0_u8; 8192];
            while let Some(read) = pipe
                .as_mut()
                .and_then(|pipe| pipe.read(&mut chunk).ok())
                .filter(|read| *read > 0)
            {
                if let Ok(mut bytes) = sink.lock() {
                    bytes.extend_from_slice(&chunk[..read]);
                }
            }
        });
        (reader, bytes)
    };
    let (stdout_reader, stdout) = drain(
        out_reader
            .map(|file| Box::new(file) as _)
            .or_else(|| child.stdout.take().map(|pipe| Box::new(pipe) as _)),
    );
    let (stderr_reader, stderr) = drain(
        err_reader
            .map(|file| Box::new(file) as _)
            .or_else(|| child.stderr.take().map(|pipe| Box::new(pipe) as _)),
    );
    let drained = || stdout_reader.is_finished() && stderr_reader.is_finished();
    let started_at = Instant::now();
    let (status, timed_out, interrupted) = loop {
        if drained() {
            if let Some(status) = child.try_wait()? {
                break (status, false, false);
            }
        }
        let timed_out = timeout.is_some_and(|timeout| started_at.elapsed() >= timeout);
        let interrupted = !timed_out && stop.as_mut().is_some_and(|stop| stop());
        if timed_out || interrupted {
            // An owner's group is signaled only while its anchor proves the ID.
            let group = match owner {
                Some((owner, _)) => owner.live_group().ok().flatten(),
                None => Some(child.id()),
            };
            if let Some(group) = group {
                spark_agent_adapter::process_env::terminate_process_group(group, Some(&mut child));
            }
            let _ = child.kill();
            let status = child.wait();
            let output_closed = || {
                let deadline = Instant::now() + OUTPUT_CLOSE_GRACE;
                while !drained() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                drained()
            };
            if let Some((owner, report)) = owner {
                let marks = tool_marks(&owner.marker);
                let mut reported = None;
                let mut retrying = false;
                // Asked afresh on every attempt: once the anchor has gone, the ID
                // may be anyone's, and only the marks still lead to the tool.
                while let Err(error) = owner.live_group().and_then(|group| {
                    if let Some(group) = group.filter(|_| retrying) {
                        spark_agent_adapter::process_env::terminate_process_group(group, None);
                    }
                    settle_tool(group, &marks)?;
                    output_closed()
                        .then_some(())
                        .ok_or_else(|| std::io::Error::other("its output is still held open"))
                }) {
                    let problem = error.to_string();
                    if reported.as_ref() != Some(&problem) {
                        report(&problem);
                        reported = Some(problem);
                    }
                    std::thread::sleep(TOOL_SETTLE_RETRY);
                    retrying = true;
                }
            } else if !output_closed() {
                // No owner means nothing durable to retry from (no run root).
                if let Ok(mut stderr) = stderr.lock() {
                    stderr.extend_from_slice(
                        b"\ntool cleanup incomplete: a descendant still holds its output\n",
                    );
                }
            }
            let status = status?;
            break (status, timed_out, interrupted);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let collect = |bytes: Arc<std::sync::Mutex<Vec<u8>>>| {
        bytes
            .lock()
            .map(|mut bytes| std::mem::take(&mut *bytes))
            .unwrap_or_default()
    };
    let output = std::process::Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    };
    Ok(shell_output_from_process(output, timed_out, interrupted))
}

/// A process's start time, which tells it from a later process reusing its pid.
/// None when no such process exists; an error when `ps` itself cannot run.
fn process_started_at(pid: u32) -> std::io::Result<Option<String>> {
    let output = background_command("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()?;
    let started_at = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((output.status.success() && !started_at.is_empty()).then_some(started_at))
}

/// Holds a tool's process group until the executor answers (the tool ended).
/// If the executor dies (end of input) or the group is told to stop (TERM), it
/// instead stays until no one else is left in the group, so it proves the
/// group's identity for as long as there is a group to stop, and an unresumed
/// run leaves nothing. Its own helpers are its children; no tool process is.
const TOOL_ANCHOR_SCRIPT: &str = "pause=1; trap 'pause=0.05' TERM; exec 3<&0; \
    ( read _ <&3 ) & wait $! && exit 0; \
    while ps -A -o pgid=,ppid=,pid= | awk -v me=$$ \
    '$1 == me && $2 != me && $3 != me { found = 1 } END { exit !found }'; do sleep $pause; done";

/// A running tool's durable ownership, on record in its run root before the
/// tool spawns and until it ends, so an entry that exists while no executor
/// owns the run marks what a dead executor left behind, at any point in the
/// tool's life. The tool joins the group of an anchor process, whose pid and
/// start time on record prove the group is still this tool's. Each tool
/// process also inherits the record open on descriptor 9, and writes its output
/// to FIFOs beside it, so holding any of them identifies a descendant that left
/// the group, even after a crash.
// ponytail: Windows has no owner, and no recovery finds its tools. A descendant
// that leaves the group and closes all of these is a daemon no process table
// can tie to its tool; only then does one run on.
struct ToolOwner {
    group: u32,
    started_at: String,
    marker: PathBuf,
    release: Option<std::process::ChildStdin>,
    anchor: Option<thread::JoinHandle<()>>,
}

impl ToolOwner {
    /// None only where tools have no owner at all (not unix). An error means
    /// no durable ownership could be established, so the tool must not start.
    fn start(paths: &RunRootPaths) -> std::io::Result<Option<Self>> {
        if cfg!(not(unix)) {
            return Ok(None);
        }
        let failed = |error: std::io::Error| {
            std::io::Error::other(format!("tool ownership could not be recorded: {error}"))
        };
        let mut command = background_command("sh");
        spark_agent_adapter::process_env::configure_process_group(&mut command);
        // A plain spawn: Spark's end closes its input, which ends it once its
        // group is empty, and the tool brings a lifeline into the group.
        let mut anchor = command
            .args(["-c", TOOL_ANCHOR_SCRIPT])
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let group = anchor.id();
        let marker = paths.root.join(TOOL_PROCESSES_DIR).join(group.to_string());
        let release = anchor.stdin.take();
        let [_, out, err] = tool_marks(&marker);
        let recorded = (|| {
            let started_at = process_started_at(group)?
                .ok_or_else(|| std::io::Error::other("ps cannot see the anchor process"))?;
            fs::create_dir_all(paths.root.join(TOOL_PROCESSES_DIR))?;
            if !background_command("mkfifo")
                .args([&out, &err])
                .status()?
                .success()
            {
                return Err(std::io::Error::other("mkfifo failed"));
            }
            spark_storage::write_text_atomic(&marker, &started_at)
                .map_err(std::io::Error::other)?;
            Ok(started_at)
        })();
        let started_at = match recorded {
            Ok(started_at) => started_at,
            Err(error) => {
                let _ = fs::remove_file(&out);
                let _ = fs::remove_file(&err);
                drop(release);
                let _ = anchor.kill();
                let _ = anchor.wait();
                return Err(failed(error));
            }
        };
        Ok(Some(Self {
            group,
            started_at,
            marker,
            release,
            anchor: Some(thread::spawn(move || {
                let _ = anchor.wait();
            })),
        }))
    }

    /// The group's ID while the anchor on record still holds it. Once the anchor
    /// is gone the group is empty, and its ID may be reused by anyone's.
    fn live_group(&self) -> std::io::Result<Option<u32>> {
        let current = process_started_at(self.group)?;
        Ok((current.as_deref() == Some(self.started_at.as_str())).then_some(self.group))
    }

    fn open_marker_command(&self) -> String {
        let marker = self.marker.to_string_lossy().replace('\'', "'\\''");
        format!("exec 9<'{marker}'")
    }

    /// The read and write ends of one of the tool's output FIFOs. Opening it
    /// read-write first means neither of the others waits for its peer. The
    /// child gets a write-only end, so a dead reader still means a broken pipe.
    fn open_output(&self, extension: &str) -> std::io::Result<(fs::File, fs::File)> {
        let fifo = self.marker.with_extension(extension);
        let _rendezvous = fs::File::options().read(true).write(true).open(&fifo)?;
        let reader = fs::File::open(&fifo)?;
        let writer = fs::File::options().write(true).open(&fifo)?;
        Ok((reader, writer))
    }
}

impl Drop for ToolOwner {
    /// The tool ended: nothing of it is an orphan, and any daemon it started
    /// on purpose stays.
    fn drop(&mut self) {
        let [marker, out, err] = tool_marks(&self.marker);
        let _ = fs::remove_file(out);
        let _ = fs::remove_file(err);
        let _ = fs::remove_file(marker);
        if let Some(mut release) = self.release.take() {
            let _ = release.write_all(b"\n");
        }
        if let Some(anchor) = self.anchor.take() {
            let _ = anchor.join();
        }
    }
}

/// What a tool's processes inherit: its record and its output FIFOs.
fn tool_marks(record: &Path) -> [PathBuf; 3] {
    [
        record.to_path_buf(),
        record.with_extension("out"),
        record.with_extension("err"),
    ]
}

/// Every other process holding one of `marks`, on any descriptor. Holding one
/// proves a process descends from the tool.
fn mark_holders(marks: &[PathBuf]) -> std::io::Result<Vec<u32>> {
    let marks = marks
        .iter()
        .filter_map(|mark| fs::canonicalize(mark).ok())
        .collect::<Vec<_>>();
    if marks.is_empty() {
        return Ok(Vec::new());
    }
    let mut holders = if Path::new("/proc/self/fd").exists() {
        let mut holders = Vec::new();
        for entry in fs::read_dir("/proc")? {
            let Ok(pid) = entry?.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            // Another user's process cannot be listed, and cannot be the tool's.
            let held = fs::read_dir(format!("/proc/{pid}/fd"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|fd| fs::read_link(fd.path()).ok())
                .any(|target| marks.contains(&target));
            if held {
                holders.push(pid);
            }
        }
        holders
    } else {
        // Scans the user's processes: macOS `lsof` does not match a FIFO by path.
        let owner = owner_uid(&marks[0])?;
        let mut lsof = background_command("lsof");
        if cfg!(target_os = "macos") {
            // Skip host/service lookups and mapped files. Darwin's -X keeps
            // every descriptor, including marks moved away from 1, 2 or 9.
            lsof.args(["-n", "-P", "-X"]);
        }
        let output = lsof.args(["-w", "-F", "pn", "-u", &owner]).output()?;
        if output.stdout.is_empty() {
            return Err(std::io::Error::other(format!(
                "lsof listed no processes: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let (mut holders, mut pid) = (Vec::new(), None);
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(field) = line.strip_prefix('p') {
                pid = field.parse::<u32>().ok();
            } else if let Some(name) = line.strip_prefix('n') {
                if marks.iter().any(|mark| mark.as_os_str() == name) {
                    holders.extend(pid);
                }
            }
        }
        holders
    };
    holders.retain(|pid| *pid != std::process::id());
    holders.sort_unstable();
    holders.dedup();
    Ok(holders)
}

#[cfg(unix)]
fn owner_uid(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)?.uid().to_string())
}

#[cfg(not(unix))]
fn owner_uid(_path: &Path) -> std::io::Result<String> {
    Err(std::io::Error::other(
        "tool owners need a unix process table",
    ))
}

/// Each process's group, with whether it has not yet exited.
fn process_groups() -> std::io::Result<Vec<(u32, u32, bool)>> {
    let output = background_command("ps")
        .args(["-A", "-o", "pid=,pgid=,stat="])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other("ps could not list processes"));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let group = fields.next()?.parse().ok()?;
            Some((pid, group, !fields.next()?.starts_with('Z')))
        })
        .collect())
}

/// With `group` told to stop, stops each group holding a tool's `marks`, then
/// waits for all of them to end. An error means something may still run. Holders
/// are looked for again in case one forked past the last look.
fn settle_tool(group: Option<u32>, marks: &[PathBuf]) -> std::io::Result<()> {
    let own_group = |processes: &[(u32, u32, bool)]| {
        processes
            .iter()
            .find(|(pid, ..)| *pid == std::process::id())
            .map(|(_, group, _)| *group)
    };
    let mut stopped = group.into_iter().collect::<Vec<u32>>();
    for _ in 0..3 {
        let holders = mark_holders(marks)?;
        if holders.is_empty() {
            break;
        }
        let processes = process_groups()?;
        let mut groups = processes
            .iter()
            .filter(|(pid, ..)| holders.contains(pid))
            .map(|(_, group, _)| *group)
            .filter(|group| Some(*group) != own_group(&processes))
            .collect::<Vec<u32>>();
        groups.sort_unstable();
        groups.dedup();
        for group in groups {
            spark_agent_adapter::process_env::terminate_process_group(group, None);
            stopped.push(group);
        }
    }
    let deadline = Instant::now() + TOOL_SETTLE_DEADLINE;
    loop {
        let running = process_groups()?
            .iter()
            .any(|(_, group, running)| *running && stopped.contains(group));
        let holders = mark_holders(marks)?;
        if !running && holders.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::other(format!(
                "tool processes still run: groups {stopped:?}, holders {holders:?}"
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Removes a file that may already be gone.
fn remove_settled(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Stops every tool a dead executor of this run left running. A record goes
/// only once its tool has ended, so an error, or a recovery that dies here,
/// leaves it to be redone.
pub(crate) fn stop_orphaned_tools(paths: &RunRootPaths) -> std::io::Result<()> {
    let dir = paths.root.join(TOOL_PROCESSES_DIR);
    let entries = match fs::read_dir(&dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries?.collect::<std::io::Result<Vec<_>>>()?,
    };
    let (records, leftovers): (Vec<_>, Vec<_>) = entries
        .iter()
        .partition(|entry| entry.file_name().to_string_lossy().parse::<u32>().is_ok());
    for entry in records {
        let group = entry.file_name().to_string_lossy().parse::<u32>().ok();
        let recorded = fs::read_to_string(entry.path())?;
        let mut owned = None;
        if let Some(group) = group {
            if process_started_at(group)?.as_deref() == Some(recorded.as_str()) {
                spark_agent_adapter::process_env::terminate_process_group(group, None);
                owned = Some(group);
            }
        }
        let marks = tool_marks(&entry.path());
        settle_tool(owned, &marks)?;
        remove_settled(&marks[1])?;
        remove_settled(&marks[2])?;
        remove_settled(&marks[0])?;
    }
    // FIFOs and temp files of a tool that crashed before it was on record, or
    // of a record that went above.
    for entry in leftovers {
        remove_settled(&entry.path())?;
    }
    Ok(())
}

fn shell_output_from_process(
    output: std::process::Output,
    timed_out: bool,
    interrupted: bool,
) -> ShellOutput {
    ShellOutput {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        timed_out,
        interrupted,
    }
}

const TOOL_PROCESSES_DIR: &str = "tool-processes";
const OUTPUT_CLOSE_GRACE: Duration = Duration::from_secs(1);
const TOOL_SETTLE_DEADLINE: Duration = Duration::from_secs(5);
const TOOL_SETTLE_RETRY: Duration = Duration::from_millis(200);

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn finds_the_marker_and_each_redirected_fifo_on_any_descriptor() {
        use std::io::Read;

        let temp = tempfile::tempdir().unwrap();
        let marks = tool_marks(&temp.path().join("123"));
        let mut child = std::process::Command::new("sh")
            .args([
                "-ec",
                "touch 123; mkfifo 123.out 123.err; exec 9<123 7<>123.out 8<>123.err; \
                 echo ready; read wait || true",
            ])
            .current_dir(temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0; 6];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready\n");
        for mark in &marks {
            assert_eq!(
                mark_holders(std::slice::from_ref(mark)).unwrap(),
                [child.id()]
            );
        }
        assert_eq!(mark_holders(&marks).unwrap(), [child.id()]);
        assert!(child.wait().unwrap().success());
        assert!(mark_holders(&marks).unwrap().is_empty());
    }

    #[test]
    fn resolve_posix_shell_ranks_env_override_path_git_sibling_and_standard_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let git_root = temp.path().join("Git");
        let git_exe = git_root.join("cmd").join("git.exe");
        let git_bash = git_root.join("bin").join("bash.exe");
        let custom_sh = temp.path().join("custom-bash.exe");
        let path_sh = temp.path().join("path-sh.exe");
        let std_bash = temp.path().join("ProgramFilesGit").join("bash.exe");
        for file in [&git_exe, &git_bash, &custom_sh, &path_sh, &std_bash] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }

        let git = || Some(git_exe.clone());
        // The search stops at its choice: nothing after it is looked at.
        let unsearched = || {
            std::iter::from_fn(|| -> Option<PathBuf> { panic!("PATH searched past the choice") })
        };

        // Explicit override wins, and a missing explicit override fails clearly.
        assert_eq!(
            resolve_posix_shell_from(
                Some(&custom_sh),
                unsearched(),
                unsearched(),
                std::slice::from_ref(&std_bash),
            )
            .unwrap(),
            custom_sh
        );
        let missing = temp.path().join("missing-bash.exe");
        let err =
            resolve_posix_shell_from(Some(&missing), unsearched(), unsearched(), &[]).unwrap_err();
        assert!(err.to_string().contains("SPARK_SH"), "{err}");

        // Next: PATH shell, then sibling of git.exe, then standard install paths.
        assert_eq!(
            resolve_posix_shell_from(
                None,
                std::iter::once(path_sh.clone()).chain(unsearched()),
                unsearched(),
                &[std_bash.clone()]
            )
            .unwrap(),
            path_sh
        );
        assert_eq!(
            resolve_posix_shell_from(None, None, git(), &[std_bash.clone()]).unwrap(),
            git_bash
        );
        assert_eq!(
            resolve_posix_shell_from(None, None, None, &[std_bash.clone()]).unwrap(),
            std_bash
        );
        let none = resolve_posix_shell_from(None, None, None, &[]).unwrap_err();
        assert!(none.to_string().contains("Git for Windows"), "{none}");
    }

    #[test]
    fn resolve_posix_shell_uses_the_legacy_wsl_launcher_only_without_git_bash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let git_root = temp.path().join("Git");
        let git_exe = git_root.join("cmd").join("git.exe");
        let git_bash = git_root.join("usr").join("bin").join("bash.exe");
        let std_bash = temp.path().join("ProgramFilesGit").join("bash.exe");
        let wsl = temp
            .path()
            .join("Windows")
            .join("system32")
            .join("BASH.EXE");
        let custom_sh = temp.path().join("custom-bash.exe");
        for file in [&git_exe, &git_bash, &std_bash, &wsl, &custom_sh] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let standard = std::slice::from_ref(&std_bash);

        let git = || Some(git_exe.clone());

        // Git Bash beside git.exe, then a standard install, beat WSL on PATH.
        assert_eq!(
            resolve_posix_shell_from(None, Some(wsl.clone()), git(), standard).unwrap(),
            git_bash
        );
        assert_eq!(
            resolve_posix_shell_from(None, Some(wsl.clone()), None, standard).unwrap(),
            std_bash
        );
        // A native shell later on PATH beats the WSL launcher before it.
        let later_bash = temp.path().join("MinGit").join("bin").join("bash.exe");
        std::fs::create_dir_all(later_bash.parent().unwrap()).unwrap();
        std::fs::write(&later_bash, "").unwrap();
        assert_eq!(
            resolve_posix_shell_from(None, [wsl.clone(), later_bash.clone()], git(), standard)
                .unwrap(),
            later_bash
        );
        // A git shim without Git Bash beside it does not hide a later Git's.
        let shim_git = temp.path().join("shims").join("bin").join("git.exe");
        std::fs::create_dir_all(shim_git.parent().unwrap()).unwrap();
        std::fs::write(&shim_git, "").unwrap();
        assert_eq!(
            resolve_posix_shell_from(None, Some(wsl.clone()), [shim_git, git_exe.clone()], &[])
                .unwrap(),
            git_bash
        );
        // Without Git Bash, WSL still runs; an explicit override always wins.
        assert_eq!(
            resolve_posix_shell_from(None, Some(wsl.clone()), None, &[]).unwrap(),
            wsl
        );
        assert_eq!(
            resolve_posix_shell_from(Some(&custom_sh), Some(wsl.clone()), git(), standard).unwrap(),
            custom_sh
        );
        // Only bash.exe in a Windows system directory is the WSL launcher.
        for (shell, wsl) in [
            (r"Sysnative/bash.exe", true),
            (r"WindowsApps/bash.exe", true),
            (r"System32/sh.exe", false),
            (r"Git/bin/bash.exe", false),
        ] {
            assert_eq!(is_wsl_launcher(Path::new(shell)), wsl, "{shell}");
        }
    }

    /// A Git whose `git.exe` sits deeper, as in `D:\Git\ucrt64\bin\git.exe`,
    /// still has its `D:\Git\usr\bin\bash.exe` beat the WSL launcher.
    #[test]
    fn resolve_posix_shell_finds_git_bash_three_levels_above_git() {
        let temp = tempfile::tempdir().expect("tempdir");
        let git_root = temp.path().join("D").join("Git");
        let git_exe = git_root.join("ucrt64").join("bin").join("git.exe");
        let git_bash = git_root.join("usr").join("bin").join("bash.exe");
        let wsl = temp
            .path()
            .join("Windows")
            .join("System32")
            .join("bash.exe");
        for file in [&git_exe, &git_bash, &wsl] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        assert_eq!(
            resolve_posix_shell_from(None, Some(wsl), Some(git_exe), &[]).unwrap(),
            git_bash
        );
    }

    /// Each PATH entry is searched whole, so a quoted Windows directory
    /// holding `;` keeps its program, and every match is listed in order.
    #[test]
    fn every_on_path_lists_each_match_in_path_order() {
        let temp = tempfile::tempdir().expect("tempdir");
        let first = temp.path().join("first");
        let second = temp
            .path()
            .join(if cfg!(windows) { "Git;bin" } else { "second" });
        let shell = |dir: &Path, name: &str| {
            let file = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(&file, "").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            file
        };
        shell(&second, "sh");
        let expected = [shell(&first, "bash"), shell(&second, "bash")];
        let path = std::env::join_paths([&first, &second]).unwrap();

        // A case-insensitive file system names a match with PATHEXT's case.
        let lower = |path: &Path| path.to_string_lossy().to_lowercase();
        assert_eq!(
            every_on_path(&path, "bash")
                .map(|found| lower(&found))
                .collect::<Vec<_>>(),
            expected.iter().map(|path| lower(path)).collect::<Vec<_>>()
        );
    }

    /// A tool command runs in the shell Spark resolves and reaches a
    /// drive-qualified path, which the WSL launcher's Linux shell cannot.
    #[cfg(windows)]
    #[test]
    fn tool_commands_reach_drive_qualified_paths_on_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = temp.path().join("fixture.txt");
        std::fs::write(&fixture, "drive-qualified").expect("fixture");
        let fixture = fixture
            .to_str()
            .expect("UTF-8 fixture path")
            .replace('\\', "/");
        assert!(fixture.as_bytes().get(1) == Some(&b':'), "{fixture}");

        let shell = resolve_posix_shell().expect("a POSIX shell");
        assert!(!is_wsl_launcher(&shell), "{}", shell.display());
        let output = run_shell_command(
            "test-run",
            &format!("cat '{fixture}'"),
            temp.path(),
            Some(Duration::from_secs(60)),
            BTreeMap::new(),
            None,
            None,
            None,
        )
        .expect("tool command");
        assert_eq!(
            (output.exit_code, output.stdout.as_str()),
            (0, "drive-qualified"),
            "{}",
            output.stderr
        );
    }
}
