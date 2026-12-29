//! `remuda` — a pty manager you can attach to, and script.
//!
//! Bare `remuda` opens the herd. Four verbs survive being typed at a shell, and
//! a verb earns one only if it needs a terminal, must survive the shell's own
//! quoting, or renders for a human in a way the Lua image cannot:
//!
//! ```text
//!   remuda                        the TUI — the herd, and a session to ride
//!   remuda run [-n name] <argv…>  start a program and ride it, in one act
//!   remuda attach <name>          hand this terminal over; Ctrl-\ detaches
//!   remuda ls                     list this node's sessions
//!   remuda send <name> <text>     deliver one instruction, body and Enter
//! ```
//!
//! Everything else — `new`, `close`, `capture`, `insert`, `key`, `click` — lives
//! in the Lua image, reached by `-e`, `remuda lua <file>`, or `remuda mcp`. The
//! state-creating commands start the daemon on first use; read-only commands
//! require it to be running already. `-s` names one. See `USAGE`.

use remuda::cluster::listener_config::{ListenerBind, ListenerConfig};
use remuda::cluster::transport::advertise_addr::CLUSTER_DEFAULT_PORT;
use remuda::connection::local::Left;
use remuda::{daemon, dist, terminal_size, BUSY_RETRY_MESSAGE};
use remuda_core::protocol::{Request, Response};
use remuda_core::session::registry::SessionSummary;
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(unix)]
use std::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
static JOIN_INTERRUPTED: AtomicBool = AtomicBool::new(false);

static UPDATE_NOTICE_EMITTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
static JOIN_INTERRUPT_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn record_join_interrupt(signal: libc::c_int) {
    let _ = JOIN_INTERRUPT_SIGNAL.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
    JOIN_INTERRUPTED.store(true, Ordering::Release);
}

#[path = "remuda/agent/mod.rs"]
mod agent;
#[path = "remuda/browser.rs"]
mod browser;
#[path = "remuda/butler_tunnel.rs"]
mod butler_tunnel;
#[path = "remuda/cluster_publish.rs"]
mod cluster_publish;
#[path = "remuda/component_inventory.rs"]
mod component_inventory;
#[path = "remuda/onboarding.rs"]
mod onboarding;
#[path = "remuda/private_dir.rs"]
mod private_dir;
#[path = "remuda/workspace_tui.rs"]
mod workspace_tui;

fn main() -> ExitCode {
    // A reload candidate that re-executed itself to look like the daemon.
    // Cleared first, while one thread runs, so no session inherits it.
    #[cfg(unix)]
    if let Some(socket) = std::env::var_os(remuda::reload::CANDIDATE_ENV) {
        std::env::remove_var(remuda::reload::CANDIDATE_ENV);
        if remuda::reload::handoff_fd_is_socket() {
            return reload_candidate(Path::new(&socket));
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if starts_interactive_client(&args) {
        return run_cli(args);
    }

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !should_suppress_stdout_broken_pipe_panic(std::thread::current().name(), info.payload())
        {
            previous_hook(info);
        }
    }));
    match std::panic::catch_unwind(|| run_cli(args)) {
        Ok(code) => code,
        Err(payload)
            if should_suppress_stdout_broken_pipe_panic(
                std::thread::current().name(),
                payload.as_ref(),
            ) =>
        {
            ExitCode::from(141)
        }
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn starts_interactive_client(args: &[String]) -> bool {
    let mut words = vec!["__dispatch".to_owned()];
    words.extend(args.iter().cloned());
    let argv = words.iter().map(String::as_str).collect::<Vec<_>>();
    let report = remuda::cli_parse::parse_passthrough(&dispatch_cli_spec(), &argv);
    if !report.ok {
        return false;
    }
    if cli_flag(&report.values, "help") {
        return false;
    }
    if report
        .values
        .get("eval")
        .and_then(serde_json::Value::as_str)
        .is_some()
    {
        return false;
    }
    let command_args = cli_positional_words(&report.values, "ARGS");
    let command_args = if cli_flag(&report.values, "version") {
        vec!["--version"]
    } else {
        command_args
    };
    match command_args.first().copied() {
        None => true,
        Some(
            "browser" | "daemon" | "run" | "attach" | "_codex_tui" | "_opencode_tui"
            | "_claude_channel",
        ) => true,
        Some("cluster") => command_args.get(1).is_some_and(|verb| *verb == "remote"),
        _ => false,
    }
}

fn is_stdout_broken_pipe_panic(payload: &(dyn std::any::Any + Send)) -> bool {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    message.is_some_and(|message| {
        message.starts_with("failed printing to stdout:") && message.contains("Broken pipe")
    })
}

fn should_suppress_stdout_broken_pipe_panic(
    thread_name: Option<&str>,
    payload: &(dyn std::any::Any + Send),
) -> bool {
    thread_name == Some("main") && is_stdout_broken_pipe_panic(payload)
}

fn run_cli(args: Vec<String>) -> ExitCode {
    let flags = match checked_cli_flags(&args) {
        Ok(flags) => flags,
        Err(code) => return code,
    };
    if flags.help_requested {
        return help_command();
    }
    let server = flags.server.as_str();
    let stdin_enabled = flags.stdin_enabled;
    let eval_code = flags.eval_code.as_deref();
    let argv: Vec<&str> = eval_code.map_or_else(
        || flags.args.iter().map(String::as_str).collect(),
        |code| vec!["-e", code],
    );

    if let ["upgrade", args @ ..] = argv.as_slice() {
        if let Some(exit) = upgrade_inventory(args, server, stdin_enabled) {
            return exit;
        }
    }
    if let ["butler", "tunnel", rest @ ..] = argv.as_slice() {
        if stdin_enabled {
            return fail("--stdin is not supported for remuda butler tunnel");
        }
        return butler_tunnel::run(server, &daemon::socket_path(server), rest);
    }
    if argv.first() == Some(&"app") {
        if stdin_enabled {
            return fail("--stdin is not supported for remuda app");
        }
        return app_command(&argv[1..]);
    }
    if matches!(argv.as_slice(), ["mod"] | ["mod", "-h" | "--help" | "help"]) {
        if stdin_enabled {
            return fail("--stdin is not supported for remuda mod inventory");
        }
        if argv.len() == 1 {
            return component_inventory::mods();
        }
        print!("{MOD_HELP}");
        return ExitCode::SUCCESS;
    }
    if argv.first() == Some(&"browser") {
        return browser::run(&argv[1..], server, stdin_enabled);
    }
    if argv.first() == Some(&"_browser-workspace") {
        if stdin_enabled || argv.len() != 1 {
            return fail("invalid browser workspace arguments");
        }
        return match remuda::connection::gateway::serve_workspace(&daemon::socket_path(server)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(format!("browser workspace: {error}")),
        };
    }
    if argv.first() == Some(&"tray") {
        if stdin_enabled || server != "default" {
            return fail("remuda tray supports the default profile and does not accept --stdin");
        }
        return tray_command(&argv[1..]);
    }

    // GUI is a client of an existing daemon; launching it must not probe,
    // start, reload, or initialize the daemon or cluster.
    if argv.first() == Some(&"gui") {
        match remuda::packages::subcommand_checked("gui") {
            Ok(Some(_)) => (), // Preserve an installed mod's existing command.
            Ok(None) if remuda::packages::half_installed("gui").is_some() => (),
            Ok(None) => {
                if stdin_enabled {
                    return fail("--stdin is not supported for remuda gui");
                }
                return gui_command(server, &argv[1..]);
            }
            Err(error) => return fail(format!("cannot determine whether a mod owns gui: {error}")),
        }
    }

    if let Some(exit) = preflight_command(&argv) {
        return exit;
    }

    let path = daemon::socket_path(server);

    if argv.is_empty() && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        announce_update(&argv);
        return onboarding::open(server, &path);
    }
    if let ["run", args @ ..] = argv.as_slice() {
        return run_session(server, &path, args);
    }
    if let Err(error) = prepare_command(&argv, &path) {
        return fail(error);
    }
    dispatch_cli_command(server, &path, &argv, stdin_enabled, eval_code)
}

fn upgrade_inventory(args: &[&str], server: &str, stdin_enabled: bool) -> Option<ExitCode> {
    let mode = args
        .iter()
        .copied()
        .find(|mode| matches!(*mode, "--list" | "--status" | "--status-json"))?;
    if args.iter().any(|arg| matches!(*arg, "--help" | "-h")) {
        print!("{UPGRADE_HELP}");
        return Some(ExitCode::SUCCESS);
    }
    if args.len() != 1 || stdin_enabled {
        return Some(fail(format!(
            "upgrade {mode} is read-only and must be used on its own.\nNext: run `remuda upgrade {mode}` to inspect, or `remuda upgrade --help` for installation options."
        )));
    }
    Some(if mode == "--list" {
        component_inventory::upgrades()
    } else {
        component_inventory::status(
            server,
            &daemon::socket_path(server),
            mode == "--status-json",
        )
    })
}

fn app_command(args: &[&str]) -> ExitCode {
    if args.is_empty() {
        return component_inventory::apps();
    }
    const USAGE: &str = "Usage: remuda app\n       remuda app <browser|tui|tray> install|upgrade [--channel stable|nightly]\n       remuda app <browser|tui|tray> rollback";
    if matches!(
        args,
        ["-h" | "--help" | "help"]
            | ["browser" | "tui" | "tray"]
            | ["browser" | "tui" | "tray", "-h" | "--help" | "help"]
    ) {
        println!("{USAGE}\nManage Browser, TUI and Tray separately from the daemon and its mods.");
        return ExitCode::SUCCESS;
    }
    let (app, install, channel) = match args {
        [app, "install" | "upgrade"] => (*app, true, None),
        [app, "install" | "upgrade", "--channel", channel] if dist::is_channel(channel) => {
            (*app, true, Some(*channel))
        }
        [app, "rollback"] => (*app, false, None),
        _ => return fail(USAGE),
    };
    let result = match app {
        "tui" if install => dist::browser::tui::install(channel),
        "tui" => dist::browser::tui::rollback(),
        "tray" if install => dist::browser::tray::install(channel),
        "tray" => dist::browser::tray::rollback(),
        "browser" => browser_app(install, channel),
        _ => return fail(USAGE),
    };
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

#[cfg(any(target_os = "macos", windows))]
fn browser_app(install: bool, channel: Option<&str>) -> Result<String, String> {
    let cli = std::env::current_exe()
        .map_err(|error| format!("cannot locate the Remuda CLI: {error}"))?;
    if install {
        dist::browser::install(&cli, channel)
    } else {
        dist::browser::rollback(&cli)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn browser_app(_: bool, _: Option<&str>) -> Result<String, String> {
    Err("The native Remuda Browser is supported on macOS and Windows".into())
}

fn gui_command(server: &str, args: &[&str]) -> ExitCode {
    if let Err(code) = ensure_no_args("gui", args) {
        return code;
    }
    if server != "default" {
        return fail("remuda gui currently supports only the default server");
    }
    launch_gui()
}

fn tray_command(args: &[&str]) -> ExitCode {
    if matches!(args, ["-h" | "--help" | "help"]) {
        println!("Usage: remuda tray\nStart the desktop tray for Remuda Node and Browser.");
        return ExitCode::SUCCESS;
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        use remuda::workspace::desktop_tray;
        let cli = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => return fail(format!("cannot find installed Remuda: {error}")),
        };
        let result = match args {
            [] => desktop_tray::spawn(&cli),
            ["--foreground"] => match dist::browser::tray::launch_path(&cli) {
                Ok(Some(app)) => run_installed_tray(&app, &cli),
                Ok(None) => desktop_tray::run(Some(&cli), None).map_err(|error| error.to_string()),
                Err(error) => Err(error),
            },
            _ => return fail("Usage: remuda tray"),
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(format!("tray: {error}")),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        if let Err(code) = ensure_no_args("tray", args) {
            return code;
        }
        fail("the Remuda tray is available on macOS and Windows")
    }
}

#[cfg(any(target_os = "macos", windows))]
fn run_installed_tray(app: &Path, cli: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(app);
    command.env(dist::TRAY_CLI_ENV, cli);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let status = command.status().map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("standalone Tray exited with {status}"))
    }
}

#[cfg(any(target_os = "macos", windows))]
fn launch_gui() -> ExitCode {
    #[cfg(target_os = "macos")]
    use std::os::unix::process::CommandExt;
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return fail(format!("cannot locate remuda-gui: {error}")),
    };
    let sibling = match dist::browser::launch_path(&executable, dist::BUILD_VERSION) {
        Ok(Some(path)) => path,
        Ok(None) => executable.with_file_name(dist::browser::EXECUTABLE),
        Err(error) => return fail(format!("cannot locate managed GUI: {error}")),
    };
    let mut command = std::process::Command::new(&sibling);
    #[cfg(target_os = "macos")]
    let error = command.exec();
    #[cfg(windows)]
    let error = match command.spawn() {
        Ok(_) => return ExitCode::SUCCESS,
        Err(error) => error,
    };
    if error.kind() == std::io::ErrorKind::NotFound {
        fail(format!("GUI executable is not installed beside remuda at {}. Run `remuda app browser install`.", sibling.display()))
    } else {
        fail(format!(
            "cannot launch GUI at {}: {error}",
            sibling.display()
        ))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn launch_gui() -> ExitCode {
    fail("remuda gui is supported on macOS and Windows")
}

/// Hidden native verbs are not user-facing CLI commands. One role function
/// keeps the top-level dispatcher small and lets each protocol add a verb
/// without growing the public command match.
fn dispatch_native_verb(verb: &str, rest: &[&str]) -> Option<ExitCode> {
    Some(match verb {
        "_codex_tui" => agent::codex::tui::run(rest),
        "_codex_watch" => run_codex_watch_cli(rest),
        "_opencode_adopt" => agent::opencode::adopt::run(rest),
        "_opencode_tui" => agent::opencode::tui::run(rest),
        #[cfg(unix)]
        "_claude_channel" => agent::claude::channel::run(rest),
        #[cfg(not(unix))]
        "_claude_channel" => {
            eprintln!("remuda: Claude channel requires macOS or Linux");
            ExitCode::FAILURE
        }
        #[cfg(unix)]
        "_claude_notice" => agent::claude::channel::run_notice(rest),
        #[cfg(not(unix))]
        "_claude_notice" => {
            println!(
                "{{\"outcome\":\"definitely_not_written\",\"reason\":\"unsupported_platform\"}}"
            );
            ExitCode::SUCCESS
        }
        "_agent_notice" => agent::notice::run(rest),
        "_agent_recovery_locator" => agent::recovery::run(rest),
        "_native_permissions" => agent::permissions::run(rest),
        "_codex_inline" => agent::codex::app_server::run_inline(rest),
        "_codex_notice" => agent::codex::app_server::run(rest),
        "_codex_adopt" => agent::codex::app_server::run_adopt(rest),
        "_opencode_watch" => run_opencode_watch_cli(rest),
        _ => return None,
    })
}

fn dispatch_cli_command(
    server: &str,
    path: &Path,
    argv: &[&str],
    stdin_enabled: bool,
    eval_code: Option<&str>,
) -> ExitCode {
    if let Some(code) = eval_code {
        return with_daemon(server, path, |path| eval_once(path, code));
    }
    let (command, rest) = argv
        .split_first()
        .map(|(command, rest)| (*command, rest))
        .unwrap_or(("", &[]));
    if let Some(code) = dispatch_native_verb(command, rest) {
        return code;
    }
    match command {
        "" | "-h" | "--help" => help_command(),
        "help" => help_topic(server, path, rest),
        "version" | "--version" | "-V" => version_command(server, path, rest),
        "doctor" => doctor_command(server, path, rest),
        "force-close" => force_close_command(path, rest),
        "upgrade" => run_upgrade(path, rest),
        "daemon" => daemon_command(server, path, rest),
        "stop" => stop(server, path, rest),
        "reload" => reload_command(server, path, rest),
        "ls" => ls_command(server, path, rest),
        "resize" => resize_command(server, path, rest),
        "send" => send_command(server, path, rest),
        "attach" => attach_command(server, path, rest),
        "lua" => lua_command(server, path, rest),
        "exec" => exec_cli_command(server, path, rest),
        "cluster" => cluster_command(server, path, rest),
        "drive" => remuda::drive::commands::run(server, path, rest, "drive"),
        "vfs" => remuda::drive::commands::run(server, path, rest, "vfs"),
        "db" => remuda::db_cli::run(server, path, rest),
        "mod" => match rest.first().copied() {
            Some("install") => mod_install_command(server, path, &rest[1..]),
            Some("list") => mod_list_command(&rest[1..]),
            Some("info") => mod_info_command(&rest[1..]),
            Some("test") => mod_test_command(&rest[1..]),
            Some("upgrade" | "update") => mod_update_command(server, path, &rest[1..]),
            Some("remove") => mod_remove_command(&rest[1..]),
            Some(verb) => unknown_mod_command(verb),
            None => unreachable!("bare mod is handled before dispatch"),
        },
        "doc" => doc_command(server, path, rest),
        "repl" => match ensure_no_args("repl", rest) {
            Err(code) => code,
            Ok(()) => with_daemon(server, path, repl),
        },
        "mcp" if matches!(rest, ["--workspace", _]) => {
            match remuda::mcp::workspace::serve(path, Path::new(rest[1])) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("workspace MCP: {error}")),
            }
        }
        "mcp" if rest == ["--butler"] => match remuda::mcp::butler::serve(path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(format!("butler MCP: {error}")),
        },
        "mcp" if matches!(rest, ["--butler", "--events" | "--result-events"]) => {
            match remuda::mcp::butler::serve_events(path, rest[1] == "--result-events") {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("butler MCP events: {error}")),
            }
        }
        "mcp" => match ensure_no_args("mcp", rest) {
            Err(code) => code,
            Ok(()) => with_daemon(server, path, |path| {
                let capability = std::env::var("REMUDA_SESSION_CAPABILITY")
                    .ok()
                    .filter(|token| !token.is_empty());
                match remuda::mcp::serve_with_capability(path, capability.as_deref()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => fail(format!("mcp: {e}")),
                }
            }),
        },
        "_print_lines" => run_print_lines_cli(rest),
        command
            if remuda::packages::valid_component(command)
                && remuda::packages::has_subcommand(command) =>
        {
            extension_command(server, path, command, rest, stdin_enabled)
        }
        _ => {
            let word = command;
            if !remuda::packages::valid_component(word) {
                unknown_command(word)
            } else {
                match remuda::packages::half_installed(word) {
                    Some(message) => fail(message),
                    None => unknown_command(word),
                }
            }
        }
    }
}

fn run_codex_watch(parent_pid: &str, process_group: &str) -> ExitCode {
    match (parent_pid.parse::<i32>(), process_group.parse::<i32>()) {
        (Ok(parent_pid), Ok(process_group)) => {
            agent::codex::tui::watch_parent(parent_pid, process_group)
        }
        _ => fail("invalid Codex app-server watch parameters"),
    }
}

fn run_opencode_watch(parent_pid: &str, server_pid: &str) -> ExitCode {
    match (parent_pid.parse::<i32>(), server_pid.parse::<i32>()) {
        (Ok(parent_pid), Ok(server_pid)) => {
            agent::opencode::tui::watch_parent(parent_pid, server_pid)
        }
        _ => fail("invalid OpenCode server watch parameters"),
    }
}

fn ensure_no_args(verb: &str, args: &[&str]) -> Result<(), ExitCode> {
    let about = match verb {
        "help" => "Show Remuda commands and quick examples. Example: remuda help",
        "version" => "Print the version of this CLI binary. Example: remuda version",
        "doctor" => "Show CLI, daemon and session host storage diagnostics",
        "daemon" => "Start or run a local daemon explicitly",
        "gui" => "Open the separately built read-only GUI for the default server",
        "ls" => "List sessions for the selected server. Example: remuda ls",
        "repl" => {
            "Evaluate Lua in the persistent daemon image, one line at a time. Example: remuda repl"
        }
        "mcp" => "Serve the daemon image over MCP using stdin and stdout",
        _ => "Run this command",
    };
    parse_top_level_cli(
        &simple_cli_spec(verb, about, vec![], vec![], &format!("remuda {verb}")),
        verb,
        args,
    )
    .map(|_| ())
}

fn ls_cli_spec() -> remuda::cli_parse::Spec {
    simple_cli_spec(
        "ls",
        "List sessions for the selected server. Example: remuda ls",
        vec![],
        vec![remuda::cli_parse::OptionSpec {
            long: "json".into(),
            short: None,
            value: None,
            help: "Print the session list as JSON".into(),
            global: false,
            required: false,
            repeat_policy: Default::default(),
        }],
        "remuda ls [--json]",
    )
}

fn ls_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&ls_cli_spec(), "ls", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let json = cli_flag(&values, "json");
    with_existing_daemon(server, path, |path| list_sessions(path, json))
}

fn version_cli_spec() -> remuda::cli_parse::Spec {
    simple_cli_spec(
        "version",
        "Print the version of this CLI binary. Example: remuda version",
        vec![],
        vec![remuda::cli_parse::OptionSpec {
            long: "hosts".into(),
            short: None,
            value: None,
            help: "Also print the running daemon's build and each session host's build".into(),
            global: false,
            required: false,
            repeat_policy: Default::default(),
        }],
        "remuda version --hosts",
    )
}

/// Plain `version` never touches the daemon. `--hosts` asks the running one:
/// hosts outlive daemons, so one daemon can serve hosts of several builds.
fn version_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&version_cli_spec(), "version", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    println!("remuda {}", dist::BUILD_VERSION);
    if !mod_cli_flag(&values, "hosts") {
        return ExitCode::SUCCESS;
    }
    with_existing_daemon(server, path, |path| {
        let daemon = match remuda::connection::local::request(path, &Request::Version) {
            Ok(Response::Value(build)) => build,
            Ok(other) => return fail(format!("daemon version: unexpected reply {other:?}")),
            Err(error) => return fail(error),
        };
        let hosts = match remuda::connection::local::request(path, &Request::SessionHostBuilds) {
            Ok(Response::SessionHostBuilds(hosts)) => Some(hosts),
            Ok(Response::Error(_)) => None,
            Ok(other) => return fail(format!("session host builds: unexpected reply {other:?}")),
            Err(error) => return fail(error),
        };
        for line in host_build_lines(&daemon, hosts.as_deref()) {
            println!("{line}");
        }
        ExitCode::SUCCESS
    })
}

fn doctor_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    if let Err(code) = ensure_no_args("doctor", args) {
        return code;
    }
    println!("Server: {server}");
    println!("CLI (this invocation): {}", dist::BUILD_VERSION);
    println!("Daemon endpoint: {}", path.display());
    let request = |request| {
        remuda::connection::local::request_with_timeout(
            path,
            request,
            std::time::Duration::from_secs(2),
        )
    };
    match request(&Request::Version) {
        Ok(Response::Value(build)) => println!("Daemon (running): {build}"),
        Err(error) if remuda::connection::ipc::may_start_daemon(path, &error) => {
            println!("Daemon (running): not running");
            return ExitCode::SUCCESS;
        }
        Err(error) => return fail(format!("daemon version: {error}")),
        Ok(_) => return fail("daemon returned an unexpected version response"),
    }
    match request(&Request::HostStoragePaths) {
        Ok(Response::HostStoragePaths {
            inventory,
            sockets,
            inventory_error,
        }) => {
            println!(
                "Host inventory: {}",
                inventory.as_deref().unwrap_or("unavailable")
            );
            if let Some(error) = inventory_error {
                println!("Inventory detail: {error}");
            }
            println!(
                "Host sockets: {}",
                sockets.as_deref().unwrap_or("unavailable")
            );
        }
        Err(error) => println!("Host storage paths: unavailable ({error})"),
        Ok(_) => println!("Host storage paths: unavailable from this daemon"),
    }
    ExitCode::SUCCESS
}

fn force_close_command(path: &Path, args: &[&str]) -> ExitCode {
    use remuda::cli_parse::{ArgSpec, OptionSpec};
    let spec = simple_cli_spec(
        "force-close",
        "Force-close a local macOS session or release its stale reservation",
        vec![ArgSpec {
            name: "SESSION".into(),
            help: "Exact session name".into(),
            multiple: false,
            required: true,
        }],
        vec![OptionSpec {
            long: "yes".into(),
            short: None,
            value: None,
            help: "Confirm forced termination".into(),
            global: false,
            required: true,
            repeat_policy: Default::default(),
        }],
        "remuda force-close SESSION --yes",
    );
    let arguments = match parse_top_level_cli(&spec, "force-close", args) {
        Ok(arguments) => arguments,
        Err(code) => return code,
    };
    if !cfg!(target_os = "macos") {
        return fail("force close is available on macOS only");
    }
    let Some(name) = arguments.get("SESSION").and_then(serde_json::Value::as_str) else {
        return fail("force close requires a session name");
    };
    if !cli_flag(&arguments, "yes") {
        return fail("force close requires --yes");
    }
    let request = |request| {
        remuda::connection::local::request_with_timeout(
            path,
            request,
            std::time::Duration::from_secs(8),
        )
    };
    let sessions = match request(&Request::List) {
        Ok(Response::Sessions(sessions)) => sessions,
        Ok(Response::Error(error)) => return fail(error),
        Ok(_) => return fail("unexpected session list response"),
        Err(error) => return fail(error),
    };
    let Some(instance_id) = sessions
        .into_iter()
        .find(|session| session.name == name)
        .and_then(|session| session.instance_id)
    else {
        return fail("the selected session instance is unavailable or no longer listed");
    };
    match request(&Request::ForceClose {
        name: name.into(),
        instance_id,
        confirm: true,
    }) {
        Ok(Response::Ok) => {
            println!("Force-closed {name}");
            ExitCode::SUCCESS
        }
        Ok(Response::Error(error)) => fail(error),
        Ok(_) => fail("unexpected force-close response"),
        Err(error) => fail(error),
    }
}

/// `daemon BUILD`, then one `host NAME BUILD` line per host-backed session.
/// `None` is a daemon from before `SessionHostBuilds`.
fn host_build_lines(
    daemon: &str,
    hosts: Option<&[remuda_core::protocol::HostBuild]>,
) -> Vec<String> {
    let mut lines = vec![format!("daemon {daemon}")];
    let Some(hosts) = hosts else {
        lines.push("hosts unknown (the daemon predates this query)".into());
        return lines;
    };
    for host in hosts {
        lines.push(match &host.build {
            Some(build) if build == daemon => format!("host {} {build}", host.name),
            Some(build) => format!("host {} {build} (not the daemon's build)", host.name),
            None => format!("host {} unreachable", host.name),
        });
    }
    lines
}

fn reload_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::OptionSpec;
    let option = |long: &str, value: Option<&str>, help: &str| OptionSpec {
        long: long.into(),
        short: None,
        value: value.map(str::to_owned),
        help: help.into(),
        global: false,
        required: false,
        repeat_policy: Default::default(),
    };
    simple_cli_spec(
        "reload",
        "Replace the running daemon with this remuda, keeping host-backed sessions \
         and the socket. Example: remuda reload",
        vec![],
        vec![
            option(
                "check",
                None,
                "Start the new daemon as a candidate, report what it sees, change nothing",
            ),
            option(
                "binary",
                Some("PATH"),
                "The remuda to reload into (default: this one)",
            ),
        ],
        "remuda reload",
    )
}

/// The target is this CLI's own binary unless `--binary` names one: the
/// freshly installed remuda, never the daemon's own (possibly replaced) file.
fn reload_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&reload_cli_spec(), "reload", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let binary = match values.get("binary").and_then(serde_json::Value::as_str) {
        Some(binary) => PathBuf::from(binary),
        None => match daemon_binary_for_cli() {
            Ok(exe) => exe,
            Err(error) => return fail(error),
        },
    };
    if binary.to_string_lossy().ends_with(" (deleted)") {
        return fail(format!(
            "{} was replaced since this command started; run the installed remuda",
            binary.display()
        ));
    }
    let binary = match binary.canonicalize() {
        Ok(binary) => binary,
        Err(error) => return fail(format!("reload target {}: {error}", binary.display())),
    };
    let request = Request::Reload {
        binary: binary.to_string_lossy().into_owned(),
        check: mod_cli_flag(&values, "check"),
    };
    with_existing_daemon(server, path, |path| {
        // Reload is Unix-only; a Windows daemon refuses it and never says
        // `reloaded:`, so nothing here is checked there.
        #[cfg(unix)]
        let before = remuda::reload::post_check::ReloadBaseline::capture(path);
        match remuda::connection::local::request(path, &request) {
            Ok(Response::Value(report)) => {
                println!("{report}");
                if report.starts_with("reloaded:") {
                    #[cfg(unix)]
                    return reload_post_check(path, &report, &before);
                    #[cfg(windows)]
                    return ExitCode::SUCCESS;
                }
                if report.starts_with("ready:") {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            // The client words a request the daemon cannot read as skew and
            // says `remuda stop`, which would end every session: not here.
            Ok(Response::Error(reason)) if reason.contains("unknown variant `Reload`") => fail(
                "the running daemon predates `remuda reload`, so it cannot hand its \
                 sessions over; they keep running on it",
            ),
            Ok(Response::Error(reason)) => fail(reason),
            Ok(other) => fail(format!("reload: unexpected reply {other:?}")),
            Err(error) => fail(error),
        }
    })
}

/// After a reload: the new daemon answers as the target build, lists every
/// host the reload moved, and loaded its `init.lua`.
#[cfg(unix)]
fn reload_post_check(
    path: &Path,
    report: &str,
    before: &remuda::reload::post_check::ReloadBaseline,
) -> ExitCode {
    use remuda::reload::post_check::{post_check, CONFIG_DEADLINE};
    let checked = post_check(path, report, before, CONFIG_DEADLINE);
    for line in &checked.lines {
        println!("{line}");
    }
    if checked.ok {
        ExitCode::SUCCESS
    } else {
        fail("the reload went through, but the new daemon failed a check above")
    }
}

fn lua_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::ArgSpec;
    simple_cli_spec(
        "lua",
        "Run a Lua script in the daemon's living image. Example: remuda lua task.lua",
        vec![ArgSpec {
            name: "SCRIPT".into(),
            help: "Lua script file".into(),
            multiple: false,
            required: true,
        }],
        vec![],
        "remuda lua SCRIPT",
    )
}

fn lua_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&lua_cli_spec(), "lua", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let script = values
        .get("SCRIPT")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    with_daemon(server, path, |path| {
        match remuda::script::run(path, Path::new(script)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(error),
        }
    })
}

fn exec_cli_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    use remuda::cli_parse::ArgSpec;
    let spec = simple_cli_spec(
        "exec",
        "Run an installed Lua mod. Example: remuda exec butler",
        vec![ArgSpec {
            name: "NAME".into(),
            help: "Installed mod name".into(),
            multiple: false,
            required: true,
        }],
        vec![],
        "remuda exec NAME",
    );
    let values = match parse_top_level_cli(&spec, "exec", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = values
        .get("NAME")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    with_daemon(server, path, |path| exec_command(path, name))
}

fn run_codex_watch_cli(args: &[&str]) -> ExitCode {
    use remuda::cli_parse::ArgSpec;
    let spec = simple_cli_spec(
        "_codex_watch",
        "Internal process-group watcher",
        vec![
            ArgSpec {
                name: "PARENT_PID".into(),
                help: "Parent process ID".into(),
                multiple: false,
                required: true,
            },
            ArgSpec {
                name: "PROCESS_GROUP".into(),
                help: "App-server process group ID".into(),
                multiple: false,
                required: true,
            },
        ],
        vec![],
        "remuda _codex_watch PARENT_PID PROCESS_GROUP",
    );
    let values = match parse_top_level_cli(&spec, "_codex_watch", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    run_codex_watch(
        values
            .get("PARENT_PID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        values
            .get("PROCESS_GROUP")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    )
}

fn run_opencode_watch_cli(args: &[&str]) -> ExitCode {
    use remuda::cli_parse::ArgSpec;
    let spec = simple_cli_spec(
        "_opencode_watch",
        "Internal OpenCode server watcher",
        vec![
            ArgSpec {
                name: "PARENT_PID".into(),
                help: "Parent process ID".into(),
                multiple: false,
                required: true,
            },
            ArgSpec {
                name: "SERVER_PID".into(),
                help: "Server process group ID".into(),
                multiple: false,
                required: true,
            },
        ],
        vec![],
        "remuda _opencode_watch PARENT_PID SERVER_PID",
    );
    let values = match parse_top_level_cli(&spec, "_opencode_watch", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    run_opencode_watch(
        values
            .get("PARENT_PID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        values
            .get("SERVER_PID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    )
}

fn run_print_lines_cli(args: &[&str]) -> ExitCode {
    use remuda::cli_parse::ArgSpec;
    let spec = simple_cli_spec(
        "_print_lines",
        "Internal process test helper",
        vec![
            ArgSpec {
                name: "COUNT".into(),
                help: "Number of lines".into(),
                multiple: false,
                required: true,
            },
            ArgSpec {
                name: "DELAY_MS".into(),
                help: "Delay between lines in milliseconds".into(),
                multiple: false,
                required: true,
            },
        ],
        vec![],
        "remuda _print_lines COUNT DELAY_MS",
    );
    let values = match parse_top_level_cli(&spec, "_print_lines", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    print_lines(
        values
            .get("COUNT")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        values
            .get("DELAY_MS")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    )
}

#[allow(dead_code)]
const DETAILED_USAGE: &str = "\
remuda — a pty manager you can attach to

  remuda                        open the herd (a terminal is required)
  remuda run [-n name] <argv…>  start a program and ride it, in one act
  remuda attach <name> [--mouse=false] hand this terminal over; Ctrl-\\ detaches (2 = attached elsewhere)
  remuda ls                     list sessions
  remuda send <name> <text>     deliver one instruction (body + Enter)

  remuda lua <script.lua>       run a Lua script in the daemon's living image
  remuda exec <name>            run an installed Lua mod
  remuda butler                 run the installed Butler mod
  remuda butler help             show Butler coordination commands
  remuda butler sessions         list Butler-managed agent sessions
  remuda butler launch KIND [N]  launch a claude or codex session
  remuda butler send FROM TO MSG queue a message for an agent
  remuda butler inbox NAME       drain an agent's queued messages
  remuda --stdin MOD [ARGS…]      opt in to passing up to 1 MiB of stdin to the mod
  remuda MOD ... -                a literal '-' argument also opts in to stdin
  remuda mod install OWNER/REPO [--ref REF] [--force] [--reload]
                                  install a Lua mod from GitHub
  remuda mod list [--format F]    list installed mods
  remuda mod info NAME            show a mod manifest
  remuda mod test PATH            validate a local mod checkout
  remuda mod upgrade NAME [--reload] upgrade one installed mod
  remuda mod upgrade --all         upgrade all installed mods
  remuda mod remove NAME          remove one installed mod
  remuda cluster                  show cluster status
  remuda cluster init             create this node's cluster identity
  remuda cluster init --new-identity [--yes]
                                  leave the cluster and create a new identity
  remuda cluster invite           invite another node
  remuda cluster join             join another node's cluster
  remuda cluster nodes            list local cluster membership
  remuda cluster revoke NODE [--yes] revoke a member locally
  remuda cluster leave [--yes]    leave the cluster; another node revokes this one
  remuda browser                 open the local GUI or choose a remote host
  remuda browser [USER@]HOST      open remote Remuda over SSH
  remuda browser --gui [HOST]    open the native Remuda client
  remuda tray                    start the desktop tray for Node and Browser
  remuda daemon start            start the installed local daemon
  remuda daemon install|upgrade  install or update the daemon and session host
  remuda cluster remote [node[/session]] a node's session screen, or the cluster tree
  remuda cluster listen [--bind ADDR] [--allow-public] configure the daemon listener
                                  --foreground holds the listener in this terminal
                                  [::] may accept IPv4 too on dual-stack systems
  remuda drive put|get|ls|stat|rm|resolve  cluster file store at remuda:// URIs
  remuda drive serve [--root PATH]  read-only browser view of the store on a
                                  loopback port; scripts blocked by default
  remuda drive sync [SRC DST]     pull indexes, or copy a directory one way
                                  to/from remuda:///
  remuda vfs ...                  the same commands (compatibility alias)
  remuda db status|upgrade|downgrade  schema migrations of mod databases
  remuda doc [--format F]        print live Lua documentation (rst by default)
  remuda -e <code>              evaluate one chunk in that same image
  remuda repl                   the same image, a line at a time
  remuda mcp                    serve the image as an MCP tool on stdin/stdout
  remuda upgrade [--channel C]  re-run the installer on stable or nightly,
                                  then reload the daemon into it
  remuda reload [--check]       hand the daemon's socket and host-backed
                                  sessions to this build (Unix); --check only
                                  says whether it could, and changes nothing
  remuda stop [-f|--force]         stop the daemon and end its sessions;
                                  see remuda stop --help for confirmation options
  remuda --version              the version this binary was built with

Four verbs, not ten. A verb is here only if it needs a terminal, must survive
the shell's own quoting, or renders for a human in a way the image cannot.
`new`, `close`, `capture`, `insert`, `key` and `click` are all still there —
in Lua, where they cost no front page:

  remuda -e 'remuda.session.close(\"build\")'

Installs follow a channel — `stable` (release tags) or `nightly` (every commit
on main) — recorded at $XDG_DATA_HOME/remuda/channel (on Windows
%LOCALAPPDATA%\\remuda\\channel) by the install script.
Every command checks for a newer one at most once a day, in a detached child
that no command waits for. REMUDA_NO_UPDATE_CHECK=1 turns it off.

The daemon holds one Lua interpreter for its whole life, and `-e`, `repl` and
a script are three doors into it. State persists between them:

  $ remuda -e \"fleet = {}\"
  $ remuda -e \"#fleet\"
  0

  remuda -s <server> <command…>  talk to a named daemon instead of \"default\" —
                                  several can coexist on one node, each with its
                                  own sessions, the way several claude configs
                                  coexist under different home directories.

A session whose program exits closes itself and leaves the list. Its last
screen is the evidence for why it died, so set REMUDA_KEEP_EXITED=1 in the
daemon's environment to keep it listed as `dead` until something calls `close`.
`close` refuses on an attached session, the same way `send` does, rather than
disconnecting a human.

In a script they live on one table, and a refusal is raised, not returned:

  remuda.session.new(\"build\", {\"make\", \"-j4\"})
  local function close_when_ready()
    if remuda.capture(\"build\"):find(\"%$ %s*$\") then
      remuda.session.close(\"build\")
    else
      remuda.after(0.2, close_when_ready)
    end
  end
  remuda.after(0.2, close_when_ready)

`mcp` is for a program running inside a session to reach the manager holding
it — a client spawns it and owns both pipes, so there is nothing to type here.
";

const USAGE: &str = "\
remuda — terminal orchestration for coding agents

Sessions and workspaces
  remuda                         open the session workspace in a terminal
  remuda run [-n NAME] COMMAND   start and enter a session in a terminal
  remuda attach NAME             enter a session; Ctrl-\\ detaches
  remuda ls [--json]             list sessions
  remuda send NAME TEXT          send text and Enter to a session
  remuda resize NAME COLS ROWS   resize a session
  remuda force-close NAME --yes  force-close a local macOS session
  remuda gui                     open the native node GUI
  remuda browser [USER@]HOST     browse a remote host over SSH
  remuda browser                 open a local window or choose a remote host
  remuda browser --gui HOST      open a remote workspace in a window
  remuda tray                    start the desktop tray for Node and Browser

Local node and updates
  remuda doctor                  diagnose the daemon and host storage
  remuda daemon start            start the installed daemon
  remuda daemon install|upgrade  manage the daemon and session host
  remuda upgrade --status        show installed and running versions
  remuda upgrade --list          show installable components and updates
  remuda upgrade                 update the CLI, then reload where supported
  remuda reload [--check]        reload while preserving supported sessions
  remuda stop [-f|--force]        stop the daemon and end its sessions
  remuda app                     show installed applications and updates
  remuda app <browser|tui|tray> install|upgrade|rollback
  remuda mod                     show known and installed extensions
  remuda mod install|list|info|test|upgrade|remove

Cluster and Drive
  remuda cluster                 show the local cluster and listener state
  remuda cluster init [--no-listen]
                                 create an identity; opens a private-LAN listener by default
  remuda cluster invite|join     add another node
  remuda cluster nodes           list cluster members
  remuda cluster remote [NODE[/SESSION]]
  remuda drive put|get|ls|stat   store and inspect files at remuda:// URIs
  remuda drive sync [SRC DST]    repair peer copies or copy one directory
  remuda drive publish|serve     publish or view files
  remuda vfs ...                 compatibility alias for drive

Development
  remuda db status|upgrade|downgrade
  remuda doc | repl | -e CODE    use the persistent Lua runtime
  remuda --stdin MOD [ARGS…]     opt in to mod stdin; a literal - also opts in
  remuda --version

Use remuda COMMAND --help for that command's options.
Next: run `remuda run -n NAME COMMAND` to start a session, or `remuda ls` to inspect sessions.
";

const UPGRADE_HELP: &str = "\
Usage: remuda upgrade [--channel stable|nightly] [--no-reload]
       remuda upgrade --list
       remuda upgrade --status

With --list, inspect the CLI, apps, and mods without changing installations.
With --status, inspect installed and running versions and pending activation.

Re-runs the installer to replace the CLI with the latest stable or nightly
release. On Unix it then reloads the running daemon into the new version
(`remuda reload`), and host-backed sessions keep running. A daemon that cannot
reload keeps its old version and says why; `--no-reload` leaves it alone. On
Windows the daemon keeps the old version until you run `remuda stop`.

Next: run `remuda upgrade` to install the latest version from your channel.
";

const MOD_HELP: &str = "\
Usage: remuda mod [install|list|info|test|upgrade|remove]
Without arguments, show known and installed mods with their versions.
The update command is an alias for upgrade.
";

fn help_topic(server: &str, socket: &Path, args: &[&str]) -> ExitCode {
    match args {
        ["cluster"] => cluster_command(server, socket, &["--help"]),
        [command @ ("drive" | "vfs")] => {
            remuda::drive::commands::run(server, socket, &["--help"], command)
        }
        ["db"] => remuda::db_cli::run(server, socket, &["--help"]),
        ["browser"] => browser::run(&["--help"], server, false),
        ["upgrade"] => {
            print!("{UPGRADE_HELP}");
            ExitCode::SUCCESS
        }
        ["mod"] => {
            print!("{MOD_HELP}");
            ExitCode::SUCCESS
        }
        _ => match ensure_no_args("help", args) {
            Err(code) => code,
            Ok(()) => help_command(),
        },
    }
}

fn help_command() -> ExitCode {
    print!("{USAGE}");
    match remuda::packages::manifests() {
        Ok(mods) => {
            let commands: Vec<_> = mods
                .into_iter()
                .filter_map(|mod_spec| mod_spec.command)
                .collect();
            if !commands.is_empty() {
                eprintln!("Installed mod commands:");
                for command in commands {
                    eprintln!("  remuda {command} [--agent AGENT] [--headless]");
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn unknown_command(word: &str) -> ExitCode {
    if word.starts_with("remuda-join-v1") {
        eprintln!(
            "remuda: that looks like a join line; run: remuda cluster join [FINGERPRINT] 'remuda-join-v1 …' (FINGERPRINT required when not on a terminal)"
        );
    } else {
        let command_word = is_command_word(word);
        if command_word {
            eprintln!("remuda: no command or mod named {word}.");
        } else {
            eprintln!("remuda: no command or mod with that name.");
        }

        let command_suggestion = if command_word {
            suggest_command(word).map(|name| format!("remuda {name}"))
        } else {
            None
        };
        let suggestion = command_suggestion.clone().or_else(|| {
            if command_word {
                let installed_mod_names = remuda::packages::manifests()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|manifest| manifest.name)
                    .collect::<Vec<_>>();
                let installed_mod_name_refs = installed_mod_names
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                closest_word(word, &installed_mod_name_refs).map(|name| format!("remuda {name}"))
            } else {
                None
            }
        });
        if let Some(suggestion) = suggestion {
            eprintln!("Did you mean: {suggestion}?");
        }

        let next = if let Some(command) = command_suggestion {
            format!("Next: run {command}.")
        } else if command_word {
            format!("Next: if {word} is a mod, install it with remuda mod install OWNER/REPO; installed mods: remuda mod list.")
        } else {
            "Next: if this is a mod, install it with remuda mod install OWNER/REPO; installed mods: remuda mod list.".to_string()
        };
        eprintln!("{next}");
    }
    ExitCode::FAILURE
}

fn is_command_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 32
        && word
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn unknown_mod_command(verb: &str) -> ExitCode {
    if is_command_word(verb) {
        eprintln!("remuda: unknown mod command {verb:?}");
        if let Some(suggestion) = closest_word(
            verb,
            &["install", "list", "info", "test", "upgrade", "remove"],
        ) {
            eprintln!("Did you mean: remuda mod {suggestion}?");
        }
    } else {
        eprintln!("remuda: unknown mod command");
    }
    eprintln!("Help: remuda mod --help");
    ExitCode::FAILURE
}

fn suggest_command(word: &str) -> Option<String> {
    const CLUSTER_VERBS: &[&str] = &[
        "nodes", "init", "invite", "join", "revoke", "leave", "remote", "listen", "control", "call",
    ];
    if CLUSTER_VERBS.contains(&word) {
        return Some(format!("cluster {word}"));
    }

    const TOP_LEVEL_VERBS: &[&str] = &[
        "run", "attach", "ls", "send", "resize", "stop", "mod", "doc", "repl", "lua", "exec",
        "mcp", "upgrade", "cluster", "drive", "vfs", "db", "app",
    ];
    closest_word(word, TOP_LEVEL_VERBS).map(str::to_owned)
}

fn closest_word<'a>(word: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let word_length = word.chars().count();
    candidates
        .iter()
        .copied()
        .map(|candidate| (levenshtein(word, candidate), candidate))
        .filter(|(distance, _)| *distance <= 2 && *distance < word_length)
        .min_by_key(|(distance, candidate)| (*distance, *candidate))
        .map(|(_, candidate)| candidate)
}

fn levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (i, left_char) in left.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (row[j] + 1)
                .min(above + 1)
                .min(diagonal + usize::from(left_char != right_char));
            diagonal = above;
        }
    }
    row[right.len()]
}

#[derive(Debug, PartialEq, Eq)]
enum ClusterCommand {
    Status,
    Advertise,
    Init {
        no_listen: bool,
    },
    InitNewIdentity {
        yes: bool,
    },
    RevokeOperator(String),
    Inbox(ClusterInboxCommand),
    Invite {
        client: bool,
        owner: bool,
        standby: Option<String>,
        terminal: bool,
        documents: bool,
        bind_addr: Option<std::net::SocketAddr>,
        advertised_addr: Option<std::net::SocketAddr>,
    },
    Join {
        fingerprint: Option<String>,
        invitation: remuda::cluster::membership::invitation::JoinLine,
        bind_addr: Option<std::net::SocketAddr>,
    },
    Nodes,
    Alias {
        target: String,
        alias: Option<String>,
    },
    Control(bool),
    Revoke {
        target: String,
        yes: bool,
    },
    Leave {
        yes: bool,
    },
    Remote(Option<String>),
    PublishMcp(cluster_publish::Options),
    ListenOff,
    Listen {
        bind_addr: Option<std::net::SocketAddr>,
        allow_public: bool,
        foreground: bool,
    },
    Call {
        target: String,
        address: Option<std::net::SocketAddr>,
        action: CallAction,
        json: bool,
    },
    Help(Option<String>),
    UnknownVerb(String),
    Invalid {
        verb: String,
        reason: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum CallAction {
    List,
    Capture(String),
    Support,
}

#[derive(Debug, PartialEq, Eq)]
enum ClusterInboxCommand {
    Peer { node: String, allow: bool },
    Access(bool),
}

fn cluster_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, OptionSpec, RepeatPolicy, Spec, VerbSpec};
    let option = |long: &str, value: Option<&str>, help: &str, required: bool| OptionSpec {
        long: long.into(),
        short: None,
        value: value.map(str::to_owned),
        help: help.into(),
        global: false,
        required,
        repeat_policy: RepeatPolicy::Reject,
    };
    let arg = |name: &str, help: &str, multiple: bool, required: bool| ArgSpec {
        name: name.into(),
        help: help.into(),
        multiple,
        required,
    };
    let verb =
        |name: &str, about: &str, args: Vec<ArgSpec>, options: Vec<OptionSpec>, next: &str| {
            VerbSpec {
                name: name.into(),
                about: about.into(),
                usage: next.strip_prefix("remuda cluster ").map(str::to_owned),
                args,
                options,
                next: next.into(),
            }
        };
    let port = format!("Address; omitted port defaults to {CLUSTER_DEFAULT_PORT}");
    Spec {
        name: "remuda cluster".into(), options: vec![],
        verbs: vec![
            verb("init", &format!("Create this node identity and listen on a private LAN address by default (port {CLUSTER_DEFAULT_PORT}). Example: remuda cluster init --no-listen"),
                vec![], vec![
                    option("no-listen", None, "Do not open the cluster listener", false),
                    option("new-identity", None, "Replace this node identity and leave its current cluster", false),
                    option("yes", None, "Confirm identity replacement without prompting", false),
                ], "remuda cluster init [--no-listen | --new-identity [--yes]]"),
            verb("revoke-operator", "Revoke an enrolled operator device, including any standby access",
                vec![arg("CLIENT_PUBLIC_KEY", "Base64 device public key", true, false)], vec![],
                "remuda cluster revoke-operator CLIENT_PUBLIC_KEY"),
            verb("inbox", "Manage cluster peer access to this node's operator inbox",
                vec![arg("ACTION", "on, off, grant or revoke", false, true), arg("NODE", "Peer id, alias or fingerprint for grant or revoke", false, false)], vec![],
                "remuda cluster inbox (on|off) | (grant|revoke) NODE"),
            verb("invite", "Create an invitation for another node. Example: remuda cluster invite",
                vec![], vec![option("bind", Some("IP[:PORT]"), &port, false), option("addr", Some("IP[:PORT]"), "Advertised address for the invitee", false), option("client", None, "Pair a client with terminal input and Drive access, without node membership", false), option("owner", None, "Pair an owner device for read/write Terminal, Drive and Conversation access", false), option("standby", Some("NODE"), "Pair a read-only operator with a standby gateway", false), option("terminal", None, "Allow terminal input and Drive access through the issuer and standby", false), option("documents", None, "Allow relayed Open Document and session workdir reads", false)],
                "remuda cluster invite [--client | --owner | --standby NODE [--terminal] [--documents]] [--bind IP[:PORT]] [--addr IP[:PORT]]"),
            verb("join", "Join using a quoted invitation line; a fingerprint is needed when stdin is not a terminal. Example: remuda cluster join 'remuda-join-v1 …'",
                vec![arg("FINGERPRINT", "Optional fingerprint for non-terminal use", false, false), arg("JOIN_LINE", "Quoted join line", false, false)],
                vec![option("bind", Some("IP[:PORT]"), &port, false)],
                "remuda cluster join [FINGERPRINT] 'JOIN_LINE' [--bind IP[:PORT]]"),
            verb("nodes", "List the nodes known to this cluster. Example: remuda cluster nodes", vec![], vec![], "remuda cluster nodes"),
            verb("advertise", "Refresh this node's endpoint from its running listener without restarting it", vec![], vec![], "remuda cluster advertise"),
            verb("alias", "Set or clear a cluster-wide display alias for a node. Example: remuda cluster alias node-abcd1234 macbook",
                vec![arg("TARGET", "Node id, alias or fingerprint", false, true), arg("ALIAS", "Local display alias; omit when using --clear", false, false)],
                vec![option("clear", None, "Clear the cluster-wide display alias", false)], "remuda cluster alias TARGET ALIAS | alias TARGET --clear"),
            verb("control", "Enable or disable remote resize and close. Remote input stays enabled. Example: remuda cluster control off",
                vec![arg("MODE", "on or off", false, true)], vec![], "remuda cluster control on|off"),
            verb("revoke", "Revoke a node or fingerprint; prompt before revoking unless --yes is used. Example: remuda cluster revoke node-abcd1234",
                vec![arg("TARGET", "Node id, alias or fingerprint", false, true)],
                vec![option("yes", None, "Confirm without prompting", false)], "remuda cluster revoke TARGET [--yes]"),
            verb("leave", "Leave the cluster: copy files to other nodes, have one of them revoke this node, then forget its membership. Example: remuda cluster leave",
                vec![], vec![option("yes", None, "Confirm without prompting", false)], "remuda cluster leave [--yes]"),
            verb("remote", "Attach to a remote session, or show the remote session picker. Example: remuda cluster remote node/session",
                vec![arg("TARGET", "Optional NODE or NODE/SESSION; node may be an id or alias", false, false)], vec![], "remuda cluster remote [NODE[/SESSION]]"),
            verb("publish", "Publish the selected cluster workspace over authenticated MCP. Example: remuda cluster publish mcp",
                vec![arg("INTERFACE", "Publication interface (mcp)", false, true)], vec![
                    option("config", Some("FILE"), "Use this MCP publication manifest", false),
                    option("adapter", Some("FILE"), "Use this absolute Remuda Tunnel publisher binary", false),
                    option("check", None, "Verify the configuration and workspace without starting a listener", false),
                    option("allow-published-tools", None, "Grant authenticated workspace callers all published tools without a separate Remuda control scope", false),
                    option("deny-tools", Some("NAMES"), "Exclude comma-separated workspace tool names", false),
                ], "remuda cluster publish mcp [--config FILE] [--adapter FILE] [--check] [--allow-published-tools] [--deny-tools NAMES]"),
            verb("listen", "Manage the cluster listener. Example: remuda cluster listen --bind 127.0.0.1",
                vec![], vec![
                    option("off", None, "Stop the cluster listener", false),
                    option("bind", Some("IP[:PORT]"), &port, false),
                    option("allow-public", None, "Allow binding to a public interface", false),
                    option("foreground", None, "Run listener in the foreground", false),
                ], "remuda cluster listen [--bind IP[:PORT] [--allow-public] [--foreground] | --off]"),
            verb("call", "Call a remote node API: list, capture, or a read-only support probe. Example: remuda cluster call node-abcd1234 list",
                vec![arg("NODE", "Remote node id, alias or fingerprint", false, true), arg("ACTION", "list, capture or support", false, true), arg("SESSION", "Session to capture; required for capture", false, false)],
                vec![option("addr", Some("IP[:PORT]"), &port, false), option("json", None, "Print results as JSON; support defines its own object", false)],
                "remuda cluster call NODE (list|capture SESSION|support) [--addr IP[:PORT]] [--json]"),
            verb("help", "Print help for a cluster command", vec![arg("COMMAND", "Cluster command name", false, false)], vec![], "remuda cluster help [COMMAND]"),
        ],
    }
}

fn cluster_verb_known(verb: &str) -> bool {
    cluster_cli_spec()
        .verbs
        .iter()
        .any(|spec| spec.name == verb)
}

fn invalid_cluster(verb: &str, reason: impl Into<String>) -> ClusterCommand {
    ClusterCommand::Invalid {
        verb: verb.to_owned(),
        reason: reason.into(),
    }
}

fn cluster_value<'a>(
    values: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    values.get(key).and_then(serde_json::Value::as_str)
}

fn cluster_option_addr(
    values: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<std::net::SocketAddr>, String> {
    cluster_value(values, key)
        .map(parse_addr_default_port)
        .transpose()
}

fn parse_cluster_command(args: &[&str]) -> ClusterCommand {
    if args.is_empty() {
        return ClusterCommand::Status;
    }
    // Preserve cluster's root help aliases, then let the declared parser handle
    // the help verb and its optional topic like every other cluster command.
    let help_alias = ["help"];
    let args = if matches!(args.first(), Some(&"-h" | &"--help")) {
        &help_alias[..]
    } else {
        args
    };
    let verb = args[0];
    if !cluster_verb_known(verb) {
        return ClusterCommand::UnknownVerb(verb.to_owned());
    }
    let report = remuda::cli_parse::parse(&cluster_cli_spec(), args);
    if verb == "help" {
        if report.kind.as_deref() == Some("help") || !report.ok {
            return ClusterCommand::Help(None);
        }
        return match cluster_value(&report.values, "COMMAND") {
            None | Some("help") => ClusterCommand::Help(None),
            Some(topic) if cluster_verb_known(topic) => {
                ClusterCommand::Help(Some(topic.to_owned()))
            }
            Some(topic) => ClusterCommand::UnknownVerb(topic.to_owned()),
        };
    }
    if !report.ok {
        if report.kind.as_deref() == Some("help") {
            return ClusterCommand::Help(Some(verb.to_owned()));
        }
        // Join lines can contain bearer credentials, so never expose parser diagnostics.
        let reason = if verb == "join" {
            join_syntax_hint().into()
        } else {
            report.text
        };
        return invalid_cluster(verb, reason);
    }
    let values = &report.values;
    parse_cluster_values(verb, values)
}

fn parse_cluster_invite(
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<ClusterCommand, String> {
    let owner = cli_flag(values, "owner");
    let client = cli_flag(values, "client");
    let standby = cluster_value(values, "standby");
    let terminal = cli_flag(values, "terminal");
    let documents = cli_flag(values, "documents");
    if owner && (client || standby.is_some()) {
        return Err("--owner, --client, and --standby are mutually exclusive".into());
    }
    if client && standby.is_some() {
        return Err("--client and --standby cannot be combined".into());
    }
    if (terminal || documents) && standby.is_none() {
        return Err("--terminal and --documents require --standby".into());
    }
    Ok(ClusterCommand::Invite {
        client,
        owner,
        standby: standby.map(str::to_owned),
        terminal,
        documents,
        bind_addr: cluster_option_addr(values, "bind")?,
        advertised_addr: cluster_option_addr(values, "addr")?
            .map(|address| {
                remuda::cluster::membership::invitation::validate_endpoint(address).map(|_| address)
            })
            .transpose()
            .map_err(|_| "invalid advertised address".to_string())?,
    })
}

fn parse_cluster_values(
    verb: &str,
    values: &serde_json::Map<String, serde_json::Value>,
) -> ClusterCommand {
    let result: Result<ClusterCommand, String> = (|| match verb {
        "init" => {
            let no_listen = cli_flag(values, "no-listen");
            let rotate = cli_flag(values, "new-identity");
            if no_listen && rotate {
                Err("--no-listen and --new-identity cannot be combined".into())
            } else if rotate {
                Ok(ClusterCommand::InitNewIdentity {
                    yes: cli_flag(values, "yes"),
                })
            } else {
                Ok(ClusterCommand::Init { no_listen })
            }
        }
        "revoke-operator" => Ok(ClusterCommand::RevokeOperator(
            cluster_value(values, "CLIENT_PUBLIC_KEY")
                .ok_or("missing device public key")?
                .to_owned(),
        )),
        "inbox" => match (
            cluster_value(values, "ACTION"),
            cluster_value(values, "NODE"),
        ) {
            (Some(action @ ("on" | "off")), None) => Ok(ClusterCommand::Inbox(
                ClusterInboxCommand::Access(action == "on"),
            )),
            (Some(action @ ("grant" | "revoke")), Some(node)) => {
                Ok(ClusterCommand::Inbox(ClusterInboxCommand::Peer {
                    node: node.into(),
                    allow: action == "grant",
                }))
            }
            _ => Err("expected on, off, grant NODE or revoke NODE".into()),
        },
        "invite" => parse_cluster_invite(values),
        "join" => parse_cluster_join(values),
        "nodes" => Ok(ClusterCommand::Nodes),
        "advertise" => Ok(ClusterCommand::Advertise),
        "alias" => {
            let target = cluster_value(values, "TARGET")
                .unwrap_or_default()
                .to_owned();
            let alias = cluster_value(values, "ALIAS").map(str::to_owned);
            if cli_flag(values, "clear") == alias.is_some() {
                Err("expected TARGET ALIAS or TARGET --clear".into())
            } else {
                Ok(ClusterCommand::Alias { target, alias })
            }
        }
        "control" => match cluster_value(values, "MODE") {
            Some("on") => Ok(ClusterCommand::Control(true)),
            Some("off") => Ok(ClusterCommand::Control(false)),
            _ => Err("expected on or off".into()),
        },
        "leave" => Ok(ClusterCommand::Leave {
            yes: cli_flag(values, "yes"),
        }),
        "revoke" => Ok(ClusterCommand::Revoke {
            target: cluster_value(values, "TARGET")
                .unwrap_or_default()
                .to_owned(),
            yes: cli_flag(values, "yes"),
        }),
        "remote" => Ok(ClusterCommand::Remote(
            cluster_value(values, "TARGET").map(str::to_owned),
        )),
        "publish" => cluster_publish::parse(values).map(ClusterCommand::PublishMcp),
        "listen" => {
            let off = cli_flag(values, "off");
            let bind_addr = cluster_value(values, "bind")
                .map(parse_addr_default_port)
                .transpose()?;
            let allow_public = cli_flag(values, "allow-public");
            let foreground = cli_flag(values, "foreground");
            if off && (bind_addr.is_some() || allow_public || foreground) {
                Err("--off cannot be combined with listener options".into())
            } else if bind_addr.is_none() && (allow_public || foreground) {
                Err("--allow-public and --foreground require --bind ADDR".into())
            } else if off {
                Ok(ClusterCommand::ListenOff)
            } else {
                Ok(ClusterCommand::Listen {
                    bind_addr,
                    allow_public,
                    foreground,
                })
            }
        }
        "call" => parse_cluster_call(values),
        _ => unreachable!("cluster verb specification and dispatcher diverged"),
    })();
    result.unwrap_or_else(|reason| invalid_cluster(verb, reason))
}

fn parse_cluster_join(
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<ClusterCommand, String> {
    let fingerprint_value = cluster_value(values, "FINGERPRINT");
    let line_value = cluster_value(values, "JOIN_LINE");
    let (fingerprint, line) = match (fingerprint_value, line_value) {
        (None, Some(line)) => (None, line),
        (Some(line), None) if line.starts_with("remuda-join-v1") => (None, line),
        (Some(fingerprint), Some(line)) => (Some(fingerprint.to_owned()), line),
        (None, None) => {
            return Err("missing invitation. Paste the join command from the inviting node.".into())
        }
        _ => return Err(invalid_join_invitation().into()),
    };
    let invitation = remuda::cluster::membership::invitation::JoinLine::decode(line)
        .map_err(|_| invalid_join_invitation())?;
    let bind_addr = cluster_value(values, "bind")
        .map(parse_join_bind)
        .transpose()?;
    Ok(ClusterCommand::Join {
        fingerprint,
        invitation,
        bind_addr,
    })
}

fn join_syntax_hint() -> &'static str {
    "quote the whole join line (it contains spaces); FINGERPRINT is optional on a terminal: remuda cluster join [FINGERPRINT] 'remuda-join-v1 …'"
}

fn invalid_join_invitation() -> &'static str {
    "invalid invitation. Paste the complete join command, or ask the inviting node for a new invitation."
}

fn parse_cluster_call(
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<ClusterCommand, String> {
    let target = cluster_value(values, "NODE").unwrap_or_default().to_owned();
    let action = match (
        cluster_value(values, "ACTION"),
        cluster_value(values, "SESSION"),
    ) {
        (Some("list"), None) => CallAction::List,
        (Some("capture"), Some(session)) => CallAction::Capture(session.to_owned()),
        (Some("capture"), None) => return Err("missing SESSION for capture".into()),
        (Some("support"), None) => CallAction::Support,
        (Some("support"), Some(_)) => return Err("support takes no SESSION".into()),
        _ => return Err("expected list, capture SESSION or support".into()),
    };
    let address = cluster_option_addr(values, "addr")?;
    Ok(ClusterCommand::Call {
        target,
        address,
        action,
        json: cli_flag(values, "json"),
    })
}

fn parse_join_bind(value: &str) -> Result<std::net::SocketAddr, String> {
    let address = parse_addr_default_port(value)?;
    if address.port() == 0 {
        remuda::cluster::transport::listener::validate_bind_address(address, false)
            .map_err(|_| "invalid client bind address")?;
    } else {
        remuda::cluster::membership::invitation::validate_endpoint(address)
            .map_err(|_| "invalid client bind address")?;
    }
    Ok(address)
}

fn parse_addr_default_port(value: &str) -> Result<std::net::SocketAddr, String> {
    if let Ok(address) = value.parse() {
        return Ok(address);
    }
    if let Ok(address) = value.parse::<std::net::IpAddr>() {
        return Ok(std::net::SocketAddr::new(address, CLUSTER_DEFAULT_PORT));
    }
    if let Some(address) = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .and_then(|value| value.parse::<std::net::Ipv6Addr>().ok())
    {
        return Ok(std::net::SocketAddr::new(
            std::net::IpAddr::V6(address),
            CLUSTER_DEFAULT_PORT,
        ));
    }
    Err(format!("invalid address '{value}'"))
}

pub fn cluster_usage(verb: &str) -> String {
    let spec = cluster_cli_spec();
    if verb.is_empty() {
        let mut output = "Usage: remuda cluster <COMMAND>\n\nCommands:\n".to_owned();
        for command in &spec.verbs {
            output.push_str(&format!("  {:<10} {}\n", command.name, command.about));
        }
        return output;
    }
    remuda::cli_parse::parse(&spec, &[verb, "--help"]).text
}

fn cluster_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    match parse_cluster_command(args) {
        ClusterCommand::Status => cluster_status(server, path),
        ClusterCommand::Advertise => match remuda::cluster::endpoint::refresh(path) {
            Ok((address, changed)) => {
                println!(
                    "Cluster endpoint {address} {}.",
                    if changed { "updated" } else { "unchanged" }
                );
                report_cluster_pushes();
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("cluster advertise: {error}")),
        },
        ClusterCommand::Init { no_listen } => cluster_init(server, path, no_listen),
        ClusterCommand::InitNewIdentity { yes } => cluster_init_new_identity(yes),
        ClusterCommand::RevokeOperator(key) => cluster_revoke_operator(&key),
        ClusterCommand::Inbox(command) => {
            with_existing_daemon(server, path, |path| cluster_inbox_update(path, &command))
        }
        ClusterCommand::Invite {
            client,
            owner,
            standby,
            terminal,
            documents,
            bind_addr,
            advertised_addr,
        } => cluster_invite(
            server,
            path,
            bind_addr,
            advertised_addr,
            client,
            owner,
            standby.as_deref().map(|standby| OperatorInvite {
                standby,
                terminal,
                documents,
            }),
        ),
        ClusterCommand::Join {
            fingerprint,
            invitation,
            bind_addr,
        } => cluster_join_command(server, path, fingerprint.as_deref(), &invitation, bind_addr),
        ClusterCommand::Nodes => cluster_nodes(),
        ClusterCommand::Revoke { target, yes } => cluster_revoke(&target, yes),
        ClusterCommand::Leave { yes } => cluster_leave(path, yes),
        ClusterCommand::Alias { target, alias } => cluster_alias(&target, alias.as_deref()),
        ClusterCommand::Control(enabled) => cluster_control(enabled),
        ClusterCommand::Remote(target) => with_existing_daemon(server, path, |path| {
            workspace_tui::open_cluster(server, path, target.as_deref())
        }),
        ClusterCommand::PublishMcp(options) => cluster_publish::mcp(server, options),
        ClusterCommand::ListenOff => cluster_listen_off(server, path),
        ClusterCommand::Listen {
            bind_addr,
            allow_public,
            foreground,
        } => cluster_listen(server, path, bind_addr, allow_public, foreground),
        ClusterCommand::Call {
            target,
            address,
            action,
            json,
        } => cluster_call(&target, address, action, json),
        ClusterCommand::Help(verb) => {
            print!("{}", cluster_usage(verb.as_deref().unwrap_or("")));
            ExitCode::SUCCESS
        }
        ClusterCommand::UnknownVerb(verb) => {
            if verb.starts_with("remuda-join-v1") {
                eprintln!(
                    "remuda: that looks like a join line; run: remuda cluster join FINGERPRINT 'remuda-join-v1 …'"
                );
            } else if is_command_word(&verb) {
                eprintln!("remuda: unknown cluster command '{verb}'");
            } else {
                eprintln!("remuda: unknown cluster command");
            }
            eprint!("{}", cluster_usage(""));
            eprintln!("Next: use one of the listed cluster commands.");
            ExitCode::from(2)
        }
        ClusterCommand::Invalid { verb, reason } => {
            if verb == "join" {
                eprintln!("remuda: cluster join: {reason}\nHelp: remuda cluster join --help");
                return ExitCode::from(2);
            }
            eprintln!("remuda: cluster {verb}: {reason}");
            eprint!("{}", cluster_usage(&verb));
            ExitCode::from(2)
        }
    }
}

fn cluster_control(enabled: bool) -> ExitCode {
    if let Err(error) = remuda::cluster::configuration::set_enabled(enabled) {
        return fail(format!("cluster control: {error}"));
    }
    println!("Remote resize and close {}.", remote_control_label(enabled));
    if !enabled {
        println!("Admitted nodes can still type into sessions.");
    }
    ExitCode::SUCCESS
}

fn cluster_inbox_update(path: &Path, command: &ClusterInboxCommand) -> ExitCode {
    let (request, message) = match command {
        ClusterInboxCommand::Access(enabled) => {
            let status = if *enabled { "enabled" } else { "disabled" };
            (
                Request::LocalOperatorInboxAccess { enabled: *enabled },
                format!("Cluster peer operator inbox access {status}."),
            )
        }
        ClusterInboxCommand::Peer { node, allow } => {
            let status = if *allow { "granted" } else { "revoked" };
            (
                Request::LocalOperatorInboxGrant {
                    node: node.clone(),
                    allow: *allow,
                },
                format!("Operator inbox access {status} for {node}."),
            )
        }
    };
    match remuda::connection::local::request(path, &request) {
        Ok(Response::Ok) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Ok(Response::Error(error)) => fail(format!("cluster inbox: {error}")),
        Ok(_) => fail("cluster inbox: unexpected daemon response"),
        Err(error) => fail(format!("cluster inbox: {error}")),
    }
}

const NEW_IDENTITY_WARNING: &str =
    "This creates a new identity; this machine leaves its current cluster and needs a new invite.";

fn cluster_init_new_identity(yes: bool) -> ExitCode {
    let prompt = match new_identity_confirmation(
        yes,
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
    ) {
        Ok(prompt) => prompt,
        Err(error) => return fail(format!("cluster init --new-identity: {error}")),
    };
    let left = match remuda::cluster::leave::left_dir() {
        Ok(left) => left,
        Err(error) => return fail(format!("cluster init --new-identity: {error}")),
    };
    eprintln!("{NEW_IDENTITY_WARNING}");
    eprintln!(
        "Its cluster files (vfs/) move to {}; the new identity starts with an empty store.",
        left.join("vfs").display()
    );
    if prompt {
        match confirm_new_identity() {
            Ok(true) => {}
            Ok(false) => {
                println!("Cluster identity rotation cancelled.");
                return ExitCode::SUCCESS;
            }
            Err(error) => return fail(format!("cluster init --new-identity: {error}")),
        }
    }
    match remuda::cluster::init_new_identity(&left) {
        Ok((identity, moved)) => {
            println!("Cluster identity rotated");
            println!("Node: {}", identity.node_name);
            println!("Fingerprint: {}", identity.node_fp);
            if moved {
                println!(
                    "Old cluster files: {} (for reading; do not move them back, or deleted files can return).",
                    left.join("vfs").display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(format!("cluster init --new-identity: {error}")),
    }
}

fn cluster_listen(
    server: &str,
    path: &Path,
    bind_addr: Option<std::net::SocketAddr>,
    allow_public: bool,
    foreground: bool,
) -> ExitCode {
    if foreground {
        if let Some(bind_addr) = bind_addr {
            return cluster_listen_foreground(server, path, bind_addr, allow_public);
        }
        return fail("cluster listen --foreground requires --bind ADDR\nNext: run `remuda cluster listen` for the detected private address.");
    }
    with_daemon(server, path, |daemon_path| {
        let bind = bind_addr
            .map(ListenerBind::Explicit)
            .unwrap_or(ListenerBind::Auto);
        let config = ListenerConfig {
            enabled: true,
            bind,
            allow_public: bind_addr.is_some() && allow_public,
        };
        match remuda::cluster::listener_control::start(daemon_path, Some(config)) {
            Ok(remuda_core::protocol::ListenerStatus::On { addr, .. }) => {
                println!("Cluster listener on {addr}.");
                println!(
                    "Next: run `remuda cluster invite` or `remuda cluster join` when the other machine is ready."
                );
                ExitCode::SUCCESS
            }
            Ok(remuda_core::protocol::ListenerStatus::Off) => fail(
                "cluster listen: listener stayed off after reload\nNext: run `remuda cluster` and retry `remuda cluster listen`.",
            ),
            Ok(remuda_core::protocol::ListenerStatus::WaitingForLan(reason)) => {
                println!("Cluster listener waiting for a private LAN address.");
                println!("{}", listener_failure_next_step(&reason));
                ExitCode::SUCCESS
            }
            Ok(remuda_core::protocol::ListenerStatus::Failed(reason)) => fail(format!(
                "cluster listen: listener failed: {reason}\n{}",
                listener_failure_next_step(&reason)
            )),
            Err(error) => fail(format!(
                "cluster listen: could not reload the daemon listener: {error}\nNext: check `remuda cluster` and retry `remuda cluster listen`."
            )),
        }
    })
}

fn cluster_listen_foreground(
    server: &str,
    path: &Path,
    bind_addr: std::net::SocketAddr,
    allow_public: bool,
) -> ExitCode {
    with_daemon(server, path, |daemon_path| {
        let _host_lock = match acquire_foreground_listener_host_lock() {
            Ok(lock) => lock,
            Err(reason) => return fail(reason),
        };
        let config = remuda::cluster::transport::listener::ListenerConfig {
            bind_addr,
            allow_unspecified: allow_public,
        };
        match remuda::cluster::transport::listener::bind(config, daemon_path) {
            Ok(listener) => {
                let address = listener.local_addr().unwrap_or(bind_addr);
                for line in render_listener_addresses(address, false, Some(address), &[address]) {
                    eprintln!("remuda: {line}");
                }
                eprintln!("{}", next_step_listen());
                match listener.serve() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => fail(describe_cluster_error(
                        "listen",
                        &error,
                        ClusterErrorContext::Address(bind_addr),
                    )),
                }
            }
            Err(error) => fail(describe_cluster_error(
                "listen",
                &error,
                ClusterErrorContext::Address(bind_addr),
            )),
        }
    })
}

fn cluster_listen_off(server: &str, path: &Path) -> ExitCode {
    match remuda::connection::ipc::connect(path) {
        Ok(_) => with_existing_daemon(server, path, |daemon_path| {
            match remuda::cluster::listener_control::stop(daemon_path) {
                Ok(remuda_core::protocol::ListenerStatus::Off) => {
                    println!("Cluster listener off.");
                    println!("Next: run `remuda cluster invite` when you are ready to admit a peer.");
                    ExitCode::SUCCESS
                }
                Ok(remuda_core::protocol::ListenerStatus::WaitingForLan(reason)) => fail(format!(
                    "cluster listen --off: listener is still waiting for a private LAN address\n{}",
                    listener_failure_next_step(&reason)
                )),
                Ok(remuda_core::protocol::ListenerStatus::On { addr, .. }) => fail(format!(
                    "cluster listen --off: listener remains on at {addr}\nNext: check `remuda cluster` and try `remuda cluster listen --off` again."
                )),
                Ok(remuda_core::protocol::ListenerStatus::Failed(reason)) => fail(format!(
                    "cluster listen --off: listener reload failed: {reason}\nNext: check `remuda cluster` and try `remuda cluster listen --off` again."
                )),
                Err(error) => fail(format!(
                    "cluster listen --off: could not stop listener: {error}\nNext: check `remuda cluster` and try `remuda cluster listen --off` again."
                )),
            }
        }),
        Err(error) if remuda::connection::ipc::may_start_daemon(path, &error) => {
            let config = match remuda::cluster::listener_control::config() {
                Ok(config) => config.unwrap_or(ListenerConfig {
                    enabled: false,
                    bind: ListenerBind::Auto,
                    allow_public: false,
                }),
                Err(error) => {
                    return fail(format!(
                        "cluster listen --off: cannot read listener config: {error}\nNext: start the remuda daemon and retry `remuda cluster listen --off`."
                    ));
                }
            };
            let mut config = config;
            config.enabled = false;
            config.allow_public = false;
            if let Err(error) = remuda::cluster::listener_config::write(&config) {
                return fail(format!(
                    "cluster listen --off: cannot save disabled listener config: {error}\nNext: start the remuda daemon and retry `remuda cluster listen --off`."
                ));
            }
            println!("Cluster listener stays off (daemon not running).");
            println!("Next: run `remuda cluster invite` when you are ready to admit a peer.");
            ExitCode::SUCCESS
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => fail(error),
        Err(error) => fail(format!(
            "cannot connect to remuda daemon at {}: {error}; refusing to start a second daemon\nNext: check `remuda cluster` and try `remuda cluster listen --off` again.",
            path.display()
        )),
    }
}

fn cluster_status(server: &str, path: &Path) -> ExitCode {
    match remuda::cluster::status() {
        Ok(None) => {
            println!("This node is not in a cluster; run `remuda cluster init`.");
            print_cluster_listener_status(server, path)
        }
        Ok(Some((identity, members))) => {
            println!("Node: {}", identity.node_name);
            println!("Fingerprint: {}", identity.node_fp);
            println!("Members: {members}");
            println!("Authority: Any admitted member can admit new keys and revoke any member cluster-wide (see #282).");
            match remuda::cluster::configuration::revoked_notice() {
                Ok(Some(notice)) => {
                    let mut stdout = std::io::stdout().lock();
                    if let Err(error) = write_revocation_notice(&mut stdout, &notice) {
                        if error.kind() == std::io::ErrorKind::BrokenPipe {
                            return ExitCode::SUCCESS;
                        }
                        return fail(format!("cluster status: {error}"));
                    }
                }
                Ok(None) => {}
                Err(error) => return fail(format!("cluster status: {error}")),
            }
            match remuda::cluster::configuration::enabled() {
                Ok(enabled) => {
                    let (setting, trust) = remote_control_status_lines(enabled);
                    println!("{setting}");
                    println!("{trust}");
                    let listener_status = print_cluster_listener_status(server, path);
                    if let Some(next_step) = next_step_status(members) {
                        println!("{next_step}");
                    }
                    listener_status
                }
                Err(error) => fail(format!("cluster status: {error}")),
            }
        }
        Err(error) => fail(format!("cluster status: {error}")),
    }
}

fn print_cluster_listener_status(server: &str, path: &Path) -> ExitCode {
    match remuda::connection::ipc::connect(path) {
        Ok(stream) => {
            drop(stream);
            with_existing_daemon(server, path, |daemon_path| {
                let status = remuda::cluster::listener_control::status(daemon_path);
                for line in cluster_listener_status_lines(Some(status)) {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            })
        }
        Err(error) if remuda::connection::ipc::may_start_daemon(path, &error) => {
            for line in cluster_listener_status_lines(None) {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(_) => with_existing_daemon(server, path, |_| ExitCode::SUCCESS),
    }
}

fn cluster_init_listener_config(existing: Option<ListenerConfig>, enabled: bool) -> ListenerConfig {
    let (bind, allow_public) = match existing {
        Some(ListenerConfig {
            bind: ListenerBind::Explicit(address),
            allow_public,
            ..
        }) => (ListenerBind::Explicit(address), allow_public),
        _ => (ListenerBind::Auto, false),
    };
    ListenerConfig {
        enabled,
        bind,
        allow_public,
    }
}

fn cluster_init(server: &str, path: &Path, no_listen: bool) -> ExitCode {
    with_daemon(server, path, |daemon_path| {
        let (identity, created, previous_fingerprint) = match remuda::cluster::init_with_notice() {
            Ok(initialized) => initialized,
            Err(error) => return fail(render_cluster_init_error(&error)),
        };
        let existing_config = match remuda::cluster::listener_control::config() {
            Ok(config) => config,
            Err(error) => return fail(render_init_listener_error(&error)),
        };
        let config = cluster_init_listener_config(existing_config, !no_listen);
        let listener_status = if no_listen {
            if let Err(error) = remuda::cluster::listener_config::write(&config) {
                return fail(render_init_listener_error(&error));
            }
            remuda::cluster::listener_control::stop(daemon_path)
        } else {
            if let Err(error) = write_cluster_init_listener_starting_notice() {
                return fail(render_init_listener_error(&error));
            }
            remuda::cluster::listener_control::start(daemon_path, Some(config))
        };
        match listener_status {
            Ok(status) => {
                for line in render_cluster_init_lines(
                    created,
                    previous_fingerprint.as_deref(),
                    &identity.node_name,
                    &identity.node_fp,
                    &status,
                ) {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(render_init_listener_error(&error)),
        }
    })
}

const CLUSTER_INIT_LISTENER_START_NOTICE: &str = "Starting the listener for cluster nodes (port 7441 by default). Peers can reach the port, but an unadmitted peer cannot join without a valid invitation; admitted nodes authenticate with their registered key. To skip opening a port, use remuda cluster init --no-listen; to stop it later, run remuda cluster listen --off; to limit its address, run remuda cluster listen --bind IP[:PORT] (127.0.0.1:7441 for local-only).";

fn write_cluster_init_listener_starting_notice() -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{CLUSTER_INIT_LISTENER_START_NOTICE}")?;
    stdout.flush()
}

fn render_cluster_init_error(error: &std::io::Error) -> String {
    format!("cluster init: {error}")
}

fn render_cluster_init_lines(
    created: bool,
    previous_fingerprint: Option<&str>,
    node_name: &str,
    fingerprint: &str,
    status: &remuda_core::protocol::ListenerStatus,
) -> Vec<String> {
    let mut lines = vec![
        previous_fingerprint.map_or_else(
            || cluster_init_message(created).to_owned(),
            |previous| {
                format!(
                    "The previous cluster directory was missing. A NEW identity was created; the old fingerprint was {previous}. Its peers were not restored and must admit the new fingerprint."
                )
            },
        ),
        format!("Node: {node_name}"),
        format!("Fingerprint: {fingerprint}"),
    ];
    if previous_fingerprint.is_some() {
        lines.insert(
            1,
            "Next: ask an admitted machine for a new invite, then run `remuda cluster join` with it."
                .into(),
        );
    }
    lines.extend(render_init_listener_lines(status));
    lines
}

fn listener_failure_next_step(reason: &str) -> &'static str {
    if reason.contains("no private LAN address found") {
        "Next: remuda cluster listen --bind IP"
    } else if reason.contains("cluster identity") && reason.contains("identity.key") {
        "Next: remuda cluster init, then run the join command again"
    } else {
        "Next: remuda cluster listen"
    }
}

fn render_init_listener_lines(status: &remuda_core::protocol::ListenerStatus) -> Vec<String> {
    use remuda_core::protocol::ListenerStatus;

    match status {
        ListenerStatus::On {
            addr,
            advertise_addr,
            listen_addrs,
            ..
        } => {
            let addresses = if listen_addrs.is_empty() {
                vec![*addr]
            } else {
                listen_addrs.to_vec()
            };
            let mut lines = addresses
                .iter()
                .map(|address| {
                    format!(
                        "Listening for cluster nodes on {address} ({})",
                        listener_address_reachability(address.ip())
                    )
                })
                .collect::<Vec<_>>();
            if let Some(advertise_addr) =
                advertise_addr.filter(|advertised| !addresses.contains(advertised))
            {
                lines.push(format!("Invites use {advertise_addr}"));
            }
            lines.push("Peers can reach the port, but an unadmitted peer cannot join without a valid invitation; admitted nodes authenticate with their registered key.".into());
            lines.push("To skip opening a port on init, use `remuda cluster init --no-listen`; to stop it later, run `remuda cluster listen --off`; to limit the address, run `remuda cluster listen --bind IP[:PORT]` (use `127.0.0.1:7441` for local-only).".into());
            lines.push(next_step_init().into());
            lines
        }
        ListenerStatus::Off => vec!["Listener off (--no-listen)".into(), next_step_init().into()],
        ListenerStatus::WaitingForLan(reason) => vec![
            "Listener waiting for a private LAN address".into(),
            listener_failure_next_step(reason).into(),
        ],
        ListenerStatus::Failed(reason) => vec![
            format!("Listener failed: {reason}"),
            listener_failure_next_step(reason).into(),
        ],
    }
}

fn listener_address_reachability(address: std::net::IpAddr) -> &'static str {
    if address.is_loopback() {
        "loopback only"
    } else if address.is_unspecified() {
        "all interfaces"
    } else if remuda::cluster::transport::advertise_addr::is_private_lan(address) {
        "reachable from your LAN"
    } else if is_public_listener_address(address) {
        "public address"
    } else {
        "bound address"
    }
}

fn render_listener_addresses(
    addr: std::net::SocketAddr,
    auto: bool,
    advertise_addr: Option<std::net::SocketAddr>,
    listen_addrs: &[std::net::SocketAddr],
) -> Vec<String> {
    let addresses = if listen_addrs.is_empty() {
        vec![addr]
    } else {
        listen_addrs.to_vec()
    };
    let mut lines = Vec::new();
    if auto && addr.ip().is_unspecified() {
        if let Some(advertise_addr) = advertise_addr {
            lines.push(format!(
                "Listening on all interfaces ({}); invites use {advertise_addr}",
                addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        } else {
            lines.push(format!(
                "Listening on all interfaces ({})",
                addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    } else {
        lines.push(format!(
            "Listening on {}",
            addresses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if let Some(advertise_addr) =
            advertise_addr.filter(|advertised| !addresses.contains(advertised))
        {
            lines.push(format!("Invites use {advertise_addr}"));
        }
    }
    for address in &addresses {
        if is_public_listener_address(address.ip()) {
            lines.push(format!(
                "Warning: listening on public address {address}; use --allow-public only on a trusted network"
            ));
        }
    }
    lines
}

fn is_public_listener_address(address: std::net::IpAddr) -> bool {
    if address.is_unspecified() || address.is_loopback() || address.is_multicast() {
        return false;
    }
    if remuda::cluster::transport::advertise_addr::is_private_lan(address) {
        return false;
    }
    match address {
        std::net::IpAddr::V4(address) => {
            !address.is_link_local() && !address.is_broadcast() && !address.is_documentation()
        }
        std::net::IpAddr::V6(address) => {
            !address.is_unicast_link_local() && !address.is_unique_local()
        }
    }
}

fn render_init_listener_error(error: &std::io::Error) -> String {
    format!(
        "cluster init listener: {error}\nNext: remuda cluster init --no-listen or remuda cluster listen"
    )
}

fn cluster_listener_status_lines(
    status: Option<remuda_core::protocol::ListenerStatus>,
) -> Vec<String> {
    use remuda_core::protocol::ListenerStatus;

    match status {
        None => vec!["Listener: off (daemon not running)".into()],
        Some(ListenerStatus::Off) => {
            vec!["Listener: off (Next: remuda cluster listen)".into()]
        }
        Some(ListenerStatus::WaitingForLan(reason)) => vec![
            "Listener: waiting for a private LAN address".into(),
            listener_failure_next_step(&reason).into(),
        ],
        Some(ListenerStatus::On {
            addr,
            auto,
            advertise_addr,
            listen_addrs,
        }) => {
            let addresses = if listen_addrs.is_empty() {
                vec![addr]
            } else {
                listen_addrs.clone()
            };
            let mut lines = vec![format!(
                "Listener: on {} ({})",
                addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                if auto { "auto" } else { "explicit" }
            )];
            lines.extend(render_listener_addresses(
                addr,
                auto,
                advertise_addr,
                &listen_addrs,
            ));
            lines
        }
        Some(ListenerStatus::Failed(reason)) => vec![
            format!("Listener: failed: {reason}"),
            "Next: remuda cluster listen".into(),
        ],
    }
}

fn cluster_nodes() -> ExitCode {
    match remuda::cluster::membership::nodes::load() {
        Ok(Some((identity, registry))) => {
            let mut stdout = std::io::stdout().lock();
            match write_nodes_table(&mut stdout, &identity, &registry) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("cluster nodes: {error}")),
            }
        }
        Ok(None) => fail("cluster is not initialized; run `remuda cluster init`"),
        Err(error) => fail(format!("cluster nodes: {error}")),
    }
}

fn cluster_revoke_operator(key: &str) -> ExitCode {
    let client: [u8; 32] = match remuda::cluster::identity::encoding::decode_base64(key)
        .ok()
        .and_then(|key| key.try_into().ok())
    {
        Some(key) => key,
        None => return fail("invalid operator device public key"),
    };
    match remuda::cluster::transport::listener::revoke_operator_client(client) {
        Ok(()) => {
            println!("Operator device revoked.");
            ExitCode::SUCCESS
        }
        Err(error) => fail(format!("operator revoke: {error}")),
    }
}

struct OperatorInvite<'a> {
    standby: &'a str,
    terminal: bool,
    documents: bool,
}

fn cluster_invite(
    server: &str,
    path: &Path,
    bind_addr: Option<std::net::SocketAddr>,
    advertised_addr: Option<std::net::SocketAddr>,
    client: bool,
    owner: bool,
    operator: Option<OperatorInvite<'_>>,
) -> ExitCode {
    with_daemon(server, path, |daemon_path| {
        match remuda::cluster::status() {
            Ok(Some(_)) => {}
            Ok(None) => return fail(render_invite_not_initialized()),
            Err(error) => return fail(render_invite_state_error(&error)),
        }
        let listener_status = match bind_addr {
            Some(address) => remuda::cluster::listener_control::start(
                daemon_path,
                Some(ListenerConfig {
                    enabled: true,
                    bind: ListenerBind::Explicit(address),
                    allow_public: false,
                }),
            ),
            None => match remuda::cluster::listener_control::status(daemon_path) {
                remuda_core::protocol::ListenerStatus::Off => {
                    remuda::cluster::listener_control::start(daemon_path, None)
                }
                status => Ok(status),
            },
        };
        let listener_status = match listener_status {
            Ok(status) => status,
            Err(error) => return fail(render_invite_listener_start_error(&error)),
        };
        let bound_addr = match &listener_status {
            remuda_core::protocol::ListenerStatus::On {
                addr,
                advertise_addr,
                ..
            } => advertise_addr.unwrap_or(*addr),
            status => return fail(render_invite_listener_refusal(status)),
        };
        let advertised_addr = advertised_addr.unwrap_or(bound_addr);
        let message = if let Some(OperatorInvite {
            standby,
            terminal,
            documents,
        }) = operator
        {
            remuda::cluster::mint_operator_join_line(advertised_addr, standby, terminal, documents)
                .and_then(|line| line.encode())
        } else if owner {
            remuda::cluster::mint_owner_join_line(advertised_addr)
                .and_then(|line| line.encode_client())
        } else if client {
            remuda::cluster::mint_client_join_line(advertised_addr)
                .and_then(|line| line.encode_client())
        } else {
            remuda::cluster::mint_join_line(advertised_addr).and_then(|line| invite_message(&line))
        };
        match message {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(describe_cluster_error(
                "invite",
                &error,
                ClusterErrorContext::Address(advertised_addr),
            )),
        }
    })
}

fn render_invite_not_initialized() -> &'static str {
    "cluster is not initialized; run `remuda cluster init`"
}

fn render_invite_state_error(error: &std::io::Error) -> String {
    format!("cluster invite: {error}\nNext: remuda cluster init")
}

fn render_invite_listener_start_error(error: &std::io::Error) -> String {
    format!(
        "cluster invite: could not start the listener: {error}\n{}",
        listener_failure_next_step(&error.to_string())
    )
}

fn render_invite_listener_refusal(status: &remuda_core::protocol::ListenerStatus) -> String {
    use remuda_core::protocol::ListenerStatus;

    match status {
        ListenerStatus::Off => {
            "cluster invite: listener is off\nNext: remuda cluster listen".into()
        }
        ListenerStatus::WaitingForLan(reason) => format!(
            "cluster invite: listener is waiting for a private LAN address\n{}",
            listener_failure_next_step(reason)
        ),
        ListenerStatus::Failed(reason) => format!(
            "cluster invite: listener failed: {reason}\n{}",
            listener_failure_next_step(reason)
        ),
        ListenerStatus::On { .. } => unreachable!("an active listener can accept invitations"),
    }
}

fn cluster_join_command(
    server: &str,
    path: &Path,
    fingerprint: Option<&str>,
    invitation: &remuda::cluster::membership::invitation::JoinLine,
    bind_addr: Option<std::net::SocketAddr>,
) -> ExitCode {
    let fingerprint = match fingerprint {
        Some(fingerprint) => fingerprint,
        None => {
            if join_confirmation(
                std::io::stdin().is_terminal(),
                std::io::stderr().is_terminal(),
            )
            .is_err()
            {
                eprintln!("remuda: cluster join: a noninteractive join requires the issuer fingerprint.\nNext: use `remuda cluster join FINGERPRINT 'JOIN_LINE'` with a fingerprint verified independently.");
                return ExitCode::from(2);
            }
            match confirm_join(invitation) {
                Ok(true) => invitation.issuer_fingerprint.as_str(),
                Ok(false) => {
                    eprintln!(
                        "Join cancelled.\nNext: compare with `remuda cluster` on the inviting machine, then run the join command again."
                    );
                    return ExitCode::FAILURE;
                }
                Err(error) => return fail(format!("cluster join confirmation: {error}")),
            }
        }
    };
    if let Err(error) = invitation.verify_pin(fingerprint) {
        return fail(describe_cluster_error(
            "join",
            &error,
            ClusterErrorContext::Join(invitation),
        ));
    }
    // A pasted-twice join line: the issuer is already in our registry, so
    // there is nothing to send (its member reply is not a join response).
    if let Ok(Some((identity, registry))) = remuda::cluster::membership::nodes::load() {
        if registry.authorized_nodes.iter().any(|entry| {
            entry.node_fp == invitation.issuer_fingerprint
                && entry.node_fp != identity.node_fp
                && entry.state == remuda::cluster::membership::registry::NodeState::Admitted
        }) {
            // A revoked node keeps no tombstone of itself: the notice is the
            // only local sign (none yet if revoked while offline). An
            // unreadable notice falls through to the network path.
            match remuda::cluster::configuration::revoked_notice() {
                Ok(None) => {
                    println!(
                        "Already a member of {}'s cluster.\nNext: remuda cluster nodes",
                        remuda::cluster::membership::addressing::node_label(
                            &invitation.issuer_fingerprint
                        )
                    );
                    return ExitCode::SUCCESS;
                }
                Ok(Some(notice)) => {
                    let _ = write_revocation_notice(&mut std::io::stderr().lock(), &notice);
                    return ExitCode::FAILURE;
                }
                Err(_) => {}
            }
        }
        if registry.authorized_nodes.iter().any(|entry| {
            entry.node_fp != identity.node_fp
                && entry.node_fp != invitation.issuer_fingerprint
                && entry.state == remuda::cluster::membership::registry::NodeState::Admitted
        }) {
            return fail(
                "cluster join: this identity already belongs to a different cluster\nNext: run `remuda cluster init --new-identity`, then join with a new invite",
            );
        }
    }
    match with_prepared_join_identity(|| {
        with_daemon(server, path, |daemon_path| {
            cluster_join_with_listener(daemon_path, fingerprint, invitation, bind_addr)
        })
    }) {
        Ok(exit_code) => exit_code,
        Err(error) => fail(render_join_identity_prepare_error(&error)),
    }
}

fn render_join_identity_prepare_error(error: &std::io::Error) -> String {
    let next = if error.to_string().contains("cluster registry exists but") {
        "Next: restore the missing identity.key backup before joining"
    } else {
        "Next: remuda cluster init, then run the join command again"
    };
    format!("cluster join: could not prepare the local identity: {error}\n{next}")
}

fn with_prepared_join_identity<T>(operation: impl FnOnce() -> T) -> std::io::Result<T> {
    remuda::cluster::ensure_join_identity()?;
    Ok(operation())
}

fn cluster_join_with_listener(
    daemon_path: &Path,
    fingerprint: &str,
    invitation: &remuda::cluster::membership::invitation::JoinLine,
    bind_addr: Option<std::net::SocketAddr>,
) -> ExitCode {
    let listener_snapshot = match remuda::cluster::listener_config::read() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return fail(format!(
                "cluster join: could not read the saved listener config: {error}"
            ))
        }
    };
    if bind_addr.is_some()
        && listener_snapshot
            .as_ref()
            .is_some_and(|config| !config.enabled)
    {
        eprintln!(
            "cluster join: --bind explicitly enables the listener despite the saved --no-listen setting."
        );
    }
    let mut restore_guard = JoinListenerRestoreGuard::new(daemon_path, listener_snapshot.clone());
    // Install before listener start: finish_join_listener_start checks signals after reload
    // and restores the config, so moving this below start could leave an interrupted join unobserved.
    #[cfg(unix)]
    let signal_handler = match JoinInterruptHandler::install() {
        Ok(handler) => handler,
        Err(error) => {
            return fail(describe_cluster_error(
                "join",
                &error,
                ClusterErrorContext::Join(invitation),
            ))
        }
    };
    let listener_status = start_join_listener(
        daemon_path,
        &mut restore_guard,
        listener_snapshot.as_ref(),
        bind_addr,
    );
    let listener_status = match listener_status {
        JoinListenerStartOutcome::Started(listener_status) => listener_status,
        #[cfg(unix)]
        JoinListenerStartOutcome::Cancelled(exit_code) => return exit_code,
    };
    let listener_status = match listener_status {
        Ok(status) => status,
        Err(error) => {
            let rollback_error = restore_join_listener(&mut restore_guard);
            return fail(render_join_failure(
                render_join_listener_start_error(&error),
                rollback_error.as_deref(),
            ));
        }
    };
    let bound_addr = match listener_status {
        remuda_core::protocol::ListenerStatus::On {
            addr,
            advertise_addr,
            ..
        } => Some(advertise_addr.unwrap_or(addr)),
        remuda_core::protocol::ListenerStatus::Off => None,
        status => {
            let message = render_join_listener_refusal(&status);
            let rollback_error = restore_join_listener(&mut restore_guard);
            return fail(render_join_failure(message, rollback_error.as_deref()));
        }
    };

    let join_fingerprint = fingerprint.to_owned();
    let join_invitation = invitation.clone();
    let join = move || cluster_join(&join_fingerprint, &join_invitation, bound_addr);
    #[cfg(unix)]
    let join_session = run_join_interruptible(signal_handler, join);
    #[cfg(not(unix))]
    let join_session = run_join_interruptible(join);
    let (join_outcome, signal_session) = match join_session {
        Ok(mut session) => (session.take_outcome(), Some(session)),
        Err(error) => (JoinRun::Finished(Err(error)), None),
    };
    let exit_code = match join_outcome {
        #[cfg(unix)]
        JoinRun::Cancelled => cancel_join_with_restore(&mut restore_guard),
        JoinRun::Finished(Ok(())) => {
            restore_guard.disarm();
            println!("{}", join_success_message(invitation, fingerprint));
            if bound_addr.is_none() {
                println!("Joined as a client; cluster listener remains off (--no-listen).");
            }
            report_cluster_pushes();
            println!("{}", next_step_join());
            ExitCode::SUCCESS
        }
        JoinRun::Finished(Err(error)) => {
            let message =
                describe_cluster_error("join", &error, ClusterErrorContext::Join(invitation));
            let rollback_error = restore_join_listener(&mut restore_guard);
            fail(render_join_failure(message, rollback_error.as_deref()))
        }
    };
    drop(signal_session);
    exit_code
}

struct JoinListenerRestoreGuard {
    daemon_path: PathBuf,
    snapshot: Option<ListenerConfig>,
    expected: Option<ListenerConfig>,
    expected_off: bool,
    armed: bool,
}

impl JoinListenerRestoreGuard {
    fn new(daemon_path: &Path, snapshot: Option<ListenerConfig>) -> Self {
        let expected_off = snapshot.as_ref().is_none_or(|config| !config.enabled);
        Self {
            daemon_path: daemon_path.to_path_buf(),
            expected: snapshot.clone(),
            snapshot,
            expected_off,
            armed: true,
        }
    }

    fn set_expected(&mut self, expected: Option<ListenerConfig>) {
        self.expected = expected;
    }

    fn set_join_configs(
        &mut self,
        snapshot: Option<ListenerConfig>,
        expected: Option<ListenerConfig>,
    ) {
        self.expected_off = snapshot.as_ref().is_none_or(|config| !config.enabled);
        self.snapshot = snapshot;
        self.expected = expected;
    }

    fn restore(&mut self) -> std::io::Result<remuda::cluster::listener_control::RestoreOutcome> {
        self.armed = false;
        remuda::cluster::listener_control::restore(
            &self.daemon_path,
            self.expected.as_ref(),
            self.snapshot.take(),
        )
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for JoinListenerRestoreGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.restore();
        }
    }
}

fn restore_join_listener(guard: &mut JoinListenerRestoreGuard) -> Option<String> {
    use remuda::cluster::listener_control::RestoreOutcome;

    match guard.restore() {
        Ok(RestoreOutcome::Restored(remuda_core::protocol::ListenerStatus::On {
            addr, ..
        })) if guard.expected_off => Some(render_join_listener_unexpected_on(addr)),
        Ok(RestoreOutcome::Restored(_)) => None,
        Ok(RestoreOutcome::SkippedChanged) => Some(render_join_listener_changed_during_join()),
        Err(error) => Some(render_join_listener_restore_error(&error)),
    }
}

#[derive(Debug)]
enum JoinRun {
    Finished(std::io::Result<()>),
    #[cfg(unix)]
    Cancelled,
}

enum JoinListenerStartOutcome {
    Started(std::io::Result<remuda_core::protocol::ListenerStatus>),
    #[cfg(unix)]
    Cancelled(ExitCode),
}

fn start_join_listener(
    daemon_path: &Path,
    restore_guard: &mut JoinListenerRestoreGuard,
    _listener_snapshot: Option<&ListenerConfig>,
    bind_addr: Option<std::net::SocketAddr>,
) -> JoinListenerStartOutcome {
    match bind_addr {
        Some(address) => start_join_listener_with_config(
            daemon_path,
            restore_guard,
            ListenerConfig {
                enabled: true,
                bind: ListenerBind::Explicit(address),
                allow_public: false,
            },
        ),
        None => finish_join_listener_start(restore_guard, |restore_guard| {
            remuda::cluster::listener_control::start_for_join(daemon_path, |snapshot, expected| {
                restore_guard.set_join_configs(snapshot, expected)
            })
        }),
    }
}

fn start_join_listener_with_config(
    daemon_path: &Path,
    restore_guard: &mut JoinListenerRestoreGuard,
    config: ListenerConfig,
) -> JoinListenerStartOutcome {
    finish_join_listener_start(restore_guard, |restore_guard| {
        remuda::cluster::listener_control::start_with_config_written(
            daemon_path,
            Some(config.clone()),
            || restore_guard.set_expected(Some(config)),
        )
    })
}

fn finish_join_listener_start(
    restore_guard: &mut JoinListenerRestoreGuard,
    start: impl FnOnce(
        &mut JoinListenerRestoreGuard,
    ) -> std::io::Result<remuda_core::protocol::ListenerStatus>,
) -> JoinListenerStartOutcome {
    finish_join_listener_start_with_reporter(restore_guard, start, |message| {
        eprintln!("{message}");
    })
}

fn finish_join_listener_start_with_reporter(
    restore_guard: &mut JoinListenerRestoreGuard,
    start: impl FnOnce(
        &mut JoinListenerRestoreGuard,
    ) -> std::io::Result<remuda_core::protocol::ListenerStatus>,
    report: impl FnMut(&str),
) -> JoinListenerStartOutcome {
    let result = start(restore_guard);
    #[cfg(unix)]
    {
        let mut report = report;
        if JOIN_INTERRUPTED.load(Ordering::Acquire) {
            if let Err(error) = &result {
                report(&format!(
                    "\x1b[31m{}\x1b[0m",
                    format_failure(&render_join_listener_start_error(error))
                ));
            }
            return JoinListenerStartOutcome::Cancelled(cancel_join_with_restore_with_reporter(
                restore_guard,
                &mut report,
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = report;
    JoinListenerStartOutcome::Started(result)
}

#[cfg(unix)]
fn cancel_join_with_restore(restore_guard: &mut JoinListenerRestoreGuard) -> ExitCode {
    cancel_join_with_restore_with_reporter(restore_guard, |message| eprintln!("{message}"))
}

#[cfg(unix)]
fn cancel_join_with_restore_with_reporter(
    restore_guard: &mut JoinListenerRestoreGuard,
    mut report: impl FnMut(&str),
) -> ExitCode {
    let restore_warning = restore_join_listener(restore_guard);
    report("Join cancelled.\nNext: compare with `remuda cluster` on the inviting machine, then run the join command again.");
    if let Some(warning) = restore_warning {
        report(&warning);
    }
    ExitCode::from((128 + JOIN_INTERRUPT_SIGNAL.load(Ordering::Acquire)) as u8)
}

struct JoinRunSession {
    outcome: Option<JoinRun>,
    #[cfg(unix)]
    handler: JoinInterruptHandler,
}

impl JoinRunSession {
    fn take_outcome(&mut self) -> JoinRun {
        #[cfg(unix)]
        let _ = &self.handler;
        self.outcome.take().expect("join session has an outcome")
    }
}

#[cfg(unix)]
fn run_join_interruptible(
    handler: JoinInterruptHandler,
    join: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<JoinRunSession> {
    Ok(JoinRunSession {
        outcome: Some(wait_for_join(&JOIN_INTERRUPTED, join)),
        handler,
    })
}

#[cfg(not(unix))]
// ponytail: Windows has no console Ctrl-C handler here, so an interrupted join
// can exit without restoring its listener config.
fn run_join_interruptible(
    join: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<JoinRunSession> {
    Ok(JoinRunSession {
        outcome: Some(JoinRun::Finished(join())),
    })
}

#[cfg(unix)]
struct JoinInterruptHandler {
    previous: Vec<(libc::c_int, libc::sighandler_t)>,
}

#[cfg(unix)]
impl JoinInterruptHandler {
    fn install() -> std::io::Result<Self> {
        JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
        JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
        let mut previous = Vec::with_capacity(3);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: install the flag-only handler for this signal, retaining its prior action.
            let prior = unsafe {
                libc::signal(
                    signal,
                    record_join_interrupt as *const () as libc::sighandler_t,
                )
            };
            if prior == libc::SIG_ERR {
                let error = std::io::Error::last_os_error();
                for (installed_signal, old_handler) in previous.drain(..).rev() {
                    // SAFETY: restore the disposition returned by the earlier signal call.
                    unsafe {
                        libc::signal(installed_signal, old_handler);
                    }
                }
                return Err(error);
            }
            if prior == libc::SIG_IGN {
                // Preserve signals ignored by the caller (for example SIGHUP under nohup).
                if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
                    let error = std::io::Error::last_os_error();
                    for (installed_signal, old_handler) in previous.drain(..).rev() {
                        // SAFETY: restore the disposition returned by the earlier signal call.
                        unsafe {
                            libc::signal(installed_signal, old_handler);
                        }
                    }
                    return Err(error);
                }
                continue;
            }
            previous.push((signal, prior));
        }
        Ok(Self { previous })
    }
}

#[cfg(unix)]
impl Drop for JoinInterruptHandler {
    fn drop(&mut self) {
        for (signal, previous) in self.previous.drain(..).rev() {
            // SAFETY: restore the disposition returned when this handler was installed.
            unsafe {
                libc::signal(signal, previous);
            }
        }
    }
}

#[cfg(unix)]
fn wait_for_join(
    cancelled: &AtomicBool,
    join: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> JoinRun {
    if cancelled.load(Ordering::Acquire) {
        return JoinRun::Cancelled;
    }
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(join());
    });
    loop {
        if cancelled.load(Ordering::Acquire) {
            return JoinRun::Cancelled;
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return JoinRun::Finished(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => match worker.join() {
                Err(panic) => std::panic::resume_unwind(panic),
                Ok(()) => {
                    return JoinRun::Finished(Err(std::io::Error::other(
                        "join worker ended without a result",
                    )))
                }
            },
        }
    }
}

fn render_join_failure(message: String, rollback_error: Option<&str>) -> String {
    match rollback_error {
        Some(rollback_error) => format!("{message}\n{rollback_error}"),
        None => message,
    }
}

fn render_join_listener_start_error(error: &std::io::Error) -> String {
    format!(
        "cluster join: could not start the listener: {error}\n{}",
        listener_failure_next_step(&error.to_string())
    )
}

fn render_join_listener_refusal(status: &remuda_core::protocol::ListenerStatus) -> String {
    use remuda_core::protocol::ListenerStatus;

    match status {
        ListenerStatus::Off => "cluster join: listener is off\nNext: remuda cluster listen".into(),
        ListenerStatus::WaitingForLan(reason) => format!(
            "cluster join: listener is waiting for a private LAN address\n{}",
            listener_failure_next_step(reason)
        ),
        ListenerStatus::Failed(reason) => format!(
            "cluster join: listener failed: {reason}\n{}",
            listener_failure_next_step(reason)
        ),
        ListenerStatus::On { .. } => unreachable!("an active listener can accept joins"),
    }
}

fn render_join_listener_restore_error(error: &std::io::Error) -> String {
    format!("cluster join: could not restore the saved listener config: {error}\nNext: check `remuda cluster` and run `remuda cluster listen --off` if the listener should be disabled.")
}

fn render_join_listener_unexpected_on(addr: std::net::SocketAddr) -> String {
    format!("cluster join: listener remains on at {addr}\nNext: run `remuda cluster listen --off` and check `remuda cluster`.")
}

fn render_join_listener_changed_during_join() -> String {
    "cluster join: listener config changed during join; leaving the current config unchanged. Next: check `remuda cluster`.".into()
}

#[derive(Clone, Copy)]
enum ClusterErrorContext<'a> {
    Address(std::net::SocketAddr),
    Join(&'a remuda::cluster::membership::invitation::JoinLine),
}

impl ClusterErrorContext<'_> {
    fn address(self) -> std::net::SocketAddr {
        match self {
            Self::Address(address) => address,
            Self::Join(invitation) => invitation.issuer_addr,
        }
    }
}

fn describe_cluster_error(
    verb: &str,
    error: &std::io::Error,
    context: ClusterErrorContext<'_>,
) -> String {
    let kind = error.kind();
    let detail = error.to_string();
    let detail = match context {
        ClusterErrorContext::Join(invitation) => {
            detail.replace(invitation.token.as_str(), "[redacted]")
        }
        ClusterErrorContext::Address(_) => detail,
    };
    match verb {
        "join" => {
            let address = context.address();
            let reason = match kind {
                std::io::ErrorKind::ConnectionRefused => Some("connection refused"),
                std::io::ErrorKind::TimedOut => Some("connection timed out"),
                _ => None,
            };
            if let Some(reason) = reason {
                return format!(
                    "cluster join: cannot reach {address} ({reason}).\nNext: on the inviting machine, check `remuda cluster listen` is running on that address."
                );
            }
            if kind == std::io::ErrorKind::PermissionDenied && detail == "join was refused" {
                return "cluster join: the invitation was refused (join lines work once and expire after 10 minutes).\nNext: run `remuda cluster invite` on the inviting machine again.".into();
            }
            if kind == std::io::ErrorKind::PermissionDenied
                && detail.starts_with("issuer fingerprint mismatch:")
            {
                let ClusterErrorContext::Join(invitation) = context else {
                    return "cluster join: issuer fingerprint mismatch.\nNext: ask the inviting machine to run `remuda cluster` and read its Fingerprint line.".into();
                };
                let mismatch = describe_fingerprint_mismatch(&detail, invitation);
                return format!(
                    "cluster join: {mismatch}.\nNext: ask the inviting machine to run `remuda cluster` and read its Fingerprint line."
                );
            }
            if kind == std::io::ErrorKind::PermissionDenied && error.raw_os_error() == Some(1) {
                return format!(
                    "cluster join: cannot reach {address} (the OS blocked the connection).\nNext: the OS blocked the connection; allow remuda network access (macOS: System Settings > Privacy & Security > Local Network), then retry the same join command."
                );
            }
            format!("cluster join: {detail}.\nNext: check the invitation and try again.")
        }
        "listen" => {
            let address = context.address();
            if kind == std::io::ErrorKind::PermissionDenied
                && detail == "wildcard listener bind requires explicit public-bind opt-in"
                && address.ip().is_unspecified()
            {
                return "cluster listener: binding all interfaces needs --allow-public (or use this machine's LAN IP).\nNext: add --allow-public or bind this machine's LAN IP.".into();
            }
            if kind == std::io::ErrorKind::AddrNotAvailable {
                return format!(
                    "cluster listener: {} is not an address of this machine.\nNext: run `remuda cluster listen` to use this machine's detected private address.",
                    address.ip()
                );
            }
            format!("cluster listener: {detail}.\nNext: check the bind address and run `remuda cluster listen` again.")
        }
        "invite" => {
            let address = context.address();
            if kind == std::io::ErrorKind::InvalidData
                && detail == "invalid cluster join line"
                && address.ip().is_unspecified()
            {
                return "cluster invite: use an address of this machine that the other machine can reach, e.g. --bind 192.168.1.20:7441.\nNext: rerun `remuda cluster invite` with that address.".into();
            }
            format!("cluster invite: {detail}.\nNext: check the bind address and run `remuda cluster invite` again.")
        }
        _ => format!("cluster {verb}: operation failed.\nNext: run `remuda help` for commands."),
    }
}

fn describe_fingerprint_mismatch(
    detail: &str,
    invitation: &remuda::cluster::membership::invitation::JoinLine,
) -> String {
    let expected = detail
        .strip_prefix("issuer fingerprint mismatch: expected ")
        .and_then(|rest| rest.split_once(", received ").map(|(expected, _)| expected))
        .unwrap_or("the supplied fingerprint");
    let token = invitation.token.as_str();
    let expected = safe_fingerprint_field(expected, token);
    let received = safe_fingerprint_field(
        &remuda::cluster::identity::encoding::fingerprint(&invitation.issuer_static_pubkey),
        token,
    );
    let declared = safe_fingerprint_field(&invitation.issuer_fingerprint, token);
    format!(
        "issuer fingerprint mismatch: expected {expected}, received {received} (invitation declares {declared})"
    )
}

fn safe_fingerprint_field(value: &str, token: &str) -> String {
    if value.starts_with("SHA256:")
        && value.len() <= 64
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b':'))
        && !value.contains(token)
    {
        value.to_owned()
    } else {
        "the supplied fingerprint".into()
    }
}

fn remote_control_label(enabled: bool) -> &'static str {
    if enabled {
        "enabled"
    } else {
        "disabled"
    }
}

fn remote_control_status_lines(enabled: bool) -> (&'static str, &'static str) {
    let setting = if enabled {
        "Remote resize and close: enabled"
    } else {
        "Remote resize and close: disabled"
    };
    (
        setting,
        "Admitted nodes can always type into every session; this setting only refuses remote resize and close.",
    )
}

fn cluster_call(
    target: &str,
    address: Option<std::net::SocketAddr>,
    action: CallAction,
    json: bool,
) -> ExitCode {
    use remuda::cluster::queries::{resolve_call, ResolvedCall};
    use remuda::cluster::remote::ClusterClient;
    let (address, pinned_static_key) = match resolve_call(target, address) {
        Ok(ResolvedCall::Local) => return cluster_call_local_target(target),
        Ok(ResolvedCall::Remote {
            address,
            pinned_static_key,
            ..
        }) => (address, pinned_static_key),
        Err(error) => {
            if matches!(action, CallAction::Support)
                && json
                && error.kind() == std::io::ErrorKind::InvalidInput
                && error.to_string().contains("no registry endpoint")
            {
                eprintln!("cluster call: {error}");
                return support_json("no-endpoint", 2);
            }
            return cluster_call_failure(error);
        }
    };
    let private_key = match remuda::cluster::identity::load_static_private_key() {
        Ok(key) => key,
        Err(error) => return fail(format!("cluster call: {error}")),
    };
    if matches!(action, CallAction::Support) {
        return cluster_call_support(address, &pinned_static_key, &private_key, json);
    }
    let request = match &action {
        CallAction::List => remuda_core::protocol::Request::List,
        CallAction::Capture(session) => remuda_core::protocol::Request::CaptureStyled {
            name: session.clone(),
            scrollback: 0,
        },
        CallAction::Support => unreachable!("handled above"),
    };
    match ClusterClient::system().request(address, &pinned_static_key, &private_key, &request) {
        Ok(response) => cluster_call_render(action, response, json),
        Err(error) => {
            let (word, code) = cluster_call_error_word(&error);
            eprintln!("cluster call: {word}: {error}");
            ExitCode::from(code)
        }
    }
}

/// Stable list/capture failure words, so scripts do not depend on Display text.
fn cluster_call_error_word(error: &remuda::cluster::remote::ClientError) -> (&'static str, u8) {
    use remuda::cluster::remote::ClientError;
    match error {
        ClientError::Timeout => ("timeout", 3),
        ClientError::Unreachable
        | ClientError::PeerNotListening
        | ClientError::PeerClosedConnection
        | ClientError::OsBlockedConnection => ("unreachable", 3),
        ClientError::Refused(_) => ("refused", 4),
        ClientError::Crypto => ("crypto", 5),
        ClientError::BadResponse => ("bad response", 5),
        ClientError::PeerTooNew => ("protocol", 5),
        ClientError::RequestTooLarge => ("too large", 5),
    }
}

fn cluster_call_render(
    action: CallAction,
    response: remuda_core::protocol::Response,
    json: bool,
) -> ExitCode {
    use remuda_core::protocol::Response;
    let response = sanitize_peer_response(response);
    if let Response::Error(message) = &response {
        eprintln!("cluster call: {message}");
        return ExitCode::from(4);
    }
    if json {
        return match serde_json::to_string_pretty(&response) {
            Ok(value) => {
                println!("{value}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("cluster call: {error}")),
        };
    }
    match (&action, response) {
        (CallAction::List, Response::Sessions(sessions)) => {
            for session in sessions {
                println!(
                    "{}\t{}",
                    session.name,
                    if session.alive { "live" } else { "ended" }
                );
            }
            ExitCode::SUCCESS
        }
        (CallAction::Capture(_), Response::StyledScreen { rows, .. }) => {
            for row in rows {
                println!(
                    "{}",
                    row.into_iter().map(|run| run.text).collect::<String>()
                );
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("cluster call: peer returned an unexpected response");
            ExitCode::from(5)
        }
    }
}

/// A target naming this node is refused: the local daemon is never a fallback
/// for a remote call, so a typo cannot list or capture local sessions.
fn cluster_call_local_target(target: &str) -> ExitCode {
    eprintln!("cluster call: {target} is this node; there is no local fallback");
    ExitCode::from(2)
}

/// The read-only `support` probe. Exactly one `RemoteInputSupport` is sent; it
/// never reads or writes settings, never lists, and never authorizes a send.
fn cluster_call_support(
    address: std::net::SocketAddr,
    pinned_static_key: &[u8],
    private_key: &[u8],
    json: bool,
) -> ExitCode {
    use remuda::cluster::remote::{ClientError, ClusterClient};
    use remuda_core::protocol::{Request, Response};
    match ClusterClient::system().request(
        address,
        pinned_static_key,
        private_key,
        &Request::RemoteInputSupport,
    ) {
        Ok(Response::Ok) => {
            if json {
                return support_json("supported", 0);
            }
            println!("supported: this peer answers the per-session remote-input probe");
            ExitCode::SUCCESS
        }
        Ok(Response::Error(reason)) if reason == "invalid remote request" => {
            if json {
                return support_json("old-peer", 4);
            }
            eprintln!(
                "cluster call: old peer: upgrade the peer to answer the per-session remote-input probe; not written"
            );
            ExitCode::from(4)
        }
        Ok(Response::Error(reason)) => support_refused(&reason, json),
        Ok(Response::RemoteControlDisabled) => {
            support_refused("the target refused the support probe", json)
        }
        Ok(_) => support_protocol("peer returned an unexpected response", json),
        Err(error) => match error {
            ClientError::Crypto
            | ClientError::BadResponse
            | ClientError::PeerTooNew
            | ClientError::RequestTooLarge => support_protocol(&error.to_string(), json),
            ClientError::Refused(_) => {
                support_refused(&format!("peer refused the probe ({error})"), json)
            }
            ClientError::Unreachable
            | ClientError::PeerNotListening
            | ClientError::PeerClosedConnection
            | ClientError::OsBlockedConnection
            | ClientError::Timeout => {
                let word = if matches!(error, ClientError::Timeout) {
                    "timeout"
                } else {
                    "unreachable"
                };
                eprintln!("cluster call: support {word}: {error}");
                if json {
                    return support_json("timeout", 3);
                }
                ExitCode::from(3)
            }
        },
    }
}

fn support_json(kind: &str, code: u8) -> ExitCode {
    println!("{}", serde_json::json!({ "support": kind }));
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code)
    }
}

fn support_refused(reason: &str, json: bool) -> ExitCode {
    if json {
        return support_json("refused", 4);
    }
    let reason = remuda::text::strip_terminal_controls(reason);
    eprintln!("cluster call: refused: {reason}");
    ExitCode::from(4)
}

fn support_protocol(reason: &str, json: bool) -> ExitCode {
    let reason = remuda::text::strip_terminal_controls(reason);
    eprintln!("cluster call: support protocol failure: {reason}");
    if json {
        return support_json("protocol", 5);
    }
    ExitCode::from(5)
}

fn cluster_call_failure(error: std::io::Error) -> ExitCode {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => 4,
        std::io::ErrorKind::InvalidInput => 2,
        std::io::ErrorKind::InvalidData => 5,
        _ => 1,
    };
    eprintln!("cluster call: {error}");
    ExitCode::from(code)
}

fn sanitize_peer_response(
    mut response: remuda_core::protocol::Response,
) -> remuda_core::protocol::Response {
    use remuda_core::protocol::Response;

    fn strip(text: &mut String) {
        *text = remuda::text::strip_terminal_controls(text).into_owned();
    }

    match &mut response {
        Response::Sessions(sessions) => {
            for session in sessions {
                strip(&mut session.id);
                strip(&mut session.name);
                if let Some(instance_id) = &mut session.instance_id {
                    strip(instance_id);
                }
                // Remote aging is not implemented yet; withhold the local-only
                // OSC enrichment rather than publish a stale snapshot as fresh.
                session.program_status = None;
                session.program_title = None;
                session.program_status_age_ms = None;
                if let Some(team) = &mut session.team {
                    if let Some(kind) = &mut team.agent_kind {
                        strip(kind);
                    }
                    if let Some(model) = &mut team.model {
                        strip(model);
                    }
                    if let Some(leader) = &mut team.leader {
                        strip(&mut leader.name);
                        strip(&mut leader.instance_id);
                    }
                    // An identity with unsafe text must never be normalized into a match.
                    if team.remote_leader.as_ref().is_some_and(|remote| {
                        remote.validate().is_err()
                            || [&remote.leader.name, &remote.leader.instance_id]
                                .into_iter()
                                .any(|text| {
                                    remuda::text::strip_terminal_controls(text) != text.as_str()
                                })
                    }) {
                        team.remote_leader = None;
                    }
                }
            }
        }
        Response::Screen(text) | Response::Value(text) | Response::Error(text) => strip(text),
        Response::StyledScreen { rows, .. } => {
            for run in rows.iter_mut().flatten() {
                strip(&mut run.text);
            }
        }
        Response::CommandResult {
            stdout_base64,
            stderr_base64,
            ..
        } => {
            strip(stdout_base64);
            strip(stderr_base64);
        }
        Response::Entries(entries) => {
            for entry in entries {
                strip(entry);
            }
        }
        _ => {}
    }
    response
}

/// `remuda cluster leave`: drain, have a peer revoke this node, then move the
/// cluster folder aside. Exits 75 with nothing changed while a peer refuses.
fn cluster_leave(path: &Path, yes: bool) -> ExitCode {
    use remuda::cluster::leave::{self, Asked};
    let (identity, registry) = match remuda::cluster::membership::nodes::load() {
        Ok(Some(nodes)) => nodes,
        Ok(None) => return fail("cluster is not initialized; nothing to leave"),
        Err(error) => return fail(format!("cluster leave: {error}")),
    };
    let label = remuda::cluster::membership::addressing::node_label(&identity.node_fp);
    let peers = registry
        .authorized_nodes
        .iter()
        .filter(|node| {
            node.node_fp != identity.node_fp
                && node.state == remuda::cluster::membership::registry::NodeState::Admitted
        })
        .count();
    let left = match leave::left_dir() {
        Ok(left) => left,
        Err(error) => return fail(format!("cluster leave: {error}")),
    };
    let cluster_dir = left.with_file_name("cluster");
    println!("Leaving the cluster as {label}:");
    if peers > 0 {
        println!("  - other nodes take copies of its files, then one of them revokes it");
    }
    println!("  - move {} to {}", cluster_dir.display(), left.display());
    println!(
        "  - delete there: {} (vfs/ and audit.jsonl stay)",
        leave::FORGOTTEN_FILES.join(", ")
    );
    let prompt = match revoke_confirmation(
        yes,
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
    ) {
        Ok(prompt) => prompt,
        Err(message) => return fail(message),
    };
    match confirm_leave(prompt) {
        Ok(true) => {}
        Ok(false) => {
            println!("Leave cancelled.");
            return ExitCode::SUCCESS;
        }
        Err(error) => return fail(format!("cluster leave: {error}")),
    }
    let daemon_up = remuda::connection::ipc::connect(path).is_ok();
    if peers > 0 {
        let mut asked = leave::ask_peers();
        if matches!(asked, Ok(Asked::Refused(_))) && daemon_up {
            match remuda::drive::commands::drain_in_daemon(path) {
                Ok(_) => asked = leave::ask_peers(),
                Err(error) => return fail(format!("cluster leave: drain: {error}")),
            }
        }
        match asked {
            Ok(Asked::Revoked(by)) => println!("{by} revoked this node."),
            Ok(Asked::Refused(refusals)) => {
                for (node, reason) in refusals {
                    eprintln!("{node} refused: {reason}");
                }
                eprintln!("Nothing changed here. Fix the above, then run `remuda cluster leave` again.");
                return ExitCode::from(75);
            }
            Ok(Asked::Unreachable) => eprintln!(
                "warning: no other node answered; later, on one of them, run `remuda cluster revoke {label}`"
            ),
            Err(error) => return fail(format!("cluster leave: {error}")),
        }
    }
    if daemon_up {
        if let Err(error) = remuda::cluster::listener_control::stop(path) {
            return fail(format!("cluster leave: stopping the listener: {error}"));
        }
    }
    if let Err(error) = leave::forget(&left) {
        return fail(format!(
            "cluster leave: moving {} failed: {error}",
            cluster_dir.display()
        ));
    }
    println!("Moved the cluster folder to {}.", left.display());
    println!("Its vfs/ keeps this node's files for reading; do not move it back to rejoin, or deleted files can return.");
    println!("Next: run `remuda cluster init` or `remuda cluster join` to start again.");
    ExitCode::SUCCESS
}

fn confirm_leave(prompt: bool) -> std::io::Result<bool> {
    use std::io::{self, Write};
    if !prompt {
        return Ok(true);
    }
    let mut stderr = io::stderr().lock();
    write!(stderr, "Leave the cluster? [y/N] ")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(confirmation_answer_is_yes(&answer))
}

fn cluster_alias(target: &str, alias: Option<&str>) -> ExitCode {
    let fingerprint = match remuda::cluster::membership::nodes::snapshot() {
        Ok(Some(snapshot)) => match snapshot.resolve_user_target(target) {
            Ok(entry) => entry.node_fp.clone(),
            Err(error) => return fail(format!("cluster alias: {error}")),
        },
        Ok(None) => target.to_owned(),
        Err(error) => return fail(format!("cluster alias: {error}")),
    };
    match remuda::cluster::configuration::set_node_alias(&fingerprint, alias) {
        Ok(pushes) => {
            println!("Node alias updated and shared with the cluster.");
            report_cluster_push_results(pushes);
            ExitCode::SUCCESS
        }
        Err(error) => fail(format!("cluster alias: {error}")),
    }
}

fn cluster_revoke(target: &str, yes: bool) -> ExitCode {
    let snapshot = match remuda::cluster::membership::nodes::snapshot() {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return fail("cluster is not initialized; run `remuda cluster init`"),
        Err(error) => return fail(format!("cluster revoke: {error}")),
    };
    let entry = match snapshot.resolve_user_target(target) {
        Ok(entry) => entry,
        Err(error) => return fail(format!("cluster revoke: {error}")),
    };
    if entry.node_fp == snapshot.identity.node_fp {
        return fail("cluster revoke: cannot revoke self");
    }
    if entry.state == remuda::cluster::membership::registry::NodeState::Revoked {
        println!(
            "Node {} is already revoked.",
            remuda::cluster::membership::addressing::node_label(&entry.node_fp)
        );
        return ExitCode::SUCCESS;
    }
    let fingerprint = entry.node_fp.clone();
    let label = remuda::cluster::membership::addressing::node_label(&entry.node_fp);
    let prompt = match revoke_confirmation(
        yes,
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
    ) {
        Ok(prompt) => prompt,
        Err(message) => return fail(message),
    };
    match confirm_revoke(&label, &fingerprint, prompt) {
        Ok(false) => {
            println!("Revocation cancelled.");
            return ExitCode::SUCCESS;
        }
        Ok(true) => {}
        Err(error) => return fail(format!("cluster revoke: {error}")),
    }
    match remuda::cluster::revoke_local(&fingerprint) {
        Ok(remuda::cluster::RevokeOutcome::Revoked) => {
            println!("Node {label} revoked locally.");
            report_revocation_pushes(&fingerprint);
            ExitCode::SUCCESS
        }
        Ok(remuda::cluster::RevokeOutcome::AlreadyRevoked) => {
            println!("Node {label} is already revoked.");
            ExitCode::SUCCESS
        }
        Err(error) => fail(format!("cluster revoke: {error}")),
    }
}

fn report_cluster_pushes() {
    report_cluster_push_results(remuda::cluster::push_now());
}

fn report_revocation_pushes(revoked_peer: &str) {
    report_cluster_push_results(remuda::cluster::push_now_with_revoked_target(revoked_peer));
}

fn report_cluster_push_results(peers: Vec<remuda::cluster::PeerPushResult>) {
    if peers.is_empty() {
        println!("Registry push: no configured peers.");
        return;
    }
    let needs_retry = peers.iter().any(|peer| !peer.reached);
    for peer in peers {
        if peer.reached {
            println!("Registry push reached peer {}.", peer.peer_fp);
        } else {
            eprintln!(
                "Registry push did not reach peer {}: {}.",
                peer.peer_fp, peer.detail
            );
        }
    }
    if needs_retry {
        // Requeue failed synchronous pushes so anti-entropy can retry sooner.
        remuda::cluster::registry_changed();
    }
}

fn cluster_join(
    shown_fingerprint: &str,
    invitation: &remuda::cluster::membership::invitation::JoinLine,
    bind_addr: Option<std::net::SocketAddr>,
) -> std::io::Result<()> {
    cluster_join_with_private_loader(shown_fingerprint, invitation, bind_addr, || {
        remuda::cluster::identity::load_static_private_key()
    })
}

fn cluster_join_with_private_loader(
    shown_fingerprint: &str,
    invitation: &remuda::cluster::membership::invitation::JoinLine,
    bind_addr: Option<std::net::SocketAddr>,
    load_private: impl FnOnce() -> std::io::Result<zeroize::Zeroizing<Vec<u8>>>,
) -> std::io::Result<()> {
    invitation.verify_pin(shown_fingerprint)?;
    let private = load_private()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_secs() as i64;
    remuda::cluster::membership::join::join(invitation, &private, now, bind_addr)
}

fn revoke_confirmation(yes: bool, stdin_tty: bool, stderr_tty: bool) -> Result<bool, &'static str> {
    if yes {
        Ok(false)
    } else if stdin_tty && stderr_tty {
        Ok(true)
    } else {
        Err("use --yes to confirm non-interactively")
    }
}

fn new_identity_confirmation(
    yes: bool,
    stdin_tty: bool,
    stderr_tty: bool,
) -> Result<bool, &'static str> {
    if yes {
        Ok(false)
    } else if stdin_tty && stderr_tty {
        Ok(true)
    } else {
        Err("use --yes to confirm non-interactively")
    }
}

fn confirm_new_identity() -> std::io::Result<bool> {
    use std::io::{self, Write};
    let mut stderr = io::stderr().lock();
    write!(stderr, "Create a new cluster identity? [y/N] ")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(confirmation_answer_is_yes(&answer))
}

pub fn join_confirmation(stdin_tty: bool, stderr_tty: bool) -> Result<bool, &'static str> {
    if stdin_tty && stderr_tty {
        Ok(true)
    } else {
        Err("fingerprint confirmation requires stdin and stderr terminals")
    }
}

pub fn join_prompt(invitation: &remuda::cluster::membership::invitation::JoinLine) -> String {
    let node = remuda::cluster::membership::addressing::node_label(&invitation.issuer_fingerprint);
    format!(
        "Joining {node} at {}\nFingerprint: {}\nCheck the inviting machine shows this fingerprint (run remuda cluster there). Continue? [y/N]",
        invitation.issuer_addr, invitation.issuer_fingerprint
    )
}

pub fn join_success_message(
    invitation: &remuda::cluster::membership::invitation::JoinLine,
    pinned_fingerprint: &str,
) -> String {
    let node = remuda::cluster::membership::addressing::node_label(&invitation.issuer_fingerprint);
    format!("Joined {node} (fingerprint {pinned_fingerprint}).")
}

fn confirm_join(
    invitation: &remuda::cluster::membership::invitation::JoinLine,
) -> std::io::Result<bool> {
    use std::io::{self, Write};
    let mut stderr = io::stderr().lock();
    write!(stderr, "{} ", join_prompt(invitation))?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(confirmation_answer_is_yes(&answer))
}

fn confirm_revoke(label: &str, fingerprint: &str, prompt: bool) -> std::io::Result<bool> {
    use std::io::{self, Write};
    if !prompt {
        return Ok(true);
    }
    let mut stderr = io::stderr().lock();
    write!(stderr, "Revoke node {label} ({fingerprint})? [y/N] ")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(confirmation_answer_is_yes(&answer))
}

fn confirmation_answer_is_yes(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("y") || answer.trim().eq_ignore_ascii_case("yes")
}

fn write_nodes_table<W: Write>(
    writer: &mut W,
    identity: &remuda::cluster::identity::NodeIdentity,
    registry: &remuda::cluster::membership::registry::Registry,
) -> std::io::Result<()> {
    let aliases = remuda::cluster::configuration::node_aliases()?;
    let table = remuda::cluster::format_nodes_table_with_aliases(identity, registry, &aliases);
    match writer.write_all(table.as_bytes()) {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error),
        Ok(()) => match remuda::cluster::configuration::revoked_notice()? {
            Some(notice) => write_revocation_notice(writer, &notice),
            None => Ok(()),
        },
    }
}

fn write_revocation_notice<W: Write>(
    writer: &mut W,
    notice: &remuda::cluster::configuration::RevokedNotice,
) -> std::io::Result<()> {
    let text = format!(
        "This node was revoked by {} at {}.\nNext: run `remuda cluster init --new-identity`, then ask an admitted machine for a new invite.\n",
        remuda::cluster::membership::addressing::node_label(&notice.by_fp),
        format_revocation_time(&notice.at)
    );
    match writer.write_all(text.as_bytes()) {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
fn format_revocation_time(timestamp: &str) -> String {
    let Ok(seconds) = timestamp.parse::<libc::time_t>() else {
        return "unknown local time".into();
    };
    let format = b"%Y-%m-%d %H:%M %Z\0";
    let mut buffer = [0 as libc::c_char; 64];
    // SAFETY: `local` is a valid zero-initialized C tm output struct,
    // `seconds` points to a valid time_t, and `buffer` and `format` meet the
    // writable-buffer and NUL-terminated-format requirements of these calls.
    let written = unsafe {
        let mut local = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return "unknown local time".into();
        }
        libc::strftime(
            buffer.as_mut_ptr(),
            buffer.len(),
            format.as_ptr().cast(),
            &local,
        )
    };
    if written == 0 {
        return "unknown local time".into();
    }
    let bytes = buffer[..written]
        .iter()
        .map(|byte| *byte as u8)
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(windows)]
fn format_revocation_time(timestamp: &str) -> String {
    // Windows falls back to UTC because native local-time formatting is not
    // available here without adding a dependency.
    format_utc_revocation_time(timestamp)
}

#[cfg(any(windows, test))]
fn format_utc_revocation_time(timestamp: &str) -> String {
    let Ok(seconds) = timestamp.parse::<i64>() else {
        return "unknown UTC time".into();
    };
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        day_seconds / 3_600,
        (day_seconds % 3_600) / 60
    )
}

#[cfg(any(windows, test))]
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month, day)
}

fn cluster_init_message(created: bool) -> &'static str {
    if created {
        "Cluster initialized"
    } else {
        "Already initialized"
    }
}

fn invite_message(
    line: &remuda::cluster::membership::invitation::JoinLine,
) -> std::io::Result<String> {
    let encoded = line.encode()?;
    Ok(format!(
        "Invitation for one machine, valid 10 minutes. Run this on the other machine:\n\n  remuda cluster join '{}' '{}'\n\nFingerprint of this machine: {} (the other machine must show the same one)\n\nNext: after it joins, run `remuda cluster nodes` here to see it.",
        line.issuer_fingerprint,
        encoded,
        line.issuer_fingerprint
    ))
}

fn next_step_init() -> &'static str {
    "Next: run `remuda cluster invite` here, then run its printed `remuda cluster join ...` command on the other node."
}

fn next_step_join() -> &'static str {
    "Next: remuda cluster remote"
}

fn next_step_status(members: usize) -> Option<&'static str> {
    (members == 1).then_some("Next: remuda cluster invite")
}

fn next_step_listen() -> &'static str {
    "Keep this running; open another terminal for invite/join."
}

fn acquire_foreground_listener_host_lock() -> Result<std::fs::File, String> {
    match remuda::cluster::try_acquire_listener_host_lock() {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Err(foreground_listener_host_error().into())
        }
        Err(error) => Err(format!("cluster listener lock: {error}")),
    }
}

fn foreground_listener_host_error() -> &'static str {
    "the cluster listener already runs in the remuda daemon (Next: remuda cluster to see it)"
}

#[cfg(test)]
#[allow(clippy::disallowed_types)]
mod cluster_cli_tests {
    #[cfg(unix)]
    use super::acquire_foreground_listener_host_lock;
    #[cfg(unix)]
    use super::cluster_join_with_private_loader;
    use super::{
        cluster_init_message, cluster_listener_status_lines, cluster_usage,
        confirmation_answer_is_yes, invite_message, is_public_listener_address, join_confirmation,
        join_prompt, join_success_message, new_identity_confirmation, next_step_init,
        next_step_join, next_step_listen, next_step_status, parse_addr_default_port,
        parse_cluster_command, remote_control_status_lines, render_cluster_init_lines,
        render_init_listener_lines, render_invite_listener_refusal, render_join_failure,
        render_join_listener_restore_error, render_join_listener_unexpected_on,
        revoke_confirmation, write_nodes_table, write_revocation_notice, ClusterCommand,
        NEW_IDENTITY_WARNING,
    };
    #[cfg(unix)]
    use super::{
        finish_join_listener_start, finish_join_listener_start_with_reporter,
        render_join_listener_start_error, restore_join_listener, start_join_listener,
        start_join_listener_with_config, wait_for_join, with_prepared_join_identity, ExitCode,
        JoinInterruptHandler, JoinListenerRestoreGuard, JoinListenerStartOutcome, JoinRun,
        JOIN_INTERRUPTED, JOIN_INTERRUPT_SIGNAL,
    };
    #[cfg(unix)]
    use remuda::cluster::listener_config::{ListenerBind, ListenerConfig};
    #[cfg(unix)]
    use remuda::cluster::membership::invitation::JoinLine;
    #[cfg(unix)]
    use std::io::{Read, Write};
    #[cfg(unix)]
    use std::net::TcpListener;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[cfg(unix)]
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::Mutex;
    #[cfg(unix)]
    use std::sync::MutexGuard;
    #[cfg(unix)]
    use std::time::{Duration, Instant};
    #[cfg(unix)]
    use zeroize::Zeroizing;

    #[cfg(unix)]
    static FOREGROUND_LISTENER_LOCK_TEST: Mutex<()> = Mutex::new(());

    #[cfg(unix)]
    static JOIN_SIGNAL_TEST: Mutex<()> = Mutex::new(());

    #[cfg(unix)]
    struct ForegroundListenerLockEnvironment {
        _lock: MutexGuard<'static, ()>,
        root: std::path::PathBuf,
        old_home: Option<std::ffi::OsString>,
        old_state: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl ForegroundListenerLockEnvironment {
        fn new() -> Self {
            let lock = FOREGROUND_LISTENER_LOCK_TEST
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let root = std::env::temp_dir().join(format!(
                "remuda-cli-listener-lock-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            let home = root.join("home");
            let state = root.join("state");
            std::fs::create_dir(&home).unwrap();
            std::fs::create_dir(&state).unwrap();
            let environment = Self {
                _lock: lock,
                root,
                old_home: std::env::var_os("HOME"),
                old_state: std::env::var_os("XDG_STATE_HOME"),
            };
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_STATE_HOME", &state);
            remuda::cluster::init().unwrap();
            environment
        }
    }

    #[cfg(unix)]
    impl Drop for ForegroundListenerLockEnvironment {
        fn drop(&mut self) {
            match self.old_home.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match self.old_state.take() {
                Some(value) => std::env::set_var("XDG_STATE_HOME", value),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn invalid_reason(args: &[&str]) -> (String, String) {
        match parse_cluster_command(args) {
            ClusterCommand::Invalid { verb, reason } => (verb, reason),
            command => panic!("expected an invalid command, got {command:?}"),
        }
    }

    #[test]
    fn cluster_status_and_init_are_recognized() {
        assert_eq!(parse_cluster_command(&[]), ClusterCommand::Status);
        assert_eq!(
            parse_cluster_command(&["init"]),
            ClusterCommand::Init { no_listen: false }
        );
        assert_eq!(
            parse_cluster_command(&["init", "--no-listen"]),
            ClusterCommand::Init { no_listen: true }
        );
        assert_eq!(invalid_reason(&["join"]).0, "join");
        assert_eq!(
            parse_cluster_command(&["invite", "--bind", "192.0.2.4:9443"]),
            ClusterCommand::Invite {
                client: false,
                owner: false,
                standby: None,
                terminal: false,
                documents: false,
                bind_addr: Some("192.0.2.4:9443".parse().unwrap()),
                advertised_addr: None,
            }
        );
    }

    #[test]
    fn cluster_invite_advertised_address_is_recognized() {
        assert_eq!(
            parse_cluster_command(&["invite", "--addr=203.0.113.9:9443"]),
            ClusterCommand::Invite {
                client: false,
                owner: false,
                standby: None,
                terminal: false,
                documents: false,
                bind_addr: None,
                advertised_addr: Some("203.0.113.9:9443".parse().unwrap()),
            }
        );
        assert_eq!(
            parse_cluster_command(&[
                "invite",
                "--bind",
                "192.0.2.4:7441",
                "--addr",
                "203.0.113.9:9443"
            ]),
            ClusterCommand::Invite {
                client: false,
                owner: false,
                standby: None,
                terminal: false,
                documents: false,
                bind_addr: Some("192.0.2.4:7441".parse().unwrap()),
                advertised_addr: Some("203.0.113.9:9443".parse().unwrap()),
            }
        );
    }

    #[test]
    fn init_and_invite_listener_rendering_is_actionable_without_join_tokens() {
        use remuda_core::protocol::ListenerStatus;

        let listening = render_cluster_init_lines(
            true,
            None,
            "node-a",
            "fingerprint-a",
            &ListenerStatus::On {
                addr: "192.168.0.4:7441".parse().unwrap(),
                auto: true,
                advertise_addr: Some("192.168.0.4:7441".parse().unwrap()),
                listen_addrs: vec!["192.168.0.4:7441".parse().unwrap()],
            },
        );
        assert!(listening.iter().any(|line| {
            line == "Listening for cluster nodes on 192.168.0.4:7441 (reachable from your LAN)"
        }));
        assert!(listening.iter().any(|line| {
            line == "Peers can reach the port, but an unadmitted peer cannot join without a valid invitation; admitted nodes authenticate with their registered key."
        }));
        assert!(listening.iter().any(|line| {
            line.contains("remuda cluster init --no-listen")
                && line.contains("remuda cluster listen --off")
                && line.contains("remuda cluster listen --bind IP[:PORT]")
        }));
        assert!(listening.iter().any(|line| line.starts_with("Next:")));

        let failed = render_init_listener_lines(&ListenerStatus::Failed("address busy".into()));
        assert!(failed
            .iter()
            .any(|line| line == "Listener failed: address busy"));
        assert!(failed
            .iter()
            .any(|line| line == "Next: remuda cluster listen"));

        let refusal =
            render_invite_listener_refusal(&ListenerStatus::Failed("address busy".into()));
        assert!(refusal.contains("address busy"));
        assert!(refusal.contains("remuda cluster listen"));
        assert!(!refusal.contains("remuda-join-v1"));
    }

    #[test]
    fn cluster_init_warns_when_missing_cluster_directory_had_prior_identity() {
        use remuda_core::protocol::ListenerStatus;

        let previous_fingerprint = "SHA256:previous";
        let new_fingerprint = "SHA256:new";
        assert_ne!(previous_fingerprint, new_fingerprint);
        let first_init = render_cluster_init_lines(
            true,
            None,
            "node-before",
            previous_fingerprint,
            &ListenerStatus::Off,
        );
        assert_eq!(first_init[0], "Cluster initialized");

        let reinitialized = render_cluster_init_lines(
            true,
            Some(previous_fingerprint),
            "node-after",
            new_fingerprint,
            &ListenerStatus::Off,
        );
        assert_eq!(
            reinitialized[0],
            format!("The previous cluster directory was missing. A NEW identity was created; the old fingerprint was {previous_fingerprint}. Its peers were not restored and must admit the new fingerprint.")
        );
        assert!(reinitialized.iter().any(|line| {
            line == "Next: ask an admitted machine for a new invite, then run `remuda cluster join` with it."
        }));
        assert!(reinitialized
            .iter()
            .any(|line| line == &format!("Fingerprint: {new_fingerprint}")));
    }

    #[test]
    fn no_lan_listener_refusals_suggest_an_explicit_bind() {
        use remuda_core::protocol::ListenerStatus;

        let reason = "no private LAN address found. Next: remuda cluster listen --bind IP";
        let failed = ListenerStatus::Failed(reason.into());
        for message in [
            render_init_listener_lines(&failed).join("\n"),
            render_invite_listener_refusal(&failed),
            super::render_join_listener_refusal(&failed),
        ] {
            assert!(
                message.ends_with("Next: remuda cluster listen --bind IP"),
                "missing explicit bind recovery in: {message}"
            );
        }
    }

    #[test]
    fn join_rollback_rendering_reports_uncertain_listener_state() {
        let restore_failed =
            render_join_listener_restore_error(&std::io::Error::other("disk is full"));
        assert!(
            restore_failed.contains("could not restore the saved listener config: disk is full")
        );
        assert!(restore_failed.contains("remuda cluster listen --off"));

        assert_eq!(
            render_join_failure("join failed".into(), Some("rollback failed")),
            "join failed\nrollback failed"
        );
    }

    #[test]
    fn join_restore_warns_if_an_off_snapshot_is_still_on() {
        let warning = render_join_listener_unexpected_on("127.0.0.1:7441".parse().unwrap());
        assert!(warning.contains("listener remains on at 127.0.0.1:7441"));
        assert!(warning.contains("Next: run `remuda cluster listen --off`"));
    }

    #[cfg(unix)]
    #[test]
    fn join_respects_persisted_no_listen_config() {
        let environment = ForegroundListenerLockEnvironment::new();
        let ClusterCommand::Init { no_listen } = parse_cluster_command(&["init", "--no-listen"])
        else {
            panic!("expected init --no-listen");
        };
        let off = super::cluster_init_listener_config(None, !no_listen);
        remuda::cluster::listener_config::write(&off).unwrap();
        let daemon_path = environment.root.join("missing-daemon.sock");
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, Some(off.clone()));

        let outcome = start_join_listener(&daemon_path, &mut restore_guard, Some(&off), None);

        assert!(matches!(
            outcome,
            JoinListenerStartOutcome::Started(Ok(remuda_core::protocol::ListenerStatus::Off))
        ));
        assert_eq!(remuda::cluster::listener_config::read().unwrap(), Some(off));
        assert!(!daemon_path.exists(), "join unexpectedly started a daemon");
    }

    #[cfg(unix)]
    #[test]
    fn join_honors_no_listen_written_after_snapshot() {
        let _environment = ForegroundListenerLockEnvironment::new();
        let snapshot = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Auto,
            allow_public: false,
        };
        let disabled = ListenerConfig {
            enabled: false,
            ..snapshot.clone()
        };
        remuda::cluster::listener_config::write(&snapshot).unwrap();
        let daemon_path = _environment.root.join("missing-daemon.sock");
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, Some(snapshot.clone()));

        // A completed `cluster listen --off` after join's initial snapshot.
        remuda::cluster::listener_config::write(&disabled).unwrap();
        let outcome = start_join_listener(&daemon_path, &mut restore_guard, Some(&snapshot), None);

        assert!(matches!(
            outcome,
            JoinListenerStartOutcome::Started(Ok(remuda_core::protocol::ListenerStatus::Off))
        ));
        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            Some(disabled.clone())
        );

        // Rollback after the interleaving must retain the newer disabled setting.
        restore_join_listener(&mut restore_guard);
        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            Some(ListenerConfig {
                enabled: false,
                bind: ListenerBind::Auto,
                allow_public: false,
            })
        );

        remuda::cluster::listener_config::remove().unwrap();
        let empty_snapshot = None;
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, empty_snapshot);
        remuda::cluster::listener_config::write(&disabled).unwrap();
        let outcome = start_join_listener(&daemon_path, &mut restore_guard, None, None);
        assert!(matches!(
            outcome,
            JoinListenerStartOutcome::Started(Ok(remuda_core::protocol::ListenerStatus::Off))
        ));
        restore_join_listener(&mut restore_guard);
        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            Some(disabled)
        );
    }

    #[cfg(unix)]
    #[test]
    fn join_without_saved_no_listen_still_enables_listener() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let environment = ForegroundListenerLockEnvironment::new();
        let daemon_path = environment.root.join("missing-daemon.sock");
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, None);

        let outcome = start_join_listener(&daemon_path, &mut restore_guard, None, None);

        assert!(matches!(outcome, JoinListenerStartOutcome::Started(Err(_))));
        assert!(remuda::cluster::listener_config::read()
            .unwrap()
            .is_some_and(|config| config.enabled));
        assert!(!daemon_path.exists(), "test unexpectedly started a daemon");
    }

    #[cfg(unix)]
    #[test]
    fn join_listener_drop_guard_restores_during_unwind() {
        let environment = ForegroundListenerLockEnvironment::new();
        let join_config = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Auto,
            allow_public: false,
        };
        remuda::cluster::listener_config::write(&join_config).unwrap();
        let daemon_path = environment.root.join("missing-daemon.sock");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut guard = JoinListenerRestoreGuard::new(&daemon_path, None);
            guard.set_expected(Some(join_config));
            panic!("simulate join panic");
        }));
        assert!(result.is_err());
        assert_eq!(remuda::cluster::listener_config::read().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn join_listener_write_failure_does_not_report_a_concurrent_change() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }
        let _reset = ResetInterruptState;
        JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
        JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);

        let _environment = ForegroundListenerLockEnvironment::new();
        let cluster_dir = _environment.root.join("state/remuda/cluster");
        let snapshot = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Explicit("127.0.0.1:7441".parse().unwrap()),
            allow_public: false,
        };
        let join_config = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Explicit("127.0.0.2:7441".parse().unwrap()),
            allow_public: false,
        };
        remuda::cluster::listener_config::write(&snapshot).unwrap();
        let daemon_path = std::path::Path::new("missing.sock");
        let mut restore_guard = JoinListenerRestoreGuard::new(daemon_path, Some(snapshot.clone()));

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cluster_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let start = start_join_listener_with_config(daemon_path, &mut restore_guard, join_config);
        std::fs::set_permissions(&cluster_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(matches!(start, JoinListenerStartOutcome::Started(Err(_))));
        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            Some(snapshot.clone())
        );
        let rollback_message = restore_join_listener(&mut restore_guard).unwrap_or_default();
        assert!(!rollback_message.contains("listener config changed during join"));
        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            Some(snapshot)
        );
    }

    #[cfg(unix)]
    #[test]
    fn join_listener_missing_identity_names_path_and_recommends_init() {
        let _environment = ForegroundListenerLockEnvironment::new();
        let cluster_dir = _environment.root.join("state/remuda/cluster");
        std::fs::remove_file(cluster_dir.join("identity.key")).unwrap();
        let daemon_path = std::path::Path::new("missing.sock");
        let mut restore_guard = JoinListenerRestoreGuard::new(daemon_path, None);
        let config = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Explicit("127.0.0.1:7441".parse().unwrap()),
            allow_public: false,
        };

        let start = start_join_listener_with_config(daemon_path, &mut restore_guard, config);
        let JoinListenerStartOutcome::Started(Err(error)) = start else {
            panic!("missing identity should prevent listener start");
        };

        let rendered = render_join_listener_start_error(&error);
        assert!(rendered.contains("identity.key"), "{rendered}");
        assert!(rendered.contains("Next: remuda cluster init"), "{rendered}");
        assert_eq!(remuda::cluster::listener_config::read().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn join_creates_identity_before_starting_listener_or_network_work() {
        let _environment = ForegroundListenerLockEnvironment::new();
        let key_path = _environment.root.join("state/remuda/cluster/identity.key");
        std::fs::remove_file(&key_path).unwrap();
        std::fs::remove_file(
            _environment
                .root
                .join("state/remuda/cluster/authorized_nodes.json"),
        )
        .unwrap();
        let mut started = false;

        with_prepared_join_identity(|| {
            assert!(
                key_path.is_file(),
                "listener/network work began before identity"
            );
            started = true;
        })
        .unwrap();

        assert!(started);
    }

    #[cfg(unix)]
    #[test]
    fn join_signal_during_listener_start_restores_listener_config() {
        use remuda_core::protocol::ListenerStatus;

        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }

        let _reset = ResetInterruptState;
        let _default = DefaultSignals::set(&[libc::SIGTERM]);
        let _environment = ForegroundListenerLockEnvironment::new();
        let join_config = ListenerConfig {
            enabled: true,
            bind: ListenerBind::Explicit("127.0.0.1:7441".parse().unwrap()),
            allow_public: false,
        };
        let daemon_path =
            std::env::temp_dir().join(format!("remuda-s3-missing-{}.sock", std::process::id()));
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, None);
        restore_guard.set_expected(Some(join_config.clone()));
        let _handler = JoinInterruptHandler::install().unwrap();

        let outcome = finish_join_listener_start(&mut restore_guard, |_| {
            remuda::cluster::listener_config::write(&join_config).unwrap();
            assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
            Ok(ListenerStatus::On {
                addr: "127.0.0.1:7441".parse().unwrap(),
                auto: false,
                advertise_addr: Some("127.0.0.1:7441".parse().unwrap()),
                listen_addrs: vec!["127.0.0.1:7441".parse().unwrap()],
            })
        });

        assert_eq!(
            remuda::cluster::listener_config::read().unwrap(),
            None,
            "listener config was not restored after cancellation during start"
        );
        assert!(matches!(
            outcome,
            JoinListenerStartOutcome::Cancelled(code) if code == ExitCode::from(143)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn join_signal_during_listener_start_reports_start_error_before_cancellation() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }

        let _reset = ResetInterruptState;
        let _environment = ForegroundListenerLockEnvironment::new();
        let daemon_path =
            std::env::temp_dir().join(format!("remuda-s3-missing-{}.sock", std::process::id()));
        let mut restore_guard = JoinListenerRestoreGuard::new(&daemon_path, None);
        JOIN_INTERRUPT_SIGNAL.store(libc::SIGINT, Ordering::Relaxed);
        JOIN_INTERRUPTED.store(true, Ordering::Release);

        let mut reported = Vec::new();
        let outcome = finish_join_listener_start_with_reporter(
            &mut restore_guard,
            |_| Err(std::io::Error::other("address already in use")),
            |message| reported.push(message.to_owned()),
        );

        assert!(matches!(
            outcome,
            JoinListenerStartOutcome::Cancelled(code) if code == ExitCode::from(130)
        ));
        assert!(reported.len() >= 2);
        assert!(reported[0].starts_with("\x1b[31m"));
        assert!(reported[0].contains("could not start the listener: address already in use"));
        let rendered = reported[0]
            .strip_prefix("\x1b[31m")
            .unwrap()
            .strip_suffix("\x1b[0m")
            .unwrap();
        let mut lines = rendered.lines();
        assert!(lines.next().unwrap().contains("address already in use"));
        assert_eq!(lines.next(), Some("Next: remuda cluster listen"));
        assert_eq!(lines.next(), None);
        assert!(reported[1].starts_with("Join cancelled."));
    }

    #[cfg(unix)]
    #[test]
    fn join_wait_observes_cancellation_flag() {
        use std::sync::atomic::AtomicBool;

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_signal = Arc::clone(&cancelled);
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            cancel_signal.store(true, std::sync::atomic::Ordering::Release);
        });
        let join_result = wait_for_join(cancelled.as_ref(), || {
            std::thread::sleep(Duration::from_millis(60));
            Ok(())
        });
        sender.join().unwrap();
        assert!(matches!(join_result, JoinRun::Cancelled));
    }

    #[cfg(unix)]
    #[test]
    fn join_sigint_handler_sets_the_cancellation_flag() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }
        let _reset = ResetInterruptState;
        let _default = DefaultSignals::set(&[libc::SIGINT]);
        let _handler = JoinInterruptHandler::install().unwrap();
        assert!(!JOIN_INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        assert!(JOIN_INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(JOIN_INTERRUPT_SIGNAL.load(Ordering::Relaxed), libc::SIGINT);
    }

    #[cfg(unix)]
    #[test]
    fn join_interrupt_handler_preserves_ignored_sighup() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct RestoreSignal(libc::c_int, libc::sighandler_t);
        impl Drop for RestoreSignal {
            fn drop(&mut self) {
                unsafe {
                    libc::signal(self.0, self.1);
                }
            }
        }

        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }
        let _reset = ResetInterruptState;

        let prior = unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        assert_ne!(prior, libc::SIG_ERR, "set SIGHUP to ignored");
        let _restore = RestoreSignal(libc::SIGHUP, prior);
        JOIN_INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        let _handler = JoinInterruptHandler::install().unwrap();

        assert_eq!(current_signal_handler(libc::SIGHUP), libc::SIG_IGN);
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        assert!(!JOIN_INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[cfg(unix)]
    #[test]
    fn join_interrupt_handler_tracks_signals_and_restores_prior_dispositions() {
        let _serial = JOIN_SIGNAL_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetInterruptState;
        impl Drop for ResetInterruptState {
            fn drop(&mut self) {
                JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
                JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
            }
        }
        let _reset = ResetInterruptState;
        let _default = DefaultSignals::set(&[libc::SIGINT, libc::SIGTERM, libc::SIGHUP]);
        let signals = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
        let before: Vec<_> = signals
            .iter()
            .map(|signal| current_signal_handler(*signal))
            .collect();
        let handler = JoinInterruptHandler::install().unwrap();
        JOIN_INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
        JOIN_INTERRUPTED.store(false, Ordering::Relaxed);
        for signal in signals {
            assert_eq!(unsafe { libc::raise(signal) }, 0);
            assert!(JOIN_INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed));
            assert_eq!(JOIN_INTERRUPT_SIGNAL.load(Ordering::Relaxed), libc::SIGINT);
        }
        drop(handler);
        for (signal, expected) in signals.into_iter().zip(before) {
            assert_eq!(current_signal_handler(signal), expected);
        }
    }

    /// A background test run (`cargo test &`) inherits SIGINT ignored, and
    /// `install` keeps ignored signals; tests that raise one restore the default.
    #[cfg(unix)]
    struct DefaultSignals(Vec<(libc::c_int, libc::sighandler_t)>);

    #[cfg(unix)]
    impl DefaultSignals {
        fn set(signals: &[libc::c_int]) -> Self {
            let mut ignored = Vec::new();
            for &signal in signals {
                if current_signal_handler(signal) == libc::SIG_IGN {
                    // SAFETY: SIG_DFL is a valid disposition; Drop restores SIG_IGN.
                    unsafe { libc::signal(signal, libc::SIG_DFL) };
                    ignored.push((signal, libc::SIG_IGN));
                }
            }
            Self(ignored)
        }
    }

    #[cfg(unix)]
    impl Drop for DefaultSignals {
        fn drop(&mut self) {
            for &(signal, previous) in &self.0 {
                // SAFETY: restore the inherited disposition recorded by `set`.
                unsafe { libc::signal(signal, previous) };
            }
        }
    }

    #[cfg(unix)]
    fn current_signal_handler(signal: libc::c_int) -> libc::sighandler_t {
        let mut action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: a null action queries the current disposition into valid output storage.
        let status = unsafe { libc::sigaction(signal, std::ptr::null(), action.as_mut_ptr()) };
        assert_eq!(status, 0, "query signal disposition");
        // SAFETY: sigaction initialized the output when it returned success.
        unsafe { action.assume_init().sa_sigaction }
    }

    #[test]
    fn new_identity_init_is_recognized_with_optional_yes() {
        assert_eq!(
            parse_cluster_command(&["init", "--new-identity"]),
            ClusterCommand::InitNewIdentity { yes: false }
        );
        assert_eq!(
            parse_cluster_command(&["init", "--new-identity", "--yes"]),
            ClusterCommand::InitNewIdentity { yes: true }
        );
    }

    #[test]
    fn new_identity_init_requires_yes_when_non_tty() {
        assert_eq!(
            new_identity_confirmation(false, false, false),
            Err("use --yes to confirm non-interactively")
        );
        assert_eq!(new_identity_confirmation(true, false, false), Ok(false));
        assert_eq!(new_identity_confirmation(false, true, true), Ok(true));
        assert_eq!(
            NEW_IDENTITY_WARNING,
            "This creates a new identity; this machine leaves its current cluster and needs a new invite."
        );
    }

    #[test]
    fn cluster_listen_flags_requiring_an_address_are_actionable() {
        assert_eq!(
            invalid_reason(&["listen", "--allow-public"]),
            (
                "listen".into(),
                "--allow-public and --foreground require --bind ADDR".into()
            )
        );
    }

    #[test]
    fn cluster_listen_without_bind_uses_auto_address() {
        assert!(matches!(
            parse_cluster_command(&["listen"]),
            ClusterCommand::Listen {
                bind_addr: None,
                allow_public: false,
                foreground: false,
            }
        ));
    }

    #[test]
    fn cluster_listen_address_without_port_uses_default() {
        assert_eq!(
            parse_cluster_command(&["listen", "--bind", "192.168.100.0"]),
            ClusterCommand::Listen {
                bind_addr: Some("192.168.100.0:7441".parse().unwrap()),
                allow_public: false,
                foreground: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&["listen", "--bind", "2001:db8::1"]),
            ClusterCommand::Listen {
                bind_addr: Some("[2001:db8::1]:7441".parse().unwrap()),
                allow_public: false,
                foreground: false,
            }
        );
    }

    #[test]
    fn cluster_cli_default_port_matches_advertise_address() {
        let address = parse_addr_default_port("192.168.1.20").unwrap();
        assert_eq!(
            address.port(),
            remuda::cluster::transport::advertise_addr::CLUSTER_DEFAULT_PORT
        );
    }

    #[cfg(unix)]
    #[test]
    fn foreground_listener_conflict_has_an_actionable_next_step() {
        let _environment = ForegroundListenerLockEnvironment::new();
        let _daemon_host_lock = remuda::cluster::try_acquire_listener_host_lock().unwrap();
        assert_eq!(
            acquire_foreground_listener_host_lock().unwrap_err(),
            "the cluster listener already runs in the remuda daemon (Next: remuda cluster to see it)"
        );
    }

    #[test]
    fn cluster_invite_address_without_port_uses_default() {
        assert_eq!(
            parse_cluster_command(&["invite", "--bind", "192.0.2.4"]),
            ClusterCommand::Invite {
                client: false,
                owner: false,
                standby: None,
                terminal: false,
                documents: false,
                bind_addr: Some("192.0.2.4:7441".parse().unwrap()),
                advertised_addr: None,
            }
        );
    }

    #[test]
    fn cluster_join_address_without_port_uses_default() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let line = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: fingerprint.clone(),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        }
        .encode()
        .unwrap();
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line, "--bind", "192.0.2.8"]),
            ClusterCommand::Join {
                bind_addr: Some(address),
                ..
            } if address == "192.0.2.8:7441".parse().unwrap()
        ));
    }

    #[test]
    fn cluster_call_address_without_port_uses_default() {
        assert!(matches!(
            parse_cluster_command(&["call", "node-abc", "list", "--addr", "192.0.2.4"]),
            ClusterCommand::Call { address, .. }
                if address == Some("192.0.2.4:7441".parse().unwrap())
        ));
    }

    #[test]
    fn cluster_unquoted_join_line_has_quote_hint() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let bearer = "BEARER_TOKEN_MUST_NOT_APPEAR_71d9";
        let actual = invalid_reason(&[
            "join",
            &fingerprint,
            "remuda-join-v1",
            "192.0.2.4:9443",
            "SHA256:other",
            bearer,
            "proof",
        ]);
        assert_eq!(
            actual,
            (
                "join".into(),
                "quote the whole join line (it contains spaces); FINGERPRINT is optional on a terminal: remuda cluster join [FINGERPRINT] 'remuda-join-v1 …'".into()
            )
        );
        assert!(!actual.1.contains(bearer), "{actual:?}");
        assert!(
            !actual.1.contains("remuda-join-v1 192.0.2.4:9443"),
            "{actual:?}"
        );
    }

    #[test]
    fn cluster_join_without_fingerprint_gets_fingerprint_and_quote_hint() {
        let bearer = "BEARER_TOKEN_MUST_NOT_APPEAR_71d9";
        let actual = invalid_reason(&[
            "join",
            "remuda-join-v1",
            "192.0.2.4:9443",
            "SHA256:other",
            bearer,
            "proof",
        ]);
        assert_eq!(
            actual,
            (
                "join".into(),
                "quote the whole join line (it contains spaces); FINGERPRINT is optional on a terminal: remuda cluster join [FINGERPRINT] 'remuda-join-v1 …'".into()
            )
        );
        assert!(!actual.1.contains(bearer), "{actual:?}");
        assert!(
            !actual.1.contains("remuda-join-v1 192.0.2.4:9443"),
            "{actual:?}"
        );
    }

    #[test]
    fn cluster_help_and_unknown_verbs_are_distinguished() {
        for args in [&["help"][..], &["-h"][..], &["--help"][..]] {
            assert_eq!(parse_cluster_command(args), ClusterCommand::Help(None));
        }
        assert_eq!(
            parse_cluster_command(&["listen", "--help"]),
            ClusterCommand::Help(Some("listen".into()))
        );
        assert_eq!(
            parse_cluster_command(&["help", "--help"]),
            ClusterCommand::Help(None)
        );
        assert_eq!(
            parse_cluster_command(&["node"]),
            ClusterCommand::UnknownVerb("node".into())
        );
    }

    #[test]
    fn cluster_help_verb_shows_that_verbs_usage() {
        for verb in [
            "init", "invite", "join", "nodes", "alias", "control", "revoke", "remote", "listen",
            "call",
        ] {
            assert_eq!(
                parse_cluster_command(&["help", verb]),
                ClusterCommand::Help(Some(verb.into())),
                "cluster help {verb}"
            );
        }
        assert_eq!(
            parse_cluster_command(&["help", "wat"]),
            ClusterCommand::UnknownVerb("wat".into())
        );
    }

    #[test]
    fn cluster_help_about_help_shows_cluster_usage() {
        for topic in ["help", "-h", "--help"] {
            assert_eq!(
                parse_cluster_command(&["help", topic]),
                ClusterCommand::Help(None),
                "cluster help {topic}"
            );
        }
    }

    #[test]
    fn listen_off_is_a_cluster_command() {
        assert_eq!(
            parse_cluster_command(&["listen", "--off"]),
            ClusterCommand::ListenOff
        );
    }

    #[test]
    fn publish_mcp_uses_the_configured_manifest_and_supports_a_check() {
        assert_eq!(
            parse_cluster_command(&["publish", "mcp", "--config", "workspace.json", "--check"]),
            ClusterCommand::PublishMcp(super::cluster_publish::Options {
                config: Some("workspace.json".into()),
                adapter: None,
                check: true,
                allow_published_tools: false,
                deny_tools: None,
            })
        );
        assert!(matches!(
            parse_cluster_command(&["publish", "unknown"]),
            ClusterCommand::Invalid { .. }
        ));
        let usage = cluster_usage("publish");
        assert!(usage.contains("remuda cluster publish mcp"));
        assert!(usage.contains("--adapter FILE"));
    }

    #[test]
    fn cluster_usage_has_one_verb_per_line_and_examples() {
        let listen = cluster_usage("listen");
        assert!(listen.contains("Usage: remuda cluster listen"), "{listen}");
        assert!(listen.contains("--bind IP[:PORT]"), "{listen}");
        assert!(listen.contains("--off"), "{listen}");
        assert!(listen.contains("defaults to 7441"), "{listen}");
        assert!(
            listen.contains("Example: remuda cluster listen --bind 127.0.0.1"),
            "{listen}"
        );
        for verb in ["invite", "join", "call"] {
            let usage = cluster_usage(verb);
            assert!(usage.contains("IP[:PORT]"), "{verb}: {usage}");
            assert!(usage.contains("defaults to 7441"), "{verb}: {usage}");
        }
        assert!(cluster_usage("call").contains("[--addr IP[:PORT]]"));
        assert!(cluster_usage("call").contains("Example: remuda cluster call node-abcd1234 list"));
        let join = cluster_usage("join");
        assert!(
            join.contains(
                "Usage: remuda cluster join [FINGERPRINT] 'JOIN_LINE' [--bind IP[:PORT]]"
            ),
            "{join}"
        );
        assert!(
            join.contains("Example: remuda cluster join 'remuda-join-v1 …'"),
            "{join}"
        );
        let usage = cluster_usage("");
        for verb in [
            "init", "invite", "join", "nodes", "revoke", "control", "remote", "listen", "call",
        ] {
            assert!(
                usage.contains(&format!("  {verb}")),
                "missing {verb}: {usage}"
            );
        }
    }

    #[test]
    fn parse_addr_default_port_adds_7441_to_bare_ipv4_and_ipv6() {
        assert_eq!(
            parse_addr_default_port("192.0.2.4").unwrap(),
            "192.0.2.4:7441".parse().unwrap()
        );
        assert_eq!(
            parse_addr_default_port("2001:db8::4").unwrap(),
            "[2001:db8::4]:7441".parse().unwrap()
        );
        assert_eq!(
            parse_addr_default_port("[fd00::1]").unwrap(),
            "[fd00::1]:7441".parse().unwrap()
        );
    }

    #[test]
    fn parse_addr_default_port_preserves_explicit_ports() {
        assert_eq!(
            parse_addr_default_port("192.0.2.4:9443").unwrap(),
            "192.0.2.4:9443".parse().unwrap()
        );
        assert_eq!(
            parse_addr_default_port("[2001:db8::4]:9443").unwrap(),
            "[2001:db8::4]:9443".parse().unwrap()
        );
    }

    #[test]
    fn cluster_address_options_accept_equals_form() {
        assert_eq!(
            parse_cluster_command(&["invite", "--bind=192.0.2.4:9443"]),
            ClusterCommand::Invite {
                client: false,
                owner: false,
                standby: None,
                terminal: false,
                documents: false,
                bind_addr: Some("192.0.2.4:9443".parse().unwrap()),
                advertised_addr: None,
            }
        );
        assert_eq!(
            parse_cluster_command(&["listen", "--bind=192.0.2.4:9443"]),
            ClusterCommand::Listen {
                bind_addr: Some("192.0.2.4:9443".parse().unwrap()),
                allow_public: false,
                foreground: false,
            }
        );
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let line = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: fingerprint.clone(),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        }
        .encode()
        .unwrap();
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line, "--bind=192.0.2.8:9443"]),
            ClusterCommand::Join {
                fingerprint: Some(_),
                bind_addr: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn cluster_join_accepts_optional_client_endpoint() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: fingerprint.clone(),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let line = invitation.encode().unwrap();
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line]),
            ClusterCommand::Join {
                fingerprint: Some(_),
                bind_addr: None,
                ..
            }
        ));
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line, "--bind", "192.0.2.8:9443"]),
            ClusterCommand::Join {
                fingerprint: Some(_),
                bind_addr: Some(_),
                ..
            }
        ));
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line, "--bind", "127.0.0.1:0"]),
            ClusterCommand::Join {
                fingerprint: Some(_),
                bind_addr: Some(address),
                ..
            } if address == "127.0.0.1:0".parse().unwrap()
        ));
        assert!(matches!(
            parse_cluster_command(&["join", &fingerprint, &line, "--bind", "0.0.0.0:9443"]),
            ClusterCommand::Invalid { .. }
        ));
    }

    #[test]
    fn cluster_join_accepts_line_without_fingerprint() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: fingerprint.clone(),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let line = invitation.encode().unwrap();
        assert!(matches!(
            parse_cluster_command(&["join", &line]),
            ClusterCommand::Join {
                fingerprint: None,
                bind_addr: None,
                ..
            }
        ));
    }

    #[test]
    fn invite_message_prints_a_shell_parseable_join_command_and_next_step() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: fingerprint.clone(),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let output = invite_message(&invitation).unwrap();
        let command = output
            .lines()
            .find(|line| line.starts_with("  remuda cluster join "))
            .unwrap()
            .trim();
        let encoded = invitation.encode().unwrap();
        assert!(!fingerprint.contains('\''));
        assert!(!encoded.contains('\''));
        assert_eq!(
            output,
            format!(
                "Invitation for one machine, valid 10 minutes. Run this on the other machine:\n\n  remuda cluster join '{fingerprint}' '{encoded}'\n\nFingerprint of this machine: {fingerprint} (the other machine must show the same one)\n\nNext: after it joins, run `remuda cluster nodes` here to see it."
            )
        );
        let args = shell_split_single_quotes(command);
        assert_eq!(&args[..2], &["remuda", "cluster"]);
        assert_eq!(
            parse_cluster_command(&args[2..].iter().map(String::as_str).collect::<Vec<_>>(),),
            ClusterCommand::Join {
                fingerprint: Some(fingerprint),
                invitation,
                bind_addr: None,
            }
        );
    }

    #[test]
    fn join_prompt_shows_fingerprint_and_address_without_token() {
        let key = [7; 32];
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: remuda::cluster::identity::encoding::fingerprint(&key),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let prompt = join_prompt(&invitation);
        let node =
            remuda::cluster::membership::addressing::node_label(&invitation.issuer_fingerprint);
        assert!(prompt.contains(&format!("Joining {node} at 192.0.2.4:9443")));
        assert!(prompt.contains(&invitation.issuer_fingerprint));
        assert!(prompt.contains(
            "Check the inviting machine shows this fingerprint (run remuda cluster there). Continue? [y/N]"
        ));
        assert!(!prompt.contains(invitation.token.as_str()));
    }

    #[test]
    fn join_success_message_identifies_the_pinned_issuer_without_the_token() {
        let key = [7; 32];
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.4:9443".parse().unwrap(),
            issuer_fingerprint: remuda::cluster::identity::encoding::fingerprint(&key),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let node =
            remuda::cluster::membership::addressing::node_label(&invitation.issuer_fingerprint);
        let message = join_success_message(&invitation, &invitation.issuer_fingerprint);
        assert_eq!(
            message,
            format!(
                "Joined {node} (fingerprint {}).",
                invitation.issuer_fingerprint
            )
        );
        assert!(!message.contains(invitation.token.as_str()));
    }

    #[test]
    fn join_confirmation_requires_both_ttys_and_only_yes_proceeds() {
        assert!(join_confirmation(false, false).is_err());
        assert!(join_confirmation(false, true).is_err());
        assert!(join_confirmation(true, false).is_err());
        assert_eq!(join_confirmation(true, true), Ok(true));
        assert!(confirmation_answer_is_yes("y\n"));
        assert!(confirmation_answer_is_yes("yes\n"));
        assert!(!confirmation_answer_is_yes("n\n"));
        assert!(!confirmation_answer_is_yes(""));
    }

    #[test]
    fn next_steps_cover_init_join_and_single_member_status() {
        assert_eq!(
            next_step_init(),
            "Next: run `remuda cluster invite` here, then run its printed `remuda cluster join ...` command on the other node."
        );
        assert_eq!(next_step_join(), "Next: remuda cluster remote");
        assert_eq!(
            next_step_listen(),
            "Keep this running; open another terminal for invite/join."
        );
        assert_eq!(next_step_status(1), Some("Next: remuda cluster invite"));
        assert_eq!(next_step_status(2), None);
    }

    #[test]
    fn utc_revocation_formatter_handles_fixed_epochs() {
        assert_eq!(
            super::format_utc_revocation_time("0"),
            "1970-01-01 00:00 UTC"
        );
        assert_eq!(
            super::format_utc_revocation_time("1790743860"),
            "2026-09-30 04:51 UTC"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_revocation_time_has_local_date_time_and_zone_shape() {
        let actual = super::format_revocation_time("1790743860");
        let mut fields = actual.split(' ');
        let date = fields.next().unwrap_or_default().as_bytes();
        let time = fields.next().unwrap_or_default().as_bytes();
        let zone = fields.next().unwrap_or_default();

        assert_eq!(date.len(), 10, "{actual}");
        assert!(date[..4].iter().all(u8::is_ascii_digit), "{actual}");
        assert_eq!(date[4], b'-', "{actual}");
        assert!(date[5..7].iter().all(u8::is_ascii_digit), "{actual}");
        assert_eq!(date[7], b'-', "{actual}");
        assert!(date[8..10].iter().all(u8::is_ascii_digit), "{actual}");
        assert_eq!(time.len(), 5, "{actual}");
        assert!(time[..2].iter().all(u8::is_ascii_digit), "{actual}");
        assert_eq!(time[2], b':', "{actual}");
        assert!(time[3..5].iter().all(u8::is_ascii_digit), "{actual}");
        assert!(!zone.is_empty(), "{actual}");
        assert!(fields.next().is_none(), "expected one zone token: {actual}");
    }

    #[test]
    fn revoked_notice_keeps_local_time_and_recovery_next_step() {
        let notice = remuda::cluster::configuration::RevokedNotice {
            by_fp: "SHA256:issuer".into(),
            at: "1790743860".into(),
        };
        let mut output = Vec::new();
        write_revocation_notice(&mut output, &notice).unwrap();
        let output = String::from_utf8(output).unwrap();

        assert!(
            output.contains("This node was revoked by node-"),
            "{output}"
        );
        assert!(
            output.contains(" at ") && !output.contains("Unix time"),
            "{output}"
        );
        assert!(output.contains("Next: run `remuda cluster init --new-identity`"));
    }

    fn shell_split_single_quotes(command: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut word = String::new();
        let mut quoted = false;
        for character in command.chars() {
            match character {
                '\'' => quoted = !quoted,
                ' ' if !quoted => {
                    if !word.is_empty() {
                        args.push(std::mem::take(&mut word));
                    }
                }
                _ => word.push(character),
            }
        }
        assert!(!quoted);
        if !word.is_empty() {
            args.push(word);
        }
        args
    }

    #[cfg(unix)]
    #[test]
    #[allow(clippy::disallowed_types)]
    fn mismatched_join_pin_fails_before_connecting() {
        let keypair = remuda::cluster::transport::noise::builder(
            "Noise_IK_25519_ChaChaPoly_SHA256".parse().unwrap(),
        )
        .generate_keypair()
        .unwrap();
        let expected = remuda::cluster::identity::encoding::fingerprint(&keypair.public);
        let invitation = JoinLine {
            issuer_addr: "127.0.0.1:9".parse().unwrap(),
            issuer_fingerprint: expected.clone(),
            issuer_static_pubkey: keypair.public.as_slice().try_into().unwrap(),
            token: Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(&[9; 32])),
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut invitation = invitation;
        invitation.issuer_addr = address;

        let accepts = Arc::new(AtomicUsize::new(0));
        let count = accepts.clone();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        let mut request = [0; 1024];
                        let _ = stream.read(&mut request);
                        let _ = stream.write_all(
                            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("listener accept failed: {error}"),
                }
            }
        });

        let result = cluster_join_with_private_loader("SHA256:wrong", &invitation, None, || {
            Ok(Zeroizing::new(keypair.private))
        });
        let error = result.unwrap_err().to_string();
        server.join().unwrap();
        assert!(error.contains("expected SHA256:wrong"), "{error}");
        assert!(error.contains(&format!("received {expected}")), "{error}");
        assert_eq!(accepts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cluster_remote_accepts_an_optional_target() {
        assert_eq!(
            parse_cluster_command(&["remote"]),
            ClusterCommand::Remote(None)
        );
        assert_eq!(
            parse_cluster_command(&["remote", "studio/dev"]),
            ClusterCommand::Remote(Some("studio/dev".into()))
        );
    }

    #[test]
    fn remote_node_label_uses_injected_os_hostname() {
        let label = remuda::workspace::tui::entry::remote_node_label(|| Ok("from-os".into()));
        assert_eq!(label, "from-os");
    }

    #[test]
    fn node_alias_command_is_recognized_and_requires_a_value() {
        assert!(matches!(
            parse_cluster_command(&["alias", "node-abcd", "macbook"]),
            ClusterCommand::Alias { .. }
        ));
        assert!(matches!(
            parse_cluster_command(&["alias", "node-abcd"]),
            ClusterCommand::Invalid { .. }
        ));
    }

    #[test]
    fn remote_node_label_falls_back_to_local_when_os_lookup_fails() {
        let label = remuda::workspace::tui::entry::remote_node_label(|| {
            Err(std::io::Error::other("hostname lookup failed"))
        });
        assert_eq!(label, "local");
    }

    #[test]
    fn cluster_listener_supports_auto_and_explicit_bind_options() {
        assert_eq!(
            parse_cluster_command(&["listen", "--bind", "192.0.2.4:9443"]),
            ClusterCommand::Listen {
                bind_addr: Some("192.0.2.4:9443".parse().unwrap()),
                allow_public: false,
                foreground: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&["listen", "--bind", "0.0.0.0:9443", "--allow-public"]),
            ClusterCommand::Listen {
                bind_addr: Some("0.0.0.0:9443".parse().unwrap()),
                allow_public: true,
                foreground: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&[
                "listen",
                "--foreground",
                "--allow-public",
                "--bind=0.0.0.0:9443"
            ]),
            ClusterCommand::Listen {
                bind_addr: Some("0.0.0.0:9443".parse().unwrap()),
                allow_public: true,
                foreground: true,
            }
        );
        assert!(matches!(
            parse_cluster_command(&["listen", "--bind", "not-an-address"]),
            ClusterCommand::Invalid { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cluster_init_keeps_explicit_listener_bind() {
        let existing = ListenerConfig {
            enabled: false,
            bind: ListenerBind::Explicit("192.168.1.20:7441".parse().unwrap()),
            allow_public: true,
        };
        for enabled in [true, false] {
            let updated = super::cluster_init_listener_config(Some(existing.clone()), enabled);
            assert_eq!(updated.enabled, enabled);
            assert_eq!(updated.bind, existing.bind);
            assert_eq!(updated.allow_public, existing.allow_public);
        }
    }

    #[test]
    fn repeated_init_uses_already_initialized_wording() {
        assert_eq!(cluster_init_message(false), "Already initialized");
    }

    #[test]
    fn cluster_nodes_is_recognized() {
        assert_eq!(parse_cluster_command(&["nodes"]), ClusterCommand::Nodes);
    }

    #[test]
    fn cluster_control_requires_an_explicit_on_or_off_value() {
        assert_eq!(
            parse_cluster_command(&["control", "on"]),
            ClusterCommand::Control(true)
        );
        assert_eq!(
            parse_cluster_command(&["control", "off"]),
            ClusterCommand::Control(false)
        );
        assert!(matches!(
            parse_cluster_command(&["control", "yes"]),
            ClusterCommand::Invalid { .. }
        ));
    }

    #[test]
    fn cluster_status_explains_remote_control_trust() {
        let (setting, trust) = remote_control_status_lines(true);
        assert_eq!(setting, "Remote resize and close: enabled");
        assert!(trust.contains("always type into"));
        assert!(trust.contains("resize and close"));
        assert_eq!(
            remote_control_status_lines(false).0,
            "Remote resize and close: disabled"
        );
    }

    #[test]
    fn cluster_listener_status_formats_on_auto_and_explicit() {
        use remuda_core::protocol::ListenerStatus;
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7441);
        assert_eq!(
            cluster_listener_status_lines(Some(ListenerStatus::On {
                addr,
                auto: true,
                advertise_addr: Some(addr),
                listen_addrs: vec![addr],
            })),
            [
                "Listener: on 127.0.0.1:7441 (auto)",
                "Listening on 127.0.0.1:7441"
            ]
        );
        assert_eq!(
            cluster_listener_status_lines(Some(ListenerStatus::On {
                addr,
                auto: false,
                advertise_addr: Some(addr),
                listen_addrs: vec![addr],
            })),
            [
                "Listener: on 127.0.0.1:7441 (explicit)",
                "Listening on 127.0.0.1:7441"
            ]
        );
    }

    #[test]
    fn auto_listener_init_reports_the_detected_bind_address() {
        use remuda_core::protocol::ListenerStatus;
        use std::net::SocketAddr;

        let status = ListenerStatus::On {
            addr: "192.168.1.20:7441".parse::<SocketAddr>().unwrap(),
            auto: true,
            advertise_addr: Some("192.168.1.20:7441".parse().unwrap()),
            listen_addrs: vec!["192.168.1.20:7441".parse().unwrap()],
        };
        let lines = render_init_listener_lines(&status).join("\n");
        assert!(
            lines.contains(
                "Listening for cluster nodes on 192.168.1.20:7441 (reachable from your LAN)"
            ),
            "init output must show the detected bind address: {lines}"
        );
    }

    #[test]
    fn init_listener_labels_each_address_by_its_address_class() {
        use remuda_core::protocol::ListenerStatus;
        use std::net::SocketAddr;

        for (address, label) in [
            ("127.0.0.1:7441", "loopback only"),
            ("192.168.1.20:7441", "reachable from your LAN"),
            ("0.0.0.0:7441", "all interfaces"),
            ("8.8.8.8:7441", "public address"),
        ] {
            let address = address.parse::<SocketAddr>().unwrap();
            let lines = render_init_listener_lines(&ListenerStatus::On {
                addr: address,
                auto: false,
                advertise_addr: Some(address),
                listen_addrs: vec![address],
            });
            assert!(
                lines.contains(&format!(
                    "Listening for cluster nodes on {address} ({label})"
                )),
                "listener address class for {address}: {lines:?}"
            );
        }
    }

    #[test]
    fn auto_listener_status_reports_the_detected_bind_address() {
        use remuda_core::protocol::ListenerStatus;
        use std::net::SocketAddr;

        let status = ListenerStatus::On {
            addr: "192.168.1.20:7441".parse::<SocketAddr>().unwrap(),
            auto: true,
            advertise_addr: Some("192.168.1.20:7441".parse().unwrap()),
            listen_addrs: vec!["192.168.1.20:7441".parse().unwrap()],
        };
        let lines = cluster_listener_status_lines(Some(status)).join("\n");
        assert!(
            lines.contains("Listener: on 192.168.1.20:7441 (auto)")
                && lines.contains("Listening on 192.168.1.20:7441"),
            "status must show the detected listener address: {lines}"
        );
    }

    #[test]
    fn listener_output_warns_for_a_public_listened_address() {
        use remuda_core::protocol::ListenerStatus;

        assert!(!is_public_listener_address("169.254.1.2".parse().unwrap()));
        assert!(!is_public_listener_address("192.0.2.1".parse().unwrap()));
        assert!(!is_public_listener_address("fe80::1".parse().unwrap()));
        assert!(is_public_listener_address("8.8.8.8".parse().unwrap()));
        let address = "8.8.8.8:7441".parse().unwrap();
        let lines = cluster_listener_status_lines(Some(ListenerStatus::On {
            addr: address,
            auto: false,
            advertise_addr: Some(address),
            listen_addrs: vec![address],
        }))
        .join("\n");
        assert!(
            lines.contains("Warning: listening on public address 8.8.8.8:7441"),
            "status must warn when a listened address is public: {lines}"
        );
    }

    #[test]
    fn listener_status_accepts_a_pre_advertise_address_wire_value() {
        use remuda_core::protocol::ListenerStatus;

        let old_wire_value = r#"{"On":{"addr":"192.168.1.20:7441","auto":true}}"#;
        let status: ListenerStatus = serde_json::from_str(old_wire_value)
            .expect("older daemons omit the new listener address fields");
        assert!(matches!(
            status,
            ListenerStatus::On {
                advertise_addr: None,
                listen_addrs,
                ..
            } if listen_addrs.is_empty()
        ));
    }

    #[test]
    fn listener_status_preserves_separate_bind_and_advertise_addresses() {
        use remuda_core::protocol::ListenerStatus;

        let wire_value = r#"{"On":{"addr":"0.0.0.0:7441","auto":true,"advertise_addr":"192.168.1.20:7441","listen_addrs":["0.0.0.0:7441"]}}"#;
        let status: ListenerStatus =
            serde_json::from_str(wire_value).expect("listener address fields parse");
        let round_tripped = serde_json::to_value(status).expect("listener status serializes");
        assert_eq!(
            round_tripped["On"]["advertise_addr"], "192.168.1.20:7441",
            "the advertised invite address must survive the protocol round trip"
        );
        assert_eq!(
            round_tripped["On"]["listen_addrs"],
            serde_json::json!(["0.0.0.0:7441"]),
            "the listened addresses must survive the protocol round trip"
        );
    }

    #[test]
    fn cluster_listener_status_formats_off_and_failed_with_next_steps() {
        use remuda_core::protocol::ListenerStatus;

        assert_eq!(
            cluster_listener_status_lines(Some(ListenerStatus::Off)),
            ["Listener: off (Next: remuda cluster listen)"]
        );
        assert_eq!(
            cluster_listener_status_lines(Some(ListenerStatus::Failed("address in use".into()))),
            [
                "Listener: failed: address in use",
                "Next: remuda cluster listen"
            ]
        );
        assert_eq!(
            cluster_listener_status_lines(Some(ListenerStatus::WaitingForLan(
                "no private LAN address found. Next: remuda cluster listen --bind IP".into()
            ))),
            [
                "Listener: waiting for a private LAN address",
                "Next: remuda cluster listen --bind IP"
            ]
        );
        assert_eq!(
            cluster_listener_status_lines(None),
            ["Listener: off (daemon not running)"]
        );
    }

    #[test]
    fn cluster_revoke_accepts_target_and_yes_flag() {
        assert_eq!(
            parse_cluster_command(&["revoke", "node-abcd1234"]),
            ClusterCommand::Revoke {
                target: "node-abcd1234".into(),
                yes: false
            }
        );
        assert_eq!(
            parse_cluster_command(&["revoke", "SHA256:abc", "--yes"]),
            ClusterCommand::Revoke {
                target: "SHA256:abc".into(),
                yes: true
            }
        );
        assert_eq!(
            parse_cluster_command(&["revoke", "--yes", "SHA256:abc"]),
            ClusterCommand::Revoke {
                target: "SHA256:abc".into(),
                yes: true
            }
        );
    }

    #[test]
    fn revoke_confirmation_requires_yes_for_non_tty() {
        assert_eq!(
            revoke_confirmation(false, false, false),
            Err("use --yes to confirm non-interactively")
        );
        assert_eq!(
            revoke_confirmation(false, true, false),
            Err("use --yes to confirm non-interactively")
        );
        assert_eq!(revoke_confirmation(true, false, false), Ok(false));
        assert_eq!(revoke_confirmation(false, true, true), Ok(true));
    }

    #[test]
    fn confirmation_accepts_yes_case_insensitively_and_defaults_no() {
        assert!(confirmation_answer_is_yes("y\n"));
        assert!(confirmation_answer_is_yes("Y"));
        assert!(confirmation_answer_is_yes("yes\n"));
        assert!(confirmation_answer_is_yes("YeS"));
        assert!(!confirmation_answer_is_yes("n"));
        assert!(!confirmation_answer_is_yes("anything else"));
        assert!(!confirmation_answer_is_yes(""));
    }

    #[test]
    fn nodes_output_ignores_a_broken_pipe() {
        struct BrokenPipe;
        impl std::io::Write for BrokenPipe {
            fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let identity = remuda::cluster::identity::NodeIdentity {
            node_name: "node-local".into(),
            node_fp: "SHA256:local".into(),
            static_pubkey: vec![],
        };
        assert!(write_nodes_table(
            &mut BrokenPipe,
            &identity,
            &remuda::cluster::membership::registry::Registry::default()
        )
        .is_ok());
    }
}

/// `run [-n name] <argv…>`: create a session and ride it, in one act. argv
/// comes first, so no leading positional can eat the program name — which is
/// exactly what made `new claude-code` start a bare shell called "claude-code".
fn run_session(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&run_cli_spec(), "run", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = values
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let argv = cli_positional_words(&values, "COMMAND");
    if let Some(refusal) = lua_script_refusal(&argv) {
        return fail(refusal);
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return fail(
            "run requires interactive stdin and stdout to attach. No session created.\nNext: run the same command in an interactive terminal.",
        );
    }
    if let Err(error) = prepare_command(&["run"], path) {
        return fail(error);
    }
    let command: Vec<String> = argv.iter().map(|a| (*a).to_string()).collect();
    with_daemon(server, path, |path| {
        let request = Request::New {
            name: name.clone(),
            command: command.clone(),
            size: terminal_size(),
            cwd: None,
            env: None,
        };
        match remuda::connection::local::request(path, &request) {
            Ok(Response::Value(made)) => ride(path, &made),
            other => fail(describe(other)),
        }
    })
}

fn run_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, OptionSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(), options: vec![],
        verbs: vec![VerbSpec {
            name: "run".into(),
            about: "Start a program in a new session and attach to it. With no command, starts the default shell. Example: remuda run -n editor nvim".into(),
            usage: None,
            args: vec![ArgSpec { name: "COMMAND".into(), help: "Program and arguments to run".into(), multiple: true, required: false }],
            next: "remuda run [--name NAME] [COMMAND…]".into(),
            options: vec![OptionSpec { long: "name".into(), short: Some('n'), value: Some("NAME".into()), help: "Name the session (default: generated from the program)".into(), global: false, required: false, repeat_policy: Default::default() }],
        }],
    }
}

fn simple_cli_spec(
    verb: &str,
    about: &str,
    args: Vec<remuda::cli_parse::ArgSpec>,
    options: Vec<remuda::cli_parse::OptionSpec>,
    next: &str,
) -> remuda::cli_parse::Spec {
    remuda::cli_parse::Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![remuda::cli_parse::VerbSpec {
            name: verb.into(),
            about: about.into(),
            usage: None,
            args,
            next: next.into(),
            options,
        }],
    }
}

fn cli_positional_words<'a>(
    values: &'a serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Vec<&'a str> {
    match values.get(name) {
        Some(serde_json::Value::String(value)) => vec![value],
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect(),
        _ => Vec::new(),
    }
}

fn attach_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, OptionSpec};
    simple_cli_spec(
        "attach",
        "Attach to a session. Mouse reporting defaults to on. Example: remuda attach editor",
        vec![ArgSpec {
            name: "NAME".into(),
            help: "Session to attach to".into(),
            multiple: false,
            required: true,
        }],
        vec![OptionSpec {
            long: "mouse".into(),
            short: None,
            value: Some("BOOL".into()),
            help: "Enable or disable mouse reporting (default: true)".into(),
            global: false,
            required: false,
            repeat_policy: Default::default(),
        }],
        "remuda attach NAME [--mouse true|false]",
    )
}

fn attach_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&attach_cli_spec(), "attach", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = values
        .get("NAME")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let mouse = match values.get("mouse").and_then(serde_json::Value::as_str) {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => {
            return fail("--mouse expects true or false; run `remuda attach --help` for usage")
        }
    };
    with_existing_daemon(server, path, |path| ride_with_mouse(path, name, mouse))
}

/// `run` used to mean "run a Lua script". Refuse, do not fall back: executing a
/// `.lua` file as a program fails with a format error anyway, and this message
/// is strictly better than that. Drop the arm after one release.
fn lua_script_refusal(argv: &[&str]) -> Option<String> {
    let [only] = argv else { return None };
    (only.ends_with(".lua") && Path::new(only).is_file())
        .then(|| format!("`run` executes a program. For a Lua script: remuda lua {only}"))
}

/// Hand the terminal over, then say which way it came back. Both exits used to
/// be silent and identical, and a second `exit` then went to the real login
/// shell — the incident this whole change is named after.
fn ride(path: &Path, name: &str) -> ExitCode {
    ride_with_mouse(path, name, true)
}

fn ride_with_mouse(path: &Path, name: &str, mouse: bool) -> ExitCode {
    match remuda::connection::local::attach_with_mouse(path, name, mouse) {
        Ok(Left::Detached) => {
            eprintln!(
                "remuda: detached from {name} — still running, `remuda attach {name}` to go back"
            );
            ExitCode::SUCCESS
        }
        Ok(Left::Exited) => {
            use remuda::connection::local::{aftermath, Aftermath};
            match aftermath(path, name) {
                Aftermath::Running => eprintln!(
                    "remuda: the attach ended (a reload, a restart or an input failure); {name} is still running, `remuda attach {name}` to go back"
                ),
                Aftermath::NoDaemon => eprintln!(
                    "remuda: lost the daemon; if {name} is host-backed it is still running, and `remuda attach {name}` finds it again"
                ),
                Aftermath::Ended => eprintln!("remuda: {name} exited — {}", fate(path, name)),
            }
            eprintln!("remuda: you are back in your own shell");
            ExitCode::SUCCESS
        }
        Ok(Left::TakenOver) => ExitCode::from(2),
        Err(e) => fail(format!("attach: {e}")),
    }
}

/// Whether the session survived its own exit — asked, not assumed. Only the
/// daemon knows whether it was started with REMUDA_KEEP_EXITED, and `List` is
/// where an exited session is dropped, so this reads the answer it just made.
fn fate(path: &Path, name: &str) -> String {
    match remuda::connection::local::request(path, &Request::List) {
        Ok(Response::Sessions(sessions)) if sessions.iter().any(|s| s.name == name) => {
            "kept as dead, its last screen is in `remuda ls`".into()
        }
        _ => "the session is gone; REMUDA_KEEP_EXITED=1 in the daemon keeps it".into(),
    }
}

/// `stop [-f|--force]`: stop this server's daemon, ending its sessions, host-backed
/// ones too. Where a reload cannot move the daemon
/// onto a new build, this is the way.
fn stop(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&stop_cli_spec(), "stop", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let force = cli_flag(&values, "force");
    match remuda::connection::ipc::connect(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => return fail(error),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            eprintln!(
                "remuda: no daemon running for {server:?} — a state-creating command starts one"
            );
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            return fail(format!(
                "cannot connect to daemon for {server:?} at {}: {error}\nNext: check socket permissions and daemon status, then run `remuda stop` again.",
                path.display(),
            ));
        }
    }
    let sessions = session_count(path);
    if !force && sessions > 0 {
        if let Err(refusal) = confirm_losses(path) {
            return fail(refusal);
        }
    } else if sessions > 0 {
        eprintln!("remuda: {}", stop_notice(sessions));
    }
    let shutdown = Request::Shutdown {
        requester_daemon_id: std::env::var("REMUDA_DAEMON_ID").ok(),
        requester_session_id: std::env::var("REMUDA_SESSION_ID").ok(),
        requester_session_name: std::env::var("REMUDA_SESSION_NAME").ok(),
        override_hosted: false,
        keep_sessions: false,
    };
    match stop_daemon(path, shutdown) {
        Ok(()) => {
            eprintln!(
                "remuda: stopped the daemon for {server:?} — the next command starts a fresh one"
            );
            ExitCode::SUCCESS
        }
        Err(e) if e.starts_with("cannot stop this daemon") => {
            // Older daemons still suggest the removed CLI override.
            let reason = e.trim_end_matches("; pass --i-am-inside to override");
            fail(format!(
                "{reason}\nRetry from a terminal outside this daemon's sessions, using the same server and runtime directory."
            ))
        }
        Err(e) => fail(e),
    }
}

fn stop_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{OptionSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "stop".into(),
            about: "Stop this server's daemon and end its sessions".into(),
            usage: None,
            args: vec![],
            next: "remuda stop --help".into(),
            options: vec![OptionSpec {
                long: "force".into(),
                short: Some('f'),
                value: None,
                help: "Stop without prompting; caller checks still apply".into(),
                global: false,
                required: false,
                repeat_policy: Default::default(),
            }],
        }],
    }
}

fn stop_cli_preflight(argv: &[&str]) -> Option<ExitCode> {
    (argv.first() == Some(&"stop"))
        .then(|| parse_top_level_cli(&stop_cli_spec(), "stop", &argv[1..]).err())
        .flatten()
}

fn parse_top_level_cli(
    spec: &remuda::cli_parse::Spec,
    verb: &str,
    args: &[&str],
) -> Result<serde_json::Map<String, serde_json::Value>, ExitCode> {
    let words = std::iter::once(verb)
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let report = remuda::cli_parse::parse(spec, &words);
    if report.ok {
        return Ok(report.values);
    }
    if report.kind.as_deref() == Some("help") {
        println!("{}", report.text);
    } else {
        eprintln!(
            "{}",
            report.text.replace(
                "\nUsage:",
                &format!("\nFix: run `remuda {verb} --help` for supported syntax.\nUsage:"),
            )
        );
    }
    Err(ExitCode::from(report.code as u8))
}

fn cli_flag(values: &serde_json::Map<String, serde_json::Value>, name: &str) -> bool {
    values.get(name).and_then(serde_json::Value::as_bool) == Some(true)
}

fn session_count(path: &Path) -> usize {
    match remuda::connection::local::request(path, &Request::List) {
        Ok(Response::Sessions(sessions)) => sessions.len(),
        _ => 0,
    }
}

/// The one line `stop` prints: what ends, and how to keep it.
fn stop_notice(sessions: usize) -> String {
    format!("stopping ends {sessions} session(s); use `remuda reload` to keep host-backed sessions running")
}

/// Name what dies before it dies. Killing the daemon takes every session's
/// process and scrollback and the whole Lua image with it, so an empty herd is
/// the only case that goes without asking.
fn confirm_losses(path: &Path) -> Result<(), String> {
    let live = match remuda::connection::local::request(path, &Request::List) {
        Ok(Response::Sessions(sessions)) => sessions,
        // It cannot even list. That is itself the reason someone typed this.
        _ => return Ok(()),
    };
    if live.is_empty() {
        return Ok(());
    }
    // A dead session counts too: its last screen is the evidence for why it
    // died, which is the whole reason `close` does not happen automatically.
    let names: Vec<String> = live
        .iter()
        .map(|s| format!("{} ({})", s.name, if s.alive { "live" } else { "dead" }))
        .collect();
    eprintln!("remuda: sessions on this daemon: {}", names.join(", "));
    eprintln!("remuda: {}", stop_notice(names.len()));
    eprintln!("remuda: ended sessions lose their processes and last screens. The daemon's Lua image is lost.");
    if !std::io::stdin().is_terminal() {
        return Err(
            "confirmation requires a terminal; add `--force` to the same command to skip it".into(),
        );
    }
    eprint!("remuda: type y to go ahead: ");
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    match answer.trim() {
        "y" | "Y" => Ok(()),
        _ => Err("left it running".into()),
    }
}

fn stop_daemon(path: &Path, shutdown: Request) -> Result<(), String> {
    let asked = remuda::connection::local::request(path, &shutdown);
    if !matches!(&asked, Ok(Response::Ok)) {
        return Err(match asked {
            Ok(Response::Error(reason)) => reason,
            other => format!("daemon refused shutdown: {}", describe(other)),
        });
    }
    // The socket file outlives the process on unix, so "gone" is a connect that
    // is refused, never a path that disappeared. `ipc::listen` clears the file.
    // The daemon closes host-backed sessions (up to 5 s) before it lets go.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if remuda::connection::ipc::connect(path).is_err() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(format!(
        "the daemon at {} is still answering — {}",
        path.display(),
        describe(asked)
    ))
}

/// One line when the running daemon is not this build. A warning, not a refusal:
/// most skews are harmless, and stranding someone mid-work behind a version
/// string is its own incident. `None` when nothing is listening — it will be us.
fn version_skew(argv: &[&str], path: &Path) -> Result<Option<String>, String> {
    // Help, version and upgrade must answer with no daemon at all (#115).
    if matches!(
        argv.first().copied(),
        Some(
            "daemon"
                | "mcp"
                | "stop"
                | "help"
                | "-h"
                | "--help"
                | "version"
                | "-V"
                | "--version"
                | "upgrade"
        )
    ) || (argv.is_empty()
        && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()))
    {
        return Ok(None);
    }
    if remuda::connection::ipc::connect(path).is_err() {
        return Ok(None);
    }
    match remuda::connection::local::request(path, &Request::Version) {
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(error.to_string()),
        response => Ok(skew_notice(response)),
    }
}

/// A reload keeps host-backed sessions or refuses and says why, so it is
/// safe advice; `stop` ends every session.
#[cfg(unix)]
const SKEW_CURE: &str = "CLI and daemon builds differ. `remuda reload` uses the locally installed daemon build and keeps host-backed sessions, or says why it cannot. \
     `remuda doctor` shows both builds.";
#[cfg(windows)]
const SKEW_CURE: &str = "the daemon is not this build — `remuda stop` replaces it, and \
     its sessions and Lua image go with it.";

/// What to say about a `Request::Version` outcome — split out of
/// `version_skew` so this decision is testable without a socket. See
/// docs/steps/024.
fn skew_notice(response: std::io::Result<Response>) -> Option<String> {
    let theirs = match response {
        Ok(Response::Value(theirs)) if theirs == dist::BUILD_VERSION => return None,
        Ok(Response::Value(theirs)) => theirs,
        // Cure first, same reason as the message below: this can reach a TUI
        // footer that crops the tail at the terminal's width.
        Err(_) => {
            return Some(format!(
                "the daemon could not confirm its version — `remuda stop` \
                 replaces it if something still seems off. The check itself \
                 failed partway through; this command is {}",
                dist::BUILD_VERSION
            ))
        }
        // Older than the handshake itself. Not knowing is itself the answer.
        Ok(_) => "from a build that predates this handshake".into(),
    };
    // Cure first, and no "remuda:" prefix — the caller adds one, and this also
    // goes to a TUI footer that crops the tail at the terminal's width.
    Some(format!(
        "{} It is {theirs}; this command is {}",
        SKEW_CURE,
        dist::BUILD_VERSION
    ))
}

/// One stderr line when a newer version is out. Silent on `daemon` — its stderr
/// is the client's only diagnostic when start-up fails — and on `mcp`, whose
/// streams belong to whatever spawned it.
fn announce_update(argv: &[&str]) {
    if UPDATE_NOTICE_EMITTED.load(Ordering::Relaxed) {
        return;
    }
    let now = std::time::SystemTime::now();
    let no_update_check = std::env::var_os("REMUDA_NO_UPDATE_CHECK").is_some();
    if !should_announce_update(
        argv,
        std::io::stderr().is_terminal(),
        std::env::var_os("REMUDA_BUTLER_AGENT_ID").is_some(),
        no_update_check,
        dist::update_notice_last_shown(),
        now,
    ) {
        return;
    }
    if let Some(notice) = dist::update_notice() {
        eprintln!("{notice}");
        UPDATE_NOTICE_EMITTED.store(true, Ordering::Relaxed);
        dist::record_update_notice_shown(now);
    }
}

fn should_announce_update(
    argv: &[&str],
    stderr_is_terminal: bool,
    agent_id_set: bool,
    no_update_check_env: bool,
    last_shown: Option<std::time::SystemTime>,
    now: std::time::SystemTime,
) -> bool {
    if matches!(argv.first(), Some(&"daemon" | &"mcp")) {
        return false;
    }
    dist::should_show_update_notice(
        stderr_is_terminal,
        agent_id_set,
        no_update_check_env,
        last_shown,
        now,
    )
}

fn prepare_command(argv: &[&str], path: &Path) -> Result<(), String> {
    if matches!(argv.first(), Some(&"doctor" | &"force-close")) {
        return Ok(());
    }
    announce_update(argv);
    // Ask once before dispatch. A running daemon belongs to another binary,
    // and this is the cheapest point to check for a version skew.
    let skew = version_skew(argv, path)?;
    if let Some(notice) = &skew {
        eprintln!("remuda: {notice}");
    }
    Ok(())
}

/// Split out of `main` for the same reason `list_sessions` was: clippy's line
/// budget. This one talks to no daemon — it replaces this very binary.
fn run_upgrade(path: &Path, args: &[&str]) -> ExitCode {
    let (channel, no_reload) = match upgrade_cli_parse(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if let Err(e) = dist::upgrade(channel.as_deref()) {
        return fail(e);
    }
    if dist::cli_only() {
        println!("CLI updated. Use `remuda daemon upgrade` for the node and `remuda app browser upgrade` for the app.");
        ExitCode::SUCCESS
    } else {
        after_upgrade(path, no_reload)
    }
}

fn run_daemon_install(path: &Path, verb: &str, args: &[&str]) -> ExitCode {
    if matches!(args, ["-h" | "--help" | "help"]) {
        println!("Usage: remuda daemon {verb} [--channel stable|nightly] [--no-reload]");
        return ExitCode::SUCCESS;
    }
    let (channel, no_reload) = match upgrade_cli_parse(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if let Err(error) = dist::install_daemon(channel.as_deref()) {
        return fail(error);
    }
    if verb == "upgrade" {
        after_upgrade(path, no_reload)
    } else {
        println!("Next: run `remuda daemon start` to start the installed node.");
        ExitCode::SUCCESS
    }
}

#[cfg(unix)]
const UPGRADE_NEXT: &str = "Next: run `remuda --version` to check the installed version.";

/// Move the running daemon onto the build just installed (#713).
#[cfg(unix)]
fn after_upgrade(path: &Path, no_reload: bool) -> ExitCode {
    use remuda::reload::upgrade::{self, AfterUpgrade};
    if no_reload {
        eprintln!(
            "The running daemon keeps the old version.\nNext: run `remuda reload` to move it and its sessions onto the new one; `remuda reload --check` says first whether it can."
        );
        return ExitCode::SUCCESS;
    }
    let installed = match upgrade::installed_binary() {
        Ok(installed) => installed,
        Err(error) => {
            return fail(format!(
                "the new version is installed, but this command cannot find it to reload the daemon: {error}\nNext: run `remuda reload`."
            ))
        }
    };
    match upgrade::after_upgrade(path, &installed) {
        AfterUpgrade::NoDaemon => {
            eprintln!(
                "No daemon is running. Run `remuda daemon start` to start the installed version.\n{UPGRADE_NEXT}"
            );
            ExitCode::SUCCESS
        }
        AfterUpgrade::Current(build) => {
            eprintln!("The daemon already runs {build}; its sessions are untouched.\n{UPGRADE_NEXT}");
            ExitCode::SUCCESS
        }
        AfterUpgrade::Reloaded(report) => {
            println!("{report}");
            eprintln!("{UPGRADE_NEXT}");
            ExitCode::SUCCESS
        }
        AfterUpgrade::Unhealthy(report) => {
            println!("{report}");
            fail("the new version is installed and the daemon runs it, but the new daemon failed a check above")
        }
        // Installed as asked; the daemon staying put is a choice, not a failure.
        AfterUpgrade::Kept(why) => {
            eprintln!(
                "The daemon keeps the old version, and its sessions keep running:\n{why}\nNext: run `remuda reload` once that is resolved, or `remuda stop` when those sessions can end."
            );
            ExitCode::SUCCESS
        }
        AfterUpgrade::Failed(error) => fail(format!(
            "the new version is installed, but reloading the daemon failed: {error}\nNext: run `remuda reload` to try again, or `remuda stop` when the sessions can end."
        )),
    }
}

#[cfg(windows)]
fn after_upgrade(_path: &Path, no_reload: bool) -> ExitCode {
    if no_reload {
        eprintln!("Node files updated. The running daemon keeps its current version.");
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "The running daemon and its sessions keep using the old version until you run `remuda stop` (that ends those sessions)."
    );
    eprintln!(
        "To restart when your sessions can end, run `remuda stop` and then `remuda daemon start`."
    );
    ExitCode::SUCCESS
}

fn upgrade_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{OptionSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "upgrade".into(),
            about: "Install the latest stable or nightly CLI release".into(),
            usage: None,
            args: vec![],
            next: "run `remuda upgrade --channel stable` (or choose nightly)".into(),
            options: vec![
                OptionSpec {
                    long: "channel".into(),
                    short: None,
                    value: Some("CHANNEL".into()),
                    help: "Release channel: stable or nightly".into(),
                    global: false,
                    required: false,
                    repeat_policy: Default::default(),
                },
                OptionSpec {
                    long: "no-reload".into(),
                    short: None,
                    value: None,
                    help: "Leave the running daemon on its old version".into(),
                    global: false,
                    required: false,
                    repeat_policy: Default::default(),
                },
            ],
        }],
    }
}

fn upgrade_cli_parse(args: &[&str]) -> Result<(Option<String>, bool), ExitCode> {
    let words = std::iter::once("upgrade")
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let report = remuda::cli_parse::parse(&upgrade_cli_spec(), &words);
    if !report.ok {
        if report.kind.as_deref() == Some("help") {
            print!("{UPGRADE_HELP}");
            return Err(ExitCode::SUCCESS);
        }
        let detail = report.text.lines().next().unwrap_or("invalid arguments");
        let detail = detail
            .strip_prefix("remuda: remuda upgrade: ")
            .unwrap_or(detail);
        eprintln!(
            "remuda: upgrade: {detail}\nFix: choose --channel stable or --channel nightly, or omit --channel to keep the installed channel.\nUsage: remuda upgrade [--channel stable|nightly] [--no-reload]\nNext: run `remuda upgrade --channel stable` (or choose nightly)."
        );
        return Err(ExitCode::FAILURE);
    }
    let channel = report
        .values
        .get("channel")
        .and_then(serde_json::Value::as_str);
    if let Some(channel) = channel {
        if !dist::is_channel(channel) {
            eprintln!(
                "remuda: upgrade: unknown channel {channel:?}; choose --channel stable or --channel nightly.\nFix: choose stable or nightly, or omit --channel to keep the installed channel.\nUsage: remuda upgrade [--channel stable|nightly] [--no-reload]\nNext: run `remuda upgrade --channel stable` (or choose nightly)."
            );
            return Err(ExitCode::FAILURE);
        }
    }
    Ok((
        channel.map(str::to_owned),
        cli_flag(&report.values, "no-reload"),
    ))
}

fn upgrade_cli_preflight(argv: &[&str]) -> Option<ExitCode> {
    (argv.first() == Some(&"upgrade"))
        .then(|| upgrade_cli_parse(&argv[1..]).err())
        .flatten()
}

fn send_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::ArgSpec;
    simple_cli_spec("send", "Send one instruction to a session, followed by Enter. Example: remuda send agent Read the README", vec![
        ArgSpec { name: "NAME".into(), help: "Target session".into(), multiple: false, required: true },
        ArgSpec { name: "TEXT".into(), help: "Instruction text (joined with spaces)".into(), multiple: true, required: false },
    ], vec![], "remuda send NAME TEXT…")
}

fn send_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match parse_top_level_cli(&send_cli_spec(), "send", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = values
        .get("NAME")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let text = cli_positional_words(&values, "TEXT").join(" ");
    with_daemon(server, path, |path| {
        let request = Request::SendLine {
            name: name.to_string(),
            text: text.clone(),
        };
        simple_request(path, request)
    })
}

/// Commands used by release automation must not start a daemon or run update checks.
fn run_internal_command(argv: &[&str]) -> Option<ExitCode> {
    match argv.first().copied() {
        Some("_latest-index") => Some(run_latest_index(&argv[1..])),
        #[cfg(any(target_os = "macos", windows))]
        Some("_retain-browser") => Some(match &argv[1..] {
            [cli] => match dist::browser::retain_bundle(Path::new(cli)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(error),
            },
            _ => fail("Usage: remuda _retain-browser INSTALLED_CLI"),
        }),
        #[cfg(unix)]
        Some(remuda::reload::CANDIDATE_VERB) => Some(run_reload_candidate(&argv[1..])),
        _ => None,
    }
}

/// A reload candidate, started by the running daemon with a socketpair on
/// fd 3. Talks to no daemon socket and checks for no update.
#[cfg(unix)]
fn run_reload_candidate(args: &[&str]) -> ExitCode {
    let [socket] = args else {
        return fail(format!(
            "usage: remuda {} SOCKET (started by the daemon)",
            remuda::reload::CANDIDATE_VERB
        ));
    };
    let error = remuda::reload::reexec_as_daemon(Path::new(socket));
    eprintln!("remuda: reload candidate keeps its verb name: {error}");
    reload_candidate(Path::new(socket))
}

#[cfg(unix)]
fn reload_candidate(socket: &Path) -> ExitCode {
    match remuda::reload::candidate(socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(format!("reload candidate: {error}")),
    }
}

fn preflight_command(argv: &[&str]) -> Option<ExitCode> {
    run_internal_command(argv)
        .or_else(|| stop_cli_preflight(argv))
        .or_else(|| doc_cli_preflight(argv))
        .or_else(|| resize_cli_preflight(argv))
        .or_else(|| upgrade_cli_preflight(argv))
}

fn doc_cli_preflight(argv: &[&str]) -> Option<ExitCode> {
    (argv.first() == Some(&"doc"))
        .then(|| doc_cli_parse(&argv[1..]).err())
        .flatten()
}

/// Internal release-workflow command. Reuse dist::is_newer so publication and
/// update notices order channel versions identically.
fn run_latest_index(args: &[&str]) -> ExitCode {
    use remuda::cli_parse::ArgSpec;
    let spec = simple_cli_spec(
        "_latest-index",
        "Internal release index updater",
        ["FILE", "CHANNEL", "VERSION", "UPDATED"]
            .into_iter()
            .map(|name| ArgSpec {
                name: name.into(),
                help: format!("{name} value"),
                multiple: false,
                required: true,
            })
            .collect(),
        vec![],
        "remuda _latest-index FILE CHANNEL VERSION UPDATED",
    );
    let values = match parse_top_level_cli(&spec, "_latest-index", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let file = values
        .get("FILE")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let channel = values
        .get("CHANNEL")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let version = values
        .get("VERSION")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let updated = values
        .get("UPDATED")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if !dist::is_channel(channel) {
        return fail(format!("unknown channel {channel:?} — stable or nightly"));
    }

    let result = (|| -> Result<&'static str, String> {
        let path = Path::new(file);
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read latest index {}: {error}", path.display()))?;
        let mut index: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| format!("cannot parse latest index {}: {error}", path.display()))?;
        let object = index
            .as_object_mut()
            .ok_or_else(|| "latest index must be a JSON object".to_string())?;
        let current = object
            .get(channel)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");

        if version == current {
            eprintln!("remuda: latest.json {channel} already points to {version}");
            return Ok("publish=already");
        }
        if !dist::is_newer(version, current) {
            eprintln!(
                "remuda: latest.json {channel} is already {current}; skipping stale candidate {version}"
            );
            return Ok("publish=false");
        }

        object.insert(
            channel.to_string(),
            serde_json::Value::String(version.to_string()),
        );
        object.insert(
            "updated".to_string(),
            serde_json::Value::String(updated.to_string()),
        );
        let mut output = serde_json::to_vec_pretty(&index)
            .map_err(|error| format!("cannot encode latest index: {error}"))?;
        output.push(b'\n');
        fs::write(path, output)
            .map_err(|error| format!("cannot write latest index {}: {error}", path.display()))?;
        Ok("publish=true")
    })();

    match result {
        Ok(status) => {
            println!("{status}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

/// Pull a leading `-s <server>` off argv; `"default"` when absent. Only the
/// *leading* position counts — in `remuda run -s x` the `-s` belongs to the
/// spawned command's argv, not to us.
#[derive(Debug)]
struct CheckedCliFlags {
    server: String,
    stdin_enabled: bool,
    eval_code: Option<String>,
    help_requested: bool,
    args: Vec<String>,
}

fn dispatch_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, OptionSpec, Spec, VerbSpec};
    let option = |long: &str, short: Option<char>, value: Option<&str>, help: &str| OptionSpec {
        long: long.into(),
        short,
        value: value.map(str::to_owned),
        help: help.into(),
        global: false,
        required: false,
        repeat_policy: Default::default(),
    };
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "__dispatch".into(),
            about: "Dispatch a Remuda core command. Run remuda COMMAND --help for command syntax."
                .into(),
            usage: Some("[OPTIONS] [COMMAND…]".into()),
            args: vec![ArgSpec {
                name: "ARGS".into(),
                help: "Command and its arguments".into(),
                multiple: true,
                required: false,
            }],
            next: "run remuda --help for the command list".into(),
            options: vec![
                option(
                    "server",
                    Some('s'),
                    Some("SERVER"),
                    "Select a server (default: default)",
                ),
                option(
                    "stdin",
                    None,
                    None,
                    "Pass caller stdin to an installed mod handler",
                ),
                option(
                    "eval",
                    Some('e'),
                    Some("CODE"),
                    "Evaluate Lua code in the running daemon",
                ),
                option("version", Some('V'), None, "Print the CLI version"),
                option("help", Some('h'), None, "Print help"),
            ],
        }],
    }
}

fn checked_cli_flags(args: &[String]) -> Result<CheckedCliFlags, ExitCode> {
    let mut words = vec!["__dispatch".to_owned()];
    words.extend(args.iter().cloned());
    let argv = words.iter().map(String::as_str).collect::<Vec<_>>();
    let report = remuda::cli_parse::parse_passthrough_with_opaque_values(
        &dispatch_cli_spec(),
        &argv,
        &["eval"],
    );
    if !report.ok {
        if report.kind.as_deref() == Some("help") {
            println!("{}", report.text);
        } else {
            eprintln!(
                "{}",
                report
                    .text
                    .replacen("remuda: remuda __dispatch:", "remuda:", 1)
            );
        }
        return Err(ExitCode::from(report.code as u8));
    }
    let help_requested = cli_flag(&report.values, "help");
    if help_requested {
        return Ok(CheckedCliFlags {
            server: "default".into(),
            stdin_enabled: false,
            eval_code: None,
            help_requested,
            args: vec![],
        });
    }
    let server = report
        .values
        .get("server")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("default")
        .to_owned();
    if server.trim().is_empty() {
        return Err(fail_invalid_server_name());
    }
    let stdin_enabled = cli_flag(&report.values, "stdin");
    let mut args = cli_positional_words(&report.values, "ARGS")
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let eval_code = report
        .values
        .get("eval")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let version_requested = cli_flag(&report.values, "version");
    if (eval_code.is_some() || version_requested) && !args.is_empty() {
        return Err(fail(if eval_code.is_some() {
            "remuda: -e accepts one CODE argument; command arguments cannot follow it\nUsage: remuda -e CODE"
        } else {
            "remuda: --version does not accept command arguments\nUsage: remuda --version"
        }));
    }
    if eval_code.is_some() && version_requested {
        return Err(fail(
            "remuda: -e and --version cannot be combined\nUsage: remuda -e CODE | remuda --version",
        ));
    }
    if version_requested {
        args = vec!["--version".into()];
    }
    if let Err(message) = validate_stdin_placement(&args, stdin_enabled, |name| {
        remuda::packages::valid_component(name) && remuda::packages::has_subcommand(name)
    }) {
        return Err(fail(message));
    }
    Ok(CheckedCliFlags {
        server,
        stdin_enabled,
        eval_code,
        help_requested,
        args,
    })
}

fn validate_stdin_placement(
    args: &[String],
    stdin_enabled: bool,
    has_subcommand: impl Fn(&str) -> bool,
) -> Result<(), &'static str> {
    let first_is_mod = args.first().is_some_and(|command| {
        remuda::packages::valid_component(command) && has_subcommand(command)
    });
    if stdin_enabled && !first_is_mod {
        return Err("--stdin is only valid before an installed mod command");
    }
    if !stdin_enabled && first_is_mod {
        let options = args.iter().skip(1).take_while(|arg| *arg != "--");
        if options.into_iter().any(|arg| arg == "--stdin") {
            return Err("usage: remuda --stdin MOD [ARGS…] (put --stdin before the mod command)");
        }
    }
    Ok(())
}

/// Run `f`, starting the named daemon first if nothing is listening yet.
fn with_daemon(server: &str, path: &Path, f: impl Fn(&Path) -> ExitCode) -> ExitCode {
    match ensure_daemon(server, path) {
        Ok(()) => f(path),
        Err(e) => fail(e),
    }
}

/// Installed extension commands may opt out of starting a daemon. This is
/// useful for periodic, best-effort integrations such as editor status lines.
fn with_extension_daemon(server: &str, path: &Path, f: impl Fn(&Path) -> ExitCode) -> ExitCode {
    if std::env::var_os("REMUDA_NO_AUTOSTART").as_deref() == Some(std::ffi::OsStr::new("1")) {
        with_existing_daemon(server, path, f)
    } else {
        with_daemon(server, path, f)
    }
}

fn with_existing_daemon(server: &str, path: &Path, f: impl Fn(&Path) -> ExitCode) -> ExitCode {
    match remuda_client_core::ipc::require_existing(server, path) {
        Ok(()) => f(path),
        Err(error) => fail(error),
    }
}

/// Connect, or start the daemon when nothing proves one is running. The one
/// place a connect error is worded, so no caller blames a daemon that isn't.
fn ensure_daemon(server: &str, path: &Path) -> Result<(), String> {
    ensure_daemon_with(server, path, start_daemon)
}

fn ensure_daemon_with(
    server: &str,
    path: &Path,
    start: impl FnOnce(&str, &Path) -> Result<(), String>,
) -> Result<(), String> {
    match remuda::connection::ipc::connect(path) {
        Ok(_) => Ok(()),
        Err(error) if remuda::connection::ipc::may_start_daemon(path, &error) => {
            if server == "default"
                && (std::env::var_os("REMUDA_SESSION_ID").is_some()
                    || std::env::var_os("REMUDA_SESSION_CAPABILITY").is_some())
            {
                return Err(format!(
                    "refusing to start the default daemon from inside a session (socket {})\nNext: run remuda from a terminal outside the session, or pass -s NAME for a private daemon",
                    path.display(),
                ));
            }
            start(server, path)
        }
        // A path the transport cannot even name proves nothing about a daemon.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => Err(error.to_string()),
        Err(error) => Err(format!(
            "cannot connect to remuda daemon at {}: {error}; refusing to start a second daemon",
            path.display()
        )),
    }
}

/// Run an installed mod's entry file in the daemon's image. Resolves through
/// the same resolver as the `remuda.exec()` Lua binding, so there is one list.
fn exec_command(path: &Path, name: &str) -> ExitCode {
    match remuda::packages::resolve(name) {
        Err(error) => fail(error),
        Ok(None) => fail(format!("no such package: {name}")),
        // Through the image's loader, not the entry as a plain chunk: that
        // discarded a lifecycle mod's declaration, so it never activated (#98).
        // The wrapper gets its own chunk name; the mod's frames keep theirs.
        Ok(Some(_)) => {
            let code = format!("remuda.exec({})", remuda::mcp::lua_string(name));
            if let Err(error) = remuda::script::run_source(path, "=remuda exec", &code) {
                return fail_exec(error);
            }
            wait_for_module_ready(path, name)
        }
    }
}

/// Declaration mistakes are user-facing exec failures, not useful Lua
/// tracebacks. Keep their messages stable and single-line at the CLI boundary.
fn fail_exec(error: String) -> ExitCode {
    const CLEAN_DECLARATION_ERRORS: [&str; 2] = [
        "module timeout_ms must be an integer from 1 through 240000",
        "module timeout_ms requires a ready function",
    ];
    if let Some(message) = CLEAN_DECLARATION_ERRORS
        .iter()
        .find(|message| error.contains(**message))
    {
        eprintln!("{message}");
        ExitCode::FAILURE
    } else {
        fail(error)
    }
}

fn wait_for_module_ready(path: &Path, name: &str) -> ExitCode {
    let source = format!(
        "return remuda.json.encode(remuda._module_readiness({}))",
        remuda::mcp::lua_string(name)
    );
    let mut deadline = None;
    loop {
        let checked_at = Instant::now();
        let output = match remuda::script::eval_source(path, "=remuda exec readiness", &source) {
            Ok(output) => output,
            Err(error) => return fail(error),
        };
        let json = output
            .trim_end_matches('\n')
            .rsplit('\n')
            .next()
            .unwrap_or_default();
        let result: serde_json::Value = match serde_json::from_str(json) {
            Ok(result) => result,
            Err(error) => {
                return fail(format!(
                    "remuda exec readiness probe returned invalid data ({error}): {output}"
                ));
            }
        };
        match result.get("status").and_then(serde_json::Value::as_str) {
            Some("ready") => return ExitCode::SUCCESS,
            Some("failed") => {
                let message = result
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("readiness callback failed");
                eprintln!("mod {name} failed to become ready: {message}");
                return ExitCode::FAILURE;
            }
            Some("pending") => {
                let timeout_ms = match result.get("timeout_ms").and_then(serde_json::Value::as_u64)
                {
                    Some(timeout_ms @ 1..=240_000) => timeout_ms,
                    _ => return fail("module readiness returned an invalid timeout_ms"),
                };
                let wait_until =
                    *deadline.get_or_insert_with(|| checked_at + Duration::from_millis(timeout_ms));
                let now = Instant::now();
                if now >= wait_until {
                    eprintln!(
                        "mod {name} did not become ready within {}s",
                        timeout_ms as f64 / 1000.0
                    );
                    return ExitCode::from(124);
                }
                thread::sleep(Duration::from_millis(250).min(wait_until - now));
            }
            _ => return fail("module readiness returned an unknown status"),
        }
    }
}

/// Dispatch a manifest-declared mod command. The launch form may select an
/// agent and/or skip the screen; other arguments belong to the Lua mod.
fn extension_command(
    server: &str,
    path: &Path,
    command: &str,
    args: &[&str],
    stdin_enabled: bool,
) -> ExitCode {
    let package = match remuda::packages::subcommand(command) {
        Ok(Some(package)) => package,
        Ok(None) => return fail(format!("no installed mod provides command {command}")),
        Err(error) => return fail(error),
    };
    let spec = extension_cli_spec(command);
    let words = std::iter::once(command)
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let report = remuda::cli_parse::parse_passthrough(&spec, &words);
    if !report.ok {
        eprintln!("{}", report.text);
        return ExitCode::from(report.code as u8);
    }
    let values = report.values;
    let body_args = cli_positional_words(&values, "ARGS");
    let launch = if body_args.is_empty() && !cli_flag(&values, "help") {
        Some((
            cli_flag(&values, "headless"),
            values.get("agent").and_then(serde_json::Value::as_str),
        ))
    } else {
        None
    };
    if stdin_enabled && launch.is_some() {
        return fail("--stdin requires a mod command handler, not a mod launch");
    }
    if let Some((headless, agent)) = launch {
        return with_extension_daemon(server, path, |path| {
            if let Some(agent) = agent {
                let code = format!(
                    "remuda._mod_launch_options = remuda._mod_launch_options or {{}}; remuda._mod_launch_options[{}] = {{agent = {}}}",
                    serde_json::to_string(command).expect("command serializes"),
                    serde_json::to_string(agent).expect("agent serializes")
                );
                if eval_once(path, &code) != ExitCode::SUCCESS {
                    return ExitCode::FAILURE;
                }
            }
            let started = exec_command(path, &package);
            if started != ExitCode::SUCCESS
                || headless
                || !std::io::stdin().is_terminal()
                || !std::io::stdout().is_terminal()
            {
                return started;
            }
            match remuda::tui::run(path, server, None) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("tui: {error}")),
            }
        });
    }
    let arguments = args
        .iter()
        .map(|argument| serde_json::to_string(argument).expect("argument serializes"))
        .collect::<Vec<_>>()
        .join(", ");
    let env = caller_env(std::env::vars());
    let stdin_opted_in = stdin_enabled
        || args
            .iter()
            .take_while(|argument| **argument != "--")
            .any(|argument| *argument == "-");
    let stdin = if stdin_opted_in {
        const MAX_CALLER_STDIN: usize = 1024 * 1024;
        let mut bytes = Vec::new();
        if let Err(error) = std::io::stdin()
            .take((MAX_CALLER_STDIN + 1) as u64)
            .read_to_end(&mut bytes)
        {
            return fail(format!("read extension command stdin: {error}"));
        }
        if bytes.len() > MAX_CALLER_STDIN {
            return fail("stdin exceeds 1 MiB limit");
        }
        Some(bytes)
    } else {
        None
    };
    let stdin_field = stdin.map_or_else(String::new, |value| {
        format!(", stdin = {}", lua_bytes_literal(&value))
    });
    let code = format!(
        "return remuda._dispatch_extension_command({}, {{{arguments}}}, {{env = {{{env}}}{stdin_field}}})",
        serde_json::to_string(command).expect("command serializes")
    );
    with_extension_daemon(server, path, |path| {
        match load_extension_command(path, command, &package) {
            Ok(()) => eval_mod_command_once(path, &code),
            Err(failed) => failed,
        }
    })
}

fn extension_cli_spec(command: &str) -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, OptionSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: command.into(),
            about: format!("Run or call the installed {command} mod command"),
            usage: Some(format!("{command} [--agent AGENT] [--headless] [ARGS…]")),
            args: vec![ArgSpec {
                name: "ARGS".into(),
                help: "Arguments passed to the mod handler".into(),
                multiple: true,
                required: false,
            }],
            next: format!("remuda {command} [--agent AGENT] [--headless]"),
            options: vec![
                OptionSpec {
                    long: "help".into(),
                    short: Some('h'),
                    value: None,
                    help: "Show the installed mod's help".into(),
                    global: false,
                    required: false,
                    repeat_policy: Default::default(),
                },
                OptionSpec {
                    long: "headless".into(),
                    short: None,
                    value: None,
                    help: "Start the mod without entering the TUI".into(),
                    global: false,
                    required: false,
                    repeat_policy: Default::default(),
                },
                OptionSpec {
                    long: "agent".into(),
                    short: None,
                    value: Some("AGENT".into()),
                    help: "Start the mod for this agent".into(),
                    global: false,
                    required: false,
                    repeat_policy: Default::default(),
                },
            ],
        }],
    }
}

/// Load the mod behind a command on its first use, and say so: loading runs
/// the mod's `start` (#394). The policy is Lua's `_load_extension_command`.
fn load_extension_command(path: &Path, command: &str, package: &str) -> Result<(), ExitCode> {
    use remuda::text::strip_terminal_controls;
    // ponytail: one extra local round trip per mod subcommand, so the notice
    // can reach the caller's stderr; fold it into the dispatch reply if that
    // ever shows up in timings.
    let load = format!(
        "return remuda._load_extension_command({}, {}, {})",
        serde_json::to_string(command).expect("command serializes"),
        serde_json::to_string(package).expect("mod name serializes"),
        std::env::var("REMUDA_RELOAD_SOURCE").as_deref() == Ok("1")
    );
    match remuda::script::eval_source(path, "=remuda mod command", &load) {
        Ok(loaded) => {
            if loaded.trim_end() == "true" {
                eprintln!("remuda: started mod {}", strip_terminal_controls(package));
            }
            Ok(())
        }
        // The failure names the mod and quotes its own error text.
        Err(error) => Err(match remuda::image::typed_failure_message(&error) {
            Some((code, text)) => {
                for line in text.lines() {
                    eprintln!("{}", strip_terminal_controls(line));
                }
                ExitCode::from(code)
            }
            None => fail(error),
        }),
    }
}

/// Encode arbitrary bytes as a quoted Lua string with fixed-width decimal
/// escapes, preserving NUL and non-UTF-8 input exactly.
fn lua_bytes_literal(bytes: &[u8]) -> String {
    let mut literal = String::with_capacity(bytes.len() * 4 + 2);
    literal.push('"');
    for byte in bytes {
        literal.push_str(&format!("\\{byte:03}"));
    }
    literal.push('"');
    literal
}

/// The caller's `REMUDA_*` variables as Lua table fields. The handler runs in
/// the daemon, whose own environment is not the caller's (#95).
fn caller_env(vars: impl Iterator<Item = (String, String)>) -> String {
    vars.filter(|(name, _)| name.starts_with("REMUDA_"))
        .map(|(name, value)| {
            format!(
                "[{}] = {}",
                serde_json::to_string(&name).expect("name serializes"),
                serde_json::to_string(&value).expect("value serializes")
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Removes the Windows temp startup log once `start_daemon` returns.
#[cfg(windows)]
struct StartupLogCleanup(std::path::PathBuf);

#[cfg(windows)]
impl Drop for StartupLogCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn echo_socket_lock_wait(stderr_path: &Path, offset: &mut usize, announced: &mut bool) {
    if *announced {
        return;
    }
    let Ok(bytes) = fs::read(stderr_path) else {
        return;
    };
    let Some(tail) = bytes.get(*offset..) else {
        return;
    };
    *offset = bytes.len();
    let Some(start) = tail
        .windows(b"waiting for the socket lock".len())
        .position(|window| window == b"waiting for the socket lock")
    else {
        return;
    };
    let begin = tail[..start]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let end = tail[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(tail.len(), |index| start + index);
    eprintln!("{}", String::from_utf8_lossy(&tail[begin..end]).trim());
    *announced = true;
}

fn daemon_start_error(path: &Path, stderr_path: &Path, offset: u64, separator: &str) -> String {
    let said = fs::read(stderr_path)
        .ok()
        .and_then(|bytes| bytes.get(offset as usize..).map(<[u8]>::to_vec))
        .map(|bytes| String::from_utf8_lossy(&bytes).replace(separator, ""))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "it printed nothing".into());
    format!("daemon did not come up at {} — {said}", path.display())
}

/// Report live sessions separately from registrations whose host could not
/// be reached. An unavailable session stays visible for inspection.
fn report_started_daemon(server: &str, path: &Path) {
    let Ok(Response::Sessions(sessions)) = remuda::connection::local::request(path, &Request::List)
    else {
        eprintln!("remuda: started a daemon for {server:?}; could not verify session state");
        return;
    };
    let mut running = Vec::new();
    let mut unavailable = std::collections::BTreeSet::new();
    for session in sessions {
        if session.unavailable {
            unavailable.insert(session.name);
        } else if session.alive {
            running.push(session.name);
        }
    }
    let inventory = remuda::connection::local::request(path, &Request::SessionHostReservations);
    match inventory {
        Ok(Response::Value(names)) => {
            if let Ok(names) = serde_json::from_str::<Vec<String>>(&names) {
                unavailable.extend(names.into_iter().filter(|name| !running.contains(name)));
            }
        }
        // A daemon from an earlier build may not recognize this request.
        Ok(Response::Error(error)) if error.contains("session host") => {
            eprintln!("remuda: could not verify session host inventory: {error}");
        }
        _ => {}
    }
    eprint!("remuda: started a daemon for {server:?}: none was running");
    if !running.is_empty() {
        eprintln!(
            "; it found {} host-backed session(s) still running: {} (in-process sessions of an earlier daemon, if any, are gone)",
            running.len(),
            running.join(", ")
        );
    } else if unavailable.is_empty() {
        eprintln!(" (sessions of an earlier daemon, if any, are gone)");
    } else {
        eprintln!();
    }
    if !unavailable.is_empty() {
        eprintln!(
            "remuda: session host status unverified; names remain reserved: {}",
            unavailable.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
}

#[cfg(unix)]
#[path = "remuda/rollout_cli.rs"]
mod rollout_cli;

fn daemon_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    match args {
        #[cfg(unix)]
        ["rollout", options @ ..] => rollout_cli::run(options),
        ["-h" | "--help" | "help"] => {
            println!("Usage: remuda [-s SERVER] daemon [start|install|upgrade|prepare|apply|apply-node|apply-butler|auto-prepare|rollout]\nStart the installed daemon explicitly. Combined legacy installs also support the foreground daemon without a subcommand.");
            ExitCode::SUCCESS
        }
        ["start", "-h" | "--help" | "help"] => {
            println!("Usage: remuda [-s SERVER] daemon start\nStart the installed daemon for the selected profile. See `remuda doctor` for status.");
            ExitCode::SUCCESS
        }
        ["prepare", options @ ..] => prepare_daemon(options),
        ["auto-prepare", options @ ..] => auto_prepare(options),
        [verb @ ("apply" | "apply-node"), candidate] => {
            apply_prepared_node(server, path, candidate, verb == &"apply", false)
        }
        [verb @ ("apply" | "apply-node"), candidate, "--when-idle"] => {
            apply_prepared_node(server, path, candidate, verb == &"apply", true)
        }
        ["apply-butler", candidate] => apply_prepared_butler(server, path, candidate),
        [verb @ ("install" | "upgrade"), options @ ..] => run_daemon_install(path, verb, options),
        ["start"] => match ensure_daemon_with(server, path, |server, path| {
            let cli = std::env::current_exe().map_err(|error| error.to_string())?;
            let executable = match remuda_client_core::node_installation::companion(&cli)
                .map_err(|error| format!("cannot inspect installed daemon: {error}"))?
            {
                Some(executable) => executable,
                None if !remuda_client_core::node_installation::explicit_start_required(&cli) => cli,
                None => return Err("no remuda-daemon executable beside the CLI; run `remuda daemon install`".into()),
            };
            start_daemon_binary(server, path, executable)
        }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(error),
        },
        [] if dist::cli_only() => fail(
            "this is a CLI-only installation; use `remuda daemon install` and `remuda daemon start`",
        ),
        [] => match daemon::serve_with_runtime(path, &daemon::runtime_dir()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => fail(error),
            Err(error) => fail(format!("daemon: {error}")),
        },
        _ => fail("Usage: remuda [-s SERVER] daemon [start|install|upgrade|prepare|apply|apply-node|apply-butler|auto-prepare|rollout]"),
    }
}

fn apply_prepared_node(
    server: &str,
    path: &Path,
    candidate: &str,
    include_butler: bool,
    when_idle: bool,
) -> ExitCode {
    if matches!(candidate, "-h" | "--help" | "help") {
        println!("Usage: remuda daemon apply CANDIDATE_ID [--when-idle]
Apply the prepared daemon and its Butler candidate, when present. Use apply-node for the daemon alone.
--when-idle requires guarded handover support in the running daemon and defers if work is still in flight.");
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    {
        let _ = (server, path, include_butler, when_idle);
        fail("prepared Node activation is available on Unix; Windows supports preparation only")
    }
    #[cfg(unix)]
    with_existing_daemon(server, path, |path| {
        use remuda::reload::upgrade::Admission;
        let admission = if when_idle {
            Admission::WhenIdle
        } else {
            Admission::Manual
        };
        match dist::candidate::activate::apply(path, candidate, include_butler, admission) {
            Ok(report) => {
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(error),
        }
    })
}

fn apply_prepared_butler(server: &str, path: &Path, candidate: &str) -> ExitCode {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return fail("the prepared Butler can be applied in place on macOS and Linux");
    }
    if matches!(candidate, "-h" | "--help" | "help") {
        println!("Usage: remuda daemon apply-butler CANDIDATE_ID");
        return ExitCode::SUCCESS;
    }
    let code = format!(
        "return remuda._apply_prepared_butler({})",
        remuda::mcp::lua_string(candidate)
    );
    let request = Request::Eval { code, name: None };
    with_existing_daemon(
        server,
        path,
        |path| match remuda::connection::local::request(path, &request) {
            Ok(Response::Value(version)) => {
                println!("Butler running {version}");
                ExitCode::SUCCESS
            }
            Ok(Response::Error(error)) => fail(error),
            response => fail(format!("Butler update result unverified: {response:?}")),
        },
    )
}

fn auto_prepare(args: &[&str]) -> ExitCode {
    use dist::prepare_schedule;
    match args {
        ["on" | "off"] => {
            if let Err(error) = prepare_schedule::configure(args == ["on"]) {
                return fail(error);
            }
        }
        [] | ["status"] => {}
        _ => return fail("Usage: remuda daemon auto-prepare [on|off|status]"),
    }
    match prepare_schedule::status() {
        Ok(status) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&status).expect("serialize prepare status")
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn prepare_daemon(args: &[&str]) -> ExitCode {
    const USAGE: &str = "Usage: remuda daemon prepare [VERSION] [--butler VERSION]";
    let (node, butler) = match args {
        ["-h" | "--help" | "help"] => {
            println!("{USAGE}\nPrepare verified Node and eligible Butler releases outside their installed locations.");
            return ExitCode::SUCCESS;
        }
        [] => (None, None),
        ["--butler", butler] => (None, Some(*butler)),
        [node] if !node.starts_with('-') => (Some(*node), None),
        [node, "--butler", butler] if !node.starts_with('-') => (Some(*node), Some(*butler)),
        _ => return fail(USAGE),
    };
    match dist::candidate::prepare_node(node, butler) {
        Ok(candidate) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&candidate).expect("serialize candidate")
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn daemon_binary_for_cli() -> Result<PathBuf, String> {
    let cli =
        std::env::current_exe().map_err(|error| format!("cannot find own binary: {error}"))?;
    remuda_client_core::node_installation::companion_or_legacy(cli)
        .map_err(|error| format!("cannot inspect installed daemon: {error}"))
}

fn start_daemon(server: &str, path: &Path) -> Result<(), String> {
    let cli =
        std::env::current_exe().map_err(|error| format!("cannot find own binary: {error}"))?;
    if remuda_client_core::node_installation::explicit_start_required(&cli) {
        return Err(format!(
            "no daemon running for {server:?}; start the node with `remuda -s {server} daemon start`"
        ));
    }
    let executable = remuda_client_core::node_installation::companion_or_legacy(cli)
        .map_err(|error| format!("cannot inspect installed daemon: {error}"))?;
    start_daemon_binary(server, path, executable)
}

/// Start the selected daemon and wait for a successful socket connection.
fn start_daemon_binary(server: &str, path: &Path, exe: PathBuf) -> Result<(), String> {
    daemon::prepare_socket_path(path, Some(&daemon::runtime_dir()))
        .map_err(|e| format!("cannot prepare daemon socket directory: {e}"))?;
    // Keep stderr in a file beside the socket. The daemon outlives this client,
    // so a pipe reader would be dropped on successful startup and a later
    // diagnostic could kill the daemon with SIGPIPE. The file also preserves
    // startup errors for the failure message below.
    #[cfg(unix)]
    let stderr_path = path.with_extension("log");
    #[cfg(windows)]
    let stderr_path =
        std::env::temp_dir().join(format!("remuda-daemon-startup-{}.log", std::process::id()));
    if let Some(parent) = stderr_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create daemon log directory {}: {e}",
                parent.display()
            )
        })?;
    }
    // Append, so the previous daemon's post-mortem survives this start; rotate
    // once past 1 MiB so it cannot grow forever.
    #[cfg(unix)]
    let stderr_file = open_unix_daemon_log(&stderr_path);
    #[cfg(windows)]
    let stderr_file = fs::File::create(&stderr_path);
    let stderr_file = stderr_file
        .map_err(|e| format!("cannot create daemon log {}: {e}", stderr_path.display()))?;
    // Where this run's output starts, for the failure message below.
    let offset = stderr_file.metadata().map_or(0, |m| m.len());
    let mut separator = stderr_file.try_clone().ok();
    #[cfg(windows)]
    let _log_cleanup = StartupLogCleanup(stderr_path.clone());
    // std spawns with bInheritHandles=TRUE, so the daemon would inherit every
    // inheritable handle we hold — including our own stdout/stderr pipe ends,
    // keeping a caller that captures our output waiting on the daemon's life
    // instead of ours. Our std handles don't need to be inheritable: std's
    // Stdio::inherit passes an inheritable duplicate, not the handle itself.
    // Best effort, so errors (e.g. no std handle) are ignored. Issue #111.
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: both calls take plain values; an invalid handle only
            // makes SetHandleInformation fail.
            unsafe { SetHandleInformation(GetStdHandle(id), HANDLE_FLAG_INHERIT, 0) };
        }
    }
    let mut command = std::process::Command::new(exe);
    command
        .args(["-s", server, "daemon"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_file));
    // Its own session, as tmux's daemon(3) does: otherwise the daemon stays in
    // this CLI's process group and terminal session, and a hangup (an SSH
    // disconnect) SIGHUPs it along with the shell. See issue #106.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid() is async-signal-safe; the child is a fresh fork, so
        // it is never already a process-group leader and cannot fail.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    daemon::own_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start daemon: {e}"))?;
    // Written after spawn so it names the daemon's pid; the failure read below
    // drops it, since it may land after the daemon's own first lines.
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let separator_line = format!(
        "--- remuda daemon start pid {} at unix time {since_epoch} (UTC) ---",
        child.id()
    );
    if let Some(log) = separator.as_mut() {
        let _ = writeln!(log, "{separator_line}");
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut observed_log_bytes = offset as usize;
    let mut announced_lock_wait = false;
    while std::time::Instant::now() < deadline {
        echo_socket_lock_wait(
            &stderr_path,
            &mut observed_log_bytes,
            &mut announced_lock_wait,
        );
        if remuda::connection::ipc::connect(path).is_ok() {
            // "remuda should always come up in daemon mode" — it already did.
            // What was missing was the line saying so.
            report_started_daemon(server, path);
            return Ok(());
        }
        // If it has already exited, waiting out the deadline only delays the
        // real message.
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let _ = child.kill();
    let _ = child.wait();
    Err(daemon_start_error(
        path,
        &stderr_path,
        offset,
        &separator_line,
    ))
}

#[cfg(unix)]
fn open_unix_daemon_log(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if fs::metadata(path).is_ok_and(|m| m.len() > 1_048_576) {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// The three-line list a person reads; also what `remuda ls` was inlining
/// before `main` grew past clippy's line budget with `close` added.
fn list_sessions(path: &Path, json: bool) -> ExitCode {
    match remuda::connection::local::request(path, &Request::List) {
        Ok(Response::Sessions(sessions)) if json => match sessions_json(&sessions) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("ls: {error}")),
        },
        Ok(Response::Sessions(sessions)) if sessions.is_empty() => {
            println!("no sessions");
            ExitCode::SUCCESS
        }
        Ok(Response::Sessions(sessions)) => {
            for session in &sessions {
                println!("{}", session_line(session));
            }
            ExitCode::SUCCESS
        }
        other => fail(describe(other)),
    }
}

/// The wire objects unchanged: no wrapper, projection, reordering or ANSI.
fn sessions_json(sessions: &[SessionSummary]) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(sessions)
}

fn session_line(session: &SessionSummary) -> String {
    let state = if session.unavailable {
        "unreachable"
    } else if session.alive {
        "live"
    } else {
        "dead"
    };
    let held = if session.attached { "attached" } else { "" };
    format!(
        "{:<20} {:>4}x{:<4} {:<5} idle {:<5} {held}",
        session.name,
        session.size.cols(),
        session.size.rows(),
        state,
        format!("{}s", session.idle.as_secs()),
    )
}

fn resize_session(path: &Path, name: &str, cols: &str, rows: &str) -> ExitCode {
    use remuda_core::Size;
    let parsed = cols
        .parse::<u16>()
        .ok()
        .zip(rows.parse::<u16>().ok())
        .filter(|(cols, rows)| {
            (Size::MIN_RESIZE_COLS..=Size::MAX_RESIZE_COLS).contains(cols)
                && (Size::MIN_ROWS..=Size::MAX_RESIZE_ROWS).contains(rows)
        });
    let Some((cols, rows)) = parsed else {
        eprintln!(
            "resize dimensions must be integers: cols {}..{}, rows {}..{}",
            Size::MIN_RESIZE_COLS,
            Size::MAX_RESIZE_COLS,
            Size::MIN_ROWS,
            Size::MAX_RESIZE_ROWS
        );
        return ExitCode::from(2);
    };
    let size = if cols < Size::MIN_COLS {
        Size::for_pane(cols, rows)
    } else {
        Size::new(cols, rows)
    };
    let request = Request::Resize {
        name: name.to_string(),
        size,
    };
    match remuda::connection::local::request(path, &request) {
        Ok(Response::Ok) => ExitCode::SUCCESS,
        Ok(Response::Error(error)) => fail(error),
        other => fail(format!("resize failed: {}", describe(other))),
    }
}

fn resize_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match resize_cli_parse(args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = values
        .get("NAME")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let cols = values
        .get("COLS")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let rows = values
        .get("ROWS")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    with_existing_daemon(server, path, |path| resize_session(path, name, cols, rows))
}

fn resize_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "resize".into(),
            about: "Resize one session".into(),
            usage: None,
            args: ["NAME", "COLS", "ROWS"]
                .into_iter()
                .map(|name| ArgSpec {
                    name: name.into(),
                    help: format!("Session {name}"),
                    multiple: false,
                    required: true,
                })
                .collect(),
            next: "remuda resize NAME 80 24".into(),
            options: vec![],
        }],
    }
}

fn resize_cli_parse(args: &[&str]) -> Result<serde_json::Map<String, serde_json::Value>, ExitCode> {
    use remuda_core::Size;
    let values = parse_top_level_cli(&resize_cli_spec(), "resize", args)?;
    let cols = values
        .get("COLS")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<u16>().ok());
    let rows = values
        .get("ROWS")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<u16>().ok());
    if !cols.is_some_and(|cols| (Size::MIN_RESIZE_COLS..=Size::MAX_RESIZE_COLS).contains(&cols))
        || !rows.is_some_and(|rows| (Size::MIN_ROWS..=Size::MAX_RESIZE_ROWS).contains(&rows))
    {
        return Err(resize_dimensions_usage_error());
    }
    Ok(values)
}

fn resize_dimensions_usage_error() -> ExitCode {
    use remuda_core::Size;
    eprintln!(
        "resize dimensions must be integers: cols {}..{}, rows {}..{}\nFix: use integer dimensions within those ranges.\nUsage: remuda resize NAME COLS ROWS\nNext: remuda resize NAME 80 24",
        Size::MIN_RESIZE_COLS,
        Size::MAX_RESIZE_COLS,
        Size::MIN_ROWS,
        Size::MAX_RESIZE_ROWS
    );
    ExitCode::from(2)
}

fn resize_cli_preflight(argv: &[&str]) -> Option<ExitCode> {
    (argv.first() == Some(&"resize"))
        .then(|| resize_cli_parse(&argv[1..]).err())
        .flatten()
}

/// Evaluate one chunk in the daemon's image and print what it came to. Nothing
/// is printed when it returned nothing, so `-e "x = 1"` is silent.
fn eval_once(path: &Path, code: &str) -> ExitCode {
    eval_request(path, code, None, false)
}

fn eval_mod_command_once(path: &Path, code: &str) -> ExitCode {
    eval_request(path, code, Some("=remuda mod command"), true)
}

fn eval_request(path: &Path, code: &str, name: Option<&str>, mod_command: bool) -> ExitCode {
    match remuda::connection::local::request_with_secret_prompts(
        path,
        &Request::Eval {
            code: code.to_string(),
            name: name.map(str::to_string),
        },
    ) {
        Ok(Response::Value(value)) => {
            if !value.is_empty() {
                println!("{value}");
            }
            ExitCode::SUCCESS
        }
        Ok(Response::CommandResult {
            exit_code,
            stdout_base64,
            stderr_base64,
        }) => {
            use std::io::Write;
            let (Ok(stdout), Ok(stderr)) = (
                remuda::cluster::identity::encoding::decode_base64(&stdout_base64),
                remuda::cluster::identity::encoding::decode_base64(&stderr_base64),
            ) else {
                return fail("invalid deferred command output encoding");
            };
            let mut out = std::io::stdout().lock();
            let mut err = std::io::stderr().lock();
            if out.write_all(&stdout).is_err() || err.write_all(&stderr).is_err() {
                return fail("could not write deferred command output");
            }
            ExitCode::from(exit_code)
        }
        other => {
            let message = describe(other);
            if mod_command {
                fail_mod_command(&message)
            } else {
                fail(message)
            }
        }
    }
}

fn fail_mod_command(message: &str) -> ExitCode {
    use remuda::text::strip_terminal_controls;

    let clean_lines = |text: &str| {
        text.lines()
            .map(|line| strip_terminal_controls(line).into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some((code, text)) = remuda::image::typed_failure_message(message) {
        eprintln!("{}", clean_lines(text));
        return ExitCode::from(code);
    }
    let traceback_start = message.rfind("\nstack traceback:");
    let without_traceback = traceback_start.map_or(message, |offset| &message[..offset]);
    let show_traceback = std::env::var_os("REMUDA_TRACEBACK").is_some_and(|value| value == "1");
    let has_next = without_traceback
        .lines()
        .any(|line| line.starts_with("Next:"));
    let detail = if show_traceback {
        message
    } else {
        without_traceback
    };
    let mut diagnostic = format_failure(&clean_lines(detail));
    if !has_next {
        diagnostic.push_str("\nNext: rerun with REMUDA_TRACEBACK=1 to see the full Lua traceback.");
    }
    eprintln!("{diagnostic}");
    ExitCode::FAILURE
}

/// Render the live registry in the requested documentation format.
fn doc_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match doc_cli_parse(args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let format = values
        .get("format")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("rst");
    let encoded = serde_json::to_string(format).expect("format names are valid strings");
    with_existing_daemon(
        server,
        path,
        |path| match remuda::connection::local::request(
            path,
            &Request::Eval {
                code: format!("return remuda._registry_dump({encoded})"),
                name: None,
            },
        ) {
            Ok(Response::Value(value)) => {
                println!("{value}");
                ExitCode::SUCCESS
            }
            other => fail(describe(other)),
        },
    )
}

fn doc_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{OptionSpec, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "doc".into(),
            about: "Print live Lua documentation".into(),
            usage: None,
            args: vec![],
            next: "remuda doc --help".into(),
            options: vec![OptionSpec {
                long: "format".into(),
                short: None,
                value: Some("FORMAT".into()),
                help: "Output format: rst, markdown, or json".into(),
                global: false,
                required: false,
                repeat_policy: Default::default(),
            }],
        }],
    }
}

fn doc_cli_parse(args: &[&str]) -> Result<serde_json::Map<String, serde_json::Value>, ExitCode> {
    let values = parse_top_level_cli(&doc_cli_spec(), "doc", args)?;
    if let Some(format) = values.get("format").and_then(serde_json::Value::as_str) {
        if !matches!(format, "rst" | "markdown" | "json") {
            return Err(cli_usage_error(
                "doc",
                format!("invalid format '{format}'; choose rst, markdown, or json"),
                "remuda doc [OPTIONS]",
                "remuda doc --help",
            ));
        }
    }
    Ok(values)
}

fn cli_usage_error(
    verb: &str,
    detail: impl std::fmt::Display,
    usage: &str,
    next: &str,
) -> ExitCode {
    eprintln!(
        "remuda: {verb}: {detail}\nFix: run `remuda {verb} --help` for supported syntax.\nUsage: {usage}\nNext: {next}"
    );
    ExitCode::from(2)
}

fn reload_mod_in_daemon(server: &str, path: &Path, name: &str) -> Result<(), String> {
    ensure_daemon(server, path)?;
    match remuda::connection::local::request(
        path,
        &Request::Eval {
            code: format!("return remuda.reload({})", remuda::mcp::lua_string(name)),
            name: None,
        },
    )
    .map_err(|error| error.to_string())?
    {
        Response::Value(_) => Ok(()),
        Response::Error(error) => Err(error),
        other => Err(format!("unexpected reload response: {other:?}")),
    }
}

fn mod_cli_option(long: &str, value: Option<&str>, help: &str) -> remuda::cli_parse::OptionSpec {
    remuda::cli_parse::OptionSpec {
        long: long.into(),
        short: None,
        value: value.map(str::to_owned),
        help: help.into(),
        global: false,
        required: false,
        repeat_policy: Default::default(),
    }
}

fn mod_cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{ArgSpec, Spec, VerbSpec};

    let arg = |name: &str, help: &str, required| ArgSpec {
        name: name.into(),
        help: help.into(),
        multiple: false,
        required,
    };
    let verb = |name: &str, about: &str, next: &str, args, options| VerbSpec {
        name: name.into(),
        about: about.into(),
        usage: None,
        args,
        next: next.into(),
        options,
    };
    Spec {
        name: "remuda mod".into(),
        options: vec![],
        verbs: vec![
            verb(
                "install",
                "Install a Lua mod from a release or GitHub repository",
                "remuda mod list",
                vec![arg("OWNER/REPO", "GitHub repository", true)],
                vec![
                    mod_cli_option(
                        "ref",
                        Some("REF"),
                        "Install this Git ref instead of a release",
                    ),
                    mod_cli_option(
                        "channel",
                        Some("CHANNEL"),
                        "Official Butler release: stable (default) or nightly",
                    ),
                    mod_cli_option("force", None, "Replace an installed mod"),
                    mod_cli_option("reload", None, "Reload the mod in the running daemon"),
                ],
            ),
            verb(
                "list",
                "List installed mods",
                "remuda mod info NAME",
                vec![],
                vec![mod_cli_option(
                    "format",
                    Some("FORMAT"),
                    "Output format: rst, markdown, or json",
                )],
            ),
            verb(
                "info",
                "Show a mod manifest",
                "remuda mod list",
                vec![arg("NAME", "Installed mod name", true)],
                vec![mod_cli_option(
                    "format",
                    Some("FORMAT"),
                    "Output format: rst, markdown, or json",
                )],
            ),
            verb(
                "test",
                "Validate a local mod checkout",
                "remuda mod install OWNER/REPO",
                vec![arg("PATH", "Path to a mod checkout", true)],
                vec![],
            ),
            verb(
                "upgrade",
                "Upgrade installed mods (alias: update)",
                "remuda mod list",
                vec![arg("NAME", "Installed mod name", false)],
                vec![
                    mod_cli_option("all", None, "Upgrade all installed mods"),
                    mod_cli_option(
                        "channel",
                        Some("CHANNEL"),
                        "Switch Butler to stable or nightly",
                    ),
                    mod_cli_option(
                        "reload",
                        None,
                        "Reload the upgraded mod in the running daemon",
                    ),
                ],
            ),
            verb(
                "remove",
                "Remove an installed mod",
                "remuda mod list",
                vec![arg("NAME", "Installed mod name", true)],
                vec![],
            ),
        ],
    }
}

fn mod_cli_parse(
    verb: &str,
    args: &[&str],
) -> Result<serde_json::Map<String, serde_json::Value>, ExitCode> {
    let mut words = Vec::with_capacity(args.len() + 1);
    words.push(verb);
    words.extend_from_slice(args);
    let report = remuda::cli_parse::parse(&mod_cli_spec(), &words);
    if !report.ok {
        if report.kind.as_deref() == Some("help") {
            println!("{}", report.text);
        } else {
            let fix = format!("\nFix: run `remuda mod {verb} --help` for supported syntax.");
            eprintln!(
                "{}",
                report.text.replace("\nUsage:", &format!("{fix}\nUsage:"))
            );
        }
        return Err(ExitCode::from(report.code as u8));
    }
    if let Some(format) = report
        .values
        .get("format")
        .and_then(serde_json::Value::as_str)
    {
        if !matches!(format, "rst" | "markdown" | "json") {
            return Err(mod_cli_usage_error(
                verb,
                format!("invalid format '{format}'; choose rst, markdown, or json"),
            ));
        }
    }
    let has_name = report.values.get("NAME").is_some();
    let update_all = report
        .values
        .get("all")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if verb == "upgrade" && has_name == update_all {
        return Err(mod_cli_usage_error(
            verb,
            "provide exactly one mod NAME or --all",
        ));
    }
    Ok(report.values)
}

fn mod_cli_usage_error(verb: &str, detail: impl std::fmt::Display) -> ExitCode {
    let usage = match verb {
        "install" => "remuda mod install [OPTIONS] OWNER/REPO",
        "list" => "remuda mod list [OPTIONS]",
        "info" => "remuda mod info [OPTIONS] NAME",
        "test" => "remuda mod test PATH",
        "upgrade" => "remuda mod upgrade [OPTIONS] [NAME]",
        "remove" => "remuda mod remove NAME",
        _ => "remuda mod",
    };
    eprintln!(
        "remuda: mod {verb}: {detail}\nFix: run `remuda mod {verb} --help` for supported syntax.\nUsage: {usage}\nNext: remuda mod {verb} --help"
    );
    ExitCode::from(2)
}

fn mod_cli_string<'a>(
    values: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> &'a str {
    values
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

fn mod_cli_flag(values: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    values.get(key).and_then(serde_json::Value::as_bool) == Some(true)
}

fn reload_then_lines<R, L>(reload: R, lines: L) -> Result<Vec<String>, String>
where
    R: FnOnce() -> Result<(), String>,
    L: FnOnce() -> Vec<String>,
{
    reload()?;
    Ok(lines())
}

fn install_reload_lines<R>(
    report: &remuda::packages::InstallReport,
    reload: R,
) -> Result<Vec<String>, String>
where
    R: FnOnce() -> Result<(), String>,
{
    reload_then_lines(reload, || {
        vec![
            format!(
                "installed mod {} {} from {} at {}",
                report.manifest.name, report.manifest.version, report.repository, report.commit
            ),
            format!(
                "reloaded mod {} in the running daemon",
                report.manifest.name
            ),
        ]
    })
    .map_err(|error| {
        format!(
            "installed mod {} {} from {} at {}, but its running copy was not replaced: {error}",
            report.manifest.name, report.manifest.version, report.repository, report.commit
        )
    })
}

fn update_reload_lines<R>(
    report: &remuda::packages::InstallReport,
    reload: R,
) -> Result<Vec<String>, String>
where
    R: FnOnce() -> Result<(), String>,
{
    reload_then_lines(reload, || {
        vec![
            format!(
                "updated mod {} {} from {} at {}",
                report.manifest.name, report.manifest.version, report.repository, report.commit
            ),
            format!(
                "update outcomes: updated [{}]; reloaded [{}]; failed none; not attempted none",
                report.manifest.name, report.manifest.name
            ),
        ]
    })
    .map_err(|error| {
        format!(
            "update outcomes: updated [{}]; reloaded none; failed {}: {}; not attempted none",
            report.manifest.name, report.manifest.name, error
        )
    })
}

fn mod_install_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("install", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let repository = mod_cli_string(&values, "OWNER/REPO");
    let reference = values.get("ref").and_then(serde_json::Value::as_str);
    let force = mod_cli_flag(&values, "force");
    let reload = mod_cli_flag(&values, "reload");
    let channel = values.get("channel").and_then(serde_json::Value::as_str);
    match remuda::packages::install(repository, reference, force, channel) {
        Ok(report) => {
            if reload {
                match install_reload_lines(&report, || {
                    reload_mod_in_daemon(server, path, &report.manifest.name)
                }) {
                    Ok(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                    }
                    Err(error) => return fail(error),
                }
            } else {
                println!(
                    "installed mod {} {} from {} at {}",
                    report.manifest.name, report.manifest.version, report.repository, report.commit
                );
                if report.manifest.lifecycle.is_some() {
                    println!(
                        "use `remuda -e \"remuda.reload('{}')\"` to reload in-process, or restart the daemon",
                        report.manifest.name
                    );
                } else {
                    println!(
                        "legacy mod {} is installed; run it once with `remuda exec {}` or restart the daemon to load updated files",
                        report.manifest.name, report.manifest.name
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn mod_list_command(args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("list", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let format = values
        .get("format")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("rst");
    let manifests = match remuda::packages::manifests() {
        Ok(manifests) => manifests,
        Err(error) => return fail(error),
    };
    match format {
        "json" => {
            let mods: Vec<_> = manifests
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "name": entry.name,
                        "version": entry.version,
                        "api": entry.api,
                        "entry": entry.entry,
                        "command": entry.command,
                        "lifecycle": entry.lifecycle,
                        "source": entry.source,
                        "status": entry.status,
                    })
                })
                .collect();
            println!("{}", serde_json::json!({ "mods": mods }));
        }
        "markdown" => {
            println!("# Remuda mods\n");
            for entry in manifests {
                println!(
                    "## `{}`\n\n- version: `{}`\n- api: `{}`\n- entry: `{}`\n- lifecycle: `{}`\n- source: `{}`\n- status: `{}`\n",
                    entry.name, entry.version, entry.api, entry.entry,
                    entry.lifecycle.as_deref().unwrap_or("legacy"), entry.source, entry.status
                );
            }
        }
        "rst" => {
            println!("Remuda mods\n===========\n");
            for entry in manifests {
                println!(
                    "{}\n{}\n\n* version: ``{}``\n* api: ``{}``\n* entry: ``{}``\n* lifecycle: ``{}``\n* source: ``{}``\n* status: ``{}``\n",
                    entry.name,
                    "-".repeat(entry.name.len()),
                    entry.version,
                    entry.api,
                    entry.entry,
                    entry.lifecycle.as_deref().unwrap_or("legacy"),
                    entry.source,
                    entry.status
                );
            }
        }
        _ => unreachable!(),
    }
    ExitCode::SUCCESS
}

fn mod_info_command(args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("info", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = mod_cli_string(&values, "NAME");
    let format = values
        .get("format")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("rst");
    let manifest = match remuda::packages::manifest(name) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => {
            return fail(format!(
                "mod {name} is not installed. See `remuda mod list`."
            ))
        }
        Err(error) => return fail(error),
    };
    match format {
        "json" => println!(
            "{}",
            serde_json::json!({
                "name": manifest.name,
                "version": manifest.version,
                "api": manifest.api,
                "entry": manifest.entry,
                "command": manifest.command,
                "lifecycle": manifest.lifecycle,
                "source": manifest.source,
                "status": manifest.status,
            })
        ),
        "markdown" => println!(
            "# `{}`\n\n- version: `{}`\n- api: `{}`\n- entry: `{}`\n- lifecycle: `{}`\n- source: `{}`\n- status: `{}`",
            manifest.name, manifest.version, manifest.api, manifest.entry,
            manifest.lifecycle.as_deref().unwrap_or("legacy"), manifest.source, manifest.status
        ),
        "rst" => println!(
            "{}\n{}\n\n* version: ``{}``\n* api: ``{}``\n* entry: ``{}``\n* lifecycle: ``{}``\n* source: ``{}``\n* status: ``{}``",
            manifest.name,
            "-".repeat(manifest.name.len()),
            manifest.version,
            manifest.api,
            manifest.entry,
            manifest.lifecycle.as_deref().unwrap_or("legacy"),
            manifest.source,
            manifest.status
        ),
        _ => unreachable!(),
    }
    ExitCode::SUCCESS
}

fn mod_update_all() -> ExitCode {
    match remuda::packages::update_all() {
        Ok(batch) => {
            for report in &batch.updated {
                println!(
                    "updated mod {} {} from {} at {}",
                    report.manifest.name, report.manifest.version, report.repository, report.commit
                );
            }
            if let Some(failed) = batch.failed {
                println!(
                    "update outcomes: updated [{}]; reloaded none; failed {}: {}; not attempted [{}]",
                    display_names(
                        &batch.updated.iter().map(|report| report.manifest.name.clone()).collect::<Vec<_>>()
                    ),
                    failed.name,
                    failed.error,
                    display_names(&batch.not_attempted)
                );
                fail(format!("update stopped after {} failed", failed.name))
            } else {
                println!(
                    "update outcomes: updated [{}]; reloaded none; failed none; not attempted none",
                    display_names(
                        &batch
                            .updated
                            .iter()
                            .map(|report| report.manifest.name.clone())
                            .collect::<Vec<_>>()
                    )
                );
                println!("use `remuda mod upgrade NAME --reload` to reload in-process, or restart the daemon");
                ExitCode::SUCCESS
            }
        }
        Err(error) => fail(error),
    }
}

fn mod_update_command(server: &str, path: &Path, args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("upgrade", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let all = mod_cli_flag(&values, "all");
    let name = values.get("NAME").and_then(serde_json::Value::as_str);
    let reload = mod_cli_flag(&values, "reload");
    if all && reload {
        let manifests = match remuda::packages::manifests() {
            Ok(manifests) => manifests,
            Err(error) => return fail(error),
        };
        let not_attempted = all_reload_not_attempted_names(&manifests);
        println!(
            "batch reload preflight: updated none; reloaded none; failed none; not attempted [{}]",
            display_names(&not_attempted)
        );
        return fail(
            "`remuda mod upgrade --all --reload` is disabled; update and reload mods individually",
        );
    }
    let channel = values.get("channel").and_then(serde_json::Value::as_str);
    if all && channel.is_some() {
        return mod_cli_usage_error("upgrade", "--channel requires a single mod NAME");
    }
    if all {
        return mod_update_all();
    }
    let name = name.expect("validated single mod name");
    let result = if reload {
        match remuda::packages::manifest(name) {
            Ok(Some(manifest)) if manifest.lifecycle.is_some() => {
                remuda::packages::update_from_channel(name, channel, true)
            }
            Ok(Some(_)) => {
                return fail(format!(
                    "update outcomes: updated none; reloaded none; failed none; not attempted [{}]: legacy mods cannot be reloaded in-process",
                    name
                ));
            }
            Ok(None) => {
                return fail(format!(
                    "mod {name} is not installed. See `remuda mod list`."
                ))
            }
            Err(error) => return fail(error),
        }
    } else {
        remuda::packages::update_from_channel(name, channel, false)
    };
    match result {
        Ok(report) => {
            if reload {
                match update_reload_lines(
                    &report,
                    || reload_mod_in_daemon(server, path, &report.manifest.name),
                ) {
                    Ok(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(error) => fail(error),
                }
            } else {
                println!(
                    "updated mod {} {} from {} at {}",
                    report.manifest.name, report.manifest.version, report.repository, report.commit
                );
                println!(
                    "update outcomes: updated [{}]; reloaded none; failed none; not attempted none",
                    report.manifest.name
                );
                println!("use `remuda mod upgrade NAME --reload` to reload in-process, or restart the daemon");
                ExitCode::SUCCESS
            }
        }
        Err(error) if reload => fail(format!(
            "update outcomes: updated none; reloaded none; failed {name}: {error}; not attempted none"
        )),
        Err(error) => fail(error),
    }
}

fn all_reload_not_attempted_names(manifests: &[remuda::packages::Manifest]) -> Vec<String> {
    manifests
        .iter()
        .map(|manifest| manifest.name.clone())
        .collect()
}

fn display_names(names: &[String]) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

fn mod_remove_command(args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("remove", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let name = mod_cli_string(&values, "NAME");
    match remuda::packages::remove(name) {
        Ok(report) => {
            println!(
                "removed mod {} from {}",
                report.manifest.name,
                report.path.display()
            );
            println!(
                "a running daemon keeps its loaded Lua definitions until restart; no session was stopped"
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

#[cfg(test)]
mod mod_update_tests {
    use super::all_reload_not_attempted_names;
    use remuda::packages::Manifest;

    #[test]
    fn batch_reload_policy_leaves_mixed_lifecycle_and_legacy_mods_unattempted() {
        let manifests = vec![
            Manifest {
                name: "managed".into(),
                version: "1".into(),
                api: "remuda-lua-v1".into(),
                entry: "init.lua".into(),
                command: None,
                lifecycle: Some("remuda-module-v1".into()),
                source: "disk".into(),
                status: "installed".into(),
            },
            Manifest {
                name: "legacy".into(),
                version: "1".into(),
                api: "remuda-lua-v1".into(),
                entry: "init.lua".into(),
                command: None,
                lifecycle: None,
                source: "disk".into(),
                status: "installed".into(),
            },
        ];
        assert_eq!(
            all_reload_not_attempted_names(&manifests),
            vec!["managed", "legacy"]
        );
    }
}

#[cfg(test)]
mod cluster_call_tests {
    use super::{
        cluster_usage, parse_cluster_command, sanitize_peer_response, CallAction, ClusterCommand,
    };
    use remuda_core::protocol::{Response, StyledRun};
    use remuda_core::session::agent::{Color, Cursor, Size};
    use remuda_core::session::registry::SessionSummary;
    use std::time::Duration;

    #[test]
    fn cluster_call_accepts_optional_address_and_support() {
        assert_eq!(
            parse_cluster_command(&["call", "node-abc", "list"]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: None,
                action: CallAction::List,
                json: false,
            },
            "a registry-endpoint call parses without --addr"
        );
        assert_eq!(
            parse_cluster_command(&[
                "call",
                "node-abc",
                "list",
                "--addr",
                "127.0.0.1:9",
                "--json"
            ]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: Some("127.0.0.1:9".parse().unwrap()),
                action: CallAction::List,
                json: true,
            }
        );
        assert_eq!(
            parse_cluster_command(&["call", "node-abc", "list", "--addr=127.0.0.1:9"]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: Some("127.0.0.1:9".parse().unwrap()),
                action: CallAction::List,
                json: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&["call", "node-abc", "capture", "build", "--addr", "[::1]:9"]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: Some("[::1]:9".parse().unwrap()),
                action: CallAction::Capture("build".into()),
                json: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&["call", "node-abc", "support"]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: None,
                action: CallAction::Support,
                json: false,
            }
        );
        assert_eq!(
            parse_cluster_command(&["call", "node-abc", "support", "--json"]),
            ClusterCommand::Call {
                target: "node-abc".into(),
                address: None,
                action: CallAction::Support,
                json: true,
            }
        );
        for args in [
            vec!["call", "node-abc", "input", "build"],
            vec!["call", "node-abc", "capture"],
            vec!["call", "node-abc", "support", "build"],
            vec!["call", "node-abc", "list", "--addr", "invalid"],
            vec![
                "call",
                "node-abc",
                "list",
                "--addr",
                "127.0.0.1:9",
                "--json",
                "--json",
            ],
        ] {
            assert!(
                matches!(parse_cluster_command(&args), ClusterCommand::Invalid { .. }),
                "{args:?}"
            );
        }
    }

    #[test]
    fn cluster_call_error_uses_the_declared_conditional_usage() {
        let ClusterCommand::Invalid { reason, .. } =
            parse_cluster_command(&["call", "node-abc", "capture"])
        else {
            panic!("capture without SESSION should be invalid");
        };
        assert_eq!(reason, "missing SESSION for capture");
        assert!(
            cluster_usage("call").contains(
                "Usage: remuda cluster call NODE (list|capture SESSION|support) [--addr IP[:PORT]] [--json]"
            ),
            "{}",
            cluster_usage("call")
        );
    }

    #[test]
    fn cluster_call_strips_osc52_and_osc0_from_peer_text() {
        let sessions = sanitize_peer_response(Response::Sessions(vec![SessionSummary {
            id: "id\u{1b}]52;c;clipboard\u{7}".into(),
            name: "name\u{1b}]0;peer title\u{7}".into(),
            instance_id: None,
            output_version: None,
            alive: true,
            idle: Duration::ZERO,
            output_idle: None,
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: Some("peer task\u{1b}[31m".into()),
            program_status_age_ms: None,
        }]));
        let Response::Sessions(sessions) = sessions else {
            panic!("expected sanitized sessions");
        };
        assert_eq!(sessions[0].id, "id]52;c;clipboard");
        assert_eq!(sessions[0].name, "name]0;peer title");
        assert_eq!(
            sessions[0].program_title, None,
            "peer task text is withheld"
        );

        let error = sanitize_peer_response(Response::Error("bad\u{1b}]52;c;clipboard\u{7}".into()));
        assert_eq!(error, Response::Error("bad]52;c;clipboard".into()));

        let capture = sanitize_peer_response(Response::StyledScreen {
            rows: vec![vec![StyledRun {
                hyperlink: None,
                text: "screen\u{1b}]0;peer title\u{7}".into(),
                fg: Color::default(),
                bg: Color::default(),
                bold: false,
                dim: false,
                italic: false,
                underline: false,
                inverse: false,
                wide: false,
            }]],
            instance_id: None,
            output_version: None,
            wrapped: vec![],
            scrollback_len: 0,
            scrollback_total: 0,
            cursor: Cursor {
                row: 0,
                col: 0,
                visible: true,
            },
        });
        let Response::StyledScreen { rows, .. } = capture else {
            panic!("expected sanitized capture");
        };
        assert_eq!(rows[0][0].text, "screen]0;peer title");
    }

    #[test]
    fn cluster_call_accepts_an_omitted_address() {
        let command = parse_cluster_command(&["call", "node-abc", "list"]);
        assert!(
            matches!(command, ClusterCommand::Call { .. }),
            "a registry-endpoint call should parse without --addr: {command:?}"
        );
        let usage = super::cluster_usage("call");
        assert!(
            usage.contains("[--addr IP[:PORT]]"),
            "--addr must be optional in the declared usage: {usage}"
        );
    }

    #[test]
    fn cluster_call_accepts_support_action() {
        let command = parse_cluster_command(&["call", "node-abc", "support"]);
        assert!(
            matches!(command, ClusterCommand::Call { .. }),
            "support should be a call action: {command:?}"
        );
        let usage = super::cluster_usage("call");
        assert!(
            usage.contains("support"),
            "support must be declared in the usage: {usage}"
        );
    }
}

#[cfg(test)]
mod declared_cli_tests {
    use super::{
        attach_cli_spec, checked_cli_flags, cli_flag, cli_positional_words, dispatch_cli_spec,
        parse_top_level_cli, run_cli_spec, send_cli_spec, validate_stdin_placement,
    };

    #[test]
    fn root_parser_extracts_global_server_and_preserves_command_argv() {
        let flags = checked_cli_flags(&[
            "-s".into(),
            "build".into(),
            "run".into(),
            "nvim".into(),
            "-x".into(),
        ])
        .unwrap();
        assert_eq!(flags.server, "build");
        assert!(!flags.stdin_enabled);
        assert_eq!(flags.args, ["run", "nvim", "-x"]);
        let default = checked_cli_flags(&[]).unwrap();
        assert_eq!(default.server, "default");
        assert!(default.args.is_empty());
        assert_eq!(default.eval_code, None);
        let eval = checked_cli_flags(&["-e".into(), "return 1".into()]).unwrap();
        assert_eq!(eval.eval_code.as_deref(), Some("return 1"));
        assert!(eval.args.is_empty());
        let command = checked_cli_flags(&[
            "run".into(),
            "-s".into(),
            "child".into(),
            "-e".into(),
            "--version".into(),
            "--stdin".into(),
        ])
        .unwrap();
        assert_eq!(command.server, "default");
        assert_eq!(
            command.args,
            ["run", "-s", "child", "-e", "--version", "--stdin"]
        );
        assert!(
            checked_cli_flags(&["-e".into(), "return 1".into(), "run".into(), "foo".into(),])
                .is_err()
        );
        assert!(checked_cli_flags(&["--version".into(), "run".into()]).is_err());
        assert!(checked_cli_flags(&["-e".into(), "return 1".into(), "--version".into()]).is_err());
    }

    #[test]
    fn eval_code_is_an_opaque_value_even_when_it_starts_with_lua_comment_flags() {
        let code = "-- comment resembling a flag\nreturn 1";
        for option in ["-e", "--eval"] {
            let parsed = checked_cli_flags(&[option.into(), code.into()]).unwrap();
            assert_eq!(parsed.eval_code.as_deref(), Some(code));
            assert!(parsed.args.is_empty());
            assert!(!parsed.help_requested);
        }
        let parsed = checked_cli_flags(&["-e".into(), "--help".into()]).unwrap();
        assert_eq!(parsed.eval_code.as_deref(), Some("--help"));
        let parsed = checked_cli_flags(&["-e".into(), "--unknown".into()]).unwrap();
        assert_eq!(parsed.eval_code.as_deref(), Some("--unknown"));
        assert!(checked_cli_flags(&["-e".into()]).is_err());
        assert!(checked_cli_flags(&["-e".into(), "return 1".into(), "--bogus".into()]).is_err());
        assert!(checked_cli_flags(&["-s".into(), "--eval".into(), "return 1".into()]).is_err());
    }

    #[test]
    fn root_stdin_flag_is_declared_and_respects_the_separator_boundary() {
        let parse = |args: &[&str]| {
            let words = std::iter::once("__dispatch")
                .chain(args.iter().copied())
                .collect::<Vec<_>>();
            remuda::cli_parse::parse_passthrough(&dispatch_cli_spec(), &words)
        };
        let valid = parse(&["--stdin", "butler", "inbox"]);
        assert!(valid.ok);
        assert!(cli_flag(&valid.values, "stdin"));
        let valid_args = cli_positional_words(&valid.values, "ARGS");
        assert_eq!(valid_args, ["butler", "inbox"]);
        assert!(validate_stdin_placement(
            &valid_args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            true,
            |name| name == "butler"
        )
        .is_ok());

        let misplaced = parse(&["butler", "inbox", "--stdin"]);
        assert!(misplaced.ok);
        assert!(!cli_flag(&misplaced.values, "stdin"));
        let misplaced_args = cli_positional_words(&misplaced.values, "ARGS")
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        assert!(validate_stdin_placement(&misplaced_args, false, |name| name == "butler").is_err());

        let literal = parse(&["butler", "inbox", "--", "--stdin"]);
        assert!(literal.ok);
        assert!(!cli_flag(&literal.values, "stdin"));
        let literal_args = cli_positional_words(&literal.values, "ARGS");
        assert_eq!(literal_args, ["butler", "inbox", "--", "--stdin"]);
        assert!(validate_stdin_placement(
            &literal_args
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            false,
            |name| name == "butler"
        )
        .is_ok());
    }

    #[test]
    fn run_parser_preserves_program_arguments_and_session_name() {
        let values =
            parse_top_level_cli(&run_cli_spec(), "run", &["-n", "editor", "nvim", "--clean"])
                .unwrap();
        assert_eq!(
            values.get("name").and_then(serde_json::Value::as_str),
            Some("editor")
        );
        assert_eq!(
            cli_positional_words(&values, "COMMAND"),
            ["nvim", "--clean"]
        );
        let default = parse_top_level_cli(&run_cli_spec(), "run", &[]).unwrap();
        assert!(cli_positional_words(&default, "COMMAND").is_empty());
    }

    #[test]
    fn attach_parser_accepts_boolean_flag_value_and_name_in_either_order() {
        let first = parse_top_level_cli(&attach_cli_spec(), "attach", &["--mouse=false", "editor"])
            .unwrap();
        assert_eq!(
            first.get("mouse").and_then(serde_json::Value::as_str),
            Some("false")
        );
        assert_eq!(
            first.get("NAME").and_then(serde_json::Value::as_str),
            Some("editor")
        );
        assert!(
            parse_top_level_cli(&attach_cli_spec(), "attach", &["editor", "--mouse=true"]).is_ok()
        );
    }

    #[test]
    fn send_parser_preserves_instruction_words_and_declares_help() {
        let values = parse_top_level_cli(
            &send_cli_spec(),
            "send",
            &["agent", "read", "the", "README"],
        )
        .unwrap();
        assert_eq!(cli_positional_words(&values, "NAME"), ["agent"]);
        assert_eq!(
            cli_positional_words(&values, "TEXT").join(" "),
            "read the README"
        );
        let report = remuda::cli_parse::parse(&send_cli_spec(), &["send", "--help"]);
        assert_eq!(report.kind.as_deref(), Some("help"));
        assert!(report.text.contains("remuda send NAME TEXT"));
        assert!(report
            .text
            .contains("Example: remuda send agent Read the README"));
        let leading_flag =
            parse_top_level_cli(&send_cli_spec(), "send", &["agent", "--literal"]).unwrap();
        assert_eq!(cli_positional_words(&leading_flag, "TEXT"), ["--literal"]);
    }
}

fn mod_test_command(args: &[&str]) -> ExitCode {
    let values = match mod_cli_parse("test", args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let path = mod_cli_string(&values, "PATH");
    match remuda::packages::test_path(Path::new(path)) {
        Ok(spec) => {
            println!(
                "valid mod {} {} ({})",
                spec.name,
                spec.version,
                remuda::packages::LUA_API_VERSION
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

#[cfg(test)]
mod mod_cli_tests {
    use super::mod_cli_spec;
    use remuda::cli_parse::{parse, Report};

    fn parse_mod(words: &[&str]) -> Report {
        parse(&mod_cli_spec(), words)
    }

    #[test]
    fn reload_lines_are_built_only_after_reload_succeeds() {
        let mut failed_lines_built = 0;
        let failed = super::reload_then_lines(
            || Err("reload failed".to_string()),
            || {
                failed_lines_built += 1;
                vec!["installed mod sample".to_string()]
            },
        );
        assert_eq!(failed_lines_built, 0);
        assert_eq!(failed, Err("reload failed".to_string()));

        let mut successful_lines_built = 0;
        let succeeded = super::reload_then_lines(
            || Ok(()),
            || {
                successful_lines_built += 1;
                vec!["updated mod sample".to_string()]
            },
        );
        assert_eq!(successful_lines_built, 1);
        assert_eq!(succeeded, Ok(vec!["updated mod sample".to_string()]));
    }

    #[test]
    fn install_reload_failure_names_commit_and_update_failure_wording_is_unchanged() {
        let report = remuda::packages::InstallReport {
            manifest: remuda::packages::Manifest {
                name: "sample".into(),
                version: "1.2.3".into(),
                api: "remuda-lua-v1".into(),
                entry: "packages/sample/init.lua".into(),
                command: None,
                lifecycle: Some("remuda-module-v1".into()),
                source: "disk".into(),
                status: "installed".into(),
            },
            path: std::path::PathBuf::from("/mods/sample"),
            repository: "owner/repo".into(),
            reference: Some("main".into()),
            commit: "0123456789abcdef".into(),
        };

        let installed = super::install_reload_lines(&report, || Err("stub reload failure".into()));
        assert_eq!(
            installed,
            Err("installed mod sample 1.2.3 from owner/repo at 0123456789abcdef, but its running copy was not replaced: stub reload failure".into())
        );

        let updated = super::update_reload_lines(&report, || Err("stub reload failure".into()));
        assert_eq!(
            updated,
            Err("update outcomes: updated [sample]; reloaded none; failed sample: stub reload failure; not attempted none".into())
        );
    }

    #[test]
    fn mod_verbs_accept_current_valid_forms() {
        let cases: &[&[&str]] = &[
            &[
                "install",
                "owner/repo",
                "--ref",
                "main",
                "--force",
                "--reload",
            ],
            &["install", "--ref=main", "owner/repo"],
            &["list", "--format", "json"],
            &["list", "--format=json"],
            &["info", "sample", "--format", "markdown"],
            &["test", "./sample"],
            &["upgrade", "sample", "--reload"],
            &["upgrade", "--all"],
            &["upgrade", "--all", "--reload"],
            &["remove", "sample"],
        ];
        for words in cases {
            let report = parse_mod(words);
            assert!(report.ok, "{words:?}: {report:?}");
        }
    }

    #[test]
    fn each_mod_verb_rejects_unknown_flags_with_fix_and_next() {
        let cases: &[&[&str]] = &[
            &["install", "owner/repo", "--bogus"],
            &["list", "--bogus"],
            &["info", "sample", "--bogus"],
            &["test", "./sample", "--bogus"],
            &["upgrade", "sample", "--bogus"],
            &["remove", "sample", "--bogus"],
        ];
        for words in cases {
            let report = parse_mod(words);
            assert!(!report.ok && report.code == 2, "{words:?}: {report:?}");
            assert!(
                report.text.contains("unknown option"),
                "{words:?}: {}",
                report.text
            );
            assert!(report.text.contains("Next:"), "{words:?}: {}", report.text);
        }
    }

    #[test]
    fn mod_install_ref_does_not_consume_the_next_flag_as_its_value() {
        let report = parse_mod(&["install", "owner/repo", "--ref", "--force"]);
        assert!(!report.ok && report.code == 2, "{report:?}");
        assert!(report.text.contains("Next:"), "{}", report.text);
    }

    #[test]
    fn each_mod_verb_rejects_extra_positional_arguments() {
        let cases: &[&[&str]] = &[
            &["install", "owner/repo", "extra"],
            &["list", "extra"],
            &["info", "sample", "extra"],
            &["test", "./sample", "extra"],
            &["upgrade", "sample", "extra"],
            &["remove", "sample", "extra"],
        ];
        for words in cases {
            let report = parse_mod(words);
            assert!(!report.ok && report.code == 2, "{words:?}: {report:?}");
            assert!(report.text.contains("Next:"), "{words:?}: {}", report.text);
        }
    }

    #[test]
    fn required_mod_positionals_and_update_choice_reject_missing_arguments() {
        for words in [
            &["install"][..],
            &["info"][..],
            &["test"][..],
            &["remove"][..],
        ] {
            let report = parse_mod(words);
            assert!(!report.ok && report.code == 2, "{words:?}: {report:?}");
            assert!(report.text.contains("Next:"), "{words:?}: {}", report.text);
        }
        assert!(super::mod_cli_parse("upgrade", &[]).is_err());
    }

    #[test]
    fn each_mod_verb_help_is_successful_without_running_the_command() {
        for verb in ["install", "list", "info", "test", "upgrade", "remove"] {
            let report = parse_mod(&[verb, "--help"]);
            assert!(
                !report.ok && report.kind.as_deref() == Some("help"),
                "{report:?}"
            );
            assert_eq!(report.code, 0, "{verb}: {report:?}");
            assert!(report.text.contains("Next:"), "{verb}: {}", report.text);
        }
    }
}

/// A line-at-a-time REPL against the image. `rustyline` because arrow keys
/// printing `^[[A` is what a person hits first; it also reads a pipe as lines,
/// so `printf … | remuda repl` keeps working. Ctrl-C cancels, Ctrl-D exits.
fn repl(path: &Path) -> ExitCode {
    let mut editor = match rustyline::DefaultEditor::new() {
        Ok(editor) => editor,
        Err(e) => return fail(format!("repl: {e}")),
    };
    let history = history_path();
    // A missing or unwritable state dir loses history, not the REPL.
    if let Some(file) = &history {
        let _ = editor.load_history(file);
    }
    loop {
        match editor.readline("> ") {
            Ok(line) => {
                let code = line.trim();
                if code.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(code);
                eval_line(path, code);
            }
            // Ctrl-C abandons the half-typed line; the image keeps its state,
            // which is the whole reason not to exit here.
            Err(rustyline::error::ReadlineError::Interrupted) => continue,
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(e) => return fail(format!("repl: {e}")),
        }
    }
    if let Some(file) = &history {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(file));
        let _ = editor.save_history(file);
    }
    ExitCode::SUCCESS
}

/// One REPL line. An error prints and the loop continues — a typo must not
/// discard accumulated state.
fn eval_line(path: &Path, code: &str) {
    match remuda::connection::local::request(
        path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(value)) => {
            if !value.is_empty() {
                println!("{value}");
            }
        }
        other => eprintln!("remuda: {}", describe(other)),
    }
}

/// Where REPL history lives by the XDG state convention. `None` when no
/// platform storage directory is available; that is not a reason to refuse to start.
fn history_path() -> Option<std::path::PathBuf> {
    remuda::repl_history_path()
}

/// The shape every request that answers with a bare `Ok` shares: `new`,
/// `send`, and `close`. Only `capture` (returns a screen) and `attach`
/// (takes the connection over) need their own arm.
fn simple_request(path: &Path, request: Request) -> ExitCode {
    match remuda::connection::local::request(path, &request) {
        Ok(Response::Ok) => ExitCode::SUCCESS,
        Ok(response @ (Response::Busy | Response::WriteTimeout)) => {
            let (code, message) = input_write_failure(&response).expect("matched write failure");
            fail_with_code(message, code)
        }
        other => fail(describe(other)),
    }
}

fn input_write_failure(response: &Response) -> Option<(u8, &'static str)> {
    match response {
        Response::Busy => Some((75, BUSY_RETRY_MESSAGE)),
        Response::WriteTimeout => Some((
            74,
            "session PTY write timed out; delivery may be partial or late\nNext: check whether the input was applied before retrying.",
        )),
        _ => None,
    }
}

fn describe(response: std::io::Result<Response>) -> String {
    match response {
        Ok(Response::Error(reason)) => reason,
        Ok(response @ (Response::Busy | Response::WriteTimeout)) => input_write_failure(&response)
            .expect("matched write failure")
            .1
            .into(),
        Ok(other) => format!("unexpected response: {other:?}"),
        Err(e) => e.to_string(),
    }
}

fn fail_with_code(message: impl std::fmt::Display, code: u8) -> ExitCode {
    eprintln!("{}", format_failure(&message.to_string()));
    ExitCode::from(code)
}

fn fail(message: impl std::fmt::Display) -> ExitCode {
    let message = message.to_string();
    if let Some((code, text)) = remuda::image::typed_failure_message(&message) {
        eprintln!("{text}");
        return ExitCode::from(code);
    }
    eprintln!("{}", format_failure(&message));
    ExitCode::FAILURE
}

fn fail_invalid_server_name() -> ExitCode {
    eprintln!(
        "remuda: session name cannot be empty or whitespace.\nNext: name the session with -s NAME, or omit -s."
    );
    ExitCode::from(2)
}

fn format_failure(message: &str) -> String {
    format!("remuda: {message}")
}

/// Prints `1..=n`, one per line, flushing after each and sleeping
/// `delay_ms` between them (0 = no delay).
// Cross-platform, dependency-free, so `remuda.process` tests can control
// pacing without a shell loop that behaves differently on Windows vs Unix.
// Test-only; deliberately absent from `USAGE`.
fn print_lines(n: &str, delay_ms: &str) -> ExitCode {
    let (Ok(n), Ok(delay)) = (n.parse::<u64>(), delay_ms.parse::<u64>()) else {
        return fail("usage: remuda _print_lines <n> <delay_ms>");
    };
    let mut out = std::io::stdout().lock();
    for i in 1..=n {
        use std::io::Write;
        if writeln!(out, "{i}").is_err() || out.flush().is_err() {
            break;
        }
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::session::agent::Size;

    #[test]
    fn help_lists_drive_as_primary_and_vfs_as_alias() {
        for text in [USAGE, DETAILED_USAGE] {
            assert!(text.contains("remuda drive put|get"), "{text}");
            assert!(text.contains("remuda drive sync [SRC DST]"), "{text}");
            assert!(text.contains("remuda vfs ..."), "{text}");
        }
    }

    fn session_summary(id: &str, name: &str, instance: Option<&str>) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            name: name.into(),
            instance_id: instance.map(str::to_owned),
            output_version: None,
            alive: true,
            idle: Duration::from_secs(3),
            output_idle: None,
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
        }
    }

    #[test]
    fn ls_json_flag_is_optional_and_unambiguous() {
        use remuda::cli_parse::parse;
        let allowed = parse(&ls_cli_spec(), &["ls", "--json"]);
        assert!(allowed.ok);
        assert_eq!(allowed.values.get("json"), Some(&serde_json::json!(true)));
        assert!(parse(&ls_cli_spec(), &["ls"]).ok);
        for words in [
            &["ls", "--json", "--json"][..],
            &["ls", "--json=1"][..],
            &["ls", "extra"][..],
        ] {
            assert!(!parse(&ls_cli_spec(), words).ok, "{words:?}");
        }
        assert_eq!(
            parse(&ls_cli_spec(), &["ls", "--help"]).kind.as_deref(),
            Some("help")
        );
    }

    #[test]
    fn ls_json_is_a_plain_array_of_the_wire_objects() {
        let sessions = [
            session_summary("id-1", "one", Some("instance-1")),
            session_summary("", "legacy", None),
        ];
        let text = sessions_json(&sessions).expect("json");
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("parse");
        let rows = parsed.as_array().expect("array");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "id-1");
        assert_eq!(rows[0]["name"], "one");
        assert_eq!(rows[0]["instance_id"], "instance-1");
        assert!(rows[1].get("instance_id").is_none());
        assert_eq!(rows[1]["id"], "");
        assert_eq!(rows[1]["name"], "legacy");
        assert!(!text.contains('\u{1b}'));
        assert_eq!(sessions_json(&[]).expect("empty"), "[]");
    }

    #[test]
    fn the_human_ls_line_is_unchanged() {
        assert_eq!(
            session_line(&session_summary("id-1", "shell", Some("i"))),
            "shell                  80x24   live  idle 3s    "
        );
        let mut attached = session_summary("id-1", "shell", Some("i"));
        attached.attached = true;
        assert!(session_line(&attached).ends_with("attached"));
    }

    #[test]
    fn managed_agent_suppresses_update_notice_for_butler_and_any_verb() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(2 * 24 * 60 * 60);
        for argv in [
            &["butler"][..],
            &["butler", "inbox"][..],
            &["butler", "sessions"][..],
            &["ls"][..],
            &["upgrade"][..],
        ] {
            assert!(
                !should_announce_update(argv, true, true, false, None, now),
                "update notice should be suppressed for {argv:?}"
            );
        }
    }

    #[test]
    fn stdout_broken_pipe_panic_match_is_narrow() {
        let broken_pipe = Box::new("failed printing to stdout: Broken pipe (os error 32)")
            as Box<dyn std::any::Any + Send>;
        assert!(is_stdout_broken_pipe_panic(broken_pipe.as_ref()));

        for payload in [
            Box::new("failed printing to stdout: Permission denied")
                as Box<dyn std::any::Any + Send>,
            Box::new("a different panic") as Box<dyn std::any::Any + Send>,
            Box::new(141_u8) as Box<dyn std::any::Any + Send>,
        ] {
            assert!(!is_stdout_broken_pipe_panic(payload.as_ref()));
        }
    }

    #[test]
    fn stdout_broken_pipe_panic_is_suppressed_only_on_main_thread() {
        let broken_pipe = Box::new(String::from(
            "failed printing to stdout: Broken pipe (os error 32)",
        )) as Box<dyn std::any::Any + Send>;
        assert!(should_suppress_stdout_broken_pipe_panic(
            Some("main"),
            broken_pipe.as_ref()
        ));
        assert!(!should_suppress_stdout_broken_pipe_panic(
            Some("worker"),
            broken_pipe.as_ref()
        ));
        assert!(!should_suppress_stdout_broken_pipe_panic(
            None,
            broken_pipe.as_ref()
        ));
    }

    #[derive(Debug)]
    struct TestErrorMessage(String);

    impl std::fmt::Display for TestErrorMessage {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(formatter)
        }
    }

    impl std::error::Error for TestErrorMessage {}

    #[test]
    fn cluster_error_mappings_are_actionable() {
        let issuer_addr = "192.0.2.8:7441".parse().unwrap();
        let wildcard_addr = "0.0.0.0:7441".parse().unwrap();
        let unavailable_addr = "192.0.2.99:7441".parse().unwrap();
        let cases = [
            (
                "join",
                std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"),
                ClusterErrorContext::Address(issuer_addr),
                "cannot reach 192.0.2.8:7441 (connection refused).",
            ),
            (
                "join",
                std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"),
                ClusterErrorContext::Address(issuer_addr),
                "cannot reach 192.0.2.8:7441 (connection timed out).",
            ),
            (
                "join",
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, "join was refused"),
                ClusterErrorContext::Address(issuer_addr),
                "the invitation was refused (join lines work once and expire after 10 minutes).",
            ),
            (
                "listen",
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "wildcard listener bind requires explicit public-bind opt-in",
                ),
                ClusterErrorContext::Address(wildcard_addr),
                "binding all interfaces needs --allow-public",
            ),
            (
                "listen",
                std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "unavailable"),
                ClusterErrorContext::Address(unavailable_addr),
                "192.0.2.99 is not an address of this machine.",
            ),
            (
                "invite",
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid cluster join line"),
                ClusterErrorContext::Address(wildcard_addr),
                "use an address of this machine that the other machine can reach",
            ),
        ];

        for (verb, error, address, expected) in cases {
            let message = describe_cluster_error(verb, &error, address);
            assert!(message.contains(expected), "{verb}: {message}");
            assert!(message.contains("Next:"), "{verb}: {message}");
        }
    }

    #[test]
    fn generic_join_error_keeps_detail_and_has_one_cli_prefix() {
        let address = "192.0.2.8:7441".parse().unwrap();
        let error = std::io::Error::other("connection reset by peer");
        let description =
            describe_cluster_error("join", &error, ClusterErrorContext::Address(address));
        assert_eq!(
            description,
            "cluster join: connection reset by peer.\nNext: check the invitation and try again."
        );

        let printed = format_failure(&description);
        assert_eq!(printed.matches("remuda: ").count(), 1, "{printed}");
        assert_eq!(
            printed,
            "remuda: cluster join: connection reset by peer.\nNext: check the invitation and try again."
        );
    }

    #[cfg(unix)]
    #[test]
    fn join_permission_denied_explains_network_permission_without_leaking_invite() {
        let key = [7; 32];
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.8:7441".parse().unwrap(),
            issuer_fingerprint: remuda::cluster::identity::encoding::fingerprint(&key),
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let line = invitation.encode().unwrap();
        let error = std::io::Error::from_raw_os_error(1);

        let message =
            describe_cluster_error("join", &error, ClusterErrorContext::Join(&invitation));

        assert_eq!(
            message,
            "cluster join: cannot reach 192.0.2.8:7441 (the OS blocked the connection).\nNext: the OS blocked the connection; allow remuda network access (macOS: System Settings > Privacy & Security > Local Network), then retry the same join command."
        );
        assert!(!message.contains(&line));
        assert!(!message.contains(invitation.token.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn join_eacces_keeps_the_generic_permission_denied_message() {
        let address = "192.0.2.8:7441".parse().unwrap();
        let error = std::io::Error::from_raw_os_error(13);

        let message = describe_cluster_error("join", &error, ClusterErrorContext::Address(address));

        assert!(!message.contains("the OS blocked the connection"));
        assert!(message.contains("Next: check the invitation and try again."));
    }

    #[test]
    fn fingerprint_mismatch_explains_how_to_check_the_pin() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.8:7441".parse().unwrap(),
            issuer_fingerprint: fingerprint,
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let error = invitation.verify_pin("SHA256:wrong").unwrap_err();
        let message =
            describe_cluster_error("join", &error, ClusterErrorContext::Join(&invitation));
        assert!(message.contains("issuer fingerprint mismatch: expected SHA256:wrong"));
        assert!(message.contains(
            "Next: ask the inviting machine to run `remuda cluster` and read its Fingerprint line."
        ));
    }

    #[test]
    fn join_error_messages_never_include_invitation_line_or_token() {
        let key = [7; 32];
        let fingerprint = remuda::cluster::identity::encoding::fingerprint(&key);
        let invitation = remuda::cluster::membership::invitation::JoinLine {
            issuer_addr: "192.0.2.8:7441".parse().unwrap(),
            issuer_fingerprint: fingerprint,
            issuer_static_pubkey: key,
            token: zeroize::Zeroizing::new(remuda::cluster::identity::encoding::encode_base64(
                &[9; 32],
            )),
        };
        let line = invitation.encode().unwrap();
        let error = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        let message =
            describe_cluster_error("join", &error, ClusterErrorContext::Join(&invitation));
        assert!(!message.contains(&line), "error echoed the invitation line");
        assert!(
            !message.contains(invitation.token.as_str()),
            "error echoed the invitation token"
        );

        let error = invitation
            .verify_pin(invitation.token.as_str())
            .expect_err("the bearer token is not the issuer fingerprint");
        let message =
            describe_cluster_error("join", &error, ClusterErrorContext::Join(&invitation));
        assert!(
            !message.contains(invitation.token.as_str()),
            "pin error echoed the invitation token"
        );
        assert!(
            !message.contains(&line),
            "pin error echoed the invitation line"
        );

        let error = std::io::Error::other(TestErrorMessage(line.clone()));
        let message =
            describe_cluster_error("join", &error, ClusterErrorContext::Join(&invitation));
        assert!(
            !message.contains(&line),
            "generic join error echoed the invitation line"
        );
        assert!(
            !message.contains(invitation.token.as_str()),
            "generic join error echoed the invitation token"
        );
    }

    #[test]
    fn suggest_command_qualifies_cluster_verbs() {
        for verb in [
            "nodes", "init", "invite", "join", "revoke", "remote", "listen", "control", "call",
        ] {
            assert_eq!(suggest_command(verb), Some(format!("cluster {verb}")));
        }
    }

    #[test]
    fn suggest_command_uses_distance_for_top_level_verbs() {
        assert_eq!(suggest_command("atach").as_deref(), Some("attach"));
        assert_eq!(suggest_command("zzzz"), None);
    }

    #[test]
    fn closest_word_uses_a_shorter_distance_and_breaks_ties_by_name() {
        assert_eq!(closest_word("x", &["ls"]), None);
        assert_eq!(closest_word("atach", &["attach"]), Some("attach"));
        assert_eq!(closest_word("cot", &["cut", "bot"]), Some("bot"));
        assert_eq!(suggest_command("nodes"), Some("cluster nodes".into()));
    }

    #[test]
    fn write_timeout_has_a_user_facing_diagnostic() {
        assert_eq!(
            describe(Ok(Response::WriteTimeout)),
            "session PTY write timed out; delivery may be partial or late\nNext: check whether the input was applied before retrying."
        );
        assert_eq!(
            describe(Ok(Response::Busy)),
            "session input is busy; nothing was written, retry\nNext: wait for the previous write to finish (see it with remuda capture NAME), then run the command again."
        );
        assert_eq!(
            input_write_failure(&Response::WriteTimeout).map(|(code, _)| code),
            Some(74)
        );
        assert_eq!(
            input_write_failure(&Response::Busy).map(|(code, _)| code),
            Some(75)
        );
    }

    #[test]
    fn a_failed_daemon_start_includes_its_stderr() {
        let dir = std::env::temp_dir().join(format!(
            "remuda-startup-stderr-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        let path = daemon::socket_path_in(&dir, "s");
        #[cfg(unix)]
        let log = path.with_extension("log");
        #[cfg(unix)]
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        #[cfg(unix)]
        fs::write(&log, "stale output from a previous run\n").unwrap();

        // `current_exe()` is this test harness. It exits immediately with a
        // useful stderr diagnostic when asked to run as a daemon.
        let error = start_daemon("s", &path).expect_err("the test harness is not a daemon");
        assert!(error.contains("daemon did not come up"), "{error}");
        assert!(
            !error.contains("it printed nothing"),
            "the child diagnostic must survive startup failure: {error}"
        );
        assert!(
            !error.contains("stale output from a previous run"),
            "the failure must quote only this run's output: {error}"
        );
        #[cfg(unix)]
        assert!(
            fs::read_to_string(&log)
                .unwrap()
                .contains("stale output from a previous run"),
            "a new daemon run must keep its prior log"
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// [MEASURED] A request failure must not read as a confirmed match —
    /// that silently uses a possibly-mismatched daemon. See docs/steps/024.
    #[test]
    fn a_failed_version_request_is_not_silently_no_skew() {
        let notice = skew_notice(Err(std::io::Error::other("boom")));
        assert!(
            notice.is_some(),
            "a transport failure on the version check must say something, \
             not silently read as a confirmed match"
        );
        assert!(notice.unwrap().contains("remuda stop"));
    }

    /// A mismatched daemon is cured by a reload, which keeps sessions, and
    /// the cure survives an 80-column footer crop.
    #[cfg(unix)]
    #[test]
    fn a_daemon_of_another_build_is_cured_by_a_reload_not_a_stop() {
        let notice = skew_notice(Ok(Response::Value("0.0.1+old".into()))).unwrap();
        let shown: String = format!("remuda: {notice}").chars().take(80).collect();
        assert!(shown.contains("`remuda reload`"), "{shown}");
        assert!(!notice.contains("remuda stop"), "{notice}");
        assert!(notice.ends_with(&format!(
            "It is 0.0.1+old; this command is {}",
            dist::BUILD_VERSION
        )));
    }

    #[test]
    fn caller_env_keeps_only_remuda_vars_as_escaped_lua_fields() {
        let vars = [
            ("REMUDA_BUTLER_AGENT_ID", "dev \"lead\""),
            ("HOME", "/home/x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        assert_eq!(
            caller_env(vars.into_iter()),
            r#"["REMUDA_BUTLER_AGENT_ID"] = "dev \"lead\"""#
        );
    }
}

#[cfg(test)]
mod upgrade_cli_tests {
    use super::upgrade_cli_parse;

    #[test]
    fn upgrade_parser_accepts_the_default_and_both_release_channels() {
        for (args, expected) in [
            (&[][..], None),
            (&["--channel", "stable"][..], Some("stable")),
            (&["--channel", "nightly"][..], Some("nightly")),
        ] {
            assert_eq!(
                upgrade_cli_parse(args).unwrap().0.as_deref(),
                expected,
                "{args:?}"
            );
        }
    }

    #[test]
    fn upgrade_reloads_the_daemon_unless_told_not_to() {
        assert!(!upgrade_cli_parse(&[]).unwrap().1);
        assert!(upgrade_cli_parse(&["--no-reload"]).unwrap().1);
    }
}

#[cfg(test)]
mod host_build_tests {
    use super::host_build_lines;
    use remuda_core::protocol::HostBuild;

    fn host(name: &str, build: Option<&str>) -> HostBuild {
        HostBuild {
            name: name.into(),
            build: build.map(str::to_owned),
        }
    }

    #[test]
    fn hosts_of_another_build_and_unreachable_hosts_are_named() {
        let hosts = [
            host("a", Some("2+b")),
            host("b", Some("1+a")),
            host("c", None),
        ];
        assert_eq!(
            host_build_lines("2+b", Some(&hosts)),
            [
                "daemon 2+b",
                "host a 2+b",
                "host b 1+a (not the daemon's build)",
                "host c unreachable",
            ]
        );
    }

    #[test]
    fn a_daemon_from_before_the_query_says_so() {
        assert_eq!(
            host_build_lines("1+a", None),
            [
                "daemon 1+a",
                "hosts unknown (the daemon predates this query)"
            ]
        );
    }
}
