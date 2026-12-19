//! Directory-relative renames with explicit overwrite guarantees.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;

const NAME_MAX: usize = 255;

/// Names passed to the `*at` helpers must be one relative path component.
pub(crate) fn component_cstr(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes.len() > NAME_MAX
        || bytes == b"."
        || bytes == b".."
        || bytes.contains(&b'/')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a single relative component",
        ));
    }
    CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path component contains NUL"))
}

pub(crate) fn rename_noreplace(parent: &File, from: &OsStr, to: &OsStr) -> io::Result<()> {
    rename_noreplace_between(parent, from, parent, to)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
pub(crate) fn rename_noreplace_between(
    from_dir: &File,
    from: &OsStr,
    to_dir: &File,
    to: &OsStr,
) -> io::Result<()> {
    let from = component_cstr(from)?;
    let to = component_cstr(to)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        ) as libc::c_int
    };
    #[cfg(target_os = "macos")]
    let result = unsafe {
        renameatx_np(
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
            0x0000_0004,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOSYS) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "exclusive rename is unsupported by this kernel",
            ));
        }
        Err(error)
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub(crate) fn rename_noreplace_between(
    _from_dir: &File,
    from: &OsStr,
    _to_dir: &File,
    to: &OsStr,
) -> io::Result<()> {
    component_cstr(from)?;
    component_cstr(to)?;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "exclusive rename is unsupported on this platform",
    ))
}

#[cfg(target_os = "macos")]
pub(crate) fn exchange(from_dir: &File, from: &OsStr, to_dir: &File, to: &OsStr) -> io::Result<()> {
    let from = component_cstr(from)?;
    let to = component_cstr(to)?;
    // SAFETY: both directory descriptors and NUL-terminated names are live.
    if unsafe {
        renameatx_np(
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
            0x0000_0002,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn exchange(from_dir: &File, from: &OsStr, to_dir: &File, to: &OsStr) -> io::Result<()> {
    let from = component_cstr(from)?;
    let to = component_cstr(to)?;
    // SAFETY: directory descriptors and NUL-terminated names are live.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn renameatx_np(
        from_fd: libc::c_int,
        from: *const libc::c_char,
        to_fd: libc::c_int,
        to: *const libc::c_char,
        flags: libc::c_uint,
    ) -> libc::c_int;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_helpers_reject_non_single_components() {
        for bad in ["", ".", "..", "a/b", "/abs", "../x"] {
            assert!(component_cstr(OsStr::new(bad)).is_err(), "{bad:?}");
        }
        assert!(component_cstr(OsStr::new("ok")).is_ok());
        assert!(component_cstr(OsStr::new(&"a".repeat(NAME_MAX))).is_ok());
        assert!(component_cstr(OsStr::new(&"a".repeat(NAME_MAX + 1))).is_err());
        assert!(component_cstr(OsStr::new("a\0b")).is_err());
    }
}
