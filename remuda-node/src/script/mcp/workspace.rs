//! Inbound workspace adapter for a trusted MCP launcher.
mod operations;
mod profile;
mod tools;

use super::{handle_protocol, ok_reply, serve_bounded, tool_error, tool_text};
use profile::Profile;
use serde_json::{json, Value};
use std::{io, path::Path};

pub fn serve(socket: &Path, settings: &Path) -> io::Result<()> {
    let profile = Profile::load(settings)?;
    serve_bounded(|line| {
        handle_protocol(
            line,
            "remuda-workspace",
            || Ok(tools::descriptors(&profile)),
            |id, params| {
                let result = tools::dispatch(socket, &profile, params);
                ok_reply(
                    id,
                    match result {
                        Ok(value) => {
                            let mut result = tool_text(&value.to_string());
                            result["structuredContent"] = value;
                            result
                        }
                        Err(error) => tool_error(&error),
                    },
                )
            },
        )
    })
}

fn arguments(params: &Value) -> Value {
    params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}))
}
