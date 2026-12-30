//! The MCP workspace is another front door to the same daemon and Drive.
#![cfg(unix)]

#[path = "daemon_support/hosts.rs"]
mod hosts;

use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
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
    fn isolated() -> Self {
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
        Self { root, daemon: None }
    }

    fn new() -> Self {
        let mut workspace = Self::isolated();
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
    let mut empty = line.clone();
    empty["text"] = json!("");
    assert_eq!(
        fixture.call(&write, "workspace_terminal_send", empty)["isError"],
        true
    );
    for duplicate in [false, true] {
        let result = fixture.call(&write, "workspace_terminal_send", line.clone());
        let receipt = &result["structuredContent"];
        assert_eq!(receipt["applied"], true);
        assert_eq!(receipt["duplicate"], duplicate);
        assert_eq!(receipt["submission"], "unconfirmed");
        assert_eq!(receipt["request_id"], line["request_id"]);
    }
    let mut changed = line.clone();
    changed["text"] = json!("different");
    assert_eq!(
        fixture.call(&write, "workspace_terminal_send", changed)["isError"],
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

fn fixture_publisher(fixture: &TestWorkspace) -> PathBuf {
    let adapter = fixture.root.path().join("test-publisher");
    fs::write(
        &adapter,
        r#"#!/bin/sh
[ "$1" = "--publish-config" ] && [ "$3" = "--remuda" ] && [ "$5" = "--daemon" ] || exit 2
exec "$4" -s "$6" mcp --workspace "$2"
"#,
    )
    .unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    adapter
}

/// Use the public launcher with a local adapter fixture launching the real
/// native workspace process. The HTTP/OAuth hop remains a separate check.
#[test]
fn publication_applies_policy_to_catalog_and_dispatch() {
    let fixture = TestWorkspace::isolated();
    let read = fixture.profile("read");
    let write = fixture.profile("write");
    let adapter = fixture_publisher(&fixture);

    let invoke = |profile: &Path, flags: &[&str], method: &str, params: Value| {
        let mut child = fixture
            .command()
            .args(["cluster", "publish", "mcp", "--config"])
            .arg(profile)
            .arg("--adapter")
            .arg(&adapter)
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let line = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        // Bad policy can exit before reading; assert on status/stderr instead.
        let _ = writeln!(child.stdin.take().unwrap(), "{line}");
        child.wait_with_output().unwrap()
    };

    let list = |profile: &Path, flags: &[&str]| -> Vec<Value> {
        let output = invoke(profile, flags, "tools/list", json!({}));
        assert!(output.status.success(), "{:?}", output);
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        reply["result"]["tools"].as_array().unwrap().clone()
    };
    let named = |tools: &[Value], name: &str| -> Option<Value> {
        tools.iter().find(|tool| tool["name"] == name).cloned()
    };

    let flags = [
        "--allow-published-tools",
        "--deny-tools",
        "workspace_terminal_send,workspace_nodes",
    ];
    let ordinary = list(&write, &[]);
    let owner = list(&write, &flags);
    let reader = list(&read, &flags);
    let deny_only = list(&write, &["--deny-tools", "workspace_terminal_send"]);
    let all = list(&write, &["--allow-published-tools"]);
    assert_eq!(all.len(), ordinary.len());
    assert!(named(&deny_only, "workspace_terminal_send").is_none());
    assert_eq!(
        named(&deny_only, "workspace_conversation_send").unwrap()["_meta"]
            ["remuda/controlRequired"],
        true
    );

    let mail = "workspace_conversation_send";
    assert_eq!(
        named(&ordinary, mail).unwrap()["_meta"]["remuda/controlRequired"],
        true
    );
    let mail = named(&owner, mail).unwrap();
    assert_eq!(mail["_meta"]["remuda/controlRequired"], false);
    assert_eq!(mail["annotations"]["readOnlyHint"], false);
    assert_eq!(mail["annotations"]["destructiveHint"], true);
    assert!(named(&reader, "workspace_conversation_send").is_none());
    assert!(named(&reader, "workspace_nodes").is_none());
    assert!(named(&owner, "workspace_nodes").is_none());
    assert!(named(&owner, "workspace_terminal_send").is_none());
    assert_eq!(
        named(&reader, "workspace_sessions"),
        named(&owner, "workspace_sessions")
    );

    let start = json!({"name":"workspace_session_start",
        "arguments":{"name":"probe","launch":"echo"}});
    let attempt = invoke(&read, &flags, "tools/call", start);
    let reply: Value = serde_json::from_slice(&attempt.stdout).unwrap();
    assert_eq!(reply["result"]["isError"], true);
    assert!(reply
        .to_string()
        .contains("tool is outside this workspace profile"));

    for name in ["workspace_terminal_send", "workspace_nodes"] {
        let output = invoke(
            &write,
            &flags,
            "tools/call",
            json!({"name":name,"arguments":{}}),
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply
            .to_string()
            .contains("tool is outside this workspace profile"));
    }
    for (name, error) in [
        ("workspace_typo", "unknown workspace tool"),
        (
            "workspace_sessions",
            "required by the publisher readiness check",
        ),
    ] {
        let output = invoke(&write, &["--deny-tools", name], "tools/list", json!({}));
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(error));
    }
}
