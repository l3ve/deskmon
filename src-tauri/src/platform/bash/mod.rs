mod seatbelt;
#[cfg(test)]
mod tests;

use serde::Serialize;
use std::{
    env,
    ffi::OsString,
    io::{self, Read},
    mem,
    os::{
        fd::AsRawFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const BASH: &str = "/bin/bash";
const COMMAND_LINE_TOOLS: &str = "/Library/Developer/CommandLineTools";
const OUTPUT_LIMIT: usize = 32 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectoryAccess {
    pub(crate) path: PathBuf,
    pub(crate) write: bool,
}

pub(crate) enum Access<'a> {
    Restricted {
        directories: &'a [DirectoryAccess],
        network: bool,
    },
    Full,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Output {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    signal: Option<i32>,
    truncated: bool,
    timed_out: bool,
}

pub(crate) async fn run(
    command: String,
    cwd: PathBuf,
    access: Access<'_>,
    cancel: CancellationToken,
    permission_cancel: CancellationToken,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child> + Send + 'static,
) -> Result<Output, String> {
    let restricted = match access {
        Access::Restricted {
            directories,
            network,
        } => Some((directories.to_vec(), network)),
        Access::Full => None,
    };
    // The worker observes both tokens even after the caller drops its future.
    tauri::async_runtime::spawn_blocking(move || {
        let access = restricted
            .as_ref()
            .map_or(Access::Full, |(directories, network)| Access::Restricted {
                directories,
                network: *network,
            });
        run_blocking(
            &command,
            &cwd,
            access,
            &cancel,
            &permission_cancel,
            TIMEOUT,
            spawn,
        )
    })
    .await
    .map_err(|_| "Bash 执行任务异常结束".to_owned())?
}

fn run_blocking(
    command: &str,
    cwd: &Path,
    access: Access<'_>,
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
    timeout: Duration,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
) -> Result<Output, String> {
    check_cancelled(cancel, permission_cancel)?;
    verify_directory(cwd, "工作目录")?;
    let scratch = tempfile::Builder::new()
        .prefix("deskmon-bash-")
        .tempdir()
        .map_err(|error| format!("无法创建 Bash 临时目录：{error}"))?;
    let scratch_path = scratch
        .path()
        .canonicalize()
        .map_err(|error| format!("无法定位 Bash 临时目录：{error}"))?;
    let mut process = match access {
        Access::Restricted {
            directories,
            network,
        } => seatbelt::launcher(cwd, &scratch_path, directories, network)?,
        Access::Full => Command::new(BASH),
    };
    let restricted = matches!(access, Access::Restricted { .. });
    process
        .args(["--noprofile", "--norc", "-c", command, "deskmon-bash"])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", search_path()?)
        .env("TMPDIR", &scratch_path)
        .env("LANG", "en_US.UTF-8")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = dirs::home_dir() {
        process.env("HOME", home);
    }
    if restricted {
        process.env("GIT_CONFIG_GLOBAL", "/dev/null");
        if Path::new(COMMAND_LINE_TOOLS).join("usr/bin/git").is_file() {
            process.env("DEVELOPER_DIR", COMMAND_LINE_TOOLS);
        }
    }
    // Each invocation has its own session so job-control groups can be reaped too.
    // setsid is async-signal-safe and is the only work in this pre-exec callback.
    unsafe {
        process.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    check_cancelled(cancel, permission_cancel)?;
    let child = spawn(&mut process).map_err(|error| {
        let target = if restricted { "Bash 沙箱" } else { "Bash" };
        format!("无法启动{target}：{error}")
    })?;
    let out = monitor(child, cancel, permission_cancel, timeout)?;
    if restricted && out.exit_code != Some(0) && out.stderr.starts_with("sandbox-exec:") {
        return Err(format!("无法应用 Bash 沙箱：{}", out.stderr.trim_end()));
    }
    Ok(out)
}

fn check_cancelled(
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
) -> Result<(), String> {
    if permission_cancel.is_cancelled() {
        return Err("Bash 授权已撤销".into());
    }
    if cancel.is_cancelled() {
        return Err("Bash 命令已取消".into());
    }
    Ok(())
}

fn verify_directory(path: &Path, label: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{label}必须是绝对路径"));
    }
    let actual = path
        .canonicalize()
        .map_err(|error| format!("无法读取{label}「{}」：{error}", path.display()))?;
    if !actual.is_dir() {
        return Err(format!("{label}不是目录：{}", path.display()));
    }
    if actual != path {
        return Err(format!("{label}已改变：{}", path.display()));
    }
    Ok(())
}

fn search_path() -> Result<OsString, String> {
    let mut paths = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/usr/sbin"),
        PathBuf::from("/sbin"),
    ];
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".cargo/bin"));
    }
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path).filter(|entry| entry.is_absolute()));
    }
    env::join_paths(paths).map_err(|error| format!("无法准备 Bash 的 PATH：{error}"))
}

fn monitor(
    child: Child,
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
    timeout: Duration,
) -> Result<Output, String> {
    let mut child = ManagedChild(Some(child));
    let mut stdout = Capture::new(child.process().stdout.take())?;
    let mut stderr = Capture::new(child.process().stderr.take())?;
    let started = Instant::now();

    let timed_out = loop {
        check_cancelled(cancel, permission_cancel)?;
        if child.exited().map_err(process_error)? {
            break false;
        }
        if started.elapsed() >= timeout {
            break true;
        }
        let has_data =
            stdout.drain().map_err(process_error)? | stderr.drain().map_err(process_error)?;
        if !has_data {
            thread::sleep(POLL_INTERVAL);
        }
    };

    let status = child.stop().map_err(process_error)?;
    // One read batch covers the remaining pipe buffer. A detached writer
    // cannot keep the Deskmon worker blocked on either pipe.
    stdout.drain().map_err(process_error)?;
    stderr.drain().map_err(process_error)?;
    let truncated = stdout.truncated || stderr.truncated;
    Ok(Output {
        stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
        exit_code: status.code(),
        signal: status.signal(),
        truncated,
        timed_out,
    })
}

fn process_error(error: io::Error) -> String {
    format!("Bash 进程异常：{error}")
}

struct ManagedChild(Option<Child>);

impl ManagedChild {
    fn process(&mut self) -> &mut Child {
        self.0.as_mut().expect("active Bash process")
    }

    fn exited(&mut self) -> io::Result<bool> {
        let id = self.process().id();
        // WNOWAIT retains the session leader PID until the remaining jobs have
        // been stopped, so a reused PID cannot identify another session.
        let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(error)
        }
    }

    fn stop(&mut self) -> io::Result<ExitStatus> {
        let mut child = self.0.take().expect("active Bash process");
        terminate_session(child.id() as libc::pid_t);
        child.wait()
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.stop();
        }
    }
}

fn terminate_session(leader: libc::pid_t) {
    unsafe { libc::kill(-leader, libc::SIGKILL) };
    // Bash job control may put child jobs into separate groups within our session.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return;
    }
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = pids.len() * mem::size_of::<libc::pid_t>();
    let used = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes as libc::c_int) };
    for pid in pids.into_iter().take(used.max(0) as usize) {
        if pid > 0 && pid != leader && unsafe { libc::getsid(pid) } == leader {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

struct Capture<T> {
    pipe: Option<T>,
    bytes: Vec<u8>,
    truncated: bool,
}

impl<T: AsRawFd + Read> Capture<T> {
    fn new(pipe: Option<T>) -> Result<Self, String> {
        if let Some(pipe) = &pipe {
            let fd = pipe.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags == -1
                || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
            {
                return Err(process_error(io::Error::last_os_error()));
            }
        }
        Ok(Self {
            pipe,
            bytes: Vec::new(),
            truncated: false,
        })
    }

    fn drain(&mut self) -> io::Result<bool> {
        let Some(pipe) = self.pipe.as_mut() else {
            return Ok(false);
        };
        let mut buffer = [0; 8192];
        let mut progress = false;
        // Bound each batch so large output cannot delay cancel or time checks.
        for _ in 0..16 {
            match pipe.read(&mut buffer) {
                Ok(0) => {
                    self.pipe = None;
                    break;
                }
                Ok(count) => {
                    let keep = count.min(OUTPUT_LIMIT - self.bytes.len());
                    self.bytes.extend_from_slice(&buffer[..keep]);
                    self.truncated |= keep < count;
                    progress = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(progress)
    }
}
