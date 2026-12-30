//! Dispatch the workspace inbox to the Butler image as data.

use mlua::{Function, Lua, Table, Value};
use remuda_core::workspace::{
    inbox::{
        ComposeAction, ComposeTarget, DirectReplyAction, ForwardAction, GroupRecipient,
        GroupReplyAction, GroupReplySubsetIntent, InboxOp, RecipientRole, ThreadRemovalAction,
    },
    schedule::ScheduleOp,
};

const BODY_LIMIT: usize = 64 * 1024;

fn valid_identity(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn valid_target(session: &str, instance_id: &str, node: Option<&str>) -> bool {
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
}

fn valid_history_scope(
    session: Option<&str>,
    instance_id: Option<&str>,
    node: Option<&str>,
) -> bool {
    match (session, instance_id) {
        (Some(session), Some(instance_id)) => valid_target(session, instance_id, node),
        (None, None) => node.is_none(),
        _ => false,
    }
}

fn valid_cursor(cursor: u64) -> bool {
    i64::try_from(cursor).is_ok()
}

fn valid_body(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= BODY_LIMIT
}

fn valid_subject(subject: &str) -> bool {
    !subject.is_empty() && subject.len() <= 512 && !subject.chars().any(char::is_control)
}

fn valid_recipient(recipient: &GroupRecipient) -> bool {
    valid_target(
        &recipient.session,
        &recipient.instance_id,
        recipient.node.as_deref(),
    )
}

fn valid_explicit_recipients(recipients: &[GroupRecipient]) -> bool {
    !recipients.is_empty() && recipients.len() <= 64 && recipients.iter().all(valid_recipient)
}

fn valid_group_recipients(recipients: &[GroupRecipient]) -> bool {
    valid_explicit_recipients(recipients)
        && recipients
            .iter()
            .any(|recipient| recipient.role == RecipientRole::To)
}

fn valid_group_reply_intent(intent: &GroupReplySubsetIntent) -> bool {
    match intent {
        GroupReplySubsetIntent::Prepare => true,
        GroupReplySubsetIntent::Submit { text, audience }
        | GroupReplySubsetIntent::Confirm { text, audience } => {
            valid_body(text) && !audience.is_empty() && audience.len() <= BODY_LIMIT
        }
    }
}

fn valid_compose_operation(target: &ComposeTarget, action: &ComposeAction) -> bool {
    valid_identity(&target.source)
        && target.topic.as_ref().is_none_or(|topic| {
            valid_identity(&topic.parent_id)
                && valid_cursor(topic.revision)
                && valid_explicit_recipients(&topic.active)
                && topic
                    .active
                    .iter()
                    .all(|recipient| recipient.role == RecipientRole::To)
        })
        && match action {
            ComposeAction::Prepare => true,
            ComposeAction::Submit { intent } | ComposeAction::Confirm { intent } => {
                valid_identity(&intent.operator_id)
                    && valid_group_recipients(&intent.recipients)
                    && valid_body(&intent.text)
                    && intent.subject.as_deref().is_none_or(valid_subject)
                    && (target.topic.is_none() || intent.subject.is_some())
            }
        }
}

fn valid_scoped_operation(operation: &InboxOp) -> bool {
    match operation {
        InboxOp::ScopedCompose { target, action } => valid_compose_operation(target, action),
        InboxOp::ScopedForward { target, action } => {
            valid_identity(&target.source)
                && valid_identity(&target.message_id)
                && match action {
                    ForwardAction::Prepare => true,
                    ForwardAction::Submit { intent } | ForwardAction::Confirm { intent } => {
                        valid_identity(&intent.operator_id)
                            && valid_group_recipients(&intent.recipients)
                            && intent.text.as_deref().is_none_or(valid_body)
                    }
                }
        }
        InboxOp::DirectReply { target, action } => {
            valid_identity(&target.source)
                && valid_identity(&target.operator_id)
                && valid_identity(&target.thread_id)
                && valid_identity(&target.message_id)
                && valid_identity(&target.recipient_id)
                && valid_target(&target.session, &target.instance_id, None)
                && match action {
                    DirectReplyAction::Prepare => true,
                    DirectReplyAction::Submit { text } | DirectReplyAction::Confirm { text } => {
                        valid_body(text)
                    }
                }
        }
        InboxOp::GuardedThreadRemove { target, action } => {
            let (ThreadRemovalAction::Submit { intent } | ThreadRemovalAction::Confirm { intent }) =
                action;
            valid_identity(&target.source)
                && valid_identity(&target.operator_id)
                && valid_identity(&target.thread_id)
                && valid_identity(&target.message_id)
                && intent.revision > 0
                && valid_cursor(intent.revision)
                && valid_recipient(&intent.recipient)
                && intent.recipient.role == RecipientRole::To
        }
        InboxOp::GuardedGroupReply { target, action } => {
            valid_identity(&target.source)
                && valid_identity(&target.operator_id)
                && valid_identity(&target.thread_id)
                && valid_identity(&target.message_id)
                && match action {
                    GroupReplyAction::SelectedSubset { recipients, intent } => {
                        recipients.len() >= 2
                            && valid_explicit_recipients(recipients)
                            && recipients
                                .iter()
                                .all(|recipient| recipient.role == RecipientRole::To)
                            && valid_group_reply_intent(intent)
                    }
                    GroupReplyAction::ExplicitRecipients { recipients, intent } => {
                        valid_explicit_recipients(recipients) && valid_group_reply_intent(intent)
                    }
                    GroupReplyAction::Admit { recipient, intent } => {
                        valid_recipient(recipient)
                            && recipient.role == RecipientRole::To
                            && valid_group_reply_intent(intent)
                    }
                    GroupReplyAction::Prepare => true,
                    GroupReplyAction::PrepareSelected { recipient } => {
                        valid_recipient(recipient) && recipient.role == RecipientRole::To
                    }
                    GroupReplyAction::Submit { text, audience }
                    | GroupReplyAction::Confirm { text, audience } => {
                        valid_body(text) && !audience.is_empty() && audience.len() <= BODY_LIMIT
                    }
                    GroupReplyAction::SubmitSelected {
                        recipient,
                        text,
                        audience,
                    }
                    | GroupReplyAction::ConfirmSelected {
                        recipient,
                        text,
                        audience,
                    } => {
                        valid_recipient(recipient)
                            && recipient.role == RecipientRole::To
                            && valid_body(text)
                            && !audience.is_empty()
                            && audience.len() <= BODY_LIMIT
                    }
                }
        }
        _ => false,
    }
}

pub(super) fn validate(operation: &InboxOp) -> Result<(), String> {
    let valid = match operation {
        InboxOp::ScheduledMail { operation } => return operation.validate(),
        InboxOp::ScopedForward { .. }
        | InboxOp::DirectReply { .. }
        | InboxOp::ScopedCompose { .. }
        | InboxOp::GuardedGroupReply { .. }
        | InboxOp::GuardedThreadRemove { .. } => valid_scoped_operation(operation),
        InboxOp::SessionInbox {
            session,
            instance_id,
            before_seq,
        } => {
            valid_target(session, instance_id, None)
                && before_seq.is_none_or(|cursor| cursor > 0 && valid_cursor(cursor))
        }
        InboxOp::List {
            session,
            instance_id,
            node,
            after_seq,
        } => {
            valid_target(session, instance_id, node.as_deref())
                && after_seq.is_none_or(valid_cursor)
        }
        InboxOp::Archive {
            after_seq,
            member_id,
            thread_id,
        } => {
            after_seq.is_none_or(valid_cursor)
                && member_id.as_deref().is_none_or(valid_identity)
                && thread_id.as_deref().is_none_or(valid_identity)
        }
        InboxOp::History {
            session,
            instance_id,
            node,
            thread_id,
            before_seq,
            after_seq,
        } => {
            valid_history_scope(session.as_deref(), instance_id.as_deref(), node.as_deref())
                && thread_id.as_deref().is_none_or(valid_identity)
                && !(before_seq.is_some() && after_seq.is_some())
                && before_seq.is_none_or(|cursor| cursor > 0 && valid_cursor(cursor))
                && after_seq.is_none_or(valid_cursor)
        }
        InboxOp::ReplyEvents { after_seq, watched } => {
            after_seq.is_none_or(valid_cursor)
                && watched.len() <= 128
                && watched.iter().all(|id| valid_identity(id))
        }
        InboxOp::ButlerTaskResult {
            thread_id,
            event_id,
        } => valid_identity(thread_id) && event_id.as_deref().is_none_or(valid_identity),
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
        InboxOp::Open { message_id } | InboxOp::ThreadRoster { message_id } => {
            valid_identity(message_id)
        }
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
        InboxOp::SendMany { .. }
        | InboxOp::ReplyAll { .. }
        | InboxOp::ReplyMany { .. }
        | InboxOp::ThreadSend { .. }
        | InboxOp::ThreadAdmit { .. }
        | InboxOp::ThreadRemove { .. }
        | InboxOp::Forward { .. } => valid_group_operation(operation),
    };
    valid
        .then_some(())
        .ok_or_else(|| "invalid inbox request fields".to_owned())
}

fn valid_group_operation(operation: &InboxOp) -> bool {
    match operation {
        InboxOp::SendMany {
            recipients,
            text,
            subject,
        } => {
            valid_group_recipients(recipients)
                && valid_body(text)
                && subject.as_deref().is_none_or(valid_subject)
        }
        InboxOp::ReplyAll { message_id, text } => valid_identity(message_id) && valid_body(text),
        InboxOp::ThreadAdmit {
            message_id,
            text,
            recipients,
        }
        | InboxOp::ReplyMany {
            message_id,
            text,
            recipients,
        } => {
            valid_identity(message_id)
                && valid_body(text)
                && valid_explicit_recipients(recipients)
                && recipients
                    .iter()
                    .all(|recipient| recipient.role == RecipientRole::To)
        }
        InboxOp::ThreadSend {
            message_id,
            text,
            recipients,
        } => {
            valid_identity(message_id) && valid_body(text) && valid_explicit_recipients(recipients)
        }
        InboxOp::ThreadRemove {
            message_id,
            recipient,
            revision,
        } => {
            valid_identity(message_id)
                && valid_recipient(recipient)
                && recipient.role == RecipientRole::To
                && valid_cursor(*revision)
        }
        InboxOp::Forward {
            message_id,
            recipients,
            text,
        } => {
            valid_identity(message_id)
                && valid_group_recipients(recipients)
                && text.as_deref().is_none_or(valid_body)
        }
        _ => false,
    }
}

pub(super) fn validate_paired_id(operation: &InboxOp, id: Option<&str>) -> Result<(), String> {
    if let InboxOp::ScheduledMail {
        operation: ScheduleOp::Create { creation_id, .. },
    } = operation
    {
        if id != Some(creation_id.as_str()) {
            return Err("schedule request ID does not match creation ID".into());
        }
    }
    let prepare = match operation {
        InboxOp::ScopedForward { action, .. } => Some(matches!(action, ForwardAction::Prepare)),
        InboxOp::ScopedCompose { action, .. } => Some(matches!(action, ComposeAction::Prepare)),
        InboxOp::DirectReply { action, .. } => Some(matches!(action, DirectReplyAction::Prepare)),
        InboxOp::GuardedGroupReply { action, .. } => Some(action.is_prepare()),
        InboxOp::GuardedThreadRemove { .. } => Some(false),
        _ => None,
    };
    if prepare.is_some_and(|prepare| {
        id.is_none() != prepare || id.is_some_and(|id| id.starts_with("butler_mcp_"))
    }) {
        return Err("invalid scoped mail request ID".into());
    }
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

pub(super) enum ScopedInbox {
    Paired {
        mailbox: String,
        origin: Option<String>,
        request_id: Option<String>,
    },
    ButlerTunnel {
        mailbox: String,
        request_id: Option<String>,
    },
}

impl ScopedInbox {
    fn hook(&self) -> &'static str {
        match self {
            Self::Paired { .. } => "_butler_paired_inbox",
            Self::ButlerTunnel { .. } => "_butler_tunnel_inbox",
        }
    }
}

pub(super) fn run(
    lua: &Lua,
    operation: &InboxOp,
    scope: Option<&ScopedInbox>,
) -> mlua::Result<String> {
    let remuda: Table = lua.globals().get("remuda")?;
    if matches!(operation, InboxOp::ReplyMany { .. }) {
        let group: Option<Table> = remuda.get("_butler_group_mail")?;
        if !group
            .map(|group| group.get::<Option<bool>>("supports_reply_many"))
            .transpose()?
            .flatten()
            .unwrap_or(false)
        {
            return Err(mlua::Error::runtime(
                "Butler at this mailbox must be upgraded to reply to multiple selected recipients",
            ));
        }
    }
    if matches!(
        operation,
        InboxOp::ThreadRoster { .. }
            | InboxOp::ThreadSend { .. }
            | InboxOp::ThreadAdmit { .. }
            | InboxOp::ThreadRemove { .. }
    ) && remuda
        .get::<Option<Table>>("_butler_managed_threads")?
        .is_none()
    {
        return Err(mlua::Error::runtime(
            "Butler managed threads are unavailable",
        ));
    }
    let name = if matches!(operation, InboxOp::SessionInbox { .. }) {
        "_butler_session_inbox"
    } else if matches!(operation, InboxOp::ScheduledMail { .. }) {
        "_butler_workspace_schedule"
    } else if let Some(scope) = scope {
        scope.hook()
    } else {
        "_butler_operator_mail"
    };
    let hook: Option<Function> = remuda.get(name)?;
    let hook = hook.ok_or_else(|| {
        if matches!(operation, InboxOp::SessionInbox { .. }) {
            return mlua::Error::runtime(
                "Upgrade Butler on the selected node to view session inboxes.",
            );
        }
        let feature = if matches!(operation, InboxOp::ScheduledMail { .. }) {
            "schedules"
        } else {
            "inbox"
        };
        if matches!(scope, Some(ScopedInbox::ButlerTunnel { .. })) {
            mlua::Error::runtime("the scoped Butler task inbox is unavailable; upgrade Butler")
        } else {
            mlua::Error::runtime(format!("Butler workspace {feature} is unavailable"))
        }
    })?;
    let json: Table = remuda.get("json")?;
    let decode: Function = json.get("decode")?;
    let encode: Function = json.get("encode")?;
    let input = serde_json::to_string(operation).map_err(mlua::Error::external)?;
    let request: Table = decode.call(input)?;
    let result: Table = match (operation, scope) {
        (InboxOp::ScheduledMail { .. }, _) => {
            let operation: Table = request.get("operation")?;
            hook.call(operation)?
        }
        (
            _,
            Some(
                ScopedInbox::Paired {
                    mailbox,
                    request_id,
                    ..
                }
                | ScopedInbox::ButlerTunnel {
                    mailbox,
                    request_id,
                },
            ),
        ) => {
            request.set("request_id", request_id.as_deref())?;
            if let Some(ScopedInbox::Paired {
                origin: Some(origin),
                ..
            }) = scope
            {
                hook.call((request, mailbox.as_str(), origin.as_str()))?
            } else {
                hook.call((request, mailbox.as_str()))?
            }
        }
        (_, None) => hook.call(request)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_admission_has_its_own_validated_to_only_phase() {
        use remuda_core::workspace::inbox::GroupReplyTarget;
        let target = GroupReplyTarget {
            source: "origin".into(),
            operator_id: "operator".into(),
            thread_id: "root".into(),
            message_id: "parent".into(),
        };
        let operation = |role, intent| InboxOp::GuardedGroupReply {
            target: target.clone(),
            action: GroupReplyAction::Admit {
                recipient: GroupRecipient {
                    session: "new-member".into(),
                    instance_id: "new-instance".into(),
                    node: None,
                    role,
                },
                intent,
            },
        };
        let prepare = operation(RecipientRole::To, GroupReplySubsetIntent::Prepare);
        let submitted = operation(
            RecipientRole::To,
            GroupReplySubsetIntent::Submit {
                text: "Welcome".into(),
                audience: "approved".into(),
            },
        );
        let confirm = operation(
            RecipientRole::To,
            GroupReplySubsetIntent::Confirm {
                text: "Welcome".into(),
                audience: "approved".into(),
            },
        );
        assert!(validate(&prepare).is_ok() && validate_paired_id(&prepare, None).is_ok());
        assert!(!prepare.is_write() && submitted.is_write() && !confirm.is_write());
        assert!(
            validate(&submitted).is_ok()
                && validate_paired_id(&submitted, Some("one-invite")).is_ok()
        );
        assert!(validate_paired_id(&confirm, None).is_err());
        assert!(validate(&operation(
            RecipientRole::Cc,
            GroupReplySubsetIntent::Prepare
        ))
        .is_err());
        assert!(serde_json::to_string(&prepare)
            .unwrap()
            .contains("\"mode\":\"admit\""));
    }

    #[test]
    fn guarded_removal_is_native_exact_and_confirmation_is_read_only() {
        use remuda_core::workspace::inbox::{
            GroupReplyTarget, ThreadRemovalAction, ThreadRemovalIntent,
        };
        let target = GroupReplyTarget {
            source: "exact-origin".into(),
            operator_id: "operator".into(),
            thread_id: "root".into(),
            message_id: "parent".into(),
        };
        let mut intent = ThreadRemovalIntent {
            revision: 7,
            pending: true,
            recipient: GroupRecipient {
                session: "member".into(),
                instance_id: "instance".into(),
                node: None,
                role: RecipientRole::To,
            },
        };
        let check = InboxOp::GuardedThreadRemove {
            target: target.clone(),
            action: ThreadRemovalAction::Confirm {
                intent: intent.clone(),
            },
        };
        assert!(validate(&check).is_ok());
        assert_eq!(check.native_reply_source(), Some("exact-origin"));
        assert!(!check.is_write());
        assert!(validate_paired_id(&check, Some("one-remove")).is_ok());
        assert!(validate_paired_id(&check, None).is_err());
        assert!(validate_paired_id(&check, Some("butler_mcp_forbidden")).is_err());
        let submit = InboxOp::GuardedThreadRemove {
            target: target.clone(),
            action: ThreadRemovalAction::Submit {
                intent: intent.clone(),
            },
        };
        assert!(submit.is_write());
        assert!(validate(&submit).is_ok());
        intent.recipient.role = RecipientRole::Cc;
        assert!(validate(&InboxOp::GuardedThreadRemove {
            target,
            action: ThreadRemovalAction::Submit { intent },
        })
        .is_err());
    }

    #[test]
    fn selected_group_replies_require_exact_to_recipients_and_compatible_butler() {
        let recipient = GroupRecipient {
            session: "agent".into(),
            instance_id: "instance".into(),
            node: None,
            role: RecipientRole::To,
        };
        let reply = |recipients| InboxOp::ReplyMany {
            message_id: "root".into(),
            text: "Selected reply".into(),
            recipients,
        };
        assert!(validate(&reply(Vec::new())).is_err());
        assert!(validate(&reply(vec![GroupRecipient {
            role: RecipientRole::Cc,
            ..recipient.clone()
        }]))
        .is_err());
        let operation = reply(vec![recipient]);
        assert!(validate(&operation).is_ok());
        assert!(validate_paired_id(&operation, None).is_err());
        let lua = Lua::new();
        lua.load("remuda = { _butler_group_mail = {} }")
            .exec()
            .unwrap();
        let paired = ScopedInbox::Paired {
            mailbox: "mailbox".into(),
            origin: None,
            request_id: Some("request".into()),
        };
        for paired in [None, Some(&paired)] {
            let error = run(&lua, &operation, paired).unwrap_err().to_string();
            assert!(error.contains("Butler at this mailbox must be upgraded"));
        }
    }

    #[test]
    fn guarded_selected_reply_cannot_use_cc_or_skip_its_request_id() {
        use remuda_core::workspace::inbox::GroupReplyTarget;

        let recipient = GroupRecipient {
            session: "agent".into(),
            instance_id: "instance".into(),
            node: None,
            role: RecipientRole::To,
        };
        let operation = |action| InboxOp::GuardedGroupReply {
            target: GroupReplyTarget {
                source: "source".into(),
                operator_id: "operator".into(),
                thread_id: "thread".into(),
                message_id: "parent".into(),
            },
            action,
        };
        let prepare = operation(GroupReplyAction::PrepareSelected {
            recipient: recipient.clone(),
        });
        assert!(!prepare.is_write());
        assert!(validate(&prepare).is_ok());
        assert!(validate_paired_id(&prepare, None).is_ok());
        assert!(validate_paired_id(&prepare, Some("request")).is_err());
        let submit = operation(GroupReplyAction::SubmitSelected {
            recipient: recipient.clone(),
            text: "reply".into(),
            audience: "approved".into(),
        });
        assert!(submit.is_write());
        assert!(validate_paired_id(&submit, None).is_err());
        assert!(validate_paired_id(&submit, Some("request")).is_ok());
        let confirm = operation(GroupReplyAction::ConfirmSelected {
            recipient: GroupRecipient {
                role: RecipientRole::Cc,
                ..recipient
            },
            text: "reply".into(),
            audience: "approved".into(),
        });
        assert!(!confirm.is_write());
        assert!(validate(&confirm).is_err());
    }

    #[test]
    fn thread_membership_uses_explicit_pins_and_a_supporting_butler() {
        let recipient = GroupRecipient {
            session: "agent".into(),
            instance_id: "instance".into(),
            node: None,
            role: RecipientRole::Cc,
        };
        let roster = InboxOp::ThreadRoster {
            message_id: "root".into(),
        };
        let send = InboxOp::ThreadSend {
            message_id: "root".into(),
            text: "one-time copy".into(),
            recipients: vec![recipient.clone()],
        };
        let remove = InboxOp::ThreadRemove {
            message_id: "root".into(),
            revision: 1,
            recipient: GroupRecipient {
                role: RecipientRole::To,
                ..recipient.clone()
            },
        };
        assert!(validate(&roster).is_ok());
        assert!(validate(&send).is_ok());
        assert!(validate(&remove).is_ok());
        assert!(validate(&InboxOp::ThreadRemove {
            message_id: "root".into(),
            recipient,
            revision: 1,
        })
        .is_err());
        assert!(validate_paired_id(&roster, None).is_ok());
        assert!(validate_paired_id(&send, None).is_err());
        assert!(validate_paired_id(&remove, None).is_err());

        let lua = Lua::new();
        lua.load("remuda = {}").exec().unwrap();
        let error = run(&lua, &roster, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "runtime error: Butler managed threads are unavailable"
        );
    }

    #[test]
    fn history_rejects_partial_scopes_and_conflicting_cursors() {
        let history = |fields: serde_json::Value| -> InboxOp {
            let mut operation = serde_json::json!({"kind": "history"});
            operation
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            serde_json::from_value(operation).unwrap()
        };

        let archive = history(serde_json::json!({"thread_id": "thread", "before_seq": 1}));
        assert!(validate(&archive).is_ok());
        assert!(validate_paired_id(&archive, None).is_ok());

        for fields in [
            serde_json::json!({"session": "agent"}),
            serde_json::json!({"instance_id": "instance"}),
            serde_json::json!({"node": "foreign"}),
            serde_json::json!({"thread_id": "\n"}),
            serde_json::json!({"before_seq": 0}),
            serde_json::json!({"before_seq": 10, "after_seq": 8}),
            serde_json::json!({"after_seq": u64::MAX}),
        ] {
            assert!(validate(&history(fields)).is_err());
        }
        assert!(validate(&history(serde_json::json!({
            "session": "agent",
            "instance_id": "instance",
            "after_seq": 0,
        })))
        .is_ok());
    }
}
