use mlua::chunk::ChunkMode;
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Value};
use std::{fs::File, io::Read, path::PathBuf};

const MAX_SOURCE_BYTES: u64 = 16 * 1024;
const MAX_LUA_BYTES: usize = 256 * 1024;
const MAX_INSTRUCTIONS: u32 = 10_000;

pub(super) struct Policy(pub(super) Option<PathBuf>);

impl Policy {
    pub(super) fn from_environment() -> Self {
        Self(
            std::env::var_os("REMUDA_BROWSER_SESSION_OPEN_LUA")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        )
    }

    pub(super) fn open_chat(&self, compact: bool) -> bool {
        self.evaluate(compact).unwrap_or(false)
    }

    fn evaluate(&self, compact: bool) -> Option<bool> {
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
        env.set("compact", compact).ok()?;
        let result: Value = lua
            .load(&source)
            .set_mode(ChunkMode::Text)
            .set_environment(env)
            .eval()
            .ok()?;
        Some(matches!(result, Value::String(value) if value.as_bytes() == b"session.open_chat"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_open_policy_accepts_only_the_typed_result_and_reads_each_edit() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("open.lua");
        let policy = Policy(Some(file.clone()));
        assert!(!policy.open_chat(true));
        std::fs::write(
            &file,
            "if compact then return 'session.open_chat' end return 'default'",
        )
        .unwrap();
        assert!(policy.open_chat(true));
        assert!(!policy.open_chat(false));

        for source in [
            "return true",
            "return 'session.open_terminal'",
            "return io.open('anything')",
            "while true do end",
            "local s = 'a'; while true do s = s .. s end",
            "syntax!",
        ] {
            std::fs::write(&file, source).unwrap();
            assert!(!policy.open_chat(true), "{source}");
        }
        std::fs::write(file, vec![b' '; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        assert!(!policy.open_chat(true));
    }
}
