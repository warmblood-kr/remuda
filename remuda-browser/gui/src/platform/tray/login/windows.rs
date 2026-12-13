use std::{io, os::windows::ffi::OsStrExt, path::Path};
use windows_sys::{
    w,
    Win32::{
        Foundation::ERROR_FILE_NOT_FOUND,
        System::Registry::{
            RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
            RRF_RT_REG_SZ,
        },
    },
};

const KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const ENTRY: *const u16 = w!("RemudaTray");

pub(in crate::platform::tray) fn status(cli: &Path) -> io::Result<bool> {
    registered(&command(cli)?)
}

pub(in crate::platform::tray) fn set(cli: &Path, enabled: bool) -> io::Result<()> {
    let command = command(cli)?;
    let code = match (registered(&command)?, enabled) {
        // SAFETY: The key and value names are NUL terminated and command owns
        // the indicated number of bytes for the duration of the call.
        (false, true) => unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                KEY,
                ENTRY,
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        },
        (true, false) => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, ENTRY) },
        _ => 0,
    };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn command(cli: &Path) -> io::Result<Vec<u16>> {
    let command: Vec<_> = "\""
        .encode_utf16()
        .chain(cli.as_os_str().encode_wide())
        .chain("\" tray\0".encode_utf16())
        .collect();
    if command.len() > 261 || command[..command.len() - 1].contains(&0) {
        return Err(io::Error::other(
            "The Remuda login command exceeds Windows startup limits",
        ));
    }
    Ok(command)
}

fn registered(expected: &[u16]) -> io::Result<bool> {
    let mut buffer = [0u16; 261];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: The buffer is writable for bytes bytes and all registry strings
    // point to NUL-terminated static data. No key handle escapes the call.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            ENTRY,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match code {
        ERROR_FILE_NOT_FOUND => Ok(false),
        0 if bytes as usize == expected.len() * 2 && buffer[..expected.len()] == *expected => {
            Ok(true)
        }
        0 => Err(io::Error::other(
            "A different Remuda login entry already exists",
        )),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

#[cfg(test)]
#[test]
fn quotes_the_stable_cli_path_in_the_login_command() {
    let cli = Path::new(r"C:\Program Files\Remuda\remuda.exe");
    let encoded = command(cli).unwrap();
    assert_eq!(
        String::from_utf16(&encoded).unwrap(),
        concat!(r#""C:\Program Files\Remuda\remuda.exe" tray"#, "\0")
    );
    assert!(command(Path::new(&"x".repeat(261))).is_err());
}
