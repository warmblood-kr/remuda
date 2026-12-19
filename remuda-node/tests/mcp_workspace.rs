//! The MCP workspace is another front door to the same daemon and Drive.
#![cfg(unix)]

#[path = "daemon_support/hosts.rs"]
mod hosts;

use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

struct TestWorkspace {
    root: TempDir,
    daemon: Option<Child>,
}

impl TestWorkspace {
    fn new() -> Self {
        let base = if Path::new("/private/tmp").is_dir() {
            PathBuf::from("/private/tmp")
        } else {
            std::env::temp_dir()
        };
        let root = tempfile::Builder::new()
            .prefix("rmws-")
            .tempdir_in(base)
            .unwrap();
        for folder in ["run", "data", "state", "config", "cache"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let mut workspace = Self { root, daemon: None };
        let daemon = workspace
            .command()
            .arg("daemon")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        workspace.daemon = Some(daemon);
        let deadline = Instant::now() + Duration::from_secs(10);
        let socket = workspace.root.path().join("run/remuda/workspace.sock");
        while remuda::connection::ipc::connect(&socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "test daemon did not start at {socket:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let init = workspace
            .command()
            .args(["cluster", "init", "--no-listen"])
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        workspace
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_remuda"));
        command
            .args(["-s", "workspace"])
            .current_dir(self.root.path())
            .env_remove("REMUDA_SESSION_CAPABILITY");
        for (key, folder) in [
            ("REMUDA_RUNTIME_DIR", "run"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            command.env(key, self.root.path().join(folder));
        }
        command.env("REMUDA_NO_UPDATE_CHECK", "1");
        command
    }

    fn profile(&self, access: &str) -> PathBuf {
        let path = self.root.path().join(format!("{access}.json"));
        fs::write(
            &path,
            json!({
                "access": access, "sessions": ["probe"], "drive_root": "published",
                "launch": {"echo": ["/bin/cat"]},
            })
            .to_string(),
        )
        .unwrap();
        path
    }

    fn ask(&self, profile: &Path, method: &str, params: Value) -> Value {
        let mut child = self
            .command()
            .args(["mcp", "--workspace"])
            .arg(profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
            })
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn call(&self, profile: &Path, name: &str, arguments: Value) -> Value {
        self.ask(
            profile,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )["result"]
            .clone()
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let _ = self.command().args(["stop", "-f"]).output();
            let _ = daemon.kill();
            let _ = daemon.wait();
            hosts::stop_hosts_under(self.root.path());
        }
    }
}

#[test]
fn profiles_share_workspace_state_and_only_write_can_change_it() {
    let fixture = TestWorkspace::new();
    let read = fixture.profile("read");
    let write = fixture.profile("write");
    let read_tools = fixture.ask(&read, "tools/list", json!({}));
    let descriptors = read_tools["result"]["tools"].as_array().unwrap();
    assert_eq!(descriptors.len(), 6);
    assert!(descriptors
        .iter()
        .all(|tool| tool["annotations"]["readOnlyHint"] == true));
    assert_eq!(
        fixture.ask(&write, "tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        10
    );

    let start = json!({"name": "probe", "launch": "echo"});
    assert_eq!(
        fixture.call(&read, "workspace_session_start", start.clone())["isError"],
        true
    );
    assert_eq!(
        fixture.call(
            &write,
            "workspace_session_start",
            json!({"name": "probe", "launch": "unknown"})
        )["isError"],
        true
    );
    let started = fixture.call(&write, "workspace_session_start", start);
    let instance_id = started["structuredContent"]["instance_id"]
        .as_str()
        .unwrap();
    let sessions = fixture.call(&read, "workspace_sessions", json!({}));
    assert_eq!(
        sessions["structuredContent"]["sessions"][0]["instance_id"],
        instance_id
    );
    let target = json!({"session": "probe", "instance_id": instance_id});
    assert_eq!(
        fixture.call(&read, "workspace_terminal_read", target.clone())["structuredContent"]
            ["instance_id"],
        instance_id
    );
    let line = json!({
        "target": target, "text": "workspace_input_test",
        "request_id": "12345678900000000000000000000000",
    });
    assert_eq!(
        fixture.call(&read, "workspace_terminal_send", line.clone())["isError"],
        true
    );
    assert_eq!(
        fixture.call(&write, "workspace_terminal_send", line.clone())["structuredContent"]
            ["duplicate"],
        false
    );
    assert_eq!(
        fixture.call(&write, "workspace_terminal_send", line)["structuredContent"]["duplicate"],
        true
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = fixture.call(&read, "workspace_terminal_read", target.clone());
        if snapshot["structuredContent"]["screen"]
            .as_str()
            .is_some_and(|screen| screen.contains("workspace_input_test"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "terminal input did not reach the PTY"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let stale = json!({"session": "probe", "instance_id": "stale-instance"});
    assert_eq!(
        fixture.call(&read, "workspace_terminal_read", stale)["isError"],
        true
    );

    drive_round_trip(&fixture, &read, &write);
}

fn drive_round_trip(fixture: &TestWorkspace, read: &Path, write: &Path) {
    let document = json!({"uri": "remuda:///published/pilot.md", "text": "# Workspace report\n"});
    assert_eq!(
        fixture.call(read, "workspace_drive_write", document.clone())["isError"],
        true
    );
    assert_eq!(
        fixture.call(write, "workspace_drive_write", document.clone())["structuredContent"]
            ["stored"],
        true
    );
    assert_eq!(
        fixture.call(write, "workspace_drive_write", document)["isError"],
        true
    );
    let entries = fixture.call(read, "workspace_drive_list", json!({}));
    assert_eq!(
        entries["structuredContent"]["entries"][0]["uri"],
        "remuda:///published/pilot.md"
    );
    let read_back = fixture.call(
        read,
        "workspace_drive_read",
        json!({"uri": "remuda:///published/pilot.md"}),
    );
    assert_eq!(
        read_back["structuredContent"]["text"],
        "# Workspace report\n"
    );
    assert_eq!(
        fixture.call(
            read,
            "workspace_drive_read",
            json!({"uri": "remuda:///published-extra/pilot.md"})
        )["isError"],
        true
    );
}
