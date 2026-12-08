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
        std::env::temp_dir().join(format!("remuda-component-inventory-{}", std::process::id())),
    );
    fs::create_dir(&root.0).unwrap();
    let cli = root.0.join("remuda");
    fs::copy(env!("CARGO_BIN_EXE_remuda"), &cli).unwrap();

    curl_fixture(&root.0);

    let data = root.0.join("data");
    app_fixture(&root.0, &data);

    let sample = data.join("remuda/mods/sample");
    fs::create_dir_all(&sample).unwrap();
    let manifest = |name: &str, version: &str| {
        format!("name = \"{name}\"\nversion = \"{version}\"\napi = \"remuda-lua-v1\"\nentry = \"packages/{name}/init.lua\"\n")
    };
    fs::write(sample.join("extension.toml"), manifest("sample", "1.2.0")).unwrap();
    fs::write(
        sample.join("source"),
        "https://github.com/example/sample.git\nref=topic/docs\n",
    )
    .unwrap();
    fs::write(root.0.join("sample.toml"), manifest("sample", "1.3.0")).unwrap();
    fs::write(root.0.join("butler.toml"), manifest("butler", "0.7.0")).unwrap();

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

    let apps = run(&["app"]);
    assert!(
        apps.lines().next().unwrap().contains("LATEST STABLE")
            && apps.lines().next().unwrap().contains("LATEST NIGHTLY"),
        "{apps}"
    );
    let tui = apps.lines().find(|line| line.starts_with("tui ")).unwrap();
    assert!(tui.contains("installed") && tui.contains("1.0.0"), "{apps}");
    if cfg!(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "android", target_arch = "aarch64")
    )) {
        assert_eq!(
            tui.split_whitespace().collect::<Vec<_>>(),
            [
                "tui",
                "installed",
                "1.0.0",
                "1.5.0",
                "2.0.0-nightly.20261208140000.abcdef0",
                "nightly"
            ],
            "{apps}"
        );
        assert_eq!(
            fs::read_to_string(root.0.join("tui-fetches")).unwrap(),
            "fetched\n"
        );
    }
    let mods = run(&["mod"]);
    let butler = mods
        .lines()
        .find(|line| line.starts_with("butler "))
        .unwrap();
    assert!(
        butler.contains("not installed") && butler.contains("0.7.0"),
        "{mods}"
    );
    let sample = mods
        .lines()
        .find(|line| line.starts_with("sample "))
        .unwrap();
    assert!(
        sample.contains("1.2.0") && sample.contains("1.3.0"),
        "{mods}"
    );
    assert!(sample.contains("example/sample@topic/docs"), "{mods}");

    fs::remove_file(root.0.join("sample.toml")).unwrap();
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
    assert!(!root.0.join("run").exists());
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
    */repos/warmblood-kr/remuda-butler/contents/extension.toml) cat "$FIXTURE/butler.toml" ;;
    */repos/example/sample/contents/extension.toml?ref=topic%2Fdocs) cat "$FIXTURE/sample.toml" ;;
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
