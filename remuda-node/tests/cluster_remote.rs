#![cfg(unix)]
#![allow(clippy::disallowed_types)]

// Each attempt is a read-only capture. A missing marker may mean the session
// was registered before its shell produced output.
fn wait_for_marker(mut capture: impl FnMut() -> bool, timeout: Duration, pause: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if capture() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(pause.min(remaining));
    }
}

#[test]
fn marker_poll_retries_and_stops_at_deadline() {
    let mut calls = 0;
    assert!(wait_for_marker(
        || {
            calls += 1;
            calls == 3
        },
        Duration::from_secs(1),
        Duration::ZERO
    ));
    assert_eq!(calls, 3);
    let mut calls = 0;
    assert!(!wait_for_marker(
        || {
            calls += 1;
            false
        },
        Duration::ZERO,
        Duration::ZERO
    ));
    assert_eq!(calls, 1);
}

fn gui_preview(
    gui: &std::ffi::OsStr,
    node: &Node,
    kind: &str,
    fp: &str,
    id: &str,
) -> std::process::Output {
    let mut child = Command::new(gui)
        .args(["--internal-preview-worker", kind, fp, "proof", id])
        .env("XDG_STATE_HOME", &node.state)
        .env("XDG_CONFIG_HOME", node.root.join("config"))
        .env("XDG_DATA_HOME", node.root.join("data"))
        .env("REMUDA_RUNTIME_DIR", &node.runtime)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(12);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("preview timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn wait_for_session_output(gui: &std::ffi::OsStr, server: &Node, instance: &str) {
    assert!(
        wait_for_marker(
            || {
                let output = gui_preview(gui, server, "local", "", instance);
                assert!(output.status.success(), "local preview failed: {output:?}");
                let text: String = serde_json::from_slice(&output.stdout).unwrap();
                text.contains("PREVIEW_MARKER")
            },
            Duration::from_secs(10),
            Duration::from_millis(50),
        ),
        "session output did not appear"
    );
}

fn exercise_gui_input(gui: &std::ffi::OsStr, node: &Node, kind: &str, fp: &str, instance: &str) {
    let mut child = Command::new(gui)
        .args(["--internal-input-worker", kind, fp, "proof", instance])
        .env("XDG_STATE_HOME", &node.state)
        .env("XDG_CONFIG_HOME", node.root.join("config"))
        .env("XDG_DATA_HOME", node.root.join("data"))
        .env("REMUDA_RUNTIME_DIR", &node.runtime)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut ready = [0; b"remuda-input-v1\n".len()];
    output.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"remuda-input-v1\n");
    for suffix in ["one", "two"] {
        let text = format!("{kind}-{suffix}\r");
        input.write_all(&(text.len() as u32).to_be_bytes()).unwrap();
        input.write_all(text.as_bytes()).unwrap();
        input.flush().unwrap();
        let mut ack = [0];
        output.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [1]);
    }
    drop(input);
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("input helper did not exit after parent pipe closed");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.wait().unwrap().success());
}

fn exercise_gui_bridge(node: &Node, kind: &str, fp: &str, instance: &str) {
    let program =
        std::env::var_os("REMUDA_GUI_BRIDGE_ACCEPTANCE_BIN").expect("set bridge acceptance binary");
    let mut child = Command::new(program)
        .args([kind, fp, instance])
        .env("XDG_STATE_HOME", &node.state)
        .env("XDG_CONFIG_HOME", node.root.join("config"))
        .env("XDG_DATA_HOME", node.root.join("data"))
        .env("REMUDA_RUNTIME_DIR", &node.runtime)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(25);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("bridge acceptance timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "bridge acceptance failed: {output:?}"
    );
}

fn check_gui_inputs(
    gui: &std::ffi::OsStr,
    server: &Node,
    client: &Node,
    socket: &Path,
    instance: &str,
) {
    for (node, kind, fp) in [
        (server, "local", String::new()),
        (client, "peer", server.fingerprint()),
    ] {
        exercise_gui_input(gui, node, kind, &fp, instance);
        exercise_gui_bridge(node, kind, &fp, instance);
    }
    wait_for(
        "GUI input markers",
        Duration::from_secs(10),
        || matches!(remuda::connection::local::request(socket, &Request::Capture { name: "proof".into() }), Ok(Response::Screen(text)) if text.contains("INPUT:local-one") && text.contains("INPUT:local-two") && text.contains("INPUT:peer-one") && text.contains("INPUT:peer-two") && text.contains("INPUT:bridge-local-one") && text.contains("INPUT:bridge-local-two") && text.contains("INPUT:bridge-peer-one") && text.contains("INPUT:bridge-peer-two") && !text.contains("bridge-wrong") && !text.contains("bridge-retry")),
    );
    exercise_gui_bridge(server, "line-local", "", instance);
    exercise_gui_bridge(client, "line-peer", &server.fingerprint(), instance);
    wait_for("GUI composed lines", Duration::from_secs(10), || {
        let Ok(Response::Screen(text)) = remuda::connection::local::request(
            socket,
            &Request::Capture {
                name: "proof".into(),
            },
        ) else {
            return false;
        };
        let text = text.replace('\n', "");
        ["line-local", "line-peer"].into_iter().all(|kind| {
            ["one", "two"]
                .into_iter()
                .all(|line| text.matches(&format!("INPUT:bridge-{kind}-{line}")).count() == 1)
        }) && !text.contains("bridge-wrong")
            && !text.contains("bridge-retry")
    });
}

// Run via remuda-browser/gui/tests/peer_list_acceptance.sh; the GUI binary is built separately.
#[test]
#[ignore = "requires separately built GUI binary; use remuda-browser/gui/tests/peer_list_acceptance.sh"]
fn gui_peer_list_worker_reads_pinned_peer_and_reports_offline() {
    let env = vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())];
    let mut client = Node::start_with_env("gui-client", env.clone());
    client.bounded_inprocess_cleanup = true;
    let mut server = Node::start_with_binary_env_named(
        "gui-server",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        env,
        Some("default"),
    );
    server.bounded_inprocess_cleanup = true;
    admit_pair(&client, &server);
    let listener = Listener::start(&server);
    let path = client.state.join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|row| row.node_fp == server.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    server.start_session("stty -echo; printf PREVIEW_MARKER; while IFS= read -r line; do printf ' INPUT:%s' \"$line\"; done");
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let deadline = Instant::now() + Duration::from_secs(10);
    let instance = loop {
        let found = local_rows(&socket)
            .into_iter()
            .find(|s| s.name == "proof")
            .and_then(|s| s.instance_id);
        if let Some(id) = found {
            break id;
        }
        assert!(Instant::now() < deadline, "session did not appear");
        std::thread::sleep(Duration::from_millis(20));
    };
    let gui = std::env::var_os("REMUDA_GUI_ACCEPTANCE_BIN").expect("set REMUDA_GUI_ACCEPTANCE_BIN");
    let run = |target: &str, stage: &str| {
        let mut child = Command::new(&gui)
            .args(["--internal-peer-worker", target])
            .env("XDG_STATE_HOME", &client.state)
            .env("XDG_CONFIG_HOME", client.root.join("config"))
            .env("XDG_DATA_HOME", client.root.join("data"))
            .env("REMUDA_RUNTIME_DIR", &client.runtime)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(12);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                panic!("GUI worker exceeded deadline during {stage}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait_with_output().unwrap()
    };
    let output = run(&server.fingerprint(), "peer list");
    assert!(output.status.success(), "peer worker failed: {output:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    let proof = rows.iter().find(|row| row["name"] == "proof").unwrap();
    assert_eq!(proof["instance_id"].as_str(), Some(instance.as_str()));
    wait_for_session_output(&gui, &server, &instance);
    check_gui_inputs(&gui, &server, &client, &socket, &instance);
    for (node, kind, fp) in [
        (&server, "local", String::new()),
        (&client, "peer", server.fingerprint()),
    ] {
        let output = gui_preview(&gui, node, kind, &fp, &instance);
        assert!(output.status.success(), "preview failed: {output:?}");
        let text: String = serde_json::from_slice(&output.stdout).unwrap();
        assert!(text.contains("PREVIEW_MARKER"), "missing screen: {text:?}");
        assert!(!gui_preview(&gui, node, kind, &fp, "wrong-instance")
            .status
            .success());
    }
    assert!(!run("not-an-admitted-fingerprint", "invalid fingerprint")
        .status
        .success());
    server.stop_daemon();
    assert!(
        !gui_preview(&gui, &client, "peer", &server.fingerprint(), &instance)
            .status
            .success()
    );
    assert!(
        !run(&server.fingerprint(), "offline peer").status.success(),
        "offline peer appeared current"
    );
}

#[path = "daemon_support/hosts.rs"]
mod hosts;
use remuda::cluster::identity::encoding;
use remuda::cluster::membership::addressing::ResolvedTarget;
use remuda::cluster::membership::registry::AuthorizedNode;
use remuda::cluster::membership::registry::NodeState;
use remuda::cluster::membership::registry::Registry;
use remuda::cluster::remote::{ClientTimeouts, ClusterClient};
use remuda::cluster_remote::{
    ClusterRemoteTransport, RemotePoller, RemoteSource, RemoteState, RemoteTarget,
};
use remuda::platform::clock::SystemWallClock;
use remuda_core::protocol::{Request, Response};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Node {
    root: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    name: String,
    public: Vec<u8>,
    private: Vec<u8>,
    daemon: Child,
    binary: PathBuf,
    env: Vec<(String, String)>,
    bounded_inprocess_cleanup: bool,
}

impl Node {
    fn start(label: &str) -> Self {
        Self::start_with_binary_env(
            label,
            PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
            Vec::new(),
        )
    }

    fn start_with_env(label: &str, env: Vec<(String, String)>) -> Self {
        Self::start_with_binary_env(label, PathBuf::from(env!("CARGO_BIN_EXE_remuda")), env)
    }

    fn start_with_binary(label: &str, binary: PathBuf) -> Self {
        Self::start_with_binary_env(label, binary, Vec::new())
    }

    fn start_with_binary_env(label: &str, binary: PathBuf, env: Vec<(String, String)>) -> Self {
        Self::start_with_binary_env_named(label, binary, env, None)
    }

    fn start_with_binary_env_named(
        label: &str,
        binary: PathBuf,
        env: Vec<(String, String)>,
        server_name: Option<&str>,
    ) -> Self {
        Self::start_fixture(label, binary, env, server_name, true)
    }

    fn start_fixture(
        label: &str,
        binary: PathBuf,
        env: Vec<(String, String)>,
        server_name: Option<&str>,
        cluster: bool,
    ) -> Self {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        // The default macOS TMPDIR (/var/folders/...) leaves too little of the
        // 104-byte sun_path for runtime/remuda/<node>.sock.
        let temp_root = if cfg!(target_os = "macos") {
            PathBuf::from("/private/tmp")
        } else {
            std::env::temp_dir()
        };
        let root = temp_root.join(format!("rp-{}-{serial}", std::process::id()));
        let runtime = root.join("runtime");
        let state = root.join("state");
        let home = root.join("home");
        for dir in [&runtime, &state, &home] {
            fs::create_dir_all(dir).unwrap();
        }
        let name = server_name
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{label}-{serial}"));
        let daemon = spawn_daemon(&binary, &env, &name, &runtime, &root, &state);
        let mut node = Self {
            root,
            runtime,
            state,
            name,
            public: Vec::new(),
            private: Vec::new(),
            daemon,
            binary,
            env,
            bounded_inprocess_cleanup: false,
        };
        node.wait_ready();
        if !cluster {
            return node;
        }
        let init = node
            .command()
            .args(["cluster", "init", "--no-listen"])
            .output()
            .unwrap();
        assert!(init.status.success(), "cluster init failed: {init:?}");
        let key =
            remuda::cluster::identity::load_keypair_at(&node.state.join("remuda/cluster")).unwrap();
        node.public = key[32..].to_vec();
        node.private = key[..32].to_vec();
        node
    }

    fn fingerprint(&self) -> String {
        encoding::fingerprint(&self.public)
    }

    fn command(&self) -> Command {
        command(
            &self.binary,
            &self.env,
            &self.name,
            &self.runtime,
            &self.root,
            &self.state,
            &self.root.join("home"),
        )
    }

    fn wait_ready(&mut self) {
        let path = remuda::daemon::socket_path_in(&self.runtime, &self.name);
        let deadline = Instant::now() + Duration::from_secs(10);
        while remuda::connection::local::request(&path, &Request::List).is_err() {
            if let Some(status) = self.daemon.try_wait().unwrap() {
                panic!("daemon exited before ready: {status}");
            }
            assert!(Instant::now() < deadline, "daemon did not bind");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn start_session(&self, script: &str) {
        self.start_named_session("proof", script);
    }

    fn start_named_session(&self, name: &str, script: &str) {
        let lua = format!(
            "remuda.new({}, {{'/bin/sh', '-c', {}}})",
            serde_json::to_string(name).unwrap(),
            serde_json::to_string(script).unwrap()
        );
        let start = self.command().args(["-e", &lua]).output().unwrap();
        assert!(start.status.success(), "session start failed: {start:?}");
    }

    fn stop_daemon(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }

    fn restart_daemon(&mut self) {
        self.stop_daemon();
        self.daemon = spawn_daemon(
            &self.binary,
            &self.env,
            &self.name,
            &self.runtime,
            &self.root,
            &self.state,
        );
        self.wait_ready();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        assert!(self.runtime.starts_with(&self.root));
        if self.bounded_inprocess_cleanup {
            if let Ok(mut stop) = self
                .command()
                .args(["stop", "-f"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match stop.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) if Instant::now() >= deadline => {
                            let _ = stop.kill();
                            let _ = stop.wait();
                            break;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            }
        } else {
            let _ = self.command().args(["stop", "-f"]).output();
        }
        self.stop_daemon();
        if !self.bounded_inprocess_cleanup {
            hosts::stop_hosts_under(&self.root);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn spawn_daemon(
    binary: &Path,
    env: &[(String, String)],
    name: &str,
    runtime: &Path,
    root: &Path,
    state: &Path,
) -> Child {
    command(binary, env, name, runtime, root, state, &root.join("home"))
        .args(["daemon"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn command(
    binary: &Path,
    env: &[(String, String)],
    name: &str,
    runtime: &Path,
    root: &Path,
    state: &Path,
    home: &Path,
) -> Command {
    let mut command = Command::new(binary);
    command
        .args(["-s", name])
        .env("REMUDA_RUNTIME_DIR", runtime)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_STATE_HOME", state);
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

struct Listener {
    address: SocketAddr,
}

impl Listener {
    fn start(node: &Node) -> Self {
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let listener = Self { address };
        use remuda::cluster::listener_config::{self, ListenerBind, ListenerConfig};
        listener_config::write_at(
            &node.state.join("remuda/cluster"),
            &ListenerConfig {
                enabled: true,
                bind: ListenerBind::Explicit(listener.address),
                allow_public: false,
            },
        )
        .unwrap();
        let response = remuda::connection::local::request(
            &remuda::daemon::socket_path_in(&node.runtime, &node.name),
            &Request::ClusterListener(remuda_core::protocol::ListenerOp::Reload),
        )
        .unwrap();
        let remuda_core::protocol::Response::ClusterListenerStatus(status) = response else {
            panic!("unexpected listener response: {response:?}");
        };
        assert!(
            matches!(status, remuda_core::protocol::ListenerStatus::On { addr, .. } if addr == listener.address),
            "listener did not bind its configured address: {status:?}"
        );
        listener.wait_ready();
        listener
    }

    fn wait_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match TcpStream::connect(self.address) {
                Ok(stream) => return drop(stream),
                Err(_) => assert!(Instant::now() < deadline, "listener did not bind"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn restart(&self, _node: &Node) {
        self.wait_ready();
    }
}

fn admit_pair(left: &Node, right: &Node) {
    admit_nodes(&[left, right]);
}

fn admit_nodes(nodes: &[&Node]) {
    for node in nodes {
        let registry = Registry {
            authorized_nodes: nodes
                .iter()
                .map(|member| AuthorizedNode {
                    node_fp: member.fingerprint(),
                    static_pubkey: encoding::encode_base64(&member.public),
                    format_major: 1,
                    format_minor: 0,
                    endpoint: None,
                    delivered_by: None,
                    optional_fields: Default::default(),
                    state: NodeState::Admitted,
                    version: 1,
                    by: nodes[0].fingerprint(),
                })
                .collect(),
        };
        fs::write(
            node.state.join("remuda/cluster/authorized_nodes.json"),
            serde_json::to_vec_pretty(&registry).unwrap(),
        )
        .unwrap();
    }
}

fn prove_native_browser_receipt(
    gui: &std::ffi::OsStr,
    args: &[&str],
    fixture: &Path,
    credential: &Path,
    gateway: &Node,
    documents: &[(&str, &str)],
    publish: impl Fn(&str, &str) -> (bool, String),
) {
    use std::os::unix::fs::PermissionsExt;

    struct BrowserProcess(Child);
    impl Drop for BrowserProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let runtime = fixture.join("runtime");
    let home = fixture.join("home");
    let state = fixture.join("state");
    let shim = fixture.join("bin");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&shim).unwrap();
    let ssh = shim.join("ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = 'remuda _browser-workspace' ]; then
        printf '%s\n' workspace > "$REMUDA_FIXTURE_SSH_MODE"
        exec env REMUDA_RUNTIME_DIR="$REMUDA_FIXTURE_GATEWAY_RUNTIME" \
            XDG_CONFIG_HOME="$REMUDA_FIXTURE_GATEWAY_CONFIG" \
            XDG_STATE_HOME="$REMUDA_FIXTURE_GATEWAY_STATE" \
            "$REMUDA_FIXTURE_GATEWAY_BIN" -s "$REMUDA_FIXTURE_GATEWAY_NAME" _browser-workspace
    fi
done
printf '%s\n' legacy > "$REMUDA_FIXTURE_SSH_MODE"
printf 'ISOLATED_BROWSER_TERMINAL\n'
while IFS= read -r line; do printf '%s\n' "$line"; done
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let log = fixture.join("browser.log");
    let ssh_mode = fixture.join("ssh-mode");
    let path =
        std::env::join_paths([shim, PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
    let mut process = BrowserProcess(
        Command::new(gui)
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &home)
            .env("USER", "isolated-fixture")
            .env("XDG_STATE_HOME", &state)
            .env("XDG_CONFIG_HOME", fixture.join("config"))
            .env("XDG_DATA_HOME", fixture.join("data"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("REMUDA_RUNTIME_DIR", &runtime)
            .env("REMUDA_BROWSER_CLIENT", credential)
            .env("REMUDA_FIXTURE_GATEWAY_BIN", &gateway.binary)
            .env("REMUDA_FIXTURE_GATEWAY_NAME", &gateway.name)
            .env("REMUDA_FIXTURE_GATEWAY_RUNTIME", &gateway.runtime)
            .env("REMUDA_FIXTURE_GATEWAY_CONFIG", gateway.root.join("config"))
            .env("REMUDA_FIXTURE_GATEWAY_STATE", &gateway.state)
            .env("REMUDA_FIXTURE_SSH_MODE", &ssh_mode)
            .envs(
                std::env::var_os("REMUDA_DOCUMENT_TRACE_ID")
                    .map(|id| ("REMUDA_DOCUMENT_TRACE_ID", id)),
            )
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    eprintln!("isolated native Browser pid={} log={log:?}", process.0.id());
    for &(id, uri) in documents {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let started = Instant::now();
            let (success, status) = publish(id, uri);
            eprintln!("native Browser {uri}: {status} ({:?})", started.elapsed());
            if success {
                assert_eq!(status, "displayed");
                break;
            }
            let exited = process.0.try_wait().unwrap();
            assert!(
                status == "no_active_browser" && Instant::now() < deadline && exited.is_none(),
                "native Browser failed for {uri}: delivery={status}, process={exited:?}, log={}",
                fs::read_to_string(&log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(publish(id, uri), (true, "displayed".into()));
    }
    assert!(process.0.try_wait().unwrap().is_none());
    if std::env::var_os("REMUDA_DOCUMENT_TRACE_ID").is_some() {
        eprint!("{}", fs::read_to_string(&log).unwrap());
    }
    if args.first() == Some(&"--browser") {
        assert_eq!(fs::read_to_string(ssh_mode).unwrap().trim(), "workspace");
    }
    assert!(!remuda::daemon::socket_path_in(&runtime, "default").exists());
    assert!(!state.join("remuda/cluster").exists());
}

use remuda::cluster::operator::browser::{
    Client as BrowserClient, DocumentRequest, Operation, Outcome, Reply,
};

const LIVE_SOURCE_URI: &str = "remuda:///source/live.md";
const RELAY_DOCUMENT: &str = "remuda:///pilot/design.md";
const RELAY_SOURCE: &str = "# Isolated design
";

fn browser_test_key() -> snow::Keypair {
    let params = "Noise_IK_25519_ChaChaPoly_SHA256".parse().unwrap();
    remuda::cluster::transport::noise::builder(params)
        .generate_keypair()
        .unwrap()
}

fn set_browser_policy(node: &mut Node, policy: serde_json::Value) {
    let path = node.root.join("browser-policy.json");
    fs::write(&path, serde_json::to_vec(&policy).unwrap()).unwrap();
    node.env.push((
        "REMUDA_BROWSER_POLICY".into(),
        path.to_str().unwrap().into(),
    ));
    node.restart_daemon();
}

fn browser_test_client(
    directory: &Path,
    filename: &str,
    endpoint: SocketAddr,
    server: &[u8],
    private: &[u8],
) -> BrowserClient {
    use std::os::unix::fs::OpenOptionsExt;

    let path = directory.join(filename);
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    serde_json::to_writer(
        file,
        &serde_json::json!({
            "endpoint": endpoint,
            "server": encoding::encode_base64(server),
            "private": encoding::encode_base64(private),
        }),
    )
    .unwrap();
    BrowserClient::from_file(&path).unwrap()
}

fn register_endpoint(node: &Node, peer: &Node, endpoint: SocketAddr) {
    let path = node.state.join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == peer.fingerprint())
        .unwrap()
        .endpoint = Some(endpoint.to_string());
    fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
}

fn put_fixture_doc(node: &Node, source: &Path, uri: &str, replicated: bool) {
    let mut command = node.command();
    command.args(["vfs", "put"]).arg(source).arg(uri);
    command.args(["--replicas", if replicated { "2" } else { "1" }]);
    if replicated {
        command.arg("--wait");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "put {uri}: {output:?}");
}

struct BrowserRelayFixture {
    ingress: Node,
    egress: Node,
    author: BrowserClient,
    sink: BrowserClient,
    unauthorized: BrowserClient,
    direct: BrowserClient,
}

fn relay_publish_request(id: &str, uri: &str) -> Operation {
    Operation::Publish {
        request: DocumentRequest {
            id: id.into(),
            uri: uri.into(),
            origin: None,
        },
    }
}

fn relay_poll() -> Operation {
    Operation::Poll {
        instance: "desktop".into(),
    }
}

impl BrowserRelayFixture {
    fn new(desktop: bool) -> Self {
        let mut ingress = Node::start_with_binary_env_named(
            "browser-ingress",
            PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
            Vec::new(),
            Some("default"),
        );
        let mut egress = Node::start("browser-egress");
        admit_pair(&ingress, &egress);
        let publisher = browser_test_key();
        let browser = browser_test_key();
        let pubkey = encoding::encode_base64(&publisher.public);
        let browser_key = encoding::encode_base64(&browser.public);
        let directory = desktop.then_some("remuda:///pilot");
        set_browser_policy(
            &mut ingress,
            serde_json::json!({
                "publisher": pubkey,
                "browser": browser_key,
                "document": RELAY_DOCUMENT,
                "directory": directory,
                "route_to": egress.fingerprint(),
            }),
        );
        let live_source = egress.root.join("live.md");
        fs::write(&live_source, "live source bytes").unwrap();
        set_browser_policy(
            &mut egress,
            serde_json::json!({
                "publisher": pubkey,
                "browser": browser_key,
                "document": RELAY_DOCUMENT,
                "directory": directory,
                "source_file": {"uri": LIVE_SOURCE_URI, "path": live_source, "allow_cluster_read": true},
                "relay_publisher": encoding::encode_base64(&ingress.public),
            }),
        );
        let sink_listener = Listener::start(&egress);
        register_endpoint(&ingress, &egress, sink_listener.address);
        let publisher_listener = Listener::start(&ingress);
        register_endpoint(&egress, &ingress, publisher_listener.address);
        assert_ne!(publisher_listener.address, sink_listener.address);

        let source = ingress.root.join("design.md");
        fs::write(&source, RELAY_SOURCE).unwrap();
        put_fixture_doc(&ingress, &source, RELAY_DOCUMENT, true);

        let author = browser_test_client(
            &ingress.root,
            "publisher.key",
            publisher_listener.address,
            &ingress.public,
            &publisher.private,
        );
        // The Browser client has no node identity or local daemon dependency.
        let sink = browser_test_client(
            &ingress.root,
            "browser.key",
            sink_listener.address,
            &egress.public,
            &browser.private,
        );
        let unauthorized = browser_test_client(
            &ingress.root,
            "outside.key",
            sink_listener.address,
            &egress.public,
            &browser_test_key().private,
        );
        let direct = browser_test_client(
            &ingress.root,
            "direct.key",
            sink_listener.address,
            &egress.public,
            &publisher.private,
        );
        Self {
            ingress,
            egress,
            author,
            sink,
            unauthorized,
            direct,
        }
    }

    fn publish(&self, id: &str, uri: &str) -> (bool, String) {
        let output = self
            .ingress
            .command()
            .env(
                "REMUDA_BROWSER_CLIENT",
                self.ingress.root.join("publisher.key"),
            )
            .args(["browser", "open-document", id, uri])
            .output()
            .unwrap();
        if std::env::var_os("REMUDA_DOCUMENT_TRACE_ID").is_some_and(|key| key == id) {
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
        }
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("unexpected open-document reply: {output:?}"));
        (
            output.status.success(),
            reply["status"].as_str().unwrap().to_owned(),
        )
    }

    fn verify_linked_source(&self, revoked: bool) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "linked_source_fixture_client"])
            .env("REMUDA_LINK_FIXTURE_NODE", self.egress.fingerprint())
            .env(
                "REMUDA_LINK_FIXTURE_REVOKED",
                if revoked { "1" } else { "0" },
            )
            .env("REMUDA_LINK_FIXTURE_FILE", self.egress.root.join("live.md"))
            .env("REMUDA_RUNTIME_DIR", &self.ingress.runtime)
            .env("XDG_STATE_HOME", &self.ingress.state)
            .env("XDG_CONFIG_HOME", self.ingress.root.join("config"))
            .env("XDG_DATA_HOME", self.ingress.root.join("data"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    fn verify_access(&self) {
        assert!(matches!(
            self.direct
                .send(&relay_publish_request("isolated-design", RELAY_DOCUMENT)),
            Ok(Reply::Denied)
        ));
        assert!(self.unauthorized.send(&relay_poll()).is_err());
        assert_eq!(
            self.publish("isolated-design", RELAY_DOCUMENT),
            (false, "no_active_browser".into())
        );
        assert!(matches!(
            self.direct.send(&Operation::List { directory: None }),
            Ok(Reply::Denied)
        ));
        assert!(matches!(
            self.sink.send(&Operation::List { directory: None }),
            Ok(Reply::Directory(list)) if list.entries.len() == 1 && list.entries[0].uri == RELAY_DOCUMENT
        ));
        assert_eq!(
            self.sink.read_file(RELAY_DOCUMENT).unwrap(),
            RELAY_SOURCE.as_bytes()
        );
        assert_eq!(
            self.sink.read_file(LIVE_SOURCE_URI).unwrap(),
            b"live source bytes"
        );
        let linked = url::Url::from_file_path(self.egress.root.join("live.md")).unwrap();
        assert_eq!(
            self.sink
                .read_source(&self.egress.fingerprint(), linked.as_str())
                .unwrap(),
            b"live source bytes"
        );
        assert!(matches!(
            self.sink
                .read_source(&self.ingress.fingerprint(), linked.as_str()),
            Err(remuda::cluster::operator::browser::DriveReadError::Denied)
        ));
        fs::write(self.egress.root.join("live.md"), "updated source bytes").unwrap();
        assert_eq!(
            self.sink.read_file(LIVE_SOURCE_URI).unwrap(),
            b"updated source bytes"
        );
        assert!(matches!(
            self.direct.read_file(LIVE_SOURCE_URI),
            Err(remuda::cluster::operator::browser::DriveReadError::Denied)
        ));
        assert!(self.unauthorized.read_file(LIVE_SOURCE_URI).is_err());
    }

    fn verify_desktop(&self, gui: &std::ffi::OsStr, args: &[&str]) {
        let html = "remuda:///pilot/design.html";
        let html_source = self.egress.root.join("design.html");
        fs::write(
            &html_source,
            format!(
                "<title>Isolated HTML design</title><h1>Native prototype</h1><button id='try'>Try prototype</button><output id='state'>Ready</output><script>document.getElementById('try').onclick=()=>document.getElementById('state').textContent='Prototype ran';</script><!--{}-->",
                " ".repeat(70 * 1024)
            ),
        )
        .unwrap();
        put_fixture_doc(&self.egress, &html_source, html, false);
        let mut documents = vec![("isolated-design", RELAY_DOCUMENT), ("isolated-html", html)];
        if let Some(image) = std::env::var_os("REMUDA_GUI_DOCUMENT_ACCEPTANCE_IMAGE") {
            let image_uri = "remuda:///pilot/large.png";
            put_fixture_doc(&self.egress, Path::new(&image), image_uri, false);
            documents.push(("isolated-image", image_uri));
        }
        if let Ok(request) = std::env::var("REMUDA_GUI_DOCUMENT_ACCEPTANCE_REQUEST") {
            documents.retain(|(id, _)| *id == request);
            assert_eq!(documents.len(), 1, "unknown fixture request: {request}");
        }
        prove_native_browser_receipt(
            gui,
            args,
            &self.ingress.root.join("desktop"),
            &self.ingress.root.join("browser.key"),
            &self.ingress,
            &documents,
            |id, uri| self.publish(id, uri),
        );
    }

    fn verify_transport(&self) {
        let request = DocumentRequest {
            id: "isolated-design".into(),
            uri: RELAY_DOCUMENT.into(),
            origin: None,
        };
        let publish = relay_publish_request(&request.id, &request.uri);
        let poll = relay_poll();
        assert!(matches!(self.sink.send(&poll), Ok(Reply::Event(None))));
        assert!(matches!(
            self.author.send(&publish),
            Ok(Reply::Outcome(Outcome::Pending))
        ));
        let received = self.sink.send(&poll);
        assert!(matches!(received, Ok(Reply::Event(Some(event))) if event == request));
        assert!(matches!(
            self.sink.send(&Operation::Read { uri: request.uri.clone() }),
            Ok(Reply::Document(source)) if source == RELAY_SOURCE
        ));
        assert!(matches!(
            self.sink.send(&Operation::Read {
                uri: "remuda:///private/another.md".into(),
            }),
            Ok(Reply::Denied)
        ));
        assert!(matches!(
            self.author.send(&publish),
            Ok(Reply::Outcome(Outcome::Pending))
        ));
        assert!(matches!(
            self.sink.send(&Operation::Finish {
                instance: "desktop".into(),
                request,
                outcome: Outcome::Displayed,
            }),
            Ok(Reply::Accepted)
        ));
        for _ in 0..2 {
            assert!(matches!(
                self.author.send(&publish),
                Ok(Reply::Outcome(Outcome::Displayed))
            ));
            assert!(matches!(self.sink.send(&poll), Ok(Reply::Event(None))));
        }
        assert_eq!(
            self.publish("isolated-design", RELAY_DOCUMENT),
            (true, "displayed".into())
        );
    }

    fn verify_revocation(&self) {
        // The configured relay key alone must never outlive cluster membership.
        let registry_path = self
            .egress
            .state
            .join("remuda/cluster/authorized_nodes.json");
        let mut registry: Registry =
            serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
        registry
            .authorized_nodes
            .iter_mut()
            .find(|entry| entry.node_fp == self.ingress.fingerprint())
            .unwrap()
            .state = NodeState::Revoked;
        fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
        self.verify_linked_source(true);
        assert!(matches!(
            self.author.send(&Operation::Publish {
                request: DocumentRequest {
                    id: "revoked-relay".into(),
                    uri: RELAY_DOCUMENT.into(),
                    origin: None,
                },
            }),
            Ok(Reply::Outcome(Outcome::Unknown))
        ));
        assert!(matches!(
            self.sink.send(&relay_poll()),
            Ok(Reply::Event(None))
        ));
    }
}

#[test]
#[ignore = "run by the isolated two-node file-link fixture"]
fn linked_source_fixture_client() {
    use remuda::cluster::operator::browser::{read_cluster_source, DriveReadError};
    let node = std::env::var("REMUDA_LINK_FIXTURE_NODE").unwrap();
    let file = PathBuf::from(std::env::var_os("REMUDA_LINK_FIXTURE_FILE").unwrap());
    let uri = url::Url::from_file_path(&file).unwrap();
    if std::env::var("REMUDA_LINK_FIXTURE_REVOKED").as_deref() == Ok("1") {
        assert!(read_cluster_source(&node, uri.as_str()).is_err());
        return;
    }
    assert_eq!(
        read_cluster_source(&node, uri.as_str()).unwrap(),
        b"updated source bytes"
    );
    let different = url::Url::from_file_path(file.with_file_name("design.md")).unwrap();
    assert_eq!(
        read_cluster_source(&node, different.as_str()),
        Err(DriveReadError::Denied)
    );
    assert_eq!(
        read_cluster_source("unregistered", uri.as_str()),
        Err(DriveReadError::Denied)
    );
}

#[test]
fn browser_open_crosses_distinct_admitted_listeners_and_returns_receipt() {
    let harness = std::env::var_os("REMUDA_GUI_DOCUMENT_ACCEPTANCE_TEST_BIN");
    let gui = std::env::var_os("REMUDA_GUI_DOCUMENT_ACCEPTANCE_BIN");
    let fixture = BrowserRelayFixture::new(gui.is_some() || harness.is_some());
    fixture.verify_access();
    fixture.verify_linked_source(false);
    if let Some(harness) = harness {
        fixture.verify_desktop(
            &harness,
            &[
                "--ignored",
                "--exact",
                "document::browser::tests::daemonless_receipt_acceptance",
                "--nocapture",
            ],
        );
    } else if let Some(gui) = gui {
        fixture.verify_desktop(&gui, &["--browser", "isolated-fixture"]);
    } else {
        fixture.verify_transport();
        fixture.verify_revocation();
    }
}

fn assert_document_origin_is_live(
    ingress: &Node,
    origin: &remuda_core::protocol::BrowserDocumentOrigin,
) {
    let ingress_socket = remuda::daemon::socket_path_in(&ingress.runtime, &ingress.name);
    let Response::Sessions(sessions) =
        remuda::connection::local::request(&ingress_socket, &Request::List).unwrap()
    else {
        panic!("expected source session list");
    };
    assert!(sessions.iter().any(|session| {
        session.name == origin.session
            && session.instance_id.as_deref() == Some(origin.instance_id.as_str())
    }));
}

#[test]
fn session_browser_open_uses_verified_origin_and_returns_the_relay_receipt() {
    let fixture = BrowserRelayFixture::new(false);
    let ingress = &fixture.ingress;
    let outside = ingress
        .command()
        .env("REMUDA_SESSION", "claimed")
        .env("REMUDA_SESSION_NAME", "claimed")
        .env_remove("REMUDA_BROWSER_CLIENT")
        .args(["browser", "open-document", "from-outside", RELAY_DOCUMENT])
        .output()
        .unwrap();
    assert!(!outside.status.success());
    let outside: serde_json::Value = serde_json::from_slice(&outside.stdout).unwrap();
    assert_eq!(outside["status"], "denied");
    assert_eq!(
        outside["reason"],
        "Browser publication requires a live session caller"
    );
    assert!(outside.get("origin").is_none());

    let poll = relay_poll();
    assert!(matches!(fixture.sink.send(&poll), Ok(Reply::Event(None))));
    let receipt_path = ingress.root.join("session-browser-receipt.json");
    let denied_path = ingress.root.join("session-browser-denied.json");
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    ingress.start_named_session(
        "document-author",
        &format!(
            "unset REMUDA_BROWSER_CLIENT; \
             export REMUDA_SESSION_NAME=claimed; \
             {cli} browser open-document from-agent {uri} > {receipt}; \
             {cli} browser open-document out-of-scope remuda:///private/note.md > {denied}",
            cli = quote(ingress.binary.to_str().unwrap()),
            uri = quote(RELAY_DOCUMENT),
            receipt = quote(receipt_path.to_str().unwrap()),
            denied = quote(denied_path.to_str().unwrap()),
        ),
    );
    let mut event = None;
    assert!(wait_for_marker(
        || {
            if let Ok(Reply::Event(Some(request))) = fixture.sink.send(&poll) {
                event = Some(request);
            }
            event.is_some()
        },
        Duration::from_secs(10),
        Duration::from_millis(100),
    ));
    let request = event.unwrap();
    assert_eq!(request.id, "from-agent");
    assert_eq!(request.uri, RELAY_DOCUMENT);
    let origin = request.origin.clone().unwrap();
    assert_eq!(origin.node, ingress.fingerprint());
    assert_eq!(origin.session, "document-author");
    assert_document_origin_is_live(ingress, &origin);
    assert!(matches!(
        fixture.author.send(&Operation::Publish {
            request: request.clone()
        }),
        Ok(Reply::Denied)
    ));
    assert_eq!(
        fixture.sink.read_file(RELAY_DOCUMENT).unwrap(),
        RELAY_SOURCE.as_bytes()
    );
    assert!(matches!(
        fixture.sink.send(&Operation::Finish {
            instance: "desktop".into(),
            request,
            outcome: Outcome::Displayed,
        }),
        Ok(Reply::Accepted)
    ));
    let mut receipt = None;
    let mut denied = None;
    assert!(wait_for_marker(
        || {
            let read = |path| {
                fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            };
            receipt = read(&receipt_path);
            denied = read(&denied_path);
            receipt.is_some() && denied.is_some()
        },
        Duration::from_secs(10),
        Duration::from_millis(100),
    ));
    let receipt = receipt.unwrap();
    assert_eq!(receipt["status"], "displayed");
    assert_eq!(receipt["origin"], serde_json::to_value(origin).unwrap());
    let denied = denied.unwrap();
    assert_eq!(denied["status"], "denied");
    assert_eq!(
        denied["reason"],
        "the document URI is outside this listener's grant"
    );
    assert!(matches!(fixture.sink.send(&poll), Ok(Reply::Event(None))));
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end source, transport, and viewer scenario"
)]
fn workdir_document_publication_reaches_the_browser_with_its_verified_origin() {
    let fixture = BrowserRelayFixture::new(false);
    let source = &fixture.ingress;
    let workdir = source.root.join("document-project");
    fs::create_dir(&workdir).unwrap();
    let file = url::Url::from_file_path(workdir.join("new.md")).unwrap();
    let payload = vec![b'p'; 10_000_000];
    fs::write(file.to_file_path().unwrap(), &payload).unwrap();
    let oversized = url::Url::from_file_path(workdir.join("over.html")).unwrap();
    fs::File::create(oversized.to_file_path().unwrap())
        .unwrap()
        .set_len(50_000_001)
        .unwrap();
    let outside = source.root.join("unshared.md");
    fs::write(&outside, b"not shared").unwrap();
    let outside_uri = url::Url::from_file_path(&outside).unwrap();
    let poll = relay_poll();
    assert!(matches!(fixture.sink.send(&poll), Ok(Reply::Event(None))));
    assert!(matches!(
        fixture
            .author
            .send(&relay_publish_request("file-via-legacy-key", file.as_str())),
        Ok(Reply::Denied)
    ));
    let receipt = workdir.join("receipt.json");
    let denied = workdir.join("denied.json");
    let script = format!(
        r#""$0" browser open-document --session from-workdir '{}' > receipt.json;
           "$0" browser open-document --session outside-workdir '{}' > denied.json;
           "$0" browser open-document --session oversized-workdir '{}' > large.json; sleep 20"#,
        file.as_str(),
        outside_uri.as_str(),
        oversized.as_str()
    );
    let lua = format!(
        "remuda.session.new('document-workdir', {{'/bin/sh', '-c', {}, {}}}, {})",
        serde_json::to_string(&script).unwrap(),
        serde_json::to_string(&source.binary).unwrap(),
        serde_json::to_string(&workdir).unwrap(),
    );
    let launch = source.command().args(["-e", &lua]).output().unwrap();
    assert!(launch.status.success(), "{launch:?}");
    let mut request = None;
    assert!(wait_for_marker(
        || {
            if let Ok(Reply::Event(Some(event))) = fixture.sink.send(&poll) {
                request = Some(event);
            }
            request.is_some()
        },
        Duration::from_secs(10),
        Duration::from_millis(100),
    ));
    let request = request.unwrap();
    let origin = request.origin.as_ref().unwrap();
    assert_eq!(origin.node, source.fingerprint());
    assert_eq!(origin.session, "document-workdir");
    assert_eq!(request.id, "from-workdir");
    assert_eq!(request.uri, file.as_str());
    let endpoint = fs::read(
        fixture
            .egress
            .state
            .join("remuda/cluster/authorized_nodes.json"),
    )
    .unwrap();
    let registry: Registry = serde_json::from_slice(&endpoint).unwrap();
    let address = registry
        .authorized_nodes
        .iter()
        .find(|node| node.node_fp == origin.node)
        .unwrap()
        .endpoint
        .as_deref()
        .unwrap()
        .parse::<SocketAddr>()
        .unwrap();
    let remote = ClusterClient::system();
    let mut last_poll = Instant::now();
    let read = |operation| {
        if last_poll.elapsed() >= Duration::from_secs(1) {
            assert!(
                matches!(fixture.sink.send(&poll), Ok(Reply::Event(Some(event))) if event == request)
            );
            last_poll = Instant::now();
        }
        remote.request(address, &source.public, &fixture.egress.private, &operation)
    };
    let bytes = remuda::cluster::operator::browser::read_session_file_using(
        &origin.session,
        &origin.instance_id,
        &request.uri,
        read,
    )
    .unwrap();
    assert_eq!(bytes, payload);
    assert!(matches!(
        fixture.sink.send(&Operation::Finish {
            instance: "desktop".into(),
            request: request.clone(),
            outcome: Outcome::Displayed,
        }),
        Ok(Reply::Accepted)
    ));
    let parse_receipt = |path: &Path| {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    };
    assert!(wait_for_marker(
        || parse_receipt(&receipt).is_some() && parse_receipt(&denied).is_some(),
        Duration::from_secs(8),
        Duration::from_millis(100),
    ));
    let receipt = parse_receipt(&receipt).unwrap();
    let large = workdir.join("large.json");
    assert!(wait_for_marker(
        || parse_receipt(&large).is_some(),
        Duration::from_secs(3),
        Duration::from_millis(100)
    ));
    assert_eq!(parse_receipt(&large).unwrap()["status"], "too_large");
    assert_eq!(receipt["status"], "displayed");
    assert_eq!(
        receipt["origin"],
        serde_json::to_value(&request.origin).unwrap()
    );
    assert_eq!(parse_receipt(&denied).unwrap()["status"], "denied");
    assert!(matches!(fixture.sink.send(&poll), Ok(Reply::Event(None))));
}

#[test]
#[ignore = "requires the remuda-gui test binary"]
fn daemonless_gui_opens_workdir_document_with_one_tab_and_returns_receipt() {
    let gui = std::env::var_os("REMUDA_GUI_DOCUMENT_ACCEPTANCE_TEST_BIN").unwrap();
    let fixture = BrowserRelayFixture::new(false);
    let source = &fixture.ingress;
    let workdir = source.root.join("gui-project");
    fs::create_dir(&workdir).unwrap();
    let file = url::Url::from_file_path(workdir.join("new.md")).unwrap();
    let uri = file.as_str();
    let script = format!(
        "printf '# GUI project preview\\n' > new.md; while IFS= read -r request; do \
         \"$0\" browser open-document --session gui-workdir '{}' > receipt.tmp; \
         mv receipt.tmp receipt.json; done",
        uri
    );
    let lua = format!(
        "remuda.session.new('gui-author', {{'/bin/sh', '-c', {}, {}}}, {})",
        serde_json::to_string(&script).unwrap(),
        serde_json::to_string(&source.binary).unwrap(),
        serde_json::to_string(&workdir).unwrap(),
    );
    let launch = source.command().args(["-e", &lua]).output().unwrap();
    assert!(launch.status.success(), "{launch:?}");
    let socket = remuda::daemon::socket_path_in(&source.runtime, &source.name);
    let receipt = workdir.join("receipt.json");
    prove_native_browser_receipt(
        &gui,
        &[
            "--ignored",
            "--exact",
            "document::browser::tests::daemonless_workdir_receipt_acceptance",
            "--nocapture",
        ],
        &source.root.join("workdir-desktop"),
        &source.root.join("browser.key"),
        source,
        &[("gui-workdir", uri)],
        |_, _| {
            let _ = fs::remove_file(&receipt);
            assert!(matches!(
                remuda::connection::local::request(
                    &socket,
                    &Request::SendLine {
                        name: "gui-author".into(),
                        text: "open".into(),
                    }
                ),
                Ok(Response::Ok)
            ));
            let read = || {
                let bytes = fs::read(&receipt).ok()?;
                let receipt: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
                Some(receipt["status"].as_str()?.to_owned())
            };
            assert!(wait_for_marker(
                || read().is_some(),
                Duration::from_secs(8),
                Duration::from_millis(100)
            ));
            let status = read().unwrap();
            (status == "displayed", status)
        },
    );
}

fn proof_session(
    source: &dyn RemoteSource,
) -> Option<remuda::cluster_remote::RemoteSessionSnapshot> {
    source
        .snapshot()
        .nodes
        .first()?
        .sessions
        .iter()
        .find(|session| session.name == "proof")
        .cloned()
}

fn session_text(session: &remuda::cluster_remote::RemoteSessionSnapshot) -> String {
    session
        .screen
        .as_ref()
        .map(|screen| {
            screen
                .cells
                .iter()
                .flat_map(|row| row.iter().map(|cell| cell.text.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn browser_tui_uses_the_ssh_workspace_without_a_local_daemon() {
    let gateway = Node::start("ssh-gw");
    gateway.start_session("stty -echo; printf 'SSH_READY\\n'; while IFS= read -r line; do printf 'SSH_ACK:%s\\n' \"$line\"; done");
    let peer = Node::start_with_binary_env_named(
        "ssh-peer",
        gateway.binary.clone(),
        Vec::new(),
        Some("default"),
    );
    admit_pair(&gateway, &peer);
    let listener = Listener::start(&peer);
    point_client_at(&gateway, &peer, &listener);
    peer.start_named_session("peer-proof", "stty -echo; printf 'PEER_READY\\n'; while IFS= read -r line; do printf 'PEER_ACK:%s\\n' \"$line\"; done");
    let note = peer.root.join("ssh-tree-document.md");
    fs::write(&note, "SSH_TREE_DOCUMENT_BODY\n").unwrap();
    let uri = "remuda:///notes/ssh-tree-document.md";
    put_fixture_doc(&peer, &note, uri, false);
    let bind = gateway
        .command()
        .args([
            "-e",
            "remuda.rebind('session.list.browse', 'session.compose', 'u')",
        ])
        .output()
        .unwrap();
    assert!(bind.status.success(), "gateway key binding: {bind:?}");
    let (mut tui, runtime, requests) = start_ssh_browser(&gateway);
    tui.wait_for("SSH_READY", Duration::from_secs(8));
    tui.writer.write_all(b"u").unwrap();
    tui.wait_for("✎ proof ›", Duration::from_secs(5));
    tui.writer.write_all(b"client-side-line\r").unwrap();
    tui.wait_for("SSH_ACK:client-side-line", Duration::from_secs(10));
    tui.writer.write_all(b"\x1c").unwrap();
    let herd_subscriber = ssh_document_subscriber(&requests, 0, None);
    tui.writer.write_all(b"\x1b[17~").unwrap();
    tui.wait_for(
        &remuda::cluster::membership::addressing::node_label(&peer.fingerprint()),
        Duration::from_secs(6),
    );
    let cluster_subscriber =
        ssh_document_subscriber(&requests, fs::metadata(&requests).unwrap().len(), None);
    assert_eq!(
        cluster_subscriber, herd_subscriber,
        "F6 must retain the current window's document registration"
    );
    let local_file = runtime.parent().unwrap().join("ssh upload.txt");
    fs::write(&local_file, b"remote Drive upload").unwrap();
    tui.writer.write_all(b"d").unwrap();
    tui.wait_for("u Upload", Duration::from_secs(5));
    tui.writer.write_all(b"u").unwrap();
    tui.wait_for("Local file:", Duration::from_secs(5));
    tui.writer
        .write_all(format!("\x1b[200~{}\x1b[201~\r", local_file.display()).as_bytes())
        .unwrap();
    tui.wait_for("ssh upload.txt", Duration::from_secs(8));
    tui.writer.write_all(b"d").unwrap();
    tui.wait_for("d Drive", Duration::from_secs(5));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Remuda >", Duration::from_secs(5));
    submit_ssh_fixture_line(&mut tui, "gateway-tree-line", "SSH_ACK", &requests);
    tui.writer.write_all(b"\x1c").unwrap();
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("peer-proof", Duration::from_secs(6));
    tui.writer.write_all(b"\x1b[B").unwrap();
    tui.wait_for("2/2 ok", Duration::from_secs(5));
    let peer_selection = tui.output_len();
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("PEER_READY", Duration::from_secs(6));
    tui.wait_for_from(peer_selection, "Remuda >", Duration::from_secs(5));
    submit_ssh_fixture_line(&mut tui, "peer-line", "PEER_ACK", &requests);
    tui.writer.write_all(b"\x1c").unwrap();
    check_ssh_peer_document(&gateway, &peer, &mut tui, &requests, uri);
    tui.writer.write_all(b"q").unwrap();
    tui.wait_for("SSH_READY", Duration::from_secs(5));
    tui.writer.write_all(b"q").unwrap();
    let mut exit = None;
    wait_for("Browser terminal exit", Duration::from_secs(5), || {
        exit = tui.child.try_wait().unwrap();
        exit.is_some()
    });
    assert!(exit.unwrap().success());
    assert!(!remuda::daemon::socket_path_in(&runtime, "default").exists());
}

fn submit_ssh_fixture_line(tui: &mut RemoteTui, line: &str, ack: &str, requests: &Path) {
    use remuda_core::workspace::line_submission::{LineOutcome, LineRejection};

    tui.writer.write_all(line.as_bytes()).unwrap();
    let draft = format!("Remuda > {line}");
    tui.wait_for(&draft, Duration::from_secs(5));
    let ack = format!("{ack}:{line}");
    let busy = LineOutcome::Refused(LineRejection::Busy)
        .failure_notice()
        .unwrap();
    let input: Vec<_> = line.bytes().chain(*b"\r").collect();
    let encoded = serde_json::to_vec(&input).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    tui.writer.write_all(b"\r").unwrap();
    let mut confirmed_refusal = false;
    loop {
        let screen = tui.screen_text();
        if screen.contains(&ack) {
            return;
        }
        // An explicit refusal proves that no bytes were written.
        if !confirmed_refusal && screen.contains(busy) && screen.contains(&draft) {
            confirmed_refusal = true;
            tui.writer.write_all(b"\r").unwrap();
        }
        if Instant::now() >= deadline {
            let sent = fs::read(requests)
                .unwrap_or_default()
                .split(|byte| *byte == b'\n')
                .filter(|frame| frame.windows(encoded.len()).any(|bytes| bytes == encoded))
                .count();
            panic!("No terminal acknowledgement for {line:?} after {sent} SSH frames: {screen}");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn check_ssh_peer_document(
    gateway: &Node,
    peer: &Node,
    tui: &mut RemoteTui,
    requests: &Path,
    uri: &str,
) {
    ssh_document_subscriber(
        requests,
        fs::metadata(requests).unwrap().len(),
        Some(&peer.fingerprint()),
    );
    let receipt = peer.root.join("ssh-tree-receipt.json");
    peer.start_named_session(
        "doc-writer",
        &format!(
            "'{}' browser open-document --session ssh-tree-document '{}' > '{}'",
            peer.binary.display(),
            uri,
            receipt.display(),
        ),
    );
    assert!(
        wait_for_marker(
            || tui.screen_text().contains("SSH_TREE_DOCUMENT_BODY"),
            Duration::from_secs(10),
            Duration::from_millis(30)
        ),
        "document was not rendered; receipt: {:?}; discovery: {:?}; screen: {}",
        fs::read_to_string(&receipt),
        remuda::connection::local::request(
            &remuda::daemon::socket_path_in(&gateway.runtime, &gateway.name),
            &Request::WorkspaceDocument(remuda_core::protocol::WorkspaceDocumentOp::Peers)
        ),
        tui.screen_text()
    );
    wait_for("peer document receipt", Duration::from_secs(5), || {
        fs::read(&receipt)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|receipt| receipt["status"] == "displayed")
    });
    tui.writer.write_all(b"\x1b").unwrap();
    wait_for("peer document dismissed", Duration::from_secs(5), || {
        !tui.screen_text().contains("ssh-tree-document.md")
    });
}

fn ssh_document_subscriber(requests: &Path, after: u64, target: Option<&str>) -> String {
    use remuda_core::protocol::WorkspaceDocumentOp;
    let mut instance = None;
    wait_for(
        "SSH document subscription poll",
        Duration::from_secs(8),
        || {
            instance = fs::read(requests).ok().and_then(|bytes| {
                bytes
                    .get(usize::try_from(after).ok()?..)?
                    .split(|byte| *byte == b'\n')
                    .find_map(|line| {
                        let request = serde_json::from_slice::<Request>(line).ok()?;
                        match request {
                            Request::WorkspaceDocument(WorkspaceDocumentOp::Poll {
                                instance,
                                ..
                            }) if target.is_none() => Some(instance),
                            Request::WorkspacePeerDocument {
                                peer,
                                operation: WorkspaceDocumentOp::Poll { instance, .. },
                            } if target == Some(peer.as_str()) => Some(instance),
                            _ => None,
                        }
                    })
            });
            instance.is_some()
        },
    );
    instance.unwrap()
}

fn start_ssh_browser(gateway: &Node) -> (RemoteTui, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let client = gateway.root.join("client");
    fs::create_dir(&client).unwrap();
    let ssh = client.join("ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
for last do :; done
printf '%s\n' "$last" > "$FIXTURE_MODE"
if [ "$last" = 'remuda _browser-workspace' ]; then
    /usr/bin/tee "$FIXTURE_REQUESTS" | env REMUDA_RUNTIME_DIR="$FIXTURE_RUNTIME" XDG_STATE_HOME="$FIXTURE_STATE" \
        "$FIXTURE_REMUDA" -s "$FIXTURE_NODE" _browser-workspace
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let mode = client.join("ssh-mode");
    let requests = client.join("ssh-requests");
    let runtime = client.join("runtime");
    let mut command = portable_pty::CommandBuilder::new(&gateway.binary);
    command.args(["browser", "fixture"]);
    command.env(
        "PATH",
        std::env::join_paths([client.clone(), "/usr/bin".into(), "/bin".into()]).unwrap(),
    );
    command.env("HOME", &client);
    command.env("XDG_CONFIG_HOME", client.join("config"));
    command.env("XDG_STATE_HOME", client.join("state"));
    command.env("REMUDA_RUNTIME_DIR", &runtime);
    command.env("FIXTURE_MODE", &mode);
    command.env("FIXTURE_REQUESTS", &requests);
    command.env("FIXTURE_RUNTIME", &gateway.runtime);
    command.env("FIXTURE_STATE", &gateway.state);
    command.env("FIXTURE_REMUDA", &gateway.binary);
    command.env("FIXTURE_NODE", &gateway.name);
    let tui = RemoteTui::spawn(command, 100, 24);
    wait_for("SSH command", Duration::from_secs(8), || mode.exists());
    assert_eq!(
        fs::read_to_string(mode).unwrap().trim(),
        "remuda _browser-workspace"
    );
    (tui, runtime, requests)
}

struct RemoteTui {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    pid: u32,
    writer: Box<dyn Write + Send>,
    cols: u16,
    rows: u16,
    output: Arc<std::sync::Mutex<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl RemoteTui {
    fn start(node: &Node, target: Option<&str>) -> Self {
        Self::start_at_size(node, target, 100, 24)
    }

    fn start_at_size(node: &Node, target: Option<&str>, cols: u16, rows: u16) -> Self {
        Self::start_with_args(
            node,
            ["cluster", "remote"].into_iter().chain(target),
            cols,
            rows,
        )
    }

    fn start_with_args<'a>(
        node: &Node,
        args: impl IntoIterator<Item = &'a str>,
        cols: u16,
        rows: u16,
    ) -> Self {
        let mut command = portable_pty::CommandBuilder::new(env!("CARGO_BIN_EXE_remuda"));
        command.args(["-s", &node.name]);
        command.args(args);
        command.env("REMUDA_RUNTIME_DIR", &node.runtime);
        command.env("XDG_RUNTIME_DIR", &node.runtime);
        command.env("HOME", node.root.join("home"));
        command.env("XDG_CONFIG_HOME", node.root.join("config"));
        command.env("XDG_DATA_HOME", node.root.join("data"));
        command.env("XDG_CACHE_HOME", node.root.join("cache"));
        command.env("XDG_STATE_HOME", &node.state);
        Self::spawn(command, cols, rows)
    }

    fn spawn(command: portable_pty::CommandBuilder, cols: u16, rows: u16) -> Self {
        let pty = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let child = pty.slave.spawn_command(command).expect("spawn remote TUI");
        let pid = child.process_id().expect("remote TUI child PID");
        drop(pty.slave);
        let writer = pty.master.take_writer().unwrap();
        let mut source = pty.master.try_clone_reader().unwrap();
        let output = Arc::new(std::sync::Mutex::new(Vec::new()));
        let reader_output = output.clone();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 2048];
            while let Ok(count) = source.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                reader_output
                    .lock()
                    .unwrap()
                    .extend_from_slice(&buffer[..count]);
            }
        });
        Self {
            child,
            pid,
            writer,
            cols,
            rows,
            output,
            reader: Some(reader),
        }
    }

    fn screen_text(&self) -> String {
        let output = self.output.lock().unwrap();
        let mut parser = vt100::Parser::new(self.rows, self.cols, 0);
        parser.process(&output);
        parser.screen().contents()
    }

    fn output_len(&self) -> usize {
        self.output.lock().unwrap().len()
    }

    fn raw_text_from(&self, offset: usize) -> String {
        let output = self.output.lock().unwrap();
        String::from_utf8_lossy(&output[offset.min(output.len())..]).into_owned()
    }

    fn screens_from(&self, offset: usize) -> (String, String) {
        let output = self.output.lock().unwrap();
        let offset = offset.min(output.len());
        let mut parser = vt100::Parser::new(self.rows, self.cols, 0);
        parser.process(&output[..offset]);
        let before = parser.screen().contents();
        parser.process(&output[offset..]);
        let after = parser.screen().contents();
        (before, after)
    }

    fn any_screen_contains_from(&self, offset: usize, needles: &[&str]) -> bool {
        let output = self.output.lock().unwrap();
        let offset = offset.min(output.len());
        let mut parser = vt100::Parser::new(self.rows, self.cols, 0);
        parser.process(&output[..offset]);
        if needles
            .iter()
            .any(|needle| parser.screen().contents().contains(needle))
        {
            return true;
        }
        for byte in &output[offset..] {
            parser.process(std::slice::from_ref(byte));
            let screen = parser.screen().contents();
            if needles.iter().any(|needle| screen.contains(needle)) {
                return true;
            }
        }
        false
    }

    fn wait_for(&self, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let text = self.screen_text();
            if text.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "TUI did not render {needle:?}: {text}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_from(&self, offset: usize, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let (before, after) = self.screens_from(offset);
            if after.contains(needle) && !before.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "TUI did not render {needle:?} after input; screen at offset:\n{before}\ncurrent screen:\n{after}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for RemoteTui {
    fn drop(&mut self) {
        assert_eq!(self.child.process_id(), Some(self.pid));
        if self.child.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn wait_for(label: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "remote poll condition did not settle: {label}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn remote_tui_browses_drive_and_preserves_the_terminal_draft() {
    let fixture = BrowserRelayFixture::new(false);
    let path = fixture.ingress.root.join("tui-drive-review.md");
    let document = b"# Review\nDrive-document\n";
    fs::write(&path, document).unwrap();
    put_fixture_doc(&fixture.ingress, &path, "remuda:///docs/review.md", false);
    fixture
        .egress
        .start_named_session("proof", "printf 'DRIVE-TERMINAL\\n'; sleep 30");

    let target = format!("{}/proof", fixture.egress.fingerprint());
    let mut tui = RemoteTui::start_at_size(&fixture.ingress, Some(&target), 144, 24);
    let timeout = Duration::from_secs(8);
    tui.wait_for("DRIVE-TERMINAL", timeout);
    tui.writer.write_all(b"keep-my-draft").unwrap();
    tui.wait_for("keep-my-draft", timeout);
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("d Drive", timeout);
    // Wait for the composer to stop displaying the draft before sending the sidebar key.
    wait_for("composer returned to workspace navigation", timeout, || {
        !tui.screen_text().contains("keep-my-draft")
    });
    tui.writer.write_all(b"d").unwrap();
    tui.wait_for("▸ docs", timeout);
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("review.md", timeout);
    tui.wait_for(&format!("{} B", document.len()), timeout);
    let upload = fixture.ingress.root.join("tui-upload.txt");
    fs::write(&upload, "written through Drive").unwrap();
    tui.writer.write_all(b"u").unwrap();
    tui.wait_for("Local file:", timeout);
    tui.writer
        .write_all(format!("\x1b[200~{}\x1b[201~\r", upload.display()).as_bytes())
        .unwrap();
    tui.wait_for("tui-upload.txt", timeout);
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("Drive-document", timeout);
    assert!(tui.screen_text().contains("DRIVE-TERMINAL"));

    tui.writer.write_all(b"z").unwrap();
    wait_for("Drive document maximized", timeout, || {
        let screen = tui.screen_text();
        screen.contains("Drive-document") && !screen.contains("DRIVE-TERMINAL")
    });
    tui.writer.write_all(b"z").unwrap();
    wait_for("Drive document restored beside terminal", timeout, || {
        let screen = tui.screen_text();
        screen.contains("Drive-document") && screen.contains("DRIVE-TERMINAL")
    });
    tui.writer.write_all(b"\x1b").unwrap();
    wait_for("Drive reader closed", timeout, || {
        !tui.screen_text().contains("Drive-document")
    });
    tui.writer.write_all(b"d").unwrap();
    tui.wait_for("d Drive", timeout);
    assert!(!tui.screen_text().contains("review.md"));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("keep-my-draft", timeout);
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one PTY workflow checks both panels, the draft, and raw input"
)]
fn remote_tui_linked_file_restores_both_panes() {
    let fixture = BrowserRelayFixture::new(false);
    let work = fixture.egress.root.join("workdir");
    fs::create_dir(&work).unwrap();
    let path = work.join("review.md");
    let document = (0..40)
        .map(|line| format!("DOC-{line:02}\n"))
        .collect::<String>();
    fs::write(&path, document).unwrap();
    let uri = url::Url::from_file_path(path).unwrap();
    let script = format!(
        "stty -echo; printf 'TERM-SOURCE\\n\\033]8;;%s\\007OPEN-REVIEW\\033]8;;\\007\\n' '{}'; IFS= read -r line; printf 'DIRECT:%s\\n' \"$line\"; sleep 30",
        uri.as_str(),
    );
    let lua = format!(
        "remuda.session.new('proof', {{'/bin/sh', '-c', {}}}, {})",
        serde_json::to_string(&script).unwrap(),
        serde_json::to_string(&work).unwrap(),
    );
    let launch = fixture
        .egress
        .command()
        .args(["-e", &lua])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{launch:?}");

    let target = format!("{}/proof", fixture.egress.fingerprint());
    let mut tui = RemoteTui::start_at_size(&fixture.ingress, Some(&target), 144, 24);
    let timeout = Duration::from_secs(8);
    tui.wait_for("OPEN-REVIEW", timeout);
    tui.writer.write_all(b"draft-keep").unwrap();
    tui.wait_for("draft-keep", timeout);
    let screen = tui.screen_text();
    let (row, col) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find("OPEN-REVIEW").map(|col| {
                (
                    row + 1,
                    unicode_width::UnicodeWidthStr::width(&line[..col]) + 1,
                )
            })
        })
        .expect("linked terminal cell");
    write!(tui.writer, "\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").unwrap();
    tui.wait_for("DOC-00", timeout);
    let doc_column = |screen: &str| {
        screen.lines().find_map(|line| {
            line.find("DOC-01")
                .map(|index| unicode_width::UnicodeWidthStr::width(&line[..index]))
        })
    };
    let split = tui.screen_text();
    let split_col = doc_column(&split).unwrap();
    assert!(split.contains("TERM-SOURCE") && split.contains("draft-keep"));

    tui.writer.write_all(b"\x1b[Bz").unwrap();
    wait_for("document maximized and scrolled", timeout, || {
        let screen = tui.screen_text();
        !screen.contains("TERM-SOURCE")
            && !screen.contains("DOC-00")
            && doc_column(&screen).is_some_and(|col| col < split_col)
            && screen.contains("z restore split")
    });
    tui.writer.write_all(b"z").unwrap();
    wait_for(
        "document split restored at the same offset",
        timeout,
        || {
            let screen = tui.screen_text();
            screen.contains("TERM-SOURCE")
                && screen.contains("draft-keep")
                && !screen.contains("DOC-00")
                && doc_column(&screen) == Some(split_col)
        },
    );

    // In the composer, z is draft text. Escape leaves it intact.
    tui.writer.write_all(b"\tz").unwrap();
    tui.wait_for("draft-keepz", timeout);
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("z maximize pane", timeout);
    tui.writer.write_all(b"z").unwrap();
    wait_for("terminal maximized", timeout, || {
        let screen = tui.screen_text();
        screen.contains("TERM-SOURCE")
            && !screen.contains("DOC-01")
            && screen.contains("z restore split")
    });
    tui.writer.write_all(b"z").unwrap();
    wait_for(
        "terminal split restored at the same divider",
        timeout,
        || {
            let screen = tui.screen_text();
            screen.contains("TERM-SOURCE") && doc_column(&screen) == Some(split_col)
        },
    );
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Terminal input", timeout);
    tui.wait_for("draft-keepz", timeout);

    // The same z reaches the exact PTY when the terminal accepts raw keys.
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("z maximize pane", timeout);
    tui.writer.write_all(b"k").unwrap();
    tui.wait_for("KEYS ", timeout);
    tui.writer.write_all(b"z\r").unwrap();
    tui.wait_for("DIRECT:z", timeout);
    assert!(tui.screen_text().contains("DOC-01"));
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end source, transport, and viewer scenario"
)]
fn remote_tui_click_opens_new_session_workdir_file_then_honors_opt_out() {
    let fixture = BrowserRelayFixture::new(false);
    let work = fixture.egress.root.join("workdir");
    fs::create_dir(&work).unwrap();
    let file = url::Url::from_file_path(work.join("new.md")).unwrap();
    let script = format!(
        "printf 'default workdir source\\n' > new.md; printf '\\033]8;;%s\\007OPEN-SOURCE\\033]8;;\\007\\n' '{}'; sleep 30",
        file.as_str(),
    );
    let lua = format!(
        "remuda.session.new('proof', {{'/bin/sh', '-c', {}}}, {})",
        serde_json::to_string(&script).unwrap(),
        serde_json::to_string(&work).unwrap(),
    );
    let start = fixture
        .egress
        .command()
        .args(["-e", &lua])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    use std::io::{BufRead as _, BufReader};
    let socket = remuda::daemon::socket_path_in(&fixture.egress.runtime, &fixture.egress.name);
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("session list unavailable");
    };
    let instance = rows
        .iter()
        .find(|row| row.name == "proof")
        .unwrap()
        .instance_id
        .as_deref()
        .unwrap();
    let mut workspace = fixture
        .egress
        .command()
        .arg("_browser-workspace")
        .env_remove("REMUDA_BROWSER_CLIENT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = workspace.stdin.take().unwrap();
    let mut output = BufReader::new(workspace.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(
        line.as_bytes(),
        remuda::connection::gateway::WORKSPACE_HELLO
    );
    let mut fetch = |request: Request| {
        serde_json::to_writer(&mut input, &request).unwrap();
        writeln!(&mut input).unwrap();
        input.flush().unwrap();
        line.clear();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Response>(&line)
    };
    use remuda::cluster::operator::browser::{read_session_file_using, DriveReadError};
    let uri = file.as_str();
    let outside = fixture.egress.root.join("outside.md");
    fs::write(&outside, b"private").unwrap();
    let outside = url::Url::from_file_path(outside).unwrap();
    assert!(matches!(
        read_session_file_using("proof", "wrong-instance", uri, &mut fetch),
        Err(DriveReadError::Denied)
    ));
    assert!(matches!(
        read_session_file_using("proof", instance, outside.as_str(), &mut fetch),
        Err(DriveReadError::Denied)
    ));
    let target = format!("{}/proof", fixture.egress.fingerprint());
    let mut tui = RemoteTui::start(&fixture.ingress, Some(&target));
    tui.wait_for("OPEN-SOURCE", Duration::from_secs(10));
    let mut parser = vt100::Parser::new(tui.rows, tui.cols, 0);
    parser.process(&tui.output.lock().unwrap());
    let screen = parser.screen();
    let (row, col) = (0..tui.rows)
        .flat_map(|row| (0..tui.cols.saturating_sub(11)).map(move |col| (row, col)))
        .find(|&(row, col)| {
            "OPEN-SOURCE".chars().enumerate().all(|(index, ch)| {
                screen
                    .cell(row, col + index as u16)
                    .is_some_and(|cell| cell.contents().starts_with(ch))
            })
        })
        .expect("remote file hyperlink was painted");
    assert!(screen.cell(row, col).unwrap().hyperlink().is_none());
    let (row, col) = (row + 1, col + 1);
    write!(tui.writer, "\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").unwrap();
    tui.wait_for("default workdir source", Duration::from_secs(10));
    assert_eq!(
        read_session_file_using("proof", instance, uri, &mut fetch).unwrap(),
        b"default workdir source\n"
    );
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("OPEN-SOURCE", Duration::from_secs(3));
    let config = fixture.egress.root.join("config/remuda");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("session-file-policy.json"),
        br#"{"denied_sessions":["proof"]}"#,
    )
    .unwrap();
    write!(tui.writer, "\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").unwrap();
    tui.wait_for("Document access was denied", Duration::from_secs(10));
    assert!(matches!(
        read_session_file_using("proof", instance, uri, &mut fetch),
        Err(DriveReadError::Denied)
    ));
    drop(input);
    assert!(workspace.wait().unwrap().success());
}

#[test]
fn real_remote_tui_paints_the_selected_remote_session_screen() {
    let client_node = Node::start("tui-remote-client");
    let server_node = Node::start("tui-remote-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session(
        "for i in $(seq 1 22); do printf 'FILLER\\n'; done; while true; do printf 'PR8-MARKER'; sleep 1; done",
    );

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let server = registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap();
    server.endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, None);
    tui.wait_for(&server_label, Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(3));
    tui.wait_for("PR8-MARKER", Duration::from_secs(10));
}

fn assert_remote_screen_columns(tui: &RemoteTui, cols: u16, server_label: &str) {
    let mut parser = vt100::Parser::new(24, cols, 0);
    parser.process(&tui.output.lock().unwrap());
    let screen_cells = (0..24)
        .map(|row| {
            (0..cols)
                .map(|col| {
                    parser
                        .screen()
                        .cell(row, col)
                        .map_or(" ", |cell| cell.contents())
                        .to_owned()
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let screen = screen_cells
        .iter()
        .map(|row| row.concat())
        .collect::<Vec<_>>();
    let column_of = |needle: &str| {
        screen_cells
            .iter()
            .filter_map(|row| {
                let text = row.concat();
                text.find(needle)
                    .map(|byte_column| text[..byte_column].chars().count())
            })
            .min()
            .unwrap_or_else(|| panic!("{needle:?} missing from screen:\n{}", screen.join("\n")))
    };

    assert_eq!(
        column_of("remuda · cluster"),
        0,
        "{cols} columns:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        column_of(server_label),
        5,
        "{cols} columns:\n{}",
        screen.join("\n")
    );
    let separator = if cols >= 60 { "│" } else { "─" };
    let separator_rows = screen_cells
        .iter()
        .filter_map(|row| {
            row.iter()
                .position(|cell| cell == separator)
                .map(|column| (row, column))
        })
        .collect::<Vec<_>>();
    assert!(
        !separator_rows.is_empty(),
        "{cols} columns: no pane divider"
    );
    let separator_column = if cols >= 60 {
        let first = separator_rows.first().expect("separator rows").1;
        assert!(
            (24..=48).contains(&first),
            "{cols} columns: pane divider at {first}, outside 24..=48"
        );
        first
    } else {
        0
    };
    for (row, column) in &separator_rows {
        assert_eq!(
            *column,
            separator_column,
            "{cols} columns: pane divider shifted from its row: {}",
            row.concat()
        );
    }

    let marker_column = if cols >= 60 {
        separator_rows
            .iter()
            .find_map(|(row, column)| {
                let after = row.get(*column + 1..)?.concat();
                after
                    .find("CRLF-MARKER")
                    .map(|offset| *column + 1 + after[..offset].chars().count())
            })
            .unwrap_or_else(|| {
                panic!(
                    "CRLF-MARKER missing from the remote pane:\n{}",
                    screen.join("\n")
                )
            })
    } else {
        column_of("CRLF-MARKER")
    };
    let expected_marker_column = if cols >= 60 { separator_column + 1 } else { 0 };
    assert_eq!(
        marker_column,
        expected_marker_column,
        "{cols} columns; remote pane must begin at its layout column:\n{}",
        screen.join("\n")
    );
}

#[test]
fn real_remote_tui_frames_start_each_row_at_column_zero_at_wide_and_narrow_sizes() {
    let client_node = Node::start("crlf-client");
    let server_node = Node::start("crlf-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session(
        "for i in $(seq 1 22); do printf 'FILLER\\n'; done; while true; do printf '\\rCRLF-MARKER'; sleep 1; done",
    );

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let target = format!("{}/proof", server_node.fingerprint());
    for cols in [80, 40] {
        let tui = RemoteTui::start_at_size(&client_node, Some(&target), cols, 24);
        tui.wait_for("CRLF-MARKER", Duration::from_secs(10));
        assert_remote_screen_columns(&tui, cols, &server_label);
    }
}

#[test]
#[cfg(unix)]
fn real_ctrl_backslash_byte_returns_from_remote_composer_to_tree() {
    let client_node = Node::start("key-client");
    let server_node = Node::start("key-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session("sleep 30");

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let server = registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap();
    server.endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, None);
    tui.wait_for(&server_label, Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(3));

    let output_start = tui.output_len();
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for_from(output_start, "F7 conversation", Duration::from_secs(3));
    assert!(!tui.screen_text().contains("Remuda >"));
}

#[test]
#[cfg(unix)]
fn real_remote_keys_mode_forwards_character_escape_and_ctrl_c() {
    let client_node = Node::start("keys-live-client");
    let server_node = Node::start_with_env(
        "keys-live-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "1".into())],
    );
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let control = server_node
        .command()
        .args(["cluster", "control", "on"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "cluster control failed: {control:?}"
    );
    server_node.start_named_session(
        "proof",
        "stty raw -echo; printf 'READY\\r\\n'; while :; do byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1 | tr -d ' '); case \"$byte\" in 121) printf '\\r\\ngot=y\\r\\n' ;; 27) printf '\\r\\ngot=esc\\r\\n' ;; 3) printf '\\r\\ngot=ctrl-c\\r\\n' ;; esac; done",
    );

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let server = registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap();
    server.endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, None);
    tui.wait_for(&server_label, Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(3));
    tui.writer.write_all(b"\x1c").unwrap();
    tui.writer.write_all(b"k").unwrap();
    tui.wait_for(
        &format!("KEYS {server_label}/proof · Ctrl-\\ back"),
        Duration::from_secs(3),
    );

    let output_start = tui.output_len();
    tui.writer.write_all(b"y").unwrap();
    tui.wait_for_from(output_start, "got=y", Duration::from_secs(10));
    let output_start = tui.output_len();
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for_from(output_start, "got=esc", Duration::from_secs(10));
    let output_start = tui.output_len();
    tui.writer.write_all(b"\x03").unwrap();
    tui.wait_for_from(output_start, "got=ctrl-c", Duration::from_secs(10));
}

#[test]
#[cfg(unix)]
fn real_remote_keys_mode_holds_multiline_paste_until_its_end() {
    let client_node = Node::start("paste-live-client");
    let server_node = Node::start_with_env(
        "paste-live-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "1".into())],
    );
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let control = server_node
        .command()
        .args(["cluster", "control", "on"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "cluster control failed: {control:?}"
    );
    server_node.start_named_session(
        "proof",
        "stty raw -echo; printf 'READY\\r\\n'; seen=0; count=0; received=''; while :; do byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1 | tr -d ' '); received=\"$received$byte,\"; count=$((count+1)); if [ \"$count\" = 11 ]; then printf '\\r\\nreceived=%s\\r\\n' \"$received\"; count=0; received=''; fi; case \"$byte\" in 13) printf '\\r\\ngot=enter\\r\\n' ;; 108) if [ \"$seen\" = 0 ]; then seen=1; printf '\\r\\ngot=payload\\r\\n'; fi ;; esac; done",
    );

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let server = registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap();
    server.endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, None);
    tui.wait_for(&server_label, Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(3));
    tui.writer.write_all(b"\x1c").unwrap();
    let keys_start = tui.output_len();
    tui.writer.write_all(b"k").unwrap();
    tui.wait_for(
        &format!("KEYS {server_label}/proof · Ctrl-\\ back"),
        Duration::from_secs(3),
    );
    assert!(
        tui.raw_text_from(keys_start).contains("\x1b[?2004h"),
        "keys mode must enable bracketed paste capture"
    );

    let output_start = tui.output_len();
    tui.writer.write_all(b"\x1b[200~line1\rline2").unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        !tui.any_screen_contains_from(output_start, &["got=payload", "got=enter", "Input sent"],),
        "remote received input on an intermediate screen before paste terminator"
    );

    tui.writer.write_all(b"\x1b[201~").unwrap();
    let back_start = tui.output_len();
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for_from(back_start, "? help", Duration::from_secs(3));
    tui.wait_for_from(output_start, "Input sent", Duration::from_secs(10));
    let payload = "received=108,105,110,101,49,13,108,105,110,101,50,";
    tui.wait_for_from(output_start, payload, Duration::from_secs(10));
    let output = tui.output.lock().unwrap();
    let mut parser = vt100::Parser::new(24, 100, 0);
    parser.process(&output);
    let screen = parser.screen().contents();
    let complete_paste_inputs = screen.lines().filter(|line| line.contains(payload)).count();
    assert_eq!(
        complete_paste_inputs, 1,
        "the completed paste should arrive exactly once with all bytes intact; screen:\n{screen}"
    );
    assert!(
        !screen.contains("Input sent ·"),
        "acknowledgement must omit command contents"
    );
}

#[test]
#[cfg(unix)]
fn real_remote_keys_mode_allows_input_when_cluster_control_off() {
    let client_node = Node::start("keys-denied-client");
    let server_node = Node::start("keys-denied-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let control = server_node
        .command()
        .args(["cluster", "control", "off"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "cluster control failed: {control:?}"
    );
    server_node.start_named_session(
        "proof",
        "stty raw -echo; printf 'READY\\r\\n'; while :; do byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1 | tr -d ' '); case \"$byte\" in 121) printf '\\r\\ngot=y\\r\\n' ;; esac; done",
    );

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let server = registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap();
    server.endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let server_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, None);
    tui.wait_for(&server_label, Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\x1b[C").unwrap();
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"\x1b[B\r").unwrap();
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(3));
    tui.writer.write_all(b"\x1c").unwrap();
    tui.writer.write_all(b"k").unwrap();
    tui.wait_for(
        &format!("KEYS {server_label}/proof · Ctrl-\\ back"),
        Duration::from_secs(3),
    );

    let input_start = tui.output_len();
    tui.writer.write_all(b"y").unwrap();
    // Input is never gated by the resize/close control setting.
    tui.wait_for_from(input_start, "got=y", Duration::from_secs(5));
}

#[test]
fn driver_hosted_remote_tui_capture_shows_live_output_with_trailing_blanks() {
    let client_node = Node::start("driver-remote-client");
    let driver_node = Node::start("driver-remote-driver");
    let server_node = Node::start("driver-remote-server");
    let _client_listener = Listener::start(&client_node);
    let _server_listener = Listener::start(&server_node);
    let invitation = client_node
        .command()
        .args(["cluster", "invite"])
        .output()
        .unwrap();
    assert!(
        invitation.status.success(),
        "cluster invite failed: {invitation:?}"
    );
    let invitation_text = String::from_utf8(invitation.stdout).unwrap();
    let invite_output = invitation_text
        .lines()
        .find(|line| line.starts_with("  remuda cluster join "))
        .expect("printed join command")
        .trim();
    let join_command = invite_output
        .strip_prefix("remuda cluster join '")
        .and_then(|command| command.strip_suffix('\''))
        .expect("shell-quoted join command");
    let (fingerprint, join_line) = join_command
        .split_once("' '")
        .expect("separate fingerprint and join line");
    assert!(!fingerprint.contains('\''));
    assert!(!join_line.contains('\''));
    let join = server_node
        .command()
        .args(["cluster", "join", fingerprint, join_line])
        .output()
        .unwrap();
    assert!(join.status.success(), "cluster join failed: {join:?}");
    server_node.start_session("while :; do echo PR8-MARKER; sleep 1; done");

    let remote = format!(
        "exec env REMUDA_RUNTIME_DIR={} XDG_RUNTIME_DIR={} HOME={} XDG_CONFIG_HOME={} XDG_DATA_HOME={} XDG_CACHE_HOME={} XDG_STATE_HOME={} {} -s {} cluster remote",
        client_node.runtime.display(),
        client_node.runtime.display(),
        client_node.root.join("home").display(),
        client_node.root.join("config").display(),
        client_node.root.join("data").display(),
        client_node.root.join("cache").display(),
        client_node.state.display(),
        env!("CARGO_BIN_EXE_remuda"),
        client_node.name,
    );
    driver_node.start_named_session("screen", &remote);
    driver_node.start_named_session("tree", &remote);
    let capture = || match remuda::connection::local::request(
        &remuda::daemon::socket_path_in(&driver_node.runtime, &driver_node.name),
        &Request::Capture {
            name: "screen".into(),
        },
    )
    .unwrap()
    {
        Response::Screen(screen) => screen,
        other => panic!("unexpected screen capture response: {other:?}"),
    };
    std::thread::sleep(Duration::from_secs(3));
    for name in ["screen", "tree"] {
        for input in ["\\27[B", "\\27[C", "\\27[B"] {
            let lua = format!("remuda.insert('{name}', '{input}')");
            let result = driver_node.command().args(["-e", &lua]).output().unwrap();
            assert!(result.status.success(), "remuda.insert failed: {result:?}");
        }
    }
    let lua = "remuda.insert('screen', '\\r')";
    let result = driver_node.command().args(["-e", lua]).output().unwrap();
    assert!(result.status.success(), "remuda.insert failed: {result:?}");

    wait_for_capture_request(&server_node);
    std::thread::sleep(Duration::from_millis(500));

    let deadline = Instant::now() + Duration::from_secs(3);
    let screen = loop {
        let screen = capture();
        if screen.contains("remote live · reachable") {
            break screen;
        }
        assert!(
            Instant::now() < deadline,
            "remote session was not selected:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let in_pane = |l: &str| {
        l.split_once('│')
            .is_some_and(|(_, p)| p.starts_with("PR8-MARKER"))
    };
    assert!(
        screen.lines().any(in_pane),
        "driver-hosted 80x24 right pane omitted the live marker:\n{screen}"
    );
    assert!(
        screen.contains("PR8-MARKER"),
        "driver-hosted 80x24 screen pane omitted the live marker:\n{screen}"
    );
}

fn wait_for_capture_request(server_node: &Node) {
    let request_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = server_node
            .command()
            .args(["-e", "print(remuda.request_counts().capture_styled)"])
            .output()
            .unwrap();
        assert!(output.status.success(), "request count failed: {output:?}");
        let count = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or_default();
        if count > 0 {
            return;
        }
        assert!(
            Instant::now() < request_deadline,
            "remote pane never requested a screen capture"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn selected_remote_sync_keeps_last_screen_offline_and_resumes_after_listener_restart() {
    const BEFORE_DOWN: &str = "REMOTE_BEFORE_DOWN";
    const AFTER_RECONNECT: &str = "REMOTE_AFTER_RECONNECT";

    let client_node = Node::start("remote-client");
    // This legacy test requires sessions to exit with the daemon.
    let mut server_node = Node::start_with_env(
        "remote-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())],
    );
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let marker_before_down = server_node.root.join("emit-before-down");
    let shell = format!(
        "printf REMOTE_START; while [ ! -e '{}' ]; do sleep 0.02; done; while true; do printf '{BEFORE_DOWN}\\n'; sleep 0.1; done",
        marker_before_down.display(),
    );
    server_node.start_session(&shell);
    server_node.start_named_session("unselected", "printf SHOULD_NOT_CAPTURE; sleep 30");

    let server_public = server_node.public.clone();
    let address = listener.address;
    let timeouts = Duration::from_secs(25);
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: timeouts,
            total: timeouts,
        },
    );
    let transport = Arc::new(ClusterRemoteTransport::with_client(
        Zeroizing::new(client_node.private.clone()),
        client,
        move |_target| {
            Ok(ResolvedTarget {
                address,
                pinned_static_key: server_public.clone(),
            })
        },
    ));
    let label = remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    let target = RemoteTarget {
        name: label.clone(),
        registry_key: server_node.fingerprint(),
        addr_override: Some(address),
    };
    let poller = RemotePoller::new(vec![target.clone()], transport);
    let source = poller.source();
    let selection = poller.selection();
    poller.start().unwrap();

    wait_for(
        "initial list without screen",
        Duration::from_secs(10),
        || proof_session(source.as_ref()).is_some_and(|session| session.screen.is_none()),
    );
    selection.select(target.registry_key.clone(), "proof");
    wait_for("selected session screen", Duration::from_secs(10), || {
        proof_session(source.as_ref())
            .is_some_and(|session| session_text(&session).contains("REMOTE_START"))
    });
    let first_list = source.snapshot();
    let listed_sessions = &first_list.nodes[0].sessions;
    assert!(listed_sessions
        .iter()
        .any(|session| { session.name == "proof" && session.screen.is_some() }));
    assert!(listed_sessions
        .iter()
        .any(|session| { session.name == "unselected" && session.screen.is_none() }));
    fs::write(&marker_before_down, b"go").unwrap();
    wait_for("updated selected screen", Duration::from_secs(10), || {
        proof_session(source.as_ref())
            .is_some_and(|session| session_text(&session).contains(BEFORE_DOWN))
    });

    server_node.stop_daemon();
    wait_for(
        "daemon stop becomes stale with retained rows",
        Duration::from_secs(6),
        || {
            source
                .snapshot()
                .nodes
                .first()
                .is_some_and(|node| node.state == RemoteState::Stale && !node.expired)
        },
    );
    assert!(proof_session(source.as_ref())
        .is_some_and(|session| session_text(&session).contains(BEFORE_DOWN)));

    server_node.restart_daemon();
    listener.restart(&server_node);
    server_node.start_session("printf REMOTE_AFTER_RECONNECT; sleep 30");
    wait_for(
        "listener restart and screen recovery",
        Duration::from_secs(20),
        || {
            let snapshot = source.snapshot();
            snapshot.nodes.first().is_some_and(|node| {
                node.state == RemoteState::Reachable
                    && proof_session(source.as_ref())
                        .is_some_and(|session| session_text(&session).contains(AFTER_RECONNECT))
            })
        },
    );

    let old_instance = proof_session(source.as_ref()).unwrap().instance_id;
    server_node.restart_daemon();
    wait_for(
        "daemon restart removes prior instance",
        Duration::from_secs(10),
        || proof_session(source.as_ref()).is_none(),
    );
    server_node.start_session("printf REMOTE_NEW_INSTANCE; sleep 30");
    wait_for(
        "new daemon session is captured",
        Duration::from_secs(15),
        || {
            proof_session(source.as_ref()).is_some_and(|session| {
                session.instance_id != old_instance
                    && session.alive
                    && session_text(&session).contains("REMOTE_NEW_INSTANCE")
                    && !session_text(&session).contains("REMOTE_BEFORE_DOWN")
                    && !session_text(&session).contains("REMOTE_AFTER_RECONNECT")
            })
        },
    );
}

// Hosted sessions survive daemon loss; reconnect must preserve the instance,
// while an explicit close followed by name reuse must reject the stale target.
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_lines)]
fn hosted_remote_reconnect_preserves_instance_and_rejects_stale_close() {
    let client_node = Node::start("host-reconnect-client");
    let mut server_node = Node::start_with_env(
        "host-reconnect-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "1".into())],
    );
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let marker = server_node.root.join("after-reconnect");
    server_node.start_session(&format!(
        "printf HOST_BEFORE; while [ ! -e '{}' ]; do sleep 0.05; done; printf HOST_AFTER; sleep 60",
        marker.display(),
    ));
    server_node.start_named_session("unselected", "printf OTHER_SCREEN; sleep 60");
    let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
    wait_for("host registration", Duration::from_secs(10), || {
        matches!(remuda::connection::local::request(&socket, &Request::SessionHostBuilds),
            Ok(Response::SessionHostBuilds(builds)) if builds.iter().any(|b| b.name == "proof"))
    });
    let address = listener.address;
    let server_key = server_node.public.clone();
    let transport = Arc::new(ClusterRemoteTransport::with_client(
        Zeroizing::new(client_node.private.clone()),
        ClusterClient::system(),
        move |_| {
            Ok(ResolvedTarget {
                address,
                pinned_static_key: server_key.clone(),
            })
        },
    ));
    let fingerprint = server_node.fingerprint();
    let target = RemoteTarget {
        name: remuda::cluster::membership::addressing::node_label(&fingerprint),
        registry_key: fingerprint.clone(),
        addr_override: Some(address),
    };
    let poller = RemotePoller::new(vec![target], transport);
    let source = poller.source();
    poller.selection().select(fingerprint.clone(), "proof");
    poller.start().unwrap();
    wait_for("hosted initial screen", Duration::from_secs(15), || {
        proof_session(source.as_ref()).is_some_and(|s| session_text(&s).contains("HOST_BEFORE"))
    });
    let original = proof_session(source.as_ref()).unwrap().instance_id;
    assert!(!original.is_empty());
    assert!(source.snapshot().nodes[0]
        .sessions
        .iter()
        .any(|s| s.name == "unselected" && s.screen.is_none()));

    // A real remote TUI viewer may exit without ending the hosted session.
    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|n| n.node_fp == fingerprint)
        .unwrap()
        .endpoint = Some(address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();
    {
        let mut tui = RemoteTui::start(&client_node, Some(&format!("{fingerprint}/proof")));
        tui.wait_for("HOST_BEFORE", Duration::from_secs(15));
        tui.wait_for("Remuda >", Duration::from_secs(5));
        tui.writer.write_all(b"\x1c").unwrap();
        wait_for("remote tree focused", Duration::from_secs(5), || {
            !tui.screen_text().contains("Remuda >")
        });
        tui.writer.write_all(b"q").unwrap();
        wait_for("remote viewer detached", Duration::from_secs(5), || {
            tui.child.try_wait().unwrap().is_some()
        });
    }
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("local list failed")
    };
    assert!(rows
        .iter()
        .any(|s| s.name == "proof" && s.alive && s.instance_id.as_deref() == Some(&original)));

    server_node.stop_daemon();
    wait_for("host node stale", Duration::from_secs(10), || {
        source
            .snapshot()
            .nodes
            .first()
            .is_some_and(|n| n.state == RemoteState::Stale && !n.expired)
    });
    assert!(proof_session(source.as_ref())
        .is_some_and(|s| s.instance_id == original && session_text(&s).contains("HOST_BEFORE")));
    server_node.restart_daemon();
    listener.restart(&server_node);
    fs::write(marker, b"go").unwrap();
    wait_for(
        "same hosted instance resumed output",
        Duration::from_secs(20),
        || {
            source
                .snapshot()
                .nodes
                .first()
                .is_some_and(|n| n.state == RemoteState::Reachable)
                && proof_session(source.as_ref()).is_some_and(|s| {
                    s.instance_id == original && session_text(&s).contains("HOST_AFTER")
                })
        },
    );
    assert!(source.snapshot().nodes[0]
        .sessions
        .iter()
        .any(|s| s.name == "unselected" && s.screen.is_none()));

    let close = Request::Close {
        name: "proof".into(),
        instance_id: Some(original.clone()),
        confirm: Some(true),
    };
    assert_eq!(
        remuda::connection::local::request(&socket, &close).unwrap(),
        Response::Ok
    );
    wait_for(
        "closed instance disappears",
        Duration::from_secs(15),
        || proof_session(source.as_ref()).is_none(),
    );
    server_node.start_session("printf HOST_NEW; sleep 60");
    wait_for("new instance screen", Duration::from_secs(20), || {
        proof_session(source.as_ref()).is_some_and(|s| {
            s.instance_id != original
                && session_text(&s).contains("HOST_NEW")
                && !session_text(&s).contains("HOST_BEFORE")
        })
    });
    let replacement = proof_session(source.as_ref()).unwrap().instance_id;
    let stale = ClusterClient::system()
        .request(address, &server_node.public, &client_node.private, &close)
        .unwrap();
    assert!(
        matches!(&stale, Response::Error(reason) if reason.contains("session restarted")),
        "stale close must be refused due to replacement: {stale:?}"
    );
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("local list failed")
    };
    assert!(
        rows.iter().any(|s| s.name == "proof"
            && s.alive
            && s.instance_id.as_deref() == Some(&replacement)),
        "stale close must not kill replacement"
    );
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_lines)] // Keep the live-viewer lifecycle in one acceptance scenario.
fn live_remote_tui_recovers_same_hosted_session_after_peer_restart() {
    let client_node = Node::start("live-view-client");
    let mut server_node = Node::start_with_env(
        "live-view-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "1".into())],
    );
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let control = server_node
        .command()
        .args(["cluster", "control", "on"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "cluster control failed: {control:?}"
    );
    let marker = server_node.root.join("post-restart");
    server_node.start_session(&format!(
        "stty -echo; printf 'BEFORE_LIVE\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; printf 'AFTER_LIVE\\n'; while IFS= read -r line; do printf 'ECHO_LIVE:%s\\n' \"$line\"; done",
        marker.display()
    ));
    let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
    let instance = || {
        let Response::Sessions(rows) =
            remuda::connection::local::request(&socket, &Request::List).unwrap()
        else {
            panic!("local list failed")
        };
        rows.into_iter()
            .find(|s| s.name == "proof")
            .and_then(|s| s.instance_id)
            .unwrap()
    };
    let original = instance();
    assert!(!original.is_empty());
    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|n| n.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    let target = format!("{}/proof", server_node.fingerprint());
    let mut tui = RemoteTui::start(&client_node, Some(&target));
    let tui_pid = tui.pid;
    tui.wait_for("BEFORE_LIVE", Duration::from_secs(15));
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    tui.wait_for("Remuda >", Duration::from_secs(5));

    server_node.stop_daemon();
    tui.wait_for("remote live · stale", Duration::from_secs(20));
    assert!(
        tui.screen_text().contains("BEFORE_LIVE"),
        "last screen was not retained"
    );
    assert_eq!(tui.child.process_id(), Some(tui_pid));
    assert!(
        tui.child.try_wait().unwrap().is_none(),
        "viewer exited while peer was down"
    );

    server_node.restart_daemon();
    listener.restart(&server_node);
    assert_eq!(instance(), original, "hosted session changed instance");
    let offset = tui.output_len();
    fs::write(&marker, b"go").unwrap();
    tui.wait_for_from(offset, "AFTER_LIVE", Duration::from_secs(25));
    tui.wait_for("remote live · reachable", Duration::from_secs(20));
    assert_eq!(tui.child.process_id(), Some(tui_pid));
    assert!(
        tui.child.try_wait().unwrap().is_none(),
        "viewer exited during recovery"
    );

    let offset = tui.output_len();
    tui.writer.write_all(b"once-after-recovery\r").unwrap();
    tui.wait_for_from(
        offset,
        "ECHO_LIVE:once-after-recovery",
        Duration::from_secs(15),
    );
    assert_eq!(instance(), original);
}

#[test]
fn selected_remote_session_with_hangul_text_syncs_within_the_frame_limit() {
    const HANGUL: &str = "안녕하세요 한글 패널 내용";
    let client_node = Node::start("hangul-client");
    let server_node = Node::start("hangul-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session(&format!("printf '{HANGUL}\\n'; sleep 600"));
    // A wide pane: blank cells alone used to overflow the Noise frame.
    let out = server_node
        .command()
        .args(["resize", "proof", "500", "130"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let server_public = server_node.public.clone();
    let address = listener.address;
    let transport = Arc::new(ClusterRemoteTransport::with_client(
        Zeroizing::new(client_node.private.clone()),
        ClusterClient::with_timeouts(
            Arc::new(SystemWallClock::new()),
            ClientTimeouts {
                connect: Duration::from_secs(2),
                read: Duration::from_secs(25),
                total: Duration::from_secs(25),
            },
        ),
        move |_target| {
            Ok(ResolvedTarget {
                address,
                pinned_static_key: server_public.clone(),
            })
        },
    ));
    let target = RemoteTarget {
        name: remuda::cluster::membership::addressing::node_label(&server_node.fingerprint()),
        registry_key: server_node.fingerprint(),
        addr_override: Some(address),
    };
    let poller = RemotePoller::new(vec![target.clone()], transport);
    let source = poller.source();
    poller
        .selection()
        .select(target.registry_key.clone(), "proof");
    poller.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let session = proof_session(source.as_ref());
        if session
            .as_ref()
            .is_some_and(|s| session_text(s).contains("안녕하세요"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no Hangul screen; last_error = {:?}",
            session.map(|s| s.last_error)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn selected_remote_session_shows_a_change_soon_after_the_previous_one() {
    let client_node = Node::start("cadence-client");
    let server_node = Node::start("cadence-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let marks = server_node.root.join("marks");
    fs::create_dir_all(&marks).unwrap();
    server_node.start_session(&format!(
        "printf READY; i=1; while true; do while [ ! -e '{}/m'$i ]; do sleep 0.01; done; printf ' <M'$i'>'; i=$((i+1)); done",
        marks.display()
    ));
    let server_public = server_node.public.clone();
    let address = listener.address;
    let timeouts = Duration::from_secs(25);
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: timeouts,
            total: timeouts,
        },
    );
    let transport = Arc::new(ClusterRemoteTransport::with_client(
        Zeroizing::new(client_node.private.clone()),
        client,
        move |_target| {
            Ok(ResolvedTarget {
                address,
                pinned_static_key: server_public.clone(),
            })
        },
    ));
    let target = RemoteTarget {
        name: remuda::cluster::membership::addressing::node_label(&server_node.fingerprint()),
        registry_key: server_node.fingerprint(),
        addr_override: Some(address),
    };
    let poller = RemotePoller::new(vec![target.clone()], transport);
    let source = poller.source();
    poller
        .selection()
        .select(target.registry_key.clone(), "proof");
    poller.start().unwrap();
    wait_for("selected session screen", Duration::from_secs(10), || {
        proof_session(source.as_ref())
            .is_some_and(|session| session_text(&session).contains("READY"))
    });
    // Before #622 the next poll waited 2s after each delivery: ~1.5s here.
    for mark in 1..=3 {
        std::thread::sleep(Duration::from_millis(500));
        let needle = format!("<M{mark}>");
        let start = Instant::now();
        fs::write(marks.join(format!("m{mark}")), b"").unwrap();
        wait_for(&needle, Duration::from_secs(10), || {
            proof_session(source.as_ref())
                .is_some_and(|session| session_text(&session).contains(&needle))
        });
        let latency = start.elapsed();
        assert!(
            latency < Duration::from_millis(1000),
            "{needle} after {latency:?}"
        );
    }
}

#[test]
fn switching_away_from_a_quiet_selected_session_does_not_wait_out_its_sync() {
    let client_node = Node::start("switch-client");
    let server_node = Node::start("switch-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session("printf QUIET_PROOF; sleep 60");
    server_node.start_named_session("other", "printf OTHER_SCREEN; sleep 60");
    let server_public = server_node.public.clone();
    let address = listener.address;
    let timeouts = Duration::from_secs(25);
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: timeouts,
            total: timeouts,
        },
    );
    let transport = Arc::new(ClusterRemoteTransport::with_client(
        Zeroizing::new(client_node.private.clone()),
        client,
        move |_target| {
            Ok(ResolvedTarget {
                address,
                pinned_static_key: server_public.clone(),
            })
        },
    ));
    let target = RemoteTarget {
        name: remuda::cluster::membership::addressing::node_label(&server_node.fingerprint()),
        registry_key: server_node.fingerprint(),
        addr_override: Some(address),
    };
    let poller = RemotePoller::new(vec![target.clone()], transport);
    let source = poller.source();
    let selection = poller.selection();
    selection.select(target.registry_key.clone(), "proof");
    poller.start().unwrap();
    wait_for("quiet selected screen", Duration::from_secs(10), || {
        proof_session(source.as_ref())
            .is_some_and(|session| session_text(&session).contains("QUIET_PROOF"))
    });
    // Let the follow-up Sync on the quiet session start its long-poll.
    std::thread::sleep(Duration::from_millis(500));
    selection.select(target.registry_key.clone(), "other");
    let start = Instant::now();
    wait_for("switched screen", Duration::from_secs(30), || {
        source.snapshot().nodes.first().is_some_and(|node| {
            node.sessions.iter().any(|session| {
                session.name == "other" && session_text(session).contains("OTHER_SCREEN")
            })
        })
    });
    let waited = start.elapsed();
    // A 20s Sync hold made this take ~20s before the hold was bounded.
    assert!(waited < Duration::from_secs(5), "switch took {waited:?}");
}

#[test]
fn remote_lua_session_view_binds_the_display_to_the_exact_peer_session() {
    let client_node = Node::start("view-client");
    let server_node = Node::start("view-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_named_session("proof", "sleep 30");
    let config = server_node.command().args(["-e", "remuda.session_list_decorate = function(s) return {layout='compact', agent_kind='codex', description='model · 42%'} end"]).output().unwrap();
    assert!(config.status.success(), "{config:?}");
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: Duration::from_secs(3),
            total: Duration::from_secs(3),
        },
    );
    let reply = client
        .request(
            listener.address,
            &server_node.public,
            &client_node.private,
            &Request::RenderedSessionList { width: 40 },
        )
        .unwrap();
    let Response::RenderedSessionList(view) = reply else {
        panic!("unexpected response {reply:?}");
    };
    let checked = view.validate_for_display(None, 40).unwrap();
    assert_eq!(checked.sessions().len(), 1);
    assert_eq!(checked.sessions()[0].name, "proof");
    assert!(checked.sessions()[0].instance_id.is_some());
    assert!(checked.entries()[0].lines[0].contains("codex"));
    assert!(checked.entries()[0].lines[0].contains("model · 42%"));
}

#[test]
fn remote_node_pane_shows_the_peer_lua_decorated_session_list() {
    let client_node = Node::start("view-ui-client");
    let server_node = Node::start("view-ui-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_named_session("proof", "sleep 30");
    let config = server_node.command().args(["-e", "remuda.session_list_decorate = function(s) return {layout='compact', activity='working', agent_kind='codex', description='MODELTEST'} end"]).output().unwrap();
    assert!(config.status.success(), "{config:?}");
    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    let tui = RemoteTui::start(&client_node, Some(&server_node.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(10));
    tui.wait_for("MODELTEST", Duration::from_secs(10));
    assert!(tui.screen_text().contains("codex"));
    assert!(tui.screen_text().contains("🏇"));
}

#[test]
fn real_remote_cluster_tree_paints_the_peer_hierarchy_and_falls_back_on_fault() {
    const DETAIL: &str = "R1DETAIL";
    let client_node = Node::start("r1-client");
    let mut server_node = Node::start("r1-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    let config = server_node
        .command()
        .args([
            "-e",
            include_str!("fixtures/cluster_remote/real_remote_cluster_tree_paints_the_peer_hierarchy_and_falls_back_on_fault.lua"),
        ])
        .output()
        .unwrap();
    assert!(config.status.success(), "{config:?}");
    server_node.start_named_session("tree-parent", "sleep 30");
    server_node.start_named_session("tree-child", "sleep 30");

    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();

    let target = format!("{}/tree-parent", server_node.fingerprint());
    let tui = RemoteTui::start(&client_node, Some(&target));
    tui.wait_for(DETAIL, Duration::from_secs(15));
    tui.wait_for("remote live · reachable", Duration::from_secs(10));
    let screen = tui.screen_text();
    assert_eq!(
        screen.matches(DETAIL).count(),
        2,
        "both remote sessions paint the peer detail:\n{screen}"
    );
    let child = screen
        .lines()
        .find(|line| line.contains("tree-child"))
        .unwrap();
    assert!(
        child.starts_with("       ●  tree-child"),
        "remote depth is preserved: {child:?}"
    );
    assert!(
        screen.find("tree-parent").unwrap() < screen.find("tree-child").unwrap(),
        "remote order follows the peer view:\n{screen}"
    );
    assert!(
        screen.contains("tree-parent"),
        "the selected remote target is shown:\n{screen}"
    );

    // Fault: the peer goes away. The last rows and their rendered view are
    // retained and labelled stale with their age; a brief outage must not
    // degrade the rows to a plain fallback and then repaint them.
    server_node.stop_daemon();
    wait_for("remote stale label", Duration::from_secs(20), || {
        let screen = tui.screen_text();
        screen.contains("tree-parent")
            && screen.contains(DETAIL)
            && screen.contains("remote live · stale")
    });
    assert!(tui.screen_text().contains("tree-child"));
}

#[test]
fn ipad_standby_accepts_only_scoped_read_grants_from_its_pinned_writer() {
    ipad_operator_standby_case(false, false);
}

#[test]
fn ipad_terminal_operator_can_send_fresh_input_after_gateway_loss() {
    ipad_operator_standby_case(true, false);
}

#[test]
fn ipad_document_operator_can_read_a_published_document_after_gateway_loss() {
    ipad_operator_standby_case(false, true);
}

const INBOX_TEST_OWNER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn write_private_cluster_file(node: &Node, file: &str, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    let path = node.state.join("remuda/cluster").join(file);
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn native_inbox_grant_preserves_existing_mailbox_and_paired_routes() {
    use serde_json::{json, Value};

    let owner = Node::start("inbox-grant-owner");
    let home = Node::start("inbox-grant-home");
    admit_pair(&owner, &home);
    let home_id = home.fingerprint();
    let owner_id = owner.fingerprint();
    let home_label = remuda::cluster::membership::addressing::node_label(&home_id);
    let mailbox_file = owner.state.join("remuda/cluster/browser-owner-mailbox");
    let grants_name = "operator-inbox.json";
    let grants_file = owner.state.join("remuda/cluster").join(grants_name);
    write_private_cluster_file(&owner, "browser-owner-mailbox", INBOX_TEST_OWNER.as_bytes());
    let original = json!({
        "routes": {"paired": &owner_id},
        "mailboxes": {"paired": {"mailbox_id": INBOX_TEST_OWNER, "gateways": [&owner_id]}},
        "destinations": {"paired": [&owner_id]},
        "native_destinations": [&home_id],
        "native_legacy_home": &home_id,
        "native_owners": {},
        "prefer_node_inbox": false,
    });
    write_private_cluster_file(&owner, grants_name, &serde_json::to_vec(&original).unwrap());

    let run = |action: &str, target: &str| {
        owner
            .command()
            .args(["cluster", "inbox", action, target])
            .output()
            .unwrap()
    };
    let persisted =
        || -> Value { serde_json::from_slice(&fs::read(&grants_file).unwrap()).unwrap() };
    let granted = run("grant", &home_label);
    assert!(granted.status.success(), "grant: {granted:?}");
    assert!(!String::from_utf8_lossy(&granted.stdout).contains(INBOX_TEST_OWNER));
    assert!(run("grant", &home_id).status.success());
    let mut expected = original.clone();
    expected["native_owners"][&home_id] = json!(INBOX_TEST_OWNER);
    assert_eq!(persisted(), expected);
    assert!(!run("grant", &owner_id).status.success());
    assert_eq!(persisted(), expected);
    assert_eq!(fs::read_to_string(mailbox_file).unwrap(), INBOX_TEST_OWNER);

    let mut different = expected;
    different["native_owners"][&home_id] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAW");
    write_private_cluster_file(
        &owner,
        grants_name,
        &serde_json::to_vec(&different).unwrap(),
    );
    assert!(!run("grant", &home_id).status.success());
    assert_eq!(persisted(), different);
    let mut revoked = original.clone();
    revoked["native_denied"] = json!([&home_id]);
    assert!(run("revoke", &home_id).status.success());
    assert_eq!(persisted(), revoked);
    assert!(run("revoke", &home_id).status.success());
    assert_eq!(persisted(), revoked);
    fs::remove_file(&grants_file).unwrap();
    assert!(run("revoke", &home_id).status.success());
    assert_eq!(persisted(), json!({"native_denied": [&home_id]}));
    assert!(run("grant", &home_id).status.success());
    assert_eq!(
        persisted(),
        json!({"native_owners": {(&home_id): INBOX_TEST_OWNER}})
    );
}

struct PairedInboxFixture {
    primary: Node,
    standby: Node,
    home: Node,
    profile: remuda::cluster::operator::pairing::PairedProfile,
    device: snow::Keypair,
}

impl PairedInboxFixture {
    fn start(home: Node) -> Self {
        Self::start_with_issuer(home, Node::start("inbox-issuer"))
    }

    fn start_with_issuer(home: Node, primary: Node) -> Self {
        let standby = Node::start("inbox-standby");
        admit_nodes(&[&primary, &standby, &home]);
        let primary_listener = Listener::start(&primary);
        let standby_listener = Listener::start(&standby);
        let home_listener = Listener::start(&home);
        point_client_at(&primary, &standby, &standby_listener);
        point_client_at(&primary, &home, &home_listener);
        point_client_at(&standby, &home, &home_listener);
        write_private_cluster_file(&standby, "operator-grant-writer", &primary.public);
        let (profile, device) = Self::enroll_device(&primary, &standby, primary_listener.address);
        Self {
            primary,
            standby,
            home,
            profile,
            device,
        }
    }

    fn enroll_device(
        primary: &Node,
        standby: &Node,
        address: SocketAddr,
    ) -> (
        remuda::cluster::operator::pairing::PairedProfile,
        snow::Keypair,
    ) {
        use remuda::cluster::membership::{invitation::OperatorJoinLine, join};
        use remuda::cluster::operator::pairing::PairedProfile;
        use remuda_core::WallClock;

        let invited = primary
            .command()
            .args([
                "cluster",
                "invite",
                "--standby",
                &standby.fingerprint(),
                "--addr",
                &address.to_string(),
                "--terminal",
                "--documents",
            ])
            .output()
            .unwrap();
        assert!(invited.status.success(), "{invited:?}");
        let invite =
            OperatorJoinLine::decode(std::str::from_utf8(&invited.stdout).unwrap().trim()).unwrap();
        let device = browser_test_key();
        let key = &device.private;
        let lease = join::pair_operator(
            &invite,
            &primary.fingerprint(),
            key,
            SystemWallClock::new().unix_seconds() as i64,
        )
        .unwrap()
        .unwrap();
        assert!(lease.terminal_input && lease.documents);
        let profile = PairedProfile {
            address,
            issuer: primary.fingerprint(),
            issuer_key: primary.public.as_slice().try_into().unwrap(),
            standby: Some(lease),
            standby_fingerprint: Some(standby.fingerprint()),
        };
        (profile, device)
    }

    fn allow_routes(&self) {
        let device = encoding::fingerprint(&self.device.public);
        let home = self.home.fingerprint();
        let routes = serde_json::to_vec(&serde_json::json!({"routes": {device: home}})).unwrap();
        write_private_cluster_file(&self.primary, "operator-inbox.json", &routes);
        write_private_cluster_file(&self.standby, "operator-inbox.json", &routes);
    }

    fn allow_gateways(&self, gateways: Vec<String>) {
        let device = encoding::fingerprint(&self.device.public);
        let grant = serde_json::to_vec(&serde_json::json!({
            "mailboxes": {device: {"mailbox_id": INBOX_TEST_OWNER, "gateways": gateways}}
        }))
        .unwrap();
        write_private_cluster_file(&self.home, "operator-inbox.json", &grant);
    }

    fn client(&self, address: SocketAddr) -> remuda::cluster::operator::pairing::PairedConnection {
        use remuda::cluster::operator::pairing::PairedConnection;
        let key = self.device.private.clone();
        PairedConnection::new(
            self.profile_at(address),
            Arc::new(SystemWallClock::new()),
            move || Ok(Zeroizing::new(key.clone())),
        )
    }

    fn profile_at(&self, address: SocketAddr) -> remuda::cluster::operator::pairing::PairedProfile {
        remuda::cluster::operator::pairing::PairedProfile {
            address,
            issuer: self.profile.issuer.clone(),
            issuer_key: self.profile.issuer_key,
            standby: self.profile.standby.clone(),
            standby_fingerprint: self.profile.standby_fingerprint.clone(),
        }
    }
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // A single operator thread is shared by all three callers.
fn explicit_relay_home_shares_a_butler_thread_with_local_operator() {
    use remuda::cluster::operator::pairing::PairedConnection;
    use remuda::workspace::inbox::{Inbox, NativeInbox};
    use remuda_core::workspace::inbox::InboxOp;
    use serde_json::{json, Value};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = Node::start_with_env(
        "session-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    let primary = Node::start_with_env(
        "inbox-gateway",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAW".into(),
        )],
    );
    let fixture = PairedInboxFixture::start_with_issuer(home, primary);
    let boot = |node: &Node, script: &str| {
        install_butler_mod(node, &repo);
        let script = serde_json::to_string(script).unwrap();
        eval_node(
            node,
            &format!(
                "remuda._butler_argv={{'sh','-c',{script}}}; remuda._butler_skip_relay=true; remuda.exec('butler')"
            ),
        );
    };
    boot(&fixture.primary, "sleep 60");
    let reply_path = fixture.home.root.join("node-owned-reply");
    boot(
        &fixture.home,
        &format!(
            r#"while IFS= read -r line; do
                case "$line" in
                    'reply '*) '{}' -s '{}' butler reply "${{line#reply }}" 'M1 reply' > '{}' 2>&1 ;;
                esac
            done"#,
            fixture.home.binary.display(),
            fixture.home.name,
            reply_path.display(),
        ),
    );
    let local_socket = remuda::daemon::socket_path_in(&fixture.home.runtime, &fixture.home.name);
    let local = NativeInbox::new(&local_socket);
    let gateway = NativeInbox::new(&remuda::daemon::socket_path_in(
        &fixture.primary.runtime,
        &fixture.primary.name,
    ));
    let instance_id = local_rows(&local_socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let decode = |reply| {
        let Response::Value(value) = reply else {
            panic!("unexpected inbox response: {reply:?}");
        };
        serde_json::from_str::<Value>(&value).unwrap()
    };
    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: None,
    };
    let gateway_before = decode(gateway.request(archive.clone()).unwrap());
    let list = InboxOp::List {
        node: None,
        session: "butler".into(),
        instance_id: instance_id.clone(),
        after_seq: None,
    };
    let home = fixture.home.fingerprint();
    let primary = fixture.primary.fingerprint();
    let phone = fixture.client(fixture.profile.address);
    let (tablet_profile, tablet_key) = PairedInboxFixture::enroll_device(
        &fixture.primary,
        &fixture.standby,
        fixture.profile.address,
    );
    let phone_id = encoding::fingerprint(&fixture.device.public);
    let tablet_id = encoding::fingerprint(&tablet_key.public);
    let tablet = PairedConnection::new(
        tablet_profile,
        Arc::new(SystemWallClock::new()),
        move || Ok(Zeroizing::new(tablet_key.private.clone())),
    );
    assert_eq!(phone.inbox_home(), primary);
    let routes = json!({"routes": {(&phone_id): &home, (&tablet_id): &home}});
    write_private_cluster_file(
        &fixture.primary,
        "operator-inbox.json",
        &serde_json::to_vec(&routes).unwrap(),
    );
    let deny = |client: &PairedConnection| {
        assert!(matches!(
            client.inbox_request(&home, &list, None).unwrap(),
            Response::Error(reason) if reason.contains("operator inbox access denied")
        ));
    };
    fixture.allow_gateways(vec![fixture.standby.fingerprint()]);
    deny(&phone);
    fixture.allow_gateways(vec![primary.clone()]);
    deny(&tablet);
    let mailbox = json!({"mailbox_id": INBOX_TEST_OWNER, "gateways": [&primary]});
    let grants = json!({"mailboxes": {(&phone_id): &mailbox, (&tablet_id): &mailbox}});
    write_private_cluster_file(
        &fixture.home,
        "operator-inbox.json",
        &serde_json::to_vec(&grants).unwrap(),
    );

    let first = InboxOp::Send {
        node: None,
        session: "butler".into(),
        instance_id,
        text: "original at M1".into(),
        subject: None,
    };
    let posted = || {
        phone
            .inbox_request(&home, &first, Some("node-owned-inbox-send"))
            .unwrap()
    };
    let sent = decode(posted());
    assert_eq!(decode(posted()), sent);
    let original_id = sent["message_id"].as_str().unwrap();
    assert_eq!(
        remuda::connection::local::request(
            &local_socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("reply {original_id}")
            },
        )
        .unwrap(),
        Response::Ok,
    );
    wait_for(
        "M1 registered session replied",
        Duration::from_secs(15),
        || fs::read_to_string(&reply_path).is_ok_and(|reply| !reply.trim().is_empty()),
    );
    let reply = fs::read_to_string(reply_path).unwrap();
    assert!(reply.starts_with("queued "), "{reply}");
    let reply_id = reply.split_whitespace().nth(1).unwrap();
    let tablet_list = || decode(tablet.inbox_request(&home, &list, None).unwrap());
    let before = tablet_list();
    assert_eq!(before, decode(local.request(list.clone()).unwrap()));
    let rows = before["messages"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .filter(|row| row["message_id"] == original_id)
            .count(),
        1
    );
    let received = rows
        .iter()
        .find(|row| row["message_id"] == reply_id)
        .unwrap();
    assert_eq!(received["thread_id"], original_id);
    assert_eq!(received["in_reply_to"], original_id);
    assert_eq!(received["text"], "M1 reply");
    assert_eq!(received["is_read"], false);
    let open = InboxOp::Open {
        message_id: reply_id.into(),
    };
    assert_eq!(decode(local.request(open).unwrap())["is_read"], true);
    let after = tablet_list();
    assert_eq!(
        after,
        decode(phone.inbox_request(&home, &list, None).unwrap())
    );
    let rows = after["messages"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row["message_id"] == reply_id)
            .unwrap()["is_read"],
        true
    );
    assert_eq!(decode(gateway.request(archive).unwrap()), gateway_before);
}

fn assert_inbox_access_denied(
    client: &dyn remuda::workspace::inbox::Inbox,
    destination: &str,
    list: &remuda_core::workspace::inbox::InboxOp,
) {
    let response = client.request_at(destination, list.clone(), None).unwrap();
    assert!(
        matches!(&response, Response::Error(error) if error.contains("access denied")),
        "unexpected inbox response: {response:?}"
    );
}

fn read_scoped_conversation(
    client: &dyn remuda::workspace::inbox::Inbox,
    selection: &remuda::workspace::inbox::Selection,
) -> (
    remuda::workspace::inbox::ConversationSources,
    Vec<remuda::workspace::inbox::Message>,
) {
    use remuda::workspace::inbox::{ConversationSources, PageMove, Reply, Request as Mail};

    let sources = ConversationSources::discover(client, selection)
        .unwrap()
        .unwrap();
    let mut messages = Vec::new();
    for source in &sources.all {
        let Reply::Page(page) = Mail::Page(None, PageMove::Current)
            .read_at(client, source, Some(selection))
            .unwrap_or_else(|error| panic!("{}", error.message))
        else {
            panic!("expected a conversation page");
        };
        messages.extend(page.messages);
    }
    (sources, messages)
}

fn assert_scoped_conversation_history(
    messages: &[remuda::workspace::inbox::Message],
    legacy: (&str, &str),
    read_reply: (&str, &str),
) {
    assert!(messages
        .iter()
        .any(|row| row.message_id == legacy.0 && row.storage_node() == Some(legacy.1)));
    assert!(messages.iter().any(|row| {
        row.message_id == read_reply.0 && row.storage_node() == Some(read_reply.1) && row.is_read
    }));
}

fn assert_scoped_conversation_rollback(
    desktop: &dyn remuda::workspace::inbox::Inbox,
    tablet: &dyn remuda::workspace::inbox::Inbox,
    selection: &remuda::workspace::inbox::Selection,
    preferred: &remuda::workspace::inbox::InboxSource,
    gateway: &str,
    original: &str,
) {
    use remuda::workspace::inbox::{Reply, Request as Mail};

    let home = selection.peer.as_deref().unwrap();
    assert_eq!(preferred.destination(), home);
    let Reply::Sent {
        message_id: after_rollback,
        ..
    } = (Mail::Send {
        text: "new thread after rollback".into(),
        reply_to: None,
        subject: None,
    })
    .prepare_new_thread(desktop, selection, preferred)
    .unwrap_or_else(|error| panic!("{}", error.message))
    .execute(desktop)
    .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("legacy inbox should remain writable after rollback");
    };
    let (rolled_back, messages) = read_scoped_conversation(tablet, selection);
    assert_eq!(
        rolled_back.new_thread_source().unwrap().destination(),
        gateway
    );
    assert!(messages
        .iter()
        .any(|row| row.message_id == after_rollback && row.storage_node() == Some(gateway)));
    assert!(messages
        .iter()
        .any(|row| row.thread_id == original && row.storage_node() == Some(home)));
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // One thread crosses the paired and native admission surfaces.
fn owner_pairing_and_native_desktop_share_a_scoped_butler_thread() {
    use remuda::workspace::inbox::{
        ConversationSources, Inbox, NativeInbox, PairedInbox, Reply, Request as Mail, Selection,
    };
    use remuda_core::workspace::inbox::InboxOp;
    use serde_json::{json, Value};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let session_node = Node::start_with_env(
        "scoped-session-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    let gateway = Node::start("scoped-gateway");
    let desktop = Node::start("scoped-desktop");
    admit_nodes(&[&session_node, &gateway, &desktop]);
    let session_listener = Listener::start(&session_node);
    let gateway_listener = Listener::start(&gateway);
    point_client_at(&gateway, &session_node, &session_listener);
    point_client_at(&desktop, &session_node, &session_listener);
    point_client_at(&desktop, &gateway, &gateway_listener);
    let (phone, phone_key) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let (tablet, tablet_key) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let (unlinked, _) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let (phone, tablet, unlinked) = (
        PairedInbox(phone),
        PairedInbox(tablet),
        PairedInbox(unlinked),
    );

    let boot = |node: &Node, script: &str| {
        install_butler_mod(node, &repo);
        let script = serde_json::to_string(script).unwrap();
        eval_node(node, &format!("remuda._butler_argv={{'sh','-c',{script}}}; remuda._butler_skip_relay=true; remuda.exec('butler')"));
    };
    boot(&gateway, "sleep 60");
    let reply_path = session_node.root.join("scoped-reply");
    boot(
        &session_node,
        &format!(
            r#"while IFS= read -r line; do
            case "$line" in
                'reply '*) '{}' -s '{}' butler reply "${{line#reply }}" 'session reply' > '{}' 2>&1 ;;
            esac
        done"#,
            session_node.binary.display(),
            session_node.name,
            reply_path.display()
        ),
    );
    let session_socket = remuda::daemon::socket_path_in(&session_node.runtime, &session_node.name);
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(
        &desktop.runtime,
        &desktop.name,
    ));
    let instance_id = local_rows(&session_socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let gateway_id = gateway.fingerprint();
    let home = session_node.fingerprint();
    let desktop_id = desktop.fingerprint();
    let phone_id = encoding::fingerprint(&phone_key);
    let tablet_id = encoding::fingerprint(&tablet_key);
    let write_config = |node, value| {
        write_private_cluster_file(
            node,
            "operator-inbox.json",
            &serde_json::to_vec(&value).unwrap(),
        )
    };
    write_config(
        &gateway,
        json!({"destinations": {(&phone_id): [&home], (&tablet_id): [&home]}}),
    );
    write_config(
        &desktop,
        json!({"native_destinations": [&home, &gateway_id], "native_legacy_home": &gateway_id}),
    );
    let mailbox = json!({"mailbox_id": INBOX_TEST_OWNER, "gateways": [&gateway_id]});
    let grant = |native_owners| {
        json!({
            "mailboxes": {(&phone_id): &mailbox, (&tablet_id): &mailbox},
            "native_owners": native_owners,
        })
    };
    write_config(&session_node, grant(json!({})));
    let phone_routes = phone.routes().unwrap();
    assert_eq!(
        phone_routes.legacy_home.as_deref(),
        Some(gateway_id.as_str())
    );
    assert!(phone_routes.destinations.contains(&home));
    assert!(phone_routes.prefer_node_inbox);
    assert!(!unlinked.routes().unwrap().destinations.contains(&home));
    let native_routes = native.routes().unwrap();
    assert_eq!(
        native_routes.local_home.as_deref(),
        Some(desktop_id.as_str())
    );
    assert_eq!(
        native_routes.legacy_home.as_deref(),
        Some(gateway_id.as_str())
    );
    assert!(native_routes.destinations.contains(&home));
    assert!(native_routes.prefer_node_inbox);

    let decode = |response| {
        let Response::Value(value) = response else {
            panic!("unexpected response: {response:?}")
        };
        serde_json::from_str::<Value>(&value).unwrap()
    };
    let list = InboxOp::List {
        node: None,
        session: "butler".into(),
        instance_id: instance_id.clone(),
        after_seq: None,
    };
    decode(native.request_at(&home, list.clone(), None).unwrap());
    assert_inbox_access_denied(&unlinked, &home, &list);
    write_config(
        &session_node,
        grant(json!({(&desktop_id): INBOX_TEST_OWNER})),
    );
    let gateway_mailbox = eval_node(&gateway, "return remuda.cluster.owner_mailbox_id()");
    let mut gateway_links = json!({
        "destinations": {(&phone_id): [&home], (&tablet_id): [&home]},
        "native_owners": {(&desktop_id): &gateway_mailbox},
    });
    let mut desktop_links = json!({
        "native_destinations": [&home, &gateway_id],
        "native_legacy_home": &gateway_id,
    });
    write_config(&gateway, gateway_links.clone());
    write_config(&desktop, desktop_links.clone());
    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: None,
    };
    let legacy = decode(
        phone
            .request(InboxOp::Send {
                node: Some(home.clone()),
                session: "butler".into(),
                instance_id: instance_id.clone(),
                text: "existing thread on the gateway".into(),
                subject: None,
            })
            .unwrap(),
    );
    let legacy_id = legacy["message_id"].as_str().unwrap();
    wait_for(
        "gateway legacy thread delivered",
        Duration::from_secs(15),
        || {
            eval_node(
                &gateway,
                &format!("return remuda._butler_peer_outbox.status('{legacy_id}')"),
            ) == "accepted"
        },
    );
    let old_gateway_archive = decode(phone.request(archive.clone()).unwrap());
    assert_eq!(
        decode(
            native
                .request_at(&gateway_id, archive.clone(), None)
                .unwrap()
        ),
        old_gateway_archive
    );
    assert_eq!(
        decode(native.request_at(&home, list.clone(), None).unwrap()),
        decode(phone.request_at(&home, list.clone(), None).unwrap())
    );

    let selection = Selection {
        peer: Some(home.clone()),
        name: "butler".into(),
        instance: instance_id.clone(),
    };
    let sources = ConversationSources::discover(&phone, &selection)
        .unwrap()
        .unwrap();
    let preferred = sources.new_thread_source().unwrap();
    assert_eq!(preferred.destination(), home);
    let mail = Mail::Send {
        text: "from paired owner".into(),
        reply_to: None,
        subject: None,
    };
    let Reply::Sent {
        message_id: original,
        queued: false,
    } = mail
        .prepare_new_thread(&phone, &selection, preferred)
        .unwrap_or_else(|error| panic!("{}", error.message))
        .execute(&phone)
        .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("new thread must be committed to the session inbox");
    };
    assert_eq!(
        remuda::connection::local::request(
            &session_socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("reply {original}")
            }
        )
        .unwrap(),
        Response::Ok
    );
    wait_for("scoped session replied", Duration::from_secs(15), || {
        fs::read_to_string(&reply_path).is_ok_and(|reply| !reply.trim().is_empty())
    });
    let reply_line = fs::read_to_string(reply_path).unwrap();
    assert!(reply_line.starts_with("queued "), "{reply_line}");
    let reply_id = reply_line.split_whitespace().nth(1).unwrap();
    let open = InboxOp::Open {
        message_id: reply_id.into(),
    };
    assert_eq!(
        decode(native.request_at(&home, open, None).unwrap())["is_read"],
        true
    );

    let follow_up = InboxOp::Reply {
        node: None,
        session: "butler".into(),
        instance_id,
        message_id: reply_id.into(),
        text: "from native desktop".into(),
    };
    let (proxy, lost) = drop_next_gateway_response(session_listener.address);
    point_client_at(&desktop, &session_node, &Listener { address: proxy });
    let send_again = || {
        native
            .request_at(&home, follow_up.clone(), Some("scoped-desktop-follow-up"))
            .unwrap()
    };
    assert_eq!(send_again(), Response::Uncertain);
    lost.join().unwrap();
    point_client_at(&desktop, &session_node, &session_listener);
    let replay = decode(send_again());
    assert_eq!(
        replay,
        decode(
            phone
                .request_at(&home, follow_up, Some("scoped-desktop-follow-up"))
                .unwrap()
        )
    );

    let history = decode(tablet.request_at(&home, list.clone(), None).unwrap());
    assert_eq!(
        history,
        decode(native.request_at(&home, list, None).unwrap())
    );
    let rows = history["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .any(|row| row["message_id"] == reply_id && row["is_read"] == true));
    assert_eq!(
        rows.iter()
            .filter(|row| row["message_id"] == replay["message_id"] && row["thread_id"] == original)
            .count(),
        1
    );
    assert_eq!(
        decode(phone.request(archive.clone()).unwrap()),
        old_gateway_archive
    );

    let read_stores = |client: &dyn Inbox| read_scoped_conversation(client, &selection);
    let (desktop_sources, desktop_messages) = read_stores(&native);
    let (_, mobile_messages) = read_stores(&tablet);
    for messages in [&desktop_messages, &mobile_messages] {
        assert_scoped_conversation_history(messages, (legacy_id, &gateway_id), (reply_id, &home));
    }
    let legacy_source = desktop_messages
        .iter()
        .find(|row| row.message_id == legacy_id)
        .and_then(|row| row.source.clone())
        .unwrap();
    let legacy_follow_up = Mail::Send {
        text: "desktop continues legacy".into(),
        reply_to: Some(legacy_id.into()),
        subject: None,
    };
    let Reply::Sent {
        message_id: legacy_reply,
        ..
    } = legacy_follow_up
        .scoped(legacy_source, Some(&selection))
        .unwrap_or_else(|error| panic!("{}", error.message))
        .execute(&native)
        .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("legacy reply should be stored in the legacy inbox");
    };
    assert!(read_stores(&phone).1.iter().any(|row| {
        row.message_id == legacy_reply
            && row.thread_id == legacy_id
            && row.storage_node() == Some(gateway_id.as_str())
    }));

    gateway_links["prefer_node_inbox"] = json!(false);
    desktop_links["prefer_node_inbox"] = json!(false);
    write_config(&gateway, gateway_links);
    write_config(&desktop, desktop_links);
    assert_scoped_conversation_rollback(
        &native,
        &tablet,
        &selection,
        desktop_sources.new_thread_source().unwrap(),
        &gateway_id,
        &original,
    );
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn native_desktop_discovers_existing_operator_history_without_local_configuration() {
    use remuda::workspace::inbox::{ConversationSources, NativeInbox, Selection};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let owner = Node::start("inbox-owner");
    let desktop = Node::start("inbox-desktop");
    let peer = Node::start("inbox-peer");
    admit_nodes(&[&owner, &desktop, &peer]);
    let listener = Listener::start(&owner);
    for client in [&desktop, &peer] {
        point_client_at(client, &owner, &listener);
    }
    install_butler_mod(&owner, &repo);
    eval_node(&owner, "remuda._butler_argv={'sh','-c','sleep 60'}; remuda._butler_skip_relay=true; remuda.exec('butler')");
    let local_inbox =
        |node: &Node| NativeInbox::new(&remuda::daemon::socket_path_in(&node.runtime, &node.name));
    let instance = local_rows(&remuda::daemon::socket_path_in(&owner.runtime, &owner.name))
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let destination = owner.fingerprint();
    let selection = Selection {
        peer: Some(destination.clone()),
        name: "butler".into(),
        instance,
    };
    let native = local_inbox(&desktop);
    let other = local_inbox(&peer);
    let grants = owner.state.join("remuda/cluster/operator-inbox.json");
    let mailbox = owner.state.join("remuda/cluster/browser-owner-mailbox");
    assert!(!grants.exists());
    assert!(!mailbox.exists());
    let discover = |client: &NativeInbox| ConversationSources::discover(client, &selection);
    let sources = discover(&native)
        .expect("an admitted desktop can discover the owner inbox without a grant")
        .unwrap();
    let owner_id = fs::read(&mailbox).unwrap();
    assert!(!grants.exists());
    assert!(discover(&other).unwrap().is_some());
    let (paired, _) = redeem_browser_invite(&owner, listener.address, "--owner");
    assert_eq!(fs::read(&mailbox).unwrap(), owner_id);
    let tablet = remuda::workspace::inbox::PairedInbox(paired);
    let source = sources.new_thread_source().unwrap();
    assert_eq!(source.destination(), destination);
    assert_native_inbox_history(&tablet, &native, &selection, source);

    assert!(!desktop
        .state
        .join("remuda/cluster/operator-inbox.json")
        .exists());
    assert!(!grants.exists());
    assert_native_inbox_scope(
        &owner,
        (&desktop, &native),
        (&peer, &other),
        &tablet,
        &selection,
        source,
    );
    assert_eq!(fs::read(mailbox).unwrap(), owner_id);
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn owner_pairing_opens_the_peer_nodes_existing_conversation() {
    use remuda::workspace::inbox::{
        ConversationSources, Inbox, NativeInbox, PairedInbox, Selection,
    };
    use remuda_core::workspace::inbox::InboxOp;
    use serde_json::json;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let gateway = Node::start("chat-gateway");
    let home = Node::start_with_env(
        "chat-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    admit_pair(&gateway, &home);
    let gateway_listener = Listener::start(&gateway);
    let home_listener = Listener::start(&home);
    point_client_at(&gateway, &home, &home_listener);
    install_butler_mod(&home, &repo);
    eval_node(&home, "remuda._butler_argv={'sh','-c','sleep 60'}; remuda._butler_skip_relay=true; remuda.exec('butler')");
    let socket = remuda::daemon::socket_path_in(&home.runtime, &home.name);
    let home_inbox = NativeInbox::new(&socket);
    let selection = Selection {
        peer: Some(home.fingerprint()),
        name: "butler".into(),
        instance: local_rows(&socket)
            .into_iter()
            .find(|row| row.name == "butler")
            .unwrap()
            .instance_id
            .unwrap(),
    };
    let seed = InboxOp::Send {
        session: selection.name.clone(),
        instance_id: selection.instance.clone(),
        node: None,
        text: "An existing conversation on the peer".into(),
        subject: None,
    };
    let Response::Value(sent) = home_inbox.request(seed).unwrap() else {
        panic!("the peer could not create the original conversation");
    };
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    let original = sent["message_id"].as_str().unwrap();
    let (connection, key) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let phone = PairedInbox(connection);
    let home_pin = selection.peer.as_deref().unwrap();
    let sources = ConversationSources::discover(&phone, &selection)
        .unwrap()
        .unwrap();
    let source = sources.new_thread_source().unwrap();
    assert_eq!(source.destination(), home_pin);

    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: None,
    };
    let read = || phone.request_at(home_pin, archive.clone(), None).unwrap();
    assert!(
        matches!(read(), Response::Value(rows) if rows.contains("An existing conversation on the peer"))
    );
    let follow_up = remuda::workspace::inbox::Request::Send {
        text: "Continued through the paired gateway".into(),
        reply_to: Some(original.to_owned()),
        subject: None,
    }
    .scoped(source.clone(), Some(&selection))
    .unwrap_or_else(|error| panic!("{}", error.message));
    assert!(matches!(
        follow_up.execute(&phone),
        Ok(remuda::workspace::inbox::Reply::Sent { .. })
    ));
    assert!(
        matches!(home_inbox.request(archive.clone()).unwrap(), Response::Value(rows) if rows.contains("Continued through the paired gateway"))
    );

    let set_gateway_access = |verb: &str| {
        let output = home
            .command()
            .args(["cluster", "inbox", verb, &gateway.fingerprint()])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    set_gateway_access("revoke");
    assert!(matches!(read(), Response::Error(reason) if reason.contains("access denied")));
    set_gateway_access("grant");
    let device = encoding::fingerprint(&key);
    write_private_cluster_file(
        &gateway,
        "operator-inbox.json",
        &serde_json::to_vec(&json!({
            "destinations": {(&device): []}
        }))
        .unwrap(),
    );
    assert!(matches!(read(), Response::Error(reason) if reason.contains("access denied")));
}

fn assert_native_inbox_history(
    tablet: &remuda::workspace::inbox::PairedInbox,
    native: &remuda::workspace::inbox::NativeInbox,
    selection: &remuda::workspace::inbox::Selection,
    source: &remuda::workspace::inbox::InboxSource,
) {
    use remuda::workspace::inbox::{Inbox, PageMove, Reply, Request as Mail};
    use remuda_core::workspace::inbox::InboxOp;

    let created = tablet
        .request(InboxOp::Send {
            session: selection.name.clone(),
            instance_id: selection.instance.clone(),
            node: None,
            text: "Existing conversation from tablet".into(),
            subject: None,
        })
        .unwrap();
    let Response::Value(created) = created else {
        panic!("tablet could not post the original message: {created:?}");
    };
    let message = serde_json::from_str::<serde_json::Value>(&created).unwrap();
    let message_id = message["message_id"].as_str().unwrap();
    let request = Mail::Page(None, PageMove::Current);
    let Reply::Page(history) = request
        .read_at(native, source, Some(selection))
        .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("desktop could not read owner history");
    };
    assert!(history
        .messages
        .iter()
        .any(|row| row.message_id == message_id));
    let follow_up = Mail::Send {
        text: "Continue from the native desktop".into(),
        reply_to: Some(message_id.to_owned()),
        subject: None,
    }
    .scoped(source.clone(), Some(selection))
    .unwrap_or_else(|error| panic!("{}", error.message));
    let Reply::Sent {
        message_id: follow_up_id,
        ..
    } = follow_up
        .execute(native)
        .unwrap_or_else(|error| panic!("{}", error.message))
    else {
        panic!("desktop could not continue the same conversation");
    };
    let tablet_history = tablet
        .request(InboxOp::List {
            session: selection.name.clone(),
            instance_id: selection.instance.clone(),
            node: None,
            after_seq: None,
        })
        .unwrap();
    assert!(
        matches!(tablet_history, Response::Value(contents) if contents.contains(&follow_up_id))
    );
}

fn assert_native_inbox_scope(
    owner: &Node,
    (desktop, native): (&Node, &remuda::workspace::inbox::NativeInbox),
    (peer, other): (&Node, &remuda::workspace::inbox::NativeInbox),
    tablet: &remuda::workspace::inbox::PairedInbox,
    selection: &remuda::workspace::inbox::Selection,
    source: &remuda::workspace::inbox::InboxSource,
) {
    use remuda::workspace::inbox::{
        ConversationSources, Inbox, NativeInbox, PageMove, Request as Mail,
    };
    use remuda_core::workspace::inbox::InboxOp;

    let discover = |inbox: &NativeInbox| ConversationSources::discover(inbox, selection);
    let request = Mail::Page(None, PageMove::Current);
    let is_denied = |inbox: &NativeInbox| matches!(discover(inbox), Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied);
    let inbox_control = |args: &[&str]| {
        let result = owner
            .command()
            .args(["cluster", "inbox"])
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    let desktop_id = desktop.fingerprint();
    inbox_control(&["revoke", &desktop_id]);
    assert!(request.read_at(native, source, Some(selection)).is_err());
    assert!(is_denied(native));
    assert!(discover(other).unwrap().is_some());

    inbox_control(&["grant", &desktop_id]);
    assert!(request.read_at(native, source, Some(selection)).is_ok());
    let other_id = peer.fingerprint();
    inbox_control(&["revoke", &other_id]);
    inbox_control(&["off"]);
    assert!(is_denied(native));
    assert!(is_denied(other));
    assert!(request.read_at(native, source, Some(selection)).is_err());
    assert!(matches!(
        tablet.request(InboxOp::Archive {
            after_seq: None,
            member_id: None,
            thread_id: None
        }),
        Ok(Response::Value(_))
    ));
    inbox_control(&["on"]);
    assert!(request.read_at(native, source, Some(selection)).is_ok());
    assert!(is_denied(other));
    inbox_control(&["grant", &other_id]);
    let revoke = owner
        .command()
        .args(["cluster", "revoke", &desktop_id, "--yes"])
        .output()
        .unwrap();
    assert!(revoke.status.success(), "{revoke:?}");
    assert!(discover(native).is_err());
    assert!(request.read_at(native, source, Some(selection)).is_err());
    assert!(discover(other).unwrap().is_some());
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn session_inbox_reads_the_exact_node_without_marking_mail_read() {
    use remuda::workspace::inbox::{session_inbox_page, NativeInbox, PairedInbox, Selection};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let gateway = Node::start("session-inbox-gateway");
    let target = Node::start("session-inbox-destination");
    admit_nodes(&[&gateway, &target]);
    let gateway_listener = Listener::start(&gateway);
    let target_listener = Listener::start(&target);
    point_client_at(&gateway, &target, &target_listener);
    let (owner, _) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let (restricted, restricted_key) =
        redeem_browser_invite(&gateway, gateway_listener.address, "--client");
    let restricted_fp = encoding::fingerprint(&restricted_key);
    let home = target.fingerprint();
    write_private_cluster_file(
        &gateway,
        "operator-inbox.json",
        &serde_json::to_vec(&serde_json::json!({"destinations": {(&restricted_fp): [&home]}}))
            .unwrap(),
    );

    let seed = |node: &Node, body: &str| {
        boot_paired_inline_butler(node, &repo, "while IFS= read -r _; do :; done");
        eval_node(
            node,
            &format!(
                r#"
            local agent = assert(remuda._butler_bus.agents.butler)
            local mail = remuda._butler_mail
            local author = {{host='local', id='fixture-author', alias='author', session='author'}}
            local address = {{host='local', id=agent.id, alias='butler', session='butler'}}
            assert(mail.queue(author, address, {body:?}, 'Fixture'))
            return agent.instance_id
        "#
            ),
        )
    };
    let gateway_instance = seed(&gateway, "gateway only");
    let instance = seed(&target, "target only");
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(
        &gateway.runtime,
        &gateway.name,
    ));
    let owner = PairedInbox(owner);
    let selected = Selection {
        name: "butler".into(),
        instance,
        peer: Some(home),
    };
    let local = Selection {
        instance: gateway_instance.clone(),
        peer: None,
        ..selected.clone()
    };
    let target_mailbox = target.state.join("remuda/cluster/browser-owner-mailbox");
    assert!(!target_mailbox.exists());

    let own = session_inbox_page(&native, &local, None).unwrap();
    assert_eq!(own.messages[0].text, "gateway only");
    let remote = session_inbox_page(&native, &selected, None).unwrap();
    assert_eq!(remote.messages.len(), 1);
    assert_eq!(remote.messages[0].text, "target only");
    assert!(!remote.messages[0].is_read);
    let paired = session_inbox_page(&owner, &selected, None).unwrap();
    assert!(remote.messages == paired.messages);
    assert!(
        !target_mailbox.exists(),
        "session lookup provisioned an operator mailbox"
    );

    let wrong_instance = Selection {
        instance: gateway_instance,
        ..selected.clone()
    };
    let error = session_inbox_page(&owner, &wrong_instance, None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("no longer the current instance"));
    let error = session_inbox_page(&PairedInbox(restricted), &selected, None)
        .err()
        .unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    let unread = eval_node(
        &target,
        "return remuda._butler_mail.unread(remuda._butler_bus.agents.butler.id)",
    );
    assert_eq!(unread, "1");

    eval_node(&target, "remuda._butler_session_inbox = nil; return true");
    let error = session_inbox_page(&owner, &selected, None).err().unwrap();
    assert!(error.to_string().contains("Upgrade Butler"));
}

#[test]
#[ignore = "requires REMUDA_LEGACY_INBOX_BIN and REMUDA_BUTLER_MAIL_TEST_REPO"]
fn scoped_inbox_client_still_uses_an_authorized_downlevel_mailbox() {
    use remuda::workspace::inbox::{Inbox, NativeInbox, PairedInbox};
    use remuda_core::workspace::inbox::InboxOp;

    let previous = std::env::var_os("REMUDA_LEGACY_INBOX_BIN").unwrap();
    let mod_source = std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap();
    let node = Node::start_with_binary("previous-inbox", previous.into());
    let listener = Listener::start(&node);
    let (paired, _) = redeem_browser_invite(&node, listener.address, "--owner");
    install_butler_mod(&node, &PathBuf::from(mod_source));
    eval_node(&node, "remuda._butler_argv={'sh','-c','sleep 60'}; remuda._butler_skip_relay=true; remuda.exec('butler')");
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(&node.runtime, &node.name));
    let paired = PairedInbox(paired);
    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: None,
    };
    for (entry, inbox) in [("native", &native as &dyn Inbox), ("paired", &paired)] {
        let failure = inbox.routes().unwrap_err();
        assert_eq!(
            failure.kind(),
            std::io::ErrorKind::Unsupported,
            "{entry} route discovery: {failure}"
        );
        assert!(matches!(
            inbox.request(archive.clone()).unwrap(),
            Response::Value(_)
        ));
    }
}

#[test]
fn paired_inbox_list_keeps_the_authorized_home_after_gateway_loss() {
    use remuda::cluster::operator::pairing::PairedConnection;
    use remuda_core::workspace::inbox::InboxOp;

    let mut fixture = PairedInboxFixture::start(Node::start("inbox-home"));
    let client = fixture.client(fixture.profile.address);
    let unknown = PairedConnection::new(
        fixture.profile_at(fixture.profile.address),
        Arc::new(SystemWallClock::new()),
        move || Ok(zeroize::Zeroizing::new(browser_test_key().private)),
    );
    let source = fixture.home.fingerprint();
    let operation = InboxOp::List {
        node: None,
        session: "butler".into(),
        instance_id: "exact-instance".into(),
        after_seq: Some(7),
    };
    let list =
        |client: &PairedConnection, target: &str| client.inbox_request(target, &operation, None);
    let denied = |result: std::io::Result<Response>| {
        assert!(
            matches!(&result, Ok(Response::Error(reason)) if reason.contains("operator inbox access denied")),
            "{result:?}"
        );
    };
    denied(list(&client, &source));

    fixture.allow_routes();
    denied(list(&client, &source));
    let installed = fixture
        .home
        .command()
        .args([
            "-e",
            include_str!("fixtures/cluster_remote/paired_inbox_list_keeps_the_authorized_home_after_gateway_loss.lua"),
        ])
        .output()
        .unwrap();
    assert!(installed.status.success(), "{installed:?}");
    fixture.allow_gateways(vec![fixture.standby.fingerprint()]);
    // The issuer is still available. Its denial does not fall through to standby.
    denied(list(&client, &source));
    fixture.allow_gateways(vec![
        fixture.primary.fingerprint(),
        fixture.standby.fingerprint(),
    ]);
    let expected = Response::Value(r#"{"thread_id":"authorized-home-only"}"#.into());
    assert_eq!(list(&client, &source).unwrap(), expected);
    denied(list(&client, &fixture.standby.fingerprint()));
    denied(list(&unknown, &source));
    fixture.primary.stop_daemon();
    assert_eq!(list(&client, &source).unwrap(), expected);
    let large = client
        .inbox_request(
            &source,
            &InboxOp::List {
                node: None,
                session: "butler".into(),
                instance_id: "exact-instance".into(),
                after_seq: Some(8),
            },
            None,
        )
        .unwrap();
    assert_eq!(
        large,
        Response::Value(format!(r#"{{"body":"{}"}}"#, "x".repeat(70 * 1024)))
    );
    write_private_cluster_file(&fixture.home, "operator-inbox.json", b"{}");
    denied(list(&client, &source));
    fixture.allow_gateways(vec![fixture.standby.fingerprint()]);
    fixture.home.stop_daemon();
    assert!(matches!(list(&client, &source), Err(error)
        if error.kind() == std::io::ErrorKind::NotConnected));
}

fn drop_next_gateway_response(upstream: SocketAddr) -> (SocketAddr, std::thread::JoinHandle<()>) {
    use std::net::Shutdown;

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = proxy.local_addr().unwrap();
    let loss = std::thread::spawn(move || {
        let (mut client, _) = proxy.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut gateway = TcpStream::connect(upstream).unwrap();
        gateway
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        std::io::copy(&mut client, &mut gateway).unwrap();
        gateway.shutdown(Shutdown::Write).unwrap();
        let mut discarded = Vec::new();
        gateway.read_to_end(&mut discarded).unwrap();
        assert!(discarded.starts_with(b"HTTP/1.1 200 "));
        // Drop the generated reply before the client observes any authenticated acknowledgment.
    });
    (address, loss)
}

fn assert_paired_write_rejections(
    client: &remuda::cluster::operator::pairing::PairedConnection,
    home: &str,
    send: &impl Fn(&str) -> remuda_core::workspace::inbox::InboxOp,
    valid_id: &str,
) {
    let oversized = "X".repeat(64 * 1024);
    assert!(
        matches!(client.inbox_request(home, &send(&oversized), Some(valid_id)),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput)
    );
    assert!(
        matches!(client.inbox_request(home, &send("ignored"), None).unwrap(),
        Response::Error(error) if error.contains("paired inbox writes require a request ID"))
    );
    assert!(
        matches!(client.inbox_request(home, &send("ignored"), Some("x:y")).unwrap(),
        Response::Error(error) if error.contains("invalid operator mail request ID"))
    );
}

fn redeem_browser_invite(
    node: &Node,
    address: SocketAddr,
    option: &str,
) -> (
    remuda::cluster::operator::pairing::PairedConnection,
    Vec<u8>,
) {
    use remuda::cluster::operator::pairing::{PairedConnection, PairedInvitation, PairedProfile};

    let output = node
        .command()
        .args(["cluster", "invite", option, "--addr", &address.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "invite failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let invitation =
        PairedInvitation::decode(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
    let invitation =
        PairedInvitation::decode_browser_link(&invitation.browser_link().unwrap()).unwrap();
    let device = browser_test_key();
    let issuer = invitation.issuer();
    invitation
        .redeem(
            &issuer.issuer_fingerprint,
            &device.private,
            &SystemWallClock::new(),
        )
        .unwrap();
    let key = Zeroizing::new(device.private);
    let connection = PairedConnection::new(
        PairedProfile {
            address: issuer.issuer_addr,
            issuer: issuer.issuer_fingerprint.clone(),
            issuer_key: issuer.issuer_static_pubkey,
            standby: None,
            standby_fingerprint: None,
        },
        Arc::new(SystemWallClock::new()),
        move || Ok(key.clone()),
    );
    (connection, device.public)
}

#[test]
#[ignore = "requires Butler mailbox provisioning support in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn tray_owner_pairing_can_type_and_exchange_inbox_mail() {
    use remuda_core::workspace::inbox::InboxOp;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let node = Node::start("tray-owner");
    install_butler_mod(&node, &repo);
    eval_node(
        &node,
        "remuda._butler_argv={'sh','-c','while IFS= read -r line; do printf \"%s\\n\" \"$line\"; done'}; \
         remuda._butler_skip_relay=true; remuda.exec('butler')",
    );
    assert_eq!(
        eval_node(&node, "return remuda.cluster.owner_mailbox_id() == nil"),
        "true"
    );
    let listener = Listener::start(&node);
    let (legacy, _) = redeem_browser_invite(&node, listener.address, "--client");
    let (owner, owner_key) = redeem_browser_invite(&node, listener.address, "--owner");
    let (tablet, _) = redeem_browser_invite(&node, listener.address, "--owner");
    let home = owner.inbox_home();
    let instance = owner
        .list()
        .unwrap()
        .into_iter()
        .find(|row| row.issuer)
        .unwrap()
        .sessions
        .unwrap()
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let list = InboxOp::List {
        node: None,
        session: "butler".into(),
        instance_id: instance.clone(),
        after_seq: None,
    };
    assert!(matches!(
        legacy.inbox_request(home, &list, None),
        Ok(Response::Error(reason)) if reason.contains("access denied")
    ));
    // Refreshing a paired conversation must not spend the quota for new joins.
    for _ in 0..=remuda::cluster::transport::listener::MAX_JOIN_ATTEMPTS_PER_IP {
        let response = owner.inbox_request(home, &list, None).unwrap();
        assert!(matches!(response, Response::Value(_)), "{response:?}");
    }
    let send = InboxOp::Send {
        node: None,
        session: "butler".into(),
        instance_id: instance.clone(),
        text: "메시지 from one QR".into(),
        subject: Some("Pairing proof".into()),
    };
    let sent = owner
        .inbox_request(home, &send, Some("owner-proof"))
        .unwrap();
    assert!(
        matches!(&sent, Response::Value(value) if value.contains("message_id")),
        "{sent:?}"
    );
    assert_eq!(
        owner
            .inbox_request(home, &send, Some("owner-proof"))
            .unwrap(),
        sent
    );
    let listed = tablet.inbox_request(home, &list, None).unwrap();
    assert!(
        matches!(&listed, Response::Value(value) if value.contains("메시지 from one QR")),
        "{listed:?}"
    );

    use remuda::session::input::InputTransport;
    let terminal = Request::RemoteInputLine {
        name: "butler".into(),
        instance_id: instance.clone(),
        client_id: "0123456789abcdef0123456789abcdef".into(),
        seq: 1,
        bytes: b"terminal-from-one-qr".to_vec(),
    };
    let mut input = owner.bind(Some(home), "butler", &instance).unwrap();
    assert_eq!(
        input.send(&terminal).unwrap(),
        Response::Ack { duplicate: false }
    );
    let revoked = node
        .command()
        .args([
            "cluster",
            "revoke-operator",
            &encoding::encode_base64(&owner_key),
        ])
        .output()
        .unwrap();
    assert!(revoked.status.success(), "revoke failed: {revoked:?}");
    assert!(matches!(
        owner.inbox_request(home, &list, None),
        Ok(Response::Error(reason)) if reason.contains("access denied")
    ));
    assert_eq!(tablet.inbox_request(home, &list, None).unwrap(), listed);
    assert!(!matches!(input.send(&terminal), Ok(Response::Ack { .. })));
}

#[test]
#[ignore = "requires the atomic Butler operator mail hook in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // The lost response, replay and delivery share one running mailbox.
fn paired_inbox_write_replays_the_committed_message_after_a_lost_response() {
    use remuda_core::workspace::inbox::InboxOp;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = Node::start_with_env(
        "paired-mail-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    install_butler_mod(&home, &repo);
    let command = format!(r#"'{}' -s '{}' butler"#, home.binary.display(), home.name);
    let root = home.root.display();
    let agent = serde_json::to_string(&format!(
        r#"while IFS= read -r line; do
            case "$line" in
                'probe '*)
                    mid="${{line#probe }}"
                    {command} inbox "$mid" > '{root}/paired-original' 2>&1
                    {command} reply "$mid" 'paired reply' > '{root}/paired-reply' 2>&1
                    ;;
            esac
        done"#
    ))
    .unwrap();
    eval_node(&home, &format!(
        "remuda._butler_argv={{'sh','-c',{agent}}}; remuda._butler_skip_relay=true; remuda.exec('butler')"
    ));
    eval_node(
        &home,
        include_str!("fixtures/cluster_remote/paired_inbox_write_replays_the_committed_message_after_a_lost_response.lua"),
    );
    let fixture = PairedInboxFixture::start(home);
    fixture.allow_routes();
    fixture.allow_gateways(vec![
        fixture.primary.fingerprint(),
        fixture.standby.fingerprint(),
    ]);
    let home = fixture.home.fingerprint();
    let socket = remuda::daemon::socket_path_in(&fixture.home.runtime, &fixture.home.name);
    let instance = local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let operation = |text: &str| InboxOp::Send {
        node: None,
        session: "butler".into(),
        instance_id: instance.clone(),
        text: text.into(),
        subject: None,
    };
    let json = |response| {
        let Response::Value(value) = response else {
            panic!("unexpected response: {response:?}")
        };
        serde_json::from_str::<serde_json::Value>(&value).unwrap()
    };
    let normal = fixture.client(fixture.profile.address);
    let key = remuda::cluster::operator::pairing::PairedConnection::new_inbox_request_id().unwrap();
    assert_paired_write_rejections(&normal, &home, &operation, &key);

    let (address, loss) = drop_next_gateway_response(fixture.profile.address);
    let client = fixture.client(address);
    let body = "한 번만 전달되는 요청";
    let outcome = json(
        client
            .inbox_request(&home, &operation(body), Some(&key))
            .unwrap(),
    );
    loss.join().unwrap();
    let id = outcome["message_id"].as_str().unwrap();
    assert_eq!(
        eval_node(
            &fixture.home,
            "return table.concat(remuda._test_paired_send_ids, ' ' )"
        ),
        format!("{id} {id}")
    );
    let notice_ids = || {
        eval_node(
            &fixture.home,
            "return table.concat(remuda._test_paired_notice_ids, ' ' )",
        )
    };
    wait_for(
        "recipient notice after mail commit",
        Duration::from_secs(8),
        || !notice_ids().is_empty(),
    );
    assert_eq!(notice_ids(), id);
    assert!(
        matches!(normal.inbox_request(&home, &operation("different"), Some(&key)).unwrap(),
        Response::Error(error) if error.contains("request ID already has different content"))
    );

    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("probe {id}"),
            }
        ),
        Ok(Response::Ok)
    ));
    let reply_path = fixture.home.root.join("paired-reply");
    wait_for("registered session reply", Duration::from_secs(8), || {
        fs::read_to_string(&reply_path).is_ok_and(|reply| !reply.trim().is_empty())
    });
    let original = fs::read_to_string(fixture.home.root.join("paired-original")).unwrap();
    assert!(
        original.contains(body) && original.contains(id),
        "{original}"
    );
    let reply = fs::read_to_string(reply_path).unwrap();
    assert!(reply.starts_with("queued "), "{reply}");
    let reply_id = reply.split_whitespace().nth(1).unwrap();
    let opened = json(
        normal
            .inbox_request(
                &home,
                &InboxOp::Open {
                    message_id: reply_id.into(),
                },
                None,
            )
            .unwrap(),
    );
    assert_eq!(opened["thread_id"], id);
    assert_eq!(opened["in_reply_to"], id);
    assert_eq!(opened["text"], "paired reply");
    assert_eq!(opened["is_read"], true);
    let follow_up = InboxOp::Reply {
        node: None,
        session: "butler".into(),
        instance_id: instance.clone(),
        message_id: reply_id.into(),
        text: "follow-up".into(),
    };
    let follow_up_id = Some("verifiable-press-2");
    let first = normal
        .inbox_request(&home, &follow_up, follow_up_id)
        .unwrap();
    let second = normal
        .inbox_request(&home, &follow_up, follow_up_id)
        .unwrap();
    assert_eq!(first, second);
    let follow_up = json(first);
    assert!(follow_up["message_id"].is_string());
    let list = InboxOp::List {
        node: None,
        session: "butler".into(),
        instance_id: instance,
        after_seq: None,
    };
    let listed = json(normal.inbox_request(&home, &list, None).unwrap());
    let rows = listed["messages"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|row| row["text"] == body).count(), 1);
    let follow_up = rows
        .iter()
        .find(|row| row["message_id"] == follow_up["message_id"])
        .unwrap();
    assert_eq!(follow_up["thread_id"], id);
    assert_eq!(follow_up["in_reply_to"], reply_id);
    assert_eq!(
        notice_ids()
            .split_whitespace()
            .filter(|notice| *notice == id)
            .count(),
        1
    );
}

fn paired_inline_mail_fixture(receiver: Node) -> PairedInboxFixture {
    use serde_json::json;
    let issuer = Node::start_with_env(
        "inline-issuer",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    let fixture = PairedInboxFixture::start_with_issuer(receiver, issuer);
    let issuer = &fixture.primary;
    let receiver = &fixture.home;
    point_client_at(
        receiver,
        issuer,
        &Listener {
            address: fixture.profile.address,
        },
    );
    let device = encoding::fingerprint(&fixture.device.public);
    let issuer_key = issuer.fingerprint();
    write_private_cluster_file(
        issuer,
        "operator-inbox.json",
        &serde_json::to_vec(&json!({
            "routes": {(&device): &issuer_key},
            "mailboxes": {(&device): {"mailbox_id": INBOX_TEST_OWNER, "gateways": [&issuer_key]}},
        }))
        .unwrap(),
    );
    fixture
}

fn boot_paired_inline_butler(node: &Node, repo: &Path, script: &str) {
    install_butler_mod(node, repo);
    eval_node(
        node,
        &format!(
            "remuda._butler_argv={{'sh','-c',{}}}; remuda._butler_skip_relay=true; \
             remuda.exec('butler'); remuda._butler_argv=nil",
            serde_json::to_string(script).unwrap()
        ),
    );
}

fn boot_group_butler(node: &Node, repo: &Path) -> String {
    boot_paired_inline_butler(
        node,
        repo,
        &format!(
            r#"while read -r action id; do
            case "$action" in
              read) '{}' -s '{}' butler inbox "$id" > '{}' 2>&1 ;;
              reply) '{}' -s '{}' butler reply --all "$id" 'Session follow-up' > '{}' 2>&1 ;;
              topic) '{}' -s '{}' butler new-topic "$id" --subject 'Second group subject' --request-id second-group 'Second group message' > '{}' 2>&1 ;;
            esac
            done"#,
            node.binary.display(),
            node.name,
            node.root.join("group-read").display(),
            node.binary.display(),
            node.name,
            node.root.join("group-reply").display(),
            node.binary.display(),
            node.name,
            node.root.join("group-topic").display(),
        ),
    );
    let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
    local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap()
}

fn group_butler_command(node: &Node, action: &str, id: &str) -> String {
    let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
    assert_eq!(
        remuda::connection::local::request(
            &socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("{action} {id}"),
            },
        )
        .unwrap(),
        Response::Ok
    );
    let path = node.root.join(format!("group-{action}"));
    wait_for(action, Duration::from_secs(15), || {
        fs::read_to_string(&path).is_ok_and(|output| !output.trim().is_empty())
    });
    let output = fs::read_to_string(&path).unwrap();
    fs::remove_file(path).unwrap();
    output
}

fn group_butler_reply(node: &Node, parent: &str) -> String {
    let output = group_butler_command(node, "reply", parent);
    output
        .strip_prefix("queued ")
        .unwrap_or_else(|| panic!("Butler group reply: {output}"))
        .trim()
        .to_owned()
}

fn group_butler_row(node: &Node, id: &str) -> serde_json::Value {
    serde_json::from_str(&eval_node(
        node,
        &format!(
            "local a = remuda._butler_bus.agents.butler; \
             local row = remuda._butler_mail.operator_message(a.id, {id:?}); \
             return remuda.json.encode(row and {{read = row.is_read == 1}} or false)"
        ),
    ))
    .unwrap()
}

fn group_inbox_value(result: std::io::Result<Response>) -> serde_json::Value {
    let Ok(Response::Value(value)) = result else {
        panic!("expected an inbox value, got {result:?}");
    };
    serde_json::from_str(&value).unwrap()
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn group_butlers_reply_across_nodes_into_one_operator_thread() {
    exercise_group_butler_thread(None);
}

#[test]
#[ignore = "requires the Butler new-topic command in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn group_butler_starts_new_topic_with_original_participants() {
    exercise_group_butler_thread(Some(GroupTopicPeer::Current));
}

#[test]
#[ignore = "requires new and old Butler checkouts in REMUDA_BUTLER_MAIL_TEST_REPO and REMUDA_BUTLER_LEGACY_TEST_REPO"]
fn group_topic_reports_a_legacy_peer_as_rejected() {
    let legacy = PathBuf::from(std::env::var_os("REMUDA_BUTLER_LEGACY_TEST_REPO").unwrap());
    exercise_group_butler_thread(Some(GroupTopicPeer::Legacy(legacy)));
}

enum GroupTopicPeer {
    Current,
    Legacy(PathBuf),
}

#[allow(clippy::too_many_lines)] // All paths share one real group fixture and history.
fn exercise_group_butler_thread(topic_peer: Option<GroupTopicPeer>) {
    use remuda::workspace::inbox::{Inbox, NativeInbox, PairedInbox};
    use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let home = Node::start("group-home");
    let first = Node::start("group-first");
    let second = Node::start("group-second");
    let nodes = [&home, &first, &second];
    admit_nodes(&nodes);
    let listeners = nodes.map(Listener::start);
    for client in nodes {
        for (server, listener) in nodes.into_iter().zip(&listeners) {
            if client.name != server.name {
                point_client_at(client, server, listener);
            }
        }
    }
    boot_paired_inline_butler(&home, &repo, "sleep 120");
    let (connection, _) = redeem_browser_invite(&home, listeners[0].address, "--owner");
    let paired = PairedInbox(connection);
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(&first.runtime, &first.name));
    let home_id = home.fingerprint();
    let first_id = first.fingerprint();
    let second_id = second.fingerprint();
    let first_instance = boot_group_butler(&first, &repo);
    let second_repo = match &topic_peer {
        Some(GroupTopicPeer::Legacy(path)) => path,
        _ => &repo,
    };
    let second_instance = boot_group_butler(&second, second_repo);

    let submission = InboxOp::SendMany {
        recipients: vec![
            GroupRecipient {
                node: Some(first_id.clone()),
                session: "butler".into(),
                instance_id: first_instance.clone(),
                role: RecipientRole::To,
            },
            GroupRecipient {
                node: Some(second_id.clone()),
                session: "butler".into(),
                instance_id: second_instance.clone(),
                role: RecipientRole::Cc,
            },
        ],
        text: "Original group message".into(),
        subject: Some("Group on two nodes".into()),
    };
    use remuda::workspace::inbox::{InboxSource, Reply, Request as MailRequest};
    let prepared = MailRequest::Group(submission.clone())
        .scoped_with_request_id(
            InboxSource::local(home_id.clone()),
            None,
            "initial-group".into(),
        )
        .unwrap_or_else(|failure| panic!("{}", failure.message));
    let Reply::Sent { message_id, .. } = prepared
        .execute(&paired)
        .unwrap_or_else(|failure| panic!("{}", failure.message))
    else {
        panic!("the scoped group send did not acknowledge a message")
    };
    let replay = group_inbox_value(native.request_at(&home_id, submission, Some("initial-group")));
    assert_eq!(replay["message_id"], message_id);
    let root = message_id.as_str();
    wait_for(
        "both recipients hold the root",
        Duration::from_secs(15),
        || {
            group_butler_row(&first, root).is_object()
                && group_butler_row(&second, root).is_object()
        },
    );
    assert_eq!(group_butler_row(&first, root)["read"], false);
    assert!(group_butler_command(&first, "read", root).contains("Original group message"));
    assert_eq!(group_butler_row(&first, root)["read"], true);
    assert_eq!(group_butler_row(&second, root)["read"], false);

    let first_reply = group_butler_reply(&first, root);
    wait_for(
        "second Butler receives first reply",
        Duration::from_secs(15),
        || group_butler_row(&second, &first_reply).is_object(),
    );
    let second_reply = group_butler_reply(&second, &first_reply);
    wait_for(
        "first Butler receives second reply",
        Duration::from_secs(15),
        || group_butler_row(&first, &second_reply).is_object(),
    );
    let private = group_inbox_value(native.request_at(
        &home_id,
        InboxOp::Reply {
            node: Some(second_id),
            session: "butler".into(),
            instance_id: second_instance,
            message_id: root.into(),
            text: "Only the selected Butler".into(),
        },
        Some("private-group-reply"),
    ));
    let private_id = private["message_id"].as_str().unwrap();
    wait_for(
        "selected Butler receives private reply",
        Duration::from_secs(15),
        || group_butler_row(&second, private_id).is_object(),
    );
    assert_eq!(group_butler_row(&first, private_id), false);

    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: Some(root.into()),
    };
    let list = || group_inbox_value(paired.request_at(&home_id, archive.clone(), None));
    wait_for(
        "operator receives both group replies",
        Duration::from_secs(15),
        || list()["messages"].as_array().unwrap().len() == 4,
    );
    assert!(list()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["message_id"] == second_reply && row["is_read"] == false));

    // Snapshot the same authorization and mailbox through the old and new
    // transports before opening the thread changes read state.
    if topic_peer.is_none() {
        verify_workspace_inbox(
            &native,
            &paired,
            &home_id,
            root,
            &first,
            &second,
            &first_instance,
        );
    }
    let history = InboxOp::History {
        session: None,
        instance_id: None,
        node: None,
        thread_id: Some(root.into()),
        before_seq: None,
        after_seq: None,
    };
    let native_thread = group_inbox_value(native.request_at(&home_id, history.clone(), None));
    assert_eq!(
        native_thread,
        group_inbox_value(paired.request_at(&home_id, history, None))
    );
    let messages = native_thread["messages"].as_array().unwrap();
    let original_row = messages
        .iter()
        .find(|row| row["message_id"] == root)
        .unwrap();
    let recipients = original_row["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 2);
    assert_eq!(recipients[0]["role"], "to");
    assert_eq!(recipients[1]["role"], "cc");
    for (message, parent) in [
        (&*first_reply, root),
        (&*second_reply, &first_reply),
        (private_id, root),
    ] {
        let row = messages
            .iter()
            .find(|row| row["message_id"] == message)
            .unwrap();
        assert_eq!(row["thread_id"], root);
        assert_eq!(row["in_reply_to"], parent);
    }
    assert!(list()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| { row["message_id"] == second_reply && row["is_read"] == true }));

    if let Some(topic_peer) = topic_peer {
        verify_separate_group_topic(
            &first, &second, &home_id, &paired, &native, root, topic_peer,
        );
        assert_eq!(list()["messages"].as_array().unwrap().len(), 4);
    }
}

fn verify_workspace_inbox(
    native: &dyn remuda::workspace::inbox::Inbox,
    paired: &dyn remuda::workspace::inbox::Inbox,
    home: &str,
    root: &str,
    first: &Node,
    second: &Node,
    first_instance: &str,
) {
    use remuda::workspace::inbox::{
        HistoryDirection, SessionHistoryScope, SessionHistorySource, WorkspaceInboxOp,
    };
    use remuda_core::workspace::inbox::InboxOp;

    let legacy = group_inbox_value(native.request_at(
        home,
        InboxOp::History {
            session: None,
            instance_id: None,
            node: None,
            thread_id: None,
            before_seq: None,
            after_seq: None,
        },
        None,
    ));
    let history = WorkspaceInboxOp::History {
        direction: HistoryDirection::Recent,
        cursors: Default::default(),
        only_sources: None,
    };
    let expected = legacy["messages"].as_array().unwrap();
    for inbox in [native, paired] {
        let page = group_inbox_value(inbox.workspace_inbox(&history));
        let actual = page["messages"].as_array().unwrap();
        assert_eq!(page["coverage"][home], "ok");
        assert_eq!(
            actual.iter().filter(|row| row["source"] == home).count(),
            expected.len()
        );
        for message in expected {
            assert!(actual
                .iter()
                .any(|row| row["source"] == home && row["message"] == *message));
        }
    }
    let first_id = first.fingerprint();
    let selected = WorkspaceInboxOp::SessionHistory {
        target: SessionHistoryScope {
            session: "butler".into(),
            instance_id: first_instance.into(),
            sources: [
                (
                    home.into(),
                    SessionHistorySource {
                        node: Some(first_id.clone()),
                    },
                ),
                (first_id.clone(), SessionHistorySource { node: None }),
            ]
            .into_iter()
            .collect(),
        },
        direction: HistoryDirection::Recent,
        cursors: Default::default(),
        only_sources: None,
    };
    let scoped_old = group_inbox_value(native.request_at(
        home,
        InboxOp::History {
            session: Some("butler".into()),
            instance_id: Some(first_instance.into()),
            node: Some(first_id),
            thread_id: None,
            before_seq: None,
            after_seq: None,
        },
        None,
    ));
    let scoped_new = group_inbox_value(paired.workspace_inbox(&selected));
    assert_eq!(scoped_new["coverage"].as_object().unwrap().len(), 2);
    let old_rows = scoped_old["messages"].as_array().unwrap();
    let new_rows: Vec<_> = scoped_new["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["source"] == home)
        .map(|row| &row["message"])
        .collect();
    assert_eq!(new_rows.len(), old_rows.len());
    assert!(old_rows.iter().all(|row| new_rows.contains(&row)));
    let reply = |source| WorkspaceInboxOp::ReplyAll {
        source,
        message_id: root.into(),
        text: "Workspace group reply".into(),
        request_id: "workspace-reply".into(),
    };
    let refused = group_inbox_value(native.workspace_inbox(&reply("ungranted".into())));
    assert_eq!(refused["status"], "denied");
    let op = reply(home.into());
    let sent = group_inbox_value(native.workspace_inbox(&op));
    assert_eq!(sent["status"], "ok", "{sent}");
    assert_eq!(group_inbox_value(paired.workspace_inbox(&op)), sent);
    let id = sent["value"]["message_id"].as_str().unwrap();
    wait_for(
        "both participants receive the single workspace reply",
        Duration::from_secs(15),
        || group_butler_row(first, id).is_object() && group_butler_row(second, id).is_object(),
    );
}

fn verify_separate_group_topic(
    first: &Node,
    second: &Node,
    home_id: &str,
    paired: &dyn remuda::workspace::inbox::Inbox,
    native: &dyn remuda::workspace::inbox::Inbox,
    root: &str,
    topic_peer: GroupTopicPeer,
) {
    use remuda_core::workspace::inbox::InboxOp;

    let output = group_butler_command(first, "topic", root);
    let new_root = output
        .strip_prefix("queued ")
        .unwrap_or_else(|| panic!("Butler new topic: {output}"))
        .trim();
    assert_ne!(new_root, root);
    assert_eq!(group_butler_command(first, "topic", root), output);
    let archive = InboxOp::Archive {
        after_seq: None,
        member_id: None,
        thread_id: Some(new_root.into()),
    };
    let read_topic = || group_inbox_value(paired.request_at(home_id, archive.clone(), None));
    if matches!(topic_peer, GroupTopicPeer::Legacy(_)) {
        let second_id = second.fingerprint();
        let peer_delivery = format!(
            "local states = remuda._butler_group_peer.delivery_states({new_root:?}); \
             local _, status = next(states[{second_id:?}] or {{}}); return status or 'queued'"
        );
        wait_for(
            "legacy peer produces a durable rejection",
            Duration::from_secs(15),
            || eval_node(first, &peer_delivery) == "rejected",
        );
        assert_eq!(group_butler_row(second, new_root), false);
        wait_for(
            "supported peer receives topic",
            Duration::from_secs(15),
            || read_topic()["messages"].as_array().unwrap().len() == 1,
        );
        return;
    }
    wait_for(
        "second Butler receives separate topic",
        Duration::from_secs(15),
        || group_butler_row(second, new_root).is_object(),
    );
    let new_reply = group_butler_reply(second, new_root);
    wait_for(
        "topic author receives reply",
        Duration::from_secs(15),
        || group_butler_row(first, &new_reply).is_object(),
    );
    wait_for(
        "operator receives new topic and reply",
        Duration::from_secs(15),
        || read_topic()["messages"].as_array().unwrap().len() == 2,
    );
    let topic = read_topic();
    assert_eq!(
        topic,
        group_inbox_value(native.request_at(home_id, archive, None))
    );
    let rows = topic["messages"].as_array().unwrap();
    let original = rows
        .iter()
        .find(|row| row["message_id"] == new_root)
        .unwrap();
    assert_eq!(original["thread_id"], new_root);
    assert_eq!(original["subject"], "Second group subject");
    assert_eq!(original["text"], "Second group message");
    assert_eq!(
        original["from"]["host"],
        format!("cluster:{}", first.fingerprint())
    );
    assert!(original["in_reply_to"].is_null());
    assert_eq!(original["recipients"].as_array().unwrap().len(), 2);
    let response = rows
        .iter()
        .find(|row| row["message_id"] == new_reply)
        .unwrap();
    assert_eq!(response["thread_id"], new_root);
    assert_eq!(response["in_reply_to"], new_root);
}

#[test]
#[ignore = "requires the Butler checkout with inline delivery in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // One paired conversation shares the same two mailboxes and receiver.
fn paired_inbox_presents_remote_send_reply_and_forward() {
    use remuda::workspace::inbox::{Inbox, PairedInbox};
    use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};
    use serde_json::Value;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let fixture = paired_inline_mail_fixture(Node::start("inline-recipient"));
    let issuer = &fixture.primary;
    let receiver = &fixture.home;
    boot_paired_inline_butler(issuer, &repo, "sleep 100");
    let command = format!(
        r#"'{}' -s '{}' butler"#,
        receiver.binary.display(),
        receiver.name
    );
    let reply_path = receiver.root.join("inline-reply");
    boot_paired_inline_butler(
        receiver,
        &repo,
        &format!(
            r#"while IFS= read -r line; do
              case "$line" in
                'reply '*) {command} reply "${{line#reply }}" '받았습니다' > '{}' 2>&1 ;;
              esac
            done"#,
            reply_path.display()
        ),
    );
    // Keep routing and SQLite real. Only the native conversation input is simulated.
    eval_node(
        receiver,
        include_str!(
            "fixtures/cluster_remote/paired_inbox_presents_remote_send_reply_and_forward.lua"
        ),
    );
    let receiver_socket = remuda::daemon::socket_path_in(&receiver.runtime, &receiver.name);
    let instance = local_rows(&receiver_socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let target = receiver.fingerprint();
    let connection = fixture.client(fixture.profile.address);
    assert_eq!(connection.inbox_home(), issuer.fingerprint());
    let inbox = PairedInbox(connection);
    let unpack = |outcome| {
        let Ok(Response::Value(value)) = outcome else {
            panic!("unexpected paired inbox response: {outcome:?}");
        };
        serde_json::from_str::<Value>(&value).unwrap()
    };
    let list = || {
        unpack(inbox.request(InboxOp::List {
            node: Some(target.clone()),
            session: "butler".into(),
            instance_id: instance.clone(),
            after_seq: None,
        }))
    };
    let assert_presented = |id: &str, body: &str| {
        let snapshot = || {
            let output = eval_node(
                receiver,
                &format!(
                    "return remuda._test_inline_snapshot({})",
                    serde_json::to_string(id).unwrap()
                ),
            );
            serde_json::from_str::<Value>(&output).unwrap()
        };
        wait_for(
            "remote receiver confirmed presentation",
            Duration::from_secs(15),
            || snapshot()["read"] == true,
        );
        let state = snapshot();
        let shown = state["shown"].as_array().unwrap();
        assert_eq!(shown.len(), 1, "{state}");
        assert_eq!(shown[0]["instance"], instance);
        assert_eq!(shown[0]["unread"], true);
        let (actual_body, footer) = shown[0]["text"]
            .as_str()
            .unwrap()
            .rsplit_once("\n\nmessage from user at ")
            .unwrap();
        assert_eq!(actual_body, body);
        assert!(
            footer.ends_with(&format!(" · reply via remuda butler reply {id}")),
            "{footer}"
        );
        assert_eq!(state["notices"], 0);
    };

    let body = "격리된 받은 편지함에 인라인 요청";
    let operation = InboxOp::Send {
        node: Some(target.clone()),
        session: "butler".into(),
        instance_id: instance.clone(),
        text: body.into(),
        subject: None,
    };
    let submission = inbox.with_request_id("paired-inline-send");
    let first = unpack(submission.request(operation.clone()));
    let sent = first["message_id"].as_str().unwrap();
    assert_presented(sent, body);
    assert_eq!(unpack(submission.request(operation))["message_id"], sent);
    assert_presented(sent, body);
    assert_eq!(
        list()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["message_id"] == sent)
            .count(),
        1
    );

    assert!(matches!(
        remuda::connection::local::request(
            &receiver_socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("reply {sent}"),
            }
        ),
        Ok(Response::Ok)
    ));
    wait_for(
        "registered receiver sent a reply",
        Duration::from_secs(15),
        || fs::read_to_string(&reply_path).is_ok_and(|reply| !reply.trim().is_empty()),
    );
    let reply = fs::read_to_string(&reply_path).unwrap();
    assert!(reply.starts_with("queued "), "receiver reply: {reply}");
    let parent = reply.split_whitespace().nth(1).unwrap();
    wait_for(
        "paired inbox sees receiver reply",
        Duration::from_secs(15),
        || {
            list()["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["message_id"] == parent)
        },
    );
    let reply_events = |after_seq, watched| {
        unpack(inbox.request_at(
            &issuer.fingerprint(),
            InboxOp::ReplyEvents { after_seq, watched },
            None,
        ))
    };
    let alerts = reply_events(None, vec![]);
    assert_eq!(alerts["events"].as_array().unwrap().len(), 1, "{alerts}");
    assert_eq!(alerts["events"][0]["message_id"], parent);
    assert_eq!(alerts["events"][0]["thread_id"], sent);
    assert!(alerts["events"][0].get("body").is_none());
    assert_eq!(
        reply_events(alerts["after_seq"].as_u64(), vec![parent.into()])["events"],
        serde_json::json!([])
    );
    let incoming = unpack(inbox.request(InboxOp::Open {
        message_id: parent.into(),
    }));
    assert_eq!(
        reply_events(alerts["after_seq"].as_u64(), vec![parent.into()])["resolved"],
        serde_json::json!([parent])
    );
    assert_eq!(incoming["thread_id"], sent);
    assert_eq!(incoming["in_reply_to"], sent);
    let follow_up = unpack(inbox.request(InboxOp::Reply {
        node: Some(target.clone()),
        session: "butler".into(),
        instance_id: instance.clone(),
        message_id: parent.into(),
        text: "같은 대화의 후속 요청".into(),
    }));
    let follow_up = follow_up["message_id"].as_str().unwrap();
    assert_presented(follow_up, "같은 대화의 후속 요청");
    let reply = unpack(inbox.request(InboxOp::Open {
        message_id: follow_up.into(),
    }));
    assert_eq!(reply["thread_id"], sent);
    assert_eq!(reply["in_reply_to"], parent);

    let forwarded = unpack(inbox.request(InboxOp::Forward {
        message_id: sent.into(),
        text: Some("전달 메모".into()),
        recipients: vec![GroupRecipient {
            node: Some(target.clone()),
            session: "butler".into(),
            instance_id: instance.clone(),
            role: RecipientRole::To,
        }],
    }));
    let forwarded = forwarded["message_id"].as_str().unwrap();
    assert_ne!(forwarded, sent);
    assert_presented(forwarded, &format!("전달 메모\n\n{body}"));
    let forward = unpack(inbox.request(InboxOp::Open {
        message_id: forwarded.into(),
    }));
    assert_eq!(forward["thread_id"], forwarded);
    assert_eq!(forward["forward_of"], sent);
    assert_eq!(forward["recipients"][0]["address"]["instance_id"], instance);
    assert_eq!(
        forward["recipients"][0]["address"]["host"],
        format!("cluster:{target}")
    );
}

#[test]
#[ignore = "requires the Butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn paired_forward_uses_the_existing_operator_grant_and_read_only_confirmation() {
    use remuda::workspace::inbox::{Inbox, PairedInbox, WorkspaceInboxOp};
    use remuda_core::workspace::inbox::{
        ForwardAction, ForwardIntent, ForwardTarget, GroupRecipient, InboxOp, RecipientRole,
    };
    use serde_json::Value;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let fixture = paired_inline_mail_fixture(Node::start("forward-paired-recipient"));
    let issuer = &fixture.primary;
    let recipient = &fixture.home;
    boot_paired_inline_butler(issuer, &repo, "sleep 60");
    let instance = boot_group_butler(recipient, &repo);
    let connection = fixture.client(fixture.profile.address);
    let inbox = PairedInbox(connection);
    let source = issuer.fingerprint();
    let session = "butler".to_owned();
    let Response::Value(seed) = inbox
        .with_request_id("forward-paired-seed")
        .request(InboxOp::Send {
            session: session.clone(),
            instance_id: instance.clone(),
            node: Some(recipient.fingerprint()),
            text: "Paired original".into(),
            subject: None,
        })
        .unwrap()
    else {
        panic!("cannot seed paired Forward");
    };
    let seed: Value = serde_json::from_str(&seed).unwrap();
    let target = ForwardTarget {
        source: source.clone(),
        message_id: seed["message_id"].as_str().unwrap().into(),
    };
    let call = |action, id: Option<&str>| {
        let Response::Value(answer) = inbox
            .workspace_inbox(&WorkspaceInboxOp::Scoped {
                source: Some(source.clone()),
                operation: InboxOp::ScopedForward {
                    target: target.clone(),
                    action,
                },
                request_id: id.map(str::to_owned),
            })
            .unwrap()
        else {
            panic!("cannot run scoped paired Forward");
        };
        serde_json::from_str::<Value>(&answer).unwrap()["value"].clone()
    };
    let mut intent = ForwardIntent {
        operator_id: call(ForwardAction::Prepare, None)["operator_id"]
            .as_str()
            .unwrap()
            .into(),
        recipients: vec![GroupRecipient {
            session,
            instance_id: instance,
            node: Some(recipient.fingerprint()),
            role: RecipientRole::To,
        }],
        text: Some("Paired forward note".into()),
    };
    let id = Some("same-paired-forward");
    let send = call(
        ForwardAction::Submit {
            intent: intent.clone(),
        },
        id,
    );
    assert_eq!(send["forward"], "committed", "{send}");
    let confirm = call(
        ForwardAction::Confirm {
            intent: intent.clone(),
        },
        id,
    );
    assert_eq!(confirm["message_id"], send["message_id"]);
    intent.operator_id = "01ARZ3NDEKTSV4RRFFQ69G5F00".into();
    assert_eq!(
        call(ForwardAction::Confirm { intent }, id)["forward"],
        "read_only"
    );
    let Response::Value(opened) = inbox
        .request(InboxOp::Open {
            message_id: send["message_id"].as_str().unwrap().into(),
        })
        .unwrap()
    else {
        panic!("missing paired sent copy");
    };
    let opened: Value = serde_json::from_str(&opened).unwrap();
    assert_eq!(opened["forward_of"], target.message_id);
    assert_eq!(opened["text"], "Paired forward note\n\nPaired original");
}

#[cfg(target_os = "macos")]
#[path = "fixtures/codex/inline_provider.rs"]
mod inline_provider;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires real Codex and the Butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // One real recipient exercises both routes and replay.
fn paired_inbox_offers_body_to_real_codex_once_after_route_loss() {
    use remuda::workspace::inbox::{Inbox, PairedInbox};
    use remuda_core::workspace::inbox::InboxOp;
    use serde_json::Value;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let provider = inline_provider::Provider::start(Path::new("/private/tmp").join(format!(
        "rpi-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    let remuda_binary = Path::new(env!("CARGO_BIN_EXE_remuda"));
    let path = std::env::join_paths(
        [remuda_binary.parent().unwrap().to_path_buf()]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let receiver = Node::start_with_env(
        "real-inline-recipient",
        vec![
            ("CODEX_HOME".into(), provider.root.display().to_string()),
            ("REMUDA_INLINE_FIXTURE_KEY".into(), "local-only".into()),
            ("PATH".into(), path.into_string().unwrap()),
        ],
    );
    let work = receiver
        .root
        .join("data/remuda/butler/sessions/inline-proof");
    provider.configure(&work);
    let config_dir = receiver.root.join("config/remuda/butler");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("native.json"),
        r#"{"version":1,"codex":{"enabled":true}}"#,
    )
    .unwrap();
    let fixture = paired_inline_mail_fixture(receiver);
    let issuer = &fixture.primary;
    let receiver = &fixture.home;
    boot_paired_inline_butler(issuer, &repo, "sleep 100");
    boot_paired_inline_butler(receiver, &repo, "sleep 100");
    let launch = receiver
        .command()
        .args([
            "butler",
            "launch",
            "codex",
            "inline-proof",
            "--model",
            "inline-fixture",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "fixture launch failed: {launch:?}");
    wait_for("fixture native binding", Duration::from_secs(20), || {
        eval_node(
            receiver,
            r#"local a=remuda._butler_bus.agents['inline-proof']
               return tostring(a and a.native and a.native.mode=='native')"#,
        ) == "true"
    });
    let socket = remuda::daemon::socket_path_in(&receiver.runtime, &receiver.name);
    let instance = local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "inline-proof")
        .unwrap()
        .instance_id
        .unwrap();
    let wait_for_idle = || {
        wait_for(
            "idle and empty Codex composer",
            Duration::from_secs(20),
            || {
                eval_node(
                    receiver,
                    r#"local s=remuda.session('inline-proof')
                   local screen=remuda.capture('inline-proof')
                   return tostring(s.is_busy==false and
                     remuda._butler_composer_decision('codex','inline-proof',screen)=='EMPTY')"#,
                ) == "true"
            },
        );
    };
    wait_for_idle();
    let initialize = "Initialize only the isolated paired transport fixture.";
    let sent = receiver
        .command()
        .args(["send", "inline-proof", initialize])
        .output()
        .unwrap();
    assert!(sent.status.success(), "fixture warmup failed: {sent:?}");
    wait_for("Codex's initial request", Duration::from_secs(15), || {
        provider.count_user_input(initialize, "") >= 1
    });
    let connection = fixture.client(fixture.profile.address);
    assert_eq!(connection.inbox_home(), issuer.fingerprint());
    let inbox = PairedInbox(connection);
    let assert_send = |request_id, body: &str, read| {
        wait_for_idle();
        let operation = InboxOp::Send {
            node: Some(receiver.fingerprint()),
            session: "inline-proof".into(),
            instance_id: instance.clone(),
            text: body.into(),
            subject: None,
        };
        let submission = inbox.with_request_id(request_id);
        let id_from = |response| {
            let Ok(Response::Value(value)) = response else {
                panic!("unexpected isolated paired response: {response:?}");
            };
            serde_json::from_str::<Value>(&value).unwrap()["message_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let id = id_from(submission.request(operation.clone()));
        let footer = format!(" · reply to {id}");
        wait_for("exact Codex user input", Duration::from_secs(15), || {
            provider.count_user_input(body, &footer) >= 1
        });
        let snapshot = format!(
            "local cfg=remuda._butler_inline_mail_config; local a=cfg.bus.agents['inline-proof']; \
             local row=cfg.mail.operator_message(a.id,{}); return row and tostring(row.is_read) or ''",
            serde_json::to_string(&id).unwrap()
        );
        wait_for(
            "recipient mailbox delivery result",
            Duration::from_secs(15),
            || eval_node(receiver, &snapshot) == if read { "1" } else { "0" },
        );
        assert_eq!(id_from(submission.request(operation)), id);
        wait_for(
            "paired client can read the sent row",
            Duration::from_secs(15),
            || {
                let operation = InboxOp::List {
                    node: Some(receiver.fingerprint()),
                    session: "inline-proof".into(),
                    instance_id: instance.clone(),
                    after_seq: None,
                };
                let Ok(Response::Value(value)) = inbox.request(operation) else {
                    return false;
                };
                serde_json::from_str::<Value>(&value).unwrap()["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row["message_id"] == id)
                    .count()
                    == 1
            },
        );
        assert_eq!(provider.count_user_input(body, &footer), 1);
        assert_eq!(
            provider.count_user_input(&format!("Butler message {id} arrived."), ""),
            0
        );
    };
    assert_send(
        "real-paired-native",
        "실제 네이티브 대화의 격리 요청.",
        true,
    );
    let manifest = PathBuf::from(eval_node(
        receiver,
        "return assert(remuda._butler_bus.agents['inline-proof'].native.path)",
    ));
    assert!(manifest.starts_with(receiver.root.join("data/remuda/butler/bindings")));
    assert!(manifest.is_file());
    fs::rename(manifest, receiver.root.join("removed-inline-manifest.json")).unwrap();
    assert_send(
        "real-paired-fallback",
        "연결이 끊어진 뒤 같은 세션으로 보내는 요청.",
        false,
    );
}

// Keep issuance, outage, the selected operation and the final revocation in one fixture.
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn ipad_operator_standby_case(terminal: bool, documents: bool) {
    use remuda::cluster::membership::invitation::OperatorJoinLine;
    use remuda::cluster::membership::join::{self, ClientTerminalTarget};
    use remuda::cluster::operator::pairing::{PairedConnection, PairedProfile};
    use remuda::cluster::operator_grant::{OperatorGrantPermission, OperatorGrantUpdate};
    use remuda_core::WallClock;

    let mut primary = Node::start("ipad-primary");
    let standby = Node::start("ipad-standby");
    let mut session_node = Node::start_with_binary_env_named(
        "ipad-session-node",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        Vec::new(),
        Some("default"),
    );
    admit_nodes(&[&primary, &standby, &session_node]);
    let primary_listener = Listener::start(&primary);
    let standby_listener = Listener::start(&standby);
    let session_listener = Listener::start(&session_node);
    point_client_at(&primary, &session_node, &session_listener);
    point_client_at(&primary, &standby, &standby_listener);
    point_client_at(&standby, &session_node, &session_listener);
    let dense_output = if terminal {
        // Alternating styles serialize as separate runs even on an 80x24 PTY.
        r#"if [ "$line" = before-outage ]; then
            row=0
            while [ "$row" -lt 10 ]; do
                col=0
                while [ "$col" -lt 32 ]; do
                    printf '\033[31mx\033[32my'
                    col=$((col + 1))
                done
                printf '\033[0m\n'
                row=$((row + 1))
            done
        fi
        "#
    } else {
        ""
    };
    let script = format!(
        r#"printf 'standby proof\n'
        row=0
        while [ "$row" -lt 25 ]; do
            printf '\033[35mhistory-row-%s\033[0m\n' "$row"
            row=$((row + 1))
        done
        while IFS= read -r line; do
            {dense_output}
            printf 'accepted:%s\n' "$line"
        done"#
    );
    let workspace = session_node.root.join("workdir");
    fs::create_dir(&workspace).unwrap();
    let start = format!(
        "remuda.session.new('proof', {{'/bin/sh', '-c', {}}}, {})",
        serde_json::to_string(&script).unwrap(),
        serde_json::to_string(&workspace).unwrap(),
    );
    let started = session_node
        .command()
        .args(["-e", &start])
        .output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");

    let decorated = session_node.command().args(["-e", r#"
        remuda.session_list_decorate = function()
            return { layout = "compact", agent_kind = "codex", description = "STANDBY-METADATA-PROOF" }
        end
    "#]).output().unwrap();
    assert!(decorated.status.success(), "{decorated:?}");

    let invitation = {
        let mut command = primary.command();
        command.args([
            "cluster",
            "invite",
            "--standby",
            &standby.fingerprint(),
            "--addr",
            &primary_listener.address.to_string(),
        ]);
        if terminal {
            command.arg("--terminal");
        }
        if documents {
            command.arg("--documents");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        OperatorJoinLine::decode(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap()
    };
    let primary_invite = &invitation.invitation;
    let client = browser_test_key();
    let key = &client.private;
    let read_pin: &[u8; 32] = standby.public.as_slice().try_into().unwrap();
    let writer_pin = standby.state.join("remuda/cluster/operator-grant-writer");
    fs::write(&writer_pin, &primary.public).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&writer_pin, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let timestamp = || SystemWallClock::new().unix_seconds() as i64;
    let list = |address, public: &[u8; 32]| {
        join::client_cluster_sessions(address, public, key, timestamp())
    };
    let update = |sender: &Node, audience, revision, permission| {
        ClusterClient::system()
            .request(
                standby_listener.address,
                read_pin,
                &sender.private,
                &Request::ClusterOperatorGrant {
                    audience,
                    client: client.public.as_slice().try_into().unwrap(),
                    update_json: serde_json::to_string(&OperatorGrantUpdate {
                        revision,
                        permission,
                    })
                    .unwrap(),
                },
            )
            .unwrap()
    };

    let fingerprint = session_node.fingerprint();
    let session_instance = |nodes: Vec<join::ClientNodeSessions>| {
        nodes
            .into_iter()
            .find(|node| node.fingerprint == fingerprint)
            .unwrap()
            .sessions
            .unwrap()
            .into_iter()
            .find(|session| session.name == "proof")
            .unwrap()
            .instance_id
            .unwrap()
    };
    assert!(
        matches!(list(standby_listener.address, read_pin), Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied)
    );
    let now = timestamp() as u64;
    let read = OperatorGrantPermission::Read {
        issued_at: now,
        expires_at: now + 60,
    };
    assert!(matches!(
        update(&session_node, *read_pin, 1, read),
        Response::Error(_)
    ));
    assert!(matches!(
        update(&primary, [0; 32], 1, read),
        Response::Error(_)
    ));
    let acknowledged = join::pair_operator(
        &invitation,
        &primary_invite.issuer_fingerprint,
        key,
        timestamp(),
    )
    .unwrap()
    .expect("standby must durably acknowledge the grant");
    assert_eq!(acknowledged.address, standby_listener.address);
    assert_eq!(acknowledged.terminal_input, terminal);
    assert_eq!(acknowledged.documents, documents);
    assert_eq!(&acknowledged.public_key, read_pin);
    let read_only_status = (!terminal && !documents).then(|| {
        let client_key = Zeroizing::new(key.to_vec());
        let connection = PairedConnection::new(
            PairedProfile {
                address: primary_invite.issuer_addr,
                issuer: primary_invite.issuer_fingerprint.clone(),
                issuer_key: primary_invite.issuer_static_pubkey,
                standby: Some(acknowledged.clone()),
                standby_fingerprint: Some(standby.fingerprint()),
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(client_key.clone()),
        );
        assert_paired_node_sample(&connection, Some(&fingerprint));
        connection
    });
    let attention_before = read_only_status.as_ref().map(|connection| {
        start_waiting_attention(&session_node, "standby-attention", "permission");
        wait_for(
            "attention before gateway outage",
            Duration::from_secs(4),
            || {
                matches!(connection.workspace_events(Some(&fingerprint), None),
                Ok(Response::WorkspaceEvents(page)) if page.active.len() == 1)
            },
        );
        let Response::WorkspaceEvents(page) = connection
            .workspace_events(Some(&fingerprint), None)
            .unwrap()
        else {
            panic!("expected attention from the primary gateway")
        };
        page
    });
    let recovered_lease = join::operator_standby_status(
        primary_invite.issuer_addr,
        &primary_invite.issuer_static_pubkey,
        key,
        timestamp(),
        &standby.fingerprint(),
    )
    .unwrap()
    .expect("authenticated client can recover the same acknowledged lease");
    assert_eq!(recovered_lease.expires_at, acknowledged.expires_at);
    assert!(join::operator_standby_status(
        primary_invite.issuer_addr,
        &primary_invite.issuer_static_pubkey,
        &browser_test_key().private,
        timestamp(),
        &standby.fingerprint(),
    )
    .unwrap()
    .is_none());

    let instance_id = session_instance(
        list(
            primary_invite.issuer_addr,
            &primary_invite.issuer_static_pubkey,
        )
        .unwrap(),
    );
    let mut input = join::ClientTerminalInput {
        node: fingerprint.clone(),
        name: "proof".into(),
        instance_id: instance_id.clone(),
        client_id: "0123456789abcdef0123456789abcdef".into(),
        seq: 1,
        bytes: b"before-outage".to_vec(),
        line: true,
    };
    let submit = |input: &join::ClientTerminalInput| {
        join::client_terminal_input_via_ready_gateway(
            primary_invite.issuer_addr,
            &primary_invite.issuer_static_pubkey,
            key,
            timestamp(),
            input,
            Some(&acknowledged),
        )
        .unwrap()
    };
    if terminal {
        assert!(matches!(submit(&input), Response::Ack { duplicate: false }));
    } else {
        assert!(matches!(
            join::client_terminal_input(
                standby_listener.address,
                read_pin,
                key,
                timestamp(),
                &input
            )
            .unwrap(),
            Response::Error(_)
        ));
    }

    use remuda_core::protocol::WorkspaceDocumentOp;
    let open_uri = "remuda:///shared/operator-open.md";
    let open_poll = || WorkspaceDocumentOp::Poll {
        instance: "ipad-window".into(),
        known: Vec::new(),
    };
    let open_request = |address, operation: &WorkspaceDocumentOp| {
        join::operator_workspace_document(
            address,
            &primary_invite.issuer_static_pubkey,
            key,
            timestamp(),
            Some(&fingerprint),
            operation,
            Some(&acknowledged),
        )
        .and_then(|response| match response {
            Response::Value(value) => {
                serde_json::from_str::<Reply>(&value).map_err(std::io::Error::other)
            }
            other => Err(std::io::Error::other(format!("{other:?}"))),
        })
    };
    // Poll is read-only. One transport timeout should not cut short the
    // fixture's existing convergence window; unexpected replies still fail.
    let poll_from_primary = || open_request(primary_invite.issuer_addr, &open_poll());
    let target = ClientTerminalTarget {
        node: fingerprint.clone(),
        name: "proof".into(),
        instance_id: instance_id.clone(),
    };
    let paired_file = documents.then(|| {
        let path = workspace.join("multi-chunk.md");
        let body = b"standby source file\n".repeat(2048);
        fs::write(&path, &body).unwrap();
        let uri = url::Url::from_file_path(path).unwrap();
        let client_key = Zeroizing::new(key.to_vec());
        let connection = PairedConnection::new(
            PairedProfile {
                address: primary_invite.issuer_addr,
                issuer: primary_invite.issuer_fingerprint.clone(),
                issuer_key: primary_invite.issuer_static_pubkey,
                standby: Some(acknowledged.clone()),
                standby_fingerprint: Some(standby.fingerprint()),
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(client_key.clone()),
        );
        let bound = connection
            .bind(Some(&target.node), &target.name, &target.instance_id)
            .unwrap();
        assert_eq!(bound.read_session_file(uri.as_str()).unwrap(), body);
        (connection, bound, uri, body)
    });
    let screen = || {
        join::client_terminal_screen_with_standby(
            primary_invite.issuer_addr,
            &primary_invite.issuer_static_pubkey,
            key,
            timestamp(),
            &target,
            Some(&acknowledged),
        )
        .unwrap()
    };
    let capture = |target: &ClientTerminalTarget| {
        join::client_terminal_capture_with_standby(
            primary_invite.issuer_addr,
            &primary_invite.issuer_static_pubkey,
            key,
            timestamp(),
            target,
            24,
            Some(&acknowledged),
        )
        .unwrap()
    };
    let expected_history = terminal.then(|| {
        let path = remuda::daemon::socket_path_in(&session_node.runtime, &session_node.name);
        let history = remuda::connection::local::request(
            &path,
            &Request::CaptureStyled {
                name: target.name.clone(),
                scrollback: 24,
            },
        )
        .unwrap();
        let serialized = serde_json::to_string(&history).unwrap();
        assert!(serialized.contains("history-row-0"), "{serialized:.1000}");
        assert_eq!(
            capture(&target),
            (history.clone(), join::TerminalScreenRoute::Issuer),
            "paired issuer should return the same styled scrollback as the session port",
        );
        let mut stale_target = target.clone();
        stale_target.instance_id.push_str("-replaced");
        assert_eq!(
            capture(&stale_target),
            (Response::WrongInstance, join::TerminalScreenRoute::Issuer),
        );
        history
    });
    let large_snapshot = terminal.then(|| {
        let path = remuda::daemon::socket_path_in(&session_node.runtime, &session_node.name);
        let request = Request::Sync {
            name: target.name.clone(),
            instance_id: Some(target.instance_id.clone()),
            since: 0,
            timeout_ms: 0,
        };
        wait_for("large snapshot ready", Duration::from_secs(3), || {
            matches!(
                remuda::connection::local::request(&path, &request),
                Ok(reply @ Response::Sync { .. }) if {
                    let encoded = serde_json::to_string(&reply).unwrap();
                    encoded.len() > 65_535 && encoded.contains("accepted:before-outage")
                }
            )
        });
        let (response, route) = screen();
        assert_eq!(route, join::TerminalScreenRoute::Issuer);
        let response_bytes = serde_json::to_vec(&response).unwrap().len();
        let Response::Sync {
            instance_id,
            snapshot,
            ..
        } = response
        else {
            panic!("primary failed to return the oversized snapshot: {response:?}");
        };
        assert!(
            response_bytes > 65_535,
            "received only {response_bytes} bytes"
        );
        assert_eq!(instance_id, target.instance_id);
        snapshot.rows
    });
    // Open and acknowledge around the failover itself while the
    // document subscriber lease is active.
    let receipt = session_node.root.join("operator-open-receipt.json");
    let pending_document = if documents {
        use std::os::unix::fs::OpenOptionsExt;
        let source = session_node.root.join("operator-open.md");
        fs::write(&source, b"# Operator document").unwrap();
        put_fixture_doc(&session_node, &source, open_uri, false);
        for (path, config) in [
            (
                session_node
                    .state
                    .join("remuda/cluster/operator-document-gateways.json"),
                serde_json::to_vec(&[primary.fingerprint(), standby.fingerprint()]).unwrap(),
            ),
            (
                session_node.root.join("config/remuda/ipad-drive.json"),
                br#"{"directory":"remuda:///shared"}"#.to_vec(),
            ),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::OpenOptions::new()
                .mode(0o600)
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap()
                .write_all(&config)
                .unwrap();
        }
        assert!(
            wait_for_marker(
                || match poll_from_primary() {
                    Ok(Reply::Event(None)) => true,
                    Ok(_) => panic!("expected an empty initial document event"),
                    Err(error) if error.kind() == std::io::ErrorKind::TimedOut => false,
                    Err(error) => panic!("initial document poll failed: {error}"),
                },
                Duration::from_secs(4),
                Duration::from_millis(50)
            ),
            "initial document poll did not complete"
        );
        session_node.start_named_session(
            "writer",
            &format!(
                "'{}' browser open-document --session operator-open '{}' > '{}'",
                session_node.binary.display(),
                open_uri,
                receipt.display(),
            ),
        );
        let mut pending = None;
        assert!(wait_for_marker(
            || {
                match poll_from_primary() {
                    Ok(Reply::Event(event)) => pending = event,
                    Ok(_) => panic!("expected a document event while waiting for the writer"),
                    Err(error) if error.kind() == std::io::ErrorKind::TimedOut => return false,
                    Err(error) => panic!("pending document poll failed: {error}"),
                }
                pending.is_some()
            },
            Duration::from_secs(4),
            Duration::from_millis(50)
        ));
        pending
    } else {
        assert!(open_request(primary_invite.issuer_addr, &open_poll()).is_err());
        None
    };

    primary.stop_daemon();
    if let Some(request) = pending_document {
        let blackhole = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let unreachable = blackhole.local_addr().unwrap();
        let blocked = std::thread::spawn(move || {
            let (_socket, _) = blackhole.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1200));
        });
        let finish = |instance: &str, outcome| WorkspaceDocumentOp::Finish {
            instance: instance.into(),
            request: request.clone(),
            outcome,
        };
        assert_eq!(
            remuda::cluster::operator::browser::read_workspace_open_document(
                open_uri,
                |operation| { open_request(primary_invite.issuer_addr, &operation) }
            )
            .unwrap(),
            b"# Operator document",
        );
        let displayed = finish("ipad-window", Outcome::Displayed);
        let first_attempt = open_request(unreachable, &displayed);
        blocked.join().unwrap();
        // The subscriber also retries the same idempotent receipt when the
        // transport times out before the acknowledgement reaches it.
        let retry_receipt = |result: std::io::Result<Reply>| match result {
            Ok(Reply::Accepted) => true,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => false,
            Err(error) => panic!("standby receipt failed: {error}"),
            Ok(reply) => panic!(
                "standby refused the document receipt: {}",
                serde_json::to_string(&reply).unwrap()
            ),
        };
        if !retry_receipt(first_attempt) {
            assert!(wait_for_marker(
                || retry_receipt(open_request(unreachable, &displayed)),
                Duration::from_secs(5),
                Duration::from_millis(50)
            ));
        }
        assert!(wait_for_marker(
            || {
                fs::read(&receipt)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|receipt| receipt["status"] == "displayed")
            },
            Duration::from_secs(4),
            Duration::from_millis(50)
        ));
        assert!(matches!(
            open_request(primary_invite.issuer_addr, &open_poll()).unwrap(),
            Reply::Event(None)
        ));
        assert!(matches!(
            open_request(primary_invite.issuer_addr, &displayed).unwrap(),
            Reply::Accepted
        ));
        for invalid in [
            finish("unserved-window", Outcome::Displayed),
            finish("ipad-window", Outcome::ReadFailed),
        ] {
            assert!(matches!(
                open_request(primary_invite.issuer_addr, &invalid).unwrap(),
                Reply::Denied
            ));
        }
    }
    if let Some(connection) = &read_only_status {
        assert_paired_node_sample(connection, Some(&target.node));
        let before = attention_before.as_ref().unwrap();
        let Response::WorkspaceEvents(after) = connection
            .workspace_events(Some(&target.node), before.cursor.as_deref())
            .unwrap()
        else {
            panic!("expected attention from the standby gateway")
        };
        assert!(after.continuous);
        assert_eq!(after.active, before.active);
        assert!(after.recent.is_empty());
        assert!(
            connection.node_status(None).is_err(),
            "standby's own sample must not substitute for the unavailable issuer"
        );
    }
    assert!(list(
        primary_invite.issuer_addr,
        &primary_invite.issuer_static_pubkey
    )
    .is_err());
    if let Some((connection, bound, uri, body)) = &paired_file {
        use remuda::cluster::operator::browser::DriveReadError;

        assert_eq!(
            bound.read_session_file(uri.as_str()).unwrap(),
            body.as_slice()
        );
        let stale = connection
            .bind(Some(&target.node), &target.name, "replaced-instance")
            .unwrap();
        let stale_error = stale.read_session_file(uri.as_str()).unwrap_err();
        let outside = standby.root.join("outside.md");
        fs::write(&outside, b"outside the session workdir").unwrap();
        let outside = url::Url::from_file_path(outside).unwrap();
        let outside_error = bound.read_session_file(outside.as_str()).unwrap_err();
        for error in [stale_error, outside_error] {
            assert_eq!(
                error.get_ref().and_then(|cause| cause.downcast_ref()),
                Some(&DriveReadError::Denied),
            );
        }
    }
    let recovered = join::client_cluster_sessions_with_standby(
        primary_invite.issuer_addr,
        &primary_invite.issuer_static_pubkey,
        key,
        timestamp(),
        Some(&acknowledged),
    )
    .unwrap();
    assert!(recovered
        .iter()
        .any(|node| node.issuer && node.fingerprint == primary.fingerprint()));
    let recovered_view = recovered
        .iter()
        .find(|node| node.fingerprint == fingerprint)
        .and_then(|node| node.view.as_ref())
        .expect("standby forwards the remote display view");
    assert!(recovered_view.entries().iter().any(|entry| {
        (0..entry.lines.len())
            .filter_map(|line| entry.plain_line(line))
            .any(|line| line.contains("STANDBY-METADATA-PROOF"))
    }));
    assert_eq!(instance_id, session_instance(recovered));
    if let Some(history) = expected_history {
        assert_eq!(
            capture(&target),
            (history, join::TerminalScreenRoute::Standby)
        );
    }
    let (response, route) = screen();
    assert_eq!(route, join::TerminalScreenRoute::Standby);
    let Response::Sync {
        instance_id,
        snapshot,
        ..
    } = response
    else {
        panic!("standby failed to return the snapshot: {response:?}");
    };
    assert_eq!(instance_id, target.instance_id);
    if let Some(rows) = large_snapshot {
        assert_eq!(snapshot.rows, rows);
    }
    if terminal {
        // A deliberate repeat in the test proves daemon dedup is gateway-independent.
        assert!(matches!(submit(&input), Response::Ack { duplicate: true }));
        input.seq = 2;
        input.bytes = b"after-outage".to_vec();
        assert!(matches!(submit(&input), Response::Ack { duplicate: false }));
        let snapshot = || {
            join::client_terminal_screen(
                standby_listener.address,
                read_pin,
                key,
                timestamp(),
                &target,
            )
            .unwrap()
        };
        wait_for(
            "fresh input reached the original session",
            Duration::from_secs(3),
            || {
                let Response::Sync { snapshot, .. } = snapshot() else {
                    return false;
                };
                let text: String = snapshot
                    .rows
                    .iter()
                    .flatten()
                    .map(|run| run.text.as_str())
                    .collect();
                text.matches("accepted:before-outage").count() == 1
                    && text.matches("accepted:after-outage").count() == 1
            },
        );
    } else {
        assert!(matches!(submit(&input), Response::Error(_)));
    }
    {
        use remuda::cluster::operator::browser::{Operation, Reply};
        use remuda_core::drive::Upload;
        let device_key = Zeroizing::new(key.to_vec());
        let connection = PairedConnection::new(
            PairedProfile {
                address: primary_invite.issuer_addr,
                issuer: primary_invite.issuer_fingerprint.clone(),
                issuer_key: primary_invite.issuer_static_pubkey,
                standby: Some(acknowledged.clone()),
                standby_fingerprint: Some(standby.fingerprint()),
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(device_key.clone()),
        );
        let file = standby.root.join("standby-upload.md");
        let body = b"# Standby document\n".repeat(4096);
        fs::write(&file, &body).unwrap();
        if terminal {
            let uri = connection.upload_drive(&file, None).unwrap();
            assert!(matches!(
                connection.list_drive(None, None).unwrap(),
                Reply::Directory(page) if page.entries.iter().any(|entry| entry.uri == uri)
            ));
            assert_eq!(connection.read_drive(&uri).unwrap(), body);
        } else {
            for operation in [
                Operation::List { directory: None },
                Operation::Upload(Upload::Begin {
                    id: "denied-probe".into(),
                    uri: "remuda:///standby-upload.md".into(),
                    size: 0,
                }),
            ] {
                let reply = join::client_drive(
                    standby_listener.address,
                    read_pin,
                    key,
                    timestamp(),
                    &operation,
                )
                .unwrap();
                assert!(matches!(reply, Reply::Denied));
            }
        }
    }
    session_node.stop_daemon();
    let nodes = list(standby_listener.address, read_pin).unwrap();
    assert!(nodes
        .iter()
        .any(|node| node.issuer && node.sessions.is_some()));
    assert!(nodes
        .iter()
        .any(|node| node.fingerprint == target.node && node.sessions.is_none()));
    let revoked = primary
        .command()
        .args([
            "cluster",
            "revoke-operator",
            &encoding::encode_base64(&client.public),
        ])
        .output()
        .unwrap();
    assert!(revoked.status.success(), "{revoked:?}");
    assert!(matches!(
        update(&primary, *read_pin, 1, read),
        Response::Error(_)
    ));
    assert!(matches!(
        list(standby_listener.address, read_pin),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
    ));
    if let Some(connection) = &read_only_status {
        assert!(matches!(
            connection.node_status(Some(&standby.fingerprint())),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }
}

fn start_waiting_attention(node: &Node, session: &str, signal: &str) {
    node.start_named_session(session, &format!(
        "'{}' -s '{}' -e \"assert(remuda._workspace_attention('{signal}')); assert(not remuda._workspace_attention('{signal}'))\" && sleep 30",
        node.binary.display(), node.name,
    ));
}

fn start_workspace_attention_proof(
    source: &Node,
    socket: &std::path::Path,
) -> remuda_core::workspace::events::Page {
    let outside = source
        .command()
        .args([
            "-e",
            "assert(not pcall(remuda._workspace_attention, 'question'))",
        ])
        .output()
        .unwrap();
    assert!(outside.status.success(), "{outside:?}");
    let signals = r#"
        assert(remuda._workspace_attention('question'))
        assert(not remuda._workspace_attention('question'))
        assert(remuda._workspace_attention('auto-review-denied', 'review-1'))
        assert(not remuda._workspace_attention('auto-review-denied', 'review-1'))
    "#;
    source.start_named_session(
        "attention-proof",
        &format!(
            "'{}' -s '{}' -e \"{signals}\" && sleep 30",
            source.binary.display(),
            source.name,
        ),
    );
    let local = || {
        remuda::connection::local::request(socket, &Request::WorkspaceEvents { after: None })
            .unwrap()
    };
    wait_for(
        "session attention",
        Duration::from_secs(4),
        || matches!(local(), Response::WorkspaceEvents(page) if page.active.len() == 1 && page.notices.len() == 1),
    );
    let Response::WorkspaceEvents(page) = local() else {
        unreachable!()
    };
    *page
}

#[test]
fn workspace_attention_fans_out_to_local_and_paired_subscribers() {
    use remuda::cluster::{
        membership::join,
        operator::pairing::{PairedConnection, PairedProfile},
    };
    use remuda_core::workspace::events::{AttentionReason, Kind};

    let gateway = Node::start("attention-gateway");
    let source = Node::start("attention-source");
    admit_pair(&gateway, &source);
    let gateway_listener = Listener::start(&gateway);
    let source_listener = Listener::start(&source);
    point_client_at(&gateway, &source, &source_listener);
    let (invite, browser_key) = pair_browser_client(&gateway, gateway_listener.address, "--client");
    let (_, other_key) = pair_browser_client(&gateway, gateway_listener.address, "--client");
    let connect = |key: Zeroizing<Vec<u8>>| {
        PairedConnection::new(
            PairedProfile {
                address: invite.issuer_addr,
                issuer: invite.issuer_fingerprint.clone(),
                issuer_key: invite.issuer_static_pubkey,
                standby: None,
                standby_fingerprint: None,
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(key.clone()),
        )
    };
    let first = connect(browser_key);
    let second = connect(other_key);
    let origin = source.fingerprint();
    let poll = |browser: &PairedConnection, after: Option<&str>| {
        let Response::WorkspaceEvents(page) =
            browser.workspace_events(Some(&origin), after).unwrap()
        else {
            panic!("expected workspace events")
        };
        *page
    };
    let initial = poll(&first, None);
    assert!(initial.active.is_empty() && initial.cursor.is_some());
    assert!(matches!(
        connect(join::generate_client_key().unwrap()).workspace_events(Some(&origin), None),
        Err(_) | Ok(Response::Error(_))
    ));

    let socket = remuda::daemon::socket_path_in(&source.runtime, &source.name);
    let page = start_workspace_attention_proof(&source, &socket);
    let next = poll(&first, initial.cursor.as_deref());
    assert!(next.continuous);
    assert_eq!(next.active, page.active);
    assert_eq!(next.recent, page.recent);
    assert_eq!(next.notices, page.notices);
    assert_eq!(next.notices.len(), 1);
    for browser in [&first, &second] {
        assert_eq!(poll(browser, None), page);
        let unchanged = poll(browser, page.cursor.as_deref());
        assert!(
            unchanged.continuous && unchanged.recent.is_empty() && unchanged.notices.is_empty()
        );
        assert_eq!(unchanged.active, page.active);
    }
    let Kind::SessionAttention {
        session,
        instance_id,
        reason: AttentionReason::Question,
    } = &page.active[0].kind
    else {
        panic!("expected a question from the exact live instance");
    };
    assert_eq!(session, "attention-proof");
    assert!(!instance_id.is_empty());
    assert_eq!(
        page.notices[0].kind,
        Kind::AutoReviewDenied {
            session: session.clone(),
            instance_id: instance_id.clone()
        }
    );
    assert!(!serde_json::to_string(&page).unwrap().contains("review-1"));
    let closed = remuda::connection::local::request(
        &socket,
        &Request::Close {
            name: session.clone(),
            instance_id: Some(instance_id.clone()),
            confirm: Some(true),
        },
    )
    .unwrap();
    assert_eq!(closed, Response::Ok);
    for browser in [&first, &second] {
        let cleared = poll(browser, page.cursor.as_deref());
        assert!(cleared.continuous && cleared.active.is_empty() && cleared.recent.is_empty());
    }
}

#[test]
fn ipad_pairing_can_open_peer_terminal_and_document() {
    use remuda::cluster::membership::join;
    use remuda::cluster::operator::pairing::{PairedConnection, PairedProfile};

    let gateway = Node::start("ipad-gateway");
    let mut peer = Node::start_with_env(
        "ipad-peer",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())],
    );
    admit_pair(&gateway, &peer);
    let gateway_listener = Listener::start(&gateway);
    let peer_listener = Listener::start(&peer);
    point_client_at(&gateway, &peer, &peer_listener);
    point_client_at(&peer, &gateway, &gateway_listener);
    let url = start_paired_proof_session(&peer);

    let (invite, key) = pair_browser_client(&gateway, gateway_listener.address, "--client");
    for node in [&gateway, &peer] {
        let output = node.command().args(["-e", r#"
            remuda.session_list_decorate = function()
                return { layout = "compact", agent_kind = "codex", description = "MODEL-CONTEXT-PROOF" }
            end
        "#]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    gateway.start_named_session("gateway-proof", "sleep 20");
    let connect = |key: Zeroizing<Vec<u8>>| {
        PairedConnection::new(
            PairedProfile {
                address: invite.issuer_addr,
                issuer: invite.issuer_fingerprint.clone(),
                issuer_key: invite.issuer_static_pubkey,
                standby: None,
                standby_fingerprint: None,
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(key.clone()),
        )
    };
    let connection = connect(key.clone());
    assert_paired_node_sample(&connection, None);
    assert_paired_node_sample(&connection, Some(&peer.fingerprint()));
    assert!(matches!(
        ClusterClient::system().request(
            invite.issuer_addr,
            &invite.issuer_static_pubkey,
            &key,
            &Request::HostStoragePaths,
        ),
        Err(_) | Ok(Response::Error(_))
    ));
    assert!(matches!(
        connect(join::generate_client_key().unwrap()).node_status(Some(&peer.fingerprint())),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
    ));
    assert!(matches!(
        connection.node_status(Some(&peer.name)),
        Err(error) if error.to_string().contains("not admitted")
    ));
    let nodes = connection.list().unwrap();
    assert_paired_session_metadata(&nodes, &peer.fingerprint());
    let fingerprint = peer.fingerprint();
    let node = nodes
        .iter()
        .find(|node| node.fingerprint == fingerprint)
        .unwrap();
    let session = node
        .sessions
        .as_ref()
        .unwrap()
        .iter()
        .find(|session| session.name == "proof")
        .unwrap();
    check_paired_session(&connection, &fingerprint, session, &url);
    let (_, owner_key) = pair_browser_client(&gateway, gateway_listener.address, "--owner");
    check_paired_drive(&connection, &connect(owner_key), &gateway, &peer);
    peer.stop_daemon();
    assert!(connection.node_status(Some(&fingerprint)).is_err());
    assert_paired_node_sample(&connection, None);
}

fn pair_browser_client(
    gateway: &Node,
    address: SocketAddr,
    invitation_kind: &str,
) -> (
    remuda::cluster::membership::invitation::JoinLine,
    Zeroizing<Vec<u8>>,
) {
    use remuda::cluster::membership::{invitation::JoinLine, join};
    use remuda_core::WallClock;

    let output = gateway
        .command()
        .args([
            "cluster",
            "invite",
            invitation_kind,
            "--addr",
            &address.to_string(),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "client invite command failed");
    let invite =
        JoinLine::decode_client(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
    let key = join::generate_client_key().unwrap();
    let now = SystemWallClock::new().unix_seconds() as i64;
    join::pair_client(&invite, &invite.issuer_fingerprint, &key, now).unwrap();
    (invite, key)
}

fn start_paired_proof_session(peer: &Node) -> url::Url {
    let work = peer.root.join("workdir");
    fs::create_dir(&work).unwrap();
    let doc = work.join("welcome.md");
    fs::write(&doc, b"# Peer document").unwrap();
    let url = url::Url::from_file_path(&doc).unwrap();
    let script = r#"printf '\033[?1000h\033[?1006hready\n'; while IFS= read -r line; do printf 'received:%s\n' "$line"; done"#;
    let lua = format!(
        "remuda.session.new('proof', {{'/bin/sh', '-c', {}}}, {})",
        serde_json::to_string(script).unwrap(),
        serde_json::to_string(&work).unwrap()
    );
    let started = peer.command().args(["-e", &lua]).output().unwrap();
    assert!(started.status.success(), "peer session failed to start");
    url
}

fn assert_paired_session_metadata(
    nodes: &[remuda::cluster::membership::join::ClientNodeSessions],
    fingerprint: &str,
) {
    for node in nodes {
        if node.issuer || node.fingerprint == fingerprint {
            let view = node
                .view
                .as_ref()
                .expect("paired session list includes display metadata");
            assert!(view.entries().iter().any(|entry| {
                (0..entry.lines.len())
                    .filter_map(|line| entry.plain_line(line))
                    .any(|line| line.contains("MODEL-CONTEXT-PROOF"))
            }));
        }
    }
}

fn check_paired_drive(
    connection: &remuda::cluster::operator::pairing::PairedConnection,
    owner: &remuda::cluster::operator::pairing::PairedConnection,
    gateway: &Node,
    peer: &Node,
) {
    use remuda::cluster::operator::browser::Reply;
    use remuda_core::protocol::WorkspaceDocumentOp;

    assert!(matches!(
        connection.list_drive(None, None).unwrap(),
        Reply::Directory(_)
    ));
    let file = gateway.root.join("document for Drive.md");
    let body = b"# Shared Drive document\n".repeat(4096);
    fs::write(&file, &body).unwrap();
    let uri = connection
        .upload_drive(&file, Some("remuda:///shared"))
        .unwrap();
    assert_eq!(uri, "remuda:///shared/document for Drive.md");
    assert!(matches!(
        owner.list_drive(Some("remuda:///shared".into()), None).unwrap(),
        Reply::Directory(page) if page.entries.iter().any(|entry| entry.uri == uri)
    ));
    assert_eq!(owner.read_drive(&uri).unwrap(), body);

    let peer_socket = remuda::daemon::socket_path_in(&peer.runtime, &peer.name);
    wait_for(
        "the other node can read the uploaded Drive file",
        Duration::from_secs(8),
        || {
            remuda_client_core::document::wire::read_workspace(&uri, 128 * 1024, |operation| {
                let request = Request::WorkspaceDocument(operation);
                let response = remuda::connection::local::request(&peer_socket, &request)?;
                remuda_client_core::document::wire::decode_reply(response)
            })
            .is_ok_and(|bytes| bytes == body)
        },
    );

    fs::write(&file, b"replacement must not overwrite").unwrap();
    assert!(owner
        .upload_drive(&file, Some("remuda:///shared"))
        .unwrap_err()
        .contains("already exists"));
    assert_eq!(connection.read_drive(&uri).unwrap(), body);
    assert!(owner
        .read_drive(url::Url::from_file_path(&file).unwrap().as_str())
        .is_err());

    let local = gateway.root.join("empty.txt");
    fs::write(&local, []).unwrap();
    let socket = remuda::daemon::socket_path_in(&gateway.runtime, &gateway.name);
    let local_uri = remuda_client_core::drive_upload::upload_file(&local, None, |upload| {
        let request = Request::WorkspaceDocument(WorkspaceDocumentOp::Upload(upload));
        let reply = remuda::connection::local::request(&socket, &request)?;
        remuda_client_core::document::wire::decode_reply(reply)
    })
    .unwrap();
    assert_eq!(connection.read_drive(&local_uri).unwrap(), b"");

    // The historical paired Drive folder setting no longer gates workspace Drive.
    let config = gateway.root.join("config/remuda");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("ipad-drive.json"), br#"{"directory":null}"#).unwrap();
    assert_eq!(connection.read_drive(&uri).unwrap(), body);
    assert!(matches!(
        owner.list_drive(None, None).unwrap(),
        Reply::Directory(_)
    ));
}

fn assert_paired_node_sample(
    connection: &remuda::cluster::operator::pairing::PairedConnection,
    fingerprint: Option<&str>,
) {
    wait_for("paired node sample", Duration::from_secs(4), || {
        matches!(
            connection.node_status(fingerprint),
            Ok(Some(sample)) if sample.daemon_version.is_some() && sample.cli_version.is_some()
        )
    });
}

fn check_paired_session(
    connection: &remuda::cluster::operator::pairing::PairedConnection,
    fingerprint: &str,
    session: &remuda::cluster::membership::join::ClientSession,
    url: &url::Url,
) {
    use remuda::strict_input::InputTransport;

    let instance = session.instance_id.as_ref().unwrap();
    let mut terminal = connection
        .bind(Some(fingerprint), &session.name, instance)
        .unwrap();
    assert_eq!(terminal.source_node(), fingerprint);
    let contains = |screen: Response, needle: &str| match screen {
        Response::StyledScreen { rows, .. } => rows
            .iter()
            .flatten()
            .map(|run| run.text.as_str())
            .collect::<String>()
            .contains(needle),
        other => panic!("unexpected workspace terminal screen: {other:?}"),
    };
    wait_for("peer terminal ready", Duration::from_secs(3), || {
        contains(terminal.capture(0).unwrap(), "ready")
    });
    assert!(matches!(terminal.send(&Request::InstanceMouseState {
        name: session.name.clone(), instance_id: instance.clone(),
    }).unwrap(), Response::MouseState(state) if state.encoding == remuda_core::agent::MouseEncoding::Sgr));
    let mut input = Request::RemoteInputLine {
        name: session.name.clone(),
        instance_id: "stale-instance".into(),
        client_id: "0123456789abcdef0123456789abcdef".into(),
        seq: 1,
        bytes: b"ipad-test".to_vec(),
    };
    assert_eq!(terminal.send(&input).unwrap(), Response::WrongInstance);
    let Request::RemoteInputLine { instance_id, .. } = &mut input else {
        unreachable!()
    };
    instance_id.clone_from(instance);
    assert_eq!(
        terminal.send(&input).unwrap(),
        Response::Ack { duplicate: false }
    );
    wait_for(
        "input reflected on iPad terminal",
        Duration::from_secs(3),
        || contains(terminal.capture(0).unwrap(), "received:ipad-test"),
    );
    for _ in 0..12 {
        assert!(contains(terminal.capture(0).unwrap(), "received:ipad-test"));
    }
    assert_eq!(
        terminal.read_session_file(url.as_str()).unwrap(),
        b"# Peer document"
    );
}

#[test]
#[cfg(unix)]
fn real_remote_cluster_tree_selected_session_input_reaches_the_peer() {
    // The daemon is forced non-hosted below, so this test always runs on the
    // in-process path even when hosting is the process default.
    let client_node = Node::start("r1-input-client");
    let server_node = Node::start_with_env(
        "r1-input-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())],
    );
    selected_session_input_case(&client_node, &server_node, false);
}

#[test]
#[cfg(unix)]
fn real_hosted_remote_cluster_tree_selected_session_input_reaches_the_peer() {
    // No skip: hosted is the default backend and must accept selected input.
    let client_node = Node::start("r1-hosted-input-client");
    let server_node = Node::start_with_env(
        "r1-hosted-input-server",
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "1".into())],
    );
    selected_session_input_case(&client_node, &server_node, true);
}

fn selected_session_input_case(client_node: &Node, server_node: &Node, hosted: bool) {
    admit_pair(client_node, server_node);
    let listener = Listener::start(server_node);
    let control = server_node
        .command()
        .args(["cluster", "control", "on"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "cluster control failed: {control:?}"
    );
    server_node.start_named_session(
        "proof",
        "stty raw -echo; printf 'READY\\r\\n'; while :; do byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1 | tr -d ' '); case \"$byte\" in 121) printf '\\r\\ngot=y\\r\\n' ;; esac; done",
    );
    if hosted {
        let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
        wait_for(
            "hosted session registration",
            Duration::from_secs(10),
            || {
                matches!(
                    remuda::connection::local::request(&socket, &Request::SessionHostBuilds),
                    Ok(Response::SessionHostBuilds(builds)) if !builds.is_empty()
                )
            },
        );
    }

    let registry_path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();

    // The session target selects and attaches deterministically, so this does
    // not depend on tree navigation.
    let target = format!("{}/proof", server_node.fingerprint());
    let mut tui = RemoteTui::start(client_node, Some(&target));
    tui.wait_for("READY", Duration::from_secs(10));
    tui.wait_for("remote live · reachable", Duration::from_secs(10));

    let output_start = tui.output_len();
    tui.writer.write_all(b"y\r").unwrap();
    tui.wait_for_from(output_start, "got=y", Duration::from_secs(10));
}

#[test]
fn patched_noise_interoperates_with_the_previous_binary_in_both_directions() {
    let Some(previous) = std::env::var_os("REMUDA_NOISE_COMPAT_BIN").map(PathBuf::from) else {
        return;
    };
    let current = Node::start("patched-noise");
    let previous = Node::start_with_binary("previous-noise", previous);
    admit_pair(&current, &previous);
    let current_listener = Listener::start(&current);
    let previous_listener = Listener::start(&previous);
    current.start_named_session("current-proof", "sleep 30");
    previous.start_named_session("previous-proof", "sleep 30");
    assert!(cluster_list(&current, &previous, &previous_listener)
        .iter()
        .any(|session| session.name == "previous-proof"));
    let old_cli = previous
        .command()
        .args([
            "cluster",
            "call",
            &current.fingerprint(),
            "--addr",
            &current_listener.address.to_string(),
            "list",
        ])
        .output()
        .unwrap();
    assert!(old_cli.status.success(), "{old_cli:?}");
    assert!(
        String::from_utf8_lossy(&old_cli.stdout).contains("current-proof"),
        "{old_cli:?}"
    );
}

#[test]
fn real_old_peer_rejects_the_view_and_the_tree_falls_back_to_plain_rows() {
    let Some(old) = std::env::var_os("REMUDA_OLD_PEER_BIN").map(PathBuf::from) else {
        eprintln!("skip: set REMUDA_OLD_PEER_BIN to a build that predates RenderedSessionList");
        return;
    };
    assert!(old.is_file(), "REMUDA_OLD_PEER_BIN is not a file");

    let client_node = Node::start("old-view-client");
    let server_node = Node::start_with_binary("old-view-server", old);
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_named_session("proof", "sleep 30");
    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();

    // The old peer's refusal is exactly what RemoteViewLoader classifies as
    // unsupported (long backoff), not a transient retry.
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: Duration::from_secs(3),
            total: Duration::from_secs(3),
        },
    );
    let reply = client
        .request(
            listener.address,
            &server_node.public,
            &client_node.private,
            &Request::RenderedSessionList { width: 48 },
        )
        .unwrap();
    assert_eq!(
        reply,
        Response::Error("invalid remote request".into()),
        "old peers must refuse the view as an unknown request"
    );

    let mut tui = RemoteTui::start(&client_node, Some(&server_node.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(10));
    let screen = tui.screen_text();
    assert!(screen.contains("proof"), "{screen}");
    // The plain row is still actionable: x asks to close the selected peer
    // session even though no rendered view exists.
    tui.writer.write_all(b"x").unwrap();
    tui.wait_for("kill proof?", Duration::from_secs(5));
}

#[test]
#[allow(clippy::too_many_lines)] // One end-to-end contract case.
fn real_modern_peer_list_carries_bounded_team_metadata() {
    let client_node = Node::start("team-client");
    let server_node = Node::start("team-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_named_session("proof", "sleep 30");
    client_node.start_named_session("remote-lead", "sleep 30");
    client_node.start_named_session("local-member", "sleep 30");
    let client_socket = remuda::daemon::socket_path_in(&client_node.runtime, &client_node.name);
    let Response::Sessions(client_sessions) =
        remuda::connection::local::request(&client_socket, &Request::List).unwrap()
    else {
        panic!("client list failed");
    };
    let client_instance = |name: &str| {
        client_sessions
            .iter()
            .find(|row| row.name == name)
            .unwrap()
            .instance_id
            .clone()
            .unwrap()
    };
    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();

    let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
    let Response::Sessions(listed) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("local list failed");
    };
    let proof = listed.iter().find(|row| row.name == "proof").unwrap();
    let instance = proof.instance_id.clone().unwrap();
    let team = remuda_core::registry::SessionTeam {
        agent_kind: Some("codex".into()),
        model: Some("gpt-6.1".into()),
        leader: Some(remuda_core::registry::TeamLeader {
            name: "proof".into(),
            instance_id: instance.clone(),
        }),
        remote_leader: Some(remuda_core::registry::RemoteTeamLeader {
            node_fingerprint: client_node.fingerprint(),
            leader: remuda_core::registry::TeamLeader {
                name: "remote-lead".into(),
                instance_id: client_instance("remote-lead"),
            },
        }),
        depth: 1,
    };
    assert_eq!(
        remuda::connection::local::request(
            &socket,
            &Request::SetSessionTeam {
                name: "proof".into(),
                instance_id: instance.clone(),
                team: Some(team.clone()),
            }
        )
        .unwrap(),
        Response::Ok
    );

    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: Duration::from_secs(3),
            total: Duration::from_secs(3),
        },
    );
    let peer = client
        .request(
            listener.address,
            &server_node.public,
            &client_node.private,
            &Request::List,
        )
        .unwrap();
    let Response::Sessions(rows) = peer else {
        panic!("unexpected peer list: {peer:?}");
    };
    let proof = rows.iter().find(|row| row.name == "proof").unwrap();
    assert_eq!(proof.team, Some(team.clone()));

    let member_team = remuda_core::registry::SessionTeam {
        remote_leader: Some(remuda_core::registry::RemoteTeamLeader {
            node_fingerprint: server_node.fingerprint(),
            leader: remuda_core::registry::TeamLeader {
                name: "proof".into(),
                instance_id: instance.clone(),
            },
        }),
        ..Default::default()
    };
    assert_eq!(
        remuda::connection::local::request(
            &client_socket,
            &Request::SetSessionTeam {
                name: "local-member".into(),
                instance_id: client_instance("local-member"),
                team: Some(member_team),
            },
        )
        .unwrap(),
        Response::Ok
    );
    let target = format!("{}/proof", server_node.fingerprint());
    let tui = RemoteTui::start_at_size(&client_node, Some(&target), 58, 34);
    let client_node_label =
        remuda::cluster::membership::addressing::node_label(&client_node.fingerprint());
    let server_node_label =
        remuda::cluster::membership::addressing::node_label(&server_node.fingerprint());
    tui.wait_for(
        &format!("Led by {client_node_label} / remote-lead"),
        Duration::from_secs(8),
    );
    tui.wait_for(
        &format!("Led by {server_node_label} / proof"),
        Duration::from_secs(8),
    );

    // Unknown/stale instances and malformed bounds never enter the list.
    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::SetSessionTeam {
                name: "proof".into(),
                instance_id: "stale".into(),
                team: None,
            }
        )
        .unwrap(),
        Response::Error(_)
    ));
    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::SetSessionTeam {
                name: "proof".into(),
                instance_id: instance,
                team: Some(remuda_core::registry::SessionTeam {
                    model: Some("x".repeat(65)),
                    ..remuda_core::registry::SessionTeam::default()
                }),
            }
        )
        .unwrap(),
        Response::Error(_)
    ));
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("local list failed");
    };
    assert_eq!(
        rows.iter().find(|row| row.name == "proof").unwrap().team,
        Some(team)
    );
}

/// The real Butler producer, not a test-only setter call: boot the actual mod
/// from a remuda-butler checkout, launch agents through its launch path, and
/// read the structured team back over the cluster's List. Set
/// `REMUDA_BUTLER_SRC` to the checkout root (the directory holding
/// `extension.toml`). Run explicitly with `cargo test --test cluster_remote
/// real_butler_launch_publishes_team_metadata_to_a_remote_list -- --ignored`.
#[test]
#[ignore = "requires a separate remuda-butler checkout"]
#[allow(clippy::too_many_lines)] // One assembled path: boot, launch, reparent, remote list.
fn real_butler_launch_publishes_team_metadata_to_a_remote_list() {
    let client_node = Node::start_with_env(
        "team-live-client",
        vec![("REMUDA_NO_UPDATE_CHECK".into(), "1".into())],
    );
    let mut server_node = Node::start_with_env(
        "team-live-server",
        vec![("REMUDA_NO_UPDATE_CHECK".into(), "1".into())],
    );
    boot_butler_fixture(&mut server_node);
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    point_client_at(&client_node, &server_node, &listener);

    let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
    let rows = local_rows(&socket);
    let root_instance = rows
        .iter()
        .find(|row| row.name == "butler")
        .and_then(|row| row.instance_id.clone())
        .expect("root instance");

    eval_node(
        &server_node,
        "return remuda._butler_launch('codex', 'member', 'gpt-6.1', 'butler')",
    );
    wait_for("member team", Duration::from_secs(30), || {
        local_rows(&socket)
            .iter()
            .any(|row| row.name == "member" && row.team.is_some())
    });
    let rows = local_rows(&socket);
    let member = rows.iter().find(|row| row.name == "member").unwrap();
    let member_instance = member.instance_id.clone().unwrap();
    let member_team = member.team.as_ref().expect("member team");
    assert_eq!(member_team.agent_kind.as_deref(), Some("codex"));
    assert_eq!(member_team.model.as_deref(), Some("gpt-6.1"));
    assert_eq!(member_team.depth, 1);
    let leader = member_team.leader.as_ref().expect("member leader");
    assert_eq!(leader.name, "butler");
    assert_eq!(leader.instance_id, root_instance);
    let root_team = rows
        .iter()
        .find(|row| row.name == "butler")
        .and_then(|row| row.team.as_ref())
        .expect("root team");
    assert_eq!(root_team.depth, 0);
    assert!(root_team.leader.is_none());

    // A child inherits depth 2 and the member's exact instance.
    eval_node(
        &server_node,
        "return remuda._butler_launch('codex', 'child', 'gpt-6.2', 'member')",
    );
    wait_for("child team", Duration::from_secs(30), || {
        local_rows(&socket)
            .iter()
            .any(|row| row.name == "child" && row.team.is_some())
    });
    let rows = local_rows(&socket);
    let child_team = rows
        .iter()
        .find(|row| row.name == "child")
        .and_then(|row| row.team.as_ref())
        .expect("child team");
    assert_eq!(child_team.depth, 2);
    assert_eq!(
        child_team
            .leader
            .as_ref()
            .map(|leader| leader.instance_id.as_str()),
        Some(member_instance.as_str())
    );

    // Closing the leader reparents the child to the root; the exited instance
    // must not keep a leader relation in the next list.
    eval_node(&server_node, "return remuda.close('member')");
    wait_for(
        "child adoption after member exit",
        Duration::from_secs(20),
        || {
            let rows = local_rows(&socket);
            !rows.iter().any(|row| row.name == "member")
                && rows.iter().any(|row| {
                    row.name == "child" && row.team.as_ref().is_some_and(|team| team.depth == 1)
                })
        },
    );
    let rows = local_rows(&socket);
    assert!(
        !rows.iter().any(|row| row.name == "member"),
        "the closed member is still listed"
    );
    let child_team = rows
        .iter()
        .find(|row| row.name == "child")
        .and_then(|row| row.team.as_ref())
        .expect("child team after adoption");
    assert_eq!(child_team.depth, 1);
    let leader = child_team.leader.as_ref().expect("adopted child leader");
    assert_eq!(leader.name, "butler");
    assert_eq!(leader.instance_id, root_instance);

    // The same snapshot survives the cluster boundary.
    let peer = cluster_list(&client_node, &server_node, &listener);
    let child_team = peer
        .iter()
        .find(|row| row.name == "child")
        .and_then(|row| row.team.as_ref())
        .expect("remote child team");
    assert_eq!(child_team.depth, 1);
    assert_eq!(
        child_team
            .leader
            .as_ref()
            .map(|leader| leader.instance_id.as_str()),
        Some(root_instance.as_str())
    );
    assert!(!peer.iter().any(|row| row.name == "member"));
}

/// Uses the real `team` command from the Butler checkout in `REMUDA_BUTLER_SRC`.
#[test]
#[ignore = "requires a remuda-butler checkout with the cross-node team command"]
fn real_butler_team_link_is_visible_to_a_remote_list() {
    use remuda_core::registry::{RemoteTeamLeader, TeamLeader};

    let lead = Node::start("team-remote-lead");
    let mut member = Node::start("team-operator-member");
    boot_butler_fixture(&mut member);
    admit_pair(&member, &lead);
    let lead_inbound = Listener::start(&lead);
    let member_inbound = Listener::start(&member);
    point_client_at(&member, &lead, &lead_inbound);
    point_client_at(&lead, &member, &member_inbound);

    lead.start_named_session("remote-lead", "while :; do sleep 1; done");
    eval_node(
        &member,
        "return remuda._butler_launch('codex', 'local-member', 'gpt-6.1', 'butler')",
    );
    let socket = remuda::daemon::socket_path_in(&member.runtime, &member.name);
    wait_for("managed member", Duration::from_secs(15), || {
        local_rows(&socket)
            .iter()
            .any(|row| row.name == "local-member" && row.team.is_some())
    });
    let exact_leader = cluster_list(&member, &lead, &lead_inbound)
        .into_iter()
        .find(|row| row.name == "remote-lead" && row.alive && !row.unavailable)
        .expect("live leader returned by its node");
    let remote_leader = RemoteTeamLeader {
        node_fingerprint: lead.fingerprint(),
        leader: TeamLeader {
            name: exact_leader.name,
            instance_id: exact_leader.instance_id.expect("leader instance"),
        },
    };
    let read_team = || {
        cluster_list(&lead, &member, &member_inbound)
            .into_iter()
            .find(|row| row.name == "local-member")
            .and_then(|row| row.team)
            .expect("member metadata returned by its node")
    };
    let before = read_team();
    assert!(before.remote_leader.is_none());
    assert_eq!(before.leader.as_ref().unwrap().name, "butler");

    let leader_arg = format!("remote-lead@{}", remote_leader.node_fingerprint);
    let linked = member
        .command()
        .args(["butler", "team", "link", "local-member", &leader_arg])
        .output()
        .unwrap();
    assert!(linked.status.success(), "team link failed: {linked:?}");
    let mut expected = before.clone();
    expected.remote_leader = Some(remote_leader);
    assert_eq!(read_team(), expected);

    let cleared = member
        .command()
        .args(["butler", "team", "clear", "local-member"])
        .output()
        .unwrap();
    assert!(cleared.status.success(), "team clear failed: {cleared:?}");
    assert_eq!(read_team(), before);
}

fn boot_butler_fixture(node: &mut Node) {
    let butler_src = std::env::var_os("REMUDA_BUTLER_SRC")
        .map(PathBuf::from)
        .expect("set REMUDA_BUTLER_SRC to the remuda-butler checkout with the team producer");
    assert!(
        butler_src.join("extension.toml").is_file(),
        "REMUDA_BUTLER_SRC has no extension.toml"
    );
    assert!(
        butler_src.join("packages/butler/init.lua").is_file(),
        "REMUDA_BUTLER_SRC has no packages/butler/init.lua"
    );
    install_butler_mod(node, &butler_src);
    node.restart_daemon();

    // Use the real launcher and roster with harmless shells as agent processes.
    eval_node(
        node,
        "remuda._butler_argv = {'sh', '-c', 'while :; do sleep 1; done'}; \
         remuda._butler_skip_relay = true",
    );
    let exec = node.command().args(["exec", "butler"]).output().unwrap();
    assert!(exec.status.success(), "butler boot failed: {exec:?}");
    wait_for("butler bus", Duration::from_secs(15), || {
        eval_node(node, "return remuda._butler_bus ~= nil") == "true"
    });
    wait_for("butler root instance", Duration::from_secs(30), || {
        eval_node(
            node,
            "local a = remuda._butler_bus.agents.butler; \
             return type(a) == 'table' and type(a.instance_id) == 'string' and a.instance_id ~= ''",
        ) == "true"
    });
}

fn install_butler_mod(node: &Node, source: &Path) {
    let root = node.root.join("data/remuda/mods/butler");
    fs::create_dir_all(&root).unwrap();
    fs::copy(source.join("extension.toml"), root.join("extension.toml")).unwrap();
    copy_tree(&source.join("packages"), &root.join("packages"));
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let to = target.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

fn eval_node(node: &Node, code: &str) -> String {
    let output = node.command().args(["-e", code]).output().unwrap();
    assert!(
        output.status.success(),
        "eval failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn local_rows(socket: &Path) -> Vec<remuda_core::registry::SessionSummary> {
    match remuda::connection::local::request(socket, &Request::List).unwrap() {
        Response::Sessions(rows) => rows,
        other => panic!("unexpected local list: {other:?}"),
    }
}

fn point_client_at(client_node: &Node, server_node: &Node, listener: &Listener) {
    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
}

fn cluster_list(
    client_node: &Node,
    server_node: &Node,
    listener: &Listener,
) -> Vec<remuda_core::registry::SessionSummary> {
    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: Duration::from_secs(3),
            total: Duration::from_secs(3),
        },
    );
    match client
        .request(
            listener.address,
            &server_node.public,
            &client_node.private,
            &Request::List,
        )
        .unwrap()
    {
        Response::Sessions(rows) => rows,
        other => panic!("unexpected peer list: {other:?}"),
    }
}

#[test]
fn team_contract_is_additive_and_unknown_fields_are_ignored() {
    let summary = remuda_core::registry::SessionSummary {
        id: "id".into(),
        name: "proof".into(),
        instance_id: Some("instance".into()),
        output_version: None,
        alive: true,
        idle: Duration::ZERO,
        output_idle: None,
        size: remuda_core::Size::new(80, 24),
        attached: false,
        human_idle: None,
        mouse_tracking: false,
        unavailable: false,
        program_status: None,
        program_title: None,
        program_status_age_ms: None,
        remote_input_disabled: false,
        team: Some(remuda_core::registry::SessionTeam {
            agent_kind: Some("codex".into()),
            ..remuda_core::registry::SessionTeam::default()
        }),
    };
    let mut value = serde_json::to_value(&summary).unwrap();
    assert_eq!(value["team"]["agent_kind"], "codex");
    let object = value.as_object_mut().unwrap();
    object.remove("team");
    object.insert("future_field".into(), serde_json::json!({ "x": 1 }));
    let parsed: remuda_core::registry::SessionSummary = serde_json::from_value(value).unwrap();
    assert!(parsed.team.is_none());

    let mut cleared = summary;
    cleared.team = None;
    let value = serde_json::to_value(&cleared).unwrap();
    assert!(value.get("team").is_none(), "{value}");
}

#[test]
fn real_old_peer_omits_team_and_still_lists_cleanly() {
    let Some(old) = std::env::var_os("REMUDA_OLD_PEER_BIN").map(PathBuf::from) else {
        eprintln!("skip: set REMUDA_OLD_PEER_BIN to a build that predates team metadata");
        return;
    };
    assert!(old.is_file(), "REMUDA_OLD_PEER_BIN is not a file");
    let client_node = Node::start("old-team-client");
    let server_node = Node::start_with_binary("old-team-server", old);
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_named_session("proof", "sleep 30");
    let path = client_node
        .state
        .join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server_node.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();

    let client = ClusterClient::with_timeouts(
        Arc::new(SystemWallClock::new()),
        ClientTimeouts {
            connect: Duration::from_secs(2),
            read: Duration::from_secs(3),
            total: Duration::from_secs(3),
        },
    );
    let Response::Sessions(rows) = client
        .request(
            listener.address,
            &server_node.public,
            &client_node.private,
            &Request::List,
        )
        .unwrap()
    else {
        panic!("old peer list failed");
    };
    assert!(rows.iter().any(|row| row.name == "proof"));
    assert!(rows.iter().all(|row| row.team.is_none()));
}

fn pane_pair(label: &str) -> (Node, Node) {
    let client = Node::start(&format!("{label}-client"));
    let server = Node::start(&format!("{label}-server"));
    connect_pane_pair(client, server)
}

fn pane_pair_with_legacy_names(label: &str) -> (Node, Node) {
    let client = Node::start(&format!("{label}-client"));
    let server = Node::start_with_env(
        &format!("{label}-server"),
        vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())],
    );
    connect_pane_pair(client, server)
}

fn connect_pane_pair(client: Node, server: Node) -> (Node, Node) {
    admit_pair(&client, &server);
    let listener = Listener::start(&server);
    let path = client.state.join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == server.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    (client, server)
}

fn local_session(server: &Node, name: &str) -> Response {
    remuda::connection::local::request(
        &remuda::daemon::socket_path_in(&server.runtime, &server.name),
        &Request::New {
            name: Some(name.into()),
            command: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            size: remuda_core::Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap()
}

#[test]
fn node_pane_confirmation_does_not_kill_a_recreated_session() {
    let (client, server) = pane_pair("view-recreate");
    assert!(matches!(
        local_session(&server, "proof"),
        Response::Value(_)
    ));
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(10));
    tui.writer.write_all(b"x").unwrap();
    tui.wait_for("kill proof?", Duration::from_secs(5));
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let response = remuda::connection::local::request(
        &socket,
        &Request::Close {
            name: "proof".into(),
            instance_id: None,
            confirm: None,
        },
    )
    .unwrap();
    assert_eq!(response, Response::Ok);
    assert!(matches!(
        local_session(&server, "proof"),
        Response::Value(_)
    ));
    std::thread::sleep(Duration::from_millis(700));
    tui.writer.write_all(b"y").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("list failed");
    };
    assert!(
        rows.iter().any(|row| row.name == "proof" && row.alive),
        "new session must remain alive"
    );
}

#[test]
fn node_pane_confirmation_never_emits_peer_terminal_commands() {
    let (client, server) = pane_pair_with_legacy_names("view-escape");
    let name = "proof\x1b]0;PWNED\x07";
    assert!(matches!(local_session(&server, name), Response::Value(_)));
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(10));
    let offset = tui.output_len();
    tui.writer.write_all(b"x").unwrap();
    tui.wait_for("kill \"proof", Duration::from_secs(5));
    assert!(
        !tui.raw_text_from(offset).contains("\x1b]0;PWNED\x07"),
        "peer name must not emit terminal command"
    );
}

#[test]
fn node_pane_keeps_selected_instance_when_decorated_view_falls_back() {
    let (client, server) = pane_pair("view-order");
    assert!(matches!(local_session(&server, "aa"), Response::Value(_)));
    assert!(matches!(local_session(&server, "zz"), Response::Value(_)));
    let config = server.command().args(["-e", "remuda.session_order=function() return {{name='zz'},{name='aa'}} end; remuda.session_list_decorate=function() return {layout='compact', description='MODELTEST'} end"]).output().unwrap();
    assert!(config.status.success());
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("MODELTEST", Duration::from_secs(10));
    let disable = server
        .command()
        .args([
            "-e",
            "remuda._render_sessions_snapshot=function() error('unsupported') end",
        ])
        .output()
        .unwrap();
    assert!(disable.status.success());
    wait_for("view fallback", Duration::from_secs(8), || {
        !tui.screen_text().contains("MODELTEST")
    });
    tui.writer.write_all(b"x").unwrap();
    tui.wait_for("kill aa?", Duration::from_secs(4));
}

#[test]
fn node_pane_fallback_keeps_spaced_and_combining_names_actionable() {
    for (tag, name, label) in [
        ("spaces", " leading ", "\" leading \""),
        ("combining", "e\u{301}", "\"e\\u{301}\""),
    ] {
        let (client, server) = pane_pair(tag);
        assert!(matches!(local_session(&server, name), Response::Value(_)));
        let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
        tui.wait_for(label, Duration::from_secs(10));
        tui.writer.write_all(b"x").unwrap();
        tui.wait_for(&format!("kill {label}?"), Duration::from_secs(5));
        tui.writer.write_all(b"y").unwrap();
        let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
        wait_for(
            "closed exact instance",
            Duration::from_secs(5),
            || matches!(remuda::connection::local::request(&socket, &Request::List), Ok(Response::Sessions(rows)) if !rows.iter().any(|row| row.name == name && row.alive)),
        );
    }
}

#[test]
fn node_pane_refuses_actions_when_distinct_names_have_the_same_fallback_label() {
    let (client, server) = pane_pair_with_legacy_names("view-label-collision");
    let name_control = "proof\x1b";
    let name_literal = "\"proof\\u{1b}\"";
    assert!(matches!(
        local_session(&server, name_control),
        Response::Value(_)
    ));
    assert!(matches!(
        local_session(&server, name_literal),
        Response::Value(_)
    ));
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("proof\\u{1b}", Duration::from_secs(10));
    tui.writer.write_all(b"x").unwrap();
    tui.wait_for("kill", Duration::from_secs(3));
    tui.writer.write_all(b"y").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let Response::Sessions(rows) =
        remuda::connection::local::request(&socket, &Request::List).unwrap()
    else {
        panic!("list failed");
    };
    assert!(rows.iter().any(|row| row.name == name_control && row.alive));
    assert!(rows.iter().any(|row| row.name == name_literal && row.alive));
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "single integration scenario with its isolated fake peer"
)]
fn malicious_duplicate_names_never_close_or_focus_an_ambiguous_instance() {
    use std::io::BufRead;
    use std::sync::atomic::AtomicBool;
    let client = Node::start("duplicate-client");
    let peer = Node::start("duplicate-peer");
    admit_pair(&client, &peer);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let path = client.state.join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|entry| entry.node_fp == peer.fingerprint())
        .unwrap()
        .endpoint = Some(address.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    let observed = Arc::new(std::sync::Mutex::new(Vec::<Request>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let peer_private = peer.private.clone();
    let log = observed.clone();
    let done = stop.clone();
    let worker = std::thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut length = None;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().ok();
                }
            }
            let Some(length) = length.filter(|n| *n <= 65535) else {
                continue;
            };
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                continue;
            }
            let Ok(opened) = remuda::cluster::transport::frame::open_request(&peer_private, &body)
            else {
                continue;
            };
            let Ok(request) = serde_json::from_slice::<Request>(&opened.payload) else {
                continue;
            };
            log.lock().unwrap().push(request.clone());
            let row = |instance: &str| remuda_core::SessionSummary {
                id: instance.into(),
                name: "proof".into(),
                instance_id: Some(instance.into()),
                output_version: None,
                alive: true,
                idle: Duration::ZERO,
                output_idle: None,
                size: remuda_core::Size::new(80, 24),
                attached: false,
                human_idle: None,
                mouse_tracking: false,
                unavailable: false,
                program_status: None,
                program_title: None,
                program_status_age_ms: None,
                remote_input_disabled: false,
                team: None,
            };
            let response = match request {
                Request::List => Response::Sessions(vec![row("first"), row("second")]),
                Request::CaptureStyled { .. } => Response::StyledScreen {
                    rows: vec![],
                    instance_id: Some("first".into()),
                    output_version: Some(1),
                    wrapped: vec![],
                    scrollback_len: 0,
                    scrollback_total: 0,
                    cursor: remuda_core::agent::Cursor {
                        row: 0,
                        col: 0,
                        visible: false,
                    },
                },
                Request::RenderedSessionList { .. } => Response::Error("unsupported".into()),
                _ => Response::Ok,
            };
            let body = remuda::cluster::transport::frame::seal_response(
                opened,
                &serde_json::to_vec(&response).unwrap(),
            )
            .unwrap();
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    let mut tui = RemoteTui::start(&client, Some(&peer.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(8));
    tui.writer.write_all(b"\x1b[Bx").unwrap();
    tui.wait_for("duplicate session names", Duration::from_secs(4));
    tui.writer.write_all(b"y").unwrap();
    tui.writer.write_all(b"mhello\r\rtyped").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let requests = observed.lock().unwrap().clone();
    stop.store(true, Ordering::SeqCst);
    worker.join().unwrap();
    assert!(
        !requests.iter().any(|request| matches!(
            request,
            Request::Close { .. } | Request::Input { .. } | Request::InputLine { .. }
        )),
        "ambiguous target was acted on: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| matches!(request, Request::CaptureStyled { .. })),
        "ambiguous preview must not be requested: {requests:?}"
    );
}

#[test]
fn node_pane_distinguishes_ascii_space_from_nonbreaking_space() {
    let (client, server) = pane_pair("view-nbsp");
    assert!(matches!(local_session(&server, "a b"), Response::Value(_)));
    assert!(matches!(
        local_session(&server, "a\u{a0}b"),
        Response::Value(_)
    ));
    let tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("a b", Duration::from_secs(10));
    tui.wait_for("\\u{a0}", Duration::from_secs(10));
}

#[test]
fn node_pane_live_keys_reach_the_displayed_exact_instance() {
    let (client, server) = pane_pair("view-live-keys");
    server.start_named_session(
        "proof",
        "while IFS= read -r line; do printf 'RECV:%s\\n' \"$line\"; done",
    );
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("proof", Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(500));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("every key goes", Duration::from_secs(5));
    tui.writer.write_all(b"hello\r").unwrap();
    tui.wait_for("RECV:hello", Duration::from_secs(8));
}

#[test]
fn node_pane_default_hosted_remote_keys_survive_reload() {
    let (client, server) = pane_pair("hc");
    server.start_named_session("proof", "stty -echo; printf 'HOST_PID:%s\\nHOST_READY' \"$$\"; while IFS= read -r line; do printf 'HOST_RECEIVED:%s\\n' \"$line\"; done");
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let instance = match remuda::connection::local::request(&socket, &Request::List).unwrap() {
        Response::Sessions(rows) => rows
            .into_iter()
            .find(|row| row.name == "proof")
            .unwrap()
            .instance_id
            .unwrap(),
        other => panic!("unexpected list: {other:?}"),
    };
    {
        let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
        tui.wait_for("HOST_READY", Duration::from_secs(10));
        tui.writer.write_all(b"\r").unwrap();
        tui.wait_for("every key goes", Duration::from_secs(5));
        tui.writer.write_all(b"before-reload\r").unwrap();
        tui.wait_for("HOST_RECEIVED:before-reload", Duration::from_secs(10));
    }
    let pid = || {
        let Response::Screen(text) = remuda::connection::local::request(
            &socket,
            &Request::Capture {
                name: "proof".into(),
            },
        )
        .unwrap() else {
            panic!("capture failed")
        };
        text.lines()
            .find_map(|line| line.strip_prefix("HOST_PID:"))
            .expect("PID marker")
            .trim()
            .parse::<u32>()
            .unwrap()
    };
    let original_pid = pid();
    let reload = server.command().args(["reload"]).output().unwrap();
    assert!(
        reload.status.success(),
        "reload: {} {}",
        String::from_utf8_lossy(&reload.stdout),
        String::from_utf8_lossy(&reload.stderr)
    );
    let after = match remuda::connection::local::request(&socket, &Request::List).unwrap() {
        Response::Sessions(rows) => rows
            .into_iter()
            .find(|row| row.name == "proof")
            .unwrap()
            .instance_id
            .unwrap(),
        other => panic!("unexpected list after reload: {other:?}"),
    };
    assert_eq!(after, instance);
    assert_eq!(
        pid(),
        original_pid,
        "reload must keep the same child process"
    );
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("HOST_RECEIVED:before-reload", Duration::from_secs(10));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("every key goes", Duration::from_secs(5));
    tui.writer.write_all(b"after-reload\r").unwrap();
    tui.wait_for("HOST_RECEIVED:after-reload", Duration::from_secs(10));
}

#[test]
fn default_hosted_launch_remote_opt_out_is_advisory_across_reload() {
    let (client, server) = pane_pair("ho");
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let response = remuda::connection::local::request(
        &socket,
        &Request::NewWithInstance {
            name: Some("proof".into()),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "stty -echo; while IFS= read -r line; do printf 'RECV:%s\\n' \"$line\"; done"
                    .into(),
            ],
            size: remuda_core::Size::new(80, 24),
            cwd: None,
            env: None,
            remote_input_disabled: true,
        },
    )
    .unwrap();
    let instance = match response {
        Response::SessionStarted { instance_id, .. } => instance_id,
        other => panic!("failed to create protected session: {other:?}"),
    };
    let registry: Registry = serde_json::from_slice(
        &fs::read(client.state.join("remuda/cluster/authorized_nodes.json")).unwrap(),
    )
    .unwrap();
    let address = registry
        .authorized_nodes
        .iter()
        .find(|entry| entry.node_fp == server.fingerprint())
        .and_then(|entry| entry.endpoint.as_ref())
        .unwrap()
        .parse()
        .unwrap();
    let peer = ClusterClient::system();
    let request = || Request::Input {
        name: "proof".into(),
        instance_id: instance.clone(),
        client_id: "2".repeat(32),
        seq: 1,
        bytes: b"do-not-send\r".to_vec(),
    };
    // #941/#951: the per-session opt-out is advisory and never blocks an
    // admitted peer; the request is admitted and the bytes are written.
    assert!(matches!(
        peer.request(address, &server.public, &client.private, &request())
            .unwrap(),
        Response::Ack { .. }
    ));
    let reload = server.command().args(["reload"]).output().unwrap();
    assert!(
        reload.status.success(),
        "reload: {} {}",
        String::from_utf8_lossy(&reload.stdout),
        String::from_utf8_lossy(&reload.stderr)
    );
    assert!(matches!(
        peer.request(address, &server.public, &client.private, &request())
            .unwrap(),
        Response::Ack { .. }
    ));
    let delivered = wait_for_marker(
        || {
            matches!(
                remuda::connection::local::request(
                    &socket,
                    &Request::Capture {
                        name: "proof".into(),
                    },
                ),
                Ok(Response::Screen(text)) if text.contains("RECV:do-not-send")
            )
        },
        Duration::from_secs(5),
        Duration::from_millis(20),
    );
    assert!(
        delivered,
        "the admitted remote input never reached the child"
    );
}

#[test]
fn hosted_remote_pane_multiline_paste_reaches_session() {
    let (client, server) = pane_pair("host-paste");
    server.start_named_session("proof", "stty -echo; printf 'PASTE_READY\\n'; while IFS= read -r line; do printf 'PASTE_RECEIVED:%s\\n' \"$line\"; done");
    let mut tui = RemoteTui::start(&client, Some(&server.fingerprint()));
    tui.wait_for("PASTE_READY", Duration::from_secs(10));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("every key goes", Duration::from_secs(5));
    let at = tui.output_len();
    tui.writer
        .write_all(b"\x1b[200~first-line\nsecond-line\n\x1b[201~")
        .unwrap();
    tui.wait_for_from(at, "PASTE_RECEIVED:first-line", Duration::from_secs(10));
    tui.wait_for_from(at, "PASTE_RECEIVED:second-line", Duration::from_secs(10));
}

#[path = "daemon_support/preview_adapter.rs"]
mod preview_adapter;

// Test-only port uses the real authenticated ClusterClient directly, rather than
// RemotePort's cached poller. No input or attachment is issued.
struct PreviewPeer<'a> {
    address: SocketAddr,
    server_key: &'a [u8],
    client_key: &'a [u8],
}
impl remuda::workspace::tui::local::SessionPort for PreviewPeer<'_> {
    type Keys = remuda::connection::local::Hold;
    fn request(&self, request: &Request) -> std::io::Result<Response> {
        ClusterClient::system()
            .request(self.address, self.server_key, self.client_key, request)
            .map_err(std::io::Error::other)
    }
    fn hold(&self, _: &str) -> std::io::Result<Self::Keys> {
        Err(std::io::Error::other("disabled"))
    }
    fn probe(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn probe_verdict(&self, _: &std::io::Error) -> (bool, bool) {
        (false, false)
    }
    fn label(&self) -> String {
        "peer".into()
    }
    fn remote_node(&self) -> Option<String> {
        Some("peer".into())
    }
}

#[test]
fn gui_preview_adapter_real_local_and_pinned_peer() {
    let client_node = Node::start("preview-client");
    let server_node = Node::start("preview-server");
    admit_pair(&client_node, &server_node);
    let listener = Listener::start(&server_node);
    server_node.start_session("printf PREVIEW_REAL_MARKER; sleep 60");
    let socket = remuda::daemon::socket_path_in(&server_node.runtime, &server_node.name);
    let deadline = Instant::now() + Duration::from_secs(10);
    let instance = loop {
        assert!(Instant::now() < deadline, "session instance missing");
        let rows = local_rows(&socket);
        if let Some(id) = rows
            .iter()
            .find(|row| row.name == "proof")
            .and_then(|row| row.instance_id.clone())
        {
            break id;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let peer = PreviewPeer {
        address: listener.address,
        server_key: &server_node.public,
        client_key: &client_node.private,
    };
    wait_for("local preview marker", Duration::from_secs(10), || {
        preview_adapter::preview(&socket, "proof", &instance)
            .is_ok_and(|frame| frame.contains("PREVIEW_REAL_MARKER"))
    });
    wait_for("peer preview marker", Duration::from_secs(10), || {
        preview_adapter::preview(&peer, "proof", &instance)
            .is_ok_and(|frame| frame.contains("PREVIEW_REAL_MARKER"))
    });
    assert!(preview_adapter::preview(&socket, "proof", "stale").is_err());
    assert!(preview_adapter::preview(&peer, "proof", "stale").is_err());
}

// Run production peer discovery in a child with the client's isolated XDG state.
#[test]
#[ignore = "invoked by strict input loopback fixture"]
fn strict_input_peer_process() {
    use remuda::strict_input::{InputResult, PeerInput, StrictInput};
    let fp = std::env::var("STRICT_TEST_FP").unwrap();
    let instance = std::env::var("STRICT_TEST_INSTANCE").unwrap();
    let expected = std::env::var("STRICT_TEST_EXPECT").unwrap();
    if expected == "revoked" {
        assert!(remuda::cluster::queries::resolve_call(&fp, None).is_err());
    } else {
        assert!(
            matches!(remuda::cluster::queries::resolve_call(&fp, None), Ok(remuda::cluster::queries::ResolvedCall::Remote { fingerprint, .. }) if fingerprint == fp)
        );
    }
    let mut input =
        StrictInput::new(PeerInput::new(fp).unwrap(), "proof".into(), instance).unwrap();
    let text = format!("{expected}-peer\r");
    let result = input.send(text.as_bytes());
    if expected == "applied" {
        assert_eq!(result, InputResult::Applied);
    } else {
        assert_eq!(result, InputResult::NotAcknowledged);
        assert_eq!(input.send(b"retry\r"), InputResult::Stopped);
    }
}

fn run_strict_peer_process(client: &Node, fp: &str, instance: &str, expected: &str) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "strict_input_peer_process"])
        .env("XDG_STATE_HOME", &client.state)
        .env("XDG_CONFIG_HOME", client.root.join("config"))
        .env("XDG_DATA_HOME", client.root.join("data"))
        .env("REMUDA_RUNTIME_DIR", &client.runtime)
        .env("STRICT_TEST_FP", fp)
        .env("STRICT_TEST_INSTANCE", instance)
        .env("STRICT_TEST_EXPECT", expected)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("strict peer process timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "strict peer process failed: {output:?}"
    );
}

// Pinned test transport uses the actual authenticated listener, with fixture
// keys rather than modifying process-global cluster configuration.
struct StrictTestPeer<'a> {
    address: SocketAddr,
    server_key: &'a [u8],
    client_key: &'a [u8],
}
impl remuda::strict_input::InputTransport for StrictTestPeer<'_> {
    fn send(&mut self, request: &Request) -> std::io::Result<Response> {
        ClusterClient::system()
            .request(self.address, self.server_key, self.client_key, request)
            .map_err(std::io::Error::other)
    }
}

fn verify_rejected_peers(
    client: &Node,
    server: &Node,
    registry: &Registry,
    registry_path: &Path,
    socket: &Path,
    instance: &str,
) {
    // A revoked entry must be rejected before an input attempt.
    let mut revoked = registry.clone();
    revoked
        .authorized_nodes
        .iter_mut()
        .find(|row| row.node_fp == server.fingerprint())
        .unwrap()
        .state = NodeState::Revoked;
    fs::write(registry_path, serde_json::to_vec_pretty(&revoked).unwrap()).unwrap();
    run_strict_peer_process(client, &server.fingerprint(), instance, "revoked");
    // Keep fingerprint/key consistent, but point this valid different pin at
    // the real server endpoint: authenticated Noise must reject the mismatch.
    let params = "Noise_KK_25519_ChaChaPoly_SHA256".parse().unwrap();
    let wrong_key = remuda::cluster::transport::noise::builder(params)
        .generate_keypair()
        .unwrap()
        .public;
    let wrong_fp = encoding::fingerprint(&wrong_key);
    let mut wrong_pin = registry.clone();
    let entry = wrong_pin
        .authorized_nodes
        .iter_mut()
        .find(|row| row.node_fp == server.fingerprint())
        .unwrap();
    entry.node_fp = wrong_fp.clone();
    entry.static_pubkey = encoding::encode_base64(&wrong_key);
    fs::write(
        registry_path,
        serde_json::to_vec_pretty(&wrong_pin).unwrap(),
    )
    .unwrap();
    run_strict_peer_process(client, &wrong_fp, instance, "wrong-pin");
    let screen = remuda::connection::local::request(
        socket,
        &Request::Capture {
            name: "proof".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(screen, Response::Screen(text) if !text.contains("revoked-peer") && !text.contains("wrong-pin-peer") && !text.contains("retry"))
    );
    fs::write(registry_path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
}

#[test]
fn strict_input_real_local_and_peer_reject_replaced_session() {
    use remuda::strict_input::{InputResult, LocalInput, StrictInput};
    let env = vec![("REMUDA_EXPERIMENTAL_SESSION_HOST".into(), "0".into())];
    let mut client = Node::start_with_env("strict-client", env.clone());
    client.bounded_inprocess_cleanup = true;
    let mut server = Node::start_with_env("strict-server", env);
    server.bounded_inprocess_cleanup = true;
    admit_pair(&client, &server);
    let listener = Listener::start(&server);
    let registry_path = client.state.join("remuda/cluster/authorized_nodes.json");
    let mut registry: Registry =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry
        .authorized_nodes
        .iter_mut()
        .find(|row| row.node_fp == server.fingerprint())
        .unwrap()
        .endpoint = Some(listener.address.to_string());
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();
    let socket = remuda::daemon::socket_path_in(&server.runtime, &server.name);
    let start = || {
        let response = remuda::connection::local::request(&socket, &Request::NewWithInstance {
            name: Some("proof".into()),
            command: vec!["/bin/sh".into(), "-c".into(),
                "stty -echo; printf 'READY\\n'; while IFS= read -r x; do printf 'RECV:%s\\n' \"$x\"; done".into()],
            size: remuda_core::Size::new(80, 24), cwd: None, env: None, remote_input_disabled: false,
        }).unwrap();
        let Response::SessionStarted { instance_id, .. } = response else {
            panic!("start failed: {response:?}")
        };
        wait_for(
            "ready",
            Duration::from_secs(10),
            || matches!(remuda::connection::local::request(&socket, &Request::Capture { name: "proof".into() }), Ok(Response::Screen(text)) if text.contains("READY")),
        );
        instance_id
    };
    let old = start();
    verify_rejected_peers(&client, &server, &registry, &registry_path, &socket, &old);
    let peer = || StrictTestPeer {
        address: listener.address,
        server_key: &server.public,
        client_key: &client.private,
    };
    let mut local =
        StrictInput::new(LocalInput(socket.clone()), "proof".into(), old.clone()).unwrap();
    let mut remote = StrictInput::new(peer(), "proof".into(), old.clone()).unwrap();
    assert_eq!(local.send(b"local-word\r"), InputResult::Applied);
    assert_eq!(remote.send(b"peer-word\r"), InputResult::Applied);
    run_strict_peer_process(&client, &server.fingerprint(), &old, "applied");
    wait_for(
        "both inputs",
        Duration::from_secs(10),
        || matches!(remuda::connection::local::request(&socket, &Request::Capture { name: "proof".into() }), Ok(Response::Screen(text)) if text.contains("RECV:local-word") && text.contains("RECV:peer-word") && text.contains("RECV:applied-peer")),
    );
    let screen = remuda::connection::local::request(
        &socket,
        &Request::Capture {
            name: "proof".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(screen, Response::Screen(text) if !text.contains("revoked-peer") && !text.contains("wrong-pin-peer") && !text.contains("retry"))
    );
    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::Close {
                name: "proof".into(),
                instance_id: Some(old.clone()),
                confirm: Some(true)
            }
        ),
        Ok(Response::Ok)
    ));
    let new = start();
    assert_ne!(old, new);
    run_strict_peer_process(&client, &server.fingerprint(), &old, "stale");
    assert_eq!(local.send(b"stale-local\r"), InputResult::NotAcknowledged);
    assert_eq!(remote.send(b"stale-peer\r"), InputResult::NotAcknowledged);
    assert_eq!(local.send(b"retry\r"), InputResult::Stopped);
    assert_eq!(remote.send(b"retry\r"), InputResult::Stopped);
    let screen = remuda::connection::local::request(
        &socket,
        &Request::Capture {
            name: "proof".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(screen, Response::Screen(text) if !text.contains("stale-") && !text.contains("retry") && !text.contains("stale-peer"))
    );
}

#[test]
fn ssh_workspace_lists_an_admitted_peer_and_captures_its_exact_session() {
    use std::io::{BufRead, BufReader};

    let gateway = Node::start("workspace-gateway");
    let peer = Node::start("workspace-peer");
    admit_pair(&gateway, &peer);
    let listener = Listener::start(&peer);
    register_endpoint(&gateway, &peer, listener.address);
    peer.start_session(
        r#"stty -echo; printf 'WORKSPACE-PEER-MARKER\n'; while IFS= read -r line; do printf 'received:%s\n' "$line"; done"#,
    );

    let mut workspace = gateway
        .command()
        .arg("_browser-workspace")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = workspace.stdin.take().unwrap();
    let mut output = BufReader::new(workspace.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(
        line.as_bytes(),
        remuda::connection::gateway::WORKSPACE_HELLO
    );
    let mut request = |value: serde_json::Value| -> Response {
        serde_json::to_writer(&mut input, &value).unwrap();
        writeln!(&mut input).unwrap();
        input.flush().unwrap();
        line.clear();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    assert_eq!(
        request(serde_json::json!({"WorkspacePeer": "ControlSupport"})),
        Response::Ok
    );
    let fingerprint = peer.fingerprint();
    let peers = request(serde_json::json!({"WorkspacePeer": "Directory"}));
    let Response::Value(directory) = peers else {
        panic!("expected an admitted-peer directory through SSH stdio, got {peers:?}");
    };
    let entries: serde_json::Value = serde_json::from_str(&directory).unwrap();
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["fingerprint"], fingerprint);
    let operation = |operation| serde_json::json!({"WorkspacePeer": {"Session": {"peer": fingerprint, "operation": operation}}});
    assert!(matches!(
        request(serde_json::json!({
            "WorkspacePeer": {"Session": {"peer": "not-admitted", "operation": "List"}}
        })),
        Response::Error(_)
    ));
    let Response::Sessions(rows) = request(operation(serde_json::json!("List"))) else {
        panic!("peer session list unavailable");
    };
    let instance = rows
        .iter()
        .find(|row| row.name == "proof")
        .unwrap()
        .instance_id
        .as_ref()
        .unwrap();
    let capture = |instance_id: &str| {
        operation(
            serde_json::json!({"Capture": {"name": "proof", "instance_id": instance_id, "scrollback": 0}}),
        )
    };
    assert_eq!(request(capture("stale-instance")), Response::WrongInstance);
    let mouse = |instance_id: &str| {
        operation(serde_json::json!({"MouseState": {"name": "proof", "instance_id": instance_id}}))
    };
    assert_eq!(request(mouse("stale-instance")), Response::WrongInstance);
    assert!(matches!(request(mouse(instance)), Response::MouseState(_)));
    wait_for("SSH peer screen", Duration::from_secs(3), || {
        matches!(
            request(capture(instance)),
            Response::StyledScreen { rows, instance_id: Some(id), .. }
                if id == *instance && rows
                    .iter()
                    .any(|row| row.iter().map(|run| run.text.as_str()).collect::<String>().contains("WORKSPACE-PEER-MARKER"))
        )
    });
    check_ssh_peer_controls(&peer, &fingerprint, instance, &mut request);
    check_ssh_peer_close(&peer, &fingerprint, &mut request);
    check_ssh_node_operations(&gateway, &peer, &fingerprint, instance, &mut request);
    assert!(matches!(
        request(serde_json::to_value(Request::List).unwrap()),
        Response::Sessions(_)
    ));
    drop(input);
    assert!(workspace.wait().unwrap().success());
}

fn check_ssh_peer_close(
    peer: &Node,
    fingerprint: &str,
    request: &mut impl FnMut(serde_json::Value) -> Response,
) {
    peer.start_named_session("close-proof", "sleep 60");
    let operation = |operation| serde_json::json!({"WorkspacePeer": {"Session": {"peer": fingerprint, "operation": operation}}});
    let Response::Sessions(rows) = request(operation(serde_json::json!("List"))) else {
        panic!("expected the peer catalog")
    };
    let instance = rows
        .into_iter()
        .find(|row| row.name == "close-proof")
        .unwrap()
        .instance_id
        .unwrap();
    let close = |instance_id: &str, confirm| {
        operation(
            serde_json::json!({"Close": {"name": "close-proof", "instance_id": instance_id, "confirm": confirm}}),
        )
    };
    assert!(matches!(
        request(close(&instance, false)),
        Response::Error(_)
    ));
    assert!(matches!(request(close("stale", true)), Response::Error(_)));
    assert_eq!(request(close(&instance, true)), Response::Ok);
}

fn check_ssh_node_operations(
    gateway: &Node,
    peer: &Node,
    fingerprint: &str,
    peer_instance: &str,
    request: &mut impl FnMut(serde_json::Value) -> Response,
) {
    let on_peer = |operation| {
        serde_json::json!({
            "WorkspacePeer": {"Session": {"peer": fingerprint, "operation": operation}}
        })
    };
    let gateway_status = request(serde_json::json!("NodeStatus"));
    let peer_status = request(on_peer(serde_json::json!("NodeStatus")));
    assert!(
        matches!(gateway_status, Response::NodeStatus(_))
            && matches!(peer_status, Response::NodeStatus(_)),
        "SSH status responses: gateway={gateway_status:?}, peer={peer_status:?}"
    );

    assert_eq!(
        request(serde_json::json!({"WorkspacePeer": "NodeOperationsSupport"})),
        Response::Ok
    );
    gateway.start_session("sleep 30");
    let proof = |reply| {
        let Response::Sessions(rows) = reply else {
            panic!("expected sessions: {reply:?}");
        };
        rows.into_iter()
            .find(|session| &session.name == "proof")
            .and_then(|session| session.instance_id)
    };
    let gateway_instance = proof(request(serde_json::json!("List"))).unwrap();
    assert_ne!(gateway_instance, peer_instance);
    let close = |instance: &str, confirm: bool| serde_json::json!({"ForceClose": {"name":"proof", "instance_id":instance, "confirm":confirm}});
    for (node, instance, remote) in [
        (gateway, gateway_instance.as_str(), false),
        (peer, peer_instance, true),
    ] {
        let target = |operation| {
            if remote {
                on_peer(operation)
            } else {
                operation
            }
        };
        assert!(node
            .command()
            .args(["cluster", "control", "off"])
            .status()
            .unwrap()
            .success());
        assert_eq!(
            request(target(close(instance, true))),
            Response::RemoteControlDisabled
        );
        assert!(node
            .command()
            .args(["cluster", "control", "on"])
            .status()
            .unwrap()
            .success());
        for malformed in [
            close(instance, false),
            close("", true),
            close("stale", true),
        ] {
            assert!(matches!(request(target(malformed)), Response::Error(_)));
        }
    }
    assert!(matches!(
        request(serde_json::json!({"WorkspacePeer": {"Session": {
            "peer":"not-admitted","operation":close(peer_instance, true)
        }}})),
        Response::Error(_)
    ));
    assert_eq!(
        proof(request(serde_json::json!("List"))),
        Some(gateway_instance.clone())
    );
    assert_eq!(
        proof(request(on_peer(serde_json::json!("List")))).as_deref(),
        Some(peer_instance)
    );

    let closed_peer = request(on_peer(close(peer_instance, true)));
    #[cfg(target_os = "macos")]
    {
        assert_eq!(closed_peer, Response::Ok);
        assert!(proof(request(on_peer(serde_json::json!("List")))).is_none());
        assert_eq!(
            proof(request(serde_json::json!("List"))),
            Some(gateway_instance.clone())
        );
        assert_eq!(request(close(&gateway_instance, true)), Response::Ok);
        assert!(proof(request(serde_json::json!("List"))).is_none());
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert!(matches!(closed_peer, Response::Error(reason) if reason.contains("macOS only")));
        assert!(
            matches!(request(close(&gateway_instance, true)), Response::Error(reason) if reason.contains("macOS only"))
        );
    }
}

fn check_ssh_peer_controls(
    peer: &Node,
    node: &str,
    instance: &str,
    request: &mut impl FnMut(serde_json::Value) -> Response,
) {
    let operation = |operation: serde_json::Value| serde_json::json!({"WorkspacePeer": {"Session": {"peer": node, "operation": operation}}});
    let capture = |instance_id: &str| {
        operation(serde_json::json!({"Capture": {
            "name": "proof", "instance_id": instance_id, "scrollback": 0
        }}))
    };
    let send = |node: &str, instance_id: &str, seq: u64, text: &str| {
        serde_json::json!({"WorkspacePeer": {"Session": {
            "peer": node, "operation": {"Input": {
                "name": "proof", "instance_id": instance_id,
                "client_id": "00000000000000000000000000000042",
                "seq": seq, "bytes": text.as_bytes(), "line": true
            }}
        }}})
    };
    assert_eq!(
        request(send(node, instance, 1, "authorized")),
        Response::Ack { duplicate: false }
    );
    assert_eq!(
        request(send(node, "stale-instance", 2, "stale-write")),
        Response::WrongInstance
    );
    assert!(matches!(
        request(send("not-admitted", instance, 2, "unlisted-write")),
        Response::Error(_)
    ));
    wait_for("SSH peer input", Duration::from_secs(3), || {
        let Response::StyledScreen { rows, .. } = request(capture(instance)) else {
            return false;
        };
        let text = rows
            .iter()
            .flat_map(|row| row.iter().map(|run| run.text.as_str()))
            .collect::<String>();
        text.contains("received:authorized")
            && !text.contains("stale-write")
            && !text.contains("unlisted-write")
    });
    let resize = operation(serde_json::json!({"Resize": {
        "name": "proof", "instance_id": instance,
        "size": remuda_core::agent::Size::for_viewport(94, 38)
    }}));
    for (setting, expected) in [
        ("off", Response::RemoteControlDisabled),
        ("on", Response::Ok),
    ] {
        let control = peer
            .command()
            .args(["cluster", "control", setting])
            .output()
            .unwrap();
        assert!(
            control.status.success(),
            "cluster control failed: {control:?}"
        );
        assert_eq!(request(resize.clone()), expected);
    }
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one delivery contract exercised over four transport combinations"
)]
fn document_open_without_browser_policy_uses_local_and_ssh_workspace_transports() {
    use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};
    use std::io::{BufRead, BufReader, Write};

    for (ssh, cross_node) in [(false, false), (true, false), (false, true), (true, true)] {
        let node = Node::start_with_binary_env_named(
            "workspace",
            PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
            Vec::new(),
            Some("default"),
        );
        let viewer = cross_node.then(|| Node::start("viewer"));
        let viewer_listener = viewer.as_ref().map(|viewer| {
            admit_pair(&node, viewer);
            let listener = Listener::start(&node);
            register_endpoint(viewer, &node, listener.address);
            listener
        });
        let node_fp = node.fingerprint();
        let connected = viewer.as_ref().unwrap_or(&node);
        let socket = remuda::daemon::socket_path_in(&connected.runtime, &connected.name);
        let source = node.root.join("note.md");
        let mut body = b"<!doctype html><p>Workspace receipt</p>".to_vec();
        if ssh && cross_node {
            body.extend_from_slice(b"<!--");
            body.resize(9_999_997, b'x');
            body.extend_from_slice(b"-->");
        }
        fs::write(&source, &body).unwrap();
        let uri = if cross_node {
            "remuda://default/notes/workspace.html"
        } else {
            "remuda:///notes/workspace.html"
        };
        put_fixture_doc(&node, &source, uri, false);
        let mut bridge = ssh.then(|| {
            let mut child = connected
                .command()
                .arg("_browser-workspace")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut hello = String::new();
            output.read_line(&mut hello).unwrap();
            assert_eq!(
                hello.as_bytes(),
                remuda::connection::gateway::WORKSPACE_HELLO
            );
            (child, input, output)
        });
        let mut send = |op| {
            let request = if viewer_listener.is_some() {
                Request::WorkspacePeerDocument {
                    peer: node_fp.clone(),
                    operation: op,
                }
            } else {
                Request::WorkspaceDocument(op)
            };
            let response = if let Some((_, input, output)) = bridge.as_mut() {
                serde_json::to_writer(&mut *input, &request).unwrap();
                writeln!(input).unwrap();
                input.flush().unwrap();
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                serde_json::from_str(&line).unwrap()
            } else {
                remuda::connection::local::request(&socket, &request).unwrap()
            };
            match response {
                Response::Value(reply) => serde_json::from_str::<Reply>(&reply).unwrap(),
                other => panic!("unexpected workspace reply: {other:?}"),
            }
        };
        let poll = || WorkspaceDocumentOp::Poll {
            instance: "fixture-window".into(),
            known: Vec::new(),
        };
        assert!(matches!(send(poll()), Reply::Event(None)));
        let receipt = node.root.join("receipt.json");
        node.start_named_session(
            "writer",
            &format!(
                "'{}' browser open-document --session workspace-open '{}' > '{}'",
                node.binary.display(),
                uri,
                receipt.display(),
            ),
        );
        let mut received = None;
        assert!(wait_for_marker(
            || {
                if let Reply::Event(event) = send(poll()) {
                    received = event;
                }
                received.is_some()
            },
            Duration::from_secs(8),
            Duration::from_millis(50)
        ));
        let request = received.unwrap();
        assert_eq!(request.origin.as_ref().unwrap().session, "writer");
        assert_eq!(request.uri, uri);
        let mut renewed = Instant::now();
        let bytes = remuda::cluster::operator::browser::read_workspace_open_document(uri, |op| {
            if renewed.elapsed() >= Duration::from_secs(1) {
                assert!(matches!(send(poll()), Reply::Event(Some(event)) if event == request));
                renewed = Instant::now();
            }
            Ok(send(op))
        })
        .unwrap();
        assert_eq!(bytes, body);
        if cross_node {
            let origin_socket = remuda::daemon::socket_path_in(&node.runtime, "default");
            let spoof = Request::WorkspaceDocument(WorkspaceDocumentOp::Finish {
                instance: "fixture-window".into(),
                request: request.clone(),
                outcome: Outcome::Displayed,
            });
            let response = remuda::connection::local::request(&origin_socket, &spoof).unwrap();
            let Response::Value(reply) = response else {
                panic!("{response:?}")
            };
            assert!(matches!(
                serde_json::from_str::<Reply>(&reply).unwrap(),
                Reply::Denied
            ));
        }
        assert!(matches!(
            send(WorkspaceDocumentOp::Finish {
                instance: "other-window".into(),
                request: request.clone(),
                outcome: Outcome::Displayed,
            }),
            Reply::Denied
        ));
        assert!(matches!(
            send(WorkspaceDocumentOp::Finish {
                instance: "fixture-window".into(),
                request,
                outcome: Outcome::Displayed,
            }),
            Reply::Accepted
        ));
        assert!(wait_for_marker(
            || {
                fs::read(&receipt)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|receipt| receipt["status"] == "displayed")
            },
            Duration::from_secs(8),
            Duration::from_millis(50)
        ));
        assert!(matches!(send(poll()), Reply::Event(None)));
        if let Some((mut child, input, _)) = bridge {
            drop(input);
            assert!(child.wait().unwrap().success());
        }
    }
}

#[test]
fn herd_tui_displays_a_local_document_and_returns_to_the_session_list() {
    let node = Node::start_with_binary_env_named(
        "herd-doc",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        Vec::new(),
        Some("default"),
    );
    let note = node.root.join("herd-document.md");
    fs::write(&note, "HERD_DOCUMENT_BODY\n").unwrap();
    let uri = "remuda:///notes/herd-document.md";
    put_fixture_doc(&node, &note, uri, false);

    let mut tui = RemoteTui::start_with_args(&node, [], 100, 24);
    assert!(
        wait_for_marker(
            || tui.screen_text().contains("q quit"),
            Duration::from_secs(4),
            Duration::from_millis(50),
        ),
        "herd screen did not start:\n{}",
        tui.screen_text()
    );
    let receipt = node.root.join("herd-document-receipt.json");
    node.start_named_session(
        "writer",
        &format!(
            "'{}' browser open-document --session herd-document '{}' > '{}'; sleep 20",
            node.binary.display(),
            uri,
            receipt.display(),
        ),
    );
    assert!(
        wait_for_marker(
            || tui.screen_text().contains("HERD_DOCUMENT_BODY"),
            Duration::from_secs(6),
            Duration::from_millis(50),
        ),
        "published body never reached the herd:\n{}",
        tui.screen_text()
    );
    assert!(
        wait_for_marker(
            || fs::read(&receipt)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|receipt| receipt["status"] == "displayed"),
            Duration::from_secs(8),
            Duration::from_millis(50),
        ),
        "publisher receipt: {:?}",
        fs::read_to_string(&receipt),
    );

    tui.writer.write_all(b"\x1b").unwrap();
    tui.writer.flush().unwrap();
    assert!(wait_for_marker(
        || {
            let text = tui.screen_text();
            !text.contains("HERD_DOCUMENT_BODY") && text.contains("writer")
        },
        Duration::from_secs(4),
        Duration::from_millis(50),
    ));
}

#[test]
fn cluster_tui_displays_a_peer_document_and_returns_a_receipt() {
    let source = Node::start_with_binary_env_named(
        "tui-doc-source",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        Vec::new(),
        Some("default"),
    );
    let viewer = Node::start("tui-doc-viewer");
    admit_pair(&source, &viewer);
    let listener = Listener::start(&source);
    register_endpoint(&viewer, &source, listener.address);
    let note = source.root.join("subscriber-note.md");
    fs::write(&note, "TUI_SUBSCRIBER_BODY\n").unwrap();
    let uri = "remuda:///notes/subscriber-note.md";
    put_fixture_doc(&source, &note, uri, false);

    let tui = RemoteTui::start(&viewer, None);
    assert!(wait_for_marker(
        || tui.screen_text().contains("remuda"),
        Duration::from_secs(4),
        Duration::from_millis(50),
    ));
    let receipt = source.root.join("tui-document-receipt.json");
    source.start_named_session(
        "writer",
        &format!(
            "'{}' browser open-document --session tui-peer-document '{}' > '{}'",
            source.binary.display(),
            uri,
            receipt.display(),
        ),
    );
    assert!(
        wait_for_marker(
            || tui.screen_text().contains("TUI_SUBSCRIBER_BODY"),
            Duration::from_secs(6),
            Duration::from_millis(50),
        ),
        "published body never reached the TUI:\n{}",
        tui.screen_text()
    );
    assert!(
        wait_for_marker(
            || fs::read(&receipt)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|receipt| receipt["status"] == "displayed"),
            // Workspace publication keeps its five-second late-subscriber window
            // open even after the first TUI has drawn and confirmed the document.
            Duration::from_secs(8),
            Duration::from_millis(50),
        ),
        "publisher receipt: {:?}",
        fs::read_to_string(&receipt)
    );
}

#[test]
fn workspace_document_reaches_both_windows_including_a_late_subscriber() {
    use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};

    let node = Node::start_with_binary_env_named(
        "workspace",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        Vec::new(),
        Some("default"),
    );
    let socket = remuda::daemon::socket_path_in(&node.runtime, "default");
    let send = |operation| {
        let response =
            remuda::connection::local::request(&socket, &Request::WorkspaceDocument(operation))
                .unwrap();
        let Response::Value(reply) = response else {
            panic!("{response:?}");
        };
        serde_json::from_str::<Reply>(&reply).unwrap()
    };
    let poll = |instance: &str| {
        send(WorkspaceDocumentOp::Poll {
            instance: instance.into(),
            known: Vec::new(),
        })
    };
    assert!(matches!(poll("window-one"), Reply::Event(None)));
    let receipt = node.root.join("fanout.json");
    node.start_named_session(
        "writer",
        &format!(
            "'{}' browser open-document --session with-two-windows remuda:///notes/workspace.md > '{}'",
            node.binary.display(), receipt.display(),
        ),
    );
    let mut received = None;
    assert!(wait_for_marker(
        || {
            if let Reply::Event(event) = poll("window-one") {
                received = event;
            }
            received.is_some()
        },
        Duration::from_secs(4),
        Duration::from_millis(50)
    ));
    let request = received.unwrap();
    let finish = |instance: &str| {
        send(WorkspaceDocumentOp::Finish {
            instance: instance.into(),
            request: request.clone(),
            outcome: Outcome::Displayed,
        })
    };
    assert!(matches!(finish("window-one"), Reply::Accepted));
    assert!(matches!(poll("window-one"), Reply::Event(None)));
    assert!(matches!(finish("window-two"), Reply::Denied));
    assert!(matches!(poll("window-two"), Reply::Event(Some(other)) if other == request));
    assert!(matches!(finish("window-two"), Reply::Accepted));
    assert!(wait_for_marker(
        || {
            fs::read(&receipt)
                .ok()
                .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
                .is_some_and(|receipt| receipt["status"] == "displayed")
        },
        Duration::from_secs(8),
        Duration::from_millis(50)
    ));
}

#[test]
fn workspace_delivers_an_independent_document_to_a_capable_window() {
    use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};

    let node = Node::start_with_binary_env_named(
        "workspace",
        PathBuf::from(env!("CARGO_BIN_EXE_remuda")),
        Vec::new(),
        Some("default"),
    );
    let socket = remuda::daemon::socket_path_in(&node.runtime, "default");
    let send = |operation| {
        let response =
            remuda::connection::local::request(&socket, &Request::WorkspaceDocument(operation))
                .unwrap();
        let Response::Value(reply) = response else {
            panic!("{response:?}");
        };
        serde_json::from_str::<Reply>(&reply).unwrap()
    };
    let poll = |instance: &str, known| {
        send(WorkspaceDocumentOp::Poll {
            instance: instance.into(),
            known,
        })
    };
    let publish = |id: &str| {
        node.start_named_session(
            &format!("writer-{id}"),
            &format!(
                "'{}' browser open-document --session {id} remuda:///notes/{id}.md",
                node.binary.display()
            ),
        );
    };
    let receive =
        |instance: &str, known: Vec<remuda_core::protocol::BrowserDocumentKey>, expected: &str| {
            let mut received = None;
            assert!(wait_for_marker(
                || {
                    if let Reply::Event(event) = poll(instance, known.clone()) {
                        received = event;
                    }
                    received
                        .as_ref()
                        .is_some_and(|request| request.id == expected)
                },
                Duration::from_secs(4),
                Duration::from_millis(50)
            ));
            received.unwrap()
        };
    let finish = |instance: &str, request| {
        send(WorkspaceDocumentOp::Finish {
            instance: instance.into(),
            request,
            outcome: Outcome::Displayed,
        })
    };

    assert!(matches!(poll("modern", Vec::new()), Reply::Event(None)));
    assert!(matches!(poll("legacy", Vec::new()), Reply::Event(None)));
    publish("a");
    let a = receive("modern", Vec::new(), "a");
    publish("b");
    let b = receive("modern", vec![a.key()], "b");
    assert!(matches!(finish("modern", b.clone()), Reply::Accepted));
    assert!(matches!(finish("modern", b.clone()), Reply::Accepted));
    assert!(matches!(finish("legacy", b.clone()), Reply::Denied));
    assert_eq!(receive("legacy", Vec::new(), "a"), a);
    assert!(matches!(finish("legacy", a.clone()), Reply::Accepted));
    assert_eq!(receive("legacy", Vec::new(), "b"), b);
    assert!(matches!(finish("legacy", b), Reply::Accepted));
    assert!(matches!(finish("modern", a), Reply::Accepted));
}

#[test]
fn lua_resolves_only_a_live_session_at_the_admitted_peer() {
    let operator = Node::start("team-operator");
    let peer = Node::start("team-peer");
    admit_pair(&operator, &peer);
    let local_listener = Listener::start(&operator);
    let listener = Listener::start(&peer);
    register_endpoint(&operator, &peer, listener.address);
    operator.start_session("sleep 60");
    peer.start_session("sleep 60");

    let instance = |node: &Node| {
        let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
        local_rows(&socket)
            .into_iter()
            .find(|row| row.name == "proof")
            .unwrap()
            .instance_id
            .unwrap()
    };
    let expected = remuda_core::registry::RemoteTeamLeader {
        node_fingerprint: peer.fingerprint(),
        leader: remuda_core::registry::TeamLeader {
            name: "proof".into(),
            instance_id: instance(&peer),
        },
    };
    assert_ne!(expected.leader.instance_id, instance(&operator));
    let alias = |target: &str, value: &str| {
        let result = operator
            .command()
            .args(["cluster", "alias", target, value])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    let fp = &expected.node_fingerprint;
    alias(fp, "team-lead");
    assert_eq!(
        lua_session_reference(&operator, "team-lead", "proof"),
        Ok(expected.clone())
    );
    alias(fp, "renamed");
    alias(&operator.fingerprint(), "team-lead");
    assert!(lua_session_reference(&operator, "team-lead", "proof").is_err());
    assert_eq!(
        lua_session_reference(&operator, fp, "proof"),
        Ok(expected.clone())
    );
    assert!(lua_session_reference(&operator, fp, "missing").is_err());
    assert!(lua_session_reference(&operator, "unknown-node", "proof").is_err());

    // This endpoint has a live session with the right name, and the wrong key.
    register_endpoint(&operator, &peer, local_listener.address);
    assert!(lua_session_reference(&operator, fp, "proof").is_err());
    register_endpoint(&operator, &peer, listener.address);
    drop(peer);
    assert!(lua_session_reference(&operator, fp, "proof").is_err());
}

fn lua_session_reference(
    node: &Node,
    target: &str,
    name: &str,
) -> Result<remuda_core::registry::RemoteTeamLeader, String> {
    let start = format!(
        "local ok, result = pcall(remuda.cluster._session_reference_start, {}, {}); \
         return remuda.json.encode(ok and {{id = result}} or {{reason = tostring(result)}})",
        serde_json::to_string(target).unwrap(),
        serde_json::to_string(name).unwrap()
    );
    let result: serde_json::Value = serde_json::from_str(&eval_node(node, &start)).unwrap();
    let id = result["id"]
        .as_u64()
        .ok_or_else(|| result["reason"].as_str().unwrap().to_owned())?;
    let poll = format!(
        "local reference, reason = remuda.cluster._session_reference_poll({id}); \
         return remuda.json.encode(remuda.json.object({{reference = reference, reason = reason}}))"
    );
    let mut answer = None;
    wait_for(
        "authenticated peer session reference",
        Duration::from_secs(12),
        || {
            let result: serde_json::Value = serde_json::from_str(&eval_node(node, &poll)).unwrap();
            answer = if let Some(reference) = result.get("reference") {
                Some(Ok(serde_json::from_value(reference.clone()).unwrap()))
            } else {
                result["reason"]
                    .as_str()
                    .map(|reason| Err(reason.to_owned()))
            };
            answer.is_some()
        },
    );
    answer.unwrap()
}

#[test]
fn threaded_peer_inbox_uses_the_authenticated_source_and_ack() {
    let sender = Node::start("thread-mail-sender");
    let receiver = Node::start("thread-mail-receiver");
    admit_pair(&sender, &receiver);
    let listener = Listener::start(&receiver);
    point_client_at(&sender, &receiver, &listener);

    let description = "text with \"quotes\" and a line\nreturn 1 -- 안녕하세요";
    let message_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let recipient_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
    let expected_source = serde_json::to_string(&sender.fingerprint()).unwrap();
    let expected_body = serde_json::to_string(description).unwrap();
    eval_node(
        &receiver,
        &format!(
            r#"
        remuda._test_peer_received = 0
        remuda._butler_peer_inbox = function(message, source)
            assert(remuda.caller().kind == 'peer_inbox')
            assert(source == {expected_source})
            assert(message.version == 2 and message.kind == 'send')
            assert(message.thread_id == message.id and message.to.instance_id == 'exact-instance')
            assert(message.text == {expected_body})
            remuda._test_peer_received = remuda._test_peer_received + 1
            return {{message_id = message.id, recipient_id = '{recipient_id}'}}
        end
    "#
        ),
    );
    assert_eq!(
        eval_node(
            &receiver,
            "return (pcall(remuda._butler_peer_inbox, {}, 'pretend-source'))"
        ),
        "false"
    );
    let envelope = serde_json::json!({
        "version":2,"kind":"send","id":message_id,"thread_id":message_id,
        "subject":"Typed two-node dry-fit","text":description,"created_at":"2026-12-02T00:00:00Z",
        "from":{"kind":"operator","id":"01ARZ3NDEKTSV4RRFFQ69G5FAX","session":"operator"},
        "to":{"kind":"session","session":"butler","instance_id":"exact-instance"},
    })
    .to_string();
    let target = serde_json::to_string(&receiver.fingerprint()).unwrap();
    assert_raw_peer_inbox_denied(
        &receiver,
        listener.address,
        b"remuda-butler-peer-inbox-v2\n",
        &envelope,
    );
    assert_eq!(
        eval_node(&receiver, "return remuda._test_peer_received"),
        "0"
    );

    let json = serde_json::to_string(&envelope).unwrap();
    assert_peer_inbox_preflight(&sender, &target, &json);
    let ack = wait_peer_inbox_ack(&sender, &target, &json);
    assert_eq!(
        ack,
        serde_json::json!({"message_id": message_id,"recipient_id":recipient_id})
    );
    assert_eq!(
        eval_node(&receiver, "return remuda._test_peer_received"),
        "1"
    );
    assert_eq!(
        eval_node(&receiver, "return remuda.caller().kind"),
        "outside"
    );
}

#[test]
fn v4_peer_thread_command_uses_the_authenticated_listener_and_ack() {
    let sender = Node::start("managed-thread-sender");
    let receiver = Node::start("managed-thread-receiver");
    admit_pair(&sender, &receiver);
    let listener = Listener::start(&receiver);
    point_client_at(&sender, &receiver, &listener);

    let message_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let expected_source = serde_json::to_string(&sender.fingerprint()).unwrap();
    eval_node(
        &receiver,
        &format!(
            r#"
        remuda._test_peer_received = 0
        remuda._butler_peer_inbox = function(message, source)
            assert(remuda.caller().kind == 'peer_inbox')
            assert(source == {expected_source})
            assert(message.version == 4 and message.kind == 'thread_command')
            remuda._test_peer_received = remuda._test_peer_received + 1
            return {{message_id = message.id, status = 'accepted'}}
        end
    "#
        ),
    );
    let fingerprint = receiver.fingerprint();
    let envelope = serde_json::json!({
        "version":4,"kind":"thread_command","id":message_id,"target_node":fingerprint
    })
    .to_string();
    assert_raw_peer_inbox_denied(
        &receiver,
        listener.address,
        b"remuda-butler-peer-inbox-v4\n",
        &envelope,
    );
    assert_eq!(
        eval_node(&receiver, "return remuda._test_peer_received"),
        "0"
    );
    let json = serde_json::to_string(&envelope).unwrap();
    let target = serde_json::to_string(&fingerprint).unwrap();
    assert_eq!(
        wait_peer_inbox_ack(&sender, &target, &json),
        serde_json::json!({"message_id": message_id,"status":"accepted"})
    );
    assert_eq!(
        eval_node(&receiver, "return remuda._test_peer_received"),
        "1"
    );
}

fn wait_peer_inbox_ack(sender: &Node, target: &str, json: &str) -> serde_json::Value {
    let job = eval_node(
        sender,
        &format!("return remuda.cluster._peer_inbox_start({target}, {json})"),
    );
    let job = job.parse::<u64>().unwrap();
    let mut finished = None;
    wait_for(
        "authenticated peer inbox acknowledgment",
        Duration::from_secs(12),
        || {
            let poll = eval_node(
                sender,
                &format!(
                    r#"
            local ack, err = remuda.cluster._peer_inbox_poll({job})
            assert(not err, err)
            return ack or 'pending'
        "#
                ),
            );
            if poll != "pending" {
                finished = Some(poll);
            }
            finished.is_some()
        },
    );
    serde_json::from_str(&finished.unwrap()).unwrap()
}

fn assert_peer_inbox_preflight(sender: &Node, target: &str, json: &str) {
    assert_eq!(
        eval_node(
            sender,
            &format!("return remuda.cluster._peer_inbox_validate({json})")
        ),
        "true"
    );
    assert_eq!(
        eval_node(
            sender,
            "return (pcall(remuda.cluster._peer_inbox_validate, string.rep('x', 65536)))"
        ),
        "false"
    );
    assert_eq!(
        eval_node(
            sender,
            &format!(
                r#"
        return (pcall(remuda.cluster._peer_inbox_start, {target}, string.rep('x', 65536)))
    "#
            )
        ),
        "false"
    );
}

fn assert_raw_peer_inbox_denied(
    receiver: &Node,
    address: SocketAddr,
    preamble: &[u8],
    envelope: &str,
) {
    use remuda_core::WallClock;

    let unadmitted = browser_test_key();
    let mut payload = preamble.to_vec();
    payload.extend_from_slice(envelope.as_bytes());
    let request = remuda::cluster::transport::frame::seal_request(
        &unadmitted.private,
        &receiver.public,
        SystemWallClock::new().unix_seconds() as i64,
        &payload,
    )
    .unwrap();
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        socket,
        "POST /cluster HTTP/1.1\r\nHost: peer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        request.message.len(),
    )
    .unwrap();
    socket.write_all(&request.message).unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = Vec::new();
    socket.read_to_end(&mut reply).unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 403 "), "{reply:?}");
}

#[test]
fn workspace_inbox_local_ipc_passes_typed_data_to_the_daemon_hook() {
    use remuda_core::workspace::inbox::InboxOp;
    let node = Node::start("mail");
    let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
    let send = |text: &str| {
        remuda::connection::local::request(
            &socket,
            &Request::LocalOperatorInbox(InboxOp::Send {
                node: None,
                session: "worker".into(),
                instance_id: "test-instance".into(),
                text: text.to_owned(),
                subject: None,
            }),
        )
        .unwrap()
    };
    assert!(matches!(send("안녕하세요"), Response::Error(error) if error.contains("unavailable")));

    let lua = r#"
        remuda._butler_operator_mail = function(request)
            assert(remuda.caller().kind == 'outside')
            assert(request.kind == 'send')
            assert(request.session == 'worker' and request.instance_id == 'test-instance')
            assert(request.subject == nil)
            return {body = request.text}
        end
    "#;
    assert!(node.command().args(["-e", lua]).status().unwrap().success());
    let message = "'한글'\0\nreturn os.execute('must remain data')";
    let Response::Value(result) = send(message) else {
        panic!("daemon did not answer the local operator");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result).unwrap()["body"],
        message
    );
    assert!(
        matches!(send(&"x".repeat(65_537)), Response::Error(error) if error.contains("fields"))
    );
}

#[test]
fn cluster_butler_mail_transport_binds_the_peer_and_keeps_mail_as_data() {
    let sender = Node::start("mail-sender");
    let receiver = Node::start("mail-receiver");
    admit_pair(&sender, &receiver);
    let listener = Listener::start(&receiver);
    register_endpoint(&sender, &receiver, listener.address);
    let hook = "remuda._butler_receive_cluster_mail = function(source, envelope) return source .. ':' .. envelope end";
    let installed = receiver.command().args(["-e", hook]).output().unwrap();
    assert!(installed.status.success(), "{installed:?}");

    let body = "\" ); error('not code') --\n한글";
    let reply = ClusterClient::system()
        .request(
            listener.address,
            &receiver.public,
            &sender.private,
            &Request::ClusterButlerMail {
                envelope: body.into(),
            },
        )
        .unwrap();
    assert!(
        matches!(reply, Response::Value(value) if value == format!("{}:{body}", sender.fingerprint()))
    );
    let lua = format!(
        "local job, peer = remuda.cluster._butler_mail_start({peer:?}, 'address lookup'); \
         assert(type(job) == 'number' and peer == {peer:?})",
        peer = receiver.fingerprint(),
    );
    let started = sender.command().args(["-e", &lua]).output().unwrap();
    assert!(started.status.success(), "{started:?}");
    let owner = sender
        .command()
        .args(["-e", "local id = remuda.cluster._ensure_owner_mailbox(); assert(#id == 26 and id == remuda.cluster.owner_mailbox_id() and id == remuda.cluster._ensure_owner_mailbox())"])
        .output()
        .unwrap();
    assert!(owner.status.success(), "{owner:?}");
    assert!(
        remuda::connection::gateway::authorize(&Request::LocalButlerMail {
            source: sender.fingerprint(),
            envelope: body.into(),
        })
        .is_err()
    );
}

fn assert_cluster_butler_help(node: &Node) {
    for args in [&["butler", "--help"][..], &["butler", "send", "--help"][..]] {
        let help = node.command().args(args).output().unwrap();
        assert!(help.status.success(), "{help:?}");
        assert!(
            String::from_utf8_lossy(&help.stdout).contains("MEMBER@NODE"),
            "{help:?}"
        );
    }
}

#[test]
#[ignore = "requires a real Butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // The same live session owns the conversation and terminal smoke.
fn native_tui_inbox_sends_reads_replies_and_returns_to_the_same_terminal() {
    use remuda_core::workspace::inbox::InboxOp;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let node = Node::start_with_env(
        "tui-inbox-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        )],
    );
    install_butler_mod(&node, &repo);
    let command = format!(r#"'{}' -s '{}' butler"#, node.binary.display(), node.name);
    let events = node.root.join("terminal-events");
    let script = format!(
        r#"
        printf 'terminal-ready-for-conversation\n'
        while IFS= read -r line; do
            case "$line" in
                'probe '*)
                    mid="${{line#probe }}"
                    {command} inbox "$mid" >/dev/null && {command} reply "$mid" '같은 주제에 답장했습니다'
                    ;;
                *)
                    printf '%s\n' "$line" >> '{}'
                    printf 'terminal-event: %s\n' "$line"
                    ;;
            esac
        done
    "#,
        events.display()
    );
    let boot = format!(
        "remuda._butler_argv={{'sh','-c',{}}}; remuda._butler_skip_relay=true; remuda.exec('butler')",
        serde_json::to_string(&script).unwrap(),
    );
    eval_node(&node, &boot);
    let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
    let instance = local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let list = || -> serde_json::Value {
        let result = remuda::connection::local::request(
            &socket,
            &Request::LocalOperatorInbox(InboxOp::List {
                session: "butler".into(),
                instance_id: instance.clone(),
                node: None,
                after_seq: None,
            }),
        )
        .unwrap();
        let Response::Value(json) = result else {
            panic!("inbox list: {result:?}")
        };
        serde_json::from_str(&json).unwrap()
    };

    let mut tui = RemoteTui::start_with_args(&node, [], 100, 24);
    let timeout = Duration::from_secs(10);
    tui.wait_for("F7 conversation", timeout);
    let f7 = b"\x1b[18~";
    tui.writer.write_all(f7).unwrap();
    tui.wait_for("No messages", timeout);
    tui.writer.write_all(b"m").unwrap();
    tui.wait_for("Message ›", timeout);
    tui.writer
        .write_all("TUI에서 보낸 격리 요청\r".as_bytes())
        .unwrap();
    tui.wait_for("Message sent", timeout);
    let messages = list();
    let id = messages["messages"][0]["message_id"].as_str().unwrap();

    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("probe {id}"),
            }
        ),
        Ok(Response::Ok)
    ));
    tui.wait_for("Re: Message from operator", timeout);
    let actual_reply = list()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .position(|message| message["text"] == "같은 주제에 답장했습니다")
        .unwrap();
    tui.writer
        .write_all(&b"\x1b[B".repeat(actual_reply))
        .unwrap();
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("같은 주제에 답장했습니다", timeout);
    tui.writer.write_all(b"r").unwrap();
    tui.wait_for("Reply ›", timeout);
    tui.writer.write_all("TUI 후속 답장\r".as_bytes()).unwrap();
    tui.wait_for("Message sent", timeout);
    let messages = list();
    let rows = messages["messages"].as_array().unwrap();
    let answer = rows
        .iter()
        .find(|row| row["text"] == "같은 주제에 답장했습니다")
        .unwrap();
    assert_eq!(answer["thread_id"], id);
    assert_eq!(answer["is_read"], true);
    let followup = rows
        .iter()
        .find(|row| row["text"] == "TUI 후속 답장")
        .unwrap();
    assert_eq!(followup["thread_id"], id);
    assert_eq!(followup["in_reply_to"], answer["message_id"]);

    tui.writer.write_all(f7).unwrap();
    tui.wait_for("terminal-ready-for-conversation", timeout);
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("every key goes to the session", timeout);
    tui.writer.write_all(b"terminal-probe-only\r").unwrap();
    tui.wait_for("terminal-event: terminal-probe-only", timeout);
    tui.writer.write_all(b"\x1cq").unwrap();
    let contents = fs::read_to_string(events).unwrap();
    assert!(contents.lines().any(|line| line == "terminal-probe-only"));
    assert!(
        !contents.contains("TUI에서 보낸 격리 요청") && !contents.contains("TUI 후속 답장"),
        "{contents}"
    );
}

#[test]
#[ignore = "requires a remuda-butler checkout with operator mail in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // One actual CLI / IPC scenario shares one isolated daemon.
fn local_operator_and_registered_session_share_a_durable_mail_thread() {
    use remuda_core::workspace::inbox::InboxOp;
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let mut node = Node::start_with_env(
        "human-mail",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        )],
    );
    install_butler_mod(&node, &repo);
    let command = format!(r#"'{}' -s '{}' butler"#, node.binary.display(), node.name);
    let root = node.root.display();
    let script = format!(
        r#"while IFS= read -r action; do
            case "$action" in
                'probe '*)
                    mid="${{action#probe }}"
                    {command} inbox "$mid" > '{root}/original' 2>&1
                    {command} reply "$mid" '등록 세션의 실제 회신' > '{root}/reply' 2>&1
                    printf '%s' "$?" > '{root}/reply.status'
                    ;;
                'deny '*)
                    {command} inbox "${{action#deny }}" > '{root}/denial' 2>&1
                    printf '%s' "$?" > '{root}/denial.status'
                    ;;
                quit) exit 0 ;;
            esac
        done"#
    );
    let boot = format!(
        "remuda._butler_argv={{'sh','-c',{}}}; remuda._butler_skip_relay=true; remuda.exec('butler')",
        serde_json::to_string(&script).unwrap()
    );
    let started = node.command().args(["-e", &boot]).output().unwrap();
    assert!(started.status.success(), "{started:?}");
    let request_text = "사용자가 보낸 격리 요청";
    let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
    let instance = local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let request = |operation| {
        remuda::connection::local::request(&socket, &Request::LocalOperatorInbox(operation))
            .unwrap()
    };
    let json = |response| {
        let Response::Value(value) = response else {
            panic!("unexpected inbox reply: {response:?}");
        };
        serde_json::from_str::<serde_json::Value>(&value).unwrap()
    };
    let sent = json(request(InboxOp::Send {
        node: None,
        session: "butler".into(),
        instance_id: instance.clone(),
        text: request_text.into(),
        subject: Some("작업 요청".into()),
    }));
    let id = sent["message_id"].as_str().unwrap();
    let send_line = |text| {
        assert!(matches!(
            remuda::connection::local::request(
                &socket,
                &Request::SendLine {
                    name: "butler".into(),
                    text,
                }
            ),
            Ok(Response::Ok)
        ));
    };
    let wait_file = |path: &str| {
        assert!(wait_for_marker(
            || fs::metadata(node.root.join(path)).is_ok_and(|m| m.len() > 0),
            Duration::from_secs(8),
            Duration::from_millis(100)
        ));
        fs::read_to_string(node.root.join(path)).unwrap()
    };
    send_line(format!("probe {id}"));
    let status = wait_file("reply.status");
    let reply = fs::read_to_string(node.root.join("reply")).unwrap();
    assert_eq!(status, "0", "{reply}");
    let reply_id = reply.split_whitespace().nth(1).unwrap();
    let body = fs::read_to_string(node.root.join("original")).unwrap();
    assert!(body.contains(request_text) && body.contains(id), "{body}");

    send_line(format!("deny {reply_id}"));
    assert_ne!(wait_file("denial.status"), "0");
    assert!(fs::read_to_string(node.root.join("denial"))
        .unwrap()
        .contains("not delivered to you"));

    let conversation = |instance_id| {
        request(InboxOp::List {
            node: None,
            session: "butler".into(),
            instance_id,
            after_seq: None,
        })
    };
    assert!(matches!(
        conversation("stale-instance".into()),
        Response::Error(error) if error.contains("not the current registered Butler instance")
    ));
    let value = json(conversation(instance.clone()));
    let messages = value["messages"].as_array().unwrap();
    let request_item = messages
        .iter()
        .find(|message| message["message_id"] == id)
        .unwrap();
    let reply_item = messages
        .iter()
        .find(|message| message["message_id"] == reply_id)
        .unwrap();
    assert_eq!(request_item["thread_id"], id);
    assert_eq!(request_item["is_read"], true);
    assert_eq!(reply_item["thread_id"], id);
    assert_eq!(reply_item["in_reply_to"], id);
    assert_eq!(reply_item["is_read"], false);
    let read = json(request(InboxOp::Open {
        message_id: reply_id.into(),
    }));
    assert_eq!(read["is_read"], true);
    let follow_up = |instance_id| {
        request(InboxOp::Reply {
            node: None,
            session: "butler".into(),
            instance_id,
            message_id: reply_id.into(),
            text: "사용자 후속 요청".into(),
        })
    };
    assert!(matches!(
        follow_up("stale-instance".into()),
        Response::Error(error) if error.contains("not the current registered Butler instance")
    ));
    let follow_up_id = json(follow_up(instance))["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let follow_up_message = json(request(InboxOp::Open {
        message_id: follow_up_id,
    }));
    assert_eq!(follow_up_message["thread_id"], id);
    assert_eq!(follow_up_message["in_reply_to"], reply_id);

    let inbox = |node: &Node, id: &str| {
        let fetched = node
            .command()
            .args(["butler", "inbox", id])
            .output()
            .unwrap();
        assert!(fetched.status.success(), "{fetched:?}");
        String::from_utf8(fetched.stdout).unwrap()
    };
    let check_reply = |node: &Node| {
        let fetched = inbox(node, reply_id);
        assert!(fetched.contains("등록 세션의 실제 회신"), "{fetched}");
        assert!(
            fetched.contains(&format!("in reply to {id} (thread {id})")),
            "{fetched}"
        );
        assert!(inbox(node, id).contains(request_text));
    };
    check_reply(&node);

    send_line("quit".into());
    assert!(wait_for_marker(
        || local_rows(&socket)
            .iter()
            .all(|row| row.name != "butler" || !row.alive),
        Duration::from_secs(5),
        Duration::from_millis(100)
    ));
    node.restart_daemon();
    check_reply(&node);
}

#[test]
#[ignore = "requires a remuda-butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn cluster_butler_cli_delivers_mail_and_returns_read_receipt() {
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let sender = Node::start("mail-sender");
    let receiver = Node::start("mail-receiver");
    admit_pair(&sender, &receiver);
    let incoming = Listener::start(&receiver);
    let returning = Listener::start(&sender);
    register_endpoint(&sender, &receiver, incoming.address);
    register_endpoint(&receiver, &sender, returning.address);
    for node in [&sender, &receiver] {
        let module = node.root.join("data/remuda/mods/butler");
        fs::create_dir_all(&module).unwrap();
        fs::copy(repo.join("extension.toml"), module.join("extension.toml")).unwrap();
        assert!(Command::new("cp")
            .arg("-R")
            .arg(repo.join("packages"))
            .arg(&module)
            .status()
            .unwrap()
            .success());
        let command = format!(r#"'{}' -s '{}' butler"#, node.binary.display(), node.name);
        let receiver_label =
            remuda::cluster::membership::addressing::node_label(&receiver.fingerprint());
        let script = format!(
            "while read -r action; do case \"$action\" in send) {command} send 'butler@{receiver_label}' '안녕하세요 from fixture' > '{}'/result 2>&1;; inbox) {command} inbox >> '{}'/inbox 2>&1;; esac; done",
            node.root.display(),
            node.root.display()
        );
        let boot = format!(
            "remuda._butler_argv={{'sh','-c',{}}}; remuda._butler_skip_relay=true; remuda.exec('butler')",
            serde_json::to_string(&script).unwrap()
        );
        let output = node.command().args(["-e", &boot]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_cluster_butler_help(&sender);
    let execute = |node: &Node, action: &str| {
        assert!(wait_for_marker(
            || {
                let socket = remuda::daemon::socket_path_in(&node.runtime, &node.name);
                matches!(
                    remuda::connection::local::request(
                        &socket,
                        &Request::SendLine {
                            name: "butler".into(),
                            text: action.into(),
                        }
                    ),
                    Ok(Response::Ok)
                )
            },
            Duration::from_secs(10),
            Duration::from_millis(100),
        ));
    };
    let read =
        |node: &Node, file: &str| fs::read_to_string(node.root.join(file)).unwrap_or_default();
    execute(&sender, "send");
    assert!(
        wait_for_marker(
            || read(&sender, "result").contains("queued "),
            Duration::from_secs(20),
            Duration::from_millis(100)
        ),
        "{}",
        read(&sender, "result")
    );
    let result = read(&sender, "result");
    let message_id = result.split_whitespace().nth(1).unwrap();
    execute(&sender, "inbox");
    assert!(wait_for_marker(
        || read(&sender, "inbox").contains("inbox empty"),
        Duration::from_secs(5),
        Duration::from_millis(100),
    ));
    execute(&receiver, "inbox");
    assert!(
        wait_for_marker(
            || read(&receiver, "inbox").contains("안녕하세요 from fixture"),
            Duration::from_secs(8),
            Duration::from_millis(100)
        ),
        "{}",
        read(&receiver, "inbox")
    );
    assert!(
        wait_for_marker(
            || {
                execute(&sender, "inbox");
                read(&sender, "inbox").contains("Read receipt:")
            },
            Duration::from_secs(12),
            Duration::from_secs(1)
        ),
        "{}",
        read(&sender, "inbox")
    );
    assert_eq!(read(&sender, "inbox").matches("Read receipt:").count(), 1);
    assert!(read(&sender, "inbox").contains(message_id));
}

const PEER_REVIEW_LINK: &str = "remuda:///review/releases/report-3/report.md";
const PEER_REVIEW_BODY: &str = "Evidence from revision three.";
const PEER_REVIEW_REPLY: &str = "원격 세션 회신";
const PEER_REVIEW_DECISION: &str = "Accepted. Next: open the PR.";

fn publish_peer_review(node: &Node, uri: &str, body: &str) {
    let file = node.root.join("review.txt");
    fs::write(&file, body).unwrap();
    let result = node
        .command()
        .args(["vfs", "put"])
        .arg(file)
        .args([uri, "--replicas", "2", "--min-copies", "2"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn assert_peer_review_copy(node: &Node) {
    let result = node
        .command()
        .args(["vfs", "get", PEER_REVIEW_LINK, "--local"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, PEER_REVIEW_BODY.as_bytes());
}

#[test]
#[ignore = "requires the Butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // Exercise the user's entire two-node round trip.
fn peer_inbox_owner_and_managed_cli_round_trip() {
    use remuda_core::workspace::inbox::InboxOp;
    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let mut owner = Node::start_with_env(
        "peerowner",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        )],
    );
    let agent = Node::start("peermember");
    admit_pair(&owner, &agent);
    let owner_listener = Listener::start(&owner);
    let agent_listener = Listener::start(&agent);
    register_endpoint(&owner, &agent, agent_listener.address);
    register_endpoint(&agent, &owner, owner_listener.address);

    let boot = |node: &Node, script: &str| {
        install_butler_mod(node, &repo);
        let boot = format!(
            "remuda._butler_argv={{'sh','-c',{}}}; remuda._butler_skip_relay=true; remuda.exec('butler')",
            serde_json::to_string(script).unwrap()
        );
        let started = node.command().args(["-e", &boot]).output().unwrap();
        assert!(started.status.success(), "{started:?}");
    };
    publish_peer_review(&agent, PEER_REVIEW_LINK, PEER_REVIEW_BODY);
    assert_peer_review_copy(&owner);
    boot(&owner, "sleep 100");
    let agent_cli = format!(r#"'{}' -s '{}' butler"#, agent.binary.display(), agent.name);
    let script = format!(
        r#"printf 'PEER_INBOX_TERMINAL_READY\n'
        while read -r action; do
            case "$action" in
                'probe '*)
                    mid="${{action#probe }}"
                    {agent_cli} inbox "$mid" > '{}/opened' 2>&1
                    {agent_cli} reply "$mid" '{PEER_REVIEW_REPLY}' > '{}/replied' 2>&1
                    printf '%s' "$?" > '{}/reply.code'
                    ;;
                tui-terminal-probe) printf 'PEER_INBOX_TERMINAL_ACK\n' ;;
            esac
        done"#,
        agent.root.display(),
        agent.root.display(),
        agent.root.display(),
    );
    boot(&agent, &script);
    let socket = remuda::daemon::socket_path_in(&agent.runtime, &agent.name);
    let instance = local_rows(&socket)
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let node = agent.fingerprint();
    let run = |owner: &Node, request: &serde_json::Value| -> serde_json::Value {
        let script = format!(
            "return remuda.json.encode(remuda._butler_operator_mail(remuda.json.decode([==[{request}]==])))"
        );
        let result = owner.command().args(["-e", &script]).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        serde_json::from_slice(&result.stdout).unwrap()
    };
    let sent = serde_json::json!({"kind":"send", "node":node, "session":"butler", "instance_id":instance,
        "request_id":"f5-native-proof", "text":"피어로 보낸 사용자 요청", "subject":"같은 대화"});
    let oversize = format!(
        r#"local q=remuda.json.decode([==[{sent}]==]); q.request_id='oversize-escape'; q.text=string.rep('"',40000); return remuda._butler_operator_mail(q)"#
    );
    let rejected = owner.command().args(["-e", &oversize]).output().unwrap();
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("cluster wire limit"));
    let first = run(&owner, &sent);
    let original = first["message_id"].as_str().unwrap();
    assert_eq!(first["delivery"], "queued");
    assert!(wait_for_marker(
        || {
            let current = run(&owner, &sent);
            assert_eq!(current["message_id"], original);
            current["delivery"] == "accepted"
        },
        Duration::from_secs(15),
        Duration::from_millis(100)
    ));
    assert!(matches!(
        remuda::connection::local::request(
            &socket,
            &Request::SendLine {
                name: "butler".into(),
                text: format!("probe {original}")
            },
        ),
        Ok(Response::Ok)
    ));
    assert!(wait_for_marker(
        || fs::metadata(agent.root.join("reply.code")).is_ok_and(|m| m.len() > 0),
        Duration::from_secs(10),
        Duration::from_millis(100)
    ));
    let reply = fs::read_to_string(agent.root.join("replied")).unwrap();
    assert_eq!(
        fs::read_to_string(agent.root.join("reply.code")).unwrap(),
        "0",
        "{reply}"
    );
    let reply_id = reply.split_whitespace().nth(1).unwrap();
    assert!(fs::read_to_string(agent.root.join("opened"))
        .unwrap()
        .contains("피어로 보낸 사용자 요청"));
    let list =
        serde_json::json!({"kind":"list", "node":node, "session":"butler", "instance_id":instance});
    assert!(wait_for_marker(
        || run(&owner, &list)["messages"]
            .as_array()
            .is_some_and(|messages| messages.len() == 2),
        Duration::from_secs(15),
        Duration::from_millis(100)
    ));
    let decide = serde_json::json!({
        "kind": "reply", "node": node, "session": "butler", "instance_id": instance,
        "message_id": reply_id, "request_id": "f5-review-decision",
        "text": format!("{PEER_REVIEW_DECISION}\n\n{PEER_REVIEW_LINK}"),
    });
    let decision = run(&owner, &decide);
    let decision_id = decision["message_id"].as_str().unwrap();
    wait_for("peer accepts the decision", Duration::from_secs(15), || {
        let status = run(&owner, &decide);
        assert_eq!(status["message_id"], decision_id);
        status["delivery"] == "accepted"
    });
    let assert_thread = |owner: &Node| {
        let socket = remuda::daemon::socket_path_in(&owner.runtime, &owner.name);
        let response = remuda::connection::local::request(
            &socket,
            &Request::LocalOperatorInbox(InboxOp::List {
                node: Some(node.clone()),
                session: "butler".into(),
                instance_id: instance.clone(),
                after_seq: None,
            }),
        )
        .unwrap();
        let Response::Value(page) = response else {
            panic!("unexpected remote conversation response: {response:?}");
        };
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        let messages = page["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "{page}");
        assert_eq!(messages[0]["message_id"], original);
        assert_eq!(messages[1]["message_id"], reply_id);
        assert_eq!(messages[1]["thread_id"], original);
        assert_eq!(messages[1]["in_reply_to"], original);
        assert_eq!(messages[1]["text"], PEER_REVIEW_REPLY);
        assert_eq!(messages[2]["message_id"], decision_id);
        assert_eq!(messages[2]["in_reply_to"], reply_id);
        assert_eq!(messages[2]["thread_id"], original);
        assert_eq!(messages[2]["text"], decide["text"]);
    };
    assert_thread(&owner);
    publish_peer_review(
        &agent,
        "remuda:///review/releases/report-4/report.md",
        "The newer report must stay separate from the reviewed copy.",
    );
    owner.stop_daemon();
    assert!(TcpStream::connect(owner_listener.address).is_err());
    owner.restart_daemon();
    owner_listener.restart(&owner);
    assert_peer_review_copy(&owner);
    let loaded = owner.command().args(["-e", "remuda._butler_argv={'sh','-c','sleep 100'}; remuda._butler_skip_relay=true; remuda.exec('butler')"]).output().unwrap();
    assert!(loaded.status.success(), "{loaded:?}");
    assert_thread(&owner);
    assert_eq!(run(&owner, &sent)["message_id"], original);
    assert_native_cluster_conversation(&owner, &agent, &instance, &run, &list);
}

fn assert_native_cluster_conversation(
    owner: &Node,
    agent: &Node,
    instance: &str,
    request: &impl Fn(&Node, &serde_json::Value) -> serde_json::Value,
    query: &serde_json::Value,
) {
    let control = agent
        .command()
        .args(["cluster", "control", "on"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "remote fixture control: {control:?}"
    );
    let node = remuda::cluster::membership::addressing::node_label(&agent.fingerprint());
    let target = format!("{node}/butler");
    let mut tui = RemoteTui::start(owner, Some(&target));
    let timeout = Duration::from_secs(12);
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"\x1c").unwrap();
    tui.wait_for("F7 conversation", timeout);
    tui.writer.write_all(b"\x1b[18~").unwrap();
    tui.wait_for(&format!("Conversation · butler · {node}"), timeout);
    tui.wait_for("Re: 같은 대화", timeout);
    tui.writer.write_all(b"\x1b[B\x1b[B\r").unwrap();
    tui.wait_for(PEER_REVIEW_DECISION, timeout);
    tui.writer.write_all(b"d").unwrap();
    tui.wait_for(PEER_REVIEW_BODY, timeout);
    tui.writer.write_all(b"\x1b").unwrap();
    wait_for("return to the cited message", timeout, || {
        let screen = tui.screen_text();
        screen.contains(PEER_REVIEW_DECISION) && !screen.contains(PEER_REVIEW_BODY)
    });
    tui.writer.write_all(b"\x1b").unwrap();
    tui.wait_for("m compose", timeout);
    tui.writer.write_all(b"m").unwrap();
    tui.wait_for("Message ›", timeout);
    let body = "클러스터 TUI에서 보낸 별도 요청";
    tui.writer
        .write_all(format!("{body}\r").as_bytes())
        .unwrap();
    tui.wait_for("Message queued", timeout);
    let page = request(owner, query);
    let submitted = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["text"] == body)
        .unwrap();
    let id = submitted["message_id"].as_str().unwrap();
    wait_for(
        "native cluster mailbox reaches the pinned peer",
        timeout,
        || {
            let lookup = format!(
                "local a=remuda._butler_bus.agents.butler; local row=remuda._butler_mail.operator_message(a.id,'{id}'); return row and row.body or ''"
            );
            eval_node(agent, &lookup) == body
        },
    );
    assert_eq!(
        eval_node(agent, "return remuda._butler_bus.agents.butler.instance_id"),
        instance
    );
    tui.writer.write_all(b"\x1b[18~").unwrap();
    tui.wait_for("PEER_INBOX_TERMINAL_READY", timeout);
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Remuda >", timeout);
    tui.writer.write_all(b"tui-terminal-probe\r").unwrap();
    tui.wait_for("PEER_INBOX_TERMINAL_ACK", timeout);
}

#[test]
#[ignore = "requires the Butler checkout in REMUDA_BUTLER_MAIL_TEST_REPO"]
#[allow(clippy::too_many_lines)] // Follow one paired review through the full outage and recovery.
fn paired_review_keeps_inbox_and_evidence_independent() {
    use remuda::drive::store::{sha256_hex, VfsStore, MAX_BLOB_BYTES};
    use remuda_client_core::drive_chunk::{DriveReadError, EvidenceDigest};
    use remuda_core::workspace::inbox::InboxOp;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let gateway = Node::start("review-gateway");
    gateway.start_named_session("terminal-proof", "sleep 120");
    let mut writer = Node::start("review-writer");
    admit_pair(&gateway, &writer);
    let gateway_listener = Listener::start(&gateway);
    let writer_listener = Listener::start(&writer);
    register_endpoint(&gateway, &writer, writer_listener.address);
    register_endpoint(&writer, &gateway, gateway_listener.address);
    install_butler_mod(&gateway, &repo);
    eval_node(&gateway, "remuda._butler_argv={'sh','-c','sleep 120'}; remuda._butler_skip_relay=true; remuda.exec('butler')");

    publish_peer_review(&writer, PEER_REVIEW_LINK, PEER_REVIEW_BODY);
    let (client, client_key) = redeem_browser_invite(&gateway, gateway_listener.address, "--owner");
    let (legacy, _) = redeem_browser_invite(&gateway, gateway_listener.address, "--client");
    let instance = client
        .list()
        .unwrap()
        .into_iter()
        .find(|row| row.issuer)
        .unwrap()
        .sessions
        .unwrap()
        .into_iter()
        .find(|row| row.name == "butler")
        .unwrap()
        .instance_id
        .unwrap();
    let hash = sha256_hex(PEER_REVIEW_BODY.as_bytes());
    let expected = EvidenceDigest::parse(&hash).unwrap();
    let decision =
        format!("Remuda-Decision: {PEER_REVIEW_LINK}?sha256={hash}#review\n\nAccepted v3.");
    let home = client.inbox_home();
    let sent = client
        .inbox_request(
            home,
            &InboxOp::Send {
                node: None,
                session: "butler".into(),
                instance_id: instance,
                subject: Some("Fixture decision".into()),
                text: decision.clone(),
            },
            Some("review-peer-outage"),
        )
        .unwrap();
    let Response::Value(sent) = sent else {
        panic!("unexpected send: {sent:?}");
    };
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    let open = InboxOp::Open {
        message_id: sent["message_id"].as_str().unwrap().into(),
    };
    let inbox = || {
        matches!(client.inbox_request(home, &open, None),
        Ok(Response::Value(value)) if serde_json::from_str::<serde_json::Value>(&value)
            .unwrap()["text"] == decision)
    };
    wait_for(
        "the decision can be read on the gateway",
        Duration::from_secs(15),
        inbox,
    );
    assert!(matches!(legacy.inbox_request(home, &open, None),
        Ok(Response::Error(reason)) if reason.contains("access denied")));

    assert_eq!(
        legacy
            .read_drive_evidence(PEER_REVIEW_LINK, MAX_BLOB_BYTES, Some(&expected))
            .unwrap(),
        PEER_REVIEW_BODY.as_bytes()
    );
    let evidence = || client.read_drive_evidence(PEER_REVIEW_LINK, MAX_BLOB_BYTES, Some(&expected));
    let store = VfsStore::open_at(&gateway.state.join("remuda/cluster/vfs")).unwrap();
    let copy = store.blob_path(&hash).unwrap();
    writer.stop_daemon();
    assert!(TcpStream::connect(writer_listener.address).is_err());
    assert_eq!(evidence().unwrap(), PEER_REVIEW_BODY.as_bytes()); // warm read
    fs::remove_file(&copy).unwrap(); // remove only the isolated cache
    assert_paired_drive_error(evidence(), DriveReadError::Unavailable);
    assert!(inbox());
    assert!(client
        .list()
        .unwrap()
        .iter()
        .any(|row| row.issuer && row.sessions.is_some()));

    writer.restart_daemon();
    writer_listener.restart(&writer);
    assert_eq!(evidence().unwrap(), PEER_REVIEW_BODY.as_bytes()); // cold retry
    assert!(copy.is_file());

    let terminal_live = || {
        client
            .list()
            .unwrap()
            .into_iter()
            .filter_map(|row| row.sessions)
            .flatten()
            .any(|session| session.name == "terminal-proof")
    };
    assert!(terminal_live());
    eval_node(&gateway, "remuda.session.close('terminal-proof')");
    wait_for(
        "only the fixture terminal stops",
        Duration::from_secs(10),
        || !terminal_live(),
    );
    assert_eq!(evidence().unwrap(), PEER_REVIEW_BODY.as_bytes());
    assert!(inbox());

    // The underlying bytes still exist at the gateway during both operations.
    // An old digest never supplies a new address or bypasses its permissions.
    let newer = "Unreviewed replacement at the same address";
    publish_peer_review(&writer, PEER_REVIEW_LINK, newer);
    assert_paired_drive_error(evidence(), DriveReadError::EvidenceMismatch);
    assert_eq!(store.read_blob(&hash).unwrap(), PEER_REVIEW_BODY.as_bytes());
    let removed = writer
        .command()
        .args(["vfs", "rm", PEER_REVIEW_LINK])
        .output()
        .unwrap();
    assert!(removed.status.success(), "{removed:?}");
    wait_for(
        "gateway receives the evidence tombstone",
        Duration::from_secs(15),
        || {
            evidence().is_err_and(|error| {
                error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<DriveReadError>())
                    == Some(&DriveReadError::Unavailable)
            })
        },
    );
    assert_eq!(store.read_blob(&hash).unwrap(), PEER_REVIEW_BODY.as_bytes());
    assert!(inbox());

    store.collect_garbage_older_than(Duration::ZERO).unwrap();
    assert!(!copy.exists(), "unreferenced evidence can be collected");
    let separate_release = "remuda:///review/retained/report-3.md";
    publish_peer_review(&writer, separate_release, PEER_REVIEW_BODY);
    assert_eq!(
        client
            .read_drive_evidence(separate_release, MAX_BLOB_BYTES, Some(&expected))
            .unwrap(),
        PEER_REVIEW_BODY.as_bytes()
    );
    let revoked = gateway
        .command()
        .args([
            "cluster",
            "revoke-operator",
            &encoding::encode_base64(&client_key),
        ])
        .output()
        .unwrap();
    assert!(revoked.status.success(), "{revoked:?}");
    assert_paired_drive_error(
        client.read_drive_evidence(separate_release, MAX_BLOB_BYTES, Some(&expected)),
        DriveReadError::Denied,
    );
}

fn assert_paired_drive_error(
    result: std::io::Result<Vec<u8>>,
    expected: remuda_client_core::drive_chunk::DriveReadError,
) {
    let error = result.expect_err("the paired reader should reject this document read");
    assert_eq!(
        error.get_ref().and_then(
            |inner| inner.downcast_ref::<remuda_client_core::drive_chunk::DriveReadError>()
        ),
        Some(&expected),
        "{error}"
    );
}

#[test]
#[ignore = "requires the real Butler mod in REMUDA_BUTLER_MAIL_TEST_REPO"]
fn workspace_schedules_follow_the_selected_node_with_same_aliases() {
    use remuda::workspace::inbox::{Inbox, NativeInbox, PairedInbox};
    use remuda_core::workspace::{
        inbox::InboxOp,
        schedule::{ScheduleOp, Schedules},
    };
    use serde_json::json;

    let repo = PathBuf::from(std::env::var_os("REMUDA_BUTLER_MAIL_TEST_REPO").unwrap());
    let entry = Node::start("schedules-entry");
    let home = Node::start_with_env(
        "schedules-home",
        vec![(
            "REMUDA_BUTLER_OPERATOR_MAILBOX_ID".into(),
            INBOX_TEST_OWNER.into(),
        )],
    );
    admit_nodes(&[&entry, &home]);
    let entry_listener = Listener::start(&entry);
    let home_listener = Listener::start(&home);
    point_client_at(&entry, &home, &home_listener);
    let (paired, key) = redeem_browser_invite(&entry, entry_listener.address, "--owner");
    let device = encoding::fingerprint(&key);
    let gateway = entry.fingerprint();
    let destination = home.fingerprint();
    let config = |node, value| {
        write_private_cluster_file(
            node,
            "operator-inbox.json",
            &serde_json::to_vec(&value).unwrap(),
        )
    };
    config(&entry, json!({"destinations": {(&device): [&destination]}}));
    let grant = |mailbox| {
        json!({"mailboxes": {(&device): {
            "mailbox_id": mailbox, "gateways": [&gateway]
        }}})
    };
    config(&home, grant(INBOX_TEST_OWNER));
    for node in [&entry, &home] {
        install_butler_mod(node, &repo);
        eval_node(node, "remuda._butler_argv={'sh','-c','sleep 60'}; remuda._butler_skip_relay=true; remuda.exec('butler')");
    }
    let native = NativeInbox::new(&remuda::daemon::socket_path_in(&entry.runtime, &entry.name));
    let paired = PairedInbox(paired);
    let operation = |operation| InboxOp::ScheduledMail { operation };
    let decode = |response| {
        let Response::Value(value) = response else {
            panic!("unexpected schedule response: {response:?}");
        };
        serde_json::from_str::<Schedules>(&value).unwrap()
    };
    let list = operation(ScheduleOp::List);

    let creation_id = "01427697aaee258acffbc681ff14e76b";
    let create = operation(ScheduleOp::Create {
        creation_id: creation_id.into(),
        name: "check-home".into(),
        target: "butler".into(),
        spec: "17 14 * * *".into(),
        once: true,
        text: "Check the queue.".into(),
    });
    let added = decode(
        paired
            .request_at(&destination, create.clone(), Some(creation_id))
            .unwrap(),
    );
    assert_eq!(added.entries.len(), 1);
    assert_eq!(added.entries[0].target, "butler");
    assert_eq!(added.entries[0].name, "check-home");
    assert!(added.entries[0].once);
    assert_eq!(
        decode(
            paired
                .request_at(&destination, create, Some(creation_id))
                .unwrap()
        ),
        added
    );
    assert_eq!(
        decode(native.request_at(&destination, list.clone(), None).unwrap()),
        added
    );
    assert!(decode(native.request(list.clone()).unwrap())
        .entries
        .is_empty());

    let cli = home
        .command()
        .args(["butler", "schedule", "list"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{cli:?}");
    assert!(String::from_utf8(cli.stdout)
        .unwrap()
        .contains("check-home"));

    config(&home, grant("01JE0000000000000000000000"));
    assert_inbox_access_denied(&paired, &destination, &list);
}

#[path = "cluster_remote/chat_overview.rs"]
mod chat_overview;
