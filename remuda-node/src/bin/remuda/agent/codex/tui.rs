#[cfg(unix)]
use remuda::cluster::identity::encoding::encode_base64 as base64;
#[cfg(any(unix, test))]
use serde_json::json;
use serde_json::Value;
#[cfg(unix)]
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::process::{Child, Stdio};
use std::process::{Command, ExitCode};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// One launcher-owned binding publication. Nonce/session come from the
/// parent, never from argv; the endpoint and thread are captured by the tunnel.
#[cfg(unix)]
fn publish_config(binding: Option<&str>) -> Result<Option<super::tunnel::Publish>, &'static str> {
    let Some(path) = binding else {
        return Ok(None);
    };
    if !cfg!(target_os = "macos") {
        return Err("unsupported_platform");
    }
    let nonce = std::env::var("REMUDA_BUTLER_BINDING_NONCE").map_err(|_| "binding_env")?;
    // The session is the core-assigned id of the shell's actual session row,
    // the same value the OpenCode launcher uses. There is no alias variable.
    let session = std::env::var("REMUDA_SESSION_ID").map_err(|_| "binding_env")?;
    publish_with(path, nonce, session).map(Some)
}

#[cfg(unix)]
fn publish_with(
    path: &str,
    nonce: String,
    session: String,
) -> Result<super::tunnel::Publish, &'static str> {
    if !std::path::Path::new(path).is_absolute()
        || !super::app_server::valid_token(&nonce)
        || !super::app_server::valid_token(&session)
    {
        return Err("binding_env");
    }
    Ok(super::tunnel::Publish {
        binding: path.into(),
        nonce,
        session,
    })
}

/// Butler probes `--help` for `-c KEY=VALUE` to learn whether this core can
/// pass config overrides through, so that substring is a contract.
fn cli_spec() -> remuda::cli_parse::Spec {
    use remuda::cli_parse::{OptionSpec, RepeatPolicy, Spec, VerbSpec};
    Spec {
        name: "remuda".into(),
        options: vec![],
        verbs: vec![VerbSpec {
            name: "_codex_tui".into(),
            about: "Run the Codex terminal interface with session status reporting. Example: remuda _codex_tui --status /tmp/status.json --model gpt-5".into(),
            usage: None,
            args: vec![],
            next: "remuda _codex_tui --status PATH [--model MODEL] [--binding DIR] [--resume-thread UUID] [-c KEY=VALUE]…".into(),
            options: vec![
                OptionSpec { long: "status".into(), short: None, value: Some("PATH".into()), help: "Status file updated while Codex runs".into(), global: false, required: true, repeat_policy: Default::default() },
                OptionSpec { long: "model".into(), short: None, value: Some("MODEL".into()), help: "Model used by the Codex client (default: Codex configuration)".into(), global: false, required: false, repeat_policy: Default::default() },
                OptionSpec { long: "binding".into(), short: None, value: Some("DIR".into()), help: "Publish the owned Codex binding into this private directory".into(), global: false, required: false, repeat_policy: Default::default() },
                OptionSpec { long: "resume-thread".into(), short: None, value: Some("UUID".into()), help: "Resume this exact Codex conversation ID".into(), global: false, required: false, repeat_policy: Default::default() },
                OptionSpec { long: "config".into(), short: Some('c'), value: Some("KEY=VALUE".into()), help: "App-server configuration override; may be repeated".into(), global: false, required: false, repeat_policy: RepeatPolicy::Append },
            ],
        }],
    }
}

/// Status path, model and app-server config overrides; `None` is a usage error.
fn parse_report(args: &[&str]) -> remuda::cli_parse::Report {
    let mut words = vec!["_codex_tui"];
    words.extend(args.iter().copied());
    remuda::cli_parse::parse(&cli_spec(), &words)
}

#[derive(Debug, PartialEq)]
struct TuiArgs {
    status: String,
    model: Option<String>,
    config: Vec<String>,
    binding: Option<String>,
    resume_thread: Option<String>,
}

#[cfg(test)]
fn parse_args(args: &[&str]) -> Option<TuiArgs> {
    parse_report_args(parse_report(args))
}

fn parse_report_args(report: remuda::cli_parse::Report) -> Option<TuiArgs> {
    if !report.ok {
        return None;
    }
    let status = report.values.get("status")?.as_str()?.to_owned();
    let model = report
        .values
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let config = report
        .values
        .get("config")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let binding = report
        .values
        .get("binding")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let resume_thread = match report.values.get("resume-thread") {
        None => None,
        Some(value) => {
            let thread = value.as_str()?;
            if !super::app_server::thread_uuid(thread) {
                return None;
            }
            Some(thread.to_ascii_lowercase())
        }
    };
    Some(TuiArgs {
        status,
        model,
        config,
        binding,
        resume_thread,
    })
}

pub fn run(args: &[&str]) -> ExitCode {
    let report = parse_report(args);
    if report.kind.as_deref() == Some("help") {
        println!("{}", report.text);
        return ExitCode::SUCCESS;
    }
    let Some(launch) = parse_report_args(report) else {
        // Config values can carry a session token.
        eprintln!(
            "{}",
            remuda::cli_parse::parse(&cli_spec(), &["_codex_tui", "--help"]).text
        );
        return ExitCode::FAILURE;
    };
    serve_tui(launch)
}

#[cfg(unix)]
fn drop_runtime(runtime: &Option<std::path::PathBuf>) {
    if let Some(dir) = runtime {
        let _ = std::fs::remove_dir(dir);
    }
}

#[cfg(unix)]
struct Launched {
    socket: std::path::PathBuf,
    server_address: String,
    client_address: String,
    tunnel: Option<super::tunnel::Tunnel>,
    runtime: Option<std::path::PathBuf>,
}

#[cfg(unix)]
fn endpoint(
    publish: Option<super::tunnel::Publish>,
    resume_thread: Option<&str>,
) -> Result<Launched, ExitCode> {
    let reporter = crate::agent::attention::Reporter::from_session();
    let binding_required = publish.is_some() || resume_thread.is_some();
    if binding_required || reporter.is_some() {
        match tunneled_endpoint(publish, reporter, resume_thread) {
            Ok(launch) => return Ok(launch),
            Err(error) if binding_required => return Err(fail(error)),
            Err(_) => {} // Event observation is advisory; Codex can still start.
        }
    }

    let socket = std::env::temp_dir().join(format!("remuda-codex-{}.sock", std::process::id()));
    let address = format!("unix://{}", socket.display());
    Ok(Launched {
        socket,
        server_address: address.clone(),
        client_address: address,
        tunnel: None,
        runtime: None,
    })
}

#[cfg(unix)]
fn tunneled_endpoint(
    publish: Option<super::tunnel::Publish>,
    reporter: Option<crate::agent::attention::Reporter>,
    resume_thread: Option<&str>,
) -> std::io::Result<Launched> {
    let runtime = super::tunnel::runtime_dir()?;
    let socket = runtime.join("app.sock");
    let tunnel = match super::tunnel::start(&socket, &runtime, publish, reporter, resume_thread) {
        Ok(tunnel) => tunnel,
        Err(error) => {
            let _ = std::fs::remove_dir(&runtime);
            return Err(error);
        }
    };
    Ok(Launched {
        server_address: format!("unix://{}", socket.display()),
        client_address: format!("unix://{}", tunnel.downstream().display()),
        socket,
        tunnel: Some(tunnel),
        runtime: Some(runtime),
    })
}

#[cfg(unix)]
mod diagnostics;

#[cfg(unix)]
fn codex_path() -> Option<(std::path::PathBuf, std::fs::Metadata)> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        let path = dir.join("codex").canonicalize().ok()?;
        let meta = path.metadata().ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some((path, meta))
    })
}

#[cfg(unix)]
fn launch_client(
    executable: &std::path::Path,
    original: &std::fs::Metadata,
    args: &[String],
) -> std::io::Result<std::process::ExitStatus> {
    use std::os::unix::fs::MetadataExt;
    let generation = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len());
    // An upgrade may replace even the resolved target between launches.
    if executable.metadata().as_ref().map(&generation).ok() != Some(generation(original)) {
        return Err(std::io::Error::other(
            "Codex changed during startup. Retry after the upgrade completes",
        ));
    }
    Command::new(executable).args(args).status()
}

#[cfg(unix)]
fn serve_tui(launch: TuiArgs) -> ExitCode {
    let TuiArgs {
        status,
        model,
        config,
        binding,
        resume_thread,
    } = launch;
    // The selected model is useful status even before the first prompt. The
    // app-server does not announce a thread (or its model) until a thread is
    // started, so waiting for `thread/started` leaves the caller showing its
    // previous/default model while the new TUI is idle.
    seed_status(&status, model.as_deref());
    let publish = match publish_config(binding.as_deref()) {
        Ok(publish) => publish,
        Err(_) => {
            eprintln!(
                "remuda: --binding needs a private REMUDA_BUTLER_BINDING_NONCE and REMUDA_SESSION_ID"
            );
            return ExitCode::FAILURE;
        }
    };
    let Some((executable, original)) = codex_path() else {
        return fail("Codex executable unavailable. Check PATH and retry");
    };
    let Launched {
        socket,
        server_address,
        client_address,
        tunnel,
        runtime,
    } = match endpoint(publish, resume_thread.as_deref()) {
        Ok(launched) => launched,
        Err(code) => return code,
    };
    let config_refs = config.iter().map(String::as_str).collect::<Vec<_>>();
    let (server_args, client_args) = codex_args(
        &server_address,
        &client_address,
        model.as_deref(),
        &config_refs,
        resume_thread.as_deref(),
    );
    let mut server_command = Command::new(&executable);
    server_command
        .args(&server_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // Keep the app-server and any descendants in a group the session CLI can
    // reap together. Linux also gets the kernel parent-death signal; on other
    // Unix hosts the watcher below notices when this CLI is orphaned.
    remuda::platform::process::child_guard::harden(&mut server_command);
    let mut server = match server_command.spawn() {
        Ok(child) => child,
        Err(error) => {
            if let Some(tunnel) = tunnel.as_ref() {
                tunnel.cleanup();
            }
            drop_runtime(&runtime);
            return fail(error);
        }
    };
    let setup = diagnostics::Auth::start(server.stderr.take().unwrap())
        .and_then(|auth| start_parent_watch(server.id()).map(|watch| (auth, watch)));
    let (auth, mut parent_watch) = match setup {
        Ok((auth, watch)) => (auth, Some(watch)),
        Err(error) => {
            if let Some(tunnel) = tunnel.as_ref() {
                tunnel.cleanup();
            }
            finish_app_server(&mut server, None);
            let _ = std::fs::remove_file(&socket);
            drop_runtime(&runtime);
            return fail(error);
        }
    };

    if !wait_for_socket(&socket) {
        if let Some(tunnel) = tunnel.as_ref() {
            tunnel.cleanup();
        }
        finish_app_server(&mut server, parent_watch.take());
        let _ = std::fs::remove_file(&socket);
        drop_runtime(&runtime);
        return fail("Codex app-server did not bind its local socket. Check the Codex installation and configuration, then retry");
    }
    let monitor_socket = socket.clone();
    let monitor_status = status.to_string();
    std::thread::spawn(move || {
        monitor_with_key(&monitor_socket, &monitor_status, None, Some(auth))
    });
    let result = launch_client(&executable, &original, &client_args);
    // Fence publication and remove the bridge before the app-server dies, so a
    // binding cannot outlive the socket it points at.
    if let Some(tunnel) = tunnel.as_ref() {
        tunnel.cleanup();
    }
    finish_app_server(&mut server, parent_watch.take());
    let _ = std::fs::remove_file(&socket);
    drop_runtime(&runtime);
    match result {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => fail(error),
    }
}

#[cfg(not(unix))]
fn serve_tui(launch: TuiArgs) -> ExitCode {
    let TuiArgs {
        status,
        model,
        config,
        binding,
        resume_thread,
    } = launch;
    if binding.is_some() {
        return fail("native Codex binding requires macOS");
    }

    // Let Codex own its app server. The interactive process inherits the
    // session console and needs no Remuda socket or authentication file.
    seed_status(&status, model.as_deref());
    let mut command = Command::new("codex");
    command.arg("--approve-for-me");
    if let Some(model) = model {
        command.args(["--model", &model]);
    }
    for value in &config {
        command.args(["-c", value]);
    }
    command.args(resume_args(Vec::new(), resume_thread.as_deref()));
    match command.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => fail(error),
    }
}

#[cfg(unix)]
fn start_parent_watch(server_pid: u32) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args([
            "_codex_watch".to_string(),
            std::process::id().to_string(),
            server_pid.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // The watcher must survive the PTY hangup that kills its parent.
        .process_group(0);
    command.spawn()
}

#[cfg(unix)]
fn finish_app_server(server: &mut Child, mut parent_watch: Option<Child>) {
    let process_group = -(server.id() as libc::pid_t);
    // SAFETY: the app-server was placed in a process group with its pid as pgid.
    unsafe {
        libc::kill(process_group, libc::SIGKILL);
    }
    if let Some(watch) = parent_watch.as_mut() {
        let _ = watch.kill();
        let _ = watch.wait();
    }
    let _ = server.wait();
}

/// Internal child mode. It lives in its own process group so PTY teardown
/// cannot kill the watcher before it reaps the app-server group.
#[cfg(unix)]
pub fn watch_parent(parent_pid: i32, process_group: i32) -> ExitCode {
    if parent_pid <= 1 || process_group <= 1 {
        return fail("invalid Codex app-server parent watch target");
    }
    loop {
        // SAFETY: these calls only inspect the current process and signal the
        // process group created for the app-server.
        unsafe {
            if libc::getppid() != parent_pid {
                libc::kill(-process_group, libc::SIGKILL);
                return ExitCode::SUCCESS;
            }
            if libc::kill(-process_group, 0) == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return ExitCode::SUCCESS;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(not(unix))]
pub fn watch_parent(_parent_pid: i32, _process_group: i32) -> ExitCode {
    fail("Codex app-server parent watch requires Unix")
}

fn seed_status(status: &str, model: Option<&str>) {
    if let Some(model) = model {
        write_status(status, model, "?", "?");
    }
}

fn resume_args(mut arguments: Vec<String>, thread: Option<&str>) -> Vec<String> {
    if let Some(thread) = thread {
        arguments.extend(["resume".into(), thread.into()]);
    }
    arguments
}

/// Argv for the app-server and the TUI client.  A chosen model goes to both:
/// the server's config default and the client's thread override.  Config
/// overrides go to the server alone, verbatim, after the model's.
#[cfg(any(unix, test))]
fn codex_args(
    server_address: &str,
    client_address: &str,
    model: Option<&str>,
    config: &[&str],
    resume_thread: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut server = vec![
        "app-server".into(),
        "--listen".into(),
        server_address.into(),
    ];
    let mut client = vec!["--remote".into(), client_address.into()];
    // A remote Codex TUI resumes with the thread's existing permissions.
    // Codex rejects an interactive permission preset on this path.
    if resume_thread.is_none() {
        client.push("--approve-for-me".into());
    }
    if let Some(model) = model {
        server.extend(["-c".into(), format!("model={model:?}")]);
        client.extend(["-m".into(), model.into()]);
    }
    for value in config {
        server.extend(["-c".into(), (*value).into()]);
    }
    (server, resume_args(client, resume_thread))
}

#[cfg(unix)]
fn wait_for_socket(socket: &std::path::Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if UnixStream::connect(socket).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

#[cfg(unix)]
fn monitor_with_key(
    socket: &std::path::Path,
    status: &str,
    key: Option<&str>,
    auth: Option<diagnostics::Auth>,
) {
    let Ok(stream) = UnixStream::connect(socket) else {
        return;
    };
    let Ok(mut stream) = websocket_handshake(stream, key) else {
        return;
    };
    // The app-server gates thread/settings/updated behind experimentalApi.
    let initialize = json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "remuda-butler", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }
    });
    if websocket_send_text(&mut stream, &initialize.to_string()).is_err() {
        return;
    }
    let mut model = "?".to_string();
    let mut next_request_id = 2_u64;
    let mut persistent_threads = HashSet::new();
    let mut subscribed_threads = HashSet::new();
    let mut resume_requests = HashMap::new();
    while let Ok(Some(message)) = websocket_read_text(&mut stream) {
        let Ok(event) = serde_json::from_str::<Value>(&message) else {
            continue;
        };
        if let Some(auth) = &auth {
            auth.observe(&event);
        }
        if event.get("id").and_then(Value::as_u64) == Some(1)
            && websocket_send_text(
                &mut stream,
                &json!({"method":"initialized","params":{}}).to_string(),
            )
            .is_err()
        {
            return;
        }
        if let Some(id) = event.get("id").and_then(Value::as_u64) {
            if let Some(thread_id) = resume_requests.remove(&id) {
                if event.get("result").is_some() {
                    subscribed_threads.insert(thread_id);
                }
            }
        }
        if event.get("method").and_then(Value::as_str) == Some("thread/started")
            && event
                .pointer("/params/thread/ephemeral")
                .and_then(Value::as_bool)
                != Some(true)
        {
            if let Some(thread_id) = event.pointer("/params/thread/id").and_then(Value::as_str) {
                persistent_threads.insert(thread_id.to_string());
            }
        }
        if event.get("method").and_then(Value::as_str) == Some("thread/status/changed") {
            if let (Some(thread_id), Some(status)) = (
                event.pointer("/params/threadId").and_then(Value::as_str),
                event.pointer("/params/status/type").and_then(Value::as_str),
            ) {
                let should_resume = matches!(status, "active" | "idle")
                    && persistent_threads.contains(thread_id)
                    && !subscribed_threads.contains(thread_id)
                    && !resume_requests.values().any(|id| id == thread_id);
                if should_resume {
                    let request_id = next_request_id;
                    next_request_id += 1;
                    let resume = json!({
                        "id": request_id,
                        "method": "thread/resume",
                        "params": {"threadId": thread_id, "excludeTurns": true}
                    });
                    resume_requests.insert(request_id, thread_id.to_string());
                    if websocket_send_text(&mut stream, &resume.to_string()).is_err() {
                        return;
                    }
                }
            }
        }
        if event.get("method").and_then(Value::as_str) == Some("thread/settings/updated")
            && !event
                .pointer("/params/threadId")
                .and_then(Value::as_str)
                .is_some_and(|id| persistent_threads.contains(id))
        {
            continue;
        }
        update_status(&event, &mut model, status);
    }
}

#[cfg(unix)]
/// ponytail: this small client supports local UDS handshakes and unfragmented
/// text frames only; it negotiates no extensions and does not reassemble fragments.
pub(crate) fn websocket_handshake(
    mut stream: UnixStream,
    supplied_key: Option<&str>,
) -> std::io::Result<UnixStream> {
    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    let key = match supplied_key {
        Some(key) => key.to_string(),
        None => {
            let mut nonce = [0; 16];
            std::fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
            base64(&nonce)
        }
    };
    let request = format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    let response = read_http_headers(&mut stream)?;
    let mut lines = response.split("\r\n");
    let status = lines.next().unwrap_or_default();
    if !(status.starts_with("HTTP/1.1 101 ") || status.starts_with("HTTP/1.0 101 ")) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("WebSocket upgrade refused: {status}"),
        ));
    }
    let headers: Vec<_> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if !header("upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        || !header("connection").is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
        })
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid WebSocket upgrade response headers",
        ));
    }
    let mut accept_input = key;
    accept_input.push_str(GUID);
    let expected = base64(&sha1(accept_input.as_bytes()));
    if header("sec-websocket-accept") != Some(expected.as_str()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid Sec-WebSocket-Accept value",
        ));
    }
    Ok(stream)
}

#[cfg(unix)]
fn read_http_headers(stream: &mut UnixStream) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        bytes.push(byte[0]);
        if bytes.len() > 8192 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "oversized WebSocket handshake headers",
            ));
        }
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(unix)]
pub(crate) fn websocket_send_text(stream: &mut UnixStream, text: &str) -> std::io::Result<()> {
    let payload = text.as_bytes();
    let mut header = vec![0x81];
    match payload.len() {
        len @ 0..=125 => header.push(0x80 | len as u8),
        len @ 126..=65535 => {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        }
        len => {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }
    let mut mask = [0; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut mask)?;
    stream.write_all(&header)?;
    stream.write_all(&mask)?;
    for (index, byte) in payload.iter().enumerate() {
        stream.write_all(&[*byte ^ mask[index % 4]])?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn websocket_read_text(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    const MAX_MESSAGE: u64 = 4 * 1024 * 1024;
    loop {
        let mut header = [0; 2];
        match stream.read_exact(&mut header) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        let fin = header[0] & 0x80 != 0;
        let opcode = header[0] & 0x0f;
        if header[0] & 0x70 != 0 || !fin {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "WebSocket extensions and fragmented frames are unsupported",
            ));
        }
        if header[1] & 0x80 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "server WebSocket frames must not be masked",
            ));
        }
        let mut length = (header[1] & 0x7f) as u64;
        match length {
            126 => {
                let mut extended = [0; 2];
                stream.read_exact(&mut extended)?;
                length = u16::from_be_bytes(extended) as u64;
            }
            127 => {
                let mut extended = [0; 8];
                stream.read_exact(&mut extended)?;
                length = u64::from_be_bytes(extended);
            }
            _ => {}
        }
        if length > MAX_MESSAGE || (opcode >= 8 && length > 125) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "oversized WebSocket frame",
            ));
        }
        let mut payload = vec![0; length as usize];
        stream.read_exact(&mut payload)?;
        match opcode {
            0x1 => {
                return String::from_utf8(payload)
                    .map(Some)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error));
            }
            0x8 => return Ok(None),
            0x9 => websocket_send_control(stream, 0xA, &payload)?,
            0xA => {}
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unsupported WebSocket opcode",
                ));
            }
        }
    }
}

#[cfg(unix)]
fn websocket_send_control(
    stream: &mut UnixStream,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    if payload.len() > 125 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "oversized WebSocket control frame",
        ));
    }
    let mut mask = [0; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut mask)?;
    stream.write_all(&[0x80 | opcode, 0x80 | payload.len() as u8])?;
    stream.write_all(&mask)?;
    for (index, byte) in payload.iter().enumerate() {
        stream.write_all(&[*byte ^ mask[index % 4]])?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sha1(input: &[u8]) -> [u8; 20] {
    let mut data = input.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut h = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in data.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (index, bytes) in block.as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_be_bytes(*bytes);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, word) in words.into_iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (value, add) in h.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut digest = [0; 20];
    for (chunk, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *chunk = word.to_be_bytes();
    }
    digest
}

#[cfg(any(unix, test))]
/// Publish a complete record as soon as Codex announces its thread.  Context
/// capacity is intentionally unknown until its first token-usage event: the
/// App Server does not include it in `thread/started`.
fn update_status(event: &Value, model: &mut String, status: &str) {
    match event.get("method").and_then(Value::as_str) {
        Some("thread/started") => {
            if event
                .pointer("/params/thread/ephemeral")
                .and_then(Value::as_bool)
                == Some(true)
            {
                return;
            }
            if let Some(value) = event
                .pointer("/params/thread/model")
                .and_then(Value::as_str)
            {
                *model = value.into();
            }
            write_status(status, model, "?", "?");
        }
        Some("thread/settings/updated") => {
            if let Some(value) = event
                .pointer("/params/threadSettings/model")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && *value != model.as_str())
            {
                *model = value.into();
                write_status(status, model, "?", "?");
            }
        }
        Some("thread/tokenUsage/updated") => {
            let usage = &event["params"]["tokenUsage"];
            let Some(window) = usage["modelContextWindow"].as_u64() else {
                return;
            };
            let last = &usage["last"];
            let used = ["inputTokens", "cachedInputTokens", "cacheWriteInputTokens"]
                .iter()
                .map(|key| last[*key].as_u64().unwrap_or(0))
                .sum::<u64>();
            write_status(status, model, &used.to_string(), &window.to_string());
        }
        _ => {}
    }
}

fn write_status(status: &str, model: &str, used: &str, window: &str) {
    let percent = match (used.parse::<u64>(), window.parse::<u64>()) {
        (Ok(used), Ok(window)) if window > 0 => (used * 100 / window).to_string(),
        _ => "?".into(),
    };
    let _ = std::fs::write(
        status,
        format!("MODEL:{model} CTX:{used} CTXWIN:{window} CTXPCT:{percent}\n"),
    );
}

fn fail(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("remuda: Codex TUI: {error}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;

    fn status_path(test: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("remuda-codex-{test}-{}", std::process::id()))
    }

    #[cfg(unix)]
    #[test]
    fn the_published_session_is_the_core_assigned_id() {
        let publish = publish_with(
            "/tmp/x/manifest.json",
            "nonce-1".into(),
            "01a1aba5-session".into(),
        )
        .expect("publish");
        assert_eq!(publish.nonce, "nonce-1");
        assert_eq!(publish.session, "01a1aba5-session");
        assert_eq!(
            publish.binding,
            std::path::Path::new("/tmp/x/manifest.json")
        );
        // Relative binding paths and unusable tokens stay binding_env errors.
        assert!(publish_with("manifest.json", "n".into(), "s".into()).is_err());
        assert!(publish_with("/tmp/x/manifest.json", String::new(), "s".into()).is_err());
        assert!(publish_with("/tmp/x/manifest.json", "n".into(), String::new()).is_err());
    }

    #[test]
    fn model_reaches_both_the_app_server_and_the_client() {
        assert_eq!(
            codex_args("unix://s", "unix://s", None, &[], None),
            (
                vec!["app-server".into(), "--listen".into(), "unix://s".into()],
                vec![
                    "--remote".into(),
                    "unix://s".into(),
                    "--approve-for-me".into()
                ],
            )
        );
        let (server, client) = codex_args("unix://s", "unix://s", Some("gpt-5.5"), &[], None);
        assert_eq!(server[3..], ["-c", "model=\"gpt-5.5\""]);
        assert_eq!(client[3..], ["-m", "gpt-5.5"]);
    }

    #[test]
    fn config_overrides_reach_only_the_app_server_after_the_model() {
        let config = ["a=1", r#"b={x="y"}"#];
        let (server, client) = codex_args("unix://s", "unix://s", Some("gpt-5.5"), &config, None);
        assert_eq!(
            server[3..],
            ["-c", "model=\"gpt-5.5\"", "-c", "a=1", "-c", r#"b={x="y"}"#]
        );
        assert_eq!(
            client,
            codex_args("unix://s", "unix://s", Some("gpt-5.5"), &[], None).1
        );
        let (server, client) = codex_args("unix://s", "unix://s", None, &config, None);
        assert_eq!(server[3..], ["-c", "a=1", "-c", r#"b={x="y"}"#]);
        assert_eq!(
            client,
            codex_args("unix://s", "unix://s", None, &[], None).1
        );
    }

    fn tui_args(
        status: &str,
        model: Option<&str>,
        config: Vec<&str>,
        binding: Option<&str>,
    ) -> TuiArgs {
        TuiArgs {
            status: status.into(),
            model: model.map(str::to_owned),
            config: config.into_iter().map(str::to_owned).collect(),
            binding: binding.map(str::to_owned),
            resume_thread: None,
        }
    }

    #[test]
    fn arguments_parse_status_then_model_then_config_overrides() {
        assert_eq!(
            parse_args(&["--status", "p"]),
            Some(tui_args("p", None, vec![], None))
        );
        assert_eq!(
            parse_args(&["--status", "p", "--model", "m"]),
            Some(tui_args("p", Some("m"), vec![], None))
        );
        assert_eq!(
            parse_args(&[
                "--status",
                "p",
                "--model",
                "m",
                "-c",
                "a=1",
                "-c",
                "b=--model"
            ]),
            Some(tui_args("p", Some("m"), vec!["a=1", "b=--model"], None))
        );
        assert_eq!(
            parse_args(&["--status", "p", "-c", "a=1"]),
            Some(tui_args("p", None, vec!["a=1"], None))
        );
    }

    #[test]
    fn recovery_launch_requires_an_exact_codex_uuid() {
        const THREAD: &str = "01a1abb6-d043-7d83-9bdc-31bb9e900278";
        let parsed = parse_args(&["--status", "p", "--resume-thread", THREAD])
            .expect("exact thread is accepted");
        assert_eq!(parsed.resume_thread.as_deref(), Some(THREAD));
        for invalid in ["last", "--last", "same-name", "../transcript.jsonl"] {
            assert!(parse_args(&["--status", "p", "--resume-thread", invalid]).is_none());
        }
        let (server, client) = codex_args(
            "unix://s",
            "unix://c",
            Some("gpt-5.5"),
            &["sandbox_mode=\"workspace-write\""],
            Some(THREAD),
        );
        assert_eq!(
            client,
            ["--remote", "unix://c", "-m", "gpt-5.5", "resume", THREAD,]
        );
        assert!(server.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
        assert!(!server.iter().any(|arg| arg == THREAD));
    }

    #[test]
    fn malformed_arguments_are_a_usage_error() {
        for args in [
            &[][..],
            &["--status"],
            &["--model", "m"],
            &["--status", "p", "--model"],
            &["--status", "p", "-c"],
            &["--status", "p", "-c", "a=1", "-c"],
            &["--status", "p", "--bogus"],
            &["--status", "p", "--help"],
        ] {
            assert_eq!(parse_args(args), None, "{args:?}");
        }
        assert_eq!(
            parse_args(&["--status", "p", "-c", "a=1", "--model", "m"]),
            Some(tui_args("p", Some("m"), vec!["a=1"], None))
        );
    }

    #[test]
    fn help_succeeds_without_spawning_codex_and_names_the_config_flag() {
        // Butler probes this output for `-c KEY=VALUE` to detect support.
        let help = remuda::cli_parse::parse(&cli_spec(), &["_codex_tui", "--help"]);
        assert!(help.text.contains("-c KEY=VALUE"));
        assert_eq!(
            format!("{:?}", run(&["--help"])),
            format!("{:?}", ExitCode::SUCCESS)
        );
    }

    #[test]
    fn thread_start_publishes_the_model_before_any_usage_event() {
        let path = status_path("thread-start");
        let _ = std::fs::remove_file(&path);
        let mut model = "?".to_string();
        update_status(
            &json!({"method":"thread/started","params":{"thread":{"model":"gpt-5.4"}}}),
            &mut model,
            &path.to_string_lossy(),
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "MODEL:gpt-5.4 CTX:? CTXWIN:? CTXPCT:?\n"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ephemeral_thread_does_not_replace_the_selected_model() {
        let path = status_path("ephemeral-thread");
        let _ = std::fs::remove_file(&path);
        let mut model = "gpt-5.6-sol".to_string();
        update_status(
            &json!({"method":"thread/started","params":{"thread":{"model":"gpt-5.6-luna","ephemeral":true}}}),
            &mut model,
            &path.to_string_lossy(),
        );
        assert_eq!(model, "gpt-5.6-sol");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn token_usage_replaces_unknown_context_with_real_capacity() {
        let path = status_path("token-usage");
        let _ = std::fs::remove_file(&path);
        let mut model = "gpt-5.4".to_string();
        update_status(
            &json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{
                "modelContextWindow":200000,
                "last":{"inputTokens":12000,"cachedInputTokens":3000,"cacheWriteInputTokens":0}
            }}}),
            &mut model,
            &path.to_string_lossy(),
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "MODEL:gpt-5.4 CTX:15000 CTXWIN:200000 CTXPCT:7\n"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn selected_model_is_published_before_any_thread_starts() {
        let path = status_path("selected-model-before-thread");
        let _ = std::fs::remove_file(&path);

        seed_status(&path.to_string_lossy(), Some("gpt-5.6-sol"));

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "MODEL:gpt-5.6-sol CTX:? CTXWIN:? CTXPCT:?\n"
        );
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn websocket_monitor_receives_thread_and_usage_notifications() {
        const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
        const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
        // Captured from Codex 0.156.0 after one prompt; retain the exact usage
        // payload shape so protocol drift is visible in this end-to-end test.
        const LIVE_USAGE_FRAME: &str = r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"01a0e074-2cc9-7800-b5cc-44c2d192d539","turnId":"01a0e074-545b-7f40-a9d7-23c60713d59f","tokenUsage":{"total":{"totalTokens":14250,"inputTokens":14245,"cachedInputTokens":11008,"cacheWriteInputTokens":0,"outputTokens":5,"reasoningOutputTokens":0},"last":{"totalTokens":14250,"inputTokens":14245,"cachedInputTokens":11008,"cacheWriteInputTokens":0,"outputTokens":5,"reasoningOutputTokens":0},"modelContextWindow":258400}},"emittedAtMs":1790472116912}"#;
        let socket_path = status_path("fake-websocket").with_extension("sock");
        let status_path = status_path("fake-websocket-status");
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_file(&status_path);
        let listener = UnixListener::bind(&socket_path).unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let request = test_read_http_headers(&mut stream);
            assert!(
                request.starts_with("GET / HTTP/1.1\r\n"),
                "not a WebSocket handshake: {request:?}"
            );
            assert!(request.contains(&format!("Sec-WebSocket-Key: {KEY}\r\n")));
            stream
                .write_all(format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {ACCEPT}\r\n\r\n"
                ).as_bytes())
                .unwrap();

            let initialize: Value =
                serde_json::from_str(&test_read_client_text(&mut stream)).unwrap();
            assert_eq!(initialize["id"], 1);
            assert_eq!(initialize["method"], "initialize");
            assert_eq!(
                initialize["params"]["capabilities"]["experimentalApi"],
                true
            );
            test_write_server_text(&mut stream, r#"{"id":1,"result":{}}"#);

            let initialized: Value =
                serde_json::from_str(&test_read_client_text(&mut stream)).unwrap();
            assert_eq!(initialized["method"], "initialized");
            test_write_server_text(
                &mut stream,
                r#"{"method":"thread/started","params":{"thread":{"id":"01a0e074-2cc9-7800-b5cc-44c2d192d539","model":"gpt-test-X","ephemeral":false}}}"#,
            );
            test_write_server_text(
                &mut stream,
                r#"{"method":"thread/status/changed","params":{"threadId":"01a0e074-2cc9-7800-b5cc-44c2d192d539","status":{"type":"active","activeFlags":[]}}}"#,
            );
            let resume: Value = serde_json::from_str(&test_read_client_text(&mut stream)).unwrap();
            assert_eq!(resume["id"], 2);
            assert_eq!(resume["method"], "thread/resume");
            assert_eq!(
                resume["params"]["threadId"],
                "01a0e074-2cc9-7800-b5cc-44c2d192d539"
            );
            assert_eq!(resume["params"]["excludeTurns"], true);
            test_write_server_text(
                &mut stream,
                r#"{"id":2,"result":{"thread":{"id":"01a0e074-2cc9-7800-b5cc-44c2d192d539","model":"gpt-test-X"}}}"#,
            );
            test_write_server_text(
                &mut stream,
                r#"{"method":"thread/status/changed","params":{"threadId":"01a0e074-2cc9-7800-b5cc-44c2d192d539","status":{"type":"idle"}}}"#,
            );
            test_write_server_text(
                &mut stream,
                r#"{"method":"thread/settings/updated","params":{"threadId":"01a0e074-2cc9-7800-b5cc-44c2d192d539","threadSettings":{"model":"gpt-test-Y"}}}"#,
            );
            test_write_server_text(
                &mut stream,
                r#"{"method":"thread/settings/updated","params":{"threadId":"background","threadSettings":{"model":"gpt-test-Z"}}}"#,
            );
            test_write_server_text(&mut stream, LIVE_USAGE_FRAME);
        });

        monitor_with_key(
            &socket_path,
            &status_path.to_string_lossy(),
            Some(KEY),
            None,
        );
        server.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&status_path).unwrap(),
            "MODEL:gpt-test-Y CTX:25253 CTXWIN:258400 CTXPCT:9\n"
        );
        let _ = std::fs::remove_file(socket_path);
        let _ = std::fs::remove_file(status_path);
    }

    #[cfg(unix)]
    fn test_read_http_headers(stream: &mut UnixStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
            assert!(bytes.len() <= 8192, "oversized fake handshake");
        }
        String::from_utf8(bytes).unwrap()
    }

    #[cfg(unix)]
    fn test_read_client_text(stream: &mut UnixStream) -> String {
        let mut header = [0; 2];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(header[0], 0x81, "expected a final text frame");
        assert_ne!(header[1] & 0x80, 0, "client frame must be masked");
        let mut len = (header[1] & 0x7f) as usize;
        if len == 126 {
            let mut extended = [0; 2];
            stream.read_exact(&mut extended).unwrap();
            len = u16::from_be_bytes(extended) as usize;
        }
        assert!(len < 65536, "fake message is unexpectedly large");
        let mut mask = [0; 4];
        stream.read_exact(&mut mask).unwrap();
        let mut payload = vec![0; len];
        stream.read_exact(&mut payload).unwrap();
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
        String::from_utf8(payload).unwrap()
    }

    #[cfg(unix)]
    fn test_write_server_text(stream: &mut UnixStream, text: &str) {
        let payload = text.as_bytes();
        if payload.len() < 126 {
            stream.write_all(&[0x81, payload.len() as u8]).unwrap();
        } else {
            stream.write_all(&[0x81, 126]).unwrap();
            stream
                .write_all(&(payload.len() as u16).to_be_bytes())
                .unwrap();
        }
        stream.write_all(payload).unwrap();
    }
}
