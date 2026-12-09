//! `remuda drive …`: the cluster virtual file store from the command line
//! (#742). The daemon owns the store (#778): the CLI parses, reads `put`'s
//! source and writes `get`'s destination, and the daemon runs the command
//! (`Request::Vfs`). With no daemon running, it fails with one line.

use crate::cli::parse::{self as cli_parse, ArgSpec, OptionSpec, RepeatPolicy, Spec, VerbSpec};
use crate::drive::replication;
use crate::drive::replication::drain::DrainReport;
use crate::drive::status::StatusReport;
use crate::drive::store::{Children, VfsError, VfsErrorKind, VfsIndex, VfsStore};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use remuda_core::drive::{self as rules, VfsEntry, VfsUri};
use remuda_core::protocol::{Request, Response};
use serde_json::{Map, Value};
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

/// `println!` into `out.stdout`.
macro_rules! say {
    ($out:expr, $($arg:tt)*) => {{ let _ = writeln!($out.stdout, $($arg)*); }};
}
/// `eprintln!` into `out.stderr`.
macro_rules! warn {
    ($out:expr, $($arg:tt)*) => {{ let _ = writeln!($out.stderr, $($arg)*); }};
}
use std::time::Duration;

const WAIT_TIMEOUT: Duration = Duration::from_secs(60);
/// Under the CLI's 125 s wait for a vfs answer; drain can simply be rerun.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(100);
/// `put` stored the file but reached no peer: a temporary failure
/// (EX_TEMPFAIL from sysexits.h), so scripts can retry or wait.
const EXIT_TEMPFAIL: u8 = 75;

fn option(long: &str, value: Option<&str>, help: &str) -> OptionSpec {
    OptionSpec {
        long: long.into(),
        short: None,
        value: value.map(str::to_owned),
        help: help.into(),
        global: false,
        required: false,
        repeat_policy: RepeatPolicy::Reject,
    }
}

/// A valueless option with a one-letter short form (`-R`).
fn flag_option(long: &str, short: char, help: &str) -> OptionSpec {
    OptionSpec {
        short: Some(short),
        ..option(long, None, help)
    }
}

fn arg(name: &str, help: &str, required: bool) -> ArgSpec {
    ArgSpec {
        name: name.into(),
        help: help.into(),
        multiple: false,
        required,
    }
}

fn verb(
    command: &str,
    name: &str,
    about: &str,
    args: Vec<ArgSpec>,
    options: Vec<OptionSpec>,
    next: &str,
) -> VerbSpec {
    let next = next.replacen("remuda drive ", &format!("remuda {command} "), 1);
    let about = about.replace("remuda drive ", &format!("remuda {command} "));
    VerbSpec {
        name: name.into(),
        about,
        usage: next
            .strip_prefix(&format!("remuda {command} "))
            .map(str::to_owned),
        args,
        options,
        next,
    }
}

fn spec(command: &str) -> Spec {
    Spec {
        name: format!("remuda {command}"),
        options: vec![],
        verbs: vec![
            verb(command, "put", "Store a local file (or - for stdin) at a remuda:// URI. Example: remuda drive put notes.md remuda:///notes.md",
                vec![arg("SOURCE", "Local file, or - for stdin", true), arg("URI", "remuda://CLUSTER/PATH or remuda:///PATH", true)],
                vec![option("replicas", Some("N"), "Copies to keep (1-16; default from vfs settings)"),
                     option("wait", None, "Wait until the copies exist on their nodes"),
                     option("min-copies", Some("K"), "Wait until K nodes hold it, this one included; exit 75 if not in 60 s")],
                "remuda drive put SOURCE URI [--replicas N] [--wait | --min-copies K]"),
            verb(command, "get", "Print a file, or write it to DEST. Example: remuda drive get remuda:///notes.md notes.md",
                vec![arg("URI", "remuda:// URI", true), arg("DEST", "Local file (can replace an existing file); omit or - for stdout", false)],
                vec![option("local", None, "Do not ask other nodes"),
                     option("no-clobber", None, "Require a new local destination and keep an existing file intact")],
                "remuda drive get URI [DEST [--no-clobber]] [--local]"),
            verb(command, "resolve", "Keep a copy on this node and print its local path. Example: remuda drive resolve remuda:///notes.md",
                vec![arg("URI", "remuda:// URI", true)], vec![option("local", None, "Do not ask other nodes")],
                "remuda drive resolve URI [--local]"),
            verb(command, "publish", "Upload a directory as one release and mark it complete last. Example: remuda drive publish site remuda:///design --release 2026-11-04",
                vec![arg("DIR", "Local directory to upload", true), arg("PREFIX", "remuda:// URI prefix to publish into", true)],
                vec![OptionSpec { required: true, ..option("release", Some("NAME"), "Release name; one path component, never reused once complete") },
                     option("dry-run", None, "Show what would be uploaded, then stop"),
                     option("min-copies", Some("K"), "Wait for K copies of each file and of the completion marker"),
                     option("pointer", None, "After the marker, point PREFIX/CURRENT at this release")],
                "remuda drive publish DIR PREFIX --release NAME [--dry-run] [--min-copies K] [--pointer]"),
            verb(command, "read", "Read a file as one JSON envelope for tools. Example: remuda drive read remuda:///notes.md --max-bytes 1000",
                vec![arg("URI", "remuda:// URI", true)],
                vec![option("max-bytes", Some("N"), "Answer too_large without reading when the file is bigger than N bytes")],
                "remuda drive read URI [--max-bytes N]"),
            verb(command, "serve", "Render the store in a browser over a read-only loopback HTTP port. Example: remuda drive serve --root design",
                vec![], vec![option("addr", Some("ADDR:PORT"), "Loopback address to listen on (default 127.0.0.1:0, an ephemeral port)"),
                             option("root", Some("PATH"), "Cluster path to publish (default /, the whole store)"),
                             option("allow-scripts", None, "Let stored HTML run its own script, same origin only; off by default"),
                             option("allow-remote", None, "Permit a non-loopback --addr; publishes cluster files to the network")],
                "remuda drive serve [--addr ADDR:PORT] [--root PATH] [--allow-scripts] [--allow-remote]"),
            verb(command, "stat", "Show one file's version, hash, size and copies. Example: remuda drive stat remuda:///notes.md",
                vec![arg("URI", "remuda:// URI", true)], vec![option("json", None, "Print JSON")],
                "remuda drive stat URI [--json]"),
            verb(command, "ls", "List a directory's immediate children. Example: remuda drive ls remuda:///butler/",
                vec![arg("PREFIX", "remuda:// URI prefix; omit for the store root", false)],
                vec![flag_option("recursive", 'R', "List every descendant file, not just the immediate children"),
                     option("json", None, "Print JSON"),
                     option("conflicts", None, "Paths with kept concurrent writes under PREFIX; deleted ones too")],
                "remuda drive ls [PREFIX] [-R] [--json] [--conflicts]"),
            verb(command, "grep", "Search using a Rust regular expression (or -F for a literal). Exit 0 for matches, 1 for none, 2 for incomplete results. Files over 1 MiB, binary files and conflicts are skipped; output is bounded.",
                vec![arg("PATTERN", "Regular expression to find", true), arg("PREFIX", "File or directory URI (default: entire VFS)", false)],
                vec![flag_option("invert-match", 'v', "Select nonmatching lines"), flag_option("fixed-strings", 'F', "Match a literal string"), option("local", None, "Do not fetch missing files from peers"), option("json", None, "Print structured results")],
                "remuda drive grep [-v] [-F] PATTERN [PREFIX] [--local] [--json]"),
            verb(command, "resolve-conflict", "Settle a path's conflicts by writing one side again. Example: remuda drive resolve-conflict remuda:///notes.md --keep winner",
                vec![arg("URI", "remuda:// URI", true)],
                vec![OptionSpec { required: true, ..option("keep", Some("WHICH"), "winner, or the VERSION of a conflict from `remuda drive ls --conflicts`") }],
                "remuda drive resolve-conflict URI --keep winner|VERSION"),
            verb(command, "rm", "Delete a file everywhere. Example: remuda drive rm remuda:///notes.md",
                vec![arg("URI", "remuda:// URI", true)], vec![], "remuda drive rm URI"),
            verb(command, "release", "Give back copies this node fetched to read and does not need to keep. Example: remuda drive release --dry-run",
                vec![], vec![option("dry-run", None, "Count what would go without deleting anything"),
                             option("older-than", Some("SECS"), "Keep copies fetched more recently than this (default 0, no grace)"),
                             option("include-resolved", None, "Also give back copies `vfs resolve` pinned for a tool"),
                             option("json", None, "Print JSON")],
                "remuda drive release [--dry-run] [--older-than SECS] [--json]"),
            verb(command, "sync", "Pull indexes from peers and repair copies, or copy one directory one way between a local path and remuda:///. Example: remuda drive sync remuda:///dir-a ~/shared-a",
                vec![arg("SOURCE", "Local directory or remuda:/// prefix; omit both for the cluster sync", false),
                     arg("DEST", "The other side; exactly one side must be remuda:///", false)],
                vec![option("dry-run", None, "Show what would be copied without writing"),
                     option("verbose", None, "Name every copied file")],
                "remuda drive sync [SOURCE DEST] [--dry-run] [--verbose]"),
            verb(command, "status", "Show files, conflicts, copies here and each peer at a glance. Example: remuda drive status --copies",
                vec![], vec![option("copies", None, "Also ask the nodes which copies they hold; exit 75 if a file is short"),
                             option("json", None, "Print JSON")],
                "remuda drive status [--copies] [--json]"),
            verb(command, "drain", "Before this node leaves, have the other nodes take copies of what it holds. Example: remuda drive drain",
                vec![], vec![option("timeout", Some("SECS"), "Give up after this long (1-110; default 100); run drain again to go on")],
                "remuda drive drain [--timeout SECS]"),
            verb(command, "config", "Show or set the cluster name and default replicas. Example: remuda drive config --cluster home --replicas 2",
                vec![], vec![option("cluster", Some("NAME"), "Cluster name used in remuda://NAME/ URIs"),
                             option("replicas", Some("N"), "Default copies for new files (1-16)"),
                             option("tombstone-days", Some("DAYS"), "Forget a delete this many days after every node has it (1-3650; default 7)"),
                             option("stale-days", Some("DAYS"), "Stop waiting for a node that has not pulled for this long (1-3650; default 30)")],
                "remuda drive config [--cluster NAME] [--replicas N] [--tombstone-days DAYS] [--stale-days DAYS]"),
            verb(command, "export-index", "Write index.json for an older remuda, before a downgrade. Example: remuda drive export-index",
                vec![], vec![], "remuda drive export-index"),
            verb(command, "index-downgrade", "Step index.db back to schema VERSION for an older remuda, after a backup. Example: remuda drive index-downgrade 1 --yes",
                vec![arg("VERSION", "Schema version the older remuda knows", true)],
                vec![option("yes", None, "Run it; without this, only print what would be undone")],
                "remuda drive index-downgrade VERSION [--yes]"),
            verb(command, "help", "Print help for a drive command", vec![arg("COMMAND", "drive command name", false)], vec![], "remuda drive help [COMMAND]"),
        ],
    }
}

/// The primary command name. `remuda vfs` is the compatibility alias.
pub const PRIMARY: &str = "drive";

/// Usage for the primary name. Kept for callers that predate the alias.
pub fn usage(verb: &str) -> String {
    usage_for(PRIMARY, verb)
}

pub fn usage_for(command: &str, verb: &str) -> String {
    let spec = spec(command);
    if verb.is_empty() {
        let mut output = format!(
            "Usage: remuda {command} <COMMAND>\n\nCluster file store: files any node can read, kept on several nodes.\n\nCommands:\n"
        );
        for command in &spec.verbs {
            output.push_str(&format!("  {:<8} {}\n", command.name, command.about));
        }
        return output;
    }
    cli_parse::parse(&spec, &[verb, "--help"]).text
}

fn value<'a>(values: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    values.get(key).and_then(Value::as_str)
}

fn flag(values: &Map<String, Value>, key: &str) -> bool {
    values.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Daemon-side errors are built with the primary name. When the user invoked
/// the alias, rewrite those prefixes before forwarding them.
fn alias_stderr(command: &str, verb: &str, stderr: &[u8]) -> Vec<u8> {
    if command != "vfs" {
        return stderr.to_vec();
    }
    let text = String::from_utf8_lossy(stderr);
    text.replace(
        &format!("remuda: drive {verb}"),
        &format!("remuda: vfs {verb}"),
    )
    .replace("remuda drive ", "remuda vfs ")
    .into_bytes()
}

/// `remuda drive sync SRC DST`: one-way directory copy, with the local side
/// in this process and the store side over `Request::Vfs`.
fn sync_files(socket: &Path, command: &str, values: &Map<String, Value>, mut out: Out) -> ExitCode {
    let source = value(values, "SOURCE");
    let dest = value(values, "DEST");
    let options = crate::drive::directory_sync::Options {
        dry_run: flag(values, "dry-run"),
        verbose: flag(values, "verbose"),
    };
    let (Some(source), Some(dest)) = (source, dest) else {
        let detail = if options.dry_run || options.verbose {
            "`--dry-run` and `--verbose` apply to the two-path form, which needs both SOURCE and DEST; the cluster sync takes no paths and no copy flags."
        } else {
            "give both SOURCE and DEST, or neither for the cluster sync"
        };
        warn!(out, "remuda: {command} sync: {detail}");
        return finish(out, 2);
    };
    let report = match crate::drive::directory_sync::run(socket, source, dest, options) {
        Ok(report) => report,
        Err(error) if error.is_usage() => {
            warn!(out, "remuda: {command} sync: {}", error.detail());
            return finish(out, 2);
        }
        Err(error) => {
            warn!(out, "remuda: {command} sync: {}", error.detail());
            return finish(out, 1);
        }
    };
    for line in report.lines() {
        say!(out, "{line}");
    }
    for failure in &report.failed {
        warn!(out, "  failed: {}: {}", failure.path, failure.detail);
    }
    if !report.failed.is_empty() {
        warn!(
            out,
            "Next: run the same command again; files already copied are skipped."
        );
    }
    finish(out, report.exit_code())
}

fn fail(out: &mut Out, verb: &str, error: impl std::fmt::Display) -> u8 {
    let command = command_name(out).to_owned();
    warn!(out, "remuda: {command} {verb}: {error}");
    1
}

fn fail_vfs(out: &mut Out, verb: &str, error: &VfsError) -> u8 {
    let command = command_name(out).to_owned();
    warn!(out, "remuda: {command} {verb}: {error}");
    let next = match error.kind {
        VfsErrorKind::NoCluster => Some("run `remuda cluster init` or `remuda cluster join` first"),
        VfsErrorKind::NotFound => Some("run `remuda drive ls` to see stored files"),
        VfsErrorKind::Unreachable => {
            Some("start the nodes that hold it, or check `remuda cluster nodes`")
        }
        VfsErrorKind::WrongCluster => {
            Some("use remuda:///PATH for this cluster, or check `remuda drive config`")
        }
        _ => None,
    };
    if let Some(next) = next {
        warn!(out, "Next: {next}.");
    }
    1
}

/// `result`, or print it as a vfs failure; every one of those exits 1.
fn or_fail<T>(out: &mut Out, verb: &str, result: Result<T, VfsError>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            fail_vfs(out, verb, &error);
            None
        }
    }
}

/// What a vfs command printed and its exit code. The daemon fills it; the
/// CLI copies it to its own stdout and stderr.
#[derive(Default)]
pub struct Out {
    /// The command name the user invoked: `drive` or the `vfs` alias.
    command: String,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn command_name(out: &Out) -> &str {
    if out.command.is_empty() {
        PRIMARY
    } else {
        &out.command
    }
}

/// Parse `args`. `Err` carries the exit code once help or a parse error
/// has been written to `out`.
fn parse(args: &[&str], out: &mut Out) -> Result<(String, Map<String, Value>), u8> {
    let help_alias = ["help"];
    let args = match args.first() {
        None | Some(&"-h" | &"--help") => &help_alias[..],
        Some(_) => args,
    };
    let verb = args[0];
    let command = command_name(out).to_owned();
    let spec = spec(&command);
    if !spec.verbs.iter().any(|known| known.name == verb) {
        warn!(
            out,
            "remuda: unknown {command} command '{}'",
            verb.escape_debug()
        );
        let _ = write!(out.stderr, "{}", usage_for(&command, ""));
        return Err(2);
    }
    let report = cli_parse::parse(&spec, args);
    if verb == "help" {
        let topic = value(&report.values, "COMMAND").filter(|topic| *topic != "help");
        let _ = write!(out.stdout, "{}", usage_for(&command, topic.unwrap_or("")));
        return Err(0);
    }
    if !report.ok {
        if report.kind.as_deref() == Some("help") {
            let _ = write!(out.stdout, "{}", usage_for(&command, verb));
            return Err(0);
        }
        warn!(out, "{}", report.text.trim_end());
        return Err(2);
    }
    Ok((verb.to_owned(), report.values))
}

/// Run `remuda drive ARGS…` (or its `remuda vfs` alias) from the CLI: parse
/// here, run in the daemon of `server` (socket `socket`), which owns the
/// index. Never starts a daemon.
pub fn run(server: &str, socket: &Path, args: &[&str], command: &str) -> ExitCode {
    let mut out = Out {
        command: command.to_owned(),
        ..Out::default()
    };
    let (verb, values) = match parse(args, &mut out) {
        Ok(parsed) => parsed,
        Err(code) => return finish(out, code),
    };
    if verb == "get"
        && flag(&values, "no-clobber")
        && value(&values, "DEST").is_none_or(|dest| dest == "-")
    {
        warn!(
            out,
            "remuda: {command} get: --no-clobber requires a local destination file"
        );
        return finish(out, 2);
    }
    if crate::connection::ipc::connect(socket).is_err() {
        eprintln!(
            "remuda: {command} {verb} needs the remuda daemon, and none is running for {server:?}; start it with `remuda run ...` or `remuda -e 1`, then retry"
        );
        return ExitCode::FAILURE;
    }
    if verb == "sync"
        && (value(&values, "SOURCE").is_some()
            || value(&values, "DEST").is_some()
            || flag(&values, "dry-run")
            || flag(&values, "verbose"))
    {
        return sync_files(socket, command, &values, out);
    }
    if verb == "publish" {
        // One `put` per file, so the loop lives here and the daemon only sees
        // the request it already knows.
        return publish(socket, &values, command);
    }
    if verb == "serve" {
        // The one verb that does not run in the daemon: it binds a port in this
        // process and asks the daemon over Request::Vfs for each request.
        return crate::drive::http::run(
            socket,
            value(&values, "addr").unwrap_or("127.0.0.1:0"),
            value(&values, "root").unwrap_or("/"),
            flag(&values, "allow-scripts"),
            flag(&values, "allow-remote"),
            command,
        );
    }
    let mut input = None;
    if verb == "put" {
        let source = value(&values, "SOURCE").unwrap_or_default();
        match read_source(source) {
            Ok(bytes) => input = Some(BASE64.encode(bytes)),
            Err(error) => {
                return finish_fail(command, &verb, format!("cannot read {source}: {error}"))
            }
        }
    }
    let request = Request::Vfs {
        args: forward(&verb, &values),
        input_base64: input,
    };
    let (code, stdout, stderr) = match crate::connection::local::request(socket, &request) {
        Ok(Response::CommandResult {
            exit_code,
            stdout_base64,
            stderr_base64,
        }) => (
            exit_code,
            BASE64.decode(stdout_base64).unwrap_or_default(),
            BASE64.decode(stderr_base64).unwrap_or_default(),
        ),
        Ok(Response::Error(error)) => return finish_fail(command, &verb, error),
        Ok(other) => {
            return finish_fail(
                command,
                &verb,
                format!("unexpected daemon answer: {other:?}"),
            )
        }
        Err(error) => {
            return finish_fail(command, &verb, format!("daemon request failed: {error}"))
        }
    };
    let stderr = alias_stderr(command, &verb, &stderr);
    let _ = std::io::stderr().lock().write_all(&stderr);
    if verb == "get" && code == 0 {
        if let Some(dest) = value(&values, "DEST").filter(|dest| *dest != "-") {
            return save_download(command, dest, &stdout, flag(&values, "no-clobber"));
        }
    }
    let _ = std::io::stdout().lock().write_all(&stdout);
    ExitCode::from(code)
}

fn save_download(command: &str, dest: &str, bytes: &[u8], no_clobber: bool) -> ExitCode {
    let status = if no_clobber {
        crate::platform::fs::atomic::write_atomic_new(Path::new(dest), bytes)
    } else {
        std::fs::write(dest, bytes)
    };
    match status {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if no_clobber && error.kind() == std::io::ErrorKind::AlreadyExists => {
            finish_fail(
                command,
                "get",
                format!(
                    "destination {dest:?} already exists and was left intact. Choose a new path."
                ),
            )
        }
        Err(error) => finish_fail(command, "get", format!("cannot save to {dest:?}: {error}")),
    }
}

/// Run `remuda drive drain` in the daemon at `socket` and print what it said;
/// `remuda cluster leave` uses it. Returns drain's exit code.
pub fn drain_in_daemon(socket: &Path) -> Result<u8, String> {
    let timeout = DRAIN_TIMEOUT.as_secs().to_string();
    let request = Request::Vfs {
        args: vec!["drain".into(), "--timeout".into(), timeout],
        input_base64: None,
    };
    match crate::connection::local::request(socket, &request) {
        Ok(Response::CommandResult {
            exit_code,
            stdout_base64,
            stderr_base64,
        }) => {
            let _ = std::io::stdout().write_all(&BASE64.decode(stdout_base64).unwrap_or_default());
            let _ = std::io::stderr().write_all(&BASE64.decode(stderr_base64).unwrap_or_default());
            Ok(exit_code)
        }
        Ok(Response::Error(error)) => Err(error),
        Ok(other) => Err(format!("unexpected daemon answer: {other:?}")),
        Err(error) => Err(format!("daemon request failed: {error}")),
    }
}

/// `verb` and its parsed `values` as daemon arguments, in spec order. SOURCE
/// becomes `-` (the content travels as input) and DEST stays with the CLI.
fn forward(verb: &str, values: &Map<String, Value>) -> Vec<String> {
    let spec = spec(PRIMARY);
    let Some(command) = spec.verbs.iter().find(|command| command.name == verb) else {
        return vec![verb.to_owned()];
    };
    let mut args = vec![verb.to_owned()];
    for arg in &command.args {
        match (arg.name.as_str(), value(values, &arg.name)) {
            // Only `put` reads stdin; its content travels as input.
            ("SOURCE", _) if verb == "put" => args.push("-".into()),
            ("DEST", _) | (_, None) => {}
            (_, Some(text)) => args.push(text.to_owned()),
        }
    }
    for option in &command.options {
        if verb == "get" && option.long == "no-clobber" {
            continue;
        }
        match values.get(&option.long) {
            Some(Value::Bool(true)) => args.push(format!("--{}", option.long)),
            Some(Value::String(text)) => args.extend([format!("--{}", option.long), text.clone()]),
            _ => {}
        }
    }
    args
}

fn read_source(source: &str) -> std::io::Result<Vec<u8>> {
    let limit = crate::drive::store::MAX_BLOB_BYTES;
    let mut bytes = Vec::new();
    if source == "-" {
        std::io::stdin()
            .lock()
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
    } else {
        std::fs::File::open(source)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

fn finish(out: Out, code: u8) -> ExitCode {
    let _ = std::io::stdout().lock().write_all(&out.stdout);
    let _ = std::io::stderr().lock().write_all(&out.stderr);
    ExitCode::from(code)
}

fn finish_fail(command: &str, verb: &str, error: impl std::fmt::Display) -> ExitCode {
    let mut out = Out {
        command: command.to_owned(),
        ..Out::default()
    };
    let code = fail(&mut out, verb, error);
    finish(out, code)
}

/// The cluster path a `remuda://` prefix names. Empty is the whole store.
fn publish_prefix(text: &str) -> Result<String, String> {
    let rest = text
        .strip_prefix(rules::SCHEME)
        .ok_or_else(|| format!("PREFIX must be a remuda:// URI, not {text:?}"))?;
    let (cluster, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !cluster.is_empty() {
        return Err(format!(
            "publish into this cluster with remuda:///PATH, not remuda://{cluster}/PATH"
        ));
    }
    let path = path.trim_matches('/');
    if !path.is_empty() {
        rules::validate_path(path).map_err(|error| format!("PREFIX {text:?}: {error}"))?;
    }
    Ok(path.to_owned())
}

/// One `Request::Vfs` on its own connection. Returns the command's exit code,
/// stdout and a one-line stderr.
pub(crate) fn daemon_call(
    socket: &Path,
    args: Vec<String>,
    input: Option<Vec<u8>>,
) -> Result<(u8, Vec<u8>, String), String> {
    let request = Request::Vfs {
        args,
        input_base64: input.map(|bytes| BASE64.encode(bytes)),
    };
    decode_answer(crate::connection::local::request(socket, &request))
}

/// Turn the daemon's reply into (exit, stdout, one-line stderr). Pure, so the
/// base64 and unexpected-variant rules are tested without a socket.
fn decode_answer(reply: std::io::Result<Response>) -> Result<(u8, Vec<u8>, String), String> {
    match reply {
        Ok(Response::CommandResult {
            exit_code,
            stdout_base64,
            stderr_base64,
        }) => Ok((
            exit_code,
            BASE64.decode(stdout_base64).unwrap_or_default(),
            String::from_utf8_lossy(&BASE64.decode(stderr_base64).unwrap_or_default())
                .trim()
                .to_owned(),
        )),
        Ok(Response::Error(error)) => Err(error),
        Ok(other) => Err(format!("unexpected daemon answer: {other:?}")),
        Err(error) => Err(format!("daemon request failed: {error}")),
    }
}

/// The daemon request that proves a release prefix has no files at any depth.
fn destination_args(base: &str) -> Vec<String> {
    vec![
        "ls".to_owned(),
        format!("remuda:///{base}/"),
        "-R".to_owned(),
        "--json".to_owned(),
    ]
}

/// Refuse to publish over a release that already has files. Cooperative only: a
/// partitioned index can hide one from this node.
fn destination_is_empty(socket: &Path, base: &str, release: &str) -> Result<(), String> {
    let rows = daemon_call(socket, destination_args(base), None)?;
    match rows {
        (0, stdout, _) => destination_answer(&stdout, base, release),
        (_, _, stderr) => Err(format!("cannot check the destination: {stderr}")),
    }
}

/// Only an empty JSON array means the release name is free. Malformed output is
/// refused: treating it as empty would publish over an existing release.
fn destination_answer(stdout: &[u8], base: &str, release: &str) -> Result<(), String> {
    match serde_json::from_slice::<Value>(stdout)
        .ok()
        .as_ref()
        .and_then(Value::as_array)
    {
        Some(rows) if rows.is_empty() => Ok(()),
        Some(_) => Err(format!(
            "{release} already has files at remuda:///{base}/; publish a new --release name"
        )),
        None => Err(format!("cannot read the listing for remuda:///{base}/")),
    }
}

/// What one `put` means for a publish: written and replicated, written here
/// but short of the copies wanted, or not written at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Put {
    Done,
    Short,
    Failed,
}

fn put_result(code: u8) -> Put {
    if code == 0 {
        Put::Done
    } else if code == EXIT_TEMPFAIL {
        Put::Short
    } else {
        Put::Failed
    }
}

/// One file uploaded and how many bytes it took.
struct Uploaded {
    files: usize,
    bytes: u64,
    /// Files that are here but under-replicated; the release can still finish.
    short: usize,
    failure: Option<(String, u8)>,
}

/// Upload every planned file, stopping at the first hard failure or shortage so
/// the caller can tell a reader exactly what is and is not in the store.
/// The daemon arguments for one file of a release.
fn put_args(base: &str, relative: &str, min_copies: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "put".to_owned(),
        "-".to_owned(),
        format!("remuda:///{base}/{relative}"),
    ];
    if let Some(k) = min_copies {
        args.extend(["--min-copies".to_owned(), k.to_owned()]);
    }
    args
}

fn upload_release(
    socket: &Path,
    base: &str,
    plan: &crate::drive::publish::Plan,
    min_copies: Option<&str>,
) -> Uploaded {
    upload_release_with(
        &|args, input| daemon_call(socket, args, input),
        &crate::drive::publish::read_verified,
        base,
        plan,
        min_copies,
    )
}

/// One daemon call: args, optional input, and (exit, stdout, stderr).
type DaemonCall<'a> =
    dyn Fn(Vec<String>, Option<Vec<u8>>) -> Result<(u8, Vec<u8>, String), String> + 'a;

/// One planned file's verified bytes; injected so a read refusal is tested
/// without touching a disk.
type VerifiedRead<'a> = dyn Fn(&crate::drive::publish::Planned) -> Result<Vec<u8>, String> + 'a;

/// The upload loop with its daemon call injected, so the accounting rules are
/// tested without a socket.
fn upload_release_with(
    call: &DaemonCall<'_>,
    verify: &VerifiedRead<'_>,
    base: &str,
    plan: &crate::drive::publish::Plan,
    min_copies: Option<&str>,
) -> Uploaded {
    let mut uploaded = Uploaded {
        files: 0,
        bytes: 0,
        short: 0,
        failure: None,
    };
    for file in &plan.files {
        let bytes = match verify(file) {
            Ok(bytes) => bytes,
            Err(error) => {
                uploaded.failure = Some((error, 1));
                return uploaded;
            }
        };
        match call(put_args(base, &file.relative, min_copies), Some(bytes)) {
            Ok((code, _, stderr)) => match put_result(code) {
                Put::Done => {
                    uploaded.files += 1;
                    uploaded.bytes = uploaded.bytes.saturating_add(file.size);
                }
                Put::Short => {
                    uploaded.files += 1;
                    uploaded.bytes = uploaded.bytes.saturating_add(file.size);
                    uploaded.short += 1;
                }
                Put::Failed => {
                    uploaded.failure = Some((format!("{}: {stderr}", file.relative), 1));
                    return uploaded;
                }
            },
            Err(error) => {
                uploaded.failure = Some((format!("{}: {error}", file.relative), 1));
                return uploaded;
            }
        }
    }
    uploaded
}

/// Everything a finished upload needs to write its marker and pointer.
struct Finished<'a> {
    socket: &'a Path,
    prefix: &'a str,
    base: &'a str,
    release: &'a str,
    plan: &'a crate::drive::publish::Plan,
    min_copies: Option<&'a str>,
}

/// Put one small marker. `Ok(Put::Short)` still means its bytes are in.
/// Why a marker is not in the store: refused (an answer) or unconfirmed (no
/// answer, so nobody can say what happened).
enum MarkerError {
    Refused(String),
    Unconfirmed(String),
}

/// How to word a marker that did not land.
fn marker_words(error: &MarkerError) -> (&'static str, &str) {
    match error {
        MarkerError::Refused(detail) => ("was not written", detail),
        MarkerError::Unconfirmed(detail) => ("could not be confirmed", detail),
    }
}

fn put_marker_with(
    call: &DaemonCall<'_>,
    uri: String,
    bytes: Vec<u8>,
    min_copies: Option<&str>,
) -> Result<Put, MarkerError> {
    let mut args = vec!["put".to_owned(), "-".to_owned(), uri];
    if let Some(k) = min_copies {
        args.extend(["--min-copies".to_owned(), k.to_owned()]);
    }
    match call(args, Some(bytes)) {
        Ok((code, _, stderr)) => match put_result(code) {
            Put::Failed => Err(MarkerError::Refused(stderr)),
            other => Ok(other),
        },
        Err(error) => Err(MarkerError::Unconfirmed(error)),
    }
}

/// Write `COMPLETE` last. `Err(exit)` means it is not known to be there; the
/// message says whether the daemon refused it or the answer was lost.
fn write_complete_with(
    call: &DaemonCall<'_>,
    finished: &Finished<'_>,
    out: &mut Out,
) -> Result<Put, u8> {
    let body = format!(
        "release {}\nfiles {}\nbytes {}\n",
        finished.release,
        finished.plan.files.len(),
        finished.plan.bytes
    );
    match put_marker_with(
        call,
        format!("remuda:///{}/COMPLETE", finished.base),
        body.into_bytes(),
        finished.min_copies,
    ) {
        Err(error) => {
            let (what, detail) = marker_words(&error);
            warn!(out, "remuda: publish incomplete: every file is in remuda:///{}/, but COMPLETE {what}: {detail}", finished.base);
            if matches!(error, MarkerError::Unconfirmed(_)) {
                warn!(out, "Next: check `remuda drive stat remuda:///{}/COMPLETE`; if it is missing, publish a new --release name.", finished.base);
            }
            Err(1)
        }
        Ok(put) => Ok(put),
    }
}

/// Write `PREFIX/CURRENT`. `Err(exit)` means it is not known to be there; the
/// message says whether it was refused or unconfirmed.
fn write_pointer_with(
    call: &DaemonCall<'_>,
    finished: &Finished<'_>,
    out: &mut Out,
) -> Result<Put, u8> {
    let prefix = if finished.prefix.is_empty() {
        String::new()
    } else {
        format!("{}/", finished.prefix)
    };
    match put_marker_with(
        call,
        format!("remuda:///{prefix}CURRENT"),
        finished.release.as_bytes().to_vec(),
        finished.min_copies,
    ) {
        Err(error) => {
            let (what, detail) = marker_words(&error);
            warn!(
                out,
                "remuda: publish: the release is complete, but CURRENT {what}: {detail}"
            );
            if matches!(error, MarkerError::Unconfirmed(_)) {
                warn!(out, "Next: check `remuda drive stat remuda:///{prefix}CURRENT`; if it is missing, publish a new --release name.");
            }
            Err(1)
        }
        Ok(put) => Ok(put),
    }
}

fn say_published(finished: &Finished<'_>, out: &mut Out) {
    say!(
        out,
        "Published {} files ({}) as {release} to remuda:///{base}/.",
        finished.plan.files.len(),
        crate::drive::publish::bytes_text(finished.plan.bytes),
        release = finished.release,
        base = finished.base
    );
    for skipped in &finished.plan.skipped {
        say!(out, "  skipped (not a regular file): {skipped}");
    }
}

fn say_pointer_and_reader(finished: &Finished<'_>, out: &mut Out) {
    let command = command_name(out).to_owned();
    let prefix = if finished.prefix.is_empty() {
        String::new()
    } else {
        format!("{}/", finished.prefix)
    };
    say!(
        out,
        "  CURRENT names {}; `remuda {command} get remuda:///{prefix}CURRENT` shows it (the bridge does not resolve it).",
        finished.release
    );
    say!(
        out,
        "  Read it with `remuda {command} serve --root {}`.",
        if finished.prefix.is_empty() {
            finished.release
        } else {
            finished.prefix
        }
    );
}

fn finish_release(finished: Finished<'_>, pointer: bool, out: &mut Out) -> u8 {
    let socket = finished.socket;
    finish_with(
        &|args, input| daemon_call(socket, args, input),
        finished,
        pointer,
        out,
    )
}

/// The marker stage with its daemon call injected, so COMPLETE/CURRENT
/// sequencing and each outcome are tested without a socket.
fn finish_with(call: &DaemonCall<'_>, finished: Finished<'_>, pointer: bool, out: &mut Out) -> u8 {
    let marker = match write_complete_with(call, &finished, out) {
        Ok(put) => put,
        Err(code) => return code,
    };
    if marker == Put::Short {
        warn!(
            out,
            "remuda: publish: COMPLETE is written here but not yet on the copies wanted."
        );
        warn!(
            out,
            "Next: wait for the peers, or check `remuda drive status --copies`."
        );
    }
    say_published(&finished, out);
    let mut code = if marker == Put::Short {
        EXIT_TEMPFAIL
    } else {
        0
    };
    if pointer {
        match write_pointer_with(call, &finished, out) {
            Ok(Put::Short) => {
                warn!(
                    out,
                    "remuda: publish: CURRENT is written here but not yet on the copies wanted."
                );
                code = EXIT_TEMPFAIL;
            }
            Ok(_) => {}
            Err(exit) => return exit,
        }
        say_pointer_and_reader(&finished, out);
    } else {
        let command = command_name(out).to_owned();
        say!(
            out,
            "  Read it with `remuda {command} serve --root {}`.",
            if finished.prefix.is_empty() {
                finished.release
            } else {
                finished.prefix
            }
        );
    }
    code
}

/// What publish learned before the first byte moves.
struct Prepared {
    prefix: String,
    base: String,
    release: String,
    plan: crate::drive::publish::Plan,
}

/// Parse, plan, budget and destination checks. Nothing is uploaded here.
fn prepare(socket: &Path, values: &Map<String, Value>) -> Result<Prepared, String> {
    use crate::drive::publish;
    let dir = Path::new(value(values, "DIR").unwrap_or_default());
    let prefix = publish_prefix(value(values, "PREFIX").unwrap_or_default())?;
    let release = value(values, "release").unwrap_or_default().to_owned();
    let plan = publish::plan(dir, &release).map_err(|error| error.detail)?;
    publish::check_budget(&plan, dir).map_err(|error| error.detail)?;
    let base = if prefix.is_empty() {
        release.clone()
    } else {
        format!("{prefix}/{release}")
    };
    destination_is_empty(socket, &base, &release)?;
    Ok(Prepared {
        prefix,
        base,
        release,
        plan,
    })
}

/// The dry-run report: what would go, and what is skipped.
fn say_plan(prepared: &Prepared, out: &mut Out) {
    use crate::drive::publish;
    for file in prepared.plan.files.iter().take(20) {
        say!(
            out,
            "  {:<48} {}",
            file.relative,
            publish::bytes_text(file.size)
        );
    }
    if prepared.plan.files.len() > 20 {
        say!(out, "  ... and {} more", prepared.plan.files.len() - 20);
    }
    say!(
        out,
        "Would publish {} files ({}) as {} to remuda:///{}/.",
        prepared.plan.files.len(),
        publish::bytes_text(prepared.plan.bytes),
        prepared.release,
        prepared.base
    );
    for skipped in &prepared.plan.skipped {
        say!(out, "  skipped (not a regular file): {skipped}");
    }
}

/// Say exactly where an upload stopped, and that no marker exists.
fn say_upload_failure(prepared: &Prepared, uploaded: &Uploaded, detail: &str, out: &mut Out) {
    use crate::drive::publish;
    let remaining = prepared.plan.files.len().saturating_sub(uploaded.files + 1);
    warn!(
        out,
        "remuda: publish incomplete: {} of {} files are in remuda:///{}/; 1 failed and {remaining} were not attempted.",
        uploaded.files,
        prepared.plan.files.len(),
        prepared.base
    );
    warn!(out, "  failed: {detail}");
    warn!(
        out,
        "  COMPLETE was not written, so this release is not finished; {} was uploaded.",
        publish::bytes_text(uploaded.bytes)
    );
    warn!(out, "Next: fix the source, then publish a new --release name; `remuda drive ls remuda:///{}/` shows what is there.", prepared.base);
}

/// `remuda drive publish`: one ordinary `put` per file, then a completion marker.
/// The loop lives in the CLI so the daemon contract does not change.
fn publish(socket: &Path, values: &Map<String, Value>, command: &str) -> ExitCode {
    let prepared = match prepare(socket, values) {
        Ok(prepared) => prepared,
        Err(error) => return finish_fail(command, "publish", error),
    };
    let mut out = Out {
        command: command.to_owned(),
        ..Out::default()
    };
    if flag(values, "dry-run") {
        say_plan(&prepared, &mut out);
        return finish(out, 0);
    }
    let min_copies = value(values, "min-copies");
    let uploaded = upload_release(socket, &prepared.base, &prepared.plan, min_copies);
    if let Some((detail, code)) = uploaded.failure.as_ref() {
        say_upload_failure(&prepared, &uploaded, detail, &mut out);
        return finish(out, *code);
    }
    let code = finish_release(
        Finished {
            socket,
            prefix: &prepared.prefix,
            base: &prepared.base,
            release: &prepared.release,
            plan: &prepared.plan,
            min_copies,
        },
        flag(values, "pointer"),
        &mut out,
    );
    if uploaded.short > 0 && code == 0 {
        warn!(
            out,
            "remuda: publish: {} of {} files are here but short of the copies wanted; COMPLETE is written.",
            uploaded.short,
            prepared.plan.files.len()
        );
        return finish(out, EXIT_TEMPFAIL);
    }
    finish(out, code)
}

/// The daemon's half of [`Request::Vfs`]: run the command against this
/// node's store and answer with what it printed.
pub fn serve_request(args: &[String], input_base64: Option<&str>) -> Response {
    let input = match input_base64.map(|text| BASE64.decode(text)).transpose() {
        Ok(input) => input.unwrap_or_default(),
        Err(error) => return Response::error(format!("vfs: bad input encoding: {error}")),
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut out = Out::default();
    let code = serve(&args, &input, &mut out);
    Response::CommandResult {
        exit_code: code,
        stdout_base64: BASE64.encode(&out.stdout),
        stderr_base64: BASE64.encode(&out.stderr),
    }
}

fn serve(args: &[&str], input: &[u8], out: &mut Out) -> u8 {
    let (verb, values) = match parse(args, out) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    // `read` answers an envelope even when the store cannot open, so a tool can
    // tell `no_cluster` from `io` without parsing English.
    if verb == "read" {
        return read(&values, out);
    }
    let values = &values;
    let store = match VfsStore::open_default() {
        Ok(store) => store,
        Err(error) => return fail_vfs(out, &verb, &error),
    };
    match verb.as_str() {
        "put" => put(&store, values, input, out),
        "get" => get(&store, values, out),
        "resolve" => resolve(&store, values, out),
        "stat" => stat(&store, values, out),
        "ls" => list(&store, values, out),
        "grep" => grep(&store, values, out),
        "rm" => remove(&store, values, out),
        "resolve-conflict" => settle(&store, values, out),
        "read" => unreachable!("read is answered before the store opens"),
        "serve" => fail(
            out,
            "serve",
            "runs in the CLI process, not the daemon; run `remuda drive serve` there",
        ),
        "release" => release(values, out),
        "sync" => {
            if value(values, "SOURCE").is_some()
                || value(values, "DEST").is_some()
                || flag(values, "dry-run")
                || flag(values, "verbose")
            {
                return fail(
                    out,
                    "sync",
                    "the two-path form runs in the CLI process; run `remuda drive sync SRC DST` there",
                );
            }
            let report = replication::sync_once(true);
            say!(out, "{report}");
            0
        }
        "publish" => fail(
            out,
            "publish",
            "runs in the CLI process, not the daemon; run `remuda drive publish` there",
        ),
        "drain" => drain(values, out),
        "status" => status(values, out),
        "config" => config(&store, values, out),
        "export-index" => match store.export_legacy_index() {
            Ok(count) => {
                say!(
                    out,
                    "Wrote {count} entries to {}.",
                    store.root().join("index.json").display()
                );
                0
            }
            Err(error) => fail_vfs(out, &verb, &error),
        },
        "index-downgrade" => {
            let Ok(to) = value(values, "VERSION").unwrap_or_default().parse::<u32>() else {
                return fail(out, &verb, "VERSION must be a whole number");
            };
            match store.index_downgrade(to, flag(values, "yes")) {
                Ok(text) => {
                    say!(out, "{text}");
                    0
                }
                Err(error) => fail_vfs(out, &verb, &error),
            }
        }
        _ => unreachable!("vfs verb specification and dispatcher diverged"),
    }
}

fn writer() -> Result<String, VfsError> {
    match crate::cluster::membership::nodes::load()? {
        Some((identity, _)) => Ok(identity.node_fp),
        None => Err(VfsError::new(
            VfsErrorKind::NoCluster,
            "this node has no cluster",
        )),
    }
}

fn parse_replicas(text: &str) -> Result<u8, String> {
    text.parse::<u8>()
        .ok()
        .filter(|replicas| rules::validate_replicas(*replicas).is_ok())
        .ok_or_else(|| format!("--replicas must be 1-{}", rules::MAX_REPLICAS))
}

fn put(store: &VfsStore, values: &Map<String, Value>, bytes: &[u8], out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "put", &error),
    };
    let replicas = match value(values, "replicas") {
        Some(text) => match parse_replicas(text) {
            Ok(replicas) => replicas,
            Err(error) => return fail(out, "put", error),
        },
        None => match store.settings() {
            Ok(settings) => settings.default_replicas,
            Err(error) => return fail_vfs(out, "put", &error),
        },
    };
    let min_copies = match value(values, "min-copies") {
        Some(_) if flag(values, "wait") => {
            return fail(out, "put", "use --wait or --min-copies, not both")
        }
        Some(text) => match parse_min_copies(text, replicas) {
            Ok(min) => Some(min),
            Err(error) => return fail(out, "put", error),
        },
        None => None,
    };
    let writer = match writer() {
        Ok(writer) => writer,
        Err(error) => return fail_vfs(out, "put", &error),
    };
    let entry = match store.put(&uri.path, bytes, replicas, &writer) {
        Ok(entry) => entry,
        Err(error) => return fail_vfs(out, "put", &error),
    };
    let pushed = replication::push_entries(std::slice::from_ref(&entry));
    let cluster = store.settings().map(|s| s.cluster_name).unwrap_or_default();
    say!(
        out,
        "Stored {} (version {}, sha256 {}, {} bytes, {} copies wanted).",
        VfsUri::format(&cluster, &entry.path),
        entry.version,
        &entry.sha256[..12],
        entry.size,
        entry.replicas
    );
    let reached = pushed.iter().filter(|result| result.reached).count();
    let outcome = push_outcome(pushed.len(), reached);
    if let Some(told) = &outcome.told {
        say!(out, "{told}");
    }
    if let Some(warning) = &outcome.warning {
        warn!(out, "remuda: vfs put: {warning}");
        warn!(out, "Next: start the other nodes, or check `remuda cluster nodes`; peers copy the file when they next reach this node.");
    }
    if flag(values, "wait") {
        match replication::wait_for_replicas(&entry, WAIT_TIMEOUT) {
            Ok(holders) => say!(out, "{holders} copies confirmed."),
            Err(error) => {
                fail_vfs(out, "put", &error);
                return if outcome.only_here { EXIT_TEMPFAIL } else { 1 };
            }
        }
        return 0;
    }
    if let Some(min) = min_copies {
        return match replication::wait_for_copies(&entry, min, WAIT_TIMEOUT) {
            Ok(holders) => {
                let (said, code) = min_copies_outcome(holders, min);
                if code == 0 {
                    say!(out, "{said}");
                } else {
                    warn!(out, "remuda: vfs put: {said}");
                }
                code
            }
            Err(error) => {
                fail_vfs(out, "put", &error);
                EXIT_TEMPFAIL
            }
        };
    }
    if outcome.only_here {
        EXIT_TEMPFAIL
    } else {
        0
    }
}

/// What `vfs release` prints, one rule per line. Pure, so the wording and the
/// counts it derives are tested without a store.
fn kept_total(report: &crate::drive::store::release::ReleaseReport) -> usize {
    report.placed
        + report.written
        + report.resolved
        + report.recent
        + report.last_copy
        + report.unconfirmed
}

/// The one-line sum of what stayed, in the order the report lists it.
fn release_breakdown(report: &crate::drive::store::release::ReleaseReport) -> String {
    format!(
        "placed here {}, written here {}, resolved {}, too new {}, only copy {}, unconfirmed {}",
        report.placed,
        report.written,
        report.resolved,
        report.recent,
        report.last_copy,
        report.unconfirmed
    )
}

/// Why a copy stayed, one line per reason that applies.
fn release_reasons(report: &crate::drive::store::release::ReleaseReport) -> Vec<String> {
    let mut lines = Vec::new();
    if report.unconfirmed > 0 {
        lines.push(format!(
            "Next: {} kept because a node that should hold {} did not confirm a copy; try `remuda drive status --copies`.",
            report.unconfirmed,
            if report.unconfirmed == 1 { "it" } else { "them" }
        ));
    }
    if report.resolved > 0 {
        lines.push(format!(
            "Next: {} kept because `vfs resolve` pinned {}, so a tool may hold the path; add --include-resolved to give it back.",
            report.resolved,
            if report.resolved == 1 { "it" } else { "them" }
        ));
    }
    if report.last_copy > 0 {
        lines.push(format!(
            "Next: {} kept because no other node is placed on {}, so releasing would leave no copy.",
            report.last_copy,
            if report.last_copy == 1 { "it" } else { "them" }
        ));
    }
    lines
}

/// What `vfs release` prints, one rule per line. Pure, so the wording and the
/// counts it derives are tested without a store.
fn release_lines(report: &crate::drive::store::release::ReleaseReport) -> Vec<String> {
    let kept = kept_total(report);
    let breakdown = release_breakdown(report);
    let headline = if report.removed == 0 {
        format!("Nothing to release: kept {kept} copies this node needs ({breakdown}).")
    } else {
        format!(
            "{} {} cop{}, {}; kept {kept} ({breakdown}).",
            if report.dry_run {
                "Would release"
            } else {
                "Released"
            },
            report.removed,
            if report.removed == 1 { "y" } else { "ies" },
            bytes_text(report.bytes)
        )
    };
    let mut lines = vec![headline];
    lines.extend(release_reasons(report));
    lines
}

/// The three release options, parsed once so the refusal is testable.
fn release_options(
    values: &Map<String, Value>,
) -> Result<(bool, std::time::Duration, bool), String> {
    let older_than = match value(values, "older-than") {
        Some(text) => text
            .parse::<u64>()
            .map(std::time::Duration::from_secs)
            .map_err(|_| "--older-than must be whole seconds".to_owned())?,
        None => crate::drive::store::release::DEFAULT_OLDER_THAN,
    };
    Ok((
        flag(values, "dry-run"),
        older_than,
        flag(values, "include-resolved"),
    ))
}

fn release(values: &Map<String, Value>, out: &mut Out) -> u8 {
    let (dry_run, older_than, include_resolved) = match release_options(values) {
        Ok(options) => options,
        Err(detail) => return fail(out, "release", &detail),
    };
    let report = match crate::drive::store::release::release(dry_run, older_than, include_resolved)
    {
        Ok(report) => report,
        Err(error) => return fail_vfs(out, "release", &error),
    };
    if flag(values, "json") {
        say!(
            out,
            "{}",
            serde_json::to_string(&report).unwrap_or_default()
        );
        return 0;
    }
    for line in release_lines(&report) {
        say!(out, "{line}");
    }

    0
}

/// `--copies` asks peers for at most this long.
const STATUS_COPIES_DEADLINE: Duration = Duration::from_secs(30);

fn status(values: &Map<String, Value>, out: &mut Out) -> u8 {
    let copies = flag(values, "copies");
    let report = match crate::drive::status::status(copies, STATUS_COPIES_DEADLINE) {
        Ok(report) => report,
        Err(error) => return fail_vfs(out, "status", &error),
    };
    let short = report.copies.as_ref().is_some_and(|c| !c.short.is_empty());
    let code = if short { EXIT_TEMPFAIL } else { 0 };
    if flag(values, "json") {
        say!(
            out,
            "{}",
            serde_json::to_string(&report).unwrap_or_default()
        );
        return code;
    }
    for line in status_lines(&report) {
        say!(out, "{line}");
    }
    code
}

/// Where the stores set aside by leave or a new identity sit, if any.
fn old_stores_line(report: &StatusReport) -> Option<String> {
    if report.old_stores.is_empty() {
        return None;
    }
    let bytes = report.old_stores.iter().map(|store| store.bytes).sum();
    let paths: Vec<&str> = report.old_stores.iter().map(|s| s.path.as_str()).collect();
    Some(format!(
        "Old stores: {} set aside by `cluster leave` or `init --new-identity`, {}; delete each once you no longer need it: {}",
        report.old_stores.len(),
        bytes_text(bytes),
        paths.join(", ")
    ))
}

/// The text form of `remuda drive status`.
fn status_lines(report: &StatusReport) -> Vec<String> {
    use crate::drive::store::{MAX_ENTRIES, MAX_INDEX_ENTRIES};
    let mut lines = vec![
        format!(
            "Files: {} live of {MAX_ENTRIES}; index {} of {MAX_INDEX_ENTRIES} entries ({} deletes remembered)",
            report.live,
            report.entries,
            report.entries.saturating_sub(report.live)
        ),
        match report.conflict_paths {
            0 => "Conflicts: none".to_owned(),
            n => format!("Conflicts: {n} paths (remuda drive ls --conflicts)"),
        },
        format!(
            "This node ({}): {} copies, {}; {} copies waiting to retry",
            report.node,
            report.local_copies,
            bytes_text(report.local_bytes),
            report.retry_waiting
        ),
    ];
    if report.peers.is_empty() {
        lines.push("Peers: none".to_owned());
    } else {
        lines.push("Peers:".to_owned());
    }
    for peer in &report.peers {
        let health = match (peer.down_secs, peer.old_build) {
            (Some(secs), _) => format!("down {}", duration_text(secs)),
            (None, true) => "old build".to_owned(),
            (None, false) => "up".to_owned(),
        };
        let pulled = peer
            .last_pull
            .map_or("never pulled from here".to_owned(), |at| {
                format!(
                    "pulled from here {} ago",
                    duration_text(report.now.saturating_sub(at))
                )
            });
        let deletes = if peer.stale {
            format!(
                "stale (over {} days): no longer holds deletes back",
                report.stale_days
            )
        } else if peer.deletes_unpulled > 0 {
            format!("holds back {} deletes", peer.deletes_unpulled)
        } else {
            String::new()
        };
        let caps = match &peer.caps {
            Some(caps) if !caps.is_empty() => format!("caps: {}", caps.join(",")),
            _ => String::new(),
        };
        let parts: Vec<&str> = [health.as_str(), &pulled, &deletes, &caps]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        lines.push(format!("  {:<14} {}", peer.node, parts.join("; ")));
    }
    lines.push(format!(
        "Settings: replicas {}, tombstone-days {}, stale-days {}",
        report.replicas, report.tombstone_days, report.stale_days
    ));
    lines.extend(old_stores_line(report));
    if let Some(copies) = &report.copies {
        let first: Vec<String> = copies
            .short
            .iter()
            .take(5)
            .map(|(path, have, want)| format!("{path} {have} of {want}"))
            .collect();
        let mut line = format!("Copies: {} files complete", copies.complete);
        if !copies.short.is_empty() {
            line.push_str(&format!(
                "; {} short (first: {})",
                copies.short.len(),
                first.join(", ")
            ));
        }
        if copies.no_copy > 0 {
            line.push_str(&format!("; {} with no confirmed copy", copies.no_copy));
        }
        lines.push(line);
        if !copies.unanswered.is_empty() {
            lines.push(format!(
                "Not answered in time: {}",
                copies.unanswered.join(", ")
            ));
        }
    } else {
        lines.push("Copies: run `remuda drive status --copies` to ask the nodes.".to_owned());
    }
    lines
}

fn duration_text(secs: u64) -> String {
    match secs {
        0..=119 => format!("{secs}s"),
        120..=7_199 => format!("{}m", secs / 60),
        7_200..=172_799 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn bytes_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn drain(values: &Map<String, Value>, out: &mut Out) -> u8 {
    let timeout = match value(values, "timeout").map(str::parse::<u64>) {
        None => DRAIN_TIMEOUT,
        Some(Ok(secs @ 1..=110)) => Duration::from_secs(secs),
        Some(_) => return fail(out, "drain", "--timeout must be 1-110 seconds"),
    };
    match crate::drive::replication::drain::drain(timeout) {
        Ok(report) => {
            let (lines, code) = drain_outcome(&report);
            for line in lines {
                if code == 0 {
                    say!(out, "{line}");
                } else {
                    warn!(out, "{line}");
                }
            }
            code
        }
        Err(error) => fail_vfs(out, "drain", &error),
    }
}

/// What drain prints, and its exit code: 0 once no file is short.
fn drain_outcome(report: &DrainReport) -> (Vec<String>, u8) {
    if report.short.is_empty() {
        return (
            vec![
                format!(
                    "All {} files held here have their copies on the other {} nodes.",
                    report.files, report.remaining
                ),
                format!(
                    "Safe to leave: on another node, run `remuda cluster revoke {}`.",
                    report.node
                ),
            ],
            0,
        );
    }
    let first: Vec<&str> = report.short.iter().take(5).map(String::as_str).collect();
    let mut lines = vec![format!(
        "remuda: vfs drain: {} of {} files still lack copies without this node (first: {}); still copying (exit code {EXIT_TEMPFAIL})",
        report.short.len(),
        report.files,
        first.join(", ")
    )];
    if report.remaining == 0 {
        lines.push(
            "Next: start or join another node; no other node is up to take the files.".into(),
        );
    } else if !report.too_old.is_empty() {
        lines.push(format!(
            "Next: upgrade {}; too old to take copies.",
            report.too_old.join(", ")
        ));
    } else {
        lines.push("Next: run `remuda drive drain` again; peers are still copying.".into());
    }
    (lines, EXIT_TEMPFAIL)
}

/// `--min-copies K`: 1 up to the copies wanted, since nodes outside the
/// placement do not keep a copy.
fn parse_min_copies(text: &str, replicas: u8) -> Result<usize, String> {
    text.parse::<usize>()
        .ok()
        .filter(|min| (1..=usize::from(replicas)).contains(min))
        .ok_or_else(|| format!("--min-copies must be 1-{replicas} (the copies wanted)"))
}

/// The line and exit code after waiting for `min` copies. A short count is
/// not a rollback: the write stands and peers keep copying it.
fn min_copies_outcome(holders: usize, min: usize) -> (String, u8) {
    if holders >= min {
        return (format!("{holders} copies confirmed."), 0);
    }
    (
        format!(
            "committed here, but only {holders} of {min} copies confirmed in {} s; still replicating (exit code {EXIT_TEMPFAIL})",
            WAIT_TIMEOUT.as_secs()
        ),
        EXIT_TEMPFAIL,
    )
}

/// What `put` reports after telling peers about a new entry.
#[derive(Debug, PartialEq, Eq)]
struct PushOutcome {
    told: Option<String>,
    warning: Option<String>,
    /// Peers exist but none was reached: the only copy is on this node.
    only_here: bool,
}

/// `peers` is how many reachable peers this node knows; `reached` is how many
/// acknowledged the entry. With no peers at all (a one-node cluster) this
/// node is the whole placement, so that is not a failure.
fn push_outcome(peers: usize, reached: usize) -> PushOutcome {
    if peers == 0 {
        return PushOutcome {
            told: None,
            warning: None,
            only_here: false,
        };
    }
    let only_here = reached == 0;
    PushOutcome {
        told: Some(format!("Told {reached} of {peers} peers about it.")),
        warning: only_here.then(|| {
            format!(
                "stored on this node only: none of {peers} peers was reached (exit code {EXIT_TEMPFAIL})"
            )
        }),
        only_here,
    }
}

fn fetch(
    store: &VfsStore,
    uri: &VfsUri,
    local_only: bool,
) -> Result<(VfsEntry, Vec<u8>), VfsError> {
    let index = store.load_index()?;
    let entry = index
        .live(&uri.path)
        .cloned()
        .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, format!("no file at {}", uri.path)))?;
    match store.read_blob(&entry.sha256) {
        Ok(bytes) => Ok((entry, bytes)),
        Err(error)
            if !local_only
                && matches!(error.kind, VfsErrorKind::NotLocal | VfsErrorKind::Corrupt) =>
        {
            let bytes = replication::fetch_blob(store, &entry)?;
            Ok((entry, bytes))
        }
        Err(error) => Err(error),
    }
}

/// The caller's `--max-bytes`, absent meaning no limit. Pure, so the parse
/// refusal is tested without a daemon or a store.
fn read_limit(values: &Map<String, Value>) -> Result<Option<u64>, String> {
    match value(values, "max-bytes") {
        Some(text) => text
            .parse::<u64>()
            .map(Some)
            .map_err(|_| "--max-bytes must be whole bytes".to_owned()),
        None => Ok(None),
    }
}

fn read_error(code: &str, detail: String) -> Value {
    serde_json::json!({ "ok": false, "code": code, "detail": detail })
}

/// A refusal that carries the size, so a viewer can say why it is over.
fn too_large_envelope(size: u64, max: u64) -> Value {
    serde_json::json!({
        "ok": false,
        "code": "too_large",
        "size": size,
        "detail": format!("{size} bytes is over the {max} byte limit"),
    })
}

fn content_envelope(entry: &VfsEntry, bytes: &[u8]) -> Value {
    serde_json::json!({
        "ok": true,
        "path": entry.path,
        "version": entry.version,
        "sha256": entry.sha256,
        "size": bytes.len(),
        "content": BASE64.encode(bytes),
    })
}

/// `read`: one JSON envelope, always on stdout, so a tool (the browser bridge)
/// gets a stable code instead of stderr text. Exit 0 means the envelope is
/// there, including `ok: false`; only a transport failure is exit 1.
fn read(values: &Map<String, Value>, out: &mut Out) -> u8 {
    let store = match VfsStore::open_default() {
        Ok(store) => store,
        Err(error) => return read_envelope(out, &error),
    };
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return read_envelope(out, &error),
    };
    let max = match read_limit(values) {
        Ok(Some(max)) => max,
        Ok(None) => u64::MAX,
        Err(detail) => return fail(out, "read", &detail),
    };
    let index = match store.load_index() {
        Ok(index) => index,
        Err(error) => return read_envelope(out, &error),
    };
    let Some(entry) = index.live(&uri.path) else {
        say!(
            out,
            "{}",
            read_error("not_found", format!("no file at {}", uri.path))
        );
        return 0;
    };
    let value = read_body(entry, max, || fetch(&store, &uri, false));
    say!(out, "{value}");
    0
}

/// The envelope for one entry, with the fetch injected. The index snapshot and
/// the fetch are two reads, so a write in between can make the file larger;
/// check the size both before and after moving the blob.
fn read_body(
    entry: &VfsEntry,
    max: u64,
    fetch: impl FnOnce() -> Result<(VfsEntry, Vec<u8>), VfsError>,
) -> Value {
    if entry.size > max {
        // Answer before the blob moves: a viewer should not pay for a file it
        // will refuse.
        return too_large_envelope(entry.size, max);
    }
    match fetch() {
        // The index snapshot and the fetch are two reads; a write in between
        // can change the entry, so the fetched entry names the bytes.
        Ok((_, bytes)) if bytes.len() as u64 > max => too_large_envelope(bytes.len() as u64, max),
        Ok((fetched, bytes)) => content_envelope(&fetched, &bytes),
        Err(error) => error_envelope(&error),
    }
}

fn error_envelope(error: &VfsError) -> Value {
    serde_json::json!({
        "ok": false,
        "code": error.kind.code(),
        "detail": error.detail,
    })
}

fn read_envelope(out: &mut Out, error: &VfsError) -> u8 {
    say!(out, "{}", error_envelope(error));
    0
}

fn get(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "get", &error),
    };
    let (_, bytes) = match fetch(store, &uri, flag(values, "local")) {
        Ok(found) => found,
        Err(error) => return fail_vfs(out, "get", &error),
    };
    out.stdout.extend_from_slice(&bytes);
    0
}

fn resolve(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "resolve", &error),
    };
    // Unmark first, so a trim cannot delete the path we print; fetch again
    // if one already did.
    let local = flag(values, "local");
    let kept = fetch(store, &uri, local).and_then(|(entry, _)| {
        store.keep_blob(&entry.sha256)?;
        if !store.has_blob(&entry.sha256, entry.size) {
            fetch(store, &uri, local)?;
        }
        Ok(entry)
    });
    match kept.and_then(|entry| store.blob_path(&entry.sha256)) {
        Ok(path) => {
            say!(out, "{}", path.display());
            0
        }
        Err(error) => fail_vfs(out, "resolve", &error),
    }
}

fn entry_json(entry: &VfsEntry, local: impl Fn(&str, u64) -> bool) -> Value {
    serde_json::json!({
        "kind": "file",
        "path": entry.path,
        "version": entry.version,
        "sha256": entry.sha256,
        "size": entry.size,
        "replicas": entry.replicas,
        "writer": entry.writer,
        "mtime": entry.mtime,
        "local": local(&entry.sha256, entry.size),
        "deleted": entry.deleted,
        "conflicts": entry
            .conflicts
            .iter()
            .map(|conflict| conflict_json(conflict, &local))
            .collect::<Vec<_>>(),
    })
}

fn conflict_json(conflict: &rules::VfsConflict, local: &impl Fn(&str, u64) -> bool) -> Value {
    serde_json::json!({
        "version": conflict.version,
        "writer": conflict.writer,
        "sha256": conflict.sha256,
        "size": conflict.size,
        "deleted": conflict.deleted,
        "mtime": conflict.mtime,
        "local": !conflict.deleted && local(&conflict.sha256, conflict.size),
    })
}

/// One line per kept concurrent write, under its path.
fn say_conflicts(out: &mut Out, store: &VfsStore, entry: &VfsEntry) {
    for conflict in &entry.conflicts {
        let what = if conflict.deleted {
            "deleted".to_owned()
        } else {
            format!(
                "{} bytes  {}{}",
                conflict.size,
                &conflict.sha256[..12.min(conflict.sha256.len())],
                if store.has_blob(&conflict.sha256, conflict.size) {
                    ""
                } else {
                    "  (not here)"
                }
            )
        };
        say!(
            out,
            "  conflict v{} by {}  {what}",
            conflict.version,
            crate::cluster::membership::addressing::node_label(&conflict.writer)
        );
    }
}

fn settle(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "resolve-conflict", &error),
    };
    let keep = match value(values, "keep").unwrap_or_default() {
        "winner" => None,
        text => match text.parse::<u64>() {
            Ok(version) => Some(version),
            Err(_) => {
                return fail(
                    out,
                    "resolve-conflict",
                    "--keep takes winner or a version number",
                )
            }
        },
    };
    let writer = match writer() {
        Ok(writer) => writer,
        Err(error) => return fail_vfs(out, "resolve-conflict", &error),
    };
    // The kept side may live only on another node: copy it here first.
    if let Some(conflict) = store.load_index().ok().and_then(|index| {
        let entry = index.entries.get(&uri.path)?;
        let conflict = entry.conflicts.iter().find(|c| Some(c.version) == keep)?;
        (!conflict.deleted && !store.has_blob(&conflict.sha256, conflict.size))
            .then(|| conflict.entry(&uri.path))
    }) {
        if let Err(error) = replication::fetch_blob(store, &conflict) {
            return fail_vfs(out, "resolve-conflict", &error);
        }
    }
    match store.settle_conflict(&uri.path, keep, &writer) {
        Ok(entry) => {
            replication::push_entries(std::slice::from_ref(&entry));
            say!(
                out,
                "Settled {}: kept {}, now version {}.",
                uri.path,
                keep.map_or("the winner".to_owned(), |version| format!(
                    "version {version}"
                )),
                entry.version
            );
            0
        }
        Err(error) => fail_vfs(out, "resolve-conflict", &error),
    }
}

fn stat(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "stat", &error),
    };
    let index = match store.load_index() {
        Ok(index) => index,
        Err(error) => return fail_vfs(out, "stat", &error),
    };
    let Some(entry) = index.live(&uri.path) else {
        return fail_vfs(
            out,
            "stat",
            &VfsError::new(VfsErrorKind::NotFound, format!("no file at {}", uri.path)),
        );
    };
    if flag(values, "json") {
        say!(
            out,
            "{}",
            entry_json(entry, |sha, size| store.has_blob(sha, size))
        );
        return 0;
    }
    let holders = replication::placement_for(entry);
    say!(out, "path      {}", entry.path);
    say!(out, "version   {}", entry.version);
    say!(out, "sha256    {}", entry.sha256);
    say!(out, "size      {}", entry.size);
    say!(out, "replicas  {}", entry.replicas);
    say!(
        out,
        "writer    {}",
        crate::cluster::membership::addressing::node_label(&entry.writer)
    );
    say!(
        out,
        "here      {}",
        if store.has_blob(&entry.sha256, entry.size) {
            "yes"
        } else {
            "no"
        }
    );
    say!(
        out,
        "placed on {}",
        holders
            .iter()
            .map(|fp| crate::cluster::membership::addressing::node_label(fp))
            .collect::<Vec<_>>()
            .join(", ")
    );
    say_conflicts(out, store, entry);
    0
}

/// An `ls` prefix: its cluster path, and whether it was written as a directory.
struct Prefix {
    path: String,
    directory: bool,
}

impl Prefix {
    /// The directory form: empty for the root, otherwise ending in `/`.
    fn dir(&self) -> String {
        directory_path(&self.path)
    }
}

fn directory_path(path: &str) -> String {
    if path.is_empty() || path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}/")
    }
}

fn prefix(store: &VfsStore, text: Option<&str>) -> Result<Prefix, VfsError> {
    let path = match text {
        None => String::new(),
        Some(text) => list_prefix(store, text)?,
    };
    Ok(Prefix {
        directory: path.is_empty() || path.ends_with('/'),
        path,
    })
}

/// What a prefix names: a live file exactly, or a directory.
enum Scope<'a> {
    File(&'a VfsEntry),
    Dir(String),
}

fn scope<'a>(index: &'a VfsIndex, prefix: &Prefix) -> Scope<'a> {
    if !prefix.directory {
        if let Some(entry) = index.live(&prefix.path) {
            return Scope::File(entry);
        }
    }
    Scope::Dir(prefix.dir())
}

fn list(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let Some(prefix) = or_fail(out, "ls", prefix(store, value(values, "PREFIX"))) else {
        return 1;
    };
    let Some(index) = or_fail(out, "ls", store.load_index()) else {
        return 1;
    };
    let json = flag(values, "json");
    if flag(values, "conflicts") {
        return list_conflicts(store, &index, &prefix.path, json, out);
    }
    let local = |sha: &str, size: u64| store.has_blob(sha, size);
    match scope(&index, &prefix) {
        Scope::File(entry) => file_rows(out, json, &[entry], None, &local),
        Scope::Dir(dir) => list_dir(out, json, &dir, flag(values, "recursive"), &index, &local),
    }
}

const GREP_MAX_FILE: u64 = 1024 * 1024;
const GREP_MAX_OUTPUT: usize = 512 * 1024;
const GREP_MAX_MATCHES: usize = 1000;

fn grep_entry_problem(original: &VfsEntry, fetched: &VfsEntry) -> Option<&'static str> {
    if !fetched.conflicts.is_empty() {
        Some("conflict")
    } else if fetched.sha256 != original.sha256 || fetched.version != original.version {
        Some("changed")
    } else {
        None
    }
}

fn grep(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let pattern = value(values, "PATTERN").unwrap_or_default();
    let expr = if flag(values, "fixed-strings") {
        regex::escape(pattern)
    } else {
        pattern.to_owned()
    };
    let matcher = match regex::RegexBuilder::new(&expr)
        .size_limit(1024 * 1024)
        .build()
    {
        Ok(matcher) => matcher,
        Err(error) => {
            warn!(out, "remuda: grep: invalid pattern: {error}");
            return 2;
        }
    };
    let Some(prefix) = or_fail(out, "grep", prefix(store, value(values, "PREFIX"))) else {
        return 2;
    };
    let Some(index) = or_fail(out, "grep", store.load_index()) else {
        return 2;
    };
    let entries = match scope(&index, &prefix) {
        Scope::File(entry) => vec![entry],
        Scope::Dir(dir) => index.list(&dir),
    };
    let mut matches = Vec::new();
    let mut skipped = Vec::new();
    // Leave space for the envelope and any final skip notice.
    let mut bytes_out = 8192;
    let mut truncated = false;
    for entry in entries {
        let uri = VfsUri {
            cluster: None,
            path: entry.path.clone(),
        };
        let name = format!("remuda:///{}", entry.path);
        let reason = if !entry.conflicts.is_empty() {
            Some("conflict".to_owned())
        } else if entry.size > GREP_MAX_FILE {
            Some("too_large".to_owned())
        } else {
            match fetch(store, &uri, flag(values, "local")) {
                Ok((current, _)) if grep_entry_problem(entry, &current).is_some() => {
                    grep_entry_problem(entry, &current).map(str::to_owned)
                }
                Ok((_, bytes)) if bytes.len() as u64 > GREP_MAX_FILE => {
                    Some("too_large".to_owned())
                }
                Ok((current, bytes)) => match std::str::from_utf8(&bytes) {
                    Ok(text) if !text.contains('\0') => {
                        let mut full = false;
                        for (i, line) in text.lines().enumerate().filter(|(_, line)| {
                            matcher.is_match(line) != flag(values, "invert-match")
                        }) {
                            let item = serde_json::json!({"uri":name,"line":i+1,"text":line,"version":current.version,"sha256":current.sha256});
                            let size = serde_json::to_vec(&item).expect("JSON value").len() + 1;
                            if matches.len() >= GREP_MAX_MATCHES
                                || bytes_out + size > GREP_MAX_OUTPUT
                            {
                                full = true;
                                break;
                            }
                            bytes_out += size;
                            matches.push(item);
                        }
                        full.then(|| "limit".to_owned())
                    }
                    _ => Some("binary".to_owned()),
                },
                Err(error) => Some(error.kind.code().to_owned()),
            }
        };
        if let Some(reason) = reason {
            let item = serde_json::json!({"uri":name,"reason":reason});
            let size = serde_json::to_vec(&item).expect("JSON value").len() + 1;
            if bytes_out + size > GREP_MAX_OUTPUT {
                truncated = true;
                break;
            }
            bytes_out += size;
            skipped.push(item);
        }
        if skipped.len() >= GREP_MAX_MATCHES || bytes_out > GREP_MAX_OUTPUT - 8192 {
            truncated = true;
            break;
        }
    }
    let code = if !skipped.is_empty() || truncated {
        2
    } else if matches.is_empty() {
        1
    } else {
        0
    };
    print_grep(values, out, &matches, &skipped, truncated, code);
    code
}

fn print_grep(
    values: &Map<String, Value>,
    out: &mut Out,
    matches: &[Value],
    skipped: &[Value],
    truncated: bool,
    code: u8,
) {
    if flag(values, "json") {
        say!(
            out,
            "{}",
            serde_json::json!({"matches":matches,"skipped":skipped,"complete":code!=2,"truncated":truncated})
        );
    } else {
        for item in matches {
            say!(
                out,
                "{}:{}:{}",
                item["uri"].as_str().unwrap(),
                item["line"],
                item["text"].as_str().unwrap()
            );
        }
        for item in skipped {
            warn!(
                out,
                "remuda: grep: {}: {}",
                item["uri"].as_str().unwrap(),
                item["reason"].as_str().unwrap()
            );
        }
        if truncated {
            warn!(
                out,
                "remuda: grep: result limit reached; results are incomplete"
            );
        }
    }
}

fn list_dir(
    out: &mut Out,
    json: bool,
    dir: &str,
    recursive: bool,
    index: &VfsIndex,
    local: &impl Fn(&str, u64) -> bool,
) -> u8 {
    if recursive {
        return file_rows(out, json, &index.list(dir), None, local);
    }
    children_rows(out, json, dir, &index.children(dir), local)
}

fn entry_rows(entries: &[&VfsEntry], local: &impl Fn(&str, u64) -> bool) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| entry_json(entry, local))
        .collect()
}

fn file_rows(
    out: &mut Out,
    json: bool,
    entries: &[&VfsEntry],
    prefix: Option<&str>,
    local: &impl Fn(&str, u64) -> bool,
) -> u8 {
    if json {
        say!(out, "{}", Value::Array(entry_rows(entries, local)));
        return 0;
    }
    for entry in entries {
        say_child_file(out, prefix, entry, local);
    }
    0
}

fn say_child_file(
    out: &mut Out,
    prefix: Option<&str>,
    entry: &VfsEntry,
    local: &impl Fn(&str, u64) -> bool,
) {
    let name = match prefix {
        Some(prefix) => entry.path.strip_prefix(prefix).unwrap_or(&entry.path),
        None => &entry.path,
    };
    say_file(out, name, entry, local(&entry.sha256, entry.size));
}

fn child_rows(
    dir: &str,
    children: &Children<'_>,
    local: &impl Fn(&str, u64) -> bool,
) -> Vec<Value> {
    let mut rows: Vec<Value> = children
        .dirs
        .iter()
        .map(|name| dir_json(dir, name))
        .collect();
    rows.extend(entry_rows(&children.files, local));
    rows
}

fn children_rows(
    out: &mut Out,
    json: bool,
    dir: &str,
    children: &Children<'_>,
    local: &impl Fn(&str, u64) -> bool,
) -> u8 {
    if json {
        say!(out, "{}", Value::Array(child_rows(dir, children, local)));
        return 0;
    }
    for name in &children.dirs {
        say!(out, "{:>10}  {}/", "", name);
    }
    file_rows(out, false, &children.files, Some(dir), local)
}

fn say_file(out: &mut Out, name: &str, entry: &VfsEntry, local: bool) {
    say!(
        out,
        "{:>10}  v{:<5} {}  {}{}",
        entry.size,
        entry.version,
        &entry.sha256[..12],
        name,
        if local { "" } else { "  (not here)" }
    );
}

fn dir_json(dir: &str, name: &str) -> Value {
    serde_json::json!({"kind": "dir", "path": format!("{dir}{name}/")})
}

/// Conflicts stay recursive, but only at or below `prefix`'s components.
fn list_conflicts(
    store: &VfsStore,
    index: &VfsIndex,
    prefix: &str,
    json: bool,
    out: &mut Out,
) -> u8 {
    let entries = index.conflicts(prefix);
    if json {
        let local = |sha: &str, size: u64| store.has_blob(sha, size);
        say!(
            out,
            "{}",
            Value::Array(conflict_rows(index, prefix, &local))
        );
        return 0;
    }
    say_conflict_report(&entries, out, |out, entry| {
        say_conflict_entry(store, out, entry)
    })
}

fn conflict_rows(index: &VfsIndex, prefix: &str, local: &impl Fn(&str, u64) -> bool) -> Vec<Value> {
    entry_rows(&index.conflicts(prefix), local)
}

fn say_conflict_report(
    entries: &[&VfsEntry],
    out: &mut Out,
    say_entry: impl Fn(&mut Out, &VfsEntry),
) -> u8 {
    if entries.is_empty() {
        say!(out, "No conflicts.");
        return 0;
    }
    for entry in entries {
        say_entry(out, entry);
    }
    say!(
        out,
        "Next: remuda drive resolve-conflict URI --keep winner|VERSION."
    );
    0
}

fn say_conflict_entry(store: &VfsStore, out: &mut Out, entry: &VfsEntry) {
    say!(
        out,
        "{}  v{} by {}{}",
        entry.path,
        entry.version,
        crate::cluster::membership::addressing::node_label(&entry.writer),
        if entry.deleted { "  (deleted)" } else { "" }
    );
    say_conflicts(out, store, entry);
}

/// A listing prefix is a URI whose path may end in `/` (or be empty).
pub fn list_prefix(store: &VfsStore, text: &str) -> Result<String, VfsError> {
    let bad = |detail: String| VfsError::new(VfsErrorKind::BadUri, detail);
    let rest = text
        .strip_prefix(rules::SCHEME)
        .ok_or_else(|| bad(format!("not a remuda:// URI: {text}")))?;
    let (cluster, path) = rest.split_once('/').unwrap_or((rest, ""));
    let probe = format!(
        "{}{}/{}",
        rules::SCHEME,
        cluster,
        if path.is_empty() {
            "x".to_owned()
        } else {
            format!("{}x", path)
        }
    );
    store.parse_uri(&probe)?;
    Ok(path.to_owned())
}

fn remove(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let uri = match store.parse_uri(value(values, "URI").unwrap_or_default()) {
        Ok(uri) => uri,
        Err(error) => return fail_vfs(out, "rm", &error),
    };
    let writer = match writer() {
        Ok(writer) => writer,
        Err(error) => return fail_vfs(out, "rm", &error),
    };
    match store.delete(&uri.path, &writer) {
        Ok(entry) => {
            replication::push_entries(std::slice::from_ref(&entry));
            say!(out, "Deleted {} (version {}).", uri.path, entry.version);
            0
        }
        Err(error) => fail_vfs(out, "rm", &error),
    }
}

fn config(store: &VfsStore, values: &Map<String, Value>, out: &mut Out) -> u8 {
    let mut settings = match store.settings() {
        Ok(settings) => settings,
        Err(error) => return fail_vfs(out, "config", &error),
    };
    let mut changed = false;
    if let Some(name) = value(values, "cluster") {
        if let Err(error) = rules::validate_cluster_name(name) {
            return fail(out, "config", error);
        }
        settings.cluster_name = name.to_owned();
        changed = true;
    }
    if let Some(text) = value(values, "replicas") {
        match parse_replicas(text) {
            Ok(replicas) => settings.default_replicas = replicas,
            Err(error) => return fail(out, "config", error),
        }
        changed = true;
    }
    for (key, slot) in [
        ("tombstone-days", &mut settings.tombstone_days),
        ("stale-days", &mut settings.stale_days),
    ] {
        if let Some(text) = value(values, key) {
            match text
                .parse::<u32>()
                .ok()
                .filter(|days| (1..=3650).contains(days))
            {
                Some(days) => *slot = days,
                None => return fail(out, "config", format!("--{key} must be 1-3650")),
            }
            changed = true;
        }
    }
    if changed {
        if let Err(error) = store.save_settings(&settings) {
            return fail_vfs(out, "config", &error);
        }
    }
    say!(out, "cluster   {}", settings.cluster_name);
    say!(out, "replicas  {}", settings.default_replicas);
    say!(
        out,
        "deletes   forgotten {} days after every node has them; a node away {} days stops holding them",
        settings.tombstone_days,
        settings.stale_days
    );
    say!(out, "store     {}", store.root().display());
    0
}

#[cfg(test)]
mod tests {

    fn forwarded(args: &[&str]) -> Vec<String> {
        let mut out = Out::default();
        let (verb, values) = parse(args, &mut out).unwrap();
        forward(&verb, &values)
    }

    #[test]
    fn the_daemon_gets_options_but_never_local_paths() {
        assert_eq!(
            forwarded(&[
                "put",
                "./notes.md",
                "remuda:///n.md",
                "--replicas",
                "2",
                "--wait"
            ]),
            ["put", "-", "remuda:///n.md", "--replicas", "2", "--wait"]
        );
        assert_eq!(
            forwarded(&["get", "remuda:///n.md", "out.md", "--local", "--no-clobber"]),
            ["get", "remuda:///n.md", "--local"]
        );
        assert_eq!(forwarded(&["ls", "--json"]), ["ls", "--json"]);
        assert_eq!(
            forwarded(&["resolve-conflict", "remuda:///n.md", "--keep", "winner"]),
            ["resolve-conflict", "remuda:///n.md", "--keep", "winner"]
        );
        assert_eq!(forwarded(&["ls", "--conflicts"]), ["ls", "--conflicts"]);
        assert_eq!(
            forwarded(&["config", "--cluster", "home"]),
            ["config", "--cluster", "home"]
        );
    }

    #[test]
    fn recursive_listing_is_forwarded_as_its_long_option() {
        assert_eq!(
            forwarded(&["ls", "-R", "--json"]),
            ["ls", "--recursive", "--json"]
        );
        assert_eq!(forwarded(&["ls", "--recursive"]), ["ls", "--recursive"]);
    }

    #[test]
    fn a_release_probe_lists_the_whole_prefix() {
        assert_eq!(
            destination_args("design/v1"),
            ["ls", "remuda:///design/v1/", "-R", "--json"]
        );
        assert_eq!(
            destination_args("design"),
            ["ls", "remuda:///design/", "-R", "--json"]
        );
    }

    #[test]
    fn help_and_parse_errors_need_no_daemon() {
        let mut out = Out::default();
        assert_eq!(parse(&["help"], &mut out).unwrap_err(), 0);
        assert!(String::from_utf8_lossy(&out.stdout).contains("export-index"));
        let mut out = Out::default();
        assert_eq!(parse(&["put"], &mut out).unwrap_err(), 2);
    }

    use super::*;

    #[test]
    fn every_verb_has_help() {
        for verb in spec(PRIMARY).verbs {
            assert!(usage(&verb.name).contains("Usage"), "{}", verb.name);
        }
        assert!(usage("").contains("resolve"));
    }

    #[test]
    fn the_alias_help_and_errors_name_vfs() {
        let put = usage_for("vfs", "put");
        assert!(put.contains("Example: remuda vfs put"), "{put}");
        assert!(!put.contains("Example: remuda drive put"), "{put}");
        let stderr = alias_stderr(
            "vfs",
            "get",
            b"remuda: drive get: no file\nNext: run `remuda drive ls`.",
        );
        let text = String::from_utf8(stderr).unwrap();
        assert!(text.contains("remuda: vfs get"), "{text}");
        assert!(text.contains("remuda vfs ls"), "{text}");
        assert!(!text.contains("remuda drive"), "{text}");
    }

    #[test]
    fn sync_help_names_the_two_path_form() {
        let help = usage_for("drive", "sync");
        assert!(help.contains("SOURCE"), "{help}");
        assert!(help.contains("DEST"), "{help}");
        assert!(help.contains("--dry-run"), "{help}");
        assert!(help.contains("--verbose"), "{help}");
    }

    #[test]
    fn cluster_sync_is_forwarded_without_a_positional() {
        let mut out = Out::default();
        let (verb, values) = parse(&["sync"], &mut out).unwrap();
        assert_eq!(verb, "sync");
        assert_eq!(forward("sync", &values), ["sync"]);
    }

    #[test]
    fn drive_is_primary_and_vfs_names_its_own_help() {
        assert_eq!(spec(PRIMARY).name, "remuda drive");
        assert_eq!(spec("vfs").name, "remuda vfs");
        let drive = usage_for("drive", "");
        assert!(drive.contains("Usage: remuda drive <COMMAND>"), "{drive}");
        assert!(!drive.contains("remuda vfs"), "{drive}");
        let vfs = usage_for("vfs", "");
        assert!(vfs.contains("Usage: remuda vfs <COMMAND>"), "{vfs}");
        let drive_put = usage_for("drive", "put");
        assert!(drive_put.contains("Usage: remuda drive put"), "{drive_put}");
        let vfs_put = usage_for("vfs", "put");
        assert!(vfs_put.contains("Usage: remuda vfs put"), "{vfs_put}");
    }

    fn prepared(names: &[&str]) -> Prepared {
        let files: Vec<_> = names
            .iter()
            .map(|name| crate::drive::publish::Planned {
                source: std::path::PathBuf::from("/x"),
                relative: (*name).into(),
                size: 1024,
                modified: None,
                identity: None,
                canonical: std::path::PathBuf::from("/x"),
            })
            .collect();
        Prepared {
            prefix: "design".into(),
            base: "design/v1".into(),
            release: "v1".into(),
            plan: crate::drive::publish::Plan {
                bytes: files.len() as u64 * 1024,
                files,
                skipped: vec!["link".into()],
            },
        }
    }

    fn one_entry() -> VfsEntry {
        VfsEntry {
            path: "a/b.html".to_owned(),
            sha256: "a".repeat(64),
            size: 3,
            replicas: 1,
            version: 7,
            writer: "node-a".to_owned(),
            deleted: false,
            mtime: 0,
            vv: Default::default(),
            conflicts: Vec::new(),
        }
    }

    fn one_entry_named(path: &str) -> VfsEntry {
        VfsEntry {
            path: path.to_owned(),
            ..one_entry()
        }
    }

    #[test]
    fn a_listing_prefix_without_a_slash_names_its_children_directory() {
        assert_eq!(directory_path(""), "");
        assert_eq!(directory_path("a"), "a/");
        assert_eq!(directory_path("a/"), "a/");
    }

    #[test]
    fn a_plain_prefix_is_a_file_when_that_file_is_live() {
        let mut index = VfsIndex::default();
        index.entries.insert("a".into(), one_entry_named("a"));
        index
            .entries
            .insert("a/b.html".into(), one_entry_named("a/b.html"));
        let prefix = Prefix {
            path: "a".into(),
            directory: false,
        };
        assert!(matches!(scope(&index, &prefix), Scope::File(_)));
        let directory = Prefix {
            path: "a/".into(),
            directory: true,
        };
        assert!(matches!(scope(&index, &directory), Scope::Dir(path) if path == "a/"));
    }

    #[test]
    fn a_tombstoned_name_is_an_empty_directory_not_a_file() {
        let mut index = VfsIndex::default();
        let mut gone = one_entry_named("gone.md");
        gone.deleted = true;
        index.entries.insert("gone.md".into(), gone);
        let prefix = Prefix {
            path: "gone.md".into(),
            directory: false,
        };
        assert!(matches!(scope(&index, &prefix), Scope::Dir(path) if path == "gone.md/"));
        assert!(index.children("gone.md/").files.is_empty());
    }

    #[test]
    fn a_directory_row_names_its_full_cluster_path() {
        assert_eq!(
            dir_json("a/", "b"),
            serde_json::json!({"kind": "dir", "path": "a/b/"})
        );
        assert_eq!(
            dir_json("", "a"),
            serde_json::json!({"kind": "dir", "path": "a/"})
        );
    }

    fn a_conflict(sha: &str) -> rules::VfsConflict {
        rules::VfsConflict {
            sha256: sha.to_owned(),
            size: 2,
            replicas: 1,
            version: 4,
            writer: "SHA256:them".into(),
            deleted: false,
            mtime: 9,
            vv: Default::default(),
        }
    }

    #[test]
    fn conflict_json_probes_local_bytes_only_for_a_live_side() {
        use std::cell::Cell;
        let sha = "b".repeat(64);
        let calls = Cell::new(0);
        let row = conflict_json(&a_conflict(&sha), &|probed, size| {
            calls.set(calls.get() + 1);
            probed == sha && size == 2
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(row["local"], true);
        assert_eq!(row["version"], 4);
        assert_eq!(row["writer"], "SHA256:them");
        assert_eq!(row["size"], 2);
        assert_eq!(row["deleted"], false);

        let calls = Cell::new(0);
        let mut gone = a_conflict(&sha);
        gone.deleted = true;
        let row = conflict_json(&gone, &|_, _| {
            calls.set(calls.get() + 1);
            true
        });
        assert_eq!(calls.get(), 0, "a deleted side has no local bytes");
        assert_eq!(row["local"], false);
    }

    #[test]
    fn a_slash_prefix_still_finds_conflicts_below_it() {
        let mut index = VfsIndex::default();
        let sha = "d".repeat(64);
        let mut gone = one_entry_named("a/gone");
        gone.deleted = true;
        gone.conflicts.push(a_conflict(&sha));
        index.entries.insert("a/gone".into(), gone);
        let mut other = one_entry_named("a2/other");
        other.conflicts.push(a_conflict(&sha));
        index.entries.insert("a2/other".into(), other);

        let rows = conflict_rows(&index, "a/", &|_, _| false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["path"], "a/gone");
        assert_eq!(conflict_rows(&index, "a", &|_, _| false).len(), 1);
        assert_eq!(
            conflict_rows(&index, "a/", &|_, _| false)[0]["deleted"],
            true
        );
    }

    #[test]
    fn a_children_report_puts_directories_first() {
        let file = one_entry_named("a/hello.txt");
        let children = Children {
            dirs: vec!["sub".into()],
            files: vec![&file],
        };
        let mut out = Out::default();
        assert_eq!(
            children_rows(&mut out, false, "a/", &children, &|_, _| true),
            0
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0].trim(), "sub/");
        assert!(lines[1].ends_with("hello.txt"), "{text}");
        assert!(!text.contains("a/hello.txt"), "{text}");
    }

    #[test]
    fn a_recursive_row_keeps_the_full_path_and_notes_a_missing_copy() {
        let file = one_entry_named("a/hello.txt");
        let mut out = Out::default();
        assert_eq!(file_rows(&mut out, false, &[&file], None, &|_, _| false), 0);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("a/hello.txt"), "{text}");
        assert!(text.contains("(not here)"), "{text}");
    }

    #[test]
    fn child_rows_carry_the_full_directory_path() {
        let file = one_entry_named("a/hello.txt");
        let children = Children {
            dirs: vec!["sub".into()],
            files: vec![&file],
        };
        let rows = child_rows("a/", &children, &|_, _| false);
        assert_eq!(
            rows[0],
            serde_json::json!({"kind": "dir", "path": "a/sub/"})
        );
        assert_eq!(rows[1]["path"], "a/hello.txt");
        assert_eq!(rows[1]["kind"], "file");
        assert_eq!(rows[1]["local"], false);
    }

    #[test]
    fn a_file_row_keeps_every_field_and_names_its_kind() {
        let row = entry_json(&one_entry(), |_, _| false);
        assert_eq!(row["kind"], "file");
        assert_eq!(row["path"], "a/b.html");
        assert_eq!(row["version"], serde_json::json!(7));
        assert_eq!(row["sha256"], serde_json::json!("a".repeat(64)));
        assert_eq!(row["size"], serde_json::json!(3));
        assert_eq!(row["replicas"], serde_json::json!(1));
        assert_eq!(row["writer"], "node-a");
        assert_eq!(row["mtime"], serde_json::json!(0));
        assert_eq!(row["local"], false);
        assert_eq!(row["deleted"], serde_json::json!(false));
        assert_eq!(row["conflicts"], serde_json::json!([]));
    }

    #[test]
    fn list_dir_dispatches_on_the_recursive_flag() {
        let mut index = VfsIndex::default();
        for path in ["a/hello.txt", "a/sub/two.md"] {
            index.entries.insert(path.into(), one_entry_named(path));
        }
        let mut out = Out::default();
        assert_eq!(
            list_dir(&mut out, false, "a/", false, &index, &|_, _| true),
            0
        );
        let shallow = String::from_utf8_lossy(&out.stdout);
        assert!(shallow.contains("sub/"), "{shallow}");
        assert!(shallow.contains("hello.txt"), "{shallow}");
        assert!(!shallow.contains("two.md"), "{shallow}");

        let mut out = Out::default();
        assert_eq!(
            list_dir(&mut out, false, "a/", true, &index, &|_, _| true),
            0
        );
        let deep = String::from_utf8_lossy(&out.stdout);
        assert!(deep.contains("a/sub/two.md"), "{deep}");
        assert!(deep.contains("a/hello.txt"), "{deep}");
    }

    #[test]
    fn a_conflict_report_says_none_or_rows_then_advice() {
        let mut out = Out::default();
        assert_eq!(
            say_conflict_report(&[], &mut out, |_, _| panic!("no row for none")),
            0
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "No conflicts.");

        let file = one_entry_named("a/x");
        let mut out = Out::default();
        assert_eq!(
            say_conflict_report(&[&file], &mut out, |out, entry| {
                say!(out, "row {}", entry.path);
            }),
            0
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("row a/x"), "{text}");
        assert!(text.contains("resolve-conflict"), "{text}");
    }

    fn release_report(removed: usize, bytes: u64) -> crate::drive::store::release::ReleaseReport {
        crate::drive::store::release::ReleaseReport {
            removed,
            bytes,
            ..Default::default()
        }
    }

    #[test]
    fn a_dry_run_report_names_the_release_and_the_skips() {
        let mut out = Out::default();
        say_plan(&prepared(&["a.html"]), &mut out);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("Would publish 1 files (1.0 KiB) as v1 to remuda:///design/v1/."),
            "{text}"
        );
        assert!(
            text.contains("skipped (not a regular file): link"),
            "{text}"
        );
    }

    fn finish_with_call(call: &DaemonCall<'_>, pointer: bool) -> (u8, String) {
        let base = "design/v1".to_string();
        let prefix = "design".to_string();
        let release = "v1".to_string();
        let plan = crate::drive::publish::Plan {
            files: Vec::new(),
            bytes: 0,
            skipped: Vec::new(),
        };
        let mut out = Out::default();
        let finished = Finished {
            socket: Path::new("/x"),
            prefix: &prefix,
            base: &base,
            release: &release,
            plan: &plan,
            min_copies: None,
        };
        let code = finish_with(call, finished, pointer, &mut out);
        (code, String::from_utf8_lossy(&out.stderr).to_string())
    }

    #[test]
    fn a_refused_complete_does_not_touch_current() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |args: Vec<String>, _input: Option<Vec<u8>>| {
            seen.borrow_mut().push(args[2].clone());
            Ok((1, Vec::new(), "bad path".to_string()))
        };
        let (code, error) = finish_with_call(&call, true);
        assert_eq!(code, 1);
        assert_eq!(seen.borrow().len(), 1, "CURRENT must not follow");
        assert!(seen.borrow()[0].ends_with("/COMPLETE"));
        assert!(error.contains("COMPLETE was not written"), "{error}");
        assert!(!error.contains("CURRENT"), "{error}");
    }

    #[test]
    fn an_unconfirmed_complete_says_unknown_and_asks_for_a_check() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |args: Vec<String>, _input: Option<Vec<u8>>| {
            seen.borrow_mut().push(args[2].clone());
            Err("timed out".to_string())
        };
        let (code, error) = finish_with_call(&call, true);
        assert_eq!(code, 1);
        assert_eq!(seen.borrow().len(), 1);
        assert!(error.contains("could not be confirmed"), "{error}");
        assert!(error.contains("drive stat"), "{error}");
    }

    #[test]
    fn a_short_complete_still_writes_current_and_exits_75() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |args: Vec<String>, _input: Option<Vec<u8>>| {
            let uri = args[2].clone();
            let short = uri.ends_with("/COMPLETE");
            seen.borrow_mut().push(uri);
            Ok((if short { 75 } else { 0 }, Vec::new(), "short".to_string()))
        };
        let (code, error) = finish_with_call(&call, true);
        assert_eq!(code, EXIT_TEMPFAIL);
        assert_eq!(seen.borrow().len(), 2, "CURRENT follows a written marker");
        assert!(error.contains("COMPLETE is written here"), "{error}");
    }

    #[test]
    fn a_short_current_exits_75_after_both_writes() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |args: Vec<String>, _input: Option<Vec<u8>>| {
            let uri = args[2].clone();
            let short = uri.ends_with("/CURRENT");
            seen.borrow_mut().push(uri);
            Ok((if short { 75 } else { 0 }, Vec::new(), "short".to_string()))
        };
        let (code, error) = finish_with_call(&call, true);
        assert_eq!(code, EXIT_TEMPFAIL);
        assert_eq!(seen.borrow().len(), 2);
        assert!(error.contains("CURRENT is written here"), "{error}");
    }

    #[test]
    fn a_refused_current_is_a_failure_after_complete() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |args: Vec<String>, _input: Option<Vec<u8>>| {
            let uri = args[2].clone();
            let current = uri.ends_with("/CURRENT");
            seen.borrow_mut().push(uri);
            if current {
                Ok((1, Vec::new(), "bad pointer".to_string()))
            } else {
                Ok((0, Vec::new(), String::new()))
            }
        };
        let (code, error) = finish_with_call(&call, true);
        assert_eq!(code, 1);
        assert_eq!(seen.borrow().len(), 2);
        assert!(error.contains("CURRENT was not written"), "{error}");
    }

    #[test]
    fn a_marker_failure_says_whether_it_is_certain() {
        let refusal = MarkerError::Refused("bad path".into());
        let refused = marker_words(&refusal);
        assert_eq!(refused.0, "was not written");
        assert_eq!(refused.1, "bad path");
        let timeout = MarkerError::Unconfirmed("timed out".into());
        let unknown = marker_words(&timeout);
        assert_eq!(unknown.0, "could not be confirmed");
        assert_eq!(unknown.1, "timed out");
    }

    fn plain_plan(names: &[&str]) -> crate::drive::publish::Plan {
        let files: Vec<_> = names
            .iter()
            .map(|name| crate::drive::publish::Planned {
                source: std::path::PathBuf::from("/x"),
                relative: (*name).into(),
                size: 1,
                modified: None,
                identity: None,
                canonical: std::path::PathBuf::from("/x"),
            })
            .collect();
        crate::drive::publish::Plan {
            bytes: files.len() as u64,
            files,
            skipped: Vec::new(),
        }
    }

    #[test]
    fn a_read_refusal_stops_before_any_put() {
        use std::cell::Cell;
        let plan = plain_plan(&["a.txt", "b.txt"]);
        let calls = Cell::new(0);
        let call = |_args: Vec<String>, _input: Option<Vec<u8>>| {
            calls.set(calls.get() + 1);
            Ok((0, Vec::new(), String::new()))
        };
        let refuse = |_file: &crate::drive::publish::Planned| Err("changed".to_string());
        let uploaded = upload_release_with(&call, &refuse, "design/v1", &plan, None);
        assert_eq!(uploaded.files, 0);
        assert_eq!(calls.get(), 0, "no put may run after a read refusal");
        assert!(uploaded.failure.is_some());
    }

    #[test]
    fn a_read_refusal_after_one_file_keeps_that_count() {
        use std::cell::Cell;
        let plan = plain_plan(&["a.txt", "b.txt"]);
        let reads = Cell::new(0);
        let calls = Cell::new(0);
        let verify = |_file: &crate::drive::publish::Planned| {
            let n = reads.get();
            reads.set(n + 1);
            if n == 0 {
                Ok(b"x".to_vec())
            } else {
                Err("changed".to_string())
            }
        };
        let call = |_args: Vec<String>, _input: Option<Vec<u8>>| {
            calls.set(calls.get() + 1);
            Ok((0, Vec::new(), String::new()))
        };
        let uploaded = upload_release_with(&call, &verify, "design/v1", &plan, None);
        assert_eq!(uploaded.files, 1);
        assert_eq!(uploaded.bytes, 1);
        assert_eq!(calls.get(), 1);
        assert!(uploaded.failure.is_some());
    }

    #[test]
    fn put_args_name_the_file_and_optional_copies() {
        assert_eq!(
            put_args("design/v1", "a/b.html", None),
            ["put", "-", "remuda:///design/v1/a/b.html"]
        );
        assert_eq!(
            put_args("design/v1", "a.html", Some("2")),
            [
                "put",
                "-",
                "remuda:///design/v1/a.html",
                "--min-copies",
                "2"
            ]
        );
    }

    #[test]
    fn a_failed_first_put_is_not_counted_as_uploaded() {
        let plan = plain_plan(&["a.txt", "b.txt"]);
        let call = |_args: Vec<String>, _input: Option<Vec<u8>>| Err("gone".to_string());
        let verify = |_file: &crate::drive::publish::Planned| Ok(b"x".to_vec());
        let uploaded = upload_release_with(&call, &verify, "design/v1", &plan, None);
        assert_eq!(uploaded.files, 0);
        assert_eq!(uploaded.bytes, 0);
        assert!(uploaded.failure.is_some());
    }

    #[test]
    fn a_short_put_counts_and_the_upload_continues() {
        use std::cell::Cell;
        let plan = plain_plan(&["a.txt", "b.txt"]);
        let calls = Cell::new(0);
        let call = |_args: Vec<String>, _input: Option<Vec<u8>>| {
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 {
                Ok((EXIT_TEMPFAIL, Vec::new(), "short".to_string()))
            } else {
                Ok((0, Vec::new(), String::new()))
            }
        };
        let verify = |_file: &crate::drive::publish::Planned| Ok(b"x".to_vec());
        let uploaded = upload_release_with(&call, &verify, "design/v1", &plan, None);
        assert_eq!(uploaded.files, 2);
        assert_eq!(uploaded.short, 1);
        assert!(uploaded.failure.is_none());
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_stopped_upload_counts_only_the_files_that_arrived() {
        let prepared = prepared(&["a.html", "b.html"]);
        let uploaded = Uploaded {
            files: 0,
            bytes: 0,
            short: 0,
            failure: None,
        };
        let mut out = Out::default();
        say_upload_failure(&prepared, &uploaded, "b.html: nope", &mut out);
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("0 of 2 files are in"), "{text}");
        assert!(text.contains("1 failed and 1 were not attempted"), "{text}");
        assert!(text.contains("COMPLETE was not written"), "{text}");
    }

    #[test]
    fn a_put_code_means_done_short_or_failed() {
        assert_eq!(put_result(0), Put::Done);
        assert_eq!(put_result(EXIT_TEMPFAIL), Put::Short);
        assert_eq!(put_result(1), Put::Failed);
        assert_eq!(put_result(2), Put::Failed);
    }

    #[test]
    fn a_daemon_answer_keeps_its_exit_code_and_decodes_text() {
        let reply = Ok(Response::CommandResult {
            exit_code: 75,
            stdout_base64: BASE64.encode(b"ok\n"),
            stderr_base64: BASE64.encode(b"short copies\n"),
        });
        let (code, stdout, stderr) = decode_answer(reply).unwrap();
        assert_eq!(code, 75);
        assert_eq!(stdout, b"ok\n");
        assert_eq!(stderr, "short copies");
        assert_eq!(
            decode_answer(Ok(Response::Error("nope".into()))).unwrap_err(),
            "nope"
        );
        assert!(decode_answer(Ok(Response::Ok))
            .unwrap_err()
            .contains("unexpected daemon answer"));
        let io_error = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "gone");
        assert!(decode_answer(Err(io_error))
            .unwrap_err()
            .contains("daemon request failed"));
    }

    #[test]
    fn a_destination_is_empty_only_for_an_empty_json_array() {
        assert!(destination_answer(b"[]", "design", "v1").is_ok());
        assert!(destination_answer(b"[{\"path\":\"a\"}]", "design", "v1")
            .unwrap_err()
            .contains("already has files"));
        assert!(destination_answer(b"not json", "design", "v1")
            .unwrap_err()
            .contains("cannot read the listing"));
        assert!(destination_answer(b"{}", "design", "v1")
            .unwrap_err()
            .contains("cannot read the listing"));
    }

    #[test]
    fn a_publish_prefix_must_name_this_cluster() {
        assert_eq!(publish_prefix("remuda:///design").unwrap(), "design");
        assert_eq!(publish_prefix("remuda:///").unwrap(), "");
        assert!(publish_prefix("remuda://home/design").is_err());
        assert!(publish_prefix("/design").is_err());
        assert!(publish_prefix("remuda:///a/../b").is_err());
    }

    #[test]
    fn a_read_limit_is_absent_or_whole_bytes() {
        let mut values = Map::new();
        assert_eq!(read_limit(&values).unwrap(), None);
        values.insert("max-bytes".to_owned(), Value::String("10".to_owned()));
        assert_eq!(read_limit(&values).unwrap(), Some(10));
        values.insert("max-bytes".to_owned(), Value::String("ten".to_owned()));
        assert!(read_limit(&values).unwrap_err().contains("whole bytes"));
    }

    #[test]
    fn a_read_envelope_keeps_its_code_and_exits_zero() {
        let mut out = Out::default();
        let error = VfsError::new(VfsErrorKind::NotFound, "no file at /a");
        assert_eq!(read_envelope(&mut out, &error), 0);
        let json: Value =
            serde_json::from_slice(&out.stdout).expect("the envelope is one JSON object");
        assert_eq!(json["ok"], Value::Bool(false));
        assert_eq!(json["code"], Value::String("not_found".to_owned()));
        assert_eq!(json["detail"], Value::String("no file at /a".to_owned()));
        assert!(out.stderr.is_empty());
    }

    #[test]
    fn a_limit_is_answered_before_the_blob_moves() {
        use std::cell::Cell;
        let entry = one_entry();
        let called = Cell::new(false);
        let json = read_body(&entry, 1, || {
            called.set(true);
            Ok((one_entry(), b"abc".to_vec()))
        });
        assert_eq!(json["code"], Value::String("too_large".to_owned()));
        assert!(!called.get(), "the fetch must not run past the limit");
    }

    #[test]
    fn a_blob_that_grew_past_the_limit_is_refused_after_the_fetch() {
        let entry = one_entry();
        let json = read_body(&entry, 3, || Ok((one_entry(), b"abcd".to_vec())));
        assert_eq!(json["code"], Value::String("too_large".to_owned()));
        assert_eq!(json["size"], Value::from(4));
    }

    #[test]
    fn a_fetch_after_an_overwrite_names_the_fetched_entry() {
        let snapshot = one_entry();
        let mut fetched = one_entry();
        fetched.sha256 = "b".repeat(64);
        fetched.version = 9;
        let json = read_body(&snapshot, 10, || Ok((fetched, b"xyz".to_vec())));
        assert_eq!(json["sha256"], Value::String("b".repeat(64)));
        assert_eq!(json["version"], Value::from(9));
        assert_eq!(json["content"], Value::String("eHl6".to_owned()));
    }

    #[test]
    fn a_fetch_error_keeps_the_stable_envelope() {
        let entry = one_entry();
        let error = VfsError::new(VfsErrorKind::Unreachable, "no holder");
        let json = read_body(&entry, 10, || Err(error));
        assert_eq!(json["code"], Value::String("unreachable".to_owned()));
        assert_eq!(json["ok"], Value::Bool(false));
    }

    #[test]
    fn a_large_file_is_refused_with_its_size_before_reading_it() {
        let json = too_large_envelope(2048, 1024);
        assert_eq!(json["code"], Value::String("too_large".to_owned()));
        assert_eq!(json["size"], Value::from(2048));
        assert!(json["detail"].as_str().unwrap().contains("1024"));
    }

    #[test]
    fn a_read_envelope_names_the_file_and_base64s_the_bytes() {
        let entry = one_entry();
        let json = content_envelope(&entry, b"abc");
        assert_eq!(json["ok"], Value::Bool(true));
        assert_eq!(json["path"], Value::String("a/b.html".to_owned()));
        assert_eq!(json["version"], Value::from(7));
        assert_eq!(json["size"], Value::from(3));
        assert_eq!(json["content"], Value::String("YWJj".to_owned()));
    }

    #[test]
    fn release_options_default_and_refuse_bad_seconds() {
        let values = Map::new();
        let (dry, older, include) = release_options(&values).unwrap();
        assert!(!dry);
        assert!(older.is_zero(), "no --older-than means no age floor");
        assert!(!include);

        let mut values = Map::new();
        values.insert("dry-run".into(), Value::Bool(true));
        values.insert("include-resolved".into(), Value::Bool(true));
        values.insert("older-than".into(), Value::String("60".into()));
        let (dry, older, include) = release_options(&values).unwrap();
        assert!(dry && include);
        assert_eq!(older, std::time::Duration::from_secs(60));

        values.insert("older-than".into(), Value::String("x".into()));
        assert!(release_options(&values)
            .unwrap_err()
            .contains("whole seconds"));
    }

    #[test]
    fn release_says_nothing_to_do_with_the_reasons_kept() {
        let mut kept = release_report(0, 0);
        kept.placed = 2;
        kept.written = 1;
        let lines = release_lines(&kept);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].starts_with("Nothing to release: kept 3 copies"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("placed here 2"), "{}", lines[0]);
    }

    #[test]
    fn release_reports_what_it_freed_and_each_follow_up() {
        let mut freed = release_report(1, 1536);
        freed.resolved = 1;
        freed.unconfirmed = 1;
        freed.last_copy = 1;
        let lines = release_lines(&freed);
        assert!(
            lines[0].starts_with("Released 1 copy, 1.5 KiB"),
            "{}",
            lines[0]
        );
        let all = lines.join("\n");
        assert!(all.contains("--include-resolved"), "{all}");
        assert!(all.contains("status --copies"), "{all}");
        assert!(all.contains("no other node is placed"), "{all}");
    }

    #[test]
    fn a_dry_run_says_would_release() {
        let mut dry = release_report(2, 2048);
        dry.dry_run = true;
        let lines = release_lines(&dry);
        assert!(
            lines[0].starts_with("Would release 2 copies"),
            "{}",
            lines[0]
        );
    }

    #[test]
    fn put_with_no_peer_reached_is_a_temporary_failure() {
        let none = push_outcome(4, 0);
        assert!(none.only_here);
        assert_eq!(none.told.as_deref(), Some("Told 0 of 4 peers about it."));
        assert!(none
            .warning
            .as_deref()
            .is_some_and(|text| text.contains("stored on this node only") && text.contains("75")));

        let some = push_outcome(4, 1);
        assert!(!some.only_here);
        assert_eq!(some.told.as_deref(), Some("Told 1 of 4 peers about it."));
        assert_eq!(some.warning, None);

        // A one-node cluster has nobody to tell; that is not a failure.
        let alone = push_outcome(0, 0);
        assert!(!alone.only_here);
        assert_eq!(alone.told, None);
        assert_eq!(alone.warning, None);
    }

    #[test]
    fn min_copies_is_checked_against_the_copies_wanted() {
        assert_eq!(parse_min_copies("2", 3), Ok(2));
        assert_eq!(parse_min_copies("3", 3), Ok(3));
        assert!(parse_min_copies("4", 3).is_err_and(|e| e.contains("1-3")));
        assert!(parse_min_copies("0", 3).is_err());
        assert!(parse_min_copies("x", 3).is_err());
        assert_eq!(
            forwarded(&["put", "a", "remuda:///n.md", "--min-copies", "2"]),
            ["put", "-", "remuda:///n.md", "--min-copies", "2"]
        );
    }

    #[test]
    fn too_few_copies_in_time_is_a_temporary_failure_not_a_rollback() {
        assert_eq!(min_copies_outcome(2, 2), ("2 copies confirmed.".into(), 0));
        let (said, code) = min_copies_outcome(1, 3);
        assert_eq!(code, EXIT_TEMPFAIL);
        assert!(said.starts_with("committed here, but only 1 of 3 copies confirmed"));
        assert!(said.contains("still replicating"));
    }

    fn peer(node: &str) -> crate::drive::status::PeerStatus {
        crate::drive::status::PeerStatus {
            node: node.into(),
            down_secs: None,
            last_pull: Some(1_000 - 150),
            stale: false,
            old_build: false,
            caps: Some(vec!["take".into()]),
            deletes_unpulled: 0,
        }
    }

    fn report() -> StatusReport {
        StatusReport {
            node: "node-me".into(),
            live: 12,
            entries: 15,
            conflict_paths: 0,
            local_copies: 9,
            local_bytes: 3 * 1024 * 1024 / 2,
            retry_waiting: 2,
            replicas: 3,
            tombstone_days: 7,
            stale_days: 30,
            now: 1_000,
            peers: vec![peer("node-a")],
            copies: None,
            old_stores: Vec::new(),
        }
    }

    #[test]
    fn status_reports_counts_peers_and_settings() {
        let mut report = report();
        report.conflict_paths = 2;
        let mut down = peer("node-b");
        (down.down_secs, down.last_pull, down.caps) = (Some(3 * 3_600), None, None);
        down.deletes_unpulled = 3;
        let mut old = peer("node-c");
        (old.old_build, old.stale, old.caps) = (true, true, None);
        report.peers.extend([down, old]);
        report.old_stores = vec![crate::drive::status::OldStore {
            path: "/s/cluster.left-20261022/vfs".into(),
            bytes: 2 * 1024 * 1024,
        }];
        let text = status_lines(&report).join("\n");
        for want in [
            "Old stores: 1 set aside by `cluster leave` or `init --new-identity`, 2.0 MiB; delete each once you no longer need it: /s/cluster.left-20261022/vfs",
            "Files: 12 live of 10000; index 15 of 30000 entries (3 deletes remembered)",
            "Conflicts: 2 paths (remuda drive ls --conflicts)",
            "This node (node-me): 9 copies, 1.5 MiB; 2 copies waiting to retry",
            "  node-a         up; pulled from here 2m ago; caps: take",
            "  node-b         down 3h; never pulled from here; holds back 3 deletes",
            "  node-c         old build; pulled from here 2m ago; stale (over 30 days): no longer holds deletes back",
            "Settings: replicas 3, tombstone-days 7, stale-days 30",
            "Copies: run `remuda drive status --copies` to ask the nodes.",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
    }

    #[test]
    fn status_copies_name_short_files_and_silent_nodes() {
        let mut report = report();
        report.copies = Some(crate::drive::status::CopyStatus {
            complete: 10,
            short: vec![("a.txt".into(), 1, 3), ("b.txt".into(), 0, 2)],
            no_copy: 1,
            unanswered: vec!["node-b".into()],
        });
        let text = status_lines(&report).join("\n");
        assert!(
            text.contains("Copies: 10 files complete; 2 short (first: a.txt 1 of 3, b.txt 0 of 2); 1 with no confirmed copy"),
            "{text}"
        );
        assert!(text.contains("Not answered in time: node-b"), "{text}");
        assert_eq!(duration_text(59), "59s");
        assert_eq!(duration_text(3 * 86_400), "3d");
        assert_eq!(bytes_text(512), "512 B");
    }

    #[test]
    fn drain_says_when_it_is_safe_to_leave_and_what_blocks_it() {
        let mut report = DrainReport {
            node: "node-abcd".into(),
            files: 3,
            remaining: 2,
            ..DrainReport::default()
        };
        let (lines, code) = drain_outcome(&report);
        assert_eq!(code, 0);
        assert!(lines[1].contains("remuda cluster revoke node-abcd"));

        report.short = vec!["a.txt".into()];
        report.too_old = vec!["node-old".into()];
        let (lines, code) = drain_outcome(&report);
        assert_eq!(code, EXIT_TEMPFAIL);
        assert!(lines[0].contains("1 of 3 files") && lines[0].contains("a.txt"));
        assert!(lines[1].contains("upgrade node-old"));

        report.remaining = 0;
        assert!(drain_outcome(&report).0[1].contains("no other node is up"));
    }

    #[test]
    fn replicas_are_range_checked() {
        assert_eq!(parse_replicas("3"), Ok(3));
        assert!(parse_replicas("0").is_err());
        assert!(parse_replicas("17").is_err());
        assert!(parse_replicas("x").is_err());
    }
}

#[cfg(test)]
mod grep_tests {
    use super::*;

    #[test]
    fn grep_rejects_a_conflict_arriving_after_snapshot() {
        let original = VfsEntry {
            path: "note".into(),
            sha256: "x".into(),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "w".into(),
            deleted: false,
            mtime: 1,
            vv: Default::default(),
            conflicts: vec![],
        };
        let mut fetched = original.clone();
        fetched.conflicts.push(rules::VfsConflict {
            sha256: "y".into(),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "peer".into(),
            deleted: false,
            mtime: 1,
            vv: Default::default(),
        });
        assert_eq!(grep_entry_problem(&original, &fetched), Some("conflict"));
    }

    #[test]
    fn grep_regex_fixed_and_invert_use_grep_semantics() {
        let dir = std::env::temp_dir().join(format!("remuda-grep-regex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = VfsStore::open_at(&dir.join("vfs")).unwrap();
        store.put("file", b"cat\nc.t\ncut\n", 1, "test").unwrap();
        for (args, expected) in [
            (
                vec!["grep", "c.t"],
                "remuda:///file:1:cat\nremuda:///file:2:c.t\nremuda:///file:3:cut\n",
            ),
            (vec!["grep", "-F", "c.t"], "remuda:///file:2:c.t\n"),
            (vec!["grep", "-v", "c.t"], ""),
        ] {
            let (_, values) = parse(&args, &mut Out::default()).unwrap();
            let mut out = Out::default();
            let exit = grep(&store, &values, &mut out);
            assert_eq!(exit, if expected.is_empty() { 1 } else { 0 });
            assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
        }
        let (_, values) = parse(&["grep", "["], &mut Out::default()).unwrap();
        let mut out = Out::default();
        assert_eq!(grep(&store, &values, &mut out), 2);
        assert!(!out.stderr.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grep_json_respects_limit_after_escaping() {
        let dir = std::env::temp_dir().join(format!("remuda-grep-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = VfsStore::open_at(&dir.join("vfs")).unwrap();
        let line = format!("needle{}\n", "\\\"".repeat(2000));
        store
            .put("file", line.repeat(120).as_bytes(), 1, "test")
            .unwrap();
        let mut out = Out::default();
        let values = serde_json::json!({"PATTERN":"needle", "json":true});
        assert_eq!(grep(&store, values.as_object().unwrap(), &mut out), 2);
        assert!(
            out.stdout.len() <= GREP_MAX_OUTPUT,
            "{} bytes",
            out.stdout.len()
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["complete"], false);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grep_invert_selects_nonmatching_lines_with_concise_default_output() {
        let dir = std::env::temp_dir().join(format!("remuda-grep-invert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = VfsStore::open_at(&dir.join("vfs")).unwrap();
        store
            .put("notes/a.txt", b"alpha\nneedle\nomega\n", 1, "test")
            .unwrap();
        let mut parse_out = Out::default();
        let (verb, values) = parse(
            &["grep", "-v", "needle", "remuda:///notes/"],
            &mut parse_out,
        )
        .unwrap();
        assert_eq!(verb, "grep");
        let mut out = Out::default();
        assert_eq!(grep(&store, &values, &mut out), 0);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "remuda:///notes/a.txt:1:alpha\nremuda:///notes/a.txt:3:omega\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grep_reports_lines_and_partial_binary_without_losing_matches() {
        let dir = std::env::temp_dir().join(format!("remuda-grep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = VfsStore::open_at(&dir.join("vfs")).unwrap();
        store
            .put(
                "notes/a.txt",
                b"zero\nneedle here\nneedle again\n",
                1,
                "test",
            )
            .unwrap();
        store
            .put("notes/b.bin", b"needle\0binary", 1, "test")
            .unwrap();
        store
            .put("elsewhere/c.txt", b"needle\n", 1, "test")
            .unwrap();
        let mut out = Out::default();
        let values = serde_json::json!({"PATTERN":"needle", "PREFIX":"remuda:///notes/", "json":true, "local":true});
        assert_eq!(grep(&store, values.as_object().unwrap(), &mut out), 2);
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["matches"].as_array().unwrap().len(), 2);
        assert_eq!(result["matches"][0]["line"], 2);
        assert_eq!(result["matches"][0]["text"], "needle here");
        assert_eq!(result["matches"][0]["uri"], "remuda:///notes/a.txt");
        assert_eq!(result["skipped"][0]["reason"], "binary");
        assert_eq!(result["complete"], false);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grep_marks_unavailable_or_oversize_files_and_no_match() {
        let dir = std::env::temp_dir().join(format!("remuda-grep-limits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = VfsStore::open_at(&dir.join("vfs")).unwrap();
        let missing = store.put("missing", b"needle", 1, "test").unwrap();
        store
            .put("large", &vec![b'x'; GREP_MAX_FILE as usize + 1], 1, "test")
            .unwrap();
        std::fs::remove_file(store.blob_path(&missing.sha256).unwrap()).unwrap();
        let values = serde_json::json!({"PATTERN":"needle", "json":true, "local":true});
        let mut out = Out::default();
        assert_eq!(grep(&store, values.as_object().unwrap(), &mut out), 2);
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["skipped"].as_array().unwrap().len(), 2);
        assert_eq!(result["complete"], false);
        let mut out = Out::default();
        let values =
            serde_json::json!({"PATTERN":"absent", "PREFIX":"remuda:///empty/", "json":true});
        assert_eq!(grep(&store, values.as_object().unwrap(), &mut out), 1);
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["complete"], true);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
