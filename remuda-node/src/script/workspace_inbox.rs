//! The two short Lua jobs in a workspace Inbox request. No transport runs here.

use mlua::{Function, Lua, Table, Value};
use serde_json::Value as Json;

pub(crate) enum Step {
    Plan(Json, Json),
    Finish(Json, Json, Json, Json),
}

pub(crate) const UNAVAILABLE: &str = "Butler workspace Inbox v1 is unavailable";

impl Step {
    pub(crate) fn run(&self, lua: &Lua) -> mlua::Result<String> {
        let remuda: Table = lua.globals().get("remuda")?;
        let hook: Option<Table> = remuda.get("_butler_workspace_inbox_v1")?;
        let hook = hook.ok_or_else(|| mlua::Error::runtime(UNAVAILABLE))?;
        let json: Table = remuda.get("json")?;
        let decode: Function = json.get("decode")?;
        let encode: Function = json.get("encode")?;
        let argument = |value: &Json| decode.call::<Table>(value.to_string());
        let result: Table = match self {
            Self::Plan(request, sources) => hook
                .get::<Function>("plan")?
                .call((argument(request)?, argument(sources)?))?,
            Self::Finish(request, calls, outcomes, sources) => {
                hook.get::<Function>("finish")?.call((
                    argument(request)?,
                    argument(calls)?,
                    argument(outcomes)?,
                    argument(sources)?,
                ))?
            }
        };
        encode.call((Value::Table(result), Value::Nil))
    }
}
