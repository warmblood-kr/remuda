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
    let source = r#"
        for _, row in ipairs(remuda.session.list()) do
          if row.name == "status" then
            assert(type(row.program_status) == "table", "status must be present")
            assert(row.program_status.state == "working", "state is typed")
            assert(row.program_status.app == "codex", "app is bounded metadata")
            assert(row.program_status.title == "Review OSC task", "title is bounded display text")
            assert(row.program_status.msg == nil, "message text is never exposed")
            assert(type(row.program_status_age) == "number", "age is monotonic")
            return
          end
        end
        error("status session was not listed")
    "#;
    script::run_source(&path, "=program-status-list", source).expect("program status in list");
}

#[test]
fn new_refuses_a_taken_name_without_an_instance_id() {
    let dir = scratch("new-instance-taken");
    let path = daemon::socket_path_in(&dir, "s");
    let _daemon = daemon_at(&path, &dir);
    let source = r#"
        local name, first_id = remuda.session.new("taken", {})
        local ok, failure, leaked_id = pcall(function()
          return remuda.session.new("taken", {})
        end)
        assert(not ok and tostring(failure):find("name taken", 1, true),
          "a collision must stay an error: " .. tostring(failure))
        assert(leaked_id == nil, "a collision must not return an instance id")
        for _, row in ipairs(remuda.session.list()) do
          if row.name == name then
            assert(row.instance_id == first_id, "a collision must not replace the live session")
          end
        end
    "#;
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
    let code = r#"
        local highlighted = remuda.expect_option(
            "  Update available\n› 1. Update now\n  2. Skip\n",
            function(label) return label == "Update now" end
        )
        assert(highlighted == "1", "the highlighted UTF-8 option marker must be stripped")

        local boxed = remuda.expect_option(
            "┌ Options\n│ ❯ 2. Foo\n│   3. Bar\n└\n",
            function(label) return label == "Foo" end
        )
        assert(boxed == "2", "box and selection markers must both be stripped as whole characters")
        return highlighted .. "," .. boxed
    "#;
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
        r#"
        local ran = {}
        local function mark(tag) return function() ran[#ran + 1] = tag end end
        remuda.on("d", mark("zero-a"))
        remuda.on("d", mark("late"), { depth = 90 })
        remuda.on("d", mark("early"), { depth = -50 })
        remuda.on("d", mark("zero-b"))
        remuda.emit("d")
        assert(table.concat(ran, ",") == "early,zero-a,zero-b,late", table.concat(ran, ","))

        ran = {}
        remuda.on("r", mark("v1"), { group = "g", id = "x" })
        remuda.on("r", mark("other"), { group = "g" })
        remuda.on("r", mark("v2"), { group = "g", id = "x" })
        remuda.on("r", mark("same-id-other-group"), { group = "h", id = "x" })
        remuda.emit("r")
        assert(table.concat(ran, ",") == "other,v2,same-id-other-group", table.concat(ran, ","))
        assert(not pcall(remuda.on, "r", mark("bad"), { depth = "high" }), "a non-number depth is refused")
        "#,
    );
}

#[test]
fn emit_protocols_answer_veto_and_filter_and_errors_are_no_answer() {
    // run-hook-with-args-until-success / -until-failure, and a filter chain.
    // A handler that errors is "no answer": never a result, never a veto.
    run_lua(
        "hook-protocols",
        r#"
        remuda.on("ask", function() error("boom") end, { depth = -10 })
        remuda.on("ask", function() return nil end)
        remuda.on("ask", function(x) return "answer:" .. x end)
        remuda.on("ask", function() error("never reached") end, { depth = 50 })
        assert(remuda.emit_until_success("ask", "q") == "answer:q")
        assert(remuda.emit_until_success("nobody") == nil)

        remuda.on("allow", function() error("boom") end)
        remuda.on("allow", function() return nil end)
        assert(remuda.emit_until_failure("allow") == true, "errors and nil do not veto")
        remuda.on("allow", function() return false end, { id = "no" })
        assert(remuda.emit_until_failure("allow") == false, "false vetoes")
        assert(remuda.emit_until_failure("nobody") == true)

        remuda.on("f", function(v, add) return v + add end)
        remuda.on("f", function() error("boom") end)
        remuda.on("f", function() return nil end)
        remuda.on("f", function(v) return v * 10 end, { depth = 10 })
        assert(remuda.emit_filter("f", 1, 2) == 30, "errors and nil leave the value unchanged")
        assert(remuda.emit_filter("nobody", "same") == "same")

        local counts = remuda.event_counts()
        assert(counts.ask == 1 and counts.allow == 2 and counts.f == 1, "protocol emits are counted")
        "#,
    );
}

#[test]
fn hook_list_reports_each_hook_and_its_errors_as_a_copy() {
    run_lua(
        "hook-list",
        r#"
        remuda.on("e", function() error("first") end, { group = "g", id = "bad", depth = 5 })
        remuda.on("e", function() end)
        remuda.on("other", function() end)
        remuda.emit("e")
        remuda.emit("e")

        local list = remuda.hook_list("e")
        assert(#list == 2, "only the asked event")
        local bad = list[2]
        assert(bad.event == "e" and bad.group == "g" and bad.id == "bad" and bad.depth == 5)
        assert(bad.errors == 2, "errors counted per hook: " .. tostring(bad.errors))
        assert(tostring(bad.last_error):find("first", 1, true), tostring(bad.last_error))
        assert(type(bad.src) == "string" and bad.src ~= "", "src names where the hook was defined")
        assert(list[1].errors == 0 and list[1].depth == 0)
        local all = remuda.hook_list()
        assert(#all == 4, "no event means every event, including the built-in session_output hook")
        local found_output_hook = false
        for _, hook in ipairs(all) do
          if hook.event == "session_output" and hook.group == "remuda.expect" then
            found_output_hook = true
          end
        end
        assert(found_output_hook, "remuda.expect installs its session_output hook")

        bad.errors, bad.fn = 99, nil
        assert(remuda.hook_list("e")[2].errors == 2, "hook_list hands out copies")
        assert(list[1].fn == nil, "copies never expose the callback")
        "#,
    );
}

#[test]
fn butlers_filter_by_assignment_still_works_on_the_new_entry_shape() {
    // remuda-butler main.lua drops legacy ungrouped Matrix hooks by rebuilding
    // `remuda.hooks[event]` (writable, deprecated). This must keep working.
    run_lua(
        "hook-butler-compat",
        r#"
        local fired = {}
        remuda.on("butler-matrix-line", function() fired[#fired + 1] = "legacy" end)
        remuda.on("butler-matrix-line", function() fired[#fired + 1] = "grouped" end, { group = "butler", id = "line" })
        for _, event in ipairs({ "butler-matrix-line", "butler-matrix-submit" }) do
          local kept = {}
          for _, hook in ipairs(remuda.hooks[event] or {}) do
            if hook.group then kept[#kept + 1] = hook end
          end
          remuda.hooks[event] = kept
        end
        remuda.emit("butler-matrix-line")
        assert(table.concat(fired, ",") == "grouped", table.concat(fired, ","))
        local list = remuda.hook_list("butler-matrix-line")
        assert(#list == 1 and list[1].id == "line", "hook_list sees the filtered table")
        remuda.on("butler-matrix-line", function() fired[#fired + 1] = "again" end, { group = "butler", id = "line" })
        fired = {}
        remuda.emit("butler-matrix-line")
        assert(table.concat(fired, ",") == "again", "id replace works after a hand filter")
        "#,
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
        r#"
        assert(type(remuda.json) == "table")
        assert(remuda.json.null ~= nil)
        local decoded, err = remuda.json.decode('{"empty_array":[],"empty_object":{},"nil":null,"count":4,"ratio":1.25}')
        assert(decoded and err == nil, tostring(err))
        assert(remuda.json.encode(decoded) == '{"count":4,"empty_array":[],"empty_object":{},"nil":null,"ratio":1.25}')
        assert(decoded.empty_array[1] == nil and decoded.empty_object.any == nil)
        assert(decoded["nil"] == remuda.json.null)
        assert(type(decoded.count) == "number" and decoded.count == 4)
        assert(type(decoded.ratio) == "number" and decoded.ratio == 1.25)
        local number_kinds = remuda.json.decode('[4,4.0]')
        assert(math.type(number_kinds[1]) == "integer" and math.type(number_kinds[2]) == "float")
        assert(remuda.json.encode(remuda.json.array{}) == "[]")
        assert(remuda.json.encode(remuda.json.object{}) == "{}")
        local foreign = setmetatable({}, { __index = function() return "foreign" end })
        assert(not pcall(remuda.json.array, foreign), "array tagging refuses a foreign metatable")
        assert(not pcall(remuda.json.object, foreign), "object tagging refuses a foreign metatable")
        assert(not pcall(remuda.json.encode, {}), "an empty untagged table is ambiguous")
        assert(not pcall(remuda.json.encode, { 1, name = "mixed" }), "mixed keys are refused")
        local sparse_ok, sparse_error = pcall(remuda.json.encode, { [2] = "sparse" })
        assert(not sparse_ok and tostring(sparse_error):find("sparse array", 1, true), tostring(sparse_error))
        assert(not pcall(remuda.json.encode, 0/0), "NaN is refused")
        assert(not pcall(remuda.json.encode, math.huge), "infinity is refused")
        assert(not pcall(remuda.json.encode, function() end), "functions are refused")
        assert(not pcall(remuda.json.encode, coroutine.create(function() end)), "threads are refused")
        assert(not pcall(remuda.json.encode, nil), "nil must use the null sentinel")

        local cycle = {}; cycle.self = cycle
        assert(not pcall(remuda.json.encode, cycle), "cycles are refused")
        local too_deep_value = 0
        for _ = 1, 65 do too_deep_value = { too_deep_value } end
        assert(not pcall(remuda.json.encode, too_deep_value), "deep Lua tables are refused")
        assert(not pcall(remuda.json.encode, { [string.char(255)] = true }), "invalid UTF-8 keys are refused")

        local duplicate, duplicate_error = remuda.json.decode('{"x":1,"x":2}')
        assert(duplicate == nil and duplicate_error == "duplicate key", tostring(duplicate_error))
        local truncated, truncated_error = remuda.json.decode('{"x":')
        assert(truncated == nil and type(truncated_error) == "string")
        local invalid, invalid_error = remuda.json.decode(string.char(255))
        assert(invalid == nil and type(invalid_error) == "string")
        local huge, huge_error = remuda.json.decode("1e9999")
        assert(huge == nil and type(huge_error) == "string")
        local wide_integer, wide_error = remuda.json.decode("18446744073709551615")
        assert(wide_integer ~= nil and wide_error == nil and wide_integer > 1e18)
        local deep = string.rep("[", 65) .. "0" .. string.rep("]", 65)
        local too_deep, depth_error = remuda.json.decode(deep)
        assert(too_deep == nil and type(depth_error) == "string")
        local many_values = "[" .. string.rep("null,", 100000) .. "null]"
        local too_many, count_error = remuda.json.decode(many_values)
        assert(too_many == nil and count_error:find("maximum JSON value count exceeded", 1, true), tostring(count_error))
        local too_large, size_error = remuda.json.decode(string.rep(" ", 8 * 1024 * 1024 + 1))
        assert(too_large == nil and type(size_error) == "string")

        local pretty = remuda.json.encode({ value = 1 }, { pretty = true })
        assert(pretty:find("\n", 1, true), pretty)
        local output_ok, output_error = pcall(remuda.json.encode, string.rep(string.char(0), 1500000))
        assert(not output_ok and tostring(output_error):find("encoded output exceeds", 1, true), tostring(output_error))
        local many = remuda.json.array{}
        for i = 1, 100000 do many[i] = remuda.json.null end
        local values_ok, values_error = pcall(remuda.json.encode, many)
        assert(not values_ok and tostring(values_error):find("maximum JSON value count exceeded", 1, true), tostring(values_error))
        "#,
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
        r#"
        assert(type(remuda.random_bytes) == "function", "remuda.random_bytes is missing")

        assert(#remuda.random_bytes(1) == 1, "random_bytes accepts the lower boundary")
        assert(#remuda.random_bytes(65536) == 65536, "random_bytes accepts the upper boundary")
        assert(#remuda.random_bytes(32.0) == 32, "integer-valued Lua floats are accepted")
        local first = remuda.random_bytes(32)
        local second = remuda.random_bytes(32)
        assert(type(first) == "string" and #first == 32, "random_bytes returns exactly n bytes")
        assert(first ~= second, "independent random_bytes calls should differ")

        for _, n in ipairs({ 0, -1, 1.5, "4", 65537, 2^53, 0/0, math.huge }) do
          local ok = pcall(remuda.random_bytes, n)
          assert(not ok, "random_bytes should reject " .. tostring(n))
        end
        "#,
    );
}

#[test]
fn remuda_cli_parse_handles_declared_arguments() {
    run_lua(
        "cli-parse",
        r#"
        local spec = {
          name = "remuda butler matrix",
          options = {
            { long = "room", value = "ROOM", help = "Room ID", global = true },
            { long = "json", help = "Print JSON", global = true },
          },
          verbs = {
            thread = {
              about = "Show every reply in a Matrix thread",
              args = { { name = "EVENT_ID", help = "Event that starts the thread" } },
              next = "remuda butler matrix reply EVENT_ID TEXT",
            },
          },
        }
        local result = remuda.cli.parse(spec, { "--room", "!r", "thread", "$abc", "--json" })
        assert(result.ok == true, "expected parse success")
        assert(result.verb == "thread", "expected selected verb")
        assert(result.values.room == "!r", "expected room option")
        assert(result.values.EVENT_ID == "$abc", "expected positional value")
        assert(result.values.json == true, "expected boolean option")

        local help = remuda.cli.parse(spec, { "thread", "--help" })
        assert(help.ok == false and help.kind == "help" and help.code == 0, "expected help result")
        assert(help.text:find("Usage:", 1, true), "help should include Usage")
        assert(help.text:find("Next: remuda butler matrix reply EVENT_ID TEXT", 1, true), "help should include Next")

        local error = remuda.cli.parse(spec, { "thread", "--jsno", "x" })
        assert(error.ok == false and error.kind == "error" and error.code == 2, "expected error result")
        assert(error.text:find("Did you mean '--json'", 1, true), "error should suggest --json")
        "#,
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

    let source = r#"
        remuda.new("driven", {"sh"})
        remuda.send("driven", "echo $((6*7))-first")

        local tries = 500
        local function react_to_first_answer()
          if remuda.capture("driven"):find("42%-first") then
            -- The branch is the part shell cannot do: what is sent next depends
            -- on what came back.
          remuda.send("driven", "echo $((11*11))-second")
          elseif tries == 0 then
            error("the first answer never appeared")
          else
            tries = tries - 1
            remuda.after(0.02, react_to_first_answer)
          end
        end
        remuda.after(0.02, react_to_first_answer)
    "#;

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

    let source = r#"
        remuda.new("driven", {"sh"})
        local s = remuda.session("driven")
        assert(type(s.is_busy) == "boolean", "session.is_busy must be a boolean")

        s.buffer:set("via session.buffer")
        assert(remuda.buffer.new("driven"):get() == "via session.buffer",
          "session.buffer must be the buffer named after the session")

        remuda.buffer.set("driven", "via buffer.set")
        assert(s.buffer:get() == "via buffer.set",
          "buffer.set(name, text) must reach the same buffer session.buffer does")

        local b = remuda.buffer.new("standalone")
        assert(b.is_busy == nil, "a buffer must never carry is_busy")
        assert(b.context_left == nil, "a buffer must never carry context_left")
    "#;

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

    let source = r#"
        remuda.fired_a, remuda.fired_b = 0, 0
        remuda.on("tick", function() remuda.fired_a = remuda.fired_a + 1 end, { group = "a" })
        remuda.on("tick", function() remuda.fired_b = remuda.fired_b + 1 end, { group = "b" })

        remuda.emit("tick")
        remuda.emit("tick")
        assert(remuda.fired_a == 2, "group a must fire on every emit before clearing")
        assert(remuda.fired_b == 2, "group b must fire on every emit before clearing")

        remuda.clear_hooks({ group = "a" })
        remuda.emit("tick")
        remuda.emit("tick")
        assert(remuda.fired_a == 2, "a cleared group must not fire again")
        assert(remuda.fired_b == 4, "an untouched group must keep firing")

        local ok = pcall(remuda.clear_hooks, {})
        assert(not ok, "clear_hooks must refuse to run with no group")
    "#;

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

    let code = r#"
        local screen, dim = remuda.capture_styled("styled"), {}
        for _, row in ipairs(screen.rows) do
          if row[1] and row[1].text:find("^ghost") then -- the output, not the echo
            for _, span in ipairs(row) do
              if span.text:find("%S") then
                dim[#dim + 1] = span.text:match("%S+") .. "=" .. tostring(span.dim)
              end
            end
          end
        end
        local c = screen.cursor
        return table.concat(dim, " ") .. " cursor=" .. type(c.row) .. "," .. type(c.col) .. "," .. type(c.visible)
    "#;
    let got = script::eval_source(&path, "=styled-capture", code).expect("capture styled screen");
    assert_eq!(got, "ghost=true -plain=false cursor=number,number,boolean");
}

#[test]
fn input_line_empty_uses_styled_prompt_snapshots_and_returns_unknown_safely() {
    run_lua(
        "input-line-empty",
        r#"
        local original_capture = remuda.capture_styled
        local current
        remuda.capture_styled = function(name)
          assert(name == "fixture")
          if current == "capture-error" then error("capture failed") end
          return current
        end
        local function span(text, dim) return { text = text, dim = dim or false } end
        local function row(...)
          local spans = {}
          for _, text in ipairs({...}) do spans[#spans + 1] = type(text) == "table" and text or span(text) end
          return spans
        end
        local function screen(rows, cursor_row)
          cursor_row = cursor_row or 1
          local parts = {}
          for _, span in ipairs(rows[cursor_row] or {}) do parts[#parts + 1] = span.text or "" end
          local raw = table.concat(parts):gsub("\194\160", " ")
          local col = raw:sub(1, 3) == "│" and 5 or 3
          return { rows = rows, cursor = { row = cursor_row, col = col, visible = true } }
        end
        local function answer(opts)
          return remuda.input_line_empty("fixture", opts)
        end
        local function both(snapshot, kind, expected)
          current = snapshot
          local generic, generic_reason = answer()
          assert(generic == expected, "generic result: " .. tostring(generic) .. " / " .. tostring(generic_reason))
          local specific, specific_reason = answer({ kind = kind })
          assert(specific == expected, kind .. " result: " .. tostring(specific) .. " / " .. tostring(specific_reason))
        end

        -- Empty prompt forms for each kind are checked both with an explicit
        -- kind and through the generic parser on the exact same snapshot.
        both(screen({ row("❯ ") }), "shell", true)
        both(screen({ row("│ ❯ │") }), "claude", true) -- U+00A0 is Claude's empty prompt.
        both(screen({ row("> ") }), "codex", true)

        both(screen({ row("❯ typed command") }), "shell", nil)
        both(screen({ row("│ ❯ draft│"), row("│ continuation│"), row("╰ footer") }), "claude", nil)
        both(screen({ row("> draft"), row("3.2k tokens · context left") }), "codex", nil)

        current = screen({ row("❯ ", span("suggested text", true)) })
        assert(answer({ kind = "shell" }) == true)

        -- The visible Codex empty placeholder is recognized without opts.kind
        -- for any caller; explicit non-Codex policy retains Butler's behavior.
        current = screen({ row("> Ask Codex to do anything") })
        assert(answer() == true)
        assert(answer({ kind = "codex" }) == true)
        assert(answer({ kind = "shell" }) == nil)

        -- Codex status/trace rows below the cursor are footer area. A visible
        -- paste placeholder in the cursor composer is still content.
        both(screen({ row("> "), row("3.2k tokens · context left") }), "codex", true)
        current = screen({ row("> my draft · notes") })
        local footer_draft, footer_reason = answer({ kind = "codex" })
        assert(footer_draft == nil and footer_reason:find("visible text", 1, true))
        current = screen({ row("> "), row("gpt 5 · 40%") })
        -- known limit, see docs: rows below the cursor do not affect the result.
        assert(answer() == true)
        assert(answer({ kind = "codex" }) == true)
        assert(answer({ kind = "shell" }) == true)
        current = screen({ row("❯ "), row("? for shortcuts") })
        assert(answer({ kind = "shell" }) == true)
        assert(answer({ kind = "claude" }) == true)
        both(screen({ row("> "), row("2026-10-03T12:00:00Z INFO codex: startup trace") }), "codex", true)
        both(screen({ row("❯ [Pasted text #1 +5 lines]") }), "shell", nil)

        current = screen({ row("ordinary terminal output") })
        local unknown, reason = answer()
        assert(unknown == nil and type(reason) == "string" and reason:find("prompt glyph", 1, true))

        current = screen({ row("❯ ") })
        current.cursor.visible = false
        unknown, reason = answer()
        assert(unknown == nil and type(reason) == "string" and reason:find("hidden", 1, true))

        current = screen({ row("❯ ") })
        unknown, reason = answer({ kind = "gemini" })
        assert(unknown == nil and type(reason) == "string" and reason:find("opts.kind", 1, true))

        current = screen({ row("❯ ") })
        current.cursor.row = 2
        unknown, reason = answer()
        assert(unknown == nil and type(reason) == "string" and reason:find("outside", 1, true))

        current = "capture-error"
        unknown, reason = answer()
        assert(unknown == nil and type(reason) == "string" and reason:find("capture failed", 1, true))

        remuda.capture_styled = original_capture
        unknown, reason = remuda.input_line_empty("missing-session")
        assert(unknown == nil and type(reason) == "string" and reason:find("no such session", 1, true))

        local word = remuda._registry.input_line_empty
        assert(word and word.signature == "input_line_empty(session, opts?) -> true | nil, reason")
        assert(word.about:find("opts.kind", 1, true) and word.about:find("contiguous composer block", 1, true))
        assert(word.about:find("true means only that the cursor row matches the empty-prompt shape; callers must add per-kind checks", 1, true))
        assert(word.about:find("'? for shortcuts' for every kind", 1, true))
        assert(word.about:find("Unlike Butler's helper", 1, true))
        assert(word.about:find("continuation prompt after a blank row", 1, true))
        assert(word.about:find("rows below the cursor are not inspected", 1, true))
        "#,
    );
}

#[test]
fn input_line_empty_rejects_draft_content_above_the_cursor() {
    run_lua(
        "input-line-empty-ambiguous-rows",
        r#"
        local current
        remuda.capture_styled = function() return current end
        local function row(text) return { { text = text, dim = false } } end
        local function screen(rows, cursor_row)
          local raw = rows[cursor_row][1].text:gsub("\194\160", " ")
          local col = raw:sub(1, 3) == "│" and 5 or 3
          return { rows = rows, cursor = { row = cursor_row, col = col, visible = true } }
        end
        local function expect_unknown(snapshot, kind)
          current = snapshot
          local answer, reason = remuda.input_line_empty("fixture", { kind = kind })
          assert(answer == nil and type(reason) == "string", tostring(answer) .. " / " .. tostring(reason))
        end
        local function expect_empty(snapshot, kind)
          current = snapshot
          local answer, reason = remuda.input_line_empty("fixture", { kind = kind })
          assert(answer == true, tostring(answer) .. " / " .. tostring(reason))
        end

        local after_glyph = screen({ row("❯ ") }, 1)
        after_glyph.cursor.col = 2 -- the valid position before its optional space
        expect_empty(after_glyph, "shell")
        local plain_col_four = screen({ row("❯ ") }, 1)
        plain_col_four.cursor.col = 4
        expect_unknown(plain_col_four, "shell")
        local wrong_col = screen({ row("❯ ") }, 1)
        wrong_col.cursor.col = 1
        expect_unknown(wrong_col, "shell")

        local framed_col_four = screen({ row("│ ❯ │") }, 1)
        framed_col_four.cursor.col = 4
        expect_empty(framed_col_four, "claude")
        local framed_col_six = screen({ row("│ ❯ │") }, 1)
        framed_col_six.cursor.col = 6
        expect_unknown(framed_col_six, "claude")

        -- Column math uses text after dim spans are discarded, so an earlier
        -- dim prefix shifts the physical cursor beyond the accepted prompt columns.
        local dim_prefix = { rows = {{
          { text = "ghost ", dim = true }, { text = "❯ ", dim = false }
        }}, cursor = { row = 1, col = 9, visible = true } }
        expect_unknown(dim_prefix, "shell")
        -- Tabs are not stripped as prompt indentation; only ASCII spaces are.
        expect_unknown(screen({ row("\t❯ ") }, 1), "shell")
        -- A CJK glyph is not treated as whitespace before a supported prompt.
        expect_unknown(screen({ row("界❯ ") }, 1), "shell")
        -- NBSP is folded to one ASCII space before prompt and column checks.
        local nbsp_prefix = screen({ row(" ❯ ") }, 1)
        nbsp_prefix.cursor.col = 4
        expect_empty(nbsp_prefix, "shell")
        -- Frame recognition requires │ in the first screen column.
        expect_unknown(screen({ row("  │ ❯ ") }, 1), "claude")

        current = screen({ row("│ transcript"), row("╭ unrelated history"), row("❯ ") }, 3)
        local generic, generic_reason = remuda.input_line_empty("fixture")
        assert(generic == nil and generic_reason:find("non-blank rows", 1, true), "a stray │ must not enable Claude frame mode")

        expect_empty(screen({ row("ls output"), row(""), row("❯ ") }, 3), "shell")
        expect_empty(screen({
          row("history"), row(""), row("╭──────╮"), row("│ ❯  │"), row("╰──────╯"), row("? for shortcuts")
        }, 4), "claude")
        expect_empty(screen({ row("transcript line"), row(""), row("> Ask Codex to do anything"), row("gpt 5 · 40%") }, 3), "codex")
        -- known limit, see docs: a blank row inside a composer block hides prior draft text,
        -- so a later continuation prompt can still be reported as empty.
        expect_empty(screen({ row("text"), row(""), row("> ") }, 3), "codex")

        expect_unknown(screen({ row("❯ draft"), row("❯ ") }, 2), "shell")
        expect_unknown(screen({ row("❯ draft"), row("> "), row("❯ ") }, 3), "shell")
        -- A glyph-less PS1 above a PS2 row is still ambiguous.
        expect_unknown(screen({ row("user@host$ node"), row("> ") }, 2), "shell")
        expect_unknown(screen({ row("❯ "), row("continued draft"), row("ordinary row") }, 3), "shell")
        -- In a Claude frame the first prompt row anchors the composer.
        expect_unknown(screen({ row("│ ❯ draft│"), row("│ ❯ │"), row("╰ footer") }, 2), "claude")
        -- Codex's placeholder does not hide text on a later composer row.
        expect_unknown(screen({ row("> Ask Codex to do anything"), row("continued draft") }, 2), "codex")
        "#,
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
        r#"
        local name, instance = remuda.session.new("team-lua", {})
        assert(name == "team-lua", "session.new name")
        assert(type(instance) == "string" and #instance > 0, "session.new instance")
        assert(remuda.session.team(name, instance, {
          agent_kind = "codex",
          model = "gpt-6.1",
          leader = { name = name, instance_id = instance },
          depth = 1,
        }))

        local function row_named(wanted)
          for _, item in ipairs(remuda.session.list()) do
            if item.name == wanted then return item end
          end
        end
        local row = row_named(name)
        assert(row and row.team, "team missing from session.list")
        assert(row.team.agent_kind == "codex")
        assert(row.team.model == "gpt-6.1")
        assert(row.team.leader.name == name and row.team.leader.instance_id == instance)
        assert(row.team.depth == 1)

        local ok, err = remuda.session.team(name, "stale-instance", { model = "x" })
        assert(ok == nil and type(err) == "string", "stale instance must be refused")
        local ok2, err2 = remuda.session.team(name, instance, { depth = 21 })
        assert(ok2 == nil and type(err2) == "string", "depth 21 must be refused")

        assert(remuda.session.team(name, instance, {
          model = "gpt-6.2",
          leader = { name = "ghost", instance_id = "ghost" },
          depth = 2,
        }))
        row = row_named(name)
        assert(row.team.model == "gpt-6.2")
        assert(row.team.leader == nil, "stale leader must be omitted")

        assert(remuda.session.team(name, instance, nil))
        row = row_named(name)
        assert(row.team == nil, "cleared team must be absent")
        "#,
    );
}
