//! The Lua runtime: what it can reach, and what it does when refused.

use remuda::{client, daemon, script};
use remuda_core::protocol::{Request, Response};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "daemon_support/spawn.rs"]
mod spawn;

const PATIENCE: Duration = Duration::from_secs(10);

/// A directory of our own, short enough for `sun_path` (~108 bytes).
fn scratch(tag: &str) -> PathBuf {
    let root = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = root.join(format!("remuda-s{}-{tag}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Start a daemon and return once it actually answers, not once it was spawned.
fn daemon_at(path: &Path, dir: &Path) -> spawn::Daemon {
    debug_assert_eq!(path, daemon::socket_path_in(dir, "s"));
    let mut command = spawn::base_command(dir);
    command.env("REMUDA_SUPPRESS_DEPRECATIONS", "1");
    spawn::spawn_and_wait(command, dir)
}

#[test]
fn new_returns_name_then_instance_through_the_session_wrapper() {
    let dir = scratch("new-instance-return");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let missing_command = format!("remuda-no-such-command-{}", std::process::id());
    let source = format!(
        r#"
        local legacy_name = remuda.new("legacy-return", {{}})
        assert(legacy_name == "legacy-return", "single assignment must still receive the name")

        local name, instance_id = remuda.session.new("session-return", {{}})
        assert(name == "session-return", "session.new must return the name first")
        assert(type(instance_id) == "string" and #instance_id > 0,
          "session.new must return the spawned instance id second")
        local found = false
        for _, row in ipairs(remuda.session.list()) do
          if row.name == name and row.instance_id == instance_id then found = true end
        end
        assert(found, "returned identity must match the created session")

        local ok, failure, leaked_id = pcall(function()
          return remuda.session.new("failed-return", {{{missing_command:?}}})
        end)
        assert(not ok,
          "a failed launch must remain an error: " .. tostring(failure))
        assert(leaked_id == nil, "a failed launch must not return an instance id")
        "#
    );
    script::run_source(&path, "=new-instance-return", &source).expect("new return contract");
}

fn new_with_instance(path: &Path, name: &str, command: Vec<String>) -> std::io::Result<Response> {
    client::request(
        path,
        &Request::NewWithInstance {
            name: Some(name.into()),
            command,
            size: remuda_core::Size::new(80, 24),
            cwd: None,
            env: None,
            remote_input_disabled: false,
        },
    )
}

/// `None` when `name` is not listed; otherwise the row's instance id.
fn listed_instance(path: &Path, name: &str) -> Option<Option<String>> {
    match client::request(path, &Request::List).expect("list") {
        Response::Sessions(rows) => rows
            .into_iter()
            .find(|row| row.name == name)
            .map(|row| row.instance_id),
        other => panic!("list answered {other:?}"),
    }
}

#[test]
fn session_list_exposes_bounded_program_status() {
    let dir = scratch("program-status-list");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let command: Vec<String> = if cfg!(windows) {
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            "[Console]::Write([string]::Concat([char]27, ']7501;state=working:app=codex:title=UmV2aWV3IE9TQyB0YXNr:msg=c2VjcmV0', [char]7)); Start-Sleep -Seconds 5".into(),
        ]
    } else {
        vec![
            "sh".into(),
            "-c".into(),
            "printf '\\033]7501;state=working:app=codex:title=UmV2aWV3IE9TQyB0YXNr:msg=c2VjcmV0\\033\\\\'; sleep 5".into(),
        ]
    };
    let response = new_with_instance(&path, "status", command).expect("new status session");
    assert!(
        matches!(response, Response::SessionStarted { .. }),
        "{response:?}"
    );
    let deadline = Instant::now() + PATIENCE;
    loop {
        let Response::Sessions(rows) = client::request(&path, &Request::List).expect("list") else {
            panic!("list did not return sessions");
        };
        if rows
            .iter()
            .any(|row| row.name == "status" && row.program_status.is_some())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no OS terminal program status: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let source = include_str!("fixtures/script/session_list_exposes_bounded_program_status.lua");
    script::run_source(&path, "=program-status-list", source).expect("program status in list");
}

#[test]
fn new_refuses_a_taken_name_without_an_instance_id() {
    let dir = scratch("new-instance-taken");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let source =
        include_str!("fixtures/script/new_refuses_a_taken_name_without_an_instance_id.lua");
    script::run_source(&path, "=new-instance-taken", source).expect("collision contract");
}

#[test]
fn new_returns_its_own_launch_when_the_name_is_replaced_right_after() {
    let dir = scratch("new-instance-swap");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let short_lived: Vec<String> = if cfg!(windows) {
        vec!["cmd.exe".into(), "/c".into(), "exit 0".into()]
    } else {
        vec!["sh".into(), "-c".into(), "exit 0".into()]
    };
    let first = match new_with_instance(&path, "swap", short_lived).expect("first new") {
        Response::SessionStarted { name, instance_id } if name == "swap" => instance_id,
        other => panic!("first new answered {other:?}"),
    };
    // `List` reaps the exited launch; the name is free once it is gone.
    let deadline = Instant::now() + PATIENCE;
    while listed_instance(&path, "swap").is_some() {
        assert!(
            Instant::now() < deadline,
            "the short-lived launch never exited"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let second = match new_with_instance(&path, "swap", Vec::new()).expect("second new") {
        Response::SessionStarted { name, instance_id } if name == "swap" => instance_id,
        other => panic!("second new answered {other:?}"),
    };
    assert_ne!(first, second, "each launch reports its own instance id");
    assert_eq!(listed_instance(&path, "swap"), Some(Some(second)));
}

#[test]
fn new_registers_the_launch_when_its_reply_cannot_be_delivered() {
    use std::io::Write;

    let dir = scratch("new-instance-hangup");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    {
        let mut stream = remuda::connection::ipc::connect(&path).expect("connect");
        let mut line = serde_json::to_string(&Request::NewWithInstance {
            name: Some("orphan".into()),
            command: Vec::new(),
            size: remuda_core::Size::new(80, 24),
            cwd: None,
            env: None,
            remote_input_disabled: false,
        })
        .expect("encode");
        line.push('\n');
        stream.write_all(line.as_bytes()).expect("send");
        stream.flush().expect("flush");
    } // Hung up before the reply.
    let deadline = Instant::now() + PATIENCE;
    while listed_instance(&path, "orphan").is_none() {
        assert!(Instant::now() < deadline, "the launch was never registered");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(
            new_with_instance(&path, "after-orphan", Vec::new()),
            Ok(Response::SessionStarted { .. })
        ),
        "the daemon keeps serving after a lost reply"
    );
}

#[test]
fn deprecated_flat_session_alias_warns_once_per_process() {
    let dir = scratch("deprecation-once");
    let path = daemon::socket_path_in(&dir, "s");
    let mut command = spawn::base_command(&dir);
    command
        .env_remove("REMUDA_SUPPRESS_DEPRECATIONS")
        .stderr(std::process::Stdio::piped());
    let mut daemon = spawn::spawn_and_wait(command, &dir);

    script::run_source(&path, "=deprecation-once", "remuda.ls(); remuda.ls()")
        .expect("deprecated aliases should remain callable");
    let _ = daemon.0.kill();
    let _ = daemon.0.wait();
    let mut stderr = String::new();
    daemon
        .0
        .stderr
        .take()
        .expect("stderr is piped")
        .read_to_string(&mut stderr)
        .expect("read daemon stderr");

    let notice = "deprecated: remuda.ls; use remuda.session.list";
    assert_eq!(
        stderr.lines().filter(|line| *line == notice).count(),
        1,
        "expected one deprecation notice, got stderr: {stderr}"
    );
}

#[test]
fn remuda_sleep_error_points_to_after() {
    let dir = scratch("removed-sleep-error");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let error = script::run_source(&path, "=removed-sleep-error", "remuda.sleep(0.01)")
        .expect_err("remuda.sleep should fail with migration guidance");
    assert!(
        error.contains("remuda.after"),
        "sleep error should name remuda.after, got: {error}"
    );
}

fn write(dir: &Path, name: &str, source: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, source).expect("write script");
    file
}

fn capture(path: &Path, name: &str) -> String {
    match client::request(
        path,
        &Request::Capture {
            name: name.to_string(),
        },
    ) {
        Ok(Response::Screen(text)) => text,
        other => panic!("capture failed: {other:?}"),
    }
}

fn wait_for_screen(
    path: &Path,
    name: &str,
    description: &str,
    mut ready: impl FnMut(&str) -> bool,
) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let screen = capture(path, name);
        if ready(&screen) {
            return screen;
        }
        assert!(
            Instant::now() < deadline,
            "never saw {description} on screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_fixture_output(path: &Path, version: &str, needles: &[&str]) {
    let prefix = format!("api-{version}-");
    let deadline = Instant::now() + PATIENCE;
    loop {
        let session = match client::request(path, &Request::List).expect("list fixture sessions") {
            Response::Sessions(sessions) => sessions
                .into_iter()
                .find(|session| session.name.starts_with(&prefix)),
            other => panic!("list fixture sessions: {other:?}"),
        };
        if let Some(session) = session {
            let screen = capture(path, &session.name);
            if needles.iter().all(|needle| screen.contains(needle)) {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{version} fixture output did not reach {needles:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `request_counts()`'s three fields, read back through one `Eval` — the
/// same "one object, read from Lua" a runtime caller gets, just parsed here
/// instead of eyeballed.
fn request_counts(path: &Path) -> (u64, u64, u64) {
    let code = "local c = remuda.request_counts(); \
                 return c.list .. ',' .. c.eval .. ',' .. c.capture_styled";
    match client::request(
        path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(text)) => {
            let parts: Vec<u64> = text.split(',').map(|n| n.parse().unwrap()).collect();
            (parts[0], parts[1], parts[2])
        }
        other => panic!("request_counts failed: {other:?}"),
    }
}

#[test]
fn expect_option_strips_whole_utf8_selection_markers() {
    let dir = scratch("expect-option-utf8");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let code =
        include_str!("fixtures/script/expect_option_strips_whole_utf8_selection_markers.lua");
    let result = match client::request(
        &path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(value)) => value,
        other => panic!("expect_option evaluation failed: {other:?}"),
    };
    assert_eq!(result, "1,2");
}

#[test]
fn daemon_request_counts_reflect_real_requests_seen_at_dispatch() {
    // "One object, readable two ways": this Rust test is one of those two
    // ways, reading the same `request_counts()` binding a Lua/MCP caller
    // would. A direct List (outside any script) and the Eval this test uses
    // to read the counts are each real, separately dispatched requests, so
    // the deltas below are exact, not approximate.
    let dir = scratch("request-counts");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let before = request_counts(&path); // itself one Eval
    client::request(&path, &Request::List).expect("list");
    let after = request_counts(&path); // itself one more Eval

    assert_eq!(
        after.0,
        before.0 + 1,
        "one direct List must add exactly one to the list count"
    );
    assert_eq!(
        after.1,
        before.1 + 1,
        "exactly one new Eval happened between the two snapshots (the second snapshot's own read) \
         — the first snapshot's read is already baked into `before`, since the daemon counts a \
         request before dispatching it"
    );
}

#[test]
fn the_bound_surface_is_exactly_the_protocols() {
    // The property this guards is the reason embedding Lua is safe at all: the
    // script's vocabulary is `Request` and nothing else. The check runs in both
    // directions — a binding added without a decision fails, and a name listed
    // in BINDINGS but never bound fails too.
    let dir = scratch("surface");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let expected = script::BINDINGS.join(",");
    let source = format!(
        r#"
        local names = {{}}
        for key in pairs(remuda) do names[#names + 1] = key end
        table.sort(names)
        local got = table.concat(names, ",")
        local want = "{expected}"
        if got ~= want then
          error("bound surface is " .. got .. ", expected " .. want)
        end
        local session_names = {{}}
        for key in pairs(remuda.session) do session_names[#session_names + 1] = key end
        table.sort(session_names)
        local session_got = table.concat(session_names, ",")
        local session_want = "attach,close,list,new,remote_input,resize,team"
        if session_got ~= session_want then
          error("session namespace is " .. session_got .. ", expected " .. session_want)
        end
        assert(type(remuda.process) == "table", "process namespace is a table")
        local process_words = {{}}
        for key in pairs(remuda.process) do process_words[#process_words + 1] = key end
        table.sort(process_words)
        assert(table.concat(process_words, ",") == "exit_event_has_id,run", "unexpected process namespace surface")
        assert(remuda.process.exit_event_has_id == true, "process exit event IDs are supported")
        "#
    );

    script::run(&path, &write(&dir, "surface.lua", &source)).expect("surface");

    // Negative control: the same script with one name removed from the
    // expectation must fail, so a pass above cannot come from the comparison
    // never running.
    let short = script::BINDINGS[1..].join(",");
    let source = source.replace(&expected, &short);
    let err = script::run(&path, &write(&dir, "control.lua", &source))
        .expect_err("a wrong expectation must fail");
    assert!(
        err.to_string().contains("bound surface is"),
        "failed for the wrong reason: {err}"
    );
}

/// Run `source` in a fresh daemon of its own; the script asserts in Lua.
fn run_lua(tag: &str, source: &str) {
    let dir = scratch(tag);
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    script::run(&path, &write(&dir, &format!("{tag}.lua"), source)).expect(tag);
}

#[test]
fn hooks_run_in_depth_order_and_an_id_replaces_its_hook() {
    // Emacs add-hook DEPTH: lower runs first, ties keep registration order;
    // re-registering (event, group, id) replaces rather than duplicates.
    run_lua(
        "hook-depth",
        include_str!("fixtures/script/hooks_run_in_depth_order_and_an_id_replaces_its_hook.lua"),
    );
}

#[test]
fn emit_protocols_answer_veto_and_filter_and_errors_are_no_answer() {
    // run-hook-with-args-until-success / -until-failure, and a filter chain.
    // A handler that errors is "no answer": never a result, never a veto.
    run_lua(
        "hook-protocols",
        include_str!(
            "fixtures/script/emit_protocols_answer_veto_and_filter_and_errors_are_no_answer.lua"
        ),
    );
}

#[test]
fn hook_list_reports_each_hook_and_its_errors_as_a_copy() {
    run_lua(
        "hook-list",
        include_str!("fixtures/script/hook_list_reports_each_hook_and_its_errors_as_a_copy.lua"),
    );
}

#[test]
fn butlers_filter_by_assignment_still_works_on_the_new_entry_shape() {
    // remuda-butler main.lua drops legacy ungrouped Matrix hooks by rebuilding
    // `remuda.hooks[event]` (writable, deprecated). This must keep working.
    run_lua(
        "hook-butler-compat",
        include_str!(
            "fixtures/script/butlers_filter_by_assignment_still_works_on_the_new_entry_shape.lua"
        ),
    );
}

#[test]
fn every_word_has_a_registry_entry() {
    // Every BINDINGS name, plus every remuda.tool() registrant (wait_for is
    // reachable only through remuda.tools, never as a top-level BINDINGS
    // name) — the two categories the reference manual has to cover.
    let dir = scratch("registry-completeness");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let names = script::BINDINGS.join(",");
    let source = format!(
        r#"
        local missing = {{}}
        for name in string.gmatch("{names}", "[^,]+") do
          if remuda._registry[name] == nil then missing[#missing + 1] = name end
        end
        for name in pairs(remuda.tools) do
          if remuda._registry[name] == nil then missing[#missing + 1] = name end
        end
        if #missing > 0 then
          table.sort(missing)
          error("no registry entry for: " .. table.concat(missing, ", "))
        end
        "#
    );

    script::run(&path, &write(&dir, "completeness.lua", &source)).expect("registry complete");
}

#[test]
fn remuda_json_round_trips_values_and_rejects_bad_inputs() {
    run_lua(
        "json-surface",
        include_str!("fixtures/script/remuda_json_round_trips_values_and_rejects_bad_inputs.lua"),
    );
}

#[test]
fn remuda_json_nested_words_are_registered() {
    run_lua(
        "json-registry",
        r#"
        for _, name in ipairs({ "json", "json.decode", "json.encode", "json.null", "json.array", "json.object" }) do
          assert(remuda._registry[name] ~= nil, "missing registry row for " .. name)
        end
        "#,
    );
}

#[test]
fn random_bytes_returns_csprng_bytes_and_rejects_invalid_lengths() {
    run_lua(
        "random-bytes",
        include_str!(
            "fixtures/script/random_bytes_returns_csprng_bytes_and_rejects_invalid_lengths.lua"
        ),
    );
}

#[test]
fn remuda_cli_parse_handles_declared_arguments() {
    run_lua(
        "cli-parse",
        include_str!("fixtures/script/remuda_cli_parse_handles_declared_arguments.lua"),
    );
}

// Off Windows, none of the credential tests below reach a real OS store: every
// call either fails validation first or runs where no backend exists, and the
// round trip that writes to the login Keychain is `#[ignore]`. The Windows
// tests do write to Credential Manager: the CI runner is their only run.
const CREDENTIAL_PRELUDE: &str = r#"
    assert(type(remuda.system) == "table", "remuda.system is missing")
    local credential = remuda.system.credential
    assert(type(credential) == "table", "remuda.system.credential is missing")
    local MARKER = "s3cret-MARKER-do-not-leak"
"#;

#[test]
fn credential_surface_is_exactly_put_get_delete_backend() {
    let backend = if cfg!(target_os = "macos") {
        r#""keychain""#
    } else if cfg!(windows) {
        r#""wincred""#
    } else {
        "nil"
    };
    run_lua(
        "credential-surface",
        &format!(
            r#"{CREDENTIAL_PRELUDE}
            local words = {{}}
            for key in pairs(credential) do words[#words + 1] = key end
            table.sort(words)
            assert(table.concat(words, ",") == "backend,delete,get,put", table.concat(words, ","))
            local system_words = {{}}
            for key in pairs(remuda.system) do system_words[#system_words + 1] = key end
            assert(table.concat(system_words, ",") == "credential", table.concat(system_words, ","))
            assert(credential.backend() == {backend}, "backend is " .. tostring(credential.backend()))
            "#
        ),
    );
}

#[test]
fn credential_rejects_invalid_names_and_secret_lengths() {
    run_lua(
        "credential-validation",
        &format!(
            r#"{CREDENTIAL_PRELUDE}
            local bad_names = {{
              "", string.rep("a", 256), "tab\there", "line\nbreak", "nul\0byte",
              "del\127", "caf\195\169", "has space", {{}}, true,
            }}
            for index, name in ipairs(bad_names) do
              for _, word in ipairs({{ "put", "get", "delete" }}) do
                local ok, err = pcall(credential[word], name, MARKER)
                assert(not ok, word .. " should reject bad name #" .. index)
                err = tostring(err)
                assert(err:find("name", 1, true), word .. " error should mention name: " .. err)
                assert(not err:find(MARKER, 1, true), word .. " error leaked the secret")
              end
            end
            assert(not pcall(credential.get), "get needs a name")
            assert(not pcall(credential.delete), "delete needs a name")

            for _, secret in ipairs({{ "", MARKER .. string.rep("x", 2049 - #MARKER) }}) do
              local ok, err = pcall(credential.put, "remuda-test/never-stored", secret)
              assert(not ok, "put should reject a secret of " .. #secret .. " bytes")
              err = tostring(err)
              assert(err:find("secret", 1, true), "put error should mention secret: " .. err)
              assert(not err:find(MARKER, 1, true), "put error leaked the secret")
            end
            for _, secret in ipairs({{ {{}}, true }}) do
              assert(not pcall(credential.put, "remuda-test/never-stored", secret),
                "put should reject a non-string secret")
            end
            assert(not pcall(credential.put, "remuda-test/never-stored"), "put needs a secret")
            "#
        ),
    );
}

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn credential_is_unavailable_where_no_backend_exists() {
    run_lua(
        "credential-unavailable",
        &format!(
            r#"{CREDENTIAL_PRELUDE}
            local want = "unavailable: no credential store on this OS"
            local name = string.rep("n", 255)
            local secret = MARKER .. string.rep("x", 2048 - #MARKER)
            assert(credential.backend() == nil, "no backend on this OS")
            for _, call in ipairs({{
              function() return credential.put(name, secret) end,
              function() return credential.put("a", "b") end,
              function() return credential.get(name) end,
              function() return credential.delete(name) end,
            }}) do
              local value, reason = call()
              assert(value == nil, "expected nil, got " .. tostring(value))
              assert(reason == want, "reason is " .. tostring(reason))
            end
            "#
        ),
    );
}

// Writes to the real login Keychain, so it never runs by default: run it by
// hand with `--ignored`. It removes its own item even when an assertion fails.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "writes to the real login Keychain"]
fn credential_round_trip_in_the_login_keychain() {
    let pid = std::process::id();
    run_lua(
        "credential-round-trip",
        &format!(
            r#"{CREDENTIAL_PRELUDE}
            local hex = remuda.random_bytes(8):gsub(".", function(byte)
              return string.format("%02x", byte:byte())
            end)
            local name = "remuda-test/{pid}-" .. hex
            local secret = "round\0trip\255-" .. hex
            local ok, err = pcall(function()
              local value, reason = credential.get(name)
              assert(value == nil and reason == "not_found", "get before put: " .. tostring(reason))
              assert(credential.put(name, secret) == true, "put")
              assert(credential.get(name) == secret, "get returns the stored bytes")
              assert(credential.put(name, "replaced") == true, "put replaces")
              assert(credential.get(name) == "replaced", "get returns the replacement")
              assert(credential.delete(name) == true, "delete")
              value, reason = credential.get(name)
              assert(value == nil and reason == "not_found", "get after delete: " .. tostring(reason))
              value, reason = credential.delete(name)
              assert(value == nil and reason == "not_found", "second delete: " .. tostring(reason))
            end)
            credential.delete(name)
            assert(ok, err)
            "#
        ),
    );
}

// Nobody here has a Windows machine, so the CI log is the evidence: a failure
// prints its reason as a FACT line before the test fails with it.
#[cfg(windows)]
fn run_lua_reporting(tag: &str, source: &str) {
    let dir = scratch(tag);
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    if let Err(reason) = script::run(&path, &write(&dir, &format!("{tag}.lua"), source)) {
        eprintln!("FACT: {tag} failed on this runner: {reason}");
        panic!("{tag}: {reason}");
    }
}

// A unique item name per test run, and `expect`, which fails with the store's
// own reason. No message here ever carries a secret.
#[cfg(windows)]
fn wincred_prelude() -> String {
    let pid = std::process::id();
    format!(
        r#"{CREDENTIAL_PRELUDE}
        assert(credential.backend() == "wincred", "backend is " .. tostring(credential.backend()))
        local hex = remuda.random_bytes(8):gsub(".", function(byte)
          return string.format("%02x", byte:byte())
        end)
        local name = "remuda-test/{pid}-" .. hex
        local function expect(what, want, value, reason)
          assert(value == want and (want ~= nil or reason == "not_found"),
            what .. ": " .. type(value) .. ", " .. tostring(reason))
        end
        "#
    )
}

// Writes to the real Credential Manager of the CI runner, which has a logon
// session. It removes its own item even when an assertion fails.
#[cfg(windows)]
#[test]
fn credential_round_trip_in_windows_credential_manager() {
    let prelude = wincred_prelude();
    run_lua_reporting(
        "credential-wincred-round-trip",
        &format!(
            r#"{prelude}
            local secret = "round\0trip\255-" .. hex
            local longest = string.rep("\0\255", 1024)
            local ok, err = pcall(function()
              expect("put", true, credential.put(name, secret))
              assert(credential.get(name) == secret, "get did not return the stored bytes")
              expect("put replaces", true, credential.put(name, longest))
              assert(credential.get(name) == longest, "get did not return the 2048-byte replacement")
              expect("delete", true, credential.delete(name))
              expect("get after delete", nil, credential.get(name))
            end)
            credential.delete(name)
            assert(ok, err)
            "#
        ),
    );
}

#[cfg(windows)]
#[test]
fn credential_missing_item_is_not_found_on_windows() {
    let prelude = wincred_prelude();
    run_lua_reporting(
        "credential-wincred-missing",
        &format!(
            r#"{prelude}
            expect("get of a missing item", nil, credential.get(name))
            expect("delete of a missing item", nil, credential.delete(name))
            "#
        ),
    );
}

#[test]
fn hostname_returns_the_os_host_name() {
    let dir = scratch("hostname");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let eval = |code: &str| match client::request(
        &path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(value)) => value,
        other => panic!("hostname evaluation failed: {other:?}"),
    };

    assert_eq!(
        eval("return type(remuda.hostname)"),
        "function",
        "remuda.hostname is missing"
    );
    let name = eval("local name = assert(remuda.hostname()) return name");
    assert!(!name.is_empty(), "the host name is empty");
    assert!(!name.chars().any(char::is_control), "{name:?}");
    assert_eq!(
        eval("local name = assert(remuda.hostname()) return name"),
        name
    );

    // An independent read of the same OS source, not the environment.
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the pointer and length describe this writable buffer.
        let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        assert_eq!(status, 0, "gethostname failed");
        let end = buffer.iter().position(|byte| *byte == 0).unwrap();
        assert_eq!(name.as_bytes(), &buffer[..end]);
    }
}

fn documented_function<'a>(document: &'a Value, name: &str) -> &'a Value {
    let functions = document["runtime"]["functions"].as_array().unwrap();
    let found = functions.iter().find(|entry| entry["name"] == name);
    found.unwrap_or_else(|| panic!("{name} is not documented"))
}

fn assert_cli_parse_documented(document: &Value) {
    let cli_parse = documented_function(document, "cli.parse");
    assert!(cli_parse["signature"]
        .as_str()
        .unwrap()
        .contains("cli.parse(spec, argv)"));
    assert!(cli_parse["description"]
        .as_str()
        .unwrap()
        .contains("without printing or exiting"));
}

#[test]
fn registry_documentation_formats_are_live_and_structured() {
    let dir = scratch("registry-docs");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let eval = |code: &str| match client::request(
        &path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(value)) => value,
        other => panic!("documentation evaluation failed: {other:?}"),
    };

    let document: Value = serde_json::from_str(&eval("return remuda._registry_dump('json')"))
        .expect("JSON documentation must be valid JSON");
    assert_eq!(document["name"], "remuda");
    assert!(document["runtime"]["classes"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "ls"));
    assert!(document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "session.resize"));
    let fs_lock = document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "fs.lock")
        .expect("fs.lock is documented");
    assert!(fs_lock["description"]
        .as_str()
        .unwrap()
        .contains("message text only"));
    assert!(fs_lock["description"]
        .as_str()
        .unwrap()
        .contains("not a security boundary"));
    let random_bytes = document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "random_bytes")
        .expect("random_bytes is documented");
    assert!(random_bytes["description"]
        .as_str()
        .unwrap()
        .contains("OS CSPRNG"));
    assert!(random_bytes["description"]
        .as_str()
        .unwrap()
        .contains("65536"));
    assert_cli_parse_documented(&document);
    let credential_get = document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "system.credential.get")
        .expect("system.credential.get is documented");
    assert!(credential_get["description"]
        .as_str()
        .unwrap()
        .contains("waits until the user answers"));
    let backend = documented_function(&document, "system.credential.backend");
    for field in ["description", "signature"] {
        assert!(backend[field].as_str().unwrap().contains("'wincred'"));
    }
    let hostname = document["runtime"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "hostname")
        .expect("hostname is documented");
    assert!(hostname["description"]
        .as_str()
        .unwrap()
        .contains("not sanitized"));
    for section in ["functions", "variables"] {
        assert!(
            document["runtime"][section]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| !entry["name"].as_str().unwrap_or_default().starts_with('_')),
            "public reference exposed a private word in {section}"
        );
    }
    assert!(document["runtime"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "tools"));
    assert!(eval("return remuda._registry_dump('markdown')").starts_with("# Remuda Lua runtime"));
    assert!(eval("return remuda._registry_dump('rst')").starts_with("Remuda Lua runtime"));
}

#[test]
fn registry_rst_escapes_description_pipes() {
    let dir = scratch("registry-rst-pipes");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let rst = match client::request(
        &path,
        &Request::Eval {
            code: "return remuda._registry_dump('rst')".into(),
            name: None,
        },
    ) {
        Ok(Response::Value(value)) => value,
        other => panic!("RST documentation evaluation failed: {other:?}"),
    };
    // A bare `|word|` is an RST substitution reference; pandoc would replace
    // the advice kinds with a broken link instead of printing them.
    let escaped = concat!(
        "around\\|before\\|after\\|override\\|",
        "filter_args\\|filter_return\\|before_while\\|before_until"
    );
    assert!(rst.contains(escaped), "advice kinds must be escaped in RST");
}

#[test]
fn every_frozen_api_version_still_runs() {
    // `tests/api/vN.lua` is a script written against version N of the Lua API,
    // and it is frozen: widening the surface means adding `v2.lua`, never
    // editing `v1.lua`. That is what makes this a control rather than a
    // ceremony — a check you may edit to make it pass checks nothing. Renaming
    // a binding, reordering its arguments, or making an optional argument
    // required now fails the build instead of someone's plugin.
    let dir = scratch("compat");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let api = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/api");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&api)
        .expect("tests/api must exist")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "lua"))
        .collect();
    versions.sort();

    // Absence here would look exactly like success: an empty directory runs
    // zero scripts and passes. The count is asserted, so a lost or unreadable
    // file is a failure rather than a silent skip.
    assert!(
        !versions.is_empty(),
        "no frozen API scripts found in {api:?} — the compatibility gate is not running"
    );

    for version in versions {
        script::run(&path, &version)
            .unwrap_or_else(|e| panic!("{} no longer runs: {e}", version.display()));
        match version.file_stem().and_then(|stem| stem.to_str()) {
            Some("v1") => wait_for_fixture_output(&path, "v1", &["42-v1", "64-v1"]),
            Some("v2") => wait_for_fixture_output(&path, "v2", &["9-v2", "one-v2", "two-v2"]),
            _ => {}
        }
    }
}

#[test]
fn a_script_reacts_to_what_a_session_shows() {
    // The whole point of the layer: send, wait, look, decide, send again. The
    // shell could express each step and not the loop between them.
    //
    // Arithmetic rather than a literal, per PRINCIPLES.md §4 — a pty echoes its
    // input, so waiting for a string that appears in the command proves only
    // that the echo happened.
    let dir = scratch("react");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let source = include_str!("fixtures/script/a_script_reacts_to_what_a_session_shows.lua");

    script::run(&path, &write(&dir, "react.lua", source)).expect("script");

    let deadline = Instant::now() + PATIENCE;
    loop {
        let screen = capture(&path, "driven");
        if screen.contains("121-second") {
            assert!(
                !screen.contains("WRONG-BRANCH"),
                "the script took the branch it should not have:\n{screen}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the second command never ran. screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_refusal_stops_the_script_instead_of_being_returned() {
    // The failure this rules out is the shell one: `$(remuda -e 'remuda.capture("nosuch")')`
    // is an empty string, and the pipeline carries on over a session that was
    // never created. Here the daemon's refusal is raised, so the line after it
    // must not run — and the proof is on the far side, in a session that never
    // receives the marker.
    let dir = scratch("refusal");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let source = r#"
        remuda.new("witness", {"sh"})
        remuda.send("nosuch", "hello")
        remuda.send("witness", "echo REACHED-THE-LINE-AFTER")
    "#;

    let err = script::run(&path, &write(&dir, "refusal.lua", source))
        .expect_err("sending to a missing session must raise");
    assert!(
        err.to_string().contains("no such session"),
        "the daemon's own words must survive into Lua, got: {err}"
    );

    // Give a hypothetical stray write time to land before concluding it did not.
    std::thread::sleep(Duration::from_millis(300));
    let screen = capture(&path, "witness");
    assert!(
        !screen.contains("REACHED-THE-LINE-AFTER"),
        "execution continued past a refusal:\n{screen}"
    );
}

#[test]
fn remuda_new_can_set_cwd_and_env_on_the_launched_process() {
    // The launched process's OWN view — its own `pwd`, its own environment —
    // not the request/response round trip, and not typed input a pty would
    // just echo back (PRINCIPLES.md §4): `command` runs immediately as argv.
    let dir = scratch("new-cwd-env");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let target = scratch("new-cwd-env-target");
    // Escaped, not interpolated raw: on Windows this path contains `\`, which
    // a raw insert into Lua source would misparse as an escape sequence.
    let cwd_literal = target
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let source = format!(
        r#"
        remuda.new("probed", {{"sh", "-c", "pwd && echo $PROBE_VAR && echo path-has:${{PATH%%:*}} && sleep 30"}}, "{cwd_literal}", {{PROBE_VAR = "remuda-env-probe-7f3a"}})
        "#
    );
    script::run(&path, &write(&dir, "cwd-env.lua", &source)).expect("script");

    let needle = target
        .file_name()
        .and_then(|n| n.to_str())
        .expect("scratch dir has a name")
        .to_string();

    let deadline = Instant::now() + PATIENCE;
    loop {
        let screen = capture(&path, "probed");
        // `path-has:/` proves env is ADDITIVE, not exclusive: the caller's map
        // only ever sets PROBE_VAR, so an inherited PATH surviving alongside
        // it means the daemon's own environment was layered under, not wiped.
        if screen.contains(&needle)
            && screen.contains("remuda-env-probe-7f3a")
            && screen.contains("path-has:/")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cwd/env never showed up on screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_session_handle_is_not_a_buffer() {
    // Both nouns, on purpose: `remuda.session(name).buffer` for the noun
    // that owns text, `remuda.buffer.set` for the free-function spelling of
    // the same thing — and `is_busy` must exist on the first and not the
    // second, since a buffer is inert text with no notion of "working".
    let dir = scratch("session-buffer");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let source = include_str!("fixtures/script/a_session_handle_is_not_a_buffer.lua");

    script::run(&path, &write(&dir, "session_buffer.lua", source)).expect("session vs buffer");
}

#[test]
fn is_busy_tracks_streaming_output_then_goes_idle() {
    let dir = scratch("busy-from-output");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    script::run_source(
        &path,
        "=streaming-busy-start",
        r#"
        remuda.new("streaming", {"sh", "-c", "i=0; while [ $i -lt 20 ]; do printf x; sleep 0.1; i=$((i + 1)); done; sleep 30"})
        "#,
    )
    .expect("start streaming session");

    let busy_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = script::eval_source(
            &path,
            "=streaming-busy-wait",
            "local s = remuda.session('streaming'); local row = remuda.ls()[1]; return tostring(s.is_busy) .. ':' .. tostring(row.idle > 0.8)",
        )
        .expect("poll streaming state");
        if state == "true:true" {
            break;
        }
        assert!(
            Instant::now() < busy_deadline,
            "session did not produce output while input idle: {state}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    script::run_source(
        &path,
        "=streaming-busy-check",
        r#"
        local s = remuda.session("streaming")
        assert(s.is_busy, "a session producing output without input must stay busy")
        local row = remuda.ls()[1]
        assert(row.idle > 0.8, "ls().idle must keep its since-input meaning")
        assert(row.output_idle < 2.0, "ls().output_idle must track recent output")
        "#,
    )
    .expect("streaming session is busy while output arrives");

    let deadline = Instant::now() + Duration::from_secs(7);
    loop {
        let busy = script::eval_source(
            &path,
            "=streaming-busy-poll",
            "return tostring(remuda.session('streaming').is_busy)",
        )
        .expect("read streaming state");
        if busy == "false" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "session output never became idle"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    script::run_source(
        &path,
        "=streaming-busy-final",
        r#"
        local s = remuda.session("streaming")
        assert(not s.is_busy, "a session quiet for more than 2s must become idle")
        local row = remuda.ls()[1]
        assert(row.idle > 3.0, "output must not reset since-input idle")
        assert(row.output_idle >= 2.0, "output_idle must age after streaming stops")
        "#,
    )
    .expect("is_busy follows output and becomes idle after output stops");
}

#[test]
fn clearing_one_group_leaves_the_others_hooks_firing() {
    // The augroup model: a group clears as a unit, and clearing one must
    // never reach a hook registered under a different group — even on the
    // same event.
    let dir = scratch("hooks");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);

    let source =
        include_str!("fixtures/script/clearing_one_group_leaves_the_others_hooks_firing.lua");

    script::run(&path, &write(&dir, "hooks.lua", source)).expect("hook groups");
}

/// #137: a script can tell dim text (a TUI's ghost suggestion) from typed text,
/// and see where the cursor is.
#[test]
fn capture_styled_marks_dim_spans_and_reports_the_cursor() {
    let dir = scratch("styled");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    script::run_source(&path, "=styled-new", "remuda.new('styled', {'sh'})")
        .expect("start styled session");
    wait_for_screen(&path, "styled", "shell prompt", |screen| {
        screen.chars().any(|character| !character.is_whitespace())
    });
    script::run_source(
        &path,
        "=styled-type",
        "remuda.send('styled', \"printf '\\\\033[2mgh%sst\\\\033[0m-plain\\\\n' o\")",
    )
    .expect("send styled output command");
    wait_for_screen(&path, "styled", "ghost-plain", |screen| {
        screen.contains("ghost-plain")
    });

    let code =
        include_str!("fixtures/script/capture_styled_marks_dim_spans_and_reports_the_cursor.lua");
    let got = script::eval_source(&path, "=styled-capture", code).expect("capture styled screen");
    assert_eq!(got, "ghost=true -plain=false cursor=number,number,boolean");
}

#[test]
fn input_line_empty_uses_styled_prompt_snapshots_and_returns_unknown_safely() {
    run_lua(
        "input-line-empty",
        include_str!("fixtures/script/input_line_empty_uses_styled_prompt_snapshots_and_returns_unknown_safely.lua"),
    );
}

#[test]
fn input_line_empty_rejects_draft_content_above_the_cursor() {
    run_lua(
        "input-line-empty-ambiguous-rows",
        include_str!("fixtures/script/input_line_empty_rejects_draft_content_above_the_cursor.lua"),
    );
}

/// A Lua long string: a Windows path keeps its backslashes.
fn lua_path(path: &Path) -> String {
    format!("[==[{}]==]", path.display())
}

const FS_PRELUDE: &str = r#"
    assert(type(remuda.fs.realpath) == "function", "remuda.fs.realpath is missing")
    assert(type(remuda.fs.is_symlink) == "function", "remuda.fs.is_symlink is missing")
    local function expect(what, want, got, reason)
      assert(got == want, what .. ": want " .. tostring(want) .. ", got " .. tostring(got) .. " (" .. tostring(reason) .. ")")
    end
"#;

#[test]
fn fs_realpath_resolves_dot_dot_and_reports_a_missing_path() {
    let dir = scratch("fs-realpath");
    std::fs::create_dir_all(dir.join("sub")).expect("make sub");
    std::fs::write(dir.join("file.txt"), "x").expect("write file");
    let real = std::fs::canonicalize(dir.join("file.txt")).expect("canonical file");
    let manifest = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("canonical manifest");
    run_lua(
        "fs-realpath",
        &format!(
            r#"{FS_PRELUDE}
            expect("an absolute path with '..'", {real}, remuda.fs.realpath({dotted}))
            -- A relative path is resolved against the daemon's working directory.
            expect("a relative path with '..'", {manifest}, remuda.fs.realpath("src/../Cargo.toml"))
            local got, reason = remuda.fs.realpath({missing})
            expect("a missing path", nil, got)
            expect("a missing path's reason", "not_found", reason)
            got, reason = remuda.fs.is_symlink({missing})
            expect("is_symlink of a missing path", nil, got)
            expect("is_symlink of a missing path's reason", "not_found", reason)
            expect("a plain file is not a link", false, remuda.fs.is_symlink({file}))
            expect("a directory is not a link", false, remuda.fs.is_symlink({sub}))
            for _, bad in ipairs({{ "", {{}}, true }}) do
              assert(not pcall(remuda.fs.realpath, bad), "realpath should raise for " .. tostring(bad))
              assert(not pcall(remuda.fs.is_symlink, bad), "is_symlink should raise for " .. tostring(bad))
            end
            assert(not pcall(remuda.fs.realpath), "realpath with no argument should raise")
            "#,
            real = lua_path(&real),
            manifest = lua_path(&manifest),
            dotted = lua_path(&dir.join("sub").join("..").join("file.txt")),
            missing = lua_path(&dir.join("missing.txt")),
            file = lua_path(&dir.join("file.txt")),
            sub = lua_path(&dir.join("sub")),
        ),
    );
}

#[cfg(unix)]
#[test]
fn fs_realpath_follows_a_symlink_and_is_symlink_does_not() {
    let dir = scratch("fs-symlink");
    std::fs::write(dir.join("target.txt"), "x").expect("write target");
    let _ = std::fs::remove_file(dir.join("link"));
    let _ = std::fs::remove_file(dir.join("dangling"));
    std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link")).expect("make link");
    std::os::unix::fs::symlink(dir.join("gone"), dir.join("dangling")).expect("make dangling link");
    let real = std::fs::canonicalize(dir.join("target.txt")).expect("canonical target");
    run_lua(
        "fs-symlink",
        &format!(
            r#"{FS_PRELUDE}
            expect("realpath of a link is its target", {real}, remuda.fs.realpath({link}))
            expect("a link is a link", true, remuda.fs.is_symlink({link}))
            expect("its target is not", false, remuda.fs.is_symlink({target}))
            -- The link itself is asked about, so a dangling one is still a link.
            expect("a dangling link is a link", true, remuda.fs.is_symlink({dangling}))
            local got, reason = remuda.fs.realpath({dangling})
            expect("realpath of a dangling link", nil, got)
            expect("realpath of a dangling link's reason", "not_found", reason)
            "#,
            real = lua_path(&real),
            link = lua_path(&dir.join("link")),
            target = lua_path(&dir.join("target.txt")),
            dangling = lua_path(&dir.join("dangling")),
        ),
    );
}

// The CI log is the evidence for Windows: the FACT lines say what a resolved
// path looks like there and whether a junction counts as a link.
#[cfg(windows)]
#[test]
fn fs_realpath_and_is_symlink_on_windows() {
    let dir = scratch("fs-windows");
    std::fs::create_dir_all(dir.join("target")).expect("make target");
    std::fs::write(dir.join("target").join("file.txt"), "x").expect("write file");
    let junction = dir.join("junction");
    let _ = std::fs::remove_dir(&junction);
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(dir.join("target"))
        .output()
        .expect("run mklink");
    assert!(made.status.success(), "mklink /J failed: {made:?}");
    let real = std::fs::canonicalize(dir.join("target").join("file.txt")).expect("canonical file");
    eprintln!("FACT: std canonicalize returns {}", real.display());
    eprintln!(
        "FACT: std is_symlink of a junction is {}",
        std::fs::symlink_metadata(&junction)
            .expect("junction metadata")
            .file_type()
            .is_symlink()
    );
    run_lua_reporting(
        "fs-windows",
        &format!(
            r#"{FS_PRELUDE}
            local real = remuda.fs.realpath({through})
            expect("realpath through a junction", {real}, real)
            expect("the resolved path keeps the verbatim prefix", [[\\?\]], real:sub(1, 4))
            local slashed = ({through}):gsub("\\", "/")
            expect("a forward-slash path resolves the same", {real}, remuda.fs.realpath(slashed))
            expect("a junction is a link", true, remuda.fs.is_symlink({junction}))
            expect("its target is not", false, remuda.fs.is_symlink({target}))
            "#,
            real = lua_path(&real),
            through = lua_path(&junction.join("file.txt")),
            junction = lua_path(&junction),
            target = lua_path(&dir.join("target")),
        ),
    );
}

#[test]
fn team_metadata_round_trips_through_the_lua_setter() {
    run_lua(
        "team-metadata",
        include_str!("fixtures/script/team_metadata_round_trips_through_the_lua_setter.lua"),
    );
}
