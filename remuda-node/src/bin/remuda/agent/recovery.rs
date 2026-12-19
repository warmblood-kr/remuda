//! Read the exact saved conversation from an owned provider binding.

use serde::Deserialize;
use std::{path::Path, process::ExitCode};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase")]
enum Provider {
    Codex,
    Opencode,
    Claude,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    provider: Provider,
    binding: String,
    #[serde(default)]
    nonce: String,
    session: String,
}

impl Request {
    fn read() -> Result<Self, &'static str> {
        let raw = super::notice::read_stdin()?;
        let request: Self = serde_json::from_str(&raw).map_err(|_| "invalid_request")?;
        if !Path::new(&request.binding).is_absolute()
            || (!matches!(request.provider, Provider::Claude)
                && !super::notice::is_token(&request.nonce))
            || !super::notice::is_token(&request.session)
        {
            return Err("invalid_request");
        }
        Ok(request)
    }

    fn conversation(&self) -> Result<String, &'static str> {
        match self.provider {
            Provider::Codex => super::codex::app_server::recovery_locator(
                Path::new(&self.binding),
                &self.nonce,
                &self.session,
            ),
            Provider::Opencode => {
                super::notice::recovery_locator(&self.binding, &self.nonce, &self.session)
            }
            Provider::Claude => claude_locator(Path::new(&self.binding)),
        }
    }
}

#[cfg(unix)]
fn claude_locator(path: &Path) -> Result<String, &'static str> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let invalid = "invalid_conversation";
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".status.conversation"))
    {
        return Err(invalid);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid)?;
    let metadata = file.metadata().map_err(|_| invalid)?;
    // SAFETY: effective user lookup has no preconditions.
    let owned = metadata.uid() == unsafe { libc::geteuid() };
    if !owned || !metadata.is_file() || metadata.mode() & 0o077 != 0 {
        return Err(invalid);
    }
    let mut value = String::new();
    file.take(38)
        .read_to_string(&mut value)
        .map_err(|_| invalid)?;
    let uuid = value.strip_suffix('\n').ok_or(invalid)?;
    super::codex::app_server::thread_uuid(uuid)
        .then(|| uuid.to_ascii_lowercase())
        .ok_or(invalid)
}

#[cfg(not(unix))]
fn claude_locator(_path: &Path) -> Result<String, &'static str> {
    Err("unsupported_platform")
}

pub(crate) fn run(args: &[&str]) -> ExitCode {
    if !args.is_empty() {
        return ExitCode::FAILURE;
    }
    match Request::read().and_then(|request| request.conversation()) {
        Ok(conversation) => {
            println!("{}", serde_json::json!({"conversation": conversation}));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("remuda: cannot verify agent conversation: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{symlink, OpenOptionsExt};

    #[test]
    fn claude_locator_requires_the_private_report_from_the_hook() {
        let directory = tempfile::tempdir().unwrap();
        let report = directory.path().join("owned.status.conversation");
        let conversation = "a99ea9e2-7cbb-4ee4-9837-3b0ac25ab239";
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .mode(0o600)
            .write(true)
            .open(&report)
            .unwrap();
        writeln!(file, "{conversation}").unwrap();
        assert_eq!(claude_locator(&report).as_deref(), Ok(conversation));
        let redirected = directory.path().join("redirected.status.conversation");
        symlink(&report, &redirected).unwrap();
        assert_eq!(claude_locator(&redirected), Err("invalid_conversation"));
        writeln!(file, "extra").unwrap();
        assert_eq!(claude_locator(&report), Err("invalid_conversation"));
    }
}
