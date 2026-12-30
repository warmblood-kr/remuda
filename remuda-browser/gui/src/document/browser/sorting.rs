use super::{drive_file_size, DriveEntry};
use chrono::{DateTime, Local};
use std::cmp::Ordering;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Key {
    #[default]
    Name,
    Modified,
    Size,
}

#[derive(Default)]
pub(super) struct Sort {
    pub key: Key,
    pub descending: bool,
}

impl Sort {
    pub const OPTIONS: [(Key, &'static str); 3] = [
        (Key::Name, "Name"),
        (Key::Modified, "Modified"),
        (Key::Size, "Size"),
    ];

    pub fn select(&mut self, key: Key) {
        self.descending = if self.key == key {
            !self.descending
        } else {
            key != Key::Name
        };
        self.key = key;
    }

    fn compare<T: Ord>(&self, a: Option<T>, b: Option<T>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) if self.descending => b.cmp(&a),
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            _ => Ordering::Equal,
        }
    }

    pub fn order(&self, entries: &mut [&DriveEntry]) {
        entries.sort_unstable_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| match self.key {
                    Key::Name => self.compare(Some(&a.name), Some(&b.name)),
                    Key::Size => self.compare(a.size, b.size),
                    Key::Modified => self.compare(modified(a), modified(b)),
                })
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.uri.cmp(&b.uri))
        });
    }
}

fn modified(entry: &DriveEntry) -> Option<DateTime<chrono::Utc>> {
    DateTime::from_timestamp(i64::try_from(entry.mtime.filter(|&t| t != 0)?).ok()?, 0)
}

pub(super) fn metadata(entry: &DriveEntry) -> Option<String> {
    if entry.is_directory {
        return None;
    }
    let size = entry.size.map(drive_file_size);
    let date =
        modified(entry).map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string());
    match (size, date) {
        (Some(s), Some(d)) => Some(format!("{s} · {d}")),
        (s, d) => s.or(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorting_keeps_folders_first_ties_stable_and_unknowns_last() {
        let file = |name: &str, size, mtime| DriveEntry {
            name: name.into(),
            uri: format!("remuda:///{name}"),
            is_directory: false,
            size,
            mtime,
        };
        let folder = DriveEntry {
            is_directory: true,
            ..file("z", None, None)
        };
        let a = file("a", Some(1024), Some(1_700_000_000));
        let b = file("b", Some(0), Some(1_800_000_000));
        let c = file("c", Some(3), b.mtime);
        let old = file("old", None, None);
        let mut entries = [&old, &c, &a, &folder, &b];
        let mut sort = Sort::default();
        for (key, expected) in [
            (Key::Modified, ["z", "b", "c", "a", "old"]),
            (Key::Modified, ["z", "a", "b", "c", "old"]),
            (Key::Size, ["z", "a", "c", "b", "old"]),
            (Key::Size, ["z", "b", "c", "a", "old"]),
            (Key::Name, ["z", "a", "b", "c", "old"]),
            (Key::Name, ["z", "old", "c", "b", "a"]),
        ] {
            sort.select(key);
            sort.order(&mut entries);
            assert_eq!(entries.map(|e| e.name.as_str()), expected);
        }
        assert!(metadata(&a).unwrap().starts_with("1.0 KiB · 2023-"));
        assert!(metadata(&b).unwrap().starts_with("0 B · "));
        assert_eq!(metadata(&folder), None);
        assert_eq!(metadata(&old), None);
        assert_eq!(metadata(&file("invalid", None, Some(u64::MAX))), None);
    }
}
