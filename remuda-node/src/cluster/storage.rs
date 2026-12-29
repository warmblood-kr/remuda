//! Shared hardened local state-file operations used by cluster units.

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(windows)]
use std::fs::{self, File};
#[cfg(not(windows))]
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) fn lock_with_deadline(dir: &Path, timeout: Duration) -> io::Result<StateLock> {
    StateLock::lock_with_deadline(dir, timeout)
}

#[cfg(not(windows))]
pub(crate) fn cluster_state_dir() -> io::Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(
            std::env::var_os("HOME")
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?,
        )
        .join(".local/state"),
    };
    Ok(base.join("remuda"))
}

#[cfg(not(windows))]
pub(crate) fn create_private_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

#[cfg(windows)]
pub(crate) fn cluster_state_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|profile| !profile.is_empty())
                .map(|profile| {
                    PathBuf::from(profile)
                        .join("AppData/Local")
                        .into_os_string()
                })
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
    let dir = PathBuf::from(base).join("remuda");
    match fs::symlink_metadata(&dir) {
        Ok(_) => {
            check_base_directory(&dir)?;
            let cluster = dir.join("cluster");
            match fs::symlink_metadata(&cluster) {
                Ok(_) => verify_directory(&cluster)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(dir)
}

/// Check the base `remuda` directory that holds `cluster`. It also holds
/// other data (mods, the channel file, the update cache), so its ACL is never
/// changed here: only `cluster` inside it is private.
#[cfg(windows)]
pub(super) fn check_base_directory(dir: &Path) -> io::Result<()> {
    windows::check_base_directory(dir)
}

#[cfg(windows)]
pub(crate) fn create_private_directory(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
        if parent.file_name().is_some_and(|name| name == "remuda") {
            check_base_directory(parent)?;
        }
    }
    match windows::create_directory(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => verify_directory(dir),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub(crate) fn verify_directory(dir: &Path) -> io::Result<()> {
    let file = windows::open_for_check(dir, true, true)?;
    windows::validate_open_object(&file, dir, true)?;
    secure_known_children(dir)?;
    windows::secure_or_upgrade(&file, dir, true)?;
    Ok(())
}

#[cfg(windows)]
fn secure_known_children(dir: &Path) -> io::Result<()> {
    for name in [
        "identity.key",
        "identity.lock",
        "settings.json",
        "authorized_nodes.json",
        "join_tokens.json",
        "node.key",
    ] {
        let path = dir.join(name);
        match windows::open_for_check(&path, false, true) {
            Ok(file) => {
                windows::secure_or_upgrade(&file, &path, false)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn check_directory_type(dir: &Path) -> io::Result<()> {
    verify_directory(dir)
}

#[cfg(windows)]
pub(crate) fn check_private_file(file: &File, description: &str, path: &Path) -> io::Result<()> {
    windows::secure_or_upgrade(file, path, false)
        .map(|_| ())
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{description} {}: {error}", path.display()),
            )
        })
}

#[cfg(windows)]
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let file = windows::open_for_check(path, false, true)?;
            check_private_file(&file, "cluster state", path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    crate::platform::fs::atomic::write_atomic_private(path, bytes)
}

#[cfg(windows)]
pub(crate) struct StateLock(File);
#[cfg(windows)]
impl StateLock {
    pub(crate) fn acquire(dir: &Path) -> io::Result<Self> {
        Self::acquire_named(dir, "identity.lock")
    }

    pub(crate) fn acquire_named(dir: &Path, filename: &str) -> io::Result<Self> {
        let path = dir.join(filename);
        let file = windows::create_or_open_lock(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot open cluster lock at {}: {error}", path.display()),
            )
        })?;
        check_private_file(&file, "cluster lock", &path)?;
        file.lock()?;
        Ok(Self(file))
    }

    pub(super) fn lock_with_deadline(dir: &Path, timeout: Duration) -> io::Result<Self> {
        let path = dir.join("identity.lock");
        let file = windows::create_or_open_lock(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot open cluster lock at {}: {error}", path.display()),
            )
        })?;
        check_private_file(&file, "cluster lock", &path)?;
        lock_file_with_deadline(file, timeout)
    }
}
#[cfg(windows)]
impl Drop for StateLock {
    fn drop(&mut self) {
        drop(self.0.unlock());
    }
}

#[cfg(not(windows))]
pub(crate) fn verify_directory(dir: &Path) -> io::Result<()> {
    check_directory_type(dir)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    }
    let file = options.open(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        let expected_uid = unsafe { libc::geteuid() };
        if meta.uid() != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is owned by uid {}, expected {}; run chown {} {}",
                    dir.display(),
                    meta.uid(),
                    expected_uid,
                    expected_uid,
                    dir.display()
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} has loose permissions (mode {mode:04o}); run chmod 700 {}",
                    dir.display(),
                    dir.display()
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn check_directory_type(dir: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is a symlink; refusing (remove it to re-initialize)",
                dir.display()
            ),
        ));
    }
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a directory", dir.display()),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn check_private_file(file: &File, description: &str, path: &Path) -> io::Result<()> {
    check_private_metadata(&file.metadata()?, description, path)
}

#[cfg(not(windows))]
fn check_private_metadata(_meta: &fs::Metadata, description: &str, path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = _meta;
        let expected_uid = unsafe { libc::geteuid() };
        if meta.uid() != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{description} {} is owned by uid {}, expected {}; run chown {} {}",
                    path.display(),
                    meta.uid(),
                    expected_uid,
                    expected_uid,
                    path.display()
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o177 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{description} {} has loose permissions (mode {mode:04o}); run chmod 600 {}",
                    path.display(),
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::platform::fs::atomic::write_atomic_exact_mode(path, bytes, 0o600)
}

/// Verify an existing private directory without creating it.
pub(crate) fn verify_existing_directory(dir: &Path) -> io::Result<()> {
    verify_directory(dir)
}

/// Create `dir` private (0700, or the owner-only DACL) if missing, then verify it.
pub(crate) fn private_directory(dir: &Path) -> io::Result<()> {
    create_private_directory(dir)?;
    verify_directory(dir)
}

/// Create `path` empty and private if missing; an existing file must be private.
/// An existing file is only `lstat`ed, never opened: closing any descriptor of
/// a file drops this process's fcntl locks on it, SQLite's included.
#[cfg(not(windows))]
pub(crate) fn private_file(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    match options.open(path) {
        Ok(file) => return check_private_file(&file, "database file", path),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_existing_private_file(path)
}

/// Check an existing file without creating or opening it on Unix. Closing an
/// extra descriptor would drop this process's fcntl locks, SQLite's included.
#[cfg(not(windows))]
pub(crate) fn check_existing_private_file(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "database file {} is not a regular file; refusing",
                path.display()
            ),
        ));
    }
    check_private_metadata(&meta, "database file", path)
}

/// Create `path` empty and private if missing; an existing file gets the
/// owner-only DACL. Never truncates, so it is safe on a live SQLite file.
#[cfg(windows)]
pub(crate) fn private_file(path: &Path) -> io::Result<()> {
    match windows::create_new_file(path) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_existing_private_file(path)
}

#[cfg(windows)]
pub(crate) fn check_existing_private_file(path: &Path) -> io::Result<()> {
    let file = windows::open_for_check(path, false, true)?;
    check_private_file(&file, "database file", path)
}

const CLUSTER_INIT_MARKER: &str = "cluster-initialized";

pub(super) fn read_cluster_init_marker(state_dir: &Path) -> io::Result<Option<String>> {
    let path = state_dir.join(CLUSTER_INIT_MARKER);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is not a regular cluster initialization marker",
                    path.display()
                ),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    #[cfg(not(windows))]
    let file = {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        options.open(&path)?
    };
    #[cfg(windows)]
    let file = windows::open_for_read(&path)?;
    check_private_file(&file, "cluster initialization marker", &path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() != 50 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cluster initialization marker must contain one public fingerprint",
        ));
    }
    let mut bytes = Vec::with_capacity(50);
    file.take(51).read_to_end(&mut bytes)?;
    if !is_public_fingerprint(&bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cluster initialization marker contains an invalid fingerprint",
        ));
    }
    // The accepted byte set is ASCII, so this conversion cannot fail.
    Ok(Some(
        String::from_utf8(bytes).expect("validated ASCII fingerprint"),
    ))
}

pub(super) fn write_cluster_init_marker(state_dir: &Path, fingerprint: &str) -> io::Result<()> {
    if !is_public_fingerprint(fingerprint.as_bytes()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cluster initialization marker requires a public fingerprint",
        ));
    }
    atomic_write(&state_dir.join(CLUSTER_INIT_MARKER), fingerprint.as_bytes())
}

fn is_public_fingerprint(bytes: &[u8]) -> bool {
    bytes.len() == 50
        && bytes.starts_with(b"SHA256:")
        && bytes[7..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

#[cfg(not(windows))]
pub(crate) struct StateLock(File);
#[cfg(not(windows))]
impl StateLock {
    pub(crate) fn acquire(dir: &Path) -> io::Result<Self> {
        Self::acquire_named(dir, "identity.lock")
    }

    pub(crate) fn acquire_named(dir: &Path, filename: &str) -> io::Result<Self> {
        let path = dir.join(filename);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot open cluster lock at {}: {error}", path.display()),
            )
        })?;
        check_private_file(&file, "cluster lock", &path)?;
        file.lock()?;
        Ok(Self(file))
    }

    pub(super) fn lock_with_deadline(dir: &Path, timeout: Duration) -> io::Result<Self> {
        let path = dir.join("identity.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot open cluster lock at {}: {error}", path.display()),
            )
        })?;
        check_private_file(&file, "cluster lock", &path)?;
        lock_file_with_deadline(file, timeout)
    }
}
#[cfg(not(windows))]
impl Drop for StateLock {
    fn drop(&mut self) {
        drop(self.0.unlock());
    }
}

fn lock_file_with_deadline(file: File, timeout: Duration) -> io::Result<StateLock> {
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(StateLock(file)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "cluster state lock is busy",
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}
