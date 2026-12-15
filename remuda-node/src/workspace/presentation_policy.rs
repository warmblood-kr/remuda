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

/// A process-local Lua choice for an explicit workspace presentation action.
pub struct Policy(Option<PathBuf>);

impl Policy {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self(path.filter(|path| path.is_absolute()))
    }

    pub fn from_variable(name: &str) -> Self {
        Self::new(std::env::var_os(name).map(PathBuf::from))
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
        self.evaluate(key, value, action).unwrap_or(false)
    }

    fn evaluate(&self, key: &str, value: bool, action: &[u8]) -> Option<bool> {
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
        if source.len() as u64 > MAX_SOURCE_BYTES {
            return None;
        }

        let lua = Lua::new_with(StdLib::NONE, LuaOptions::default()).ok()?;
        lua.set_memory_limit(MAX_LUA_BYTES).ok()?;
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(MAX_INSTRUCTIONS),
            |_, _| {
                Err(mlua::Error::RuntimeError(
                    "session-open instruction limit".into(),
                ))
            },
        )
        .ok()?;
        let env = lua.create_table().ok()?;
        env.set(key, value).ok()?;
        let result: Value = lua
            .load(&source)
            .set_mode(ChunkMode::Text)
            .set_environment(env)
            .eval()
            .ok()?;
        Some(matches!(result, Value::String(value) if value.as_bytes() == action))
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
