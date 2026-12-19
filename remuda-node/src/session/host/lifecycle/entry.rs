//! Explicit experimental executable entry; never called by daemon startup.
use crate::session::host::endpoint::api::{Manifest, Open, Request, Response, Role};
use crate::session::host::endpoint::channel::Channel;
use crate::session::host::endpoint::server::Server;
use crate::session::host::endpoint::unix::Endpoint;
use crate::session::host::endpoint::wire::{Hello, MAGIC, MAJOR, MAX_FRAME};
use crate::session::host::lifecycle::owned::{Owned, Staged};
use portable_pty::CommandBuilder;
use remuda_core::Size;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Launch {
    pub name: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub agent: String,
    pub rows: u16,
    pub cols: u16,
    pub env: Vec<(String, String)>,
}
fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
}
fn random() -> io::Result<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid("host entropy unavailable"))?;
    Ok(bytes)
}
pub(crate) fn run(path: &Path) -> io::Result<()> {
    let bytes = crate::session::host::endpoint::wire::read_bootstrap(&mut io::stdin().lock())?;
    let launch: Launch = serde_json::from_slice(&bytes).map_err(invalid)?;
    validate(&launch)?;
    // A host has its own process session; inherited bootstrap stdin closing
    // does not terminate the host or its child. No parent-death guard is used.
    if unsafe { libc::getsid(0) } != unsafe { libc::getpid() } && unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    let endpoint = Endpoint::bind(path)?;
    endpoint.nonblocking()?;
    let mut command = CommandBuilder::new(&launch.argv[0]);
    command.args(&launch.argv[1..]);
    command.cwd(&launch.cwd);
    command.env_clear();
    for (key, value) in &launch.env {
        command.env(key, value);
    }
    let staged = Staged::new(
        Owned::spawn(
            random()?,
            launch.name.clone(),
            command,
            Size::for_viewport(launch.cols, launch.rows),
        )
        .map_err(invalid)?,
    );
    let manifest = Manifest {
        schema: 1,
        identity: staged.host().identity(),
        name: launch.name,
        agent: launch.agent,
        cwd: launch.cwd,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(invalid)?;
    if bytes.len() > 8192 {
        return Err(invalid("host manifest byte budget"));
    }
    crate::platform::fs::atomic::write_atomic_lua_private(&path.join("session.json"), &bytes)?;
    let host = staged.publish();
    let server = Arc::new(Server::new(endpoint, host));
    // Commit precedes acknowledgement. A dead/stalled launcher must not kill
    // or block this discoverable host. At most one bounded (8 KiB) ACK task
    // exists; it holds no Session/parser/inventory lock.
    let _ = std::thread::Builder::new()
        .name("session-host-launch-ack".into())
        .spawn(move || {
            let mut output = io::stdout().lock();
            let _ = crate::session::host::endpoint::wire::write_frame(&mut output, &bytes)
                .and_then(|()| output.flush());
        });
    server.run()
}
/// Launch bounds. A hosted child inherits the daemon's environment (#713), so
/// these hold a real one with room to spare; together they fit one
/// [`remuda_core::host_wire::MAX_BOOTSTRAP`] frame even with JSON escaping.
const MAX_ARGS: usize = 4096;
const MAX_ARGV_BYTES: usize = 512 * 1024;
const MAX_ENV_VARS: usize = 4096;
const MAX_ENV_VALUE: usize = 128 * 1024;
const MAX_ENV_BYTES: usize = 512 * 1024;

/// No size floor here: the daemon's `Size` applies it unless the caller
/// opted out, as in-process; the terminal's geometry budget bounds both ends.
pub(in crate::session::host) fn validate(launch: &Launch) -> io::Result<()> {
    if let Some(reason) = refusal(launch) {
        return Err(invalid(format!("host-backed launch refused: {reason}")));
    }
    crate::session::host::terminal::prepare::Terminal::validate_geometry(
        launch.rows,
        launch.cols,
        1000,
    )
    .map_err(invalid)
}
struct LaunchLimit(fn(&Launch) -> bool, &'static str);

// First violation wins. Check counts before scanning individual entries.
const LAUNCH_LIMITS: &[LaunchLimit] = &[
    LaunchLimit(|launch| launch.name.is_empty(), "the session name is empty"),
    LaunchLimit(
        |launch| launch.name.len() > 64,
        "the session name is over 64 bytes",
    ),
    LaunchLimit(
        |launch| launch.name.chars().any(char::is_control),
        "the session name contains a control character",
    ),
    LaunchLimit(
        |launch| launch.argv.first().is_none_or(String::is_empty),
        "the command is empty",
    ),
    LaunchLimit(
        |launch| launch.argv.len() > MAX_ARGS,
        "the command has more than 4096 arguments",
    ),
    LaunchLimit(
        |launch| launch.argv.iter().map(String::len).sum::<usize>() > MAX_ARGV_BYTES,
        "the command is over 512 KiB",
    ),
    LaunchLimit(
        |launch| launch.agent.len() > 32,
        "the agent name is over 32 bytes",
    ),
    LaunchLimit(
        |launch| launch.cwd.len() > 1024,
        "the working directory is over 1024 bytes",
    ),
    LaunchLimit(
        |launch| !Path::new(&launch.cwd).is_absolute(),
        "the working directory is not absolute",
    ),
    LaunchLimit(
        |launch| launch.env.len() > MAX_ENV_VARS,
        "the environment has more than 4096 variables",
    ),
    LaunchLimit(
        |launch| {
            launch
                .env
                .iter()
                .any(|(key, _)| key.is_empty() || key.contains('=') || key.len() > 1024)
        },
        "an environment variable name is empty, contains '=', or is over 1024 bytes",
    ),
    LaunchLimit(
        |launch| {
            launch
                .env
                .iter()
                .any(|(_, value)| value.len() > MAX_ENV_VALUE)
        },
        "an environment variable value is over 128 KiB",
    ),
    LaunchLimit(
        |launch| {
            launch
                .env
                .iter()
                .any(|(key, _)| key.starts_with("REMUDA_SESSION_HOST_"))
        },
        "REMUDA_SESSION_HOST_* environment variables are reserved",
    ),
    LaunchLimit(
        |launch| {
            launch
                .env
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
                > MAX_ENV_BYTES
        },
        "the environment is over 512 KiB",
    ),
];

fn refusal(launch: &Launch) -> Option<&'static str> {
    LAUNCH_LIMITS
        .iter()
        .find_map(|LaunchLimit(exceeded, reason)| exceeded(launch).then_some(*reason))
}
pub(crate) fn manifest(path: &Path) -> io::Result<Manifest> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.join("session.json"))?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != unsafe { libc::geteuid() }
        || info.mode() & 0o7777 != 0o600
        || info.nlink() != 1
        || info.len() > 8192
    {
        return Err(invalid("private host manifest validation failed"));
    }
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(invalid("host manifest limit"));
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(invalid)?;
    if manifest.schema != 1 {
        return Err(invalid("unsupported host manifest schema"));
    }
    Ok(manifest)
}
pub(crate) struct Client {
    channel: Channel<std::os::unix::net::UnixStream>,
    capabilities: Vec<String>,
}
impl Client {
    pub fn peer_pid(&self) -> Option<libc::pid_t> {
        self.channel
            .socket()
            .and_then(crate::session::host::endpoint::unix::peer_pid)
    }
    pub fn open(path: &Path, role: Role) -> io::Result<Self> {
        // Expected intent comes from private local metadata, not server echo.
        let manifest = manifest(path)?;
        Self::open_expected(path, role, manifest.identity)
    }
    pub fn open_expected(
        path: &Path,
        role: Role,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(path, role, expected, &[])
    }
    pub fn open_viewport(
        path: &Path,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(
            path,
            Role::View,
            expected,
            &[crate::session::host::endpoint::api::TYPED_VIEW],
        )
    }
    pub fn open_recovering(
        path: &Path,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(
            path,
            Role::Control,
            expected,
            &[crate::session::host::endpoint::api::RETAINED_LEDGER],
        )
    }
    /// Daemon observations need Session activity; an older host refuses.
    pub fn open_observer(
        path: &Path,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(
            path,
            Role::View,
            expected,
            &[crate::session::host::endpoint::api::ACTIVITY],
        )
    }
    /// Human input must be negotiated before any grant reaches an old host.
    pub fn open_human(
        path: &Path,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(
            path,
            Role::Human,
            expected,
            &[crate::session::host::endpoint::api::HUMAN_INPUT],
        )
    }
    #[cfg(test)]
    pub fn open_human_without_capability(
        path: &Path,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        Self::open_with_capabilities(path, Role::Human, expected, &[])
    }
    pub fn open_inline(
        path: &Path,
        role: Role,
        expected: crate::session::host::endpoint::api::Identity,
    ) -> io::Result<Self> {
        use crate::session::host::endpoint::api::{INLINE_ADMISSION, WRITER_FENCE};
        let required = [INLINE_ADMISSION, WRITER_FENCE];
        let opened = Self::open_with_capabilities(path, role, expected.clone(), &required);
        if opened
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::Unsupported)
        {
            // The refusal can precede checking the session identity. Confirm
            // the expected host through its read-only base handshake before
            // classifying the reason as a capability gap.
            let missing = Self::open_expected(path, Role::View, expected)
                .is_ok_and(|viewer| required.iter().any(|capability| !viewer.offers(capability)));
            if !missing {
                return Err(invalid("host identity/protocol refusal"));
            }
        }
        opened
    }
    pub fn commit_inline(&mut self) -> io::Result<Response> {
        use crate::platform::clock::monotonic_millis;
        use std::time::{Duration, Instant};
        const BUDGET: Duration = Duration::from_millis(75);
        let expires_ms = monotonic_millis()?.saturating_add(BUDGET.as_millis() as u64);
        let until = Instant::now() + BUDGET;
        let request = Request::CommitInline { expires_ms };
        let bytes = serde_json::to_vec(&request).map_err(invalid)?;
        let result = self.channel.send_until(&bytes, until).and_then(|()| {
            serde_json::from_slice(&self.channel.receive_until(until)?).map_err(invalid)
        });
        if result.is_err() {
            // A lost reply must not let Lua advance to a revocation while the
            // host can still admit its preceding authorization.
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
        }
        result
    }
    fn open_with_capabilities(
        path: &Path,
        role: Role,
        expected: crate::session::host::endpoint::api::Identity,
        additional: &[&str],
    ) -> io::Result<Self> {
        let mut channel = crate::session::host::endpoint::unix::connect(path)?;
        let mut required = if role == Role::Control {
            vec![
                "inspect".into(),
                "controller-epoch-v1".into(),
                "input-act-v1".into(),
            ]
        } else {
            vec!["inspect".into()]
        };
        required.extend(additional.iter().map(|value| (*value).into()));
        let open = Open {
            protocol: Hello {
                magic: MAGIC,
                major: MAJOR,
                minor: 0,
                required,
            },
            role,
            expected: Some(expected.clone()),
        };
        channel.send(&serde_json::to_vec(&open).map_err(invalid)?)?;
        match serde_json::from_slice::<Response>(&channel.receive()?).map_err(invalid)? {
            Response::Opened {
                identity,
                minor: 0,
                capabilities,
                max_payload,
            } if identity == expected
                && capabilities.len() <= 16
                && capabilities.iter().all(|value| value.len() <= 64)
                && open
                    .protocol
                    .required
                    .iter()
                    .all(|required| capabilities.contains(required))
                && max_payload == 65_519 =>
            {
                Ok(Self {
                    channel,
                    capabilities,
                })
            }
            Response::Error { code } if code == "unsupported_protocol_or_capability" => Err(
                io::Error::new(io::ErrorKind::Unsupported, "host protocol or capability"),
            ),
            _ => Err(invalid("host identity/protocol refusal")),
        }
    }
    #[cfg(test)]
    pub fn send_fixture(&mut self, request: &Request) -> io::Result<()> {
        self.channel
            .send(&serde_json::to_vec(request).map_err(invalid)?)
    }
    /// Fenced acquisition where the host understands it; an older host gets
    /// the plain request it knows, since it would reject the new variant.
    /// Whether the host advertised `capability` in its Hello.
    pub fn offers(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }
    pub fn acquire(
        &mut self,
        writer: crate::session::host::endpoint::api::Writer,
    ) -> io::Result<Response> {
        if self
            .capabilities
            .iter()
            .any(|c| c == crate::session::host::endpoint::api::WRITER_FENCE)
        {
            self.request(&Request::AcquireWriter { writer })
        } else {
            self.request(&Request::Acquire)
        }
    }
    pub fn request(&mut self, request: &Request) -> io::Result<Response> {
        self.channel
            .send(&serde_json::to_vec(request).map_err(invalid)?)?;
        serde_json::from_slice(&self.channel.receive()?).map_err(invalid)
    }
}
pub(crate) fn command(path: &Path, operation: &str) -> io::Result<()> {
    let control = matches!(
        operation,
        "close" | "stop" | "hold" | "hold-input" | "rpc-control" | "rpc-session-control"
    );
    let mut client = Client::open(path, if control { Role::Control } else { Role::View })?;
    if control && !matches!(client.request(&Request::Acquire)?, Response::Granted { .. }) {
        return Err(invalid("controller acquisition refused"));
    }
    let response = match operation {
        "inspect" => client.request(&Request::Inspect)?,
        "rpc-session-view" | "rpc-session-control" => {
            let mut input = io::stdin().lock();
            loop {
                let bytes =
                    match crate::session::host::endpoint::wire::read_frame(&mut input, MAX_FRAME) {
                        Ok(bytes) => bytes,
                        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                        Err(error) => return Err(error),
                    };
                let request: Request = serde_json::from_slice(&bytes).map_err(invalid)?;
                let response = client.request(&request)?;
                serde_json::to_writer(io::stdout().lock(), &response).map_err(invalid)?;
                println!();
                io::stdout().flush()?;
            }
        }
        "rpc-view" | "rpc-control" => {
            let bytes = crate::session::host::endpoint::wire::read_frame(
                &mut io::stdin().lock(),
                MAX_FRAME,
            )?;
            let request: Request = serde_json::from_slice(&bytes).map_err(invalid)?;
            client.request(&request)?
        }
        "screen" => {
            let (generation, bytes, rows, cols) = screen(&mut client)?;
            use base64::Engine;
            serde_json::to_writer(io::stdout().lock(), &serde_json::json!({"generation": generation, "rows": rows, "cols": cols, "screen_base64": base64::engine::general_purpose::STANDARD.encode(bytes)})).map_err(invalid)?;
            println!();
            return Ok(());
        }
        "hold-input" => {
            let bytes = crate::session::host::endpoint::wire::read_frame(
                &mut io::stdin().lock(),
                MAX_FRAME,
            )?;
            let request: Request = serde_json::from_slice(&bytes).map_err(invalid)?;
            if !matches!(request, Request::Input { .. }) {
                return Err(invalid("hold-input requires an Input request"));
            }
            let admitted = client.request(&request)?;
            serde_json::to_writer(io::stdout().lock(), &admitted).map_err(invalid)?;
            println!();
            io::stdout().flush()?;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                client.request(&Request::Inspect)?;
            }
        }
        "close" => client.request(&Request::Close)?,
        "stop" => client.request(&Request::Stop)?,
        "hold" => {
            println!("controller-acquired");
            io::stdout().flush()?;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                client.request(&Request::Inspect)?;
            }
        }
        _ => return Err(invalid("expected inspect/close/stop/hold")),
    };
    serde_json::to_writer(io::stdout().lock(), &response).map_err(invalid)?;
    println!();
    Ok(())
}

fn snapshot_admission(client: &mut Client) -> io::Result<Response> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let response = client.request(&Request::Snapshot)?;
        if matches!(&response, Response::Error { code } if code == "snapshot_budget_busy")
            && std::time::Instant::now() < until
        {
            // Only a confirmed read-only pre-capture refusal is retried.
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        return Ok(response);
    }
}

fn screen(client: &mut Client) -> io::Result<(u64, Vec<u8>, u16, u16)> {
    use base64::Engine;
    if !client
        .capabilities
        .iter()
        .any(|value| value == "paged-screen-v1")
    {
        return Err(invalid("host lacks paged-screen-v1"));
    }
    let Response::Snapshot {
        snapshot,
        generation,
        bytes,
        pages,
        rows,
        cols,
    } = snapshot_admission(client)?
    else {
        return Err(invalid("snapshot refused; resync required"));
    };
    crate::session::host::terminal::prepare::Terminal::validate_geometry(rows, cols, 1000)
        .map_err(invalid)?;
    const PAGE: usize = crate::session::host::endpoint::api::PAGE_BYTES;
    if bytes > crate::session::host::endpoint::api::MAX_SNAPSHOT_BYTES
        || pages != bytes.div_ceil(PAGE)
    {
        return Err(invalid("snapshot allocation budget"));
    }
    let mut assembled = Vec::with_capacity(bytes);
    for index in 0..pages {
        let Response::Page {
            snapshot: reply,
            index: page,
            base64,
        } = client.request(&Request::Page { snapshot, index })?
        else {
            return Err(invalid("snapshot expired; resync required"));
        };
        if reply != snapshot || page != index || base64.len() > PAGE * 4 / 3 {
            return Err(invalid("snapshot page identity/limit"));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(base64)
            .map_err(invalid)?;
        if data.len() != (bytes - assembled.len()).min(PAGE) {
            return Err(invalid("snapshot page length"));
        }
        assembled.extend_from_slice(&data);
    }
    if !matches!(
        client.request(&Request::Acknowledge {
            snapshot,
            generation
        })?,
        Response::Ok
    ) {
        return Err(invalid("snapshot baseline expired"));
    }
    Ok((generation, assembled, rows, cols))
}

#[cfg(test)]
#[path = "entry_tests.rs"]
mod tests;
