//! Inbound workspace adapter for a trusted MCP launcher.
mod operations;
mod profile;
mod publication;
mod tools;

pub use publication::{PublicationPolicy, PUBLICATION_POLICY_ENV};

use super::{handle_protocol, ok_reply, serve_bounded, tool_error, tool_text};
use profile::Profile;
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Locate the operator's default MCP publication manifest.
pub fn publish_config_path() -> Option<PathBuf> {
    crate::platform::storage::user_file_path_for(
        crate::platform::storage::Kind::Config,
        "mcp-publish.json",
        cfg!(windows),
        &|name| std::env::var_os(name),
    )
}

pub fn serve(socket: &Path, settings: &Path) -> io::Result<()> {
    let mut profile = Profile::load(settings)?;
    profile.publication = PublicationPolicy::from_env()?;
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
