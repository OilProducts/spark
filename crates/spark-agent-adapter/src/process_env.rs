//! The process environment Spark gives every agent it launches, whatever
//! the harness: its Spark home, how it reaches Spark's API, and the app's
//! own binaries on PATH.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use spark_common::agent_settings::EnvironmentInheritancePolicy;
use spark_common::paths::Environment;

const TERMINATION_GRACE_PERIOD: Duration = Duration::from_secs(2);

static AGENT_SPARK_HOME: OnceLock<PathBuf> = OnceLock::new();
static AGENT_API: OnceLock<AgentApi> = OnceLock::new();

pub use spark_storage::environment::{AgentSession, AgentTokens};

const RETIRED_SESSION_KEYS: [&str; 2] = [
    spark_common::project::MISSION_ID_ENV,
    spark_common::project::RUN_ID_ENV,
];

pub const MANAGED_AGENT_API_KEYS: [&str; 5] = [
    "SPARK_AGENT_API_TOKEN",
    "SPARK_AGENT_API_ORIGIN",
    "SPARK_AGENT_LOOPBACK_URL",
    "SPARK_API_TOKEN",
    "SPARK_API_BASE_URL",
];

#[derive(Clone)]
pub struct AgentApi {
    pub base_url: String,
    pub loopback_url: Option<String>,
    /// Mint only at launch, without extending the lifetime of the serving app.
    pub tokens: Weak<AgentTokens>,
}

/// Records, once per process, how the agents this process launches reach
/// its Spark, so the spark CLI inside agent shells needs no --base-url.
pub fn configure_agent_api(api: AgentApi) -> Result<(), String> {
    let current = AGENT_API.get_or_init(|| api.clone());
    if current.base_url == api.base_url
        && current.loopback_url == api.loopback_url
        && current.tokens.ptr_eq(&api.tokens)
    {
        Ok(())
    } else {
        Err("The agent API endpoint is already configured differently.".to_string())
    }
}

/// Windows names are case-insensitive: drops another spelling of a managed
/// key from an assembled environment, so launching cannot reinstate its
/// inherited value over the one Spark exports.
pub(crate) fn drop_managed_key_aliases<V>(env: &mut BTreeMap<String, V>) {
    if cfg!(windows) {
        // As `merge_env` compares Windows names, beyond ASCII too.
        env.retain(|key, _| {
            !MANAGED_AGENT_API_KEYS
                .iter()
                .chain(&RETIRED_SESSION_KEYS)
                .any(|managed| key != managed && key.to_uppercase() == *managed)
        });
    }
}

/// Records, once per process, the Spark home the agents this process
/// launches are bound to.
pub fn configure_codex_spark_home(path: impl Into<PathBuf>) -> Result<(), String> {
    let path = path.into();
    match AGENT_SPARK_HOME.set(path.clone()) {
        Ok(()) => Ok(()),
        Err(_) if AGENT_SPARK_HOME.get() == Some(&path) => Ok(()),
        Err(_) => Err("Codex Spark home is already configured to a different path.".to_string()),
    }
}

/// This process's environment with every value byte for byte, such as a
/// non-UTF-8 HOME. A variable whose name is not UTF-8 is left out.
pub(crate) fn process_environment() -> BTreeMap<String, OsString> {
    env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value)))
        .collect()
}

/// An agent's own home under Spark's: `<SPARK_HOME>/runtime/<agent>`, else
/// `<home>/.spark/runtime/<agent>`, else `.spark/runtime/<agent>`.
pub(crate) fn spark_runtime_dir(env_map: &BTreeMap<String, OsString>, agent: &str) -> PathBuf {
    let env = AgentEnvironment(env_map);
    env.get_var_os("SPARK_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            spark_common::paths::user_home_dir_with_env(&env).map(|home| home.join(".spark"))
        })
        .unwrap_or_else(|| PathBuf::from(".spark"))
        .join("runtime")
        .join(agent)
}

/// An agent's environment map, in which a blank value counts as unset.
pub(crate) struct AgentEnvironment<'a>(pub(crate) &'a BTreeMap<String, OsString>);

impl Environment for AgentEnvironment<'_> {
    fn get_var(&self, key: &str) -> Option<String> {
        self.get_var_os(key)?.into_string().ok()
    }

    fn get_var_os(&self, key: &str) -> Option<OsString> {
        let value = self.0.get(key)?;
        (!value.to_string_lossy().trim().is_empty()).then(|| value.clone())
    }
}

/// What every agent shell needs for the `spark` CLI to reach this Spark: its
/// home, its API, and the app's own binaries (the CLI among them) first on
/// PATH. Codex and Claude Code sessions get the same.
pub fn spark_agent_environment(path: Option<&str>) -> Vec<(String, OsString)> {
    session_environment(path, None)
}

pub fn session_environment(
    path: Option<&str>,
    session: Option<AgentSession>,
) -> Vec<(String, OsString)> {
    let mut vars = Vec::new();
    if let Some(spark_home) = AGENT_SPARK_HOME.get() {
        vars.push(("SPARK_HOME".to_string(), spark_home.into()));
    }
    let api = AGENT_API.get();
    for (key, value) in MANAGED_AGENT_API_KEYS.into_iter().zip([
        session.and_then(|session| api?.tokens.upgrade()?.token(session)),
        api.map(|api| api.base_url.clone()),
        api.and_then(|api| api.loopback_url.clone()),
        None,
        api.map(|api| api.base_url.clone()),
    ]) {
        vars.push((key.to_string(), value.unwrap_or_default().into()));
    }
    // Clear retired bindings even on discovery and utility calls without a turn.
    vars.extend(RETIRED_SESSION_KEYS.map(|key| (key.to_string(), OsString::new())));
    // Each tool directory is one entry, quoted on Windows when its name holds
    // `;`, and is left off when no entry can name it. `path` follows as given,
    // so an empty entry still names the launch's own directory on Unix.
    let tools = env::join_paths(first_party_tool_bin_dirs())
        .ok()
        .filter(|tools| !tools.is_empty());
    let path = match (tools, path) {
        (Some(mut tools), Some(path)) => {
            tools.push(path_separator());
            tools.push(path);
            Some(tools)
        }
        (tools, path) => tools.or_else(|| path.map(OsString::from)),
    };
    vars.extend(path.map(|path| ("PATH".to_string(), path)));
    vars
}

fn first_party_tool_bin_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(executable) = env::current_exe() {
        if let Some(parent) = executable.parent() {
            candidates.push(parent.to_path_buf());
        }
    }
    let mut seen = Vec::<String>::new();
    let mut directories = Vec::new();
    for candidate in candidates {
        let normalized = spark_common::paths::canonicalize_clean(&candidate).unwrap_or(candidate);
        if !normalized.is_dir() {
            continue;
        }
        let key = normalized.to_string_lossy().to_string();
        if seen.iter().any(|entry| entry == &key) {
            continue;
        }
        seen.push(key);
        directories.push(normalized);
    }
    directories
}

fn path_separator() -> &'static str {
    if cfg!(windows) {
        ";"
    } else {
        ":"
    }
}

/// What a child process inherits from Spark's own environment under `policy`.
pub(crate) fn inherited_environment(
    policy: EnvironmentInheritancePolicy,
) -> BTreeMap<String, String> {
    inherit(spark_common::paths::utf8_env_vars().into_iter(), policy)
}

/// The variables of `vars` a child inherits under `policy`.
fn inherit(
    vars: impl Iterator<Item = (String, String)>,
    policy: EnvironmentInheritancePolicy,
) -> BTreeMap<String, String> {
    match policy {
        EnvironmentInheritancePolicy::InheritAll => vars.collect(),
        EnvironmentInheritancePolicy::InheritNone => BTreeMap::new(),
        EnvironmentInheritancePolicy::InheritCoreOnly => vars
            .filter(|(key, _)| is_core_env_key(key) && !is_sensitive_env_key(key))
            .collect(),
    }
}

/// Sets `vars` over `environment`. With `ignore_case`, as Windows treats
/// names, beyond ASCII too, a caller's `PATH` replaces an inherited `Path`,
/// and `ÄVAR` an `äVAR`, instead of both reaching the child, where the
/// inherited one could win.
pub(crate) fn merge_env<V>(
    environment: &mut BTreeMap<String, V>,
    vars: impl IntoIterator<Item = (String, V)>,
    ignore_case: bool,
) {
    for (key, value) in vars {
        if ignore_case {
            // ponytail: full Unicode uppercase also equates a few names
            // Windows keeps apart, such as `ß` and `SS`; compare per-char
            // simple mappings if one matters.
            let upper = key.to_uppercase();
            environment.retain(|existing, _| existing.to_uppercase() != upper);
        }
        environment.insert(key, value);
    }
}

/// Whether `key` names the search path: `PATH`, in any case on Windows.
pub(crate) fn is_path_key(key: &str) -> bool {
    names_var(key, "PATH")
}

/// Whether `key` names the variable `name`: in any case on Windows.
fn names_var(key: &str, name: &str) -> bool {
    if cfg!(windows) {
        key.eq_ignore_ascii_case(name)
    } else {
        key == name
    }
}

/// Makes `command` lead its own process group, which `terminate_process_group`
/// stops as a whole. Start it with `spawn_process_group`.
pub fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    spark_common::configure_background_command(command);
}

/// Starts `command`, set up by `configure_process_group`, tied to this process:
/// once this process ends, however it ends, the command and everything it
/// started stop within a few seconds. Until then nothing changes. If it cannot
/// be tied, it is stopped and the start fails.
pub fn spawn_process_group(command: Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        spawn_with_lifeline(command)
    }

    #[cfg(windows)]
    {
        if let Some(error) = batch_directory_error(&command) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, error));
        }
        windows_jobs::spawn(command)
    }
}

/// Why Windows cannot run `command` where it asks: cmd.exe (directly or when
/// running a batch file) starts in the Windows directory instead of a UNC one,
/// so the program would work outside its project.
#[cfg_attr(not(windows), allow(dead_code))]
fn batch_directory_error(command: &Command) -> Option<String> {
    let program = Path::new(command.get_program());
    let directory = command.get_current_dir()?;
    let unc = matches!(
        directory.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..))
    );
    if !unc {
        return None;
    }
    if is_batch_file(program) {
        return Some(format!(
            "{} is a batch file, which cmd.exe cannot run in the network directory {}: it \
             would start in the Windows directory instead. Open the project through a mapped \
             drive letter, or set the agent's program to its .exe.",
            program.display(),
            directory.display()
        ));
    }
    if is_cmd_exe(program) {
        return Some(format!(
            "{} cannot run in the network directory {}: cmd.exe falls back to the Windows \
             directory instead of a UNC path. Open the project through a mapped drive letter.",
            program.display(),
            directory.display()
        ));
    }
    None
}

/// Whether `program` names Windows `cmd.exe`.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_cmd_exe(program: &Path) -> bool {
    program
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("cmd.exe") || name.eq_ignore_ascii_case("cmd")
        })
}

/// Whether Windows runs `program` through cmd.exe: a `.bat` or `.cmd` file.
pub(crate) fn is_batch_file(program: &Path) -> bool {
    program.extension().is_some_and(|extension| {
        ["bat", "cmd"]
            .iter()
            .any(|batch| extension.eq_ignore_ascii_case(batch))
    })
}

/// A pipe whose close-on-exec write end only this process holds, so its read
/// end sees end of input once this process has ended, however it ended.
#[cfg(unix)]
static SPARK_ALIVE: OnceLock<(std::io::PipeReader, std::io::PipeWriter)> = OnceLock::new();

/// Runs in the started process's group, with Spark's pipe on stdin and the read
/// end of the started process's own pipe on stdout. It forks a watcher and
/// returns at once. Once Spark's pipe closes, the watcher TERMs the group, then
/// KILLs it. Once every holder of the started process's pipe has gone (the
/// process and whatever it started that kept its descriptors), it goes too.
/// A TERM to the group ends it with the rest.
#[cfg(unix)]
const LIFELINE_SCRIPT: &str = "exec 3<&0 4<&1 </dev/null >/dev/null 2>&1; \
    { { read _ <&3; trap '' TERM; kill -TERM 0; sleep 2; kill -KILL 0; } & \
    read _ <&4; kill $!; } &";

// ponytail: Spark killed in the few milliseconds between a start and its
// lifeline, or midway through its own stop of a group (which ends the
// lifeline), leaves that group running; and a descendant that closes every
// inherited descriptor outlives its lifeline. Close these if they ever matter.
#[cfg(unix)]
#[allow(unsafe_code)]
fn spawn_with_lifeline(mut command: Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;

    let spark_alive = match SPARK_ALIVE.get() {
        Some(pipe) => pipe,
        None => {
            let pipe = std::io::pipe()?;
            SPARK_ALIVE.get_or_init(move || pipe)
        }
    };
    let (alive, holder) = std::io::pipe()?;
    // SAFETY: between fork and exec it only makes one system call. It leaves
    // the holder open across exec, so the program and what it starts hold it.
    unsafe {
        command.pre_exec(move || {
            rustix::io::fcntl_setfd(&holder, rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // Spark's copy of the holder goes with the command.
    drop(command);
    let group = rustix::process::Pid::from_raw(child.id() as i32)
        .ok_or_else(|| std::io::Error::other("no process ID"))
        .and_then(|pid| Ok(rustix::process::getpgid(Some(pid))?));
    // macOS hides an exiting child from getpgid (ESRCH) a moment before wait can
    // reap it; still unreaped, its pid is ours, so ESRCH means it is gone.
    if matches!(&group, Err(e) if e.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()))
    {
        // wait closes stdin; keep it, as the try_wait path below does, for
        // callers that take it.
        let stdin = child.stdin.take();
        child.wait()?;
        child.stdin = stdin;
        return Ok(child);
    }
    let tied = group.and_then(|group| {
        if group == rustix::process::getpgrp() {
            return Err(std::io::Error::other("it shares Spark's process group"));
        }
        let status = spark_common::background_command("/bin/sh")
            .args(["-c", LIFELINE_SCRIPT])
            .process_group(group.as_raw_pid())
            .current_dir("/")
            .stdin(spark_alive.0.try_clone()?)
            .stdout(alive)
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "its lifeline failed: {status}"
            )))
        }
    });
    match tied {
        Ok(()) => Ok(child),
        // Gone already, with nothing to tie.
        Err(_) if matches!(child.try_wait(), Ok(Some(_))) => Ok(child),
        Err(error) => {
            terminate_process_group(child.id(), Some(&mut child));
            Err(error)
        }
    }
}

#[cfg(windows)]
pub use windows_jobs::spawn_outside_spark_job;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_jobs {
    use std::collections::BTreeMap;
    use std::io;
    use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::process::{Child, Command};
    use std::sync::Mutex;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ResumeThread, CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW,
        CREATE_SUSPENDED,
    };

    // Keep the leader's process handle alongside the job so Windows cannot
    // reuse its PID while descendants still belong to this group.
    static JOBS: Mutex<BTreeMap<u32, (OwnedHandle, OwnedHandle)>> = Mutex::new(BTreeMap::new());

    fn create_job(extra_limits: u32) -> io::Result<OwnedHandle> {
        // SAFETY: the unnamed, non-inheritable job transfers to OwnedHandle
        // on success. The limits buffer lives through the call.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | extra_limits;
            if SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    // Every managed child inherits this outer job at creation, even if Spark dies
    // before it can assign the child to its own nested job.
    fn join_spark_job() -> io::Result<()> {
        static SPARK_JOB: Mutex<Option<OwnedHandle>> = Mutex::new(None);
        let mut spark = SPARK_JOB
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if spark.is_none() {
            // Only Spark can opt out. Agents run in a nested job without breakaway.
            let job = create_job(JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
            // SAFETY: both handles remain valid for the call.
            if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            *spark = Some(job);
        }
        Ok(())
    }

    /// The desktop installer must outlive Spark even after a managed agent ran.
    pub fn spawn_outside_spark_job(command: &mut Command) -> io::Result<Child> {
        join_spark_job()?;
        command.creation_flags(CREATE_BREAKAWAY_FROM_JOB).spawn()
    }

    fn active(job: &OwnedHandle) -> bool {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the job is borrowed and the output buffer matches the class.
        if unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        } == 0
        {
            // Closing a possibly live job would kill its processes.
            tracing::warn!("Could not query child job: {}", io::Error::last_os_error());
            return true;
        }
        info.ActiveProcesses != 0
    }

    fn assign_and_resume(job: &OwnedHandle, child: &Child) -> io::Result<OwnedHandle> {
        let leader = child.as_handle().try_clone_to_owned()?;
        // SAFETY: the child owns both handles. Only resume its primary
        // thread once all descendants will inherit this job.
        unsafe {
            if AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) == 0
                || ResumeThread(child.main_thread_handle().as_raw_handle()) == u32::MAX
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(leader)
    }

    pub(super) fn spawn(mut command: Command) -> io::Result<Child> {
        join_spark_job()?;
        let job = create_job(0)?;
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()?;
        let leader = match assign_and_resume(&job, &child) {
            Ok(leader) => leader,
            Err(error) => {
                if let Err(cleanup) = child.kill().and_then(|()| child.wait()) {
                    tracing::warn!("Could not stop suspended child {}: {cleanup}", child.id());
                }
                return Err(error);
            }
        };
        let mut jobs = JOBS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Normal exits need no explicit stop. Prune empty jobs on each launch.
        jobs.retain(|_, (job, _)| active(job));
        jobs.insert(child.id(), (job, leader));
        Ok(child)
    }

    pub(super) fn terminate(pid: u32) -> bool {
        let entry = JOBS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&pid);
        let Some((job, _leader)) = entry else {
            return false;
        };
        // SAFETY: we own the job until return. Closing it also kills any
        // remaining processes if explicit termination fails.
        if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
            tracing::warn!(
                "Could not terminate job for {pid}: {}",
                io::Error::last_os_error()
            );
        }
        true
    }

    #[test]
    fn the_next_launch_prunes_a_job_that_exited_normally() {
        let launch = || {
            let mut command = Command::new("cmd.exe");
            command.args(["/d", "/c", "exit 0"]);
            spawn(command).unwrap()
        };
        let mut first = launch();
        assert!(first.wait().unwrap().success());
        assert!(launch().wait().unwrap().success());
        assert!(!JOBS.lock().unwrap().contains_key(&first.id()));
    }
}

/// Stops the whole group, including any tools left behind by the agent.
pub fn terminate_process_group(process_group_id: u32, mut child: Option<&mut Child>) {
    #[cfg(unix)]
    {
        use rustix::process::{kill_process_group, test_kill_process_group, Pid, Signal};

        let Some(pid) = Pid::from_raw(process_group_id as i32) else {
            return;
        };
        let _ = kill_process_group(pid, Signal::TERM);
        let deadline = Instant::now() + TERMINATION_GRACE_PERIOD;
        while Instant::now() < deadline {
            let _ = child.as_deref_mut().and_then(|child| child.try_wait().ok());
            if test_kill_process_group(pid).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if test_kill_process_group(pid).is_ok() {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }

    #[cfg(windows)]
    {
        if windows_jobs::terminate(process_group_id) {
            if let Some(child) = child {
                let _ = child.wait();
            }
            return;
        }
        let _ = spark_common::background_command("taskkill")
            .arg("/PID")
            .arg(process_group_id.to_string())
            .arg("/T")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + TERMINATION_GRACE_PERIOD;
        while Instant::now() < deadline {
            if let Some(child) = child.as_deref_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = spark_common::background_command("taskkill")
            .arg("/PID")
            .arg(process_group_id.to_string())
            .arg("/T")
            .arg("/F")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(child) = child.as_deref_mut() {
            let _ = child.wait();
        }
    }
}

/// `name` as a launch finds it: an explicit path (absolute, or with a
/// separator) as given if it is a file, else the first match on
/// `path_override` (else Spark's own `PATH`). A name with an extension is
/// matched as written. On Windows a bare name tries, in `PATHEXT`'s order,
/// each extension a launch can run, then `.exe`, which a launch always tries,
/// if `PATHEXT` omits it, then the name itself only if it is an image, so a
/// `rg.cmd` shim wins over a native `rg` beside it, and neither an
/// extensionless script, such as one a WSL npm install writes, nor an npm
/// `.ps1` shim hides a later runnable match.
pub fn find_executable_on_path(
    name: &str,
    path_override: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let path_var = path_override
        .map(std::ffi::OsStr::to_os_string)
        .or_else(|| env::var_os("PATH"));
    find_executable_in_directories(name, path_var.iter().flat_map(env::split_paths))
}

/// [`find_executable_on_path`] over `directories` in order, each taken whole.
pub fn find_executable_in_directories(
    name: &str,
    directories: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    let pathext = cfg!(windows).then(own_pathext);
    find_executable_in(name, directories, pathext.as_deref())
}

/// Windows' `PATHEXT` where none is set.
const DEFAULT_PATHEXT: &str = ".EXE;.BAT;.CMD";

/// Spark's own `PATHEXT`, else Windows' default.
pub(crate) fn own_pathext() -> std::ffi::OsString {
    env::var_os("PATHEXT").unwrap_or_else(|| DEFAULT_PATHEXT.into())
}

/// The file `command`'s program names as its child finds it, by only the
/// `PATH` and `PATHEXT` `command` sets, whose whole environment its caller
/// sets after `env_clear`: an explicit path from the child's directory, else
/// the first match on `PATH`, whose relative entries resolve from that
/// directory too, as does an empty one elsewhere than Windows. Nothing the
/// child does not receive, such as Spark's own `PATH`, is searched.
pub(crate) fn child_program(command: &Command) -> Option<PathBuf> {
    let child_var = |name: &str| {
        command
            .get_envs()
            .filter(|(key, _)| key.to_str().is_some_and(|key| names_var(key, name)))
            .last()
            .and_then(|(_, value)| value)
            .map(std::ffi::OsStr::to_os_string)
    };
    let path = child_var("PATH");
    let pathext =
        cfg!(windows).then(|| child_var("PATHEXT").unwrap_or_else(|| DEFAULT_PATHEXT.into()));
    let directory = command.get_current_dir().unwrap_or(Path::new(""));
    let program = Path::new(command.get_program());
    let program = if program.components().count() > 1 {
        directory.join(program)
    } else {
        program.to_path_buf()
    };
    find_executable_in(
        program.to_str()?,
        path.iter()
            .flat_map(|path| path_directories(path))
            .map(|entry| directory.join(entry)),
        pathext.as_deref(),
    )
}

/// `path`'s entries, each taken whole, as a launch searches them: Windows
/// searches no empty entry, which elsewhere names the launch's own directory.
pub(crate) fn path_directories(path: &std::ffi::OsStr) -> impl Iterator<Item = PathBuf> + '_ {
    env::split_paths(path).filter(|entry| !(cfg!(windows) && entry.as_os_str().is_empty()))
}

/// `program` as a launch should name it. On Windows, where launching a bare
/// name tries only `.exe`, the match [`find_executable_on_path`] finds, such
/// as an npm `.cmd` shim. Elsewhere, and when nothing matches, `program` as
/// given: the system's own search resolves relative `PATH` entries from the
/// child's directory and skips files it cannot run, and a failure names
/// `program`.
pub fn launch_program(program: PathBuf) -> PathBuf {
    if cfg!(windows) {
        if let Some(found) = program
            .to_str()
            .and_then(|name| find_executable_on_path(name, None))
        {
            return found;
        }
    }
    program
}

/// [`find_executable_in_directories`] with `pathext` given, `None` outside
/// Windows.
fn find_executable_in(
    name: &str,
    directories: impl IntoIterator<Item = PathBuf>,
    pathext: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() || candidate.components().count() > 1 {
        let launched = launched(candidate.to_path_buf());
        return is_executable(&launched).then_some(launched);
    }
    let bare = pathext.is_some() && candidate.extension().is_none();
    let pathext = pathext
        .filter(|_| bare)
        .map(std::ffi::OsStr::to_string_lossy)
        .unwrap_or_default();
    // A launch runs an image or, through cmd.exe, a batch file; other
    // extensions, such as an npm `.ps1` shim's, cannot start. It always tries
    // `.exe`, so that follows when `PATHEXT` omits it.
    let extensions = pathext.split(';').collect::<Vec<_>>();
    let exe =
        (bare && !extensions.iter().any(|e| e.eq_ignore_ascii_case(".exe"))).then_some(".exe");
    let names = extensions
        .into_iter()
        .filter(|extension| {
            [".com", ".exe", ".bat", ".cmd"]
                .iter()
                .any(|runnable| extension.eq_ignore_ascii_case(runnable))
        })
        .chain(exe)
        .map(|extension| format!("{name}{extension}"))
        .chain([name.to_string()])
        .collect::<Vec<_>>();
    // Windows searches no empty entry; elsewhere one names the launch's own
    // directory.
    directories
        .into_iter()
        .filter(|directory| !(cfg!(windows) && directory.as_os_str().is_empty()))
        .find_map(|directory| {
            names
                .iter()
                .map(|name| directory.join(name))
                .find(|file| {
                    is_executable(file) && (!bare || file.extension().is_some() || is_image(file))
                })
                .map(launched)
        })
}

/// Whether `path` begins as a Windows image does, with `MZ`: the only
/// extensionless file a Windows launch can start, unlike a script such as one
/// a WSL npm install writes.
fn is_image(path: &Path) -> bool {
    let mut magic = [0; 2];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && magic == *b"MZ"
}

/// The file a launch of the path `program` runs. For any path not ending in
/// `.exe`, Rust's Windows launcher runs `program` with `.exe` appended when
/// that exists, and there is no way to launch `program` past it: so
/// `C:\tools\agent` runs `agent.exe`, and an `agent.cmd` beside an
/// `agent.cmd.exe` runs the latter. Elsewhere `program` itself.
pub(crate) fn launched(program: PathBuf) -> PathBuf {
    if cfg!(windows)
        && !program
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        let mut exe = program.clone().into_os_string();
        exe.push(".exe");
        if Path::new(&exe).is_file() {
            return exe.into();
        }
    }
    program
}

/// Whether `path` is a file a launch can run: elsewhere than Windows, one
/// with an execute bit, as the system's own search requires.
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.ends_with("_API_KEY")
        || upper.ends_with("_SECRET")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_PASSWORD")
        || upper.ends_with("_CREDENTIAL")
}

fn is_core_env_key(key: &str) -> bool {
    const CORE_KEYS: &[&str] = &[
        "APPDATA",
        "CARGO_HOME",
        "CLASSPATH",
        "COMPUTERNAME",
        "COMSPEC",
        "CONDA_PREFIX",
        "DYLD_LIBRARY_PATH",
        "GOBIN",
        "GOCACHE",
        "GOMODCACHE",
        "GOPATH",
        "GRADLE_HOME",
        "HOME",
        "HOMEDRIVE",
        "HOMEPATH",
        "JAVA_HOME",
        "LANG",
        "LD_LIBRARY_PATH",
        "LOCALAPPDATA",
        "LOGNAME",
        "MANPATH",
        "NUMBER_OF_PROCESSORS",
        "NVM_DIR",
        "NODE_PATH",
        "OLDPWD",
        "OS",
        "PATH",
        "PATHEXT",
        "PNPM_HOME",
        "PKG_CONFIG_PATH",
        "PROCESSOR_ARCHITECTURE",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PSMODULEPATH",
        "PYTHONHOME",
        "PYTHONPATH",
        "PWD",
        "RUSTUP_HOME",
        "SDKMAN_DIR",
        "SHELL",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "TEMP",
        "TERM",
        "TMP",
        "TMPDIR",
        "USER",
        "USERNAME",
        "USERPROFILE",
        "UV_CACHE_DIR",
        "UV_TOOL_DIR",
        "VIRTUAL_ENV",
        "WINDIR",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "YARN_CACHE_FOLDER",
    ];
    let upper = key.to_ascii_uppercase();
    CORE_KEYS.contains(&upper.as_str())
        || upper.ends_with("_PATH")
        || upper.ends_with("_HOME")
        || upper.ends_with("_DIR")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_dirs_skip_blank_home_values() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), OsString::from(value)))
                .collect::<BTreeMap<_, _>>()
        };
        let runtime = |home: &str, agent: &str| {
            PathBuf::from(home)
                .join(".spark")
                .join("runtime")
                .join(agent)
        };
        let profile = vars(&[("HOME", "   "), ("USERPROFILE", r"C:\Users\alice")]);
        assert_eq!(
            spark_runtime_dir(&profile, "codex"),
            runtime(r"C:\Users\alice", "codex")
        );
        let drive = vars(&[
            ("SPARK_HOME", " "),
            ("HOME", "\t"),
            ("USERPROFILE", "  "),
            ("HOMEDRIVE", "D:"),
            ("HOMEPATH", r"\Users\builder"),
        ]);
        assert_eq!(
            spark_runtime_dir(&drive, "claude"),
            runtime(r"D:\Users\builder", "claude")
        );
        let blank = vars(&[
            ("HOME", " "),
            ("USERPROFILE", " "),
            ("HOMEDRIVE", " "),
            ("HOMEPATH", r"\Users\builder"),
        ]);
        assert_eq!(spark_runtime_dir(&blank, "codex"), runtime("", "codex"));
        let spark = vars(&[("SPARK_HOME", "/srv/spark"), ("HOME", "/home/alice")]);
        assert_eq!(
            spark_runtime_dir(&spark, "codex"),
            PathBuf::from("/srv/spark/runtime/codex")
        );
    }

    /// An empty file a launch can run, with an execute bit outside Windows.
    fn executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
        #[cfg(unix)]
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_pathext_shim_wins_over_an_extensionless_script() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (first, second) = (temp.path().join("first"), temp.path().join("second"));
        let shadow = temp.path().join("shadow");
        for file in [
            shadow.join("rg"),
            shadow.join("native"),
            second.join("native"),
            first.join("rg"),
            first.join("rg.ps1"),
            first.join("rg.cmd"),
            second.join("rg.exe"),
            second.join("tool.cmd"),
            second.join("tool.cmd.exe"),
        ] {
            executable(&file);
        }
        for image in [first.join("rg"), second.join("native")] {
            fs::write(image, "MZ").unwrap();
        }
        let path = env::join_paths([temp.path(), &shadow, &first, &second]).unwrap();
        let pathext = |pathext| Some(std::ffi::OsStr::new(pathext));
        let windows = pathext(".com;.exe;.ps1;.bat;.cmd");
        let find = |name: &str, pathext| find_executable_in(name, env::split_paths(&path), pathext);

        assert_eq!(find("rg", windows), Some(first.join("rg.cmd")));
        assert_eq!(find("rg", None), Some(shadow.join("rg")));
        assert_eq!(find("native", windows), Some(second.join("native")));
        assert_eq!(find("native", None), Some(shadow.join("native")));
        assert_eq!(find("rg.exe", windows), Some(second.join("rg.exe")));
        let tool = if cfg!(windows) {
            "tool.cmd.exe"
        } else {
            "tool.cmd"
        };
        assert_eq!(find("tool.cmd", pathext(".exe")), Some(second.join(tool)));
        let explicit = second.join("rg.exe");
        assert_eq!(
            find(explicit.to_str().unwrap(), windows),
            Some(explicit.clone())
        );
        assert_eq!(
            find(second.join("rg").to_str().unwrap(), windows),
            cfg!(windows).then_some(explicit)
        );
        assert_eq!(find("first/rg", windows), None);
        assert_eq!(find("src/lib.rs", None).is_some(), cfg!(windows));
    }

    #[test]
    fn child_program_follows_the_child_environment_and_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bin = temp.path().join("bin");
        for file in [
            temp.path().join("agent"),
            bin.join("agent"),
            bin.join("agent.bat"),
            bin.join("agent.cmd"),
        ] {
            executable(&file);
        }

        let mut explicit = Command::new(Path::new("bin").join("agent"));
        explicit.current_dir(temp.path());
        assert_eq!(child_program(&explicit), Some(bin.join("agent")));

        let mut bare = Command::new("agent");
        bare.current_dir(temp.path())
            .env_clear()
            .env("PATH", env::join_paths(["", "bin"]).unwrap())
            .env("Pathext", ".cmd;.bat");
        let found = if cfg!(windows) {
            bin.join("agent.cmd")
        } else {
            temp.path().join("agent")
        };
        assert_eq!(child_program(&bare), Some(found));

        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(find_executable_on_path(shell, None).is_some());
        for name in ["agent", shell] {
            let mut unset = Command::new(name);
            unset.current_dir(temp.path()).env_clear();
            assert_eq!(child_program(&unset), None, "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_file_never_starts_outside_its_unc_directory() {
        let command = |program: &str, directory: &str| {
            let mut command = Command::new(program);
            command.current_dir(directory);
            command
        };
        let error = spawn_process_group(command(r"C:\tools\claude.cmd", r"\\server\share\repo"))
            .unwrap_err();
        assert!(error.to_string().contains("mapped drive letter"), "{error}");
        for (program, directory) in [
            (r"C:\tools\claude.exe", r"\\server\share\repo"),
            (r"C:\tools\claude.cmd", r"C:\repo"),
        ] {
            assert_eq!(batch_directory_error(&command(program, directory)), None);
        }
    }

    #[test]
    fn caller_variables_replace_inherited_ones_in_any_case_only_on_windows() {
        let inherited = || {
            BTreeMap::from([
                ("Path".to_string(), "inherited".to_string()),
                ("HOME".to_string(), "home".to_string()),
                ("äVAR".to_string(), "host".to_string()),
            ])
        };
        let caller = BTreeMap::from([
            ("PATH".to_string(), "caller".to_string()),
            ("ÄVAR".to_string(), "caller".to_string()),
        ]);

        let mut windows = inherited();
        merge_env(&mut windows, caller.clone(), true);
        assert_eq!(
            windows,
            BTreeMap::from([
                ("HOME".to_string(), "home".to_string()),
                ("PATH".to_string(), "caller".to_string()),
                ("ÄVAR".to_string(), "caller".to_string()),
            ])
        );

        let mut unix = inherited();
        merge_env(&mut unix, caller, false);
        assert_eq!(unix.get("Path").map(String::as_str), Some("inherited"));
        assert_eq!(unix.get("PATH").map(String::as_str), Some("caller"));
        assert_eq!(unix.get("äVAR").map(String::as_str), Some("host"));
        assert_eq!(unix.get("ÄVAR").map(String::as_str), Some("caller"));
    }

    #[test]
    fn a_bare_name_finds_its_exe_whatever_pathext_holds() {
        let temp = tempfile::tempdir().expect("tempdir");
        executable(&temp.path().join("claude.exe"));
        assert_eq!(
            find_executable_in(
                "claude",
                [temp.path().to_path_buf()],
                Some(std::ffi::OsStr::new(".CMD"))
            ),
            Some(temp.path().join("claude.exe"))
        );
    }

    #[test]
    fn inherit_core_only_keeps_windows_system_variables() {
        let windows = [
            "APPDATA",
            "COMPUTERNAME",
            "ComSpec",
            "HOMEDRIVE",
            "HOMEPATH",
            "LOCALAPPDATA",
            "NUMBER_OF_PROCESSORS",
            "OS",
            "Path",
            "PATHEXT",
            "PROCESSOR_ARCHITECTURE",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "PSModulePath",
            "SystemDrive",
            "SystemRoot",
            "TEMP",
            "TMP",
            "USERNAME",
            "USERPROFILE",
            "windir",
        ]
        .map(|key| (key.to_string(), format!("{key}-value")));
        assert_eq!(
            inherit(
                windows.clone().into_iter(),
                EnvironmentInheritancePolicy::InheritCoreOnly
            ),
            BTreeMap::from(windows)
        );
    }

    #[test]
    fn inherit_filters_non_core_and_sensitive_variables() {
        let host = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/alice"),
            ("CARGO_HOME", "/home/alice/.cargo"),
            ("CUSTOM_NON_CORE", "drop-me"),
            ("OPENAI_API_KEY", "sk-secret"),
            ("GITHUB_TOKEN", "ghp-secret"),
            ("APP_SECRET", "s3cr3t"),
            ("DB_PASSWORD", "pw"),
            ("CLOUD_CREDENTIAL", "cred"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));

        assert_eq!(
            inherit(
                host.clone().into_iter(),
                EnvironmentInheritancePolicy::InheritCoreOnly,
            ),
            BTreeMap::from([
                ("CARGO_HOME".to_string(), "/home/alice/.cargo".to_string()),
                ("HOME".to_string(), "/home/alice".to_string()),
                ("PATH".to_string(), "/usr/bin".to_string()),
            ])
        );
        assert_eq!(
            inherit(
                host.clone().into_iter(),
                EnvironmentInheritancePolicy::InheritNone,
            ),
            BTreeMap::new()
        );
        assert_eq!(
            inherit(
                host.clone().into_iter(),
                EnvironmentInheritancePolicy::InheritAll,
            ),
            BTreeMap::from(host)
        );
    }

    #[test]
    fn is_cmd_exe_matches_cmd_and_ignores_other_executables() {
        assert!(is_cmd_exe(Path::new("cmd.exe")));
        assert!(is_cmd_exe(Path::new("CMD.EXE")));
        assert!(is_cmd_exe(Path::new("cmd")));
        assert!(is_cmd_exe(Path::new("C:/Windows/System32/cmd.exe")));
        assert!(!is_cmd_exe(Path::new("pwsh.exe")));
        assert!(!is_cmd_exe(Path::new("bash")));
    }
}
