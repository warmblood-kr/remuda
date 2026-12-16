use mlua::chunk::ChunkMode;
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Value};
use std::{fs::File, io::Read, path::PathBuf};

const MAX_SOURCE_BYTES: u64 = 16 * 1024;
const MAX_LUA_BYTES: usize = 256 * 1024;
const MAX_INSTRUCTIONS: u32 = 10_000;

/// The native caller has resolved a session eligible for Conversation.
pub struct SessionOpen {
    pub compact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOpenIntent {
    Native,
    Conversation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewLayout {
    AlongsideConversation,
    DocumentOnly,
    FocusDocument,
    FocusConversation,
}

/// Valid for one scoped Review read. A composing script is captured at click time.
#[derive(Default)]
pub struct ReviewPresentation(Option<Vec<u8>>);

impl ReviewPresentation {
    pub fn ready(&self) -> ReviewLayout {
        self.0
            .as_ref()
            .and_then(|source| {
                evaluate(
                    source,
                    "review.ready",
                    "ready",
                    true,
                    |result| match result {
                        b"review.document_only" => ReviewLayout::DocumentOnly,
                        b"review.focus_document" => ReviewLayout::FocusDocument,
                        b"review.focus_chat" => ReviewLayout::FocusConversation,
                        _ => ReviewLayout::AlongsideConversation,
                    },
                )
            })
            .unwrap_or(ReviewLayout::AlongsideConversation)
    }
}

/// A process-local Lua choice for an explicit workspace presentation action.
pub struct Policy(Option<PathBuf>);

impl Policy {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self(path.filter(|path| path.is_absolute()))
    }

    pub fn from_variable(name: &str) -> Self {
        Self::resolve(std::env::var_os(name).map(PathBuf::from), || {
            std::env::var_os("REMUDA_WORKSPACE_LUA").map(PathBuf::from)
        })
    }

    fn resolve(specific: Option<PathBuf>, shared: impl FnOnce() -> Option<PathBuf>) -> Self {
        // Explicit per-action overrides retain their old fallback even when invalid.
        Self::new(specific.or_else(shared))
    }

    pub fn configured(&self) -> bool {
        self.0.is_some()
    }

    pub fn session_open(&self, event: SessionOpen) -> SessionOpenIntent {
        if self.select("compact", event.compact, b"session.open_chat") {
            SessionOpenIntent::Conversation
        } else {
            SessionOpenIntent::Native
        }
    }

    pub fn select(&self, key: &str, value: bool, action: &[u8]) -> bool {
        let kind = match action {
            b"session.open_chat" => "session.open",
            b"document.focus" => "drive.open",
            b"notification.session_chat" => "notification.open",
            _ => return false,
        };
        self.source()
            .and_then(|source| evaluate(&source, kind, key, value, |result| result == action))
            .unwrap_or(false)
    }

    /// The caller has validated the current target and wide-screen capability.
    pub fn begin_review(&self) -> Option<ReviewPresentation> {
        let source = self.source()?;
        let compose = evaluate(
            &source,
            "review.begin",
            "wide",
            true,
            |result| match result {
                b"review.compose" => Some(true),
                b"review.side_by_side" => Some(false),
                _ => None,
            },
        )??;
        Some(ReviewPresentation(compose.then_some(source)))
    }

    fn source(&self) -> Option<Vec<u8>> {
        let path = self.0.as_ref()?;
        if !path.metadata().ok()?.is_file() {
            return None;
        }
        let mut source = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_SOURCE_BYTES + 1)
            .read_to_end(&mut source)
            .ok()?;
        (source.len() as u64 <= MAX_SOURCE_BYTES).then_some(source)
    }
}

fn evaluate<T>(
    source: &[u8],
    kind: &str,
    key: &str,
    value: bool,
    decode: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default()).ok()?;
    lua.set_memory_limit(MAX_LUA_BYTES).ok()?;
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(MAX_INSTRUCTIONS),
        |_, _| {
            Err(mlua::Error::RuntimeError(
                "presentation policy instruction limit".into(),
            ))
        },
    )
    .ok()?;
    let env = lua.create_table().ok()?;
    let event = lua.create_table().ok()?;
    event.set("kind", kind).ok()?;
    event.set(key, value).ok()?;
    env.set("event", event).ok()?;
    env.set(key, value).ok()?;
    let result: Value = lua
        .load(source)
        .set_mode(ChunkMode::Text)
        .set_environment(env)
        .eval()
        .ok()?;
    match result {
        Value::String(value) => Some(decode(value.as_bytes().as_ref())),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) struct TestPolicyFile(pub PathBuf);

#[cfg(test)]
impl TestPolicyFile {
    pub fn new(name: &str) -> Self {
        let suffix = getrandom::u64().unwrap();
        Self(std::env::temp_dir().join(format!("remuda-{name}-{suffix}.lua")))
    }
}

#[cfg(test)]
impl Drop for TestPolicyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_controller_dispatches_only_the_current_event_and_respects_overrides() {
        let file = TestPolicyFile::new("shared");
        std::fs::write(&file.0, r#"
            if event.kind == "session.open" and not event.compact then return "session.open_chat" end
            if event.kind == "drive.open" then return "document.focus" end
            if event.kind == "notification.open" then return "notification.session_chat" end
            if event.kind == "review.begin" then return "review.compose" end
            if event.kind == "review.ready" then return "review.document_only" end
        "#).unwrap();
        let policy = Policy::resolve(None, || Some(file.0.clone()));
        assert_eq!(
            policy.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Conversation
        );
        assert!(policy.select("from_sidebar", true, b"document.focus"));
        assert!(policy.select("compact", true, b"notification.session_chat"));
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::DocumentOnly
        );
        let disabled = Policy::resolve(Some("relative".into()), || panic!("override ignored"));
        assert!(!disabled.configured());
    }

    #[test]
    fn review_completion_uses_the_captured_script_and_native_split_fallback() {
        let fixture = TestPolicyFile::new("review-composition");
        let policy = Policy::new(Some(fixture.0.clone()));
        std::fs::write(
            &fixture.0,
            "if ready then return 'review.document_only' end return 'review.compose'",
        )
        .unwrap();
        let review = policy.begin_review().unwrap();
        std::fs::write(&fixture.0, "return 'review.side_by_side'").unwrap();
        assert_eq!(review.ready(), ReviewLayout::DocumentOnly);
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::AlongsideConversation
        );
        std::fs::write(
            &fixture.0,
            "if ready then error('unavailable') end return 'review.compose'",
        )
        .unwrap();
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::AlongsideConversation
        );
        std::fs::write(&fixture.0, "return 'review.document_only'").unwrap();
        assert!(policy.begin_review().is_none());
    }

    #[test]
    fn session_open_policy_accepts_only_the_typed_result_and_reads_each_edit() {
        let fixture = TestPolicyFile::new("policy");
        let file = &fixture.0;
        let policy = Policy::new(Some(file.clone()));
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Native
        );
        std::fs::write(
            file,
            "if compact then return 'session.open_chat' end return 'default'",
        )
        .unwrap();
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Conversation
        );
        assert_eq!(
            policy.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Native
        );

        for source in [
            "return true",
            "return 'session.open_terminal'",
            "return io.open('anything')",
            "while true do end",
            "local s = 'a'; while true do s = s .. s end",
            "syntax!",
        ] {
            std::fs::write(file, source).unwrap();
            assert_eq!(
                policy.session_open(SessionOpen { compact: true }),
                SessionOpenIntent::Native,
                "{source}"
            );
        }
        std::fs::write(file, vec![b' '; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Native
        );
    }
}
