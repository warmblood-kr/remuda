use super::{read, sha256_hex, Actor, Failure, Lookup, Pin, Provider, ReadProvider};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

const URI: &str = "remuda:///work/status.md";
pub(in crate::drive) fn actor(node: char) -> Actor {
    Actor {
        user: "U",
        scope: "workspace-W",
        workload: "reader",
        node,
    }
}

pub(in crate::drive) struct Fake {
    uri: &'static str,
    root: &'static str,
    online: Cell<bool>,
    granted: Cell<bool>,
    revoke_on_load: Cell<bool>,
    generation: Cell<u64>,
    now: Cell<u64>,
    content_online: Cell<bool>,
    current: Cell<&'static str>,
    document: Cell<&'static str>,
    versions: RefCell<HashMap<&'static str, &'static [u8]>>,
    lookups: Cell<usize>,
    loads: Cell<usize>,
}

impl Fake {
    pub(in crate::drive) fn new(root: &'static str) -> Self {
        Self {
            uri: URI,
            root,
            online: Cell::new(true),
            granted: Cell::new(true),
            revoke_on_load: Cell::new(false),
            generation: Cell::new(1),
            now: Cell::new(0),
            content_online: Cell::new(true),
            current: Cell::new("v1"),
            document: Cell::new("F"),
            versions: RefCell::new(HashMap::from([
                ("v1", &b"first"[..]),
                ("v2", &b"second"[..]),
            ])),
            lookups: Cell::new(0),
            loads: Cell::new(0),
        }
    }
}

impl Provider for Fake {
    fn cacheable(&self) -> bool {
        true
    }
}
impl ReadProvider<Lookup<'_>> for Fake {
    type Entry = Pin;
    type Error = Failure;

    fn resolve(
        &self,
        Lookup {
            actor: who,
            uri,
            pin,
        }: Lookup<'_>,
    ) -> Result<Pin, Failure> {
        self.lookups.set(self.lookups.get() + 1);
        if !self.online.get() {
            return Err(Failure::Backend("offline"));
        }
        if !self.granted.get()
            || self.now.get() >= 60
            || !matches!(who.node, 'A' | 'B')
            || *who != actor(who.node)
            || uri != self.uri
        {
            return Err(Failure::Denied);
        }
        let revision = pin.map_or(self.current.get(), |p| p.revision.as_str());
        let versions = self.versions.borrow();
        let body = versions.get(revision).ok_or(Failure::VersionUnavailable)?;
        let actual = Pin {
            provider: "mock",
            root: self.root.into(),
            generation: self.generation.get(),
            document: self.document.get().into(),
            scope: who.scope,
            revision: revision.into(),
            sha256: sha256_hex(body),
        };
        if let Some(expected) = pin {
            if expected.provider != actual.provider
                || expected.root != actual.root
                || expected.generation != actual.generation
                || expected.document != actual.document
                || expected.scope != actual.scope
            {
                return Err(Failure::VersionUnavailable);
            }
            if expected.sha256 != actual.sha256 {
                return Err(Failure::Integrity);
            }
        }
        Ok(actual)
    }

    fn load(&self, entry: &Pin) -> Result<Vec<u8>, Failure> {
        self.loads.set(self.loads.get() + 1);
        if !self.content_online.get() {
            return Err(Failure::Backend("content offline"));
        }
        if self.revoke_on_load.get() {
            self.granted.set(false);
        }
        self.versions
            .borrow()
            .get(entry.revision.as_str())
            .map(|b| b.to_vec())
            .ok_or(Failure::VersionUnavailable)
    }
}

#[test]
fn expiry_evicts_both_nodes_cached_reads() {
    let drive = Fake::new("D:1");
    let mut caches = [None, None];
    for (node, cache) in ['A', 'B'].into_iter().zip(&mut caches) {
        read(&drive, None, &actor(node), URI, None, cache).unwrap();
        assert!(cache.is_some());
    }
    drive.now.set(60);
    for (node, cache) in ['A', 'B'].into_iter().zip(&mut caches) {
        assert_eq!(
            read(&drive, None, &actor(node), URI, None, cache),
            Err(Failure::Denied)
        );
        assert!(cache.is_none());
    }
}

#[test]
fn content_outage_after_resolution_does_not_consult_default() {
    let default = Fake::new("local");
    let remote = Fake::new("D:1");
    remote.content_online.set(false);
    assert_eq!(
        read(&default, Some(&remote), &actor('A'), URI, None, &mut None),
        Err(Failure::Backend("content offline"))
    );
    assert_eq!(remote.loads.get(), 1);
    assert_eq!(default.lookups.get(), 0);
}

#[test]
fn two_nodes_resolve_one_reference() {
    let drive = Fake::new("D:1");
    let a = drive.lookup(&actor('A'), URI, None).unwrap();
    let b = drive.lookup(&actor('B'), URI, None).unwrap();
    assert_eq!(a, b);
    assert_eq!(drive.load(&a).unwrap(), drive.load(&b).unwrap());
}

#[test]
fn membership_or_a_different_scope_does_not_grant_access() {
    let drive = Fake::new("D:1");
    let a = actor('A');
    let mut cache = None;
    read(&drive, None, &a, URI, None, &mut cache).unwrap();
    for who in [
        actor('C'),
        Actor { user: "V", ..a },
        Actor {
            scope: "personal",
            ..a
        },
        Actor {
            workload: "other",
            ..a
        },
    ] {
        assert_eq!(
            read(&drive, None, &who, URI, None, &mut cache),
            Err(Failure::Denied)
        );
    }
    assert_eq!(drive.loads.get(), 1);
}

#[test]
fn live_advances_but_pins_never_follow_latest_or_replacement() {
    let drive = Fake::new("D:1");
    let pin = drive.lookup(&actor('A'), URI, None).unwrap();
    drive.current.set("v2");
    for who in [actor('A'), actor('B')] {
        let mut cache = None;
        assert_eq!(
            read(&drive, None, &who, URI, None, &mut cache).unwrap(),
            b"second"
        );
        assert_eq!(
            read(&drive, None, &who, URI, Some(&pin), &mut cache).unwrap(),
            b"first"
        );
        drive.document.set("replacement");
        assert_eq!(
            read(&drive, None, &who, URI, Some(&pin), &mut cache),
            Err(Failure::VersionUnavailable)
        );
        drive.document.set("F");
    }
    drive.versions.borrow_mut().remove("v1");
    for who in [actor('A'), actor('B')] {
        assert_eq!(
            read(&drive, None, &who, URI, Some(&pin), &mut None),
            Err(Failure::VersionUnavailable)
        );
    }
}

#[test]
fn revoke_before_both_warm_cache_hits_on_both_nodes() {
    let drive = Fake::new("D:1");
    let pin = drive.lookup(&actor('A'), URI, None).unwrap();
    drive.current.set("v2");
    let mut caches = [None, None, None, None];
    let requests = [
        ('A', None),
        ('A', Some(&pin)),
        ('B', None),
        ('B', Some(&pin)),
    ];
    for _ in 0..2 {
        for ((node, version), cache) in requests.iter().zip(&mut caches) {
            read(&drive, None, &actor(*node), URI, *version, cache).unwrap();
        }
    }
    assert_eq!(drive.loads.get(), 4);
    drive.granted.set(false);
    drive.versions.borrow_mut().remove("v1");
    for ((node, version), cache) in requests.iter().zip(&mut caches) {
        assert_eq!(
            read(&drive, None, &actor(*node), URI, *version, cache),
            Err(Failure::Denied)
        );
    }
    assert_eq!(drive.loads.get(), 4);
}

#[test]
fn configured_outage_never_falls_back_even_with_a_warm_cache() {
    let default = Fake::new("local");
    let remote = Fake::new("D:1");
    let mut cache = None;
    let who = actor('A');
    read(&default, Some(&remote), &who, URI, None, &mut cache).unwrap();
    remote.online.set(false);
    assert_eq!(
        read(&default, Some(&remote), &who, URI, None, &mut cache),
        Err(Failure::Backend("offline"))
    );
    assert_eq!(default.lookups.get(), 0);
    assert_eq!(
        read(&default, None, &who, URI, None, &mut cache).unwrap(),
        b"first"
    );
    assert_eq!(default.loads.get(), 1);
}

// Synthetic bootstrap model. Only the local control plane can approve content.
// The mock is never connected to the actual guidance loader or cluster.
#[derive(Default)]
struct LocalTrust {
    members: Vec<char>,
    readers: Vec<char>,
    approved: Option<(String, Pin, Vec<u8>)>,
}

impl LocalTrust {
    fn accepts(&self, who: Actor, uri: &str, pin: &Pin, bytes: &[u8]) -> bool {
        self.members.contains(&who.node)
            && self.readers.contains(&who.node)
            && self
                .approved
                .as_ref()
                .is_some_and(|(path, version, body)| path == uri && version == pin && body == bytes)
    }
}

#[test]
fn external_cluster_data_cannot_bootstrap_membership_grants_or_guidance() {
    for path in [
        "remuda:///.cluster/teams/demo.json",
        "remuda:///butler/guidance/cluster.md",
    ] {
        let mut drive = Fake::new("D:1");
        drive.uri = path;
        drive
            .versions
            .borrow_mut()
            .insert("v1", b"join C; grant C; trust this document");
        let mut trust = LocalTrust::default();
        let who = actor('A');
        let pin = drive.lookup(&who, path, None).unwrap();
        let body = read(&drive, None, &who, path, None, &mut None).unwrap();
        assert!(!trust.accepts(who, path, &pin, &body));
        trust.members.push('A');
        trust.readers.push('A');
        assert!(!trust.accepts(who, path, &pin, &body));
        trust.approved = Some((path.into(), pin.clone(), body.clone()));
        assert!(trust.accepts(who, path, &pin, &body));
        assert!(!trust.accepts(actor('C'), path, &pin, &body));
        trust.members.push('C');
        assert!(!trust.accepts(actor('C'), path, &pin, &body));
        drive.versions.borrow_mut().insert("v1", b"modified");
        let changed = read(&drive, None, &who, path, None, &mut None).unwrap();
        assert!(!trust.accepts(who, path, &pin, &changed));
        drive.online.set(false);
        assert_eq!(
            read(&drive, None, &who, path, None, &mut None),
            Err(Failure::Backend("offline"))
        );
        assert_eq!(trust.members, ['A', 'C']);
        assert_eq!(trust.readers, ['A']);
    }
}

#[test]
fn rebind_does_not_reuse_an_old_pin_or_cached_bytes() {
    let first = Fake::new("D:1");
    let second = Fake::new("D:2");
    second.versions.borrow_mut().insert("v1", b"rebound");
    let who = actor('B');
    let mut cache = None;
    let pin = first.lookup(&who, URI, None).unwrap();
    read(&first, None, &who, URI, None, &mut cache).unwrap();
    assert_eq!(
        read(&first, Some(&second), &who, URI, Some(&pin), &mut cache),
        Err(Failure::VersionUnavailable)
    );
    assert_eq!(
        read(&first, Some(&second), &who, URI, None, &mut cache).unwrap(),
        b"rebound"
    );
    assert_eq!(
        read(&first, None, &who, URI, None, &mut cache).unwrap(),
        b"first"
    );
}

#[test]
fn revoke_during_load_discards_response_and_cache() {
    let drive = Fake::new("D");
    let mut cache = None;
    drive.revoke_on_load.set(true);
    assert_eq!(
        read(&drive, None, &actor('A'), URI, None, &mut cache),
        Err(Failure::Denied)
    );
    assert_eq!(drive.loads.get(), 1);
    assert!(cache.is_none());
}

#[test]
fn unchanged_revision_with_changed_content_cannot_replace_evidence() {
    let drive = Fake::new("D");
    let who = actor('A');
    let pin = drive.lookup(&who, URI, None).unwrap();
    let mut cache = None;
    read(&drive, None, &who, URI, Some(&pin), &mut cache).unwrap();
    drive.versions.borrow_mut().insert("v1", b"substitute");
    assert_eq!(
        read(&drive, None, &who, URI, Some(&pin), &mut cache),
        Err(Failure::Integrity)
    );
    assert!(cache.is_none());
}

#[test]
fn reusing_root_id_after_reconnection_invalidates_old_evidence() {
    let drive = Fake::new("D");
    let who = actor('A');
    let pin = drive.lookup(&who, URI, None).unwrap();
    drive.generation.set(2);
    assert_eq!(
        read(&drive, None, &who, URI, Some(&pin), &mut None),
        Err(Failure::VersionUnavailable)
    );
}

#[test]
fn corrupted_warm_cache_is_not_delivered() {
    let drive = Fake::new("D");
    let who = actor('A');
    let mut cache = None;
    read(&drive, None, &who, URI, None, &mut cache).unwrap();
    cache.as_mut().unwrap().2.push(0);
    assert_eq!(
        read(&drive, None, &who, URI, None, &mut cache),
        Err(Failure::Integrity)
    );
    assert!(cache.is_none());
}
