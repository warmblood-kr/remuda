//! Concise, read-only inventories shared by the bare component commands.

use remuda::{
    distribution::{
        self,
        browser::inventory::{self, Installation, Latest},
    },
    packages,
};
use std::process::ExitCode;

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
    let channel = distribution::channel();
    let (apps, mods, latest_cli) = std::thread::scope(|scope| {
        let apps = scope.spawn(|| inventory::entries(&cli));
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
    print_table(
        [
            "COMPONENT",
            "STATUS",
            "INSTALLED",
            "AVAILABLE",
            "CHANNEL OR SOURCE",
        ],
        rows,
    );
    println!("Upgrade with remuda upgrade, remuda app NAME upgrade, or remuda mod upgrade NAME.");
    println!("See remuda app or remuda mod for installation commands.");
    ExitCode::SUCCESS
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
    match (entry.source.as_deref(), entry.reference.as_deref()) {
        (Some(source), Some(reference)) => format!("{source}@{reference}"),
        (Some(source), None) => source.into(),
        (None, _) => "-".into(),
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
