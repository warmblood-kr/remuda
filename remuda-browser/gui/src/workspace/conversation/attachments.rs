use super::{Conversation, LocalGui, Notice, WorkspaceConversation};
use crate::{document::browser::icon_button, terminal::clipboard_image, theme::theme};
use gpui::{div, prelude::*, px, rgb, Context, Image, PathPromptOptions, Window};
use gpui_kit::assets::IconName;
use remuda::drive::attachment::MAX_BYTES;
use std::{future::Future, io::Read, path::PathBuf};

const MAX_ATTACHMENTS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Upload {
    Idle,
    Pending,
    Failed,
}

impl Upload {
    pub(super) fn blocks_send(self) -> bool {
        self != Self::Idle
    }
}

pub(super) struct Attachment {
    name: String,
    uri: String,
    inline: bool,
}

enum Input {
    File(PathBuf),
    Clipboard(Image),
}

impl Input {
    fn load(self) -> Result<(String, Vec<u8>, bool), String> {
        match self {
            Self::Clipboard(image) => clipboard_image::image_attachment(&image)
                .map(|(name, bytes)| (name.into(), bytes, true))
                .map_err(str::to_owned),
            Self::File(path) => {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or("The file name is unsupported.")?
                    .to_owned();
                let meta = std::fs::metadata(&path).map_err(|error| error.to_string())?;
                if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
                    return Err("Choose a file no larger than 16 MiB.".into());
                }
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
                    .map_err(|error| error.to_string())?;
                if bytes.len() > MAX_BYTES {
                    return Err("Choose a file no larger than 16 MiB.".into());
                }
                let inline = matches!(
                    image::guess_format(&bytes),
                    Ok(image::ImageFormat::Png
                        | image::ImageFormat::Jpeg
                        | image::ImageFormat::Gif
                        | image::ImageFormat::WebP)
                );
                Ok((name, bytes, inline))
            }
        }
    }
}

pub(super) fn message_text(text: &str, attachments: &[Attachment]) -> String {
    // Butler terminal notifications may include only a prefix of the message.
    // Keep the Drive references ahead of even a very long draft.
    let body = text;
    let mut text = String::new();
    for item in attachments {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        if item.inline {
            text.push('!');
        }
        text.push('[');
        for ch in item.name.chars().filter(|ch| !ch.is_control()) {
            if matches!(ch, '\\' | '[' | ']') {
                text.push('\\');
            }
            text.push(ch);
        }
        text.push_str("](<");
        text.push_str(&item.uri);
        text.push_str(">)");
    }
    if !body.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(body);
    }
    text
}

impl WorkspaceConversation {
    pub(super) fn can_attach_files(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
            && self
                .inbox
                .as_ref()
                .is_some_and(|inbox| inbox.supports_attachments())
    }
}

impl LocalGui {
    pub(super) fn paste_conversation_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let clipboard = cx.read_from_clipboard();
        let Some(image) = clipboard_image::preferred_image(clipboard.as_ref()) else {
            return false;
        };
        self.conversation_attachment(async move { Ok(Some(Input::Clipboard(image))) }, window, cx);
        true
    }

    fn choose_conversation_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Attach file to conversation".into()),
        });
        self.conversation_attachment(
            async move {
                picked
                    .await
                    .map_err(|error| error.to_string())?
                    .map(|paths| {
                        paths
                            .and_then(|paths| paths.into_iter().next())
                            .map(Input::File)
                    })
                    .map_err(|error| error.to_string())
            },
            window,
            cx,
        );
    }

    fn conversation_attachment(
        &mut self,
        input: impl Future<Output = Result<Option<Input>, String>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inbox = self.conversation.inbox.clone();
        let Some(owner) = self.conversation_owner() else {
            return;
        };
        let Some(state) = self.conversation_state_mut() else {
            return;
        };
        let Some(inbox) = inbox.filter(|inbox| inbox.supports_attachments()) else {
            state.upload = Upload::Failed;
            state.notice = Some(Notice::Status(
                "This connection cannot upload Drive attachments.".into(),
            ));
            cx.notify();
            return;
        };
        if state.upload.blocks_send()
            || state.unconfirmed
            || state.attachments.len() == MAX_ATTACHMENTS
        {
            return;
        }
        state.upload = Upload::Pending;
        state.notice = Some(Notice::Status("Attaching to Drive…".into()));
        cx.notify();
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = match input.await {
                Ok(Some(input)) => {
                    executor
                        .spawn(async move {
                            let (name, bytes, inline) = input.load()?;
                            let uri = inbox.store_attachment(&name, &bytes)?;
                            Ok(Some(Attachment { name, uri, inline }))
                        })
                        .await
                }
                result => result.map(|_| None),
            };
            let _ = view.update_in(cx, |gui, _, cx| {
                if let Some(state) = gui.conversation.states.get_mut(&owner) {
                    state.upload = Upload::Idle;
                    state.notice = match result {
                        Ok(Some(attachment)) => {
                            if !state
                                .attachments
                                .iter()
                                .any(|item| item.uri == attachment.uri)
                            {
                                state.attachments.push(attachment);
                            }
                            None
                        }
                        Ok(None) => None,
                        Err(error) => {
                            state.upload = Upload::Failed;
                            let guide = remuda::workspace::presentation_policy::Navigation::AttachmentFailed {
                                has_others: !state.attachments.is_empty(),
                            }.choose();
                            Some(Notice::Status(if guide {
                                format!("{error} · Remove the failed attachment to retry or send without it.")
                            } else {
                                error
                            }))
                        }
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn conversation_attachment_button(
        &self,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        icon_button(
            "conversation-attach",
            IconName::Paperclip,
            "Attach file to Drive",
        )
        .h(px(36.))
        .disabled(disabled)
        .on_click(cx.listener(|gui, _, window, cx| gui.choose_conversation_file(window, cx)))
    }

    pub(super) fn conversation_attachments(
        &self,
        state: &Conversation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(state.attachments.iter().enumerate().map(|(index, item)| {
                div()
                    .id(("conversation-attachment", index))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .rounded_md()
                    .bg(rgb(theme().surface))
                    .child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .text_sm()
                            .child(item.name.clone()),
                    )
                    .child(
                        icon_button(
                            "conversation-remove-attachment",
                            IconName::X,
                            "Remove attachment",
                        )
                        .disabled(state.unconfirmed || self.conversation.mail_pending)
                        .on_click(cx.listener(move |gui, _, _, cx| {
                            if let Some(state) = gui.conversation_state_mut() {
                                if index < state.attachments.len() {
                                    state.attachments.remove(index);
                                    cx.notify();
                                }
                            }
                        })),
                    )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_only_and_mixed_drafts_use_compatible_markdown() {
        let file = Attachment {
            name: "notes [draft].txt".into(),
            uri: "remuda:///conversation-attachments/hash/notes.txt".into(),
            inline: false,
        };
        let image = Attachment {
            name: "screenshot.png".into(),
            uri: "remuda:///conversation-attachments/hash/screenshot.png".into(),
            inline: true,
        };
        assert_eq!(
            message_text("", &[file]),
            r"[notes \[draft\].txt](<remuda:///conversation-attachments/hash/notes.txt>)"
        );
        let long = "x".repeat(4096);
        let sent = message_text(&long, std::slice::from_ref(&image));
        assert!(sent[..128].contains(&image.uri));
        assert!(sent.ends_with(&long));
        assert_eq!(sent.matches(&image.uri).count(), 1);
        assert_eq!(message_text(&long, &[]), long);
        assert_eq!(message_text("details", &[image]), "![screenshot.png](<remuda:///conversation-attachments/hash/screenshot.png>)\n\ndetails");
    }
}
