#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[path = "daemon_support/spawn.rs"]
mod spawn;
use spawn::Daemon;

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_remuda"))
        .args(["-s", "s"])
        .args(args)
        .env("REMUDA_RUNTIME_DIR", dir)
        .env("HOME", dir.join("home"))
        .env("REMUDA_NO_UPDATE_CHECK", "1")
        .output()
        .expect("run remuda")
}

#[test]
fn run_without_a_terminal_does_not_start_a_daemon_or_create_a_session() {
    let dir = std::env::temp_dir().join(format!("remuda-run-tty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create private runtime directory");
    let command = ["run", "-n", "tty-required", "--", "sh"];

    for args in [["run", "--help"], ["run", "-n"]] {
        let output = run(&dir, &args);
        assert_eq!(output.status.success(), args[1] == "--help", "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("interactive stdin"));
    }
    let output = run(&dir, &command);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("No session created."));
    assert!(!remuda::daemon::socket_path_in(&dir, "s").exists());

    let daemon = Daemon::spawn(&dir);
    let output = run(&dir, &command);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("No session created."));
    let sessions = run(&dir, &["ls", "--json"]);
    assert!(sessions.status.success(), "{sessions:?}");
    assert_eq!(sessions.stdout, b"[]\n");
    drop(daemon);
    std::fs::remove_dir_all(&dir).expect("remove private runtime directory");
}

#[test]
fn resize_command_updates_session_and_rejects_bad_requests() {
    let dir = std::env::temp_dir().join(format!("remuda-cli-resize-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create private runtime directory");
    let daemon = Daemon::spawn(&dir);
    let created = run(&dir, &["-e", "remuda.session.new('resize-cli', {'sh'})"]);
    assert!(created.status.success(), "create session: {created:?}");

    let resized = run(&dir, &["resize", "resize-cli", "97", "33"]);
    assert!(resized.status.success(), "resize: {resized:?}");
    let dimensions = run(&dir, &["-e", "for _,s in ipairs(remuda.ls()) do if s.name == 'resize-cli' then assert(s.cols == 97 and s.rows == 33) end end"]);
    assert!(dimensions.status.success(), "dimensions: {dimensions:?}");

    let narrow = run(&dir, &["resize", "resize-cli", "30", "24"]);
    assert!(narrow.status.success(), "narrow resize: {narrow:?}");
    let dimensions = run(&dir, &["-e", "for _,s in ipairs(remuda.ls()) do if s.name == 'resize-cli' then assert(s.cols == 30 and s.rows == 24) end end"]);
    assert!(
        dimensions.status.success(),
        "narrow dimensions: {dimensions:?}"
    );

    for args in [
        &["resize", "resize-cli", "19", "24"][..],
        &["resize", "resize-cli", "1001", "24"][..],
        &["resize", "resize-cli", "80", "0"][..],
        &["resize", "resize-cli", "80", "23"][..],
        &["resize", "resize-cli", "80", "501"][..],
        &["resize", "resize-cli", "nope", "24"][..],
        &["resize", "absent", "80", "24"][..],
    ] {
        let output = run(&dir, args);
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
    }
    drop(daemon);
    std::fs::remove_dir_all(&dir).expect("remove private runtime directory");
}
