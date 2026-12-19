//! `remuda reload` through real daemons (#713): the running daemon hands its
//! socket, lock and session hosts to a daemon started from the target build,
//! then exits. Clients never see the socket go away. A candidate that fails
//! before it serves is killed, and the old daemon takes everything back.
#![cfg(unix)]

#[path = "daemon_support/reap.rs"]
mod reap;

use remuda::{client, daemon};
use remuda_core::protocol::{Request, Response};
use remuda_core::Size;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(15);

/// A short private root: host socket paths must fit `sun_path`.
struct Root(PathBuf);
impl Root {
    fn new(tag: &str) -> Self {
        let base = if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        };
        let path = PathBuf::from(base).join(format!("rrx-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
    fn socket(&self) -> PathBuf {
        daemon::socket_path_in(&self.0, "s")
    }
    fn lock_pid(&self) -> u32 {
        let mut lock = self.socket().into_os_string();
        lock.push(".lock");
        std::fs::read_to_string(lock)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    fn remuda(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_remuda"))
            .args(["-s", "s"])
            .args(args)
            .env("REMUDA_RUNTIME_DIR", &self.0)
            .env("HOME", &self.0)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("REMUDA_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        reap::kill_processes_under(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);
impl Daemon {
    /// `env` reaches the candidate too: it inherits the daemon's environment.
    fn spawn(root: &Root, hosted: bool, env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_remuda"));
        command.args(["-s", "s", "daemon"]);
        Self::spawn_command(root, hosted, env, command)
    }
    fn spawn_command(
        root: &Root,
        hosted: bool,
        env: &[(&str, &str)],
        mut command: Command,
    ) -> Self {
        command
            .env("REMUDA_RUNTIME_DIR", &root.0)
            .env("HOME", &root.0)
            .env("XDG_STATE_HOME", root.0.join("state"))
            .env("REMUDA_EXPERIMENTAL_SESSION_HOST", "0")
            .env_remove("REMUDA_TEST_RELOAD_FAULT")
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if hosted {
            command.env("REMUDA_EXPERIMENTAL_SESSION_HOST", "1");
        }
        let daemon = Self(command.spawn().unwrap());
        let deadline = Instant::now() + PATIENCE;
        while remuda::connection::ipc::connect(&root.socket()).is_err() {
            assert!(Instant::now() < deadline, "daemon never bound");
            std::thread::sleep(Duration::from_millis(10));
        }
        daemon
    }
    fn exited(&mut self) -> bool {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.success();
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn request(path: &Path, request: &Request) -> Response {
    client::request(path, request).expect("daemon request")
}
fn new_session(path: &Path, name: &str) {
    let made = request(
        path,
        &Request::New {
            name: Some(name.into()),
            command: vec!["/bin/sh".into()],
            size: Size::new(80, 24),
            cwd: Some("/".into()),
            // No history file lands in the root after it is removed.
            env: Some([("HISTFILE".into(), "/dev/null".into())].into()),
        },
    );
    assert_eq!(made, Response::Value(name.into()));
}
fn send_line(path: &Path, name: &str, text: &str) -> Response {
    request(
        path,
        &Request::SendLine {
            name: name.into(),
            text: text.into(),
        },
    )
}
fn wait_for(path: &Path, name: &str, needle: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Response::Screen(screen) = request(path, &Request::Capture { name: name.into() }) {
            if screen.contains(needle) {
                return;
            }
        }
        assert!(Instant::now() < deadline, "{needle:?} never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[test]
fn dedicated_daemon_accepts_cli_requests_and_keeps_a_hosted_session_on_reload() {
    let root = Root::new("dedicated");
    let path = root.socket();
    let binary = env!("CARGO_BIN_EXE_remuda-daemon");
    let mut command = Command::new(binary);
    command
        .args(["--server", "s"])
        .env("XDG_CONFIG_HOME", root.0.join("config"))
        .env("XDG_DATA_HOME", root.0.join("data"));
    let mut original = Daemon::spawn_command(&root, true, &[], command);
    new_session(&path, "one");
    wait_for(&path, "one", "$");
    assert_eq!(
        send_line(&path, "one", "echo DEDICATED-$((3*4))"),
        Response::Ok
    );
    wait_for(&path, "one", "DEDICATED-12");
    let listed = root.remuda(&["ls"]);
    assert!(
        listed.status.success() && text(&listed).0.contains("one"),
        "{listed:?}"
    );

    let check = root.remuda(&["reload", "--check", "--binary", binary]);
    assert!(
        check.status.success() && text(&check).0.starts_with("ready:"),
        "{check:?}"
    );
    assert_eq!(root.lock_pid(), original.0.id());

    let reload = root.remuda(&["reload", "--binary", binary]);
    assert!(
        reload.status.success() && text(&reload).0.starts_with("reloaded:"),
        "{reload:?}"
    );
    assert!(original.exited());
    assert_ne!(root.lock_pid(), original.0.id());
    wait_for(&path, "one", "DEDICATED-12");
    assert_eq!(
        send_line(&path, "one", "echo DEDICATED-$((5*5))"),
        Response::Ok
    );
    wait_for(&path, "one", "DEDICATED-25");
}

#[test]
fn a_reload_hands_over_every_host_and_no_client_sees_the_socket_go() {
    let root = Root::new("happy");
    let path = root.socket();
    let mut old = Daemon::spawn(&root, true, &[("REMUDA_TEST_RELOAD_READY_MS", "15000")]);
    new_session(&path, "one");
    new_session(&path, "two");
    wait_for(&path, "one", "$");
    assert_eq!(
        send_line(&path, "one", "echo BEFORE-$((3*4))"),
        Response::Ok
    );
    wait_for(&path, "one", "BEFORE-12");
    let old_pid = old.0.id();

    // A client that keeps asking all through the reload.
    let stop = Arc::new(AtomicBool::new(false));
    let asking = {
        let (path, stop) = (path.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            let (mut answered, mut failed) = (0, Vec::new());
            while !stop.load(Ordering::SeqCst) {
                match client::request(&path, &Request::List) {
                    Ok(Response::Sessions(_)) => answered += 1,
                    other => failed.push(format!("{other:?}")),
                }
            }
            (answered, failed)
        })
    };
    std::thread::sleep(Duration::from_millis(100));

    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.starts_with("reloaded: "), "{stdout}");
    assert!(stdout.contains("\ndaemon now "), "{stdout}");
    assert!(
        stdout.contains("\nsessions: all 2 host-backed listed"),
        "{stdout}"
    );
    assert!(stdout.contains("\ninit.lua: loaded"), "{stdout}");
    assert!(old.exited(), "the old daemon did not exit cleanly");

    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    let (answered, failed) = asking.join().unwrap();
    assert!(failed.is_empty(), "{} failed: {failed:?}", failed.len());
    assert!(answered > 0);

    // The candidate serves now: it holds the lock and leads its session.
    let new_pid = root.lock_pid();
    assert_ne!(new_pid, old_pid);
    assert!(alive(new_pid));
    // SAFETY: getsid only reads.
    assert_eq!(unsafe { libc::getsid(new_pid as i32) }, new_pid as i32);
    // Both hosts came along, with their screens.
    wait_for(&path, "one", "BEFORE-12");
    assert_eq!(send_line(&path, "one", "echo AFTER-$((5*5))"), Response::Ok);
    wait_for(&path, "one", "AFTER-25");
    assert_eq!(send_line(&path, "two", "echo TWO-$((1+1))"), Response::Ok);
    wait_for(&path, "two", "TWO-2");
    assert!(path.exists());
}

#[test]
fn a_request_the_old_daemon_accepted_is_still_answered_after_the_handover() {
    let root = Root::new("slow");
    let path = root.socket();
    let mut old = Daemon::spawn(&root, true, &[("REMUDA_TEST_RELOAD_READY_MS", "15000")]);
    new_session(&path, "one");
    // Accepted by the old daemon, answered by its Lua two seconds later.
    let slow = {
        let path = path.clone();
        std::thread::spawn(move || {
            client::request(
                &path,
                &Request::Eval {
                    code: "local reply = remuda.pending { timeout = 20 }\n\
                           local s\n\
                           s = remuda.schedule { every = 2, run = function()\n\
                             remuda.cancel(s)\n\
                             reply:resolve(0, 'late', '')\n\
                           end }\n\
                           return reply"
                        .into(),
                    name: None,
                },
            )
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    let answer = slow.join().unwrap();
    assert!(
        matches!(&answer, Ok(Response::CommandResult { exit_code: 0, .. })),
        "{answer:?}"
    );
    assert!(old.exited());
}

#[test]
fn in_process_sessions_block_a_reload_and_nothing_changes() {
    let root = Root::new("legacy");
    let path = root.socket();
    let old = Daemon::spawn(&root, false, &[]);
    new_session(&path, "shell");
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.starts_with("blocked: "), "{stdout}");
    assert_eq!(root.lock_pid(), old.0.id());
    assert_eq!(send_line(&path, "shell", "echo STILL"), Response::Ok);
}

/// The old daemon after a failed handover: same process, holding the lock,
/// driving its hosts again and admitting new host work.
fn still_the_old_daemon(root: &Root, old: &mut Daemon) {
    let path = root.socket();
    assert!(old.0.try_wait().unwrap().is_none(), "the old daemon exited");
    assert_eq!(root.lock_pid(), old.0.id());
    assert_eq!(send_line(&path, "work", "echo BACK-$((6*7))"), Response::Ok);
    wait_for(&path, "work", "BACK-42");
    new_session(&path, "fresh");
    // A candidate is the old daemon's child until it serves, under its verb
    // or, once it re-executed, as `-s s daemon`. Hosts are children too.
    let ps = Command::new("/bin/ps")
        .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "args="])
        .output()
        .unwrap();
    let old_pid = old.0.id().to_string();
    let left: Vec<String> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|line| {
            let mut fields = line.split_whitespace();
            let (_, ppid) = (fields.next(), fields.next());
            let args = fields.collect::<Vec<_>>().join(" ");
            ppid == Some(old_pid.as_str())
                && (args.ends_with(" daemon") || args.contains("_reload-candidate"))
        })
        .map(str::to_owned)
        .collect();
    assert!(left.is_empty(), "candidate left running: {left:?}");
}

#[test]
fn a_candidate_that_dies_after_claiming_the_hosts_is_rolled_back() {
    let root = Root::new("dies");
    let path = root.socket();
    let mut old = Daemon::spawn(
        &root,
        true,
        &[
            ("REMUDA_TEST_RELOAD_READY_MS", "15000"),
            ("REMUDA_TEST_RELOAD_FAULT", "exit-before-serving"),
        ],
    );
    new_session(&path, "work");
    wait_for(&path, "work", "$");
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("reload failed and was rolled back; this daemon still serves"),
        "{stderr}"
    );
    assert!(
        stderr.contains("candidate exited before its serving"),
        "{stderr}"
    );
    still_the_old_daemon(&root, &mut old);
}

#[test]
fn a_candidate_that_hangs_after_take_is_killed_at_its_deadline_and_rolled_back() {
    let root = Root::new("hangs");
    let path = root.socket();
    let mut old = Daemon::spawn(
        &root,
        true,
        &[
            ("REMUDA_TEST_RELOAD_READY_MS", "5000"),
            ("REMUDA_TEST_RELOAD_FAULT", "hang-before-serving"),
        ],
    );
    new_session(&path, "work");
    wait_for(&path, "work", "$");
    let started = Instant::now();
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("candidate sent no serving in time"),
        "{stderr}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    still_the_old_daemon(&root, &mut old);
}

/// The post-check runs on the new daemon after the old one is gone. An
/// `init.lua` edited into a broken state since the old daemon started fails
/// it: the reload went through, and the CLI says what broke.
#[test]
fn the_post_check_reports_an_init_lua_the_new_daemon_could_not_load() {
    let root = Root::new("initlua");
    let path = root.socket();
    let config = root.0.join("config");
    std::fs::create_dir_all(config.join("remuda")).unwrap();
    let init = config.join("remuda").join("init.lua");
    std::fs::write(&init, "post_check_marker = 'old'\n").unwrap();
    let config_home = config.to_string_lossy().into_owned();
    let mut old = Daemon::spawn(
        &root,
        true,
        &[
            ("REMUDA_TEST_RELOAD_READY_MS", "15000"),
            ("XDG_CONFIG_HOME", config_home.as_str()),
        ],
    );
    new_session(&path, "one");
    // The old daemon loaded it: the path is the one the daemon reads.
    let deadline = Instant::now() + PATIENCE;
    loop {
        let marker = client::request(
            &path,
            &Request::Eval {
                code: "return tostring(post_check_marker)".into(),
                name: None,
            },
        );
        if matches!(&marker, Ok(Response::Value(v)) if v == "old") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "init.lua never loaded: {marker:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(&init, "error('broken since the old daemon started')\n").unwrap();

    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.starts_with("reloaded: "), "{stdout}");
    assert!(
        stdout.contains("\nsessions: all 1 host-backed listed"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\ninit.lua failed in the new daemon: ")
            && stdout.contains("broken since the old daemon started"),
        "{stdout}"
    );
    assert!(stderr.contains("the reload went through"), "{stderr}");
    let deadline = Instant::now() + PATIENCE;
    while !old.exited() {
        assert!(Instant::now() < deadline, "the old daemon never exited");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(send_line(&path, "one", "echo STILL-$((2*4))"), Response::Ok);
    wait_for(&path, "one", "STILL-8");
}

/// An `init.lua` that already failed in the old daemon fails the same way in
/// the new one: the reload made nothing worse, so it is reported, not failed.
#[test]
fn an_init_lua_broken_before_the_reload_does_not_fail_it() {
    let root = Root::new("initold");
    let path = root.socket();
    let config = root.0.join("config");
    std::fs::create_dir_all(config.join("remuda")).unwrap();
    std::fs::write(
        config.join("remuda").join("init.lua"),
        "error('broken all along')\n",
    )
    .unwrap();
    let config_home = config.to_string_lossy().into_owned();
    let _old = Daemon::spawn(
        &root,
        true,
        &[
            ("REMUDA_TEST_RELOAD_READY_MS", "15000"),
            ("XDG_CONFIG_HOME", config_home.as_str()),
        ],
    );
    new_session(&path, "one");
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("\ninit.lua failed, as it did before the reload: ")
            && stdout.contains("broken all along"),
        "{stdout}"
    );
}

/// A mod can say "not now": its `daemon_reload_ready` reason blocks both
/// `reload --check` and `reload`. A mod without the field never blocks.
#[test]
fn a_busy_mod_blocks_a_reload_until_it_says_ready() {
    let root = Root::new("busy");
    let path = root.socket();
    let data = root.0.join("data");
    for (name, ready) in [
        (
            "launcher",
            "daemon_reload_ready = function(state) if state.busy then return 'launching a task' end end,",
        ),
        ("plain", ""),
    ] {
        let dir = data.join("remuda/mods").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!("name = \"{name}\"\nentry = \"packages/{name}/init.lua\"\napi = \"remuda-lua-v1\"\nlifecycle = \"remuda-module-v1\"\n"),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("packages").join(name)).unwrap();
        std::fs::write(
            dir.join("packages").join(name).join("init.lua"),
            format!(
                "return {{ api = 'remuda-module-v1', state_version = 1,\n  initialize = function() return {{}} end,\n  start = function(state) remuda['{name}_state'] = state end,\n  {ready}\n}}\n"
            ),
        )
        .unwrap();
    }
    let data_env = data.to_string_lossy().into_owned();
    let candidate = Path::new(env!("CARGO_BIN_EXE_remuda-daemon"));
    let entered = root.0.join("entered");
    let resume = root.0.join("continue");
    let wrapper = staged_candidate_wrapper(&root);
    let mut old = Daemon::spawn(
        &root,
        true,
        &[
            ("XDG_DATA_HOME", data_env.as_str()),
            ("REMUDA_TEST_CANDIDATE_ENTERED", entered.to_str().unwrap()),
            ("REMUDA_TEST_CANDIDATE_CONTINUE", resume.to_str().unwrap()),
            ("REMUDA_TEST_CANDIDATE_BINARY", candidate.to_str().unwrap()),
        ],
    );
    let eval = |code: &str| {
        request(
            &path,
            &Request::Eval {
                code: code.into(),
                name: None,
            },
        )
    };
    assert_eq!(
        eval("remuda.exec('launcher'); remuda.exec('plain'); remuda.launcher_state.busy = true; return 'up'"),
        Response::Value("up".into())
    );

    let out = root.remuda(&["reload", "--check"]);
    let (stdout, stderr) = text(&out);
    assert!(stdout.starts_with("blocked: "), "{stdout}{stderr}");
    assert!(
        stdout.contains("\nblocker: mod launcher: launching a task"),
        "{stdout}"
    );
    assert!(!stdout.contains("plain"), "{stdout}");
    let guarded = request(
        &path,
        &Request::ReloadQuiescent {
            binary: candidate.to_str().unwrap().into(),
            check: true,
        },
    );
    assert!(
        matches!(guarded, Response::Value(ref report) if
        report.contains("mod launcher: launching a task")
            && report.contains("mod plain: does not declare daemon_reload_ready")),
        "{guarded:?}"
    );
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("mod launcher: launching a task"),
        "{stdout}"
    );
    assert_eq!(root.lock_pid(), old.0.id());

    eval("remuda.launcher_state.busy = false");
    let answer = release_candidate_after(&path, wrapper, &entered, &resume, || {
        eval("remuda.launcher_state.busy = true");
    });
    assert!(
        matches!(answer, Response::Value(ref report) if
        report.starts_with("blocked:") && report.contains("mod launcher: launching a task")),
        "{answer:?}"
    );
    assert_eq!(root.lock_pid(), old.0.id());

    eval("remuda.launcher_state.busy = false");
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.starts_with("reloaded: "), "{stdout}");
    assert!(old.exited(), "the old daemon did not exit cleanly");
}

#[test]
fn guarded_reload_keeps_serving_after_rollback_and_retires_on_success() {
    for (label, fault) in [
        ("guarded-failure", "exit-before-serving"),
        ("guarded-success", ""),
    ] {
        let root = Root::new(label);
        let path = root.socket();
        let data = root.0.join("data");
        let config = root.0.join("config");
        let mut old = Daemon::spawn(
            &root,
            true,
            &[
                ("XDG_CONFIG_HOME", config.to_str().unwrap()),
                ("XDG_DATA_HOME", data.to_str().unwrap()),
                ("REMUDA_TEST_RELOAD_FAULT", fault),
            ],
        );
        new_session(&path, "one");
        assert_eq!(send_line(&path, "one", "echo BEFORE-GUARDED"), Response::Ok);
        wait_for(&path, "one", "BEFORE-GUARDED");
        let exec = |code: &str| {
            request(
                &path,
                &Request::Eval {
                    code: code.into(),
                    name: None,
                },
            )
        };
        assert_eq!(
            exec("reload_probe = 'old image'; return reload_probe"),
            Response::Value("old image".into())
        );

        let binary = env!("CARGO_BIN_EXE_remuda-daemon").to_string();
        let ready = request(
            &path,
            &Request::ReloadQuiescent {
                binary: binary.clone(),
                check: true,
            },
        );
        assert!(
            matches!(ready, Response::Value(ref text) if text.starts_with("ready: ")),
            "{ready:?}"
        );
        assert_eq!(
            exec("return reload_probe"),
            Response::Value("old image".into())
        );

        let outcome = request(
            &path,
            &Request::ReloadQuiescent {
                binary,
                check: false,
            },
        );
        if fault.is_empty() {
            assert!(
                matches!(outcome, Response::Value(ref text) if text.starts_with("reloaded: ")),
                "{outcome:?}"
            );
            assert!(old.exited());
            assert_ne!(root.lock_pid(), old.0.id());
        } else {
            assert!(
                matches!(outcome, Response::Error(ref text) if text.contains("rolled back")),
                "{outcome:?}"
            );
            assert_eq!(root.lock_pid(), old.0.id());
            assert_eq!(
                exec("return reload_probe"),
                Response::Value("old image".into())
            );
        }
        assert_eq!(send_line(&path, "one", "echo AFTER-GUARDED"), Response::Ok);
        wait_for(&path, "one", "AFTER-GUARDED");
    }
}

fn release_candidate_after(
    path: &Path,
    wrapper: PathBuf,
    entered: &Path,
    resume: &Path,
    before_ready: impl FnOnce(),
) -> Response {
    let paused = {
        let path = path.to_owned();
        std::thread::spawn(move || {
            request(
                &path,
                &Request::Reload {
                    binary: wrapper.to_str().unwrap().into(),
                    check: false,
                },
            )
        })
    };
    let deadline = Instant::now() + PATIENCE;
    while !entered.exists() {
        assert!(Instant::now() < deadline, "candidate wrapper did not enter");
        std::thread::sleep(Duration::from_millis(10));
    }
    before_ready();
    std::fs::write(resume, "").unwrap();
    paused.join().unwrap()
}

fn staged_candidate_wrapper(root: &Root) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let wrapper = root.0.join("candidate");
    std::fs::write(
        &wrapper,
        r#"#!/bin/sh
: > "$REMUDA_TEST_CANDIDATE_ENTERED"
while [ ! -e "$REMUDA_TEST_CANDIDATE_CONTINUE" ]; do sleep 0.02; done
exec "$REMUDA_TEST_CANDIDATE_BINARY" "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    wrapper
}

/// After the handover the old daemon ends what a clean stop ends: a deferred
/// reply still waiting is told to ask again, and the processes its Lua
/// started are killed, not left beside the new daemon's.
#[test]
fn the_old_daemon_ends_its_pending_replies_and_lua_processes_like_a_stop() {
    let root = Root::new("ends");
    let path = root.socket();
    let mut old = Daemon::spawn(&root, true, &[("REMUDA_TEST_RELOAD_READY_MS", "15000")]);
    new_session(&path, "one");
    let pid_file = root.0.join("proc.pid");
    let started = client::request(
        &path,
        &Request::Eval {
            code: format!(
                "remuda.process{{argv = {{'/bin/sh', '-c', 'echo $$ > {}; exec sleep 300'}}}}",
                pid_file.display()
            ),
            name: None,
        },
    );
    assert!(matches!(started, Ok(Response::Value(_))), "{started:?}");
    let deadline = Instant::now() + PATIENCE;
    let child: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "the Lua process never started");
        std::thread::sleep(Duration::from_millis(20));
    };
    // Never resolved: only the old daemon's exit can answer it.
    let waiting = {
        let path = path.clone();
        std::thread::spawn(move || {
            client::request(
                &path,
                &Request::Eval {
                    code: "return remuda.pending { timeout = 120 }".into(),
                    name: None,
                },
            )
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    let answer = waiting.join().unwrap();
    assert!(
        format!("{answer:?}").contains("daemon reloaded into a new build"),
        "{answer:?}"
    );
    let deadline = Instant::now() + PATIENCE;
    while !old.exited() {
        assert!(Instant::now() < deadline, "the old daemon never exited");
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: kill with signal 0 only checks whether the pid exists.
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;
    let deadline = Instant::now() + PATIENCE;
    while alive(child) {
        assert!(
            Instant::now() < deadline,
            "the old daemon's Lua process {child} outlived it"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The session lives on with the new daemon.
    assert_eq!(send_line(&path, "one", "echo AFTER-$((3*3))"), Response::Ok);
    wait_for(&path, "one", "AFTER-9");
}

#[test]
fn mcp_effect_admitted_before_daemon_reload_returns_unknown_without_replay() {
    use serde_json::{json, Value};
    use std::io::Write;

    let root = Root::new("mcp-effect");
    let path = root.socket();
    let mut old = Daemon::spawn(&root, true, &[]);
    new_session(&path, "one");
    let receipt = root.0.join("effect");
    let code = format!(
        "local file = assert(io.open({receipt:?}, 'a')); file:write('effect'); file:close(); \
         return remuda.pending {{ timeout = 120 }}"
    );
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_remuda"))
        .args(["-s", "s", "mcp"])
        .env("REMUDA_RUNTIME_DIR", &root.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        bridge.stdin.take().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","id":41,"method":"tools/call",
            "params":{"name":"run_script","arguments":{"code":code}}}),
    )
    .unwrap();
    let until = Instant::now() + PATIENCE;
    while std::fs::read_to_string(&receipt).ok().as_deref() != Some("effect") {
        assert!(Instant::now() < until, "MCP effect was never admitted");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Drain the old image's current turn after the effect is written. The
    // MCP call is now waiting for final settlement when cutover begins.
    assert!(matches!(
        request(
            &path,
            &Request::Eval {
                code: "return true".into(),
                name: None
            }
        ),
        Response::Value(_)
    ));
    let reload = root.remuda(&["reload"]);
    assert!(reload.status.success(), "{:?}", text(&reload));
    let output = bridge.wait_with_output().unwrap();
    assert!(output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout).expect("one MCP reply");
    assert_eq!(reply["id"], 41);
    assert_eq!(
        reply["result"]["structuredContent"]["delivery"],
        "uncertain"
    );
    assert!(reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("daemon reloaded into a new build"));
    assert!(old.exited());
    assert_eq!(
        send_line(&path, "one", "echo MCP-RELOAD-STILL-LIVE"),
        Response::Ok
    );
    wait_for(&path, "one", "MCP-RELOAD-STILL-LIVE");
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "effect");
}

/// `remuda.daemon.reloaded_from()` names the daemon this one took over
/// from, so a mod can tell a reload from a fresh start.
#[test]
fn the_new_daemon_names_the_daemon_it_took_over_from() {
    let root = Root::new("from");
    let path = root.socket();
    let mut old = Daemon::spawn(&root, true, &[]);
    let ask = |path: &Path| {
        request(
            path,
            &Request::Eval {
                code: "return tostring(remuda.daemon.reloaded_from())".into(),
                name: None,
            },
        )
    };
    assert_eq!(ask(&path), Response::Value("nil".into()));
    let old_pid = old.0.id();

    let out = root.remuda(&["reload"]);
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(old.exited(), "the old daemon did not exit cleanly");
    assert_ne!(root.lock_pid(), old_pid);
    assert_eq!(ask(&path), Response::Value(old_pid.to_string()));
}

#[test]
fn reload_reports_when_butler_was_not_reactivated() {
    let root = Root::new("butler");
    let path = root.socket();
    let data = root.0.join("data");
    let module = data.join("remuda/mods/butler");
    let lua = module.join("packages/butler");
    std::fs::create_dir_all(&lua).unwrap();
    std::fs::write(
        module.join("extension.toml"),
        "name = \"butler\"\nversion = \"1.2.3\"\nentry = \"packages/butler/init.lua\"\napi = \"remuda-lua-v1\"\nlifecycle = \"remuda-module-v1\"\n",
    )
    .unwrap();
    std::fs::write(
        lua.join("init.lua"),
        "return {api='remuda-module-v1', state_version=1, initialize=function() return {} end, start=function() end}",
    )
    .unwrap();
    let mut old = Daemon::spawn(&root, true, &[("XDG_DATA_HOME", data.to_str().unwrap())]);
    assert_eq!(
        request(
            &path,
            &Request::Eval {
                code: "remuda.exec('butler'); return remuda._module_running_version('butler')"
                    .into(),
                name: None,
            },
        ),
        Response::Value("1.2.3".into())
    );
    new_session(&path, "work");

    let out = root.remuda(&["reload"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("Butler was running 1.2.3 before reload and is now inactive"),
        "{stdout}"
    );
    assert!(old.exited());
    assert_eq!(send_line(&path, "work", "echo STILL"), Response::Ok);
    wait_for(&path, "work", "STILL");
}

#[test]
fn old_daemon_retires_when_reload_requester_leaves_before_the_reply() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let root = Root::new("lost-ack");
    let path = root.socket();
    let mut original = Daemon::spawn(&root, true, &[]);
    new_session(&path, "worker");
    send_line(&path, "worker", "echo LIVE-$((6*7))");
    wait_for(&path, "worker", "LIVE-42");

    let mut client = UnixStream::connect(&path).unwrap();
    serde_json::to_writer(
        &mut client,
        &Request::Reload {
            binary: env!("CARGO_BIN_EXE_remuda-daemon").into(),
            check: false,
        },
    )
    .unwrap();
    client.write_all(b"\n").unwrap();
    drop(client);

    assert!(original.exited(), "old daemon kept running after handoff");
    assert_ne!(root.lock_pid(), original.0.id());
    wait_for(&path, "worker", "LIVE-42");
}
