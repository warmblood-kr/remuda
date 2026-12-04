//! Disposable Android binding for the shared paired workspace.

use jni::errors::{Error as JavaError, ThrowRuntimeExAndDefault};
use jni::objects::{JByteArray, JClass, JObjectArray, JString};
use jni::{jni_str, Env, EnvUnowned};
use remuda::cluster::membership::join::{generate_client_key, OperatorGateway};
use remuda::cluster::operator::browser::{DriveReadError, Reply as DriveReply};
use remuda::cluster::operator::pairing::{PairedConnection, PairedInvitation, PairedProfile};
use remuda::document::links;
use remuda::document::web::{self, Navigation, Origin, Page};
use remuda::session::input::{InputTransport, MAX_BATCH};
use remuda::terminal::links::Target as LinkTarget;
use remuda::workspace::inbox::{
    Failure, Message, PageMove, PairedInbox, Reply, Request as InboxRequest, Selection,
};
use remuda::SystemWallClock;
use remuda_core::protocol::{Request as DaemonRequest, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

static CONNECTION: Mutex<Option<PairedConnection>> = Mutex::new(None);
static DOCUMENT: Mutex<Option<Arc<DocumentPreview>>> = Mutex::new(None);

struct DocumentPreview {
    connection: PairedConnection,
    origin: Origin,
    page: Page,
}

fn active_document(url: &str) -> Option<Arc<DocumentPreview>> {
    let locked = DOCUMENT.lock().ok()?;
    locked
        .as_ref()
        .filter(|preview| preview.origin.url().as_str() == url)
        .cloned()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    address: SocketAddr,
    issuer: String,
    issuer_key: [u8; 32],
    standby: Option<OperatorGateway>,
    standby_fingerprint: Option<String>,
}

fn install(profile: Profile, key: Zeroizing<Vec<u8>>) -> io::Result<()> {
    if key.len() != 32 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    *CONNECTION
        .lock()
        .map_err(|_| io::Error::other("paired workspace state unavailable"))? =
        Some(PairedConnection::new(
            PairedProfile {
                address: profile.address,
                issuer: profile.issuer,
                issuer_key: profile.issuer_key,
                standby: profile.standby,
                standby_fingerprint: profile.standby_fingerprint,
            },
            Arc::new(SystemWallClock::new()),
            move || Ok(key.clone()),
        ));
    Ok(())
}

fn pair(invitation: &str, fingerprint: &str, key: Zeroizing<Vec<u8>>) -> io::Result<Value> {
    let invitation = PairedInvitation::decode(invitation.trim())?;
    let standby = invitation.redeem(fingerprint.trim(), &key, &SystemWallClock::new())?;
    let issuer = invitation.issuer();
    let profile = Profile {
        address: issuer.issuer_addr,
        issuer: issuer.issuer_fingerprint.clone(),
        issuer_key: issuer.issuer_static_pubkey,
        standby,
        standby_fingerprint: match &invitation {
            PairedInvitation::Client(_) => None,
            PairedInvitation::Operator(line) => Some(line.standby_fingerprint.clone()),
        },
    };
    let encoded_profile = serde_json::to_string(&profile)?;
    install(profile, key)?;
    Ok(json!(encoded_profile))
}

fn inspect_invitation(link: &str) -> io::Result<Value> {
    let invite = PairedInvitation::decode_browser_link(link)?;
    Ok(json!({
        "invitation": invite.encode()?,
        "address": invite.issuer().issuer_addr,
        "fingerprint": invite.issuer().issuer_fingerprint,
    }))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Catalog,
    NodeStatus {
        node: String,
    },
    Preview {
        target: Target,
    },
    TerminalLine {
        target: Target,
        line: String,
    },
    Inbox {
        target: Target,
        action: InboxAction,
    },
    Drive {
        directory: Option<String>,
        after: Option<String>,
    },
    Document {
        uri: String,
    },
    RequestId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    node: String,
    session: String,
    instance_id: String,
}

impl From<Target> for Selection {
    fn from(target: Target) -> Self {
        Self {
            peer: Some(target.node),
            name: target.session,
            instance: target.instance_id,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum InboxAction {
    List {
        after_seq: Option<u64>,
    },
    Thread {
        thread_id: String,
        after_seq: Option<u64>,
    },
    Open {
        message_id: String,
    },
    Submit {
        request_id: String,
        text: String,
        reply_to: Option<String>,
        subject: Option<String>,
    },
}

fn request(command: Request) -> io::Result<Value> {
    if matches!(command, Request::RequestId) {
        return PairedConnection::new_inbox_request_id().map(|id| json!(id));
    }
    let connection = CONNECTION
        .lock()
        .map_err(|_| io::Error::other("paired workspace state unavailable"))?
        .clone()
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    match command {
        Request::Catalog => {
            let nodes = connection.refresh_catalog().accept()?;
            if let Some(issuer) = nodes.iter().find(|node| node.issuer) {
                connection.observe_primary(issuer);
            }
            Ok(serde_json::to_value(nodes)?)
        }
        Request::NodeStatus { node } => {
            Ok(serde_json::to_value(connection.node_status(Some(&node))?)?)
        }
        Request::Preview {
            target:
                Target {
                    node,
                    session,
                    instance_id,
                },
        } => {
            let terminal = connection
                .bind(Some(&node), &session, &instance_id)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            match terminal.capture(0)? {
                Response::StyledScreen {
                    rows,
                    instance_id: Some(captured),
                    ..
                } if captured == instance_id => Ok(json!(rows
                    .into_iter()
                    .map(|row| row.into_iter().map(|run| run.text).collect::<String>())
                    .collect::<Vec<_>>())),
                _ => Err(io::Error::from(io::ErrorKind::NotFound)),
            }
        }
        Request::Inbox { target, action } => inbox(PairedInbox(connection), target.into(), action),
        Request::TerminalLine { target, line } => terminal_line(&connection, target, line),
        Request::Drive { directory, after } => match connection.list_drive(directory, after)? {
            DriveReply::Directory(listing) => Ok(serde_json::to_value(listing)?),
            DriveReply::Denied => Err(io::ErrorKind::PermissionDenied.into()),
            _ => Err(io::Error::other("Drive listing is unavailable")),
        },
        Request::Document { uri } => document(&connection, &uri),
        Request::RequestId => unreachable!(),
    }
}

fn terminal_line(connection: &PairedConnection, target: Target, line: String) -> io::Result<Value> {
    if line.len() >= MAX_BATCH || line.trim().is_empty() || line.chars().any(char::is_control) {
        return Ok(json!({"notice": "Enter one line of terminal input."}));
    }
    let mut bytes = line.into_bytes();
    bytes.push(b'\r');
    let mut terminal = connection
        .bind(Some(&target.node), &target.session, &target.instance_id)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let request = DaemonRequest::RemoteInputLine {
        name: target.session,
        instance_id: target.instance_id,
        client_id: PairedConnection::new_inbox_request_id()?,
        seq: 1,
        bytes,
    };
    let notice = match terminal.send(&request) {
        Ok(Response::Ack { .. }) => return Ok(json!({"applied": true})),
        Ok(Response::Error(_) | Response::RemoteControlDisabled) => {
            "Terminal input was refused. Check the device grant and node settings."
        }
        Ok(Response::WrongInstance) => "The session has changed. Reopen it before sending input.",
        Ok(Response::Busy | Response::RateLimited) => "The session is busy. No input was accepted.",
        _ => "Input outcome unconfirmed. Check the terminal before sending again.",
    };
    Ok(json!({"notice": notice}))
}

fn inbox(inbox: PairedInbox, target: Selection, action: InboxAction) -> io::Result<Value> {
    let result = match action {
        InboxAction::List { after_seq } => {
            InboxRequest::Page(after_seq, PageMove::Current).execute(&inbox, &target)
        }
        InboxAction::Thread {
            thread_id,
            after_seq,
        } => {
            let sender_host = target
                .peer
                .as_deref()
                .filter(|node| *node != inbox.0.inbox_home())
                .map_or_else(|| "local".to_owned(), |node| format!("cluster:{node}"));
            return match (InboxRequest::Thread {
                thread_id,
                after_seq,
                movement: PageMove::Current,
            })
            .execute(&inbox, &target)
            .map_err(inbox_error)?
            {
                Reply::Page(page) => Ok(json!({
                    "messages": page.messages.into_iter().map(|message| {
                        let sender_matches = message.from.host.as_deref() == Some(sender_host.as_str())
                            && message.from.alias == target.name;
                        let mut value = message_value(message)?;
                        if !sender_matches {
                            value["can_reply"] = json!(false);
                        }
                        Ok(value)
                    })
                        .collect::<io::Result<Vec<_>>>()?,
                    "next_after_seq": page.next_after_seq,
                })),
                _ => Err(io::Error::other("Unexpected inbox thread response")),
            };
        }
        InboxAction::Open { message_id } => InboxRequest::Open(message_id).execute(&inbox, &target),
        InboxAction::Submit {
            request_id,
            text,
            reply_to,
            subject,
        } => InboxRequest::Send {
            text,
            reply_to,
            subject,
        }
        .execute(&inbox.with_request_id(&request_id), &target),
    };
    match result.map_err(inbox_error)? {
        Reply::Page(page) => Ok(serde_json::to_value(page)?),
        Reply::Opened(message) => message_value(*message),
        Reply::Sent { queued } => Ok(json!({"queued": queued})),
    }
}

fn message_value(message: Message) -> io::Result<Value> {
    let can_reply = message.can_reply();
    let documents = links::in_message(&message.text);
    let mut value = serde_json::to_value(message)?;
    value["can_reply"] = json!(can_reply);
    value["documents"] = json!(documents);
    Ok(value)
}

fn document(connection: &PairedConnection, uri: &str) -> io::Result<Value> {
    let Some(LinkTarget::Drive(target)) = LinkTarget::parse(uri) else {
        return Err(document_error(
            "Conversation opens explicit Remuda Drive links.",
        ));
    };
    let path = target.path;
    let title = path.rsplit('/').next().unwrap_or(&path);
    let bytes = connection
        .read_drive_bounded(uri, web::limit(&path))
        .map_err(drive_error)?;
    let page = web::prepare(&path, &bytes).map_err(document_error)?;
    let origin = Origin::new(uri, "https", false)
        .ok_or_else(|| document_error("Invalid Drive document URI."))?;
    let response = json!({
        "title": title,
        "url": origin.url().as_str(),
        "policy": origin.policy(page.script),
    });
    *DOCUMENT
        .lock()
        .map_err(|_| io::Error::other("document preview unavailable"))? =
        Some(Arc::new(DocumentPreview {
            connection: connection.clone(),
            origin,
            page,
        }));
    Ok(response)
}

#[derive(Debug)]
struct DocumentFailure(&'static str);

impl std::fmt::Display for DocumentFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for DocumentFailure {}

fn document_error(message: &'static str) -> io::Error {
    io::Error::other(DocumentFailure(message))
}

fn drive_error(error: io::Error) -> io::Error {
    let read = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<DriveReadError>());
    document_error(match read {
        Some(DriveReadError::Denied) => "This document is outside the paired Drive grant.",
        Some(DriveReadError::TooLarge) => "This document is too large to preview.",
        Some(DriveReadError::Changed) => "This document changed while opening. Try again.",
        Some(DriveReadError::Transport) => "The paired Drive is temporarily unreachable.",
        Some(DriveReadError::InvalidResponse) => "The document could not be verified.",
        _ => "This document is unavailable.",
    })
}

#[derive(Debug)]
struct InboxFailure {
    uncertain: bool,
}

impl std::fmt::Display for InboxFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the paired inbox could not confirm this operation")
    }
}

impl std::error::Error for InboxFailure {}

fn inbox_error(failure: Failure) -> io::Error {
    io::Error::other(InboxFailure {
        uncertain: failure.uncertain,
    })
}

fn java_reply<'a>(env: &mut Env<'a>, result: io::Result<Value>) -> Result<JString<'a>, JavaError> {
    // Raw errors can include user input. Return only the stable error kind.
    let reply = match result {
        Ok(value) => json!({"value": value}),
        Err(error) => match (
            error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<InboxFailure>()),
            error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<DocumentFailure>()),
        ) {
            (Some(inbox), _) => {
                json!({"error": inbox.to_string(), "uncertain": inbox.uncertain})
            }
            (_, Some(document)) => json!({"error": document.to_string()}),
            _ => json!({"error": error.kind().to_string()}),
        },
    };
    JString::from_str(env, reply.to_string())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_createKey<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
) -> JByteArray<'a> {
    env.with_env(|env| {
        let Ok(key) = generate_client_key() else {
            env.throw_new(
                jni_str!("java/lang/IllegalStateException"),
                jni_str!("Could not create pairing key"),
            )?;
            return Err(JavaError::JavaException);
        };
        env.byte_array_from_slice(&key)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_inspectInvitation<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    link: JString<'a>,
) -> JString<'a> {
    env.with_env(|env| {
        let link = Zeroizing::new(link.to_string());
        java_reply(env, inspect_invitation(&link))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_pair<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    invitation: JString<'a>,
    fingerprint: JString<'a>,
    private_key: JByteArray<'a>,
) -> JString<'a> {
    env.with_env(|env| {
        let line = Zeroizing::new(invitation.to_string());
        let key = Zeroizing::new(env.convert_byte_array(&private_key)?);
        java_reply(env, pair(&line, &fingerprint.to_string(), key))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_restore<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    profile: JString<'a>,
    private_key: JByteArray<'a>,
) -> JString<'a> {
    env.with_env(|env| {
        let key = Zeroizing::new(env.convert_byte_array(&private_key)?);
        let result = serde_json::from_str(&profile.to_string())
            .map_err(io::Error::from)
            .and_then(|profile| install(profile, key).map(|()| Value::Null));
        java_reply(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_request<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    command: JString<'a>,
) -> JString<'a> {
    env.with_env(|env| {
        let result = serde_json::from_str(&command.to_string())
            .map_err(io::Error::from)
            .and_then(request);
        java_reply(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_documentResource<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    document: JString<'a>,
    resource: JString<'a>,
    head: jni::sys::jboolean,
    content_type: JObjectArray<'a, JString<'a>>,
) -> JByteArray<'a> {
    env.with_env(|env| {
        let Some(preview) = active_document(&document.to_string()) else {
            return Ok(JByteArray::null());
        };
        let resource = resource.to_string();
        if preview.origin.is_page(&resource) {
            let (mime, bytes) = preview.page.response(&resource);
            let mime = JString::from_str(env, mime)?;
            content_type.set_element(env, 0, &mime)?;
            return env.byte_array_from_slice(if head { &[] } else { bytes });
        }
        let Some((mime, uri)) = preview.origin.asset(&resource) else {
            return Ok(JByteArray::null());
        };
        let Ok(bytes) = preview
            .connection
            .read_drive_bounded(&uri, remuda::drive::store::MAX_BLOB_BYTES)
        else {
            return Ok(JByteArray::null());
        };
        let mime = JString::from_str(env, mime)?;
        content_type.set_element(env, 0, &mime)?;
        env.byte_array_from_slice(if head { &[] } else { &bytes })
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_documentNavigation<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    document: JString<'a>,
    destination: JString<'a>,
) -> JString<'a> {
    env.with_env(|env| {
        let route = active_document(&document.to_string())
            .map(|preview| preview.origin.resolve(&destination.to_string()));
        let result = match route {
            Some(Navigation::Page) => "page".to_owned(),
            Some(Navigation::Drive(uri)) => uri,
            Some(Navigation::External(url)) => url.into(),
            _ => String::new(),
        };
        JString::from_str(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_dryfit_NativeWorkspace_releaseDocument<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    document: JString<'a>,
) {
    env.with_env(|_| {
        if let Ok(mut locked) = DOCUMENT.lock() {
            if locked
                .as_ref()
                .is_some_and(|preview| preview.origin.url().as_str() == document.to_string())
            {
                *locked = None;
            }
        }
        Ok::<(), JavaError>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
