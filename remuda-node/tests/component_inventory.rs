//! Bare app and mod inventory commands are read-only and work without a daemon.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn bare_inventory_reports_installed_and_upstream_versions_without_starting_node() {
    let root = Scratch(
        if cfg!(target_os = "macos") {
            PathBuf::from("/private/tmp")
        } else {
            std::env::temp_dir()
        }
        .join(format!("rm-components-{}", std::process::id())),
    );
    fs::create_dir(&root.0).unwrap();
    let cli = root.0.join("remuda");
    fs::copy(env!("CARGO_BIN_EXE_remuda"), &cli).unwrap();

    curl_fixture(&root.0);

    let data = root.0.join("data");
    app_fixture(&root.0, &data);

    mod_fixture(&root.0, &data);
    butler_release_fixture(&root.0);

    let run = |args: &[&str]| {
        let output = Command::new(&cli)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", root.0.display()))
            .env("FIXTURE", &root.0)
            .env("HOME", &root.0)
            .env("XDG_DATA_HOME", &data)
            .env("REMUDA_RUNTIME_DIR", root.0.join("run"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    assert_app_inventory(&root.0, &run(&["app"]));
    let mods = run(&["mod"]);
    let butler = mods
        .lines()
        .find(|line| line.starts_with("butler "))
        .unwrap();
    assert!(
        butler.contains("installable") && butler.contains("0.7.0"),
        "{mods}"
    );
    let sample = mods
        .lines()
        .find(|line| line.starts_with("sample "))
        .unwrap();
    assert!(
        sample.matches("1.2.0").count() == 2 && sample.contains("upgrade available"),
        "{mods}"
    );
    assert!(sample.contains("example/sample@topic/docs"), "{mods}");

    let overview = run(&["upgrade", "--list"]);
    assert!(
        overview.lines().any(|line| line.starts_with("cli ")),
        "{overview}"
    );
    if remuda::distribution::cli_release_supported() {
        assert!(
            overview
                .lines()
                .any(|line| line.starts_with("cli ") && line.contains("9.0.0")),
            "{overview}"
        );
    }
    assert!(
        overview.contains("app tui") && overview.contains("mod butler"),
        "{overview}"
    );
    assert!(
        overview
            .lines()
            .any(|line| line.starts_with("mod sample ") && line.contains("upgrade available")),
        "{overview}"
    );
    assert_update_status_without_daemon(run);
    assert_eq!(
        run(&["mod", "update", "--help"]),
        run(&["mod", "upgrade", "--help"])
    );
    assert!(run(&["mod", "upgrade", "--help"]).contains("remuda mod upgrade"));
    fs::write(
        data.join("remuda/mods/sample/source"),
        format!(
            "https://github.com/example/sample.git\nref=topic/docs\ncommit={}\n",
            "d".repeat(40)
        ),
    )
    .unwrap();
    let current = run(&["mod"]);
    assert!(
        current
            .lines()
            .any(|line| line.starts_with("sample ") && line.contains("current")),
        "{current}"
    );

    assert_offline_mod_inventory(&root.0, run);
    assert!(!root.0.join("run").exists());
    assert_companion_probe(&root.0, run);
    assert_update_status_with_older_daemon(&root.0, run);
}

fn assert_offline_mod_inventory(root: &Path, run: impl Fn(&[&str]) -> String) {
    fs::remove_file(root.join("sample.toml")).unwrap();
    let offline = run(&["mod"]);
    let sample = offline
        .lines()
        .find(|line| line.starts_with("sample "))
        .unwrap();
    assert!(
        sample.contains("1.2.0") && sample.contains("unavailable"),
        "{offline}"
    );
    assert!(run(&["mod", "list", "--format", "json"]).contains("\"name\":\"sample\""));
}

fn assert_update_status_without_daemon(run: impl Fn(&[&str]) -> String) {
    let report: remuda::workspace::onboarding::UpdateStatus =
        serde_json::from_str(&run(&["upgrade", "--status-json"])).unwrap();
    assert_eq!(report.server, "default");
    assert_eq!(report.running_daemon, "Installed, not running");
    assert!(report.activation.is_none());
    assert_eq!(
        report.installed_daemon.as_deref(),
        Some(remuda::distribution::BUILD_VERSION)
    );
    let daemon = report
        .components
        .iter()
        .find(|row| row.component == "daemon")
        .unwrap();
    assert_eq!(daemon.source, "stable");
    assert!(report
        .components
        .iter()
        .any(|row| row.component == "app tui" && row.source == "nightly"));
}

fn assert_companion_probe(root: &Path, run: impl Fn(&[&str]) -> String) {
    let daemon = root.join("remuda-daemon");
    fs::copy(env!("CARGO_BIN_EXE_remuda-daemon"), &daemon).unwrap();
    assert!(run(&["upgrade", "--status"]).contains("Daemon state: Installed, not running"));
    let status: remuda::workspace::onboarding::UpdateStatus =
        serde_json::from_str(&run(&["upgrade", "--status-json"])).unwrap();
    assert_eq!(
        status.installed_daemon.as_deref(),
        Some(remuda::distribution::BUILD_VERSION)
    );
    fs::remove_file(&daemon).unwrap();

    for body in ["echo refused >&2; exit 1", "sleep 10"] {
        fs::write(&daemon, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&daemon, fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        let status: remuda::workspace::onboarding::UpdateStatus =
            serde_json::from_str(&run(&["upgrade", "--status-json"])).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
        assert!(status.installed_daemon.is_none());
        assert!(status
            .components
            .iter()
            .any(|row| row.component == "daemon" && row.status == "installation unavailable"));
    }
    fs::remove_file(&daemon).unwrap();
    assert!(!root.join("run").exists());
}

fn assert_update_status_with_older_daemon(root: &Path, run: impl Fn(&[&str]) -> String) {
    use std::io::{BufRead, Write};
    let socket = remuda::daemon::socket_path_in(&root.join("run"), "default");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let old_node = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut request = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut request)
            .unwrap();
        assert_eq!(request.trim(), "\"Version\"");
        writeln!(stream, "{{\"Value\":\"0.0.1+old-fixture\"}}").unwrap();
    });
    let mixed: remuda::workspace::onboarding::UpdateStatus =
        serde_json::from_str(&run(&["upgrade", "--status-json"])).unwrap();
    old_node.join().unwrap();
    assert_eq!(mixed.running_daemon, "0.0.1+old-fixture");
    assert!(mixed.activation.unwrap().contains("pending"));
    assert!(mixed
        .components
        .iter()
        .any(|row| row.component == "mod sample"
            && row.status == "unavailable"
            && row.upgrade_args().is_none()));
}

fn assert_app_inventory(root: &Path, apps: &str) {
    assert!(
        apps.lines().next().unwrap().contains("LATEST STABLE")
            && apps.lines().next().unwrap().contains("LATEST NIGHTLY"),
        "{apps}"
    );
    let tui = apps.lines().find(|line| line.starts_with("tui ")).unwrap();
    assert!(tui.contains("1.0.0"), "{apps}");
    if cfg!(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "android", target_arch = "aarch64")
    )) {
        assert_eq!(
            tui.split_whitespace().collect::<Vec<_>>(),
            [
                "tui",
                "upgrade",
                "available",
                "1.0.0",
                "1.5.0",
                "2.0.0-nightly.20261208140000.abcdef0",
                "nightly"
            ],
            "{apps}"
        );
        assert_eq!(
            fs::read_to_string(root.join("tui-fetches")).unwrap(),
            "fetched\n"
        );
    }
}

fn mod_fixture(root: &Path, data: &Path) {
    let sample = data.join("remuda/mods/sample");
    fs::create_dir_all(&sample).unwrap();
    let manifest = |name: &str, version: &str| {
        format!("name = \"{name}\"\nversion = \"{version}\"\napi = \"remuda-lua-v1\"\nentry = \"packages/{name}/init.lua\"\n")
    };
    fs::write(sample.join("extension.toml"), manifest("sample", "1.2.0")).unwrap();
    fs::write(
        sample.join("source"),
        format!(
            "https://github.com/example/sample.git\nref=topic/docs\ncommit={}\n",
            "c".repeat(40)
        ),
    )
    .unwrap();
    fs::write(root.join("sample.toml"), manifest("sample", "1.2.0")).unwrap();
}

fn butler_release_fixture(root: &Path) {
    let release = serde_json::json!({
        "tag_name": "butler-v0.7.0",
        "target_commitish": "b".repeat(40),
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": "remuda-butler-0.7.0.tar.gz",
            "state": "uploaded",
            "size": 1024,
            "digest": format!("sha256:{}", "a".repeat(64)),
        }],
    });
    fs::write(root.join("butler-release.json"), release.to_string()).unwrap();
}

fn curl_fixture(root: &Path) {
    let curl = root.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
for url do :; done
case "$url" in
    */browser-latest.json) printf '%s\n' '{"schema":1}' ;;
    */tui-latest.json) printf "%s\n" fetched >> "$FIXTURE/tui-fetches"; cat "$FIXTURE/tui.json" ;;
    */remuda/latest.json) printf '%s\n' '{"stable":"9.0.0"}' ;;
    */repos/warmblood-kr/remuda-butler/releases/latest) cat "$FIXTURE/butler-release.json" ;;
    */repos/example/sample/commits/topic%2Fdocs) printf '%s\n' dddddddddddddddddddddddddddddddddddddddd ;;
    */repos/example/sample/contents/extension.toml?ref=dddddddddddddddddddddddddddddddddddddddd) cat "$FIXTURE/sample.toml" ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
}

fn app_fixture(root: &Path, data: &Path) {
    let store = data.join("remuda/apps/tui");
    fs::create_dir_all(store.join("builds/build-1.0.0+fixture")).unwrap();
    fs::write(
        store.join("tui-selection.json"),
        serde_json::json!({"active":{
            "version":"1.0.0", "build":"1.0.0+fixture",
            "sha256":"a".repeat(64), "channel":"nightly"
        }})
        .to_string(),
    )
    .unwrap();
    fs::write(
        store.join("builds/build-1.0.0+fixture/remuda-tui"),
        b"test binary",
    )
    .unwrap();
    let stable = serde_json::json!({
        "version":"1.5.0",
        "build":"1.5.0+fixture",
        "sha256":"c".repeat(64)
    });
    let nightly = serde_json::json!({
        "version":"2.0.0-nightly.20261208140000.abcdef0",
        "build":"2.0.0-nightly.20261208140000.abcdef0+fixture",
        "sha256":"b".repeat(64)
    });
    fs::write(
        root.join("tui.json"),
        serde_json::json!({"schema":1,"stable":{
            "aarch64-apple-darwin":stable, "x86_64-unknown-linux-gnu":stable,
            "aarch64-linux-android":stable
        },"nightly":{
            "aarch64-apple-darwin":nightly, "x86_64-unknown-linux-gnu":nightly,
            "aarch64-linux-android":nightly
        }})
        .to_string(),
    )
    .unwrap();
}
