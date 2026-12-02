//! Dispatch the workspace inbox to the Butler image as data.

use mlua::{Function, Lua, Table, Value};
use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};

const BODY_LIMIT: usize = 64 * 1024;

pub(super) fn validate(operation: &InboxOp) -> Result<(), String> {
    let valid_identity = |value: &str| {
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
    };
    let valid_target = |session: &str, instance_id: &str, node: Option<&str>| {
        valid_identity(session)
            && valid_identity(instance_id)
            && node.is_none_or(|node| {
                node.strip_prefix("SHA256:").is_some_and(|suffix| {
                    suffix.len() == 43
                        && suffix
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
                })
            })
    };
    let valid_body = |text: &str| !text.trim().is_empty() && text.len() <= BODY_LIMIT;
    let valid_subject = |subject: &str| {
        !subject.is_empty() && subject.len() <= 512 && !subject.chars().any(char::is_control)
    };
    let valid_recipients = |recipients: &[GroupRecipient]| {
        recipients.len() <= 64
            && recipients
                .iter()
                .any(|recipient| recipient.role == RecipientRole::To)
            && recipients.iter().all(|recipient| {
                valid_target(
                    &recipient.session,
                    &recipient.instance_id,
                    recipient.node.as_deref(),
                )
            })
    };
    let valid = match operation {
        InboxOp::List {
            session,
            instance_id,
            node,
            after_seq,
        } => {
            valid_target(session, instance_id, node.as_deref())
                && after_seq.is_none_or(|cursor| i64::try_from(cursor).is_ok())
        }
        InboxOp::Archive {
            after_seq,
            member_id,
            thread_id,
        } => {
            after_seq.is_none_or(|cursor| i64::try_from(cursor).is_ok())
                && member_id.as_deref().is_none_or(valid_identity)
                && thread_id.as_deref().is_none_or(valid_identity)
        }
        InboxOp::Send {
            session,
            instance_id,
            node,
            text,
            subject,
        } => {
            valid_target(session, instance_id, node.as_deref())
                && valid_body(text)
                && subject.as_deref().is_none_or(valid_subject)
        }
        InboxOp::Open { message_id } => valid_identity(message_id),
        InboxOp::Reply {
            session,
            instance_id,
            node,
            message_id,
            text,
        } => {
            valid_target(session, instance_id, node.as_deref())
                && valid_identity(message_id)
                && valid_body(text)
        }
        InboxOp::SendMany {
            recipients,
            text,
            subject,
        } => {
            valid_recipients(recipients)
                && valid_body(text)
                && subject.as_deref().is_none_or(valid_subject)
        }
        InboxOp::ReplyAll { message_id, text } => valid_identity(message_id) && valid_body(text),
        InboxOp::Forward {
            message_id,
            recipients,
            text,
        } => {
            valid_identity(message_id)
                && valid_recipients(recipients)
                && text.as_deref().is_none_or(valid_body)
        }
    };
    if valid {
        Ok(())
    } else {
        Err("invalid inbox request fields".to_owned())
    }
}

pub(super) fn validate_paired_id(operation: &InboxOp, id: Option<&str>) -> Result<(), String> {
    match id {
        Some(value)
            if value.is_empty()
                || value.len() > 128
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
        {
            Err("invalid operator mail request ID".into())
        }
        None if operation.is_write() => Err("paired inbox writes require a request ID".into()),
        _ => Ok(()),
    }
}

pub(super) fn run(
    lua: &Lua,
    operation: &InboxOp,
    paired: Option<(&str, Option<&str>)>,
) -> mlua::Result<String> {
    let remuda: Table = lua.globals().get("remuda")?;
    let name = if paired.is_some() {
        "_butler_paired_inbox"
    } else {
        "_butler_operator_mail"
    };
    let hook: Option<Function> = remuda.get(name)?;
    let hook = hook.ok_or_else(|| mlua::Error::runtime("Butler workspace inbox is unavailable"))?;
    let json: Table = remuda.get("json")?;
    let decode: Function = json.get("decode")?;
    let encode: Function = json.get("encode")?;
    let input = serde_json::to_string(operation).map_err(mlua::Error::external)?;
    let request: Table = decode.call(input)?;
    let result: Table = match paired {
        Some((mailbox, request_id)) => {
            request.set("request_id", request_id)?;
            hook.call((request, mailbox))?
        }
        None => hook.call(request)?,
    };
    encode.call((Value::Table(result), Value::Nil))
}

pub(super) fn receive_peer(lua: &Lua, payload: &str, source: &str) -> mlua::Result<String> {
    let remuda: Table = lua.globals().get("remuda")?;
    let hook: Option<Function> = remuda.get("_butler_peer_inbox")?;
    let hook =
        hook.ok_or_else(|| mlua::Error::runtime("Butler threaded peer inbox is unavailable"))?;
    let json: Table = remuda.get("json")?;
    let decode: Function = json.get("decode")?;
    let encode: Function = json.get("encode")?;
    let request: Table = decode.call(payload)?;
    let ack: Table = hook.call((request, source))?;
    encode.call((Value::Table(ack), Value::Nil))
}
