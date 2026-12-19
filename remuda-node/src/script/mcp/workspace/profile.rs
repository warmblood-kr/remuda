use remuda_core::drive::{validate_path, VfsUri};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::Path,
};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Access {
    #[default]
    Read,
    Write,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Profile {
    pub access: Access,
    #[serde(skip)]
    pub publication: super::PublicationPolicy,
    /// Exact fingerprints only. Local sessions use an omitted node.
    pub peers: Vec<String>,
    pub sessions: Option<Vec<String>>,
    /// Path relative to the local Drive, e.g. "reports/project".
    pub drive_root: Option<String>,
    /// Launch keys map to operator-configured argv. No MCP-supplied argv or environment.
    pub launch: BTreeMap<String, Vec<String>>,
}

impl Profile {
    pub fn load(path: &Path) -> io::Result<Self> {
        const LIMIT: u64 = 64 * 1024;
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace profile is too large",
            ));
        }
        let profile: Self = serde_json::from_slice(&bytes)?;
        profile
            .validate()
            .map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason))?;
        Ok(profile)
    }

    fn validate(&self) -> Result<(), String> {
        if self
            .peers
            .iter()
            .any(|id| !crate::cluster::membership::registry::valid_fingerprint(id))
        {
            return Err("workspace peers must be full SHA256 fingerprints".into());
        }
        if let Some(root) = &self.drive_root {
            validate_path(root).map_err(|error| error.to_string())?;
        }
        if self
            .launch
            .values()
            .any(|argv| argv.first().is_none_or(String::is_empty))
        {
            return Err("workspace launches must configure a nonempty executable".into());
        }
        Ok(())
    }

    pub fn allows_peer(&self, peer: &str) -> bool {
        self.peers.iter().any(|allowed| allowed == peer)
    }

    pub fn allows_session(&self, name: &str) -> bool {
        !name.is_empty()
            && self
                .sessions
                .as_ref()
                .is_none_or(|names| names.iter().any(|allowed| allowed == name))
    }

    pub fn drive_uri(&self, uri: Option<&str>, allow_root: bool) -> Result<String, String> {
        let root = self
            .drive_root
            .as_deref()
            .ok_or("Drive access is outside this workspace profile")?;
        let path = match uri {
            None if allow_root => root.into(),
            None => return Err("provide a Drive URI".into()),
            Some(uri) => {
                let parsed = VfsUri::parse(uri).map_err(|error| error.to_string())?;
                if parsed.cluster.is_some() {
                    return Err("use a remuda:/// URI in this workspace".into());
                }
                parsed.path
            }
        };
        if (allow_root && path == root)
            || path
                .strip_prefix(root)
                .is_some_and(|child| child.starts_with('/'))
        {
            Ok(VfsUri::format("", &path))
        } else {
            Err("Drive URI is outside this workspace profile".into())
        }
    }
}
