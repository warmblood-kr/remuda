//! Read-only contract experiment. No runtime selection or external connections.
//! One binding per approved scope. Recheck authority immediately before delivery.
use super::{Builtin, ReadProvider};
use crate::drive::store::{sha256_hex, VfsError, VfsStore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::drive) enum Failure {
    Denied,
    VersionUnavailable,
    Integrity,
    Changed,
    Backend(&'static str),
}

impl From<VfsError> for Failure {
    fn from(error: VfsError) -> Self {
        Self::Backend(error.kind.code())
    }
}

// In this test harness all identities come from trusted synthetic fixtures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::drive) struct Actor {
    pub user: &'static str,
    pub scope: &'static str,
    pub workload: &'static str,
    pub node: char,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::drive) struct Pin {
    provider: &'static str,
    scope: &'static str,
    root: String,
    generation: u64,
    document: String,
    revision: String,
    sha256: String,
}

pub(in crate::drive) struct Lookup<'a> {
    pub actor: &'a Actor,
    pub uri: &'a str,
    pub pin: Option<&'a Pin>,
}

pub(in crate::drive) trait Provider:
    for<'a> ReadProvider<Lookup<'a>, Entry = Pin, Error = Failure>
{
    fn lookup(&self, actor: &Actor, uri: &str, pin: Option<&Pin>) -> Result<Pin, Failure> {
        self.resolve(Lookup { actor, uri, pin })
    }

    // Local blob integrity and availability must still be checked on every read.
    fn cacheable(&self) -> bool {
        false
    }
}

pub(in crate::drive) struct Local<'a> {
    pub store: &'a VfsStore,
    pub grant: fn(&Actor, &str) -> bool,
}

impl Provider for Local<'_> {}

impl ReadProvider<Lookup<'_>> for Local<'_> {
    type Entry = Pin;
    type Error = Failure;

    fn resolve(&self, Lookup { actor, uri, pin }: Lookup<'_>) -> Result<Pin, Failure> {
        if !(self.grant)(actor, uri) {
            return Err(Failure::Denied);
        }
        let parsed = self.store.parse_uri(uri)?;
        // A live path and hash alone cannot prove immutable historical identity.
        if pin.is_some() {
            return Err(Failure::VersionUnavailable);
        }
        let entry = Builtin::local(self.store).resolve(&parsed.path)?;
        Ok(Pin {
            provider: "cluster",
            root: self.store.settings()?.cluster_name,
            scope: actor.scope,
            generation: 0,
            document: entry.path,
            revision: entry.version.to_string(),
            sha256: entry.sha256,
        })
    }

    fn load(&self, entry: &Pin) -> Result<Vec<u8>, Failure> {
        let provider = Builtin::local(self.store);
        let live = provider.resolve(&entry.document)?;
        if live.sha256 != entry.sha256 {
            return Err(Failure::Changed);
        }
        Ok(provider.load(&live)?)
    }
}

pub(in crate::drive) type Cache = Option<(Actor, Pin, Vec<u8>)>;

pub(in crate::drive) fn read(
    default: &dyn Provider,
    configured: Option<&dyn Provider>,
    actor: &Actor,
    uri: &str,
    pin: Option<&Pin>,
    cache: &mut Cache,
) -> Result<Vec<u8>, Failure> {
    let provider = configured.unwrap_or(default);
    // Take before resolving so every error also evicts the previous value.
    let old = cache.take();
    let entry = provider.lookup(actor, uri, pin)?;
    if entry.scope != actor.scope {
        return Err(Failure::Denied);
    }
    if let Some(expected) = pin {
        if expected != &entry {
            return Err(Failure::VersionUnavailable);
        }
    }
    let bytes = match old {
        Some((who, key, bytes)) if provider.cacheable() && who == *actor && key == entry => bytes,
        _ => provider.load(&entry)?,
    };
    let digest = sha256_hex(&bytes);
    // Covers changes while loading and cache hits. This is a point-in-time check,
    // not a lease for later chunks or an atomic transaction with a remote server.
    if provider.lookup(actor, uri, pin)? != entry {
        return Err(Failure::Changed);
    }
    if digest != entry.sha256 {
        return Err(Failure::Integrity);
    }
    if provider.cacheable() {
        *cache = Some((*actor, entry, bytes.clone()));
    }
    Ok(bytes)
}

#[path = "mock.rs"]
pub(in crate::drive) mod mock;
