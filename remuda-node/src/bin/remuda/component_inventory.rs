//! Concise, read-only inventories shared by the bare component commands.

use remuda::workspace::onboarding::{self, LocalNode, UpdateRow, UpdateStatus};
use remuda::{
    distribution::{
        self,
        browser::inventory::{self, Installation, Latest},
    },
    packages,
};
use std::{path::Path, process::ExitCode};

pub(super) fn apps() -> ExitCode {
    let cli = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return super::fail(format!("cannot locate the Remuda CLI: {error}")),
    };
    let rows = inventory::entries(&cli).map(|entry| {
        let (status, installed) = app_status(&entry);
        [
            entry.name.into(),
            status.into(),
            installed.into(),
            entry.stable.label().into(),
            entry.nightly.label().into(),
            entry.channel,
        ]
    });
    print_table(
        [
            "APP",
            "STATUS",
            "INSTALLED",
            "LATEST STABLE",
            "LATEST NIGHTLY",
            "UPDATE CHANNEL",
        ],
        rows,
    );
    println!("Use remuda app NAME install or remuda app NAME upgrade.");
    ExitCode::SUCCESS
}

pub(super) fn mods() -> ExitCode {
    let entries = match packages::inventory::entries() {
        Ok(entries) => entries,
        Err(error) => return super::fail(error),
    };
    let rows = entries.into_iter().map(|entry| {
        let status = entry.status().into();
        let latest = mod_latest(&entry).to_owned();
        let source = mod_source(&entry);
        [
            entry.name,
            status,
            entry.installed.unwrap_or_else(|| "-".into()),
            latest,
            source,
        ]
    });
    print_table(["MOD", "STATUS", "INSTALLED", "LATEST", "SOURCE"], rows);
    println!("Use remuda mod install OWNER/REPO or remuda mod upgrade NAME.");
    ExitCode::SUCCESS
}

pub(super) fn upgrades() -> ExitCode {
    let cli = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return super::fail(format!("cannot locate the Remuda CLI: {error}")),
    };
    print_table(
        [
            "COMPONENT",
            "STATUS",
            "INSTALLED",
            "AVAILABLE",
            "CHANNEL OR SOURCE",
        ],
        upgrade_rows(&cli),
    );
    println!("Upgrade with remuda upgrade, remuda app NAME upgrade, or remuda mod upgrade NAME.");
    println!("See remuda app or remuda mod for installation commands.");
    ExitCode::SUCCESS
}

fn upgrade_rows(cli: &Path) -> Vec<[String; 5]> {
    let channel = distribution::channel();
    let (apps, mods, latest_cli) = std::thread::scope(|scope| {
        let apps = scope.spawn(|| inventory::entries(cli));
        let mods = scope.spawn(packages::inventory::entries);
        let latest = cli_latest(&channel);
        (
            apps.join().expect("app inventory worker"),
            mods.join().expect("mod inventory worker"),
            latest,
        )
    });
    let cli_version = distribution::VERSION;
    let mut rows = vec![[
        "cli".into(),
        version_status(Some(cli_version), &latest_cli).into(),
        cli_version.into(),
        latest_cli.label().into(),
        channel,
    ]];
    rows.extend(apps.into_iter().map(|entry| {
        let (status, installed) = app_status(&entry);
        let (release, channel) = available_app_release(&entry);
        [
            format!("app {}", entry.name),
            status.into(),
            installed.into(),
            release.label().into(),
            channel.into(),
        ]
    }));
    match mods {
        Ok(mods) => rows.extend(mods.into_iter().map(|entry| {
            [
                format!("mod {}", entry.name),
                entry.status().into(),
                entry.installed.as_deref().unwrap_or("-").into(),
                mod_latest(&entry).into(),
                mod_source(&entry),
            ]
        })),
        Err(error) => eprintln!("remuda: mod inventory: {error}"),
    }
    rows
}

pub(super) fn status(server: &str, socket: &Path, json: bool) -> ExitCode {
    let cli = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return super::fail(error),
    };
    let report = update_status(server, socket, &cli);
    if json {
        println!(
            "{}",
            serde_json::to_string(&report).expect("update status is serializable")
        );
    } else {
        println!("Remuda updates · {server}");
        println!(
            "Daemon (installed): {}",
            report.installed_daemon.as_deref().unwrap_or("unknown")
        );
        println!("Daemon state: {}", report.running_daemon);
        if let Some(butler) = report.running_butler.as_deref() {
            println!(
                "Butler (running): {}",
                if butler.is_empty() {
                    "inactive"
                } else {
                    butler
                }
            );
        }
        if let Some(prepare) = report.auto_prepare.as_ref() {
            println!(
                "Automatic preparation: {}",
                if prepare.enabled { "on" } else { "off" },
            );
            if let Some(result) = prepare.result.as_deref() {
                println!("Preparation: {result}");
            }
            if let Some(candidate) = prepare.selection.as_ref() {
                let result = if candidate.active == Some(true) {
                    "Active"
                } else {
                    "Prepared"
                };
                println!("{result} Node {}", candidate.node_build);
                if let Some(butler) = candidate.butler_release.as_deref() {
                    println!("{result} Butler {butler}");
                }
                if candidate.verification_pending {
                    println!("The previous activation still needs verification.");
                }
                if candidate.can_apply {
                    println!("Use remuda daemon apply {}.", candidate.id);
                }
            }
        }
        if let Some(next) = report.activation.as_deref() {
            println!("{next}");
        }
        print_table(
            [
                "COMPONENT",
                "STATUS",
                "INSTALLED",
                "AVAILABLE",
                "CHANNEL OR SOURCE",
            ],
            report.components.into_iter().map(UpdateRow::into_columns),
        );
        println!("Use remuda upgrade, remuda daemon upgrade, remuda app NAME upgrade, or remuda mod upgrade NAME.");
    }
    ExitCode::SUCCESS
}

fn update_status(server: &str, socket: &Path, cli: &Path) -> UpdateStatus {
    let node = onboarding::local_node(socket, Some(cli));
    let (installed_daemon, daemon_row) = daemon_inventory(cli);
    let activation = match (&node, installed_daemon.as_deref()) {
        (LocalNode::Running(Some(build)), Some(installed)) if build != installed => Some(
            if cfg!(windows) {
                "Restart pending. The running daemon and its sessions are still on the old build."
            } else {
                "Activation pending. Run remuda reload --check to check if sessions can stay open."
            }
            .into(),
        ),
        _ => None,
    };
    let mut components: Vec<_> = upgrade_rows(cli)
        .into_iter()
        .map(UpdateRow::from_columns)
        .collect();
    components.insert(1, daemon_row);
    let running_butler = match node {
        LocalNode::Running(_) => remuda::script::running_butler_release(socket),
        _ => None,
    };
    let mut auto_prepare = distribution::prepare_schedule::status().ok();
    if let Some(candidate) = auto_prepare
        .as_mut()
        .and_then(|state| state.selection.as_mut())
    {
        let target = candidate.node_build.as_str();
        let active = !candidate.verification_pending
            && matches!(&node, LocalNode::Running(Some(build)) if build == target)
            && installed_daemon.as_deref() == Some(target)
            && candidate
                .butler_release
                .as_ref()
                .is_none_or(|wanted| running_butler.as_ref() == Some(wanted));
        candidate.active = Some(active);
        candidate.can_apply &=
            matches!(&node, LocalNode::Running(Some(_))) && installed_daemon.is_some() && !active;
    }
    UpdateStatus {
        server: server.to_owned(),
        running_daemon: node.description().to_owned(),
        running_butler,
        installed_daemon,
        auto_prepare,
        #[cfg(unix)]
        rollout: distribution::rollout::controller::overview().ok().flatten(),
        #[cfg(not(unix))]
        rollout: None,
        activation,
        components,
    }
}

fn daemon_inventory(cli: &Path) -> (Option<String>, UpdateRow) {
    let channel = distribution::daemon_channel();
    let latest = cli_latest(&channel);
    let companion = remuda::daemon::executable::companion(cli);
    let installed = match &companion {
        Ok(Some(path)) => remuda::process::run_version_probe(path)
            .ok()
            .filter(|output| output.code == 0)
            .and_then(|output| {
                let line = std::str::from_utf8(&output.stdout).ok()?.lines().next()?;
                Some(line.strip_prefix("remuda ")?.to_owned())
            }),
        Ok(None) if !distribution::cli_only() => Some(distribution::BUILD_VERSION.to_owned()),
        _ => None,
    };
    let version = installed
        .as_deref()
        .map(|build| build.split_once('+').map_or(build, |(version, _)| version));
    let status = match (&companion, version) {
        (Err(_) | Ok(Some(_)), None) => "installation unavailable",
        _ => version_status(version, &latest),
    };
    let row = UpdateRow::from_columns([
        "daemon".into(),
        status.into(),
        installed.clone().unwrap_or_else(|| "-".into()),
        latest.label().into(),
        channel,
    ]);
    (installed, row)
}

fn cli_latest(channel: &str) -> Latest {
    if !distribution::cli_release_supported() {
        return Latest::Unsupported;
    }
    match distribution::published_cli_version(channel) {
        Ok(Some(version)) => Latest::Published(version),
        Ok(None) => Latest::NotPublished,
        Err(_) => Latest::Unavailable,
    }
}

fn app_status(entry: &inventory::Entry) -> (&'static str, &str) {
    let (latest, _) = available_app_release(entry);
    match &entry.installation {
        Installation::NotInstalled => (version_status(None, latest), "-"),
        Installation::Installed(version) => (version_status(Some(version), latest), version),
        Installation::Manual => ("manual install", "unknown"),
        Installation::Unreadable => ("installation unavailable", "unknown"),
    }
}

fn available_app_release(entry: &inventory::Entry) -> (&Latest, &str) {
    let preferred = entry.preferred();
    if matches!(&entry.installation, Installation::NotInstalled)
        && !matches!(preferred, Latest::Published(_))
    {
        if matches!(&entry.stable, Latest::Published(_)) {
            return (&entry.stable, "stable");
        }
        if matches!(&entry.nightly, Latest::Published(_)) {
            return (&entry.nightly, "nightly");
        }
    }
    (preferred, &entry.channel)
}

fn version_status(installed: Option<&str>, latest: &Latest) -> &'static str {
    match (installed, latest) {
        (None, Latest::Published(_)) => "installable",
        (Some(current), Latest::Published(version)) if distribution::is_newer(version, current) => {
            "upgrade available"
        }
        (Some(current), Latest::Published(version)) if current == version => "current",
        (Some(_), Latest::Published(_)) => "local newer",
        (_, Latest::NotPublished) => "not published",
        (_, Latest::Unsupported) => "unsupported platform",
        (_, Latest::Unavailable) => "unavailable",
    }
}

fn mod_source(entry: &packages::inventory::Entry) -> String {
    match (
        entry.source.as_deref(),
        entry.reference.as_deref(),
        entry.channel,
    ) {
        (Some(source), Some(reference), _) => format!("{source}@{reference}"),
        (Some(source), None, Some(channel)) => format!("{source} ({channel})"),
        (Some(source), None, None) => source.into(),
        (None, _, _) => "-".into(),
    }
}

fn mod_latest(entry: &packages::inventory::Entry) -> &str {
    entry
        .latest
        .as_deref()
        .unwrap_or(if entry.source.is_some() {
            "unavailable"
        } else {
            "untracked"
        })
}

fn print_table<const N: usize>(headers: [&str; N], rows: impl IntoIterator<Item = [String; N]>) {
    use remuda::terminal::text::strip_terminal_controls;
    use unicode_width::UnicodeWidthStr;
    let rows: Vec<_> = std::iter::once(headers.map(str::to_owned))
        .chain(
            rows.into_iter()
                .map(|row| row.map(|cell| strip_terminal_controls(&cell).into_owned())),
        )
        .collect();
    let mut widths = [0; N];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    for row in rows {
        if let Some((last, columns)) = row.split_last() {
            for (cell, width) in columns.iter().zip(widths) {
                print!("{cell}{:padding$}", "", padding = width - cell.width() + 2);
            }
            println!("{last}");
        }
    }
}
