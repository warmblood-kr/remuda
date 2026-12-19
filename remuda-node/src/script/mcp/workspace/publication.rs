use super::tools::NAMES;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, env, io};

/// Private launcher-to-worker configuration. Never populated from MCP arguments.
pub const PUBLICATION_POLICY_ENV: &str = "REMUDA_MCP_PUBLICATION_POLICY";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationPolicy {
    allow_published_tools: bool,
    denied_tools: BTreeSet<String>,
}

impl PublicationPolicy {
    pub fn new(allow_published_tools: bool, deny_tools: Option<&str>) -> io::Result<Self> {
        let policy = Self {
            allow_published_tools,
            denied_tools: deny_tools
                .map(|names| {
                    names
                        .split(',')
                        .map(|name| name.trim().to_owned())
                        .collect()
                })
                .unwrap_or_default(),
        };
        policy.validate()?;
        Ok(policy)
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("publication policy is serializable")
    }

    pub(super) fn from_env() -> io::Result<Self> {
        let policy: Self = match env::var(PUBLICATION_POLICY_ENV) {
            Ok(value) => serde_json::from_str(&value)?,
            Err(env::VarError::NotPresent) => return Ok(Self::default()),
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        policy.validate()?;
        Ok(policy)
    }

    fn validate(&self) -> io::Result<()> {
        for name in &self.denied_tools {
            if !NAMES.contains(&name.as_str()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown workspace tool in --deny-tools: {name:?}"),
                ));
            }
            // The current publisher checks the daemon using this read-only tool.
            if name == "workspace_sessions" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workspace_sessions is required by the publisher readiness check",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn denies(&self, name: &str) -> bool {
        self.denied_tools.contains(name)
    }

    pub(super) fn requires_control(&self, control_by_default: bool) -> bool {
        control_by_default && !self.allow_published_tools
    }
}
