//! Bounded daemon sampling and asynchronous status for the selected tree node.

use crate::cluster::queries::{resolve_call, ResolvedCall};
use remuda_client_core::node_status::displayable_version;
use remuda_core::protocol::{NodeMetrics, Request, ResourceUsage, Response};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use sysinfo::{Disks, System};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

type Sample = Option<(Instant, NodeMetrics)>;

pub(crate) fn metrics(
    host_storage: impl Fn() -> (Option<bool>, Option<bool>) + Send + 'static,
) -> Option<NodeMetrics> {
    // Requests only read the cache. Even a stalled disk query cannot block
    // daemon requests or start another sampler.
    static CACHE: OnceLock<Arc<Mutex<Sample>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        let cache = Arc::new(Mutex::new(None));
        let worker = Arc::clone(&cache);
        let _ = std::thread::Builder::new()
            .name("node-metrics".into())
            .spawn(move || sample_loop(&worker, host_storage));
        cache
    });
    let guard = cache.lock().ok()?;
    let (at, sample) = guard.as_ref()?;
    let mut sample = sample.clone();
    sample.age_ms = at.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    Some(sample)
}

fn sample_loop(cache: &Mutex<Sample>, host_storage: impl Fn() -> (Option<bool>, Option<bool>)) {
    let mut system = System::new();
    let mut disks = Disks::new();
    let mount = system_mount();
    let cli_path = std::env::current_exe()
        .ok()
        .as_deref()
        .map(super::executable::cli_sibling);
    let mut cli_build = None;
    system.refresh_cpu_usage();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    loop {
        let at = Instant::now();
        system.refresh_cpu_usage();
        system.refresh_memory();
        disks.refresh_list();
        let cli_version = cli_path.as_deref().and_then(|path| {
            let metadata = path.metadata().ok()?;
            let key = (metadata.modified().ok()?, metadata.len());
            if cli_build
                .as_ref()
                .is_none_or(|(last_key, version): &(_, Option<String>)| {
                    *last_key != key || version.is_none()
                })
            {
                cli_build = Some((key, installed_cli_version(path)));
            }
            cli_build.as_ref().and_then(|(_, version)| version.clone())
        });
        let (host_inventory_in_temp, host_sockets_in_temp) = host_storage();
        let sample = NodeMetrics {
            age_ms: 0,
            daemon_version: Some(crate::distribution::BUILD_VERSION.into()),
            cli_version,
            host_inventory_in_temp,
            host_sockets_in_temp,
            cpu_percent: (!system.cpus().is_empty())
                .then(|| system.global_cpu_usage())
                .filter(|usage| (0.0..=100.0).contains(usage))
                .map(|usage| usage.round() as u8),
            memory: system
                .total_memory()
                .checked_sub(system.used_memory())
                .and_then(|available| resource_usage(system.total_memory(), available)),
            system_disk: mount.as_ref().and_then(|mount| {
                disks
                    .iter()
                    .find(|disk| disk.mount_point() == mount)
                    .and_then(|disk| resource_usage(disk.total_space(), disk.available_space()))
            }),
        };
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((at, sample));
        }
        std::thread::sleep(SAMPLE_INTERVAL);
    }
}

// The CLI may have been replaced while the daemon kept running.
fn installed_cli_version(path: &Path) -> Option<String> {
    let output = crate::platform::process::run_sync(
        vec![path.to_str()?.to_owned(), "--version".into()],
        None,
        1.0,
        None,
        None,
    )
    .ok()?;
    if output.code != 0 || output.timed_out {
        return None;
    }
    let version = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .strip_prefix("remuda ")?;
    displayable_version(version).map(str::to_owned)
}

fn system_mount() -> Option<PathBuf> {
    #[cfg(unix)]
    return Some(PathBuf::from("/"));
    #[cfg(windows)]
    return std::env::var_os("SystemDrive").map(|mut drive| {
        drive.push("\\");
        PathBuf::from(drive)
    });
    #[cfg(not(any(unix, windows)))]
    return None;
}

fn resource_usage(total_bytes: u64, available_bytes: u64) -> Option<ResourceUsage> {
    if total_bytes == 0 {
        return None;
    }
    Some(ResourceUsage {
        used_bytes: total_bytes.checked_sub(available_bytes)?,
        total_bytes,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Local(PathBuf),
    Peer(String),
}

impl Node {
    pub fn local(path: &Path) -> Self {
        Self::Local(path.to_path_buf())
    }

    pub fn request(self) -> io::Result<Option<NodeMetrics>> {
        let response = match self {
            Self::Local(path) => crate::connection::local::request_with_timeout(
                &path,
                &Request::NodeStatus,
                Duration::from_secs(2),
            ),
            Self::Peer(peer) => request_peer(&peer, &Request::NodeStatus, Duration::from_secs(2)),
        }?;
        match response {
            Response::NodeStatus(sample) => Ok(sample),
            _ => Err(io::Error::other("node status unavailable")),
        }
    }

    pub fn agent_recovery(
        self,
        operation: remuda_core::workspace::agent_recovery::Operation,
    ) -> io::Result<Response> {
        let request = Request::AgentRecovery(operation);
        let timeout = Duration::from_secs(8);
        match self {
            Self::Local(path) => {
                crate::connection::local::request_with_timeout(&path, &request, timeout)
            }
            Self::Peer(peer) => request_peer(&peer, &request, timeout),
        }
    }

    pub fn force_close(self, name: String, instance_id: String) -> io::Result<Response> {
        let request = Request::ForceClose {
            name,
            instance_id,
            confirm: true,
        };
        let timeout = Duration::from_secs(8);
        match self {
            Self::Local(path) => {
                crate::connection::local::request_with_timeout(&path, &request, timeout)
            }
            Self::Peer(peer) => request_peer(&peer, &request, timeout),
        }
    }
}

pub(crate) fn request_peer(
    peer: &str,
    request: &Request,
    timeout: Duration,
) -> io::Result<Response> {
    let resolve = || match resolve_call(peer, None)? {
        ResolvedCall::Remote {
            fingerprint,
            address,
            pinned_static_key,
        } if fingerprint == peer => Ok((address, pinned_static_key)),
        _ => Err(io::Error::other("node identity changed")),
    };
    let (address, pinned_key) = resolve()?;
    let private_key = crate::cluster::identity::load_static_private_key()?;
    let response = crate::cluster::remote::ClusterClient::system()
        .with_request_timeout(timeout)
        .request(address, &pinned_key, &private_key, request)
        .map_err(io::Error::other)
        .and_then(|response| {
            if resolve()? != (address, pinned_key) {
                return Err(io::Error::other("node identity changed"));
            }
            Ok(response)
        });
    // Once a force-close is dispatched, losing the response or route proof
    // cannot establish that the process survived.
    if matches!(request, Request::ForceClose { .. }) {
        return Ok(response.unwrap_or(Response::Uncertain));
    }
    response
}

pub use remuda_client_core::node_status::{Details, Metric};

/// Node adapter for the shared status model; TUI callers retain the native default.
pub struct Status<Key = Node>(remuda_client_core::node_status::Status<Key>);

impl<Key> Default for Status<Key> {
    fn default() -> Self {
        Self(remuda_client_core::node_status::Status::default())
    }
}

impl Status<Node> {
    pub fn update(&mut self, node: Option<Node>) {
        self.0.update_with(node, Node::request);
    }

    pub fn unavailable() -> Details {
        remuda_client_core::node_status::unavailable()
    }
}

impl<Key> std::ops::Deref for Status<Key> {
    type Target = remuda_client_core::node_status::Status<Key>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<Key> std::ops::DerefMut for Status<Key> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
