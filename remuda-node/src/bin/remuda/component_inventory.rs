//! Concise, read-only inventories shared by the bare component commands.

use remuda::{distribution::browser::inventory, packages};
use std::process::ExitCode;

pub(super) fn apps() -> ExitCode {
    let cli = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return super::fail(format!("cannot locate the Remuda CLI: {error}")),
    };
    let rows = inventory::entries(&cli).map(|entry| {
        use inventory::{Installation, Latest};
        let (status, installed) = match entry.installation {
            Installation::NotInstalled => ("not installed", "-".into()),
            Installation::Installed(version) => ("installed", version),
            Installation::Manual => ("installed (manual)", "unknown".into()),
            Installation::Unreadable => ("unavailable", "unknown".into()),
        };
        let latest = |release| match release {
            Latest::Published(version) => version,
            Latest::NotPublished => "not published".into(),
            Latest::Unavailable => "unavailable".into(),
            Latest::Unsupported => "unsupported platform".into(),
        };
        [
            entry.name.into(),
            status.into(),
            installed,
            latest(entry.stable),
            latest(entry.nightly),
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
    println!("Install with remuda app NAME install. See remuda app --help.");
    ExitCode::SUCCESS
}

pub(super) fn mods() -> ExitCode {
    let entries = match packages::inventory::entries() {
        Ok(entries) => entries,
        Err(error) => return super::fail(error),
    };
    let rows = entries.into_iter().map(|entry| {
        let status = if entry.installed.is_some() {
            "installed"
        } else {
            "not installed"
        };
        let latest = entry.latest.unwrap_or_else(|| {
            if entry.source.is_some() {
                "unavailable".into()
            } else {
                "untracked".into()
            }
        });
        let source = match (entry.source, entry.reference) {
            (Some(source), Some(reference)) => format!("{source}@{reference}"),
            (Some(source), None) => source,
            (None, _) => "-".into(),
        };
        [
            entry.name,
            status.into(),
            entry.installed.unwrap_or_else(|| "-".into()),
            latest,
            source,
        ]
    });
    print_table(["MOD", "STATUS", "INSTALLED", "LATEST", "SOURCE"], rows);
    println!("Install with remuda mod install OWNER/REPO. See remuda mod --help.");
    ExitCode::SUCCESS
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
