//! Live coverage of the cluster virtual file store (#742) across isolated
//! daemons on loopback: put on one node, read on another, delete everywhere,
//! and re-replicate after a holder is lost. The `n_plus_one` and `pre_sqlite`
//! tests also run an older build, named by `REMUDA_COMPAT_PREVIOUS`.

#![cfg(unix)]
// This integration test deliberately exercises the real loopback cluster wire.
#![allow(clippy::disallowed_types)]

#[path = "daemon_support/hosts.rs"]
mod hosts;
use remuda_core::protocol::Request;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_NODE_ID: AtomicUsize = AtomicUsize::new(0);
static LIVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const SYNC_INTERVAL_MS: u64 = 200;
const DOWN_GRACE_MS: u64 = 600;

fn live_test_guard() -> std::sync::MutexGuard<'static, ()> {
    LIVE_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Node {
    exe: PathBuf,
    child: Option<Child>,
    root: PathBuf,
    runtime: PathBuf,
    name: String,
    address: SocketAddr,
}

impl Node {
    fn start() -> Self {
        Self::start_exe(PathBuf::from(env!("CARGO_BIN_EXE_remuda")))
    }

    fn start_exe(exe: PathBuf) -> Self {
        let id = NEXT_NODE_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("cv{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runtime = root.join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let mut node = Self {
            exe,
            child: None,
            root,
            runtime,
            name: format!("v{}-{id}", std::process::id()),
            address,
        };
        node.spawn_daemon();
        successful(
            node.run(&["cluster", "init", "--no-listen"]),
            "cluster init",
        );
        node.enable_listener();
        node
    }

    fn env(&self, command: &mut Command) {
        let root = &self.root;
        command
            .env("REMUDA_RUNTIME_DIR", &self.runtime)
            .env("HOME", root.join("home"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("REMUDA_NO_UPDATE_CHECK", "1")
            .env(
                "REMUDA_TEST_CLUSTER_SYNC_INTERVAL_MS",
                SYNC_INTERVAL_MS.to_string(),
            )
            .env("REMUDA_TEST_VFS_DOWN_GRACE_MS", DOWN_GRACE_MS.to_string());
    }

    fn spawn_daemon(&mut self) {
        let mut command = Command::new(&self.exe);
        command.args(["-s", &self.name, "daemon"]);
        self.env(&mut command);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        self.child = Some(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while remuda::connection::local::request(&self.daemon_path(), &Request::List).is_err() {
            assert!(Instant::now() < deadline, "private daemon did not start");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn daemon_path(&self) -> PathBuf {
        remuda::daemon::socket_path_in(&self.runtime, &self.name)
    }

    fn enable_listener(&self) {
        use remuda::cluster::listener_config::{self, ListenerBind, ListenerConfig};
        listener_config::write_at(
            &self.root.join("state/remuda/cluster"),
            &ListenerConfig {
                enabled: true,
                bind: ListenerBind::Explicit(self.address),
                allow_public: false,
            },
        )
        .unwrap();
        remuda::connection::local::request(
            &self.daemon_path(),
            &Request::ClusterListener(remuda_core::protocol::ListenerOp::Reload),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect_timeout(&self.address, Duration::from_millis(50)).is_err() {
            assert!(Instant::now() < deadline, "cluster listener did not start");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kill the daemon but keep the node's files (`kill` is also `Drop`'s).
    fn kill_daemon_only(&self) {
        let path = self.daemon_path();
        let _ = remuda::connection::local::request(
            &path,
            &Request::Shutdown {
                requester_daemon_id: None,
                requester_session_id: None,
                requester_session_name: None,
                override_hosted: false,
                keep_sessions: false,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while remuda::connection::ipc::connect(&path).is_ok() {
            assert!(Instant::now() < deadline, "daemon did not stop");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kill the daemon, which also closes its cluster listener.
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_stdin(args, None)
    }

    fn run_with_stdin(&self, args: &[&str], stdin: Option<&[u8]>) -> Output {
        self.run_exe(&self.exe, args, stdin)
    }

    /// Run `exe` (this node's or another build's CLI) against this node.
    fn run_exe(&self, exe: &std::path::Path, args: &[&str], stdin: Option<&[u8]>) -> Output {
        let mut command = Command::new(exe);
        command.args(["-s", &self.name]).args(args);
        self.env(&mut command);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn fingerprint(&self) -> String {
        let key =
            remuda::cluster::identity::load_keypair_at(&self.root.join("state/remuda/cluster"))
                .unwrap();
        remuda::cluster::identity::encoding::fingerprint(&key[32..])
    }

    fn has_blob(&self, sha256: &str) -> bool {
        self.root
            .join("state/remuda/cluster/vfs/blobs")
            .join(&sha256[..2])
            .join(sha256)
            .is_file()
    }

    fn stat_json(&self, uri: &str) -> Option<serde_json::Value> {
        let output = self.run(&["vfs", "stat", uri, "--json"]);
        output
            .status
            .success()
            .then(|| serde_json::from_slice(&output.stdout).unwrap())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.kill();
        hosts::stop_hosts_under(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn successful(output: Output, operation: &str) -> String {
    assert!(
        output.status.success(),
        "{operation} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn invite_args(output: &str) -> (String, String) {
    let command = output
        .lines()
        .find(|line| line.starts_with("  remuda cluster join "))
        .expect("printed join command")
        .trim()
        .strip_prefix("remuda cluster join '")
        .and_then(|command| command.strip_suffix('\''))
        .expect("shell-quoted join command")
        .to_owned();
    let (fingerprint, line) = command.split_once("' '").unwrap();
    (fingerprint.to_owned(), line.to_owned())
}

fn join(issuer: &Node, joiner: &Node) {
    let invite = successful(
        issuer.run(&["cluster", "invite", "--bind", &issuer.address.to_string()]),
        "cluster invite",
    );
    let (fingerprint, line) = invite_args(&invite);
    successful(
        joiner.run(&[
            "cluster",
            "join",
            &fingerprint,
            &line,
            "--bind",
            &joiner.address.to_string(),
        ]),
        "cluster join",
    );
}

fn registry_endpoints(node: &Node) -> usize {
    let registry: remuda::cluster::membership::registry::Registry = serde_json::from_slice(
        &std::fs::read(node.root.join("state/remuda/cluster/authorized_nodes.json")).unwrap(),
    )
    .unwrap();
    registry
        .authorized_nodes
        .iter()
        .filter(|entry| entry.endpoint.is_some())
        .count()
}

/// Three joined nodes that all know every endpoint.
fn three_nodes() -> (Node, Node, Node) {
    joined(Node::start(), Node::start(), Node::start())
}

fn joined(a: Node, b: Node, c: Node) -> (Node, Node, Node) {
    join(&a, &b);
    join(&b, &c);
    wait_until(
        "every node knows three endpoints",
        Duration::from_secs(20),
        || {
            [&a, &b, &c]
                .iter()
                .all(|node| registry_endpoints(node) == 3)
        },
    );
    (a, b, c)
}

fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        thread::sleep(Duration::from_millis(100));
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    remuda::drive::store::hex(&sha2::Sha256::digest(bytes))
}

#[test]
fn put_on_one_node_reads_on_every_node_and_delete_reaches_all() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    let body = b"cluster guidance v1\n";
    let put = successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///butler/guidance/cluster.md",
                "--replicas",
                "2",
                "--wait",
            ],
            Some(body),
        ),
        "vfs put",
    );
    assert!(put.contains("2 copies confirmed"), "{put}");
    let said = put_min_copies(&a, "remuda:///min.md", 3);
    assert!(said.contains("3 copies confirmed"), "{said}");

    // The name reaches every node, and every node can read the content,
    // fetching it from a holder when it has no copy.
    for node in [&b, &c] {
        wait_until("index entry reaches peer", Duration::from_secs(10), || {
            node.stat_json("remuda:///butler/guidance/cluster.md")
                .is_some()
        });
        let got = node.run(&["vfs", "get", "remuda:///butler/guidance/cluster.md"]);
        assert_eq!(successful(got, "vfs get"), String::from_utf8_lossy(body));
    }
    let stat = c.stat_json("remuda:///butler/guidance/cluster.md").unwrap();
    assert_eq!(stat["sha256"], sha256_hex(body));
    assert_eq!(stat["replicas"], 2);

    // Lua reads the local copy only.
    let lua = successful(
        c.run(&[
            "-e",
            "local s = remuda.vfs.stat('remuda:///butler/guidance/cluster.md'); return s.version .. ' ' .. tostring(s['local']) .. ' ' .. remuda.vfs.read('remuda:///butler/guidance/cluster.md')",
        ]),
        "lua vfs",
    );
    assert!(lua.contains("true cluster guidance v1"), "{lua}");
    let missing = successful(
        c.run(&[
            "-e",
            "local v, why = remuda.vfs.stat('remuda:///nope'); return why",
        ]),
        "lua missing",
    );
    assert!(missing.starts_with("not_found:"), "{missing}");

    // Listing by prefix: immediate children, then every descendant with -R.
    assert_listed_by_depth(&b);

    // A newer write from another node wins everywhere.
    successful(
        b.run_with_stdin(
            &["vfs", "put", "-", "remuda:///butler/guidance/cluster.md"],
            Some(b"v2"),
        ),
        "second put",
    );
    wait_until("newer version reaches A", Duration::from_secs(10), || {
        a.stat_json("remuda:///butler/guidance/cluster.md")
            .is_some_and(|stat| stat["sha256"] == sha256_hex(b"v2"))
    });

    // B saw A's write before its own, so that is no conflict.
    let stat = a.stat_json("remuda:///butler/guidance/cluster.md").unwrap();
    assert_eq!(stat["conflicts"], serde_json::json!([]));
    let listed = successful(a.run(&["vfs", "ls", "--conflicts"]), "ls --conflicts");
    assert_eq!(listed.trim(), "No conflicts.");
    let lua = successful(
        a.run(&[
            "-e",
            "return #remuda.vfs.stat('remuda:///butler/guidance/cluster.md').conflicts",
        ]),
        "lua conflicts",
    );
    assert_eq!(lua.trim(), "0");
    let settle = a.run(&[
        "vfs",
        "resolve-conflict",
        "remuda:///butler/guidance/cluster.md",
        "--keep",
        "winner",
    ]);
    assert!(!settle.status.success());
    assert!(
        String::from_utf8_lossy(&settle.stderr).contains("no conflict at"),
        "{}",
        String::from_utf8_lossy(&settle.stderr)
    );

    // Delete on C reaches A and B.
    successful(
        c.run(&["vfs", "rm", "remuda:///butler/guidance/cluster.md"]),
        "vfs rm",
    );
    for node in [&a, &b] {
        wait_until("tombstone reaches peer", Duration::from_secs(10), || {
            node.stat_json("remuda:///butler/guidance/cluster.md")
                .is_none()
        });
    }
}

#[test]
fn losing_a_holder_makes_the_next_node_take_a_copy() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    let fingerprints = [a.fingerprint(), b.fingerprint(), c.fingerprint()];
    let candidates: Vec<&str> = fingerprints.iter().map(String::as_str).collect();
    // The writer always keeps its copy, so pick content whose placement
    // includes the writer A. The outsider then starts with no copy.
    let (body, sha, placement) = (0..)
        .map(|attempt| format!("survives a lost node #{attempt}").into_bytes())
        .map(|body| {
            let sha = sha256_hex(&body);
            let placement: Vec<String> = remuda_core::drive::placement(&sha, 2, &candidates)
                .into_iter()
                .map(str::to_owned)
                .collect();
            (body, sha, placement)
        })
        .find(|(_, _, placement)| placement.contains(&fingerprints[0]))
        .unwrap();
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///shared/report.txt",
                "--replicas",
                "2",
                "--wait",
            ],
            Some(&body),
        ),
        "vfs put",
    );
    let mut nodes = [Some(a), Some(b), Some(c)];
    let index_of = |fp: &str| fingerprints.iter().position(|known| known == fp).unwrap();
    let outsider = (0..3)
        .find(|index| !placement.contains(&fingerprints[*index]))
        .unwrap();
    for holder in &placement {
        let node = nodes[index_of(holder)].as_ref().unwrap();
        wait_until(
            "placement node holds a copy",
            Duration::from_secs(10),
            || node.has_blob(&sha),
        );
    }

    // Several repair passes later the outsider still holds no copy: it is
    // not in the placement while every holder is up.
    thread::sleep(Duration::from_millis(SYNC_INTERVAL_MS * 5));
    assert!(!nodes[outsider].as_ref().unwrap().has_blob(&sha));

    // Lose one holder for good.
    let lost = index_of(&placement[0]);
    nodes[lost].as_mut().unwrap().kill();
    let survivor = index_of(&placement[1]);

    // After the grace period the outsider counts the lost node as down,
    // joins the placement, and pulls a copy from the survivor.
    let outsider_node = nodes[outsider].as_ref().unwrap();
    wait_until(
        "outsider takes over a copy",
        Duration::from_secs(20),
        || outsider_node.has_blob(&sha),
    );
    assert!(nodes[survivor].as_ref().unwrap().has_blob(&sha));
    let got = successful(
        outsider_node.run(&["vfs", "get", "remuda:///shared/report.txt", "--local"]),
        "local get on new holder",
    );
    assert_eq!(got.as_bytes(), &body[..]);

    // The lost holder comes back with its copy: the placement is the
    // original pair again, so the outsider trims its stand-in copy.
    let back = nodes[lost].as_mut().unwrap();
    back.spawn_daemon();
    back.enable_listener();
    let outsider_node = nodes[outsider].as_ref().unwrap();
    wait_until(
        "outsider trims its stand-in copy",
        Duration::from_secs(20),
        || !outsider_node.has_blob(&sha),
    );
    for holder in [lost, survivor] {
        assert!(nodes[holder].as_ref().unwrap().has_blob(&sha));
    }
}

/// A body whose one copy goes to `nodes[from]` with every node up, and to
/// `nodes[to]` once `nodes[from]` is gone.
fn body_moving(nodes: &[&Node], from: usize, to: usize) -> Vec<u8> {
    let fingerprints: Vec<String> = nodes.iter().map(|node| node.fingerprint()).collect();
    let all: Vec<&str> = fingerprints.iter().map(String::as_str).collect();
    let rest: Vec<&str> = all
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != from)
        .map(|(_, fp)| *fp)
        .collect();
    (0..)
        .map(|n| format!("drain body {n}").into_bytes())
        .find(|body| {
            let sha = sha256_hex(body);
            remuda_core::drive::placement(&sha, 1, &all) == [all[from]]
                && remuda_core::drive::placement(&sha, 1, &rest) == [all[to]]
        })
        .unwrap()
}

/// `put --replicas 1` of `body` on `node`.
fn put_one_copy(node: &Node, uri: &str, body: &[u8]) {
    successful(
        node.run_with_stdin(&["vfs", "put", "-", uri, "--replicas", "1"], Some(body)),
        "vfs put --replicas 1",
    );
}

#[test]
fn drive_no_clobber_preserves_existing_destinations() {
    let _serial = live_test_guard();
    let node = Node::start();
    let uri = "remuda:///no-clobber.txt";
    let body = b"published\0bytes\n";
    put_one_copy(&node, uri, body);

    let target = node.root.join("download");
    let dest = target.to_str().unwrap();
    std::fs::write(&target, b"local version").unwrap();
    let refused = node.run(&["drive", "get", uri, dest, "--no-clobber"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("was left intact"));
    assert_eq!(std::fs::read(&target).unwrap(), b"local version");

    let missing = node.root.join("missing");
    let link = node.root.join("link");
    std::os::unix::fs::symlink(&missing, &link).unwrap();
    let refused = node.run(&["vfs", "get", uri, link.to_str().unwrap(), "--no-clobber"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(std::fs::read_link(&link).unwrap(), missing);
    assert!(!missing.exists());

    std::fs::remove_file(&target).unwrap();
    let (left, right) = thread::scope(|scope| {
        let left = scope.spawn(|| node.run(&["drive", "get", uri, dest, "--no-clobber"]));
        let right = node.run(&["drive", "get", uri, dest, "--no-clobber"]);
        (left.join().unwrap(), right)
    });
    assert_ne!(
        left.status.success(),
        right.status.success(),
        "{left:?} {right:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), body);

    for args in [&["drive", "get", uri][..], &["vfs", "get", uri, "-"][..]] {
        let output = node.run(args);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, body);
    }
    let invalid = node.run(&["drive", "get", uri, "-", "--no-clobber"]);
    assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");

    std::fs::write(&target, b"another version").unwrap();
    let legacy = node.run(&["drive", "get", uri, dest]);
    assert!(legacy.status.success(), "{legacy:?}");
    assert!(legacy.stdout.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), body);
}

#[test]
fn drive_is_primary_and_the_vfs_alias_reads_the_same_store() {
    let _serial = live_test_guard();
    let node = Node::start();
    successful(
        node.run_with_stdin(
            &[
                "drive",
                "put",
                "-",
                "remuda:///alias/one.txt",
                "--replicas",
                "1",
            ],
            Some(b"one"),
        ),
        "drive put",
    );
    assert_eq!(
        successful(
            node.run(&["vfs", "get", "remuda:///alias/one.txt"]),
            "vfs get"
        ),
        "one"
    );
    successful(
        node.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///alias/two.txt",
                "--replicas",
                "1",
            ],
            Some(b"two"),
        ),
        "vfs put",
    );
    let listed = successful(node.run(&["drive", "ls", "remuda:///alias/"]), "drive ls");
    assert!(
        listed.contains("one.txt") && listed.contains("two.txt"),
        "{listed}"
    );

    let drive_help = successful(node.run(&["drive", "--help"]), "drive --help");
    assert!(
        drive_help.contains("Usage: remuda drive <COMMAND>"),
        "{drive_help}"
    );
    let vfs_help = successful(node.run(&["vfs", "--help"]), "vfs --help");
    assert!(
        vfs_help.contains("Usage: remuda vfs <COMMAND>"),
        "{vfs_help}"
    );
    let help = successful(node.run(&["help"]), "help");
    assert!(help.contains("remuda drive put|get"), "{help}");
    assert!(help.contains("remuda vfs ..."), "{help}");

    let vfs_put_help = successful(node.run(&["vfs", "help", "put"]), "vfs help put");
    assert!(
        vfs_put_help.contains("Example: remuda vfs put"),
        "{vfs_put_help}"
    );
    assert!(
        !vfs_put_help.contains("Example: remuda drive put"),
        "{vfs_put_help}"
    );
    let missing = node.run(&["vfs", "get", "remuda:///alias/missing"]);
    assert!(!missing.status.success(), "a missing file must fail");
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("remuda: vfs get"), "{stderr}");
    assert!(!stderr.contains("remuda: drive get"), "{stderr}");
}

#[test]
fn sync_copies_a_directory_one_way_and_never_deletes() {
    let _serial = live_test_guard();
    let node = Node::start();
    successful(
        node.run(&["drive", "config", "--replicas", "1"]),
        "drive config",
    );
    let source = node.root.join("sync-src");
    std::fs::create_dir_all(source.join("sub")).unwrap();
    std::fs::write(source.join("a.txt"), b"a1").unwrap();
    std::fs::write(source.join("sub/b.txt"), b"b1").unwrap();
    let source = source.to_str().unwrap();

    let first = successful(
        node.run(&["drive", "sync", source, "remuda:///sync-dir"]),
        "sync up",
    );
    assert!(first.contains("Copied 2 files"), "{first}");
    assert_eq!(
        successful(
            node.run(&["drive", "get", "remuda:///sync-dir/a.txt"]),
            "get a"
        ),
        "a1"
    );
    let again = successful(
        node.run(&["drive", "sync", source, "remuda:///sync-dir"]),
        "sync up again",
    );
    assert!(again.contains("Copied 0 files"), "{again}");

    std::fs::write(source_path(source, "a.txt"), b"a2").unwrap();
    std::fs::write(source_path(source, "new.txt"), b"n").unwrap();
    let dry = successful(
        node.run(&["drive", "sync", source, "remuda:///sync-dir", "--dry-run"]),
        "sync dry run",
    );
    assert!(dry.contains("Would copy 2 files"), "{dry}");
    assert!(
        !node
            .run(&["drive", "get", "remuda:///sync-dir/new.txt"])
            .status
            .success(),
        "a dry run must not write"
    );
    let changed = successful(
        node.run(&["drive", "sync", source, "remuda:///sync-dir"]),
        "sync changed",
    );
    assert!(changed.contains("Copied 2 files"), "{changed}");

    let dest = node.root.join("sync-dst");
    let down = successful(
        node.run(&[
            "drive",
            "sync",
            "remuda:///sync-dir",
            dest.to_str().unwrap(),
        ]),
        "sync down",
    );
    assert!(down.contains("Copied 3 files"), "{down}");
    assert_eq!(std::fs::read(dest.join("sub/b.txt")).unwrap(), b"b1");
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"a2");

    std::fs::write(dest.join("extra.txt"), b"keep").unwrap();
    successful(
        node.run(&["drive", "rm", "remuda:///sync-dir/sub/b.txt"]),
        "remove in store",
    );
    let no_delete = successful(
        node.run(&[
            "drive",
            "sync",
            "remuda:///sync-dir",
            dest.to_str().unwrap(),
        ]),
        "sync down without delete",
    );
    assert!(no_delete.contains("Copied 0 files"), "{no_delete}");
    assert!(dest.join("sub/b.txt").exists());
    assert!(dest.join("extra.txt").exists());

    successful(node.run(&["drive", "sync"]), "cluster sync");

    refuses_a_symlinked_destination_directory(&node);

    let store = node.root.join("state/remuda/cluster/vfs");
    let overlap = node.run(&[
        "drive",
        "sync",
        store.to_str().unwrap(),
        "remuda:///overlap",
    ]);
    assert!(
        !overlap.status.success(),
        "the store itself must be refused"
    );
    assert!(
        String::from_utf8_lossy(&overlap.stderr).contains("overlaps the remuda VFS store"),
        "{}",
        String::from_utf8_lossy(&overlap.stderr)
    );
}

fn refuses_a_symlinked_destination_directory(node: &Node) {
    let outside = node.root.join("sync-outside");
    std::fs::create_dir_all(&outside).unwrap();
    let linked = node.root.join("sync-link-dst");
    std::fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(&outside, linked.join("link")).unwrap();
    successful(
        node.run_with_stdin(
            &["drive", "put", "-", "remuda:///sync-dir/link/secret.txt"],
            Some(b"secret"),
        ),
        "put under a link name",
    );
    let escaped = node.run(&[
        "drive",
        "sync",
        "remuda:///sync-dir",
        linked.to_str().unwrap(),
    ]);
    assert!(!escaped.status.success(), "a symlinked directory must fail");
    assert!(
        !outside.join("secret.txt").exists(),
        "wrote outside the destination"
    );
}

fn source_path(root: &str, relative: &str) -> std::path::PathBuf {
    std::path::Path::new(root).join(relative)
}

#[test]
fn grep_reads_text_from_vfs_without_a_mount() {
    let _serial = live_test_guard();
    let (a, b, _c) = three_nodes();
    put_one_copy(&a, "remuda:///grep/a.txt", b"first\nneedle in line two\n");
    wait_until(
        "grep file reaches peer index",
        Duration::from_secs(10),
        || b.stat_json("remuda:///grep/a.txt").is_some(),
    );
    let output = successful(
        b.run(&["vfs", "grep", "needle", "remuda:///grep/", "--json"]),
        "vfs grep",
    );
    let result: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["complete"], true);
    assert_eq!(result["matches"][0]["uri"], "remuda:///grep/a.txt");
    assert_eq!(result["matches"][0]["line"], 2);
    assert_eq!(result["matches"][0]["text"], "needle in line two");
}

/// The default listing shows one level; `-R` shows every descendant.
fn assert_listed_by_depth(node: &Node) {
    let listed = successful(node.run(&["vfs", "ls", "remuda:///butler/"]), "vfs ls");
    assert!(listed.contains("guidance/"), "{listed}");
    let recursive = successful(
        node.run(&["vfs", "ls", "-R", "remuda:///butler/"]),
        "vfs ls -R",
    );
    assert!(
        recursive.contains("butler/guidance/cluster.md"),
        "{recursive}"
    );
}

#[test]
fn ls_lists_immediate_children_and_recursion_is_opt_in() {
    let _serial = live_test_guard();
    let (a, b, _c) = three_nodes();
    put_one_copy(&a, "remuda:///tree/hello.txt", b"hello");
    put_one_copy(&a, "remuda:///tree/sub/two.md", b"two");
    put_one_copy(&a, "remuda:///tree2/other.md", b"other");
    wait_until("tree entries reach peer", Duration::from_secs(10), || {
        b.stat_json("remuda:///tree/sub/two.md").is_some()
            && b.stat_json("remuda:///tree2/other.md").is_some()
    });

    let listed = successful(b.run(&["vfs", "ls", "remuda:///tree/"]), "vfs ls");
    assert!(listed.contains("sub/"), "{listed}");
    assert!(listed.contains("hello.txt"), "{listed}");
    assert!(!listed.contains("two.md"), "{listed}");

    let no_slash = successful(b.run(&["vfs", "ls", "remuda:///tree"]), "vfs ls");
    assert!(!no_slash.contains("other.md"), "{no_slash}");
    assert!(!no_slash.contains("tree2"), "{no_slash}");

    let recursive = successful(b.run(&["vfs", "ls", "-R", "remuda:///tree/"]), "vfs ls -R");
    assert!(recursive.contains("sub/two.md"), "{recursive}");
    assert!(recursive.contains("hello.txt"), "{recursive}");

    let json = successful(
        b.run(&["vfs", "ls", "--json", "remuda:///tree/"]),
        "vfs ls --json",
    );
    assert!(json.contains("\"kind\":\"dir\""), "{json}");
    assert!(json.contains("\"path\":\"tree/sub/\""), "{json}");
    assert!(json.contains("\"kind\":\"file\""), "{json}");
    assert!(json.contains("\"path\":\"tree/hello.txt\""), "{json}");
    assert!(!json.contains("two.md"), "{json}");

    let file = successful(
        b.run(&["vfs", "ls", "remuda:///tree/hello.txt"]),
        "vfs ls file",
    );
    assert!(file.contains("hello.txt"), "{file}");
}

#[test]
fn status_reports_files_peers_and_copies() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///s/one.txt",
                "--replicas",
                "3",
                "--wait",
            ],
            Some(b"one"),
        ),
        "vfs put",
    );
    let said = successful(a.run(&["vfs", "status"]), "vfs status");
    assert!(said.contains("Files: 1 live of 10000"), "{said}");
    assert!(said.contains("Conflicts: none"), "{said}");
    for node in [&b, &c] {
        let name = remuda::cluster::membership::addressing::node_label(&node.fingerprint());
        assert!(
            said.lines()
                .any(|line| line.contains(&name) && line.contains(" up")),
            "{said}"
        );
    }
    let said = successful(a.run(&["vfs", "status", "--copies"]), "vfs status --copies");
    assert!(said.contains("Copies: 1 files complete"), "{said}");
    let json = successful(a.run(&["vfs", "status", "--json"]), "vfs status --json");
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["peers"].as_array().unwrap().len(), 2, "{json}");
    assert_eq!(report["live"], 1, "{json}");
}

#[test]
fn drain_has_the_next_node_take_what_only_the_leaving_node_holds() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    let body = body_moving(&[&a, &b, &c], 2, 1);
    let sha = sha256_hex(&body);
    put_one_copy(&c, "remuda:///leaving.txt", &body);
    assert!(!b.has_blob(&sha));

    let said = successful(c.run(&["vfs", "drain", "--timeout", "30"]), "vfs drain");
    assert!(said.contains("Safe to leave"), "{said}");
    assert!(b.has_blob(&sha));
    assert!(!a.has_blob(&sha));
}

/// `cluster leave` drains, a peer revokes the node and audits it, and the
/// node rejoins with an empty store: a file deleted meanwhile, whose
/// tombstone the others collected, does not come back.
#[test]
fn leave_is_revoked_by_a_peer_and_rejoins_with_an_empty_store() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    let body = body_moving(&[&a, &b, &c], 2, 1);
    let sha = sha256_hex(&body);
    put_one_copy(&c, "remuda:///leaving.txt", &body);
    put(&c, "remuda:///gone.txt", b"deleted while away");
    wait_for_body(&a, "remuda:///gone.txt", b"deleted while away");
    wait_until(
        "peers list the one-copy file",
        Duration::from_secs(20),
        || a.stat_json("remuda:///leaving.txt").is_some(),
    );
    let leaver = c.fingerprint();

    // b lacks the only copy, so the first ask is refused; drain fixes that.
    let said = successful(c.run(&["cluster", "leave", "--yes"]), "cluster leave");
    assert!(said.contains("revoked this node"), "{said}");
    assert!(b.has_blob(&sha));
    let state = c.root.join("state/remuda");
    let back = walk(&state.join("cluster"));
    assert!(back.is_empty(), "cluster folder came back: {back:?}");
    let left = std::fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("cluster.left-"))
        .expect("moved cluster folder");
    assert!(left.join("vfs/index.db").is_file());
    assert!(!left.join("identity.key").exists());
    for node in [&a, &b] {
        wait_until(
            "peers see the leaver revoked",
            Duration::from_secs(20),
            || revoked(node, &leaver),
        );
    }
    let audited = [&a, &b].iter().any(|node| {
        std::fs::read_to_string(node.root.join("state/remuda/cluster/audit.jsonl"))
            .is_ok_and(|log| log.contains(r#""op":"leave""#) && log.contains(&leaver))
    });
    assert!(audited, "no peer audited the leave");

    // While c is away, gone.txt is deleted and its tombstone collected.
    successful(a.run(&["vfs", "rm", "remuda:///gone.txt"]), "vfs rm");
    wait_gone(&b, "remuda:///gone.txt");
    for node in [&a, &b] {
        let index = node.root.join("state/remuda/cluster/vfs/index.db");
        rusqlite::Connection::open(index)
            .unwrap()
            .execute("DELETE FROM entries WHERE path = 'gone.txt'", [])
            .unwrap();
    }

    successful(
        c.run(&["cluster", "init", "--no-listen"]),
        "cluster init again",
    );
    c.enable_listener();
    join(&a, &c);
    wait_for_body(&c, "remuda:///leaving.txt", &body);
    thread::sleep(Duration::from_millis(SYNC_INTERVAL_MS * 10));
    for node in [&a, &b, &c] {
        assert!(
            node.stat_json("remuda:///gone.txt").is_none(),
            "gone.txt came back"
        );
    }
}

/// Every path under `dir`, `dir` included; empty if it does not exist.
fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out = vec![dir.to_path_buf()];
    for entry in read {
        let p = entry.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p))
        } else {
            out.push(p)
        }
    }
    out
}

/// Rows in an index.db's `entries`; 0 when the file or the table is not there yet.
fn entry_count(index: &std::path::Path) -> i64 {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    rusqlite::Connection::open_with_flags(index, flags)
        .and_then(|db| db.query_row("SELECT count(*) FROM entries", [], |row| row.get(0)))
        .unwrap_or(0)
}

/// `cluster init --new-identity` sets the old store aside (#862): after a
/// rejoin, a file deleted meanwhile, whose tombstone was collected, does not
/// come back from the old index.
#[test]
fn a_new_identity_rejoins_with_an_empty_store() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    put(&c, "remuda:///gone.txt", b"deleted while away");
    wait_for_body(&a, "remuda:///gone.txt", b"deleted while away");

    let said = successful(
        c.run(&["cluster", "init", "--new-identity", "--yes"]),
        "cluster init --new-identity",
    );
    assert!(said.contains("Old cluster files: "), "{said}");
    let state = c.root.join("state/remuda");
    // The daemon's next sync pass may already have opened a fresh, empty store.
    assert_eq!(entry_count(&state.join("cluster/vfs/index.db")), 0);
    let left = std::fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("cluster.left-"))
        .expect("old store set aside");
    assert!(left.join("vfs/index.db").is_file());

    successful(a.run(&["vfs", "rm", "remuda:///gone.txt"]), "vfs rm");
    wait_gone(&b, "remuda:///gone.txt");
    for node in [&a, &b] {
        let index = node.root.join("state/remuda/cluster/vfs/index.db");
        rusqlite::Connection::open(index)
            .unwrap()
            .execute("DELETE FROM entries WHERE path = 'gone.txt'", [])
            .unwrap();
    }
    c.enable_listener();
    join(&a, &c);
    put(&a, "remuda:///after.txt", b"written after the rejoin");
    wait_for_body(&c, "remuda:///after.txt", b"written after the rejoin");
    thread::sleep(Duration::from_millis(SYNC_INTERVAL_MS * 10));
    for node in [&a, &b, &c] {
        assert!(
            node.stat_json("remuda:///gone.txt").is_none(),
            "gone.txt came back"
        );
    }
}

/// Whether `node`'s registry lists `fingerprint` as revoked.
fn revoked(node: &Node, fingerprint: &str) -> bool {
    let registry: remuda::cluster::membership::registry::Registry = serde_json::from_slice(
        &std::fs::read(node.root.join("state/remuda/cluster/authorized_nodes.json")).unwrap(),
    )
    .unwrap();
    registry.authorized_nodes.iter().any(|entry| {
        entry.node_fp == fingerprint
            && entry.state == remuda::cluster::membership::registry::NodeState::Revoked
    })
}

#[test]
fn clear_errors_for_wrong_cluster_missing_and_no_cluster() {
    let _serial = live_test_guard();
    let a = Node::start();
    let wrong = a.run(&["vfs", "get", "remuda://elsewhere/x"]);
    assert!(!wrong.status.success());
    let text = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        text.contains("'elsewhere'") && text.contains("'default'"),
        "{text}"
    );
    let missing = a.run(&["vfs", "get", "remuda:///x"]);
    let text = String::from_utf8_lossy(&missing.stderr);
    assert!(text.contains("no file at x"), "{text}");

    successful(a.run(&["vfs", "config", "--cluster", "home"]), "vfs config");
    successful(
        a.run_with_stdin(&["vfs", "put", "-", "remuda://home/x"], Some(b"1")),
        "named-cluster put",
    );
    assert_eq!(
        successful(a.run(&["vfs", "get", "remuda:///x"]), "get"),
        "1"
    );

    // Lua writes the store only through remuda.vfs.put and rm (#778).
    let put = successful(
        a.run(&["-e", "local s, e = remuda.vfs.put('remuda://home/lua.txt', 'from lua'); return s and s.path or e"]),
        "lua vfs.put",
    );
    assert_eq!(put.trim(), "lua.txt");
    assert_eq!(
        successful(a.run(&["vfs", "get", "remuda:///lua.txt"]), "get lua file"),
        "from lua"
    );
    let removed = successful(
        a.run(&["-e", "return tostring(remuda.vfs.rm('remuda:///lua.txt'))"]),
        "lua vfs.rm",
    );
    assert_eq!(removed.trim(), "true");
    assert!(!a.run(&["vfs", "get", "remuda:///lua.txt"]).status.success());

    // A node with no cluster identity says so; its daemon answers (#778).
    let mut bare = Node {
        exe: a.exe.clone(),
        child: None,
        root: a.root.join("bare"),
        runtime: a.root.join("bare-runtime"),
        name: format!("{}-bare", a.name),
        address: a.address,
    };
    std::fs::create_dir_all(&bare.runtime).unwrap();
    std::fs::create_dir_all(bare.root.join("home")).unwrap();
    bare.spawn_daemon();
    let output = bare.run(&["vfs", "ls"]);
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("no cluster"), "{text}");

    // With no daemon, vfs fails with one line and touches no store (#778).
    bare.kill();
    let index = a.root.join("state/remuda/cluster/vfs/index.db");
    a.kill_daemon_only();
    std::fs::remove_dir_all(a.root.join("state/remuda/cluster/vfs")).unwrap();
    let output = a.run_with_stdin(&["vfs", "put", "-", "remuda:///y"], Some(b"2"));
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("needs the remuda daemon"), "{text}");
    assert!(
        !index.exists(),
        "a CLI with no daemon created {}",
        index.display()
    );
}

/// The previous build's `remuda`. CI sets the directory; there is no default,
/// so a compat test cannot pass without running the older build.
// N is the PR's base sha: never assume N lacks a feature that base already
// merged. Ask N (`vfs help`, change-page caps) and assert per answer.
fn previous() -> PathBuf {
    let dir = std::env::var_os("REMUDA_COMPAT_PREVIOUS")
        .expect("REMUDA_COMPAT_PREVIOUS names the previous build's binary directory");
    let exe = PathBuf::from(dir).join("remuda");
    assert!(exe.is_file(), "{} missing", exe.display());
    exe
}

/// The previous build's help for `args`. Help runs without a daemon; a
/// scratch home keeps it away from real state.
fn previous_help(args: &[&str]) -> String {
    let home = std::env::temp_dir().join(format!("cvp{}-{}", std::process::id(), args.join("-")));
    let output = Command::new(previous())
        .args(args)
        .env("HOME", &home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("REMUDA_RUNTIME_DIR", home.join("runtime"))
        .env("REMUDA_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&home);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Whether the previous build's `remuda vfs help` lists `verb`.
fn previous_has_vfs_verb(verb: &str) -> bool {
    previous_help(&["vfs", "help"]).lines().any(|line| {
        line.trim_start()
            .strip_prefix(verb)
            .is_some_and(|rest| rest.starts_with(' '))
    })
}

/// Skip a compat test whose N predates what it tests. Jobs whose N must have
/// everything set REMUDA_COMPAT_NO_SKIP, so a skip there fails instead.
fn skip(reason: &str) {
    assert!(
        std::env::var_os("REMUDA_COMPAT_NO_SKIP").is_none(),
        "REMUDA_COMPAT_NO_SKIP is set but {reason}"
    );
    eprintln!("skipped: {reason}");
}

fn put(node: &Node, uri: &str, body: &[u8]) {
    successful(
        node.run_with_stdin(&["vfs", "put", "-", uri, "--replicas", "2"], Some(body)),
        "vfs put",
    );
}

/// `put --replicas 3 --min-copies MIN`; returns stdout and stderr.
fn put_min_copies(node: &Node, uri: &str, min: u8) -> String {
    let min = min.to_string();
    let args = [
        "vfs",
        "put",
        "-",
        uri,
        "--replicas",
        "3",
        "--min-copies",
        &min,
    ];
    let output = node.run_with_stdin(&args, Some(b"three copies"));
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "put --min-copies: {said}");
    said
}

const ATTACHMENT_FIXTURE: &[u8] = b"attachment from a different node";
// A one-pixel PNG fixture.
const ATTACHMENT_IMAGE: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x68, 0x00, 0x00, 0x00,
    0x82, 0x00, 0x81, 0x77, 0xcd, 0x72, 0xb6, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

#[test]
#[ignore = "subprocess entry point: runs with the publishing node's isolated state"]
fn attachment_publisher_child() {
    let Ok(name) = std::env::var("REMUDA_TEST_ATTACHMENT_NAME") else {
        return;
    };
    let bytes = match name.as_str() {
        "artifact.bin" => ATTACHMENT_FIXTURE,
        "clipboard-image.png" => ATTACHMENT_IMAGE,
        _ => panic!("unknown attachment fixture"),
    };
    let uri = if let Some(dir) = std::env::var_os("REMUDA_TEST_ATTACHMENT_RETRY") {
        let dir = PathBuf::from(dir);
        let remuda_client_core::inbox::AttachmentPublication::Local { uri, retry } =
            remuda::drive::attachment::prepare(&name, bytes).unwrap()
        else {
            panic!("writer is offline")
        };
        std::fs::write(dir.join("local"), &uri).unwrap();
        wait_until("listener restored", Duration::from_secs(30), || {
            dir.join("resume").exists()
        });
        retry().expect("confirm original attachment");
        uri
    } else {
        remuda::drive::attachment::store(&name, bytes).expect("share attachment")
    };
    println!("ATTACHMENT_URI={uri}");
}

fn publish_attachment(node: &Node, name: &str) -> Output {
    attachment_command(node, name).output().unwrap()
}

fn attachment_command(node: &Node, name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    node.env(&mut command);
    command.env("REMUDA_TEST_ATTACHMENT_NAME", name).args([
        "--exact",
        "attachment_publisher_child",
        "--ignored",
        "--nocapture",
    ]);
    command
}

#[test]
fn attachment_success_requires_a_copy_outside_the_writer() {
    let _serial = live_test_guard();
    let mut writer = Node::start();
    let reader = Node::start();
    join(&reader, &writer);
    wait_until(
        "both nodes know both endpoints",
        Duration::from_secs(10),
        || registry_endpoints(&writer) == 2 && registry_endpoints(&reader) == 2,
    );

    // The writer process can publish metadata out to the cluster, but no
    // listener is present for the reader to fetch the attachment bytes.
    writer.kill();
    let output = publish_attachment(&writer, "artifact.bin");
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("No other Drive node confirmed"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hash = sha256_hex(ATTACHMENT_FIXTURE);
    let uri = format!("remuda:///conversation-attachments/{hash}/artifact.bin");
    assert!(
        reader.stat_json(&uri).is_some(),
        "metadata did reach the reader"
    );
    assert!(!reader.has_blob(&hash), "only the writer has the bytes");

    // Keep the Chat receipt across an outage and confirm without another put.
    let child = attachment_command(&writer, "artifact.bin")
        .env("REMUDA_TEST_ATTACHMENT_RETRY", &writer.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("draft has local URI", Duration::from_secs(35), || {
        std::fs::read_to_string(writer.root.join("local")).is_ok_and(|saved| saved == uri)
    });
    writer.spawn_daemon();
    writer.enable_listener();
    let version = writer.stat_json(&uri).unwrap()["version"].as_u64().unwrap();
    std::fs::write(writer.root.join("resume"), b"ready").unwrap();
    let output = successful(child.wait_with_output().unwrap(), "retry attachment");
    assert_eq!(writer.stat_json(&uri).unwrap()["version"], version);
    assert!(output
        .lines()
        .any(|line| line == format!("ATTACHMENT_URI={uri}")));
    let output = successful(
        publish_attachment(&writer, "clipboard-image.png"),
        "attach image",
    );
    let image_uri = output
        .lines()
        .find_map(|line| line.strip_prefix("ATTACHMENT_URI="))
        .unwrap();

    writer.kill();
    for (link, bytes) in [(&*uri, ATTACHMENT_FIXTURE), (image_uri, ATTACHMENT_IMAGE)] {
        let result = reader.run(&["vfs", "get", link, "--local"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, bytes);
    }
}

fn wait_for_body(node: &Node, uri: &str, body: &[u8]) {
    wait_until("content reaches peer", Duration::from_secs(20), || {
        node.stat_json(uri)
            .is_some_and(|stat| stat["sha256"] == sha256_hex(body))
    });
    let got = successful(node.run(&["vfs", "get", uri]), "vfs get");
    assert_eq!(got.as_bytes(), body);
}

fn wait_gone(node: &Node, uri: &str) {
    wait_until("tombstone reaches peer", Duration::from_secs(20), || {
        node.stat_json(uri).is_none()
    });
}

/// Two nodes of this build and one of the previous build sync both ways (#778).
#[test]
#[ignore = "N/N+1: needs REMUDA_COMPAT_PREVIOUS; run by CI jobs host-compat-n-plus-one and vfs-compat-pre-sqlite"]
fn n_plus_one_vfs_three_daemons_of_two_builds_sync() {
    let _serial = live_test_guard();
    if !previous_has_vfs_verb("put") {
        skip("N has no vfs");
        return;
    }
    let (a, old, c) = joined(Node::start(), Node::start_exe(previous()), Node::start());
    let (from_old, from_new) = (
        "remuda:///mixed/from-old.txt",
        "remuda:///mixed/from-new.txt",
    );

    put(&old, from_old, b"written by N");
    for node in [&a, &c] {
        wait_for_body(node, from_old, b"written by N");
    }
    put(&a, from_new, b"written by N+1");
    for node in [&old, &c] {
        wait_for_body(node, from_new, b"written by N+1");
    }

    // --min-copies counts the older node's copy through BlobStat.
    let said = put_min_copies(&a, "remuda:///mixed/three.txt", 3);
    assert!(said.contains("3 copies confirmed"), "{said}");

    // A newer write on the older node wins on both newer nodes.
    put(&old, from_new, b"rewritten by N");
    for node in [&a, &c] {
        wait_for_body(node, from_new, b"rewritten by N");
    }

    // N writes without a version vector: last write wins as before, and no
    // newer node reports a conflict for it.
    for node in [&a, &c] {
        assert_eq!(kept_conflicts(node), 0);
    }

    // Drain asks only peers that offer "take". CI's N is the PR base, so it
    // may have drain too: then it takes the copy; otherwise it is named and
    // drain exits 75 while its file is short.
    let body = body_moving(&[&a, &old, &c], 2, 1);
    put_one_copy(&c, "remuda:///mixed/leaving.txt", &body);
    let help = successful(old.run(&["vfs", "help"]), "vfs help on N");
    let old_takes = help
        .lines()
        .any(|line| line.trim_start().starts_with("drain "));
    let timeout = if old_takes { "30" } else { "3" };
    let drained = c.run(&["vfs", "drain", "--timeout", timeout]);
    let said = String::from_utf8_lossy(&drained.stderr);
    if old_takes {
        assert_eq!(drained.status.code(), Some(0), "{said}");
    } else {
        assert_eq!(drained.status.code(), Some(75), "{said}");
        assert!(said.contains("too old to take copies"), "{said}");
    }

    // Deletes cross in both directions.
    successful(c.run(&["vfs", "rm", from_old]), "rm on N+1");
    wait_gone(&old, from_old);
    successful(old.run(&["vfs", "rm", from_new]), "rm on N");
    for node in [&a, &c] {
        wait_gone(node, from_new);
    }
}

/// Whether N has index.db and `remuda reload`; skips the test if not.
/// Before index.db, N reads index.json; vfs-compat-pre-sqlite covers that.
fn previous_takes_a_vfs_reload() -> bool {
    if !previous_has_vfs_verb("export-index") {
        skip("N has no index.db");
        return false;
    }
    if !previous_help(&["help"]).contains("remuda reload ") {
        skip("N predates remuda reload (#793)");
        return false;
    }
    true
}

/// A writer puts files while its daemon reloads into N and back (#778): every
/// put that succeeded is in the index afterwards and reaches another node.
/// N may refuse the handoff (another handoff version); that is allowed.
#[test]
#[ignore = "N/N+1: needs REMUDA_COMPAT_PREVIOUS; run by CI job host-compat-n-plus-one"]
fn vfs_writes_survive_a_reload_to_the_older_build_and_back() {
    let _serial = live_test_guard();
    if !previous_takes_a_vfs_reload() {
        return;
    }
    let (a, b, _c) = three_nodes();
    let this = a.exe.clone();
    let old = previous();
    let stop = AtomicBool::new(false);
    let (written, refused, tried, reloads) = thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut written = Vec::new();
            let mut refused = Vec::new();
            let mut tried = 0;
            while !stop.load(Ordering::Relaxed) {
                let uri = format!("remuda:///reload/{tried}.txt");
                let args = ["vfs", "put", "-", &uri];
                // A CLI refuses a daemon of another build: while N serves,
                // N's own CLI writes.
                let puts: Vec<Output> = [&this, &old]
                    .iter()
                    .map(|exe| a.run_exe(exe, &args, Some(uri.as_bytes())))
                    .collect();
                if puts.iter().any(|put| put.status.success()) {
                    written.push(uri);
                } else {
                    let why: Vec<_> = puts
                        .iter()
                        .map(|put| String::from_utf8_lossy(&put.stderr).into_owned())
                        .collect();
                    refused.push(why.join(" | "));
                }
                tried += 1;
            }
            (written, refused, tried)
        });
        thread::sleep(Duration::from_millis(300));
        let mut reloads = Vec::new();
        for target in [old.clone(), this.clone()] {
            let out = a.run(&["reload", "--binary", &target.to_string_lossy()]);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            eprintln!(
                "reload to {}: {:?}\n{stdout}{stderr}",
                target.display(),
                out.status.code()
            );
            let moved = stdout.starts_with("reloaded: ");
            assert!(
                moved || stderr.contains(" speaks handoff version "),
                "reload to {}: {stdout}{stderr}",
                target.display()
            );
            reloads.push(moved);
            thread::sleep(Duration::from_millis(300));
        }
        stop.store(true, Ordering::Relaxed);
        let (written, refused, tried) = writer.join().unwrap();
        (written, refused, tried, reloads)
    });
    eprintln!(
        "{} of {tried} puts succeeded; reloads moved: {reloads:?}",
        written.len()
    );
    // A put may fail only while the daemon moves, or because N refuses an
    // index.db at a newer schema than it knows (the documented downgrade).
    let expected = [
        "is not this build",
        "needs the remuda daemon",
        "newer than this remuda",
    ];
    for why in &refused {
        assert!(
            expected.iter().any(|known| why.contains(known)),
            "unexpected put failure: {why}"
        );
    }
    assert!(!written.is_empty());
    let index = a.root.join("state/remuda/cluster/vfs/index.db");
    let check: String = rusqlite::Connection::open(index)
        .unwrap()
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    for uri in &written {
        let body = uri.as_bytes();
        assert_eq!(
            a.stat_json(uri).map(|stat| stat["sha256"].clone()),
            Some(serde_json::Value::from(sha256_hex(body))),
            "{uri} was acknowledged but is missing on the node that wrote it"
        );
        wait_for_body(&b, uri, body);
    }
    // The daemon serving now may not be `a`'s child: stop it by request.
    let _ = remuda::connection::local::request(
        &a.daemon_path(),
        &Request::Shutdown {
            requester_daemon_id: None,
            requester_session_id: None,
            requester_session_name: None,
            override_hosted: false,
            keep_sessions: false,
        },
    );
}

/// Rows in `index.db`'s conflicts table (design step 4); 0 before that step.
fn kept_conflicts(node: &Node) -> i64 {
    let index = node.root.join("state/remuda/cluster/vfs/index.db");
    rusqlite::Connection::open(index)
        .unwrap()
        .query_row("SELECT count(*) FROM conflicts", [], |row| row.get(0))
        .unwrap_or(0)
}

/// The documented downgrade from `index.db` to a build that reads only
/// `index.json`, and the upgrade back, keep every name on a lone node.
#[test]
#[ignore = "needs REMUDA_COMPAT_PREVIOUS from before index.db; run by CI job vfs-compat-pre-sqlite"]
fn pre_sqlite_downgrade_and_upgrade_again_keep_every_name() {
    let _serial = live_test_guard();
    // Only an N from before index.db reads index.json; export-index came with it.
    if !previous_has_vfs_verb("put") {
        skip("N has no vfs");
        return;
    }
    if previous_has_vfs_verb("export-index") {
        skip("N already has index.db");
        return;
    }
    let mut node = Node::start();
    let current = node.exe.clone();
    put(&node, "remuda:///gone.txt", b"deleted under N+1");
    put(&node, "remuda:///kept.txt", b"written by N+1");
    successful(node.run(&["vfs", "rm", "remuda:///gone.txt"]), "rm");
    successful(node.run(&["vfs", "export-index"]), "export-index");

    node.kill_daemon_only();
    node.exe = previous();
    node.spawn_daemon();
    let listed = successful(node.run(&["vfs", "ls"]), "ls on N");
    assert!(
        listed.contains("kept.txt") && !listed.contains("gone.txt"),
        "{listed}"
    );
    put(
        &node,
        "remuda:///later.txt",
        b"written by N after the downgrade",
    );

    node.kill_daemon_only();
    node.exe = current;
    node.spawn_daemon();
    let listed = successful(node.run(&["vfs", "ls"]), "ls on N+1");
    assert!(
        listed.contains("kept.txt") && listed.contains("later.txt") && !listed.contains("gone.txt"),
        "{listed}"
    );
}

/// A previous build that knows fewer schema steps refuses a newer `index.db`
/// with one clear line, and touches nothing.
#[test]
#[ignore = "needs REMUDA_COMPAT_PREVIOUS from a build with index.db; run by CI job host-compat-n-plus-one"]
fn older_build_refuses_a_newer_index_db_cleanly() {
    let _serial = live_test_guard();
    if !previous_has_vfs_verb("export-index") {
        skip("N has no index.db");
        return;
    }
    let mut node = Node::start();
    put(&node, "remuda:///kept.txt", b"kept");
    node.kill_daemon_only();
    // As if a much later build had added schema steps.
    let index = node.root.join("state/remuda/cluster/vfs/index.db");
    rusqlite::Connection::open(&index)
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    node.exe = previous();
    node.spawn_daemon();
    let output = node.run(&["vfs", "ls"]);
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("newer than this remuda") && text.contains("upgrade remuda"),
        "{text}"
    );
    let version: i64 = rusqlite::Connection::open(&index)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 99);
}

/// `remuda vfs index-downgrade` steps index.db back so the previous build
/// (one or more schema steps behind) reads it; the upgrade after that keeps
/// it all.
#[test]
#[ignore = "needs REMUDA_COMPAT_PREVIOUS from a build with index.db; run by CI job host-compat-n-plus-one"]
fn older_build_reads_the_index_after_index_downgrade() {
    let _serial = live_test_guard();
    if !previous_has_vfs_verb("export-index") {
        skip("N has no index.db");
        return;
    }
    let mut node = Node::start();
    let current = node.exe.clone();
    put(&node, "remuda:///kept.txt", b"kept");
    let plan = successful(node.run(&["vfs", "index-downgrade", "1"]), "dry run");
    assert!(
        plan.contains("undo schema steps") && plan.contains("2 (change-cursors)"),
        "{plan}"
    );
    let done = successful(
        node.run(&["vfs", "index-downgrade", "1", "--yes"]),
        "index-downgrade",
    );
    assert!(done.contains("index.db is now at schema 1 (was "), "{done}");
    // This daemon no longer touches the index, so it cannot upgrade it again.
    let refused = node.run(&["vfs", "ls"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("stepped back"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    node.kill_daemon_only();
    node.exe = previous();
    node.spawn_daemon();
    let listed = successful(node.run(&["vfs", "ls"]), "ls on N");
    assert!(listed.contains("kept.txt"), "{listed}");
    put(&node, "remuda:///from-n.txt", b"written by N");

    node.kill_daemon_only();
    node.exe = current;
    node.spawn_daemon();
    let listed = successful(node.run(&["vfs", "ls"]), "ls on N+1");
    assert!(
        listed.contains("kept.txt") && listed.contains("from-n.txt"),
        "{listed}"
    );
}

#[test]
fn publish_uploads_a_tree_and_marks_it_complete_last() {
    let _serial = live_test_guard();
    let (a, b, _c) = three_nodes();
    let root = std::env::temp_dir().join(format!("vfs-publish-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("index.html"), b"<h1>q3</h1>").unwrap();
    std::fs::write(root.join("sub/style.css"), b"h1{color:red}").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", root.join("secret")).unwrap();

    // Dry run writes nothing at all.
    let dry = successful(
        a.run(&[
            "vfs",
            "publish",
            root.to_str().unwrap(),
            "remuda:///design",
            "--release",
            "v1",
            "--dry-run",
        ]),
        "publish --dry-run",
    );
    assert!(dry.contains("Would publish 2 files"), "{dry}");
    assert!(
        dry.contains("skipped (not a regular file): secret"),
        "{dry}"
    );
    let empty = a.stat_json("remuda:///design/v1/index.html");
    assert!(empty.is_none(), "a dry run must not write");

    let published = successful(
        a.run(&[
            "vfs",
            "publish",
            root.to_str().unwrap(),
            "remuda:///design",
            "--release",
            "v1",
            "--pointer",
        ]),
        "publish v1",
    );
    assert!(published.contains("Published 2 files"), "{published}");
    assert!(published.contains("as v1"), "{published}");

    // Every file landed, and the marker was written after them.
    assert!(a.stat_json("remuda:///design/v1/index.html").is_some());
    assert!(a.stat_json("remuda:///design/v1/sub/style.css").is_some());
    let marker = successful(
        a.run(&["vfs", "get", "remuda:///design/v1/COMPLETE"]),
        "get COMPLETE",
    );
    assert!(marker.contains("release v1"), "{marker}");
    assert!(marker.contains("files 2"), "{marker}");
    let pointer = successful(
        a.run(&["vfs", "get", "remuda:///design/CURRENT"]),
        "get CURRENT",
    );
    assert_eq!(pointer, "v1");

    // A reader on another node can fetch the tree.
    wait_until("b sees the release", Duration::from_secs(20), || {
        b.stat_json("remuda:///design/v1/COMPLETE").is_some()
    });
    let page = successful(
        b.run(&["vfs", "get", "remuda:///design/v1/index.html"]),
        "get on b",
    );
    assert_eq!(page, "<h1>q3</h1>");

    // A published release is not overwritten; a new name is required.
    let again = a.run(&[
        "vfs",
        "publish",
        root.to_str().unwrap(),
        "remuda:///design",
        "--release",
        "v1",
    ]);
    assert!(!again.status.success(), "a second v1 must be refused");
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("already has files"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );

    // v2 can take the pointer.
    let v2 = successful(
        a.run(&[
            "vfs",
            "publish",
            root.to_str().unwrap(),
            "remuda:///design",
            "--release",
            "v2",
            "--pointer",
        ]),
        "publish v2",
    );
    assert!(v2.contains("Published 2 files"), "{v2}");
    assert_eq!(
        successful(
            a.run(&["vfs", "get", "remuda:///design/CURRENT"]),
            "get CURRENT again"
        ),
        "v2"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// One `GET` on a fresh connection; the bridge always closes after one.
fn http_get(addr: SocketAddr, target: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn a_viewer_node_renders_a_cluster_page_for_a_browser() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    let page =
        b"<!doctype html><title>design</title><link rel=stylesheet href=site.css><h1>q3</h1>";
    // One copy: the writer keeps its own, so at least one node has no blob and
    // the bridge has to ask a peer for it.
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///design/index.html",
                "--replicas",
                "1",
            ],
            Some(page),
        ),
        "put the page",
    );
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///design/site.css",
                "--replicas",
                "1",
            ],
            Some(b"h1{color:red}"),
        ),
        "put the stylesheet",
    );
    let sha = a.stat_json("remuda:///design/index.html").unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();

    let viewer = match (b.has_blob(&sha), c.has_blob(&sha)) {
        (false, _) => &b,
        (true, false) => &c,
        (true, true) => panic!("replicas 1 still landed a copy on both non-writers"),
    };

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let mut command = Command::new(&viewer.exe);
    command.args([
        "-s",
        &viewer.name,
        "vfs",
        "serve",
        "--addr",
        &addr.to_string(),
        "--root",
        "design",
    ]);
    viewer.env(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_err() {
        assert!(Instant::now() < deadline, "the bridge did not listen");
        thread::sleep(Duration::from_millis(20));
    }

    let html = http_get(addr, "/index.html");
    assert!(html.starts_with("HTTP/1.1 200 OK\r\n"), "{html}");
    assert!(html.contains("Content-Security-Policy: sandbox;"), "{html}");
    assert!(
        html.contains("Content-Type: text/html; charset=utf-8"),
        "{html}"
    );
    assert!(html.ends_with(std::str::from_utf8(page).unwrap()), "{html}");

    let css = http_get(addr, "/site.css");
    assert!(css.starts_with("HTTP/1.1 200 OK\r\n"), "{css}");
    // The policy rides on every answer, so no stored type can be opened as an
    // unpoliced document.
    assert!(css.contains("Content-Security-Policy: sandbox;"), "{css}");
    assert!(css.ends_with("h1{color:red}"), "{css}");

    let listing = http_get(addr, "/");
    assert!(listing.contains("index.html"), "{listing}");
    assert!(listing.contains("site.css"), "{listing}");

    for target in ["/../secret.txt", "/index.html%00", "/nope.html"] {
        let refused = http_get(addr, target);
        assert!(
            refused.starts_with("HTTP/1.1 404") || refused.starts_with("HTTP/1.1 400"),
            "{target}: {refused}"
        );
    }

    let _ = child.kill();
    let _ = child.wait();

    // A non-loopback bind is refused without an explicit opt-in.
    let refused = b.run(&["vfs", "serve", "--addr", "0.0.0.0:0"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--allow-remote"));
}

/// A loaded runner can miss the custody answer once. Release is safe to rerun,
/// and "kept because a node did not confirm" is the documented transient.
fn release_until_released(node: &Node, extra: &[&str]) -> String {
    let mut last = String::new();
    for _ in 0..10 {
        let mut args = vec!["vfs", "release"];
        args.extend_from_slice(extra);
        let attempt = node.run(&args);
        last = String::from_utf8_lossy(&attempt.stdout).to_string()
            + &String::from_utf8_lossy(&attempt.stderr);
        if attempt.status.success() && last.contains("Released 1 copy") {
            return last;
        }
        thread::sleep(Duration::from_millis(500));
    }
    last
}

#[test]
fn a_reader_can_release_copies_it_fetched_and_keeps_what_matters() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///design/read-only.html",
                "--replicas",
                "1",
            ],
            Some(b"<h1>view</h1>"),
        ),
        "put the page",
    );
    let sha = a.stat_json("remuda:///design/read-only.html").unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    // The viewer must be a node placement does not name, or release would be
    // right to keep its copy and this test would prove nothing.
    let stat = successful(
        a.run(&["vfs", "stat", "remuda:///design/read-only.html"]),
        "stat",
    );
    let placed = stat
        .lines()
        .find(|line| line.starts_with("placed on "))
        .unwrap_or_else(|| panic!("no placement line in {stat}"));
    let label =
        |node: &Node| remuda::cluster::membership::addressing::node_label(&node.fingerprint());
    let viewer = [&b, &c]
        .into_iter()
        .find(|node| !placed.contains(&label(node)))
        .unwrap_or_else(|| panic!("no node outside placement: {stat}"));
    assert!(
        !viewer.has_blob(&sha),
        "the viewer should not hold a copy yet"
    );

    // Wait for the node placement names to take its own copy, so "unconfirmed"
    // below means a real disagreement rather than a repair pass that has not
    // run yet.
    let owner = [&a, &b, &c]
        .into_iter()
        .find(|node| placed.contains(&label(node)))
        .unwrap_or_else(|| panic!("no placement node among the three: {stat}"));
    wait_until(
        "the placement node fetches its copy",
        Duration::from_secs(20),
        || owner.has_blob(&sha),
    );

    // Reading pulls the blob onto a node that is not placed on it.
    successful(
        viewer.run(&["vfs", "get", "remuda:///design/read-only.html"]),
        "get on the viewer",
    );
    assert!(
        viewer.has_blob(&sha),
        "a read leaves its copy behind (issue #887)"
    );

    // Today nothing releases it: a full sync pass trims only repair stand-ins.
    let synced = successful(viewer.run(&["vfs", "sync"]), "sync on the viewer");
    assert!(synced.contains("trimmed 0"), "{synced}");
    assert!(
        viewer.has_blob(&sha),
        "sync alone does not release a read copy"
    );

    // `--older-than` keeps a copy that was just fetched.
    let kept = successful(
        viewer.run(&["vfs", "release", "--older-than", "3600"]),
        "release with a grace",
    );
    assert!(kept.contains("too new 1"), "{kept}");
    assert!(viewer.has_blob(&sha), "--older-than kept a fresh copy");

    // The explicit release does, but only after the placement nodes confirm.
    let released = release_until_released(viewer, &[]);
    assert!(released.contains("Released 1 copy"), "{released}");
    assert!(
        !viewer.has_blob(&sha),
        "release removes a copy nobody needs here"
    );

    // The writer never releases its own copy, and says why.
    let kept_by_writer = successful(a.run(&["vfs", "release"]), "release on the writer");
    assert!(
        kept_by_writer.contains("written here 1"),
        "{kept_by_writer}"
    );
    assert!(a.has_blob(&sha), "the writer keeps its own copy");
}

#[test]
fn a_resolved_copy_is_kept_until_release_asks_for_it() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    successful(
        a.run_with_stdin(
            &[
                "vfs",
                "put",
                "-",
                "remuda:///pinned.html",
                "--replicas",
                "1",
            ],
            Some(b"<h1>pinned</h1>"),
        ),
        "put the page",
    );
    let sha = a.stat_json("remuda:///pinned.html").unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let stat = successful(a.run(&["vfs", "stat", "remuda:///pinned.html"]), "stat");
    let placed = stat
        .lines()
        .find(|line| line.starts_with("placed on "))
        .unwrap_or_else(|| panic!("no placement line in {stat}"));
    let label =
        |node: &Node| remuda::cluster::membership::addressing::node_label(&node.fingerprint());
    let viewer = [&b, &c]
        .into_iter()
        .find(|node| !placed.contains(&label(node)))
        .unwrap_or_else(|| panic!("no node outside placement: {stat}"));

    // `resolve` hands a tool a path, so the copy is pinned.
    successful(
        viewer.run(&["vfs", "resolve", "remuda:///pinned.html"]),
        "resolve",
    );
    let pinned = successful(viewer.run(&["vfs", "release"]), "release a pinned copy");
    assert!(pinned.contains("resolved 1"), "{pinned}");
    assert!(viewer.has_blob(&sha), "a pinned copy stays");

    // A dry run must change nothing: not the blob, and not the pin either.
    let dry = successful(
        viewer.run(&["vfs", "release", "--dry-run", "--include-resolved"]),
        "dry-run over a pinned copy",
    );
    assert!(dry.contains("Would release 1 copy"), "{dry}");
    assert!(viewer.has_blob(&sha), "a dry run deletes nothing");
    let still_pinned = successful(viewer.run(&["vfs", "release"]), "release after a dry run");
    assert!(still_pinned.contains("resolved 1"), "{still_pinned}");

    // Only an explicit request gives it back.
    let given_back = release_until_released(viewer, &["--include-resolved"]);
    assert!(given_back.contains("Released 1 copy"), "{given_back}");
    assert!(!viewer.has_blob(&sha), "the pin was released on request");
}

#[test]
fn release_keeps_the_only_copy_when_every_peer_is_down() {
    let _serial = live_test_guard();
    let (a, b, c) = three_nodes();
    successful(
        a.run_with_stdin(
            &["vfs", "put", "-", "remuda:///only.html", "--replicas", "1"],
            Some(b"only"),
        ),
        "put the page",
    );
    let sha = a.stat_json("remuda:///only.html").unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    // Fetch on a node that does not hold it, then take every other node away:
    // the reader is suddenly the only place the bytes exist.
    let viewer = [&b, &c]
        .into_iter()
        .find(|node| !node.has_blob(&sha))
        .expect("one non-writer lacks the copy");
    successful(viewer.run(&["vfs", "get", "remuda:///only.html"]), "get");
    for peer in [&a, if std::ptr::eq(viewer, &b) { &c } else { &b }] {
        peer.kill_daemon_only();
    }
    // Placement counts a peer as gone only after the down grace (600 ms here),
    // so wait for the viewer to become the only node placement could name.
    thread::sleep(Duration::from_millis(1200));
    let refused = successful(viewer.run(&["vfs", "release"]), "release with peers down");
    // The reason depends on how fast the dead peers are counted as gone: this
    // node can be the only placement, or a node that should hold a copy may
    // simply not answer. Both keep the blob, which is the property under test.
    assert!(refused.contains("Nothing to release"), "{refused}");
    assert!(
        refused.contains("placed here 1")
            || refused.contains("only copy 1")
            || refused.contains("unconfirmed 1"),
        "{refused}"
    );
    assert!(viewer.has_blob(&sha), "release keeps the only copy");
}
