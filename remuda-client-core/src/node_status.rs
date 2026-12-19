//! Client-side sampling state and presentation for node metrics.
//! Callers supply the transport. This module never discovers or contacts a daemon.

use remuda_core::protocol::{NodeMetrics, ResourceUsage};
use std::{
    io,
    sync::mpsc,
    time::{Duration, Instant},
};

const STALE_AFTER: Duration = Duration::from_secs(15);

/// Accept only a bounded printable version for client display.
pub fn displayable_version(version: &str) -> Option<&str> {
    (!version.is_empty() && version.len() <= 200 && version.bytes().all(|b| b.is_ascii_graphic()))
        .then_some(version)
}

#[derive(Clone, Copy)]
pub struct Metric {
    pub label: &'static str,
    pub percent: Option<u8>,
    pub capacity: Option<ResourceUsage>,
}

impl Metric {
    fn for_capacity(label: &'static str, capacity: Option<ResourceUsage>) -> Self {
        let capacity =
            capacity.filter(|usage| usage.total_bytes > 0 && usage.used_bytes <= usage.total_bytes);
        let percent = capacity.map(|usage| {
            let used = u128::from(usage.used_bytes);
            let total = u128::from(usage.total_bytes);
            ((used * 100 + total / 2) / total) as u8
        });
        Self {
            label,
            percent,
            capacity,
        }
    }
}

pub struct Details {
    pub health: &'static str,
    pub age: Option<Duration>,
    pub stale: bool,
    pub metrics: [Metric; 3],
    pub daemon_version: Option<String>,
    pub cli_version: Option<String>,
    pub host_inventory_in_temp: Option<bool>,
    pub host_sockets_in_temp: Option<bool>,
}

impl Details {
    pub fn storage_lines(&self) -> [String; 2] {
        let suffix = if self.stale { " (stale)" } else { "" };
        [
            ("Host inventory", self.host_inventory_in_temp),
            ("Host sockets", self.host_sockets_in_temp),
        ]
        .map(|(label, location)| {
            let location = match location {
                Some(true) => "Temporary directory",
                Some(false) => "Outside temporary directory",
                None => return format!("{label}  unavailable"),
            };
            format!("{label}  {location}{suffix}")
        })
    }

    pub fn version_lines(&self) -> [String; 2] {
        let suffix = if self.stale { " (stale)" } else { "" };
        [
            ("Daemon (running)", self.daemon_version.as_deref()),
            ("CLI (installed)", self.cli_version.as_deref()),
        ]
        .map(
            |(label, version)| match version.and_then(displayable_version) {
                Some(version) => format!("{label}  {version}{suffix}"),
                None => format!("{label}  unavailable"),
            },
        )
    }
}

type Reply = (u64, Instant, io::Result<Option<NodeMetrics>>);

/// A single outstanding request, with generation checks when selection changes.
pub struct Status<Key> {
    node: Option<Key>,
    generation: u64,
    pending: Option<(Instant, mpsc::Receiver<Reply>)>,
    next: Option<Instant>,
    last: Option<(Instant, Option<NodeMetrics>)>,
    failed: bool,
}

impl<Key> Default for Status<Key> {
    fn default() -> Self {
        Self {
            node: None,
            generation: 0,
            pending: None,
            next: None,
            last: None,
            failed: false,
        }
    }
}

/// A status card when there is no usable connection.
pub fn unavailable() -> Details {
    Status::<()> {
        failed: true,
        ..Status::default()
    }
    .details()
}

impl<Key: Clone + PartialEq + Send + 'static> Status<Key> {
    pub fn update_with(
        &mut self,
        node: Option<Key>,
        fetch: impl FnOnce(Key) -> io::Result<Option<NodeMetrics>> + Send + 'static,
    ) {
        let now = Instant::now();
        if self.node != node {
            self.node = node;
            self.generation = self.generation.wrapping_add(1);
            self.next = None;
            self.last = None;
            self.failed = false;
        }
        if let Some((started, receiver)) = &self.pending {
            match receiver.try_recv() {
                Ok((generation, at, result)) => {
                    if generation == self.generation {
                        self.failed = result.is_err();
                        if let Ok(sample) = result {
                            self.last = Some((at, sample));
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if now.saturating_duration_since(*started) >= STALE_AFTER {
                        self.failed = true;
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.failed = true,
            }
            self.pending = None;
        }
        if self.next.is_some_and(|due| now < due) {
            return;
        }
        let Some(node) = self.node.clone() else {
            return;
        };
        let generation = self.generation;
        let (sender, receiver) = mpsc::channel();
        self.next = Some(now + Duration::from_secs(2));
        match std::thread::Builder::new()
            .name("node-status".into())
            .spawn(move || {
                let started = Instant::now();
                let _ = sender.send((generation, started, fetch(node)));
            }) {
            Ok(_) => self.pending = Some((now, receiver)),
            Err(_) => self.failed = true,
        }
    }

    pub fn details_for(&self, node: &Key) -> Details {
        if self.node.as_ref() == Some(node) {
            self.details()
        } else {
            Self::default().details()
        }
    }

    fn details(&self) -> Details {
        let last = self.last.as_ref();
        let elapsed = last
            .map(|(requested, _)| requested.elapsed())
            .unwrap_or_default();
        let sample = last.and_then(|(_, sample)| sample.as_ref());
        let age = sample.map(|sample| Duration::from_millis(sample.age_ms).saturating_add(elapsed));
        let expired = age.is_some_and(|age| age >= STALE_AFTER);
        let stale = expired || self.failed || elapsed >= STALE_AFTER;
        let health = match last {
            None if self.failed => "Status unavailable",
            None => "Checking daemon…",
            Some(_) if self.failed || elapsed >= STALE_AFTER => "Daemon status stale",
            Some(_) if expired => "Daemon reachable · metrics stale",
            Some(_) if sample.is_none() => "Daemon reachable · sampling metrics…",
            Some(_) => "Daemon reachable",
        };
        Details {
            health,
            age,
            stale,
            daemon_version: sample.and_then(|sample| sample.daemon_version.clone()),
            cli_version: sample.and_then(|sample| sample.cli_version.clone()),
            host_inventory_in_temp: sample.and_then(|sample| sample.host_inventory_in_temp),
            host_sockets_in_temp: sample.and_then(|sample| sample.host_sockets_in_temp),
            metrics: [
                Metric {
                    label: "CPU",
                    percent: sample
                        .and_then(|s| s.cpu_percent)
                        .filter(|percent| *percent <= 100),
                    capacity: None,
                },
                Metric::for_capacity("Memory", sample.and_then(|s| s.memory)),
                Metric::for_capacity("System disk", sample.and_then(|s| s.system_disk)),
            ],
        }
    }

    pub fn lines(&self) -> [String; 8] {
        let details = self.details();
        let health = details.age.map_or_else(
            || details.health.into(),
            |age| format!("{} · updated {}s ago", details.health, age.as_secs()),
        );
        let suffix = if details.stale { " (stale)" } else { "" };
        let [daemon, cli] = details.version_lines();
        let [cpu, memory, disk] = details.metrics.map(|metric| match metric.percent {
            Some(percent) => format!("{}  {percent}%{suffix}", metric.label),
            None => format!("{}  unavailable", metric.label),
        });
        let [inventory, sockets] = details.storage_lines();
        [health, daemon, cli, cpu, memory, disk, inventory, sockets]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_reply_cannot_populate_another_node_and_old_samples_are_stale() {
        let now = Instant::now();
        let a = "a";
        let b = "b";
        let sample = NodeMetrics {
            age_ms: 20_000,
            host_inventory_in_temp: Some(false),
            host_sockets_in_temp: Some(true),
            daemon_version: Some("daemon-build".into()),
            cli_version: Some("cli-build".into()),
            cpu_percent: Some(18),
            memory: Some(ResourceUsage {
                used_bytes: 50,
                total_bytes: 100,
            }),
            system_disk: None,
        };
        let (send, receive) = mpsc::channel();
        send.send((0, now, Ok(Some(sample.clone())))).unwrap();
        let mut status = Status {
            node: Some(a),
            pending: Some((now, receive)),
            ..Status::default()
        };
        status.update_with(Some(b), |_| Err(io::Error::other("offline")));
        assert!(status.details_for(&b).age.is_none());
        assert_eq!(status.details_for(&b).metrics[0].percent, None);

        status.last = Some((now, Some(sample)));
        let details = status.details_for(&b);
        assert!(details.stale);
        assert_eq!(
            details.version_lines(),
            [
                "Daemon (running)  daemon-build (stale)",
                "CLI (installed)  cli-build (stale)",
            ]
        );
        assert_eq!(
            details.storage_lines(),
            [
                "Host inventory  Outside temporary directory (stale)",
                "Host sockets  Temporary directory (stale)",
            ]
        );
        assert_eq!(details.metrics[0].percent, Some(18));
        assert_eq!(details.metrics[1].percent, Some(50));
        assert_eq!(details.metrics[2].percent, None);
    }
}
