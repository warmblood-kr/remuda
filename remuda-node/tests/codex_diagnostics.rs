#![cfg(unix)]

use std::{
    env, fs,
    io::Write,
    os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixListener,
    },
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn server_fixture() {
    let Some(address) = env::var_os("STUB_SOCKET") else {
        return;
    };
    let mut diagnostics = std::io::stderr().lock();
    for _ in 0..29 {
        writeln!(diagnostics, "{:404}", "401 token_expired SECRET").unwrap();
    }
    symlink("missing", "next").unwrap();
    fs::rename("next", "codex").unwrap();
    if env::var_os("REPLACE_TARGET").is_some() {
        fs::copy("v1", "replacement").unwrap();
        fs::rename("replacement", "v1").unwrap();
    }
    let socket = UnixListener::bind(address).unwrap();
    socket.accept().unwrap();
    diagnostics.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
    fs::write("ready", "").unwrap();
    std::thread::sleep(Duration::from_secs(12));
}

#[test]
fn only_client_output_reaches_terminal() {
    run(false);
}

#[test]
fn replaced_server_binary_prevents_mixed_launch() {
    run(true);
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let stub = dir.path().join("v1");
    fs::write(
        &stub,
        r#"#!/bin/sh
if [ "$1" = app-server ]; then
    export STUB_SOCKET="${3#unix://}"
    exec "$FIXTURE" --exact server_fixture --nocapture
fi
i=0
while [ ! -f ready ] && [ "$i" -lt 100 ]; do /bin/sleep 0.02; i=$((i+1)); done
[ -f ready ] || exit 2
printf '\033[?1049h\033[24;1Hdraft'
printf 'client' >&2
if [ -n "$INTERACTIVE" ]; then
    IFS= read -r line
    printf '\033[2J\033[Hsubmitted:%s' "$line"
    IFS= read -r done
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("v1", dir.path().join("codex")).unwrap();
    dir
}

fn run(replace: bool) {
    let dir = fixture();
    let start = Instant::now();
    let mut command = Command::new(env!("CARGO_BIN_EXE_remuda"));
    if replace {
        command.env("REPLACE_TARGET", "1");
    }
    let result = command
        .args(["_codex_tui", "--status", "status"])
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("REMUDA_ATTENTION_SOCKET")
        .env("TMPDIR", dir.path())
        .env("PATH", dir.path())
        .env("FIXTURE", env::current_exe().unwrap())
        .output()
        .unwrap();
    if replace {
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Codex changed during startup"));
        assert!(result.stdout.is_empty());
        return;
    }
    assert!(result.status.success(), "{:?}", result.status);
    assert_eq!(result.stdout, b"\x1b[?1049h\x1b[24;1Hdraft");
    assert!(result.stderr.ends_with(b"client"));
    assert!(!result.stderr.windows(6).any(|w| w == b"SECRET"));
    assert!(result.stderr.len() < 2048);
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn draft_survives_resize_and_repeated_screen_reads() {
    use remuda::session::pty::PtyAgent;
    use remuda_core::session::agent::{AgentProcess, Size};
    let dir = fixture();
    let mut cmd = portable_pty::CommandBuilder::new(env!("CARGO_BIN_EXE_remuda"));
    cmd.args(["_codex_tui", "--status", "status"]);
    cmd.cwd(dir.path());
    cmd.env_clear();
    for name in ["HOME", "TMPDIR", "PATH", "REMUDA_RUNTIME_DIR"] {
        cmd.env(name, dir.path());
    }
    cmd.env("FIXTURE", env::current_exe().unwrap());
    cmd.env("INTERACTIVE", "1");
    let mut agent = PtyAgent::spawn(cmd, Size::new(80, 24)).unwrap();
    let wait = |agent: &mut PtyAgent, marker: &str| {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let text = agent.screen_text().unwrap();
            assert!(!text.contains("SECRET"));
            if text.contains(marker) {
                break;
            }
            assert!(Instant::now() < until, "missing {marker}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait(&mut agent, "draftclient");
    agent.write(b"example").unwrap();
    wait(&mut agent, "example");
    for cols in [57, 108] {
        agent.resize(Size::new(cols, 24)).unwrap();
        wait(&mut agent, "example");
        assert_eq!(agent.screen_bytes().unwrap(), agent.screen_bytes().unwrap());
    }
    agent.write(b"\r").unwrap();
    wait(&mut agent, "submitted:example");
    agent.terminate().unwrap();
}
