//! Bounded HTTPS reads for component indexes and packages.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(crate) fn https(
    url: &str,
    max: u64,
    timeout: Duration,
    accept: Option<&str>,
) -> Result<Vec<u8>, String> {
    if timeout.is_zero() {
        return Err("download timed out".into());
    }
    let timeout = format!("{:.3}", timeout.as_secs_f64().max(0.001));
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command.args([
        "-q",
        "-fsSL",
        "--max-time",
        &timeout,
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
    ]);
    if let Some(accept) = accept {
        command.args(["--header", accept]);
    }
    command
        .args(["--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run curl: {error}"))?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .expect("piped curl output")
        .take(max + 1)
        .read_to_end(&mut bytes);
    if !read.is_ok_and(|size| size as u64 <= max) {
        let _ = child.kill();
        let _ = child.wait();
        return Err("download failed or exceeded its size limit".into());
    }
    if !child.wait().is_ok_and(|status| status.success()) || bytes.is_empty() {
        return Err(format!("download failed: {url}"));
    }
    Ok(bytes)
}
