//! Bounded HTTPS reads for component indexes and packages.

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::update_progress;

pub(crate) fn https(
    url: &str,
    max: u64,
    timeout: Duration,
    accept: Option<&str>,
) -> Result<Vec<u8>, String> {
    read_https(url, max, timeout, accept, None)
}

/// The expected package size, when supplied by the verified package manifest,
/// takes precedence over the server's Content-Length.
pub(crate) fn package(
    url: &str,
    max: u64,
    timeout: Duration,
    expected_size: Option<u64>,
) -> Result<Vec<u8>, String> {
    let progress = update_progress::enabled().then(|| Transfer::new(max, expected_size));
    read_https(url, max, timeout, None, progress)
}

fn read_https(
    url: &str,
    max: u64,
    timeout: Duration,
    accept: Option<&str>,
    mut progress: Option<Transfer>,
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
    if let Some(headers) = progress
        .as_ref()
        .and_then(|transfer| transfer.headers.as_ref())
    {
        command.arg("--dump-header").arg(headers.as_os_str());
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
    let mut body = child
        .stdout
        .take()
        .expect("piped curl output")
        .take(max + 1);
    let read = if let Some(transfer) = progress.as_mut() {
        transfer.read(&mut body, &mut bytes)
    } else {
        body.read_to_end(&mut bytes)
    };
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

struct Transfer {
    max: u64,
    total: Option<u64>,
    headers: Option<tempfile::TempPath>,
}

impl Transfer {
    fn new(max: u64, expected_size: Option<u64>) -> Self {
        // Close the handle before curl opens it for writing, including on Windows.
        let headers = expected_size
            .is_none()
            .then(|| tempfile::NamedTempFile::new().ok())
            .flatten()
            .map(tempfile::NamedTempFile::into_temp_path);
        Self {
            max,
            total: expected_size,
            headers,
        }
    }

    fn read(&mut self, body: &mut impl Read, bytes: &mut Vec<u8>) -> io::Result<usize> {
        self.report(0);
        let mut buffer = [0; 64 * 1024];
        let mut last_report = Instant::now();
        loop {
            let count = body.read(&mut buffer)?;
            if count == 0 {
                self.report(bytes.len() as u64);
                return Ok(bytes.len());
            }
            bytes.extend_from_slice(&buffer[..count]);
            if self.headers.is_some() {
                // Curl writes the final headers before delivering the first body bytes.
                // Only a bounded header read is needed, even through redirects.
                self.total = self
                    .headers
                    .take()
                    .and_then(|path| std::fs::File::open(&*path).ok())
                    .and_then(|file| {
                        let mut header = String::new();
                        file.take(64 * 1024).read_to_string(&mut header).ok()?;
                        content_length(&header, self.max)
                    });
                self.report(bytes.len() as u64);
                last_report = Instant::now();
            } else if last_report.elapsed() >= Duration::from_millis(100) {
                self.report(bytes.len() as u64);
                last_report = Instant::now();
            }
        }
    }

    fn report(&self, received: u64) {
        let total = self
            .total
            .filter(|&total| total >= received)
            .map_or_else(|| "?".into(), |total| total.to_string());
        update_progress::report(&format!("download {received} {total}"));
    }
}

fn content_length(headers: &str, max: u64) -> Option<u64> {
    let headers = headers.trim_end_matches(['\r', '\n']);
    let head = headers.rsplit("\r\n\r\n").next()?;
    let mut lines = head.lines();
    let mut status = lines.next()?.split_ascii_whitespace();
    if !status.next()?.starts_with("HTTP/") || status.next()? != "200" {
        return None;
    }
    let mut total = None;
    for line in lines {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
        if name.eq_ignore_ascii_case("content-length") {
            let length = value.trim().parse::<u64>().ok()?;
            if length == 0 || length > max || total.replace(length).is_some() {
                return None;
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::content_length;

    #[test]
    fn progress_uses_only_a_valid_final_response_length() {
        let redirect = "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n";
        let result = |headers: &str| content_length(&format!("{redirect}{headers}"), 500);
        assert_eq!(
            result("HTTP/2 200\r\ncontent-length: 405\r\n\r\n"),
            Some(405)
        );
        for headers in [
            "",
            "HTTP/2 200\r\ncontent-length: 501\r\n\r\n",
            "HTTP/2 200\r\ncontent-length: 405\r\nContent-Length: 403\r\n\r\n",
            "HTTP/2 200\r\ncontent-length: 405\r\ntransfer-encoding: chunked\r\n\r\n",
            "HTTP/2 206\r\ncontent-length: 405\r\n\r\n",
        ] {
            assert_eq!(result(headers), None);
        }
    }
}
