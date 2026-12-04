use super::*;
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::symlink,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn directory(root: &TempDir, name: &str) -> PathBuf {
    let path = root.path().join(name);
    fs::create_dir(&path).unwrap();
    path.canonicalize().unwrap()
}

async fn execute(command: &str, cwd: &Path, access: Access<'_>) -> Output {
    run(
        command.into(),
        cwd.into(),
        access,
        CancellationToken::new(),
        CancellationToken::new(),
        Command::spawn,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn bash_returns_workdir_output_and_nonzero_exit() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let out = execute("pwd; printf problem >&2; exit 17", &project, Access::Full).await;
    assert_eq!(out.stdout.trim_end(), project.to_str().unwrap());
    assert_eq!(out.stderr, "problem");
    assert_eq!(out.exit_code, Some(17));
    assert!(!out.timed_out && !out.truncated);
}

#[tokio::test]
async fn restricted_bash_enforces_multiple_roots_and_symlinks_in_child_processes() {
    let root = tempfile::tempdir().unwrap();
    let skill = directory(&root, "my \"quoted\" skill");
    let project = directory(&root, "project");
    let unrelated = directory(&root, "unrelated");
    fs::write(skill.join("template"), "template").unwrap();
    fs::write(unrelated.join("private"), "private").unwrap();
    symlink(&unrelated, project.join("elsewhere")).unwrap();
    let scopes = [
        DirectoryAccess {
            path: skill,
            write: false,
        },
        DirectoryAccess {
            path: project.clone(),
            write: true,
        },
    ];
    let out = execute(
        r#"/bin/cat ../my\ \"quoted\"\ skill/template || exit 11
           printf updated > report || exit 12
           (printf changed > ../my\ \"quoted\"\ skill/template) 2>/dev/null && exit 13
           /bin/bash -c '/bin/cat elsewhere/private' 2>/dev/null && exit 14
           (printf created > elsewhere/created) 2>/dev/null && exit 15
           exit 0"#,
        &project,
        Access::Restricted {
            directories: &scopes,
            network: false,
        },
    )
    .await;
    assert_eq!(out.exit_code, Some(0), "{}", out.stderr);
    assert!(out.stdout.contains("template"));
    assert!(!out.stdout.contains("private"));
    assert_eq!(
        fs::read_to_string(project.join("report")).unwrap(),
        "updated"
    );
    assert_eq!(
        fs::read_to_string(scopes[0].path.join("template")).unwrap(),
        "template"
    );
    assert!(!unrelated.join("created").exists());
}

#[tokio::test]
async fn restricted_bash_only_connects_to_tcp_when_allowed() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let command = format!("printf deskmon > /dev/tcp/127.0.0.1/{port}");
    let denied = execute(
        &command,
        &project,
        Access::Restricted {
            directories: &[],
            network: false,
        },
    )
    .await;
    assert_ne!(denied.exit_code, Some(0));
    let allowed = execute(
        &command,
        &project,
        Access::Restricted {
            directories: &[],
            network: true,
        },
    )
    .await;
    assert_eq!(allowed.exit_code, Some(0), "{}", allowed.stderr);
    listener.set_nonblocking(true).unwrap();
    let (mut conn, _) = listener.accept().unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut body = String::new();
    std::io::Read::read_to_string(&mut conn, &mut body).unwrap();
    assert_eq!(body, "deskmon");
}

#[tokio::test]
async fn restricted_bash_can_read_git_status_with_a_readonly_worktree() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "repo");
    let initialized = execute("/usr/bin/git init --quiet", &project, Access::Full).await;
    assert_eq!(initialized.exit_code, Some(0), "{}", initialized.stderr);
    fs::write(project.join("workflow.md"), "deskmon").unwrap();
    let scopes = [DirectoryAccess {
        path: project.clone(),
        write: false,
    }];
    let out = execute(
        "/usr/bin/git status --short",
        &project,
        Access::Restricted {
            directories: &scopes,
            network: false,
        },
    )
    .await;
    assert_eq!(out.exit_code, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "?? workflow.md\n");
}

#[tokio::test]
async fn cancelling_bash_kills_waiting_children() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let scope = [DirectoryAccess {
        path: project.clone(),
        write: true,
    }];
    let turn_cancel = CancellationToken::new();
    let cancel = turn_cancel.clone();
    let child_path = project.join("child");
    let signal = thread::spawn(move || {
        let started = Instant::now();
        while !child_path.exists() && started.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        let pid = fs::read_to_string(child_path).unwrap();
        cancel.cancel();
        pid
    });
    let result = run(
        "(/bin/sleep 30; printf leaked > leaked) & printf %s \"$!\" > child; wait".into(),
        project.clone(),
        Access::Restricted {
            directories: &scope,
            network: false,
        },
        turn_cancel,
        CancellationToken::new(),
        Command::spawn,
    )
    .await;
    assert!(result.unwrap_err().contains("取消"));
    let pid: libc::pid_t = signal.join().unwrap().parse().unwrap();
    let started = Instant::now();
    while unsafe { libc::kill(pid, 0) } == 0 && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    assert!(!project.join("leaked").exists());
}

#[tokio::test]
async fn bash_drains_large_output_from_both_streams_and_limits_results() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let out = execute(
        "printf prefix; /usr/bin/yes line | /usr/bin/head -n 50000; printf err-prefix >&2; /usr/bin/yes error | /usr/bin/head -n 50000 >&2",
        &project,
        Access::Full,
    )
    .await;
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout.starts_with("prefix"));
    assert!(out.stderr.starts_with("err-prefix"));
    assert!(out.truncated);
    assert!(out.stdout.len() <= OUTPUT_LIMIT && out.stderr.len() <= OUTPUT_LIMIT);
}

#[tokio::test]
async fn restricted_bash_prefers_the_most_specific_scope_for_writes() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let protected = project.join("protected");
    let output = protected.join("output");
    fs::create_dir_all(&output).unwrap();
    fs::write(protected.join("input"), "original").unwrap();
    let scopes = [
        DirectoryAccess {
            path: output.clone(),
            write: true,
        },
        DirectoryAccess {
            path: project.clone(),
            write: true,
        },
        DirectoryAccess {
            path: protected.clone(),
            write: false,
        },
    ];
    let out = execute(
        r#"printf allowed > log || exit 11
           (printf blocked > protected/input) 2>/dev/null && exit 12
           printf allowed > protected/output/log || exit 13"#,
        &project,
        Access::Restricted {
            directories: &scopes,
            network: false,
        },
    )
    .await;
    assert_eq!(out.exit_code, Some(0), "{}", out.stderr);
    assert_eq!(
        fs::read_to_string(protected.join("input")).unwrap(),
        "original"
    );
    assert_eq!(fs::read_to_string(output.join("log")).unwrap(), "allowed");
}

#[tokio::test]
async fn restricted_bash_runs_installed_homebrew_node() {
    let node = Path::new("/opt/homebrew/bin/node");
    if !node.is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    fs::write(project.join("workflow.cjs"), "console.log('skill output');").unwrap();
    let scopes = [DirectoryAccess {
        path: project.clone(),
        write: false,
    }];
    let out = execute(
        "/opt/homebrew/bin/node workflow.cjs",
        &project,
        Access::Restricted {
            directories: &scopes,
            network: false,
        },
    )
    .await;
    assert_eq!(out.exit_code, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "skill output\n");
}

#[tokio::test]
async fn sandbox_rechecks_canonical_workdir_and_permission_before_spawn() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let elsewhere = directory(&root, "elsewhere");
    fs::remove_dir(&project).unwrap();
    symlink(&elsewhere, &project).unwrap();
    let cmd = "printf started > started";
    let changed = run(
        cmd.into(),
        project,
        Access::Full,
        CancellationToken::new(),
        CancellationToken::new(),
        Command::spawn,
    )
    .await;
    assert!(changed.unwrap_err().contains("工作目录已改变"));
    let permission = CancellationToken::new();
    permission.cancel();
    let revoked = run(
        cmd.into(),
        elsewhere.clone(),
        Access::Full,
        CancellationToken::new(),
        permission,
        Command::spawn,
    )
    .await;
    assert!(revoked.unwrap_err().contains("授权已撤销"));
    assert!(!elsewhere.join("started").exists());
}

#[test]
fn timeout_returns_partial_output_and_terminates_job_control_groups() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let started = Instant::now();
    let out = run_blocking(
        "set -m; (/bin/sleep 30; printf leaked > leaked) & printf %s \"$!\"; wait",
        &project,
        Access::Full,
        &CancellationToken::new(),
        &CancellationToken::new(),
        Duration::from_millis(500),
        Command::spawn,
    )
    .unwrap();
    assert!(out.timed_out);
    assert_eq!(out.signal, Some(libc::SIGKILL));
    assert!(started.elapsed() < Duration::from_secs(2));
    let pid: libc::pid_t = out.stdout.parse().unwrap();
    let started = Instant::now();
    while unsafe { libc::kill(pid, 0) } == 0 && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    assert!(!project.join("leaked").exists());
}

#[tokio::test]
async fn refusing_the_guarded_launch_does_not_start_bash() {
    let root = tempfile::tempdir().unwrap();
    let project = directory(&root, "project");
    let refused = run(
        "printf started > started".into(),
        project.clone(),
        Access::Full,
        CancellationToken::new(),
        CancellationToken::new(),
        |_| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "启动前已撤销授权",
            ))
        },
    )
    .await;
    assert!(refused.unwrap_err().contains("启动前已撤销授权"));
    assert!(!project.join("started").exists());
}
