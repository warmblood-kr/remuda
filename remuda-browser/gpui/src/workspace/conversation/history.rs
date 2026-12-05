//! Newest-first entry and incremental reads for one conversation history.
use super::inbox::{
    ConversationSources, Failure, Inbox, InboxSource, Message, Page, PageMove, Reply, Request,
    Selection, TopicSummary,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Recent,
    Older,
    Newer,
}

#[derive(Clone)]
pub(super) enum Cursor {
    Unloaded,
    Seek {
        before: Option<u64>,
        newest: Option<u64>,
    },
    Forward {
        older: Vec<Option<u64>>,
        tail: Option<u64>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Read {
    direction: Direction,
    query: Query,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Query {
    Seek {
        before: Option<u64>,
        after: Option<u64>,
    },
    Forward {
        after: Option<u64>,
    },
}

pub(super) struct Batch {
    pub(super) direction: Direction,
    pub(super) messages: Vec<Message>,
    pub(super) topics: Vec<TopicSummary>,
    cursor: Cursor,
    more_newer: bool,
}

impl Batch {
    pub(super) fn more_newer(&self) -> bool {
        self.more_newer
    }
}

impl Cursor {
    pub(super) fn read(&self, near_top: bool) -> Read {
        use Direction::*;
        let (direction, query) = match self {
            Self::Unloaded => (
                Recent,
                Query::Seek {
                    before: None,
                    after: None,
                },
            ),
            Self::Seek {
                before: Some(before),
                ..
            } if near_top => (
                Older,
                Query::Seek {
                    before: Some(*before),
                    after: None,
                },
            ),
            Self::Seek { newest, .. } => (
                Newer,
                Query::Seek {
                    before: None,
                    after: *newest,
                },
            ),
            Self::Forward { older, .. } if near_top && !older.is_empty() => (
                Older,
                Query::Forward {
                    after: older.last().copied().flatten(),
                },
            ),
            Self::Forward { tail, .. } => (Newer, Query::Forward { after: *tail }),
        };
        Read { direction, query }
    }

    pub(super) fn has_older(&self) -> bool {
        match self {
            Self::Unloaded => false,
            Self::Seek { before, .. } => before.is_some(),
            Self::Forward { older, .. } => !older.is_empty(),
        }
    }

    pub(super) fn accept(&mut self, batch: &mut Batch) -> bool {
        let result = std::mem::replace(&mut batch.cursor, Self::Unloaded);
        match (batch.direction, self, result) {
            (
                Direction::Older,
                Self::Seek { before, .. },
                Self::Seek {
                    before: previous, ..
                },
            ) => {
                *before = previous;
            }
            (
                Direction::Newer,
                Self::Seek {
                    before: prior,
                    newest: tail,
                },
                Self::Seek { before, newest },
            ) => {
                if tail.is_none() {
                    *prior = before;
                }
                if newest.is_some() {
                    *tail = newest;
                }
            }
            (Direction::Older, Self::Forward { older, .. }, _) => {
                older.pop();
            }
            (Direction::Newer, Self::Forward { tail, .. }, Self::Forward { tail: latest, .. }) => {
                *tail = latest;
            }
            (_, slot, cursor) => *slot = cursor,
        }
        batch.more_newer
    }
}

impl Read {
    pub(super) fn recent() -> Self {
        Cursor::Unloaded.read(false)
    }

    pub(super) fn execute(
        self,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        thread: Option<&str>,
    ) -> Result<Batch, Failure> {
        self.execute_at(inbox, selection, thread, None)
    }

    pub(super) fn execute_at(
        self,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        thread: Option<&str>,
        source: Option<&InboxSource>,
    ) -> Result<Batch, Failure> {
        // Threads include every participant visible to the operator, as in Archive.
        let selection = selection.filter(|_| thread.is_none());
        match self.query {
            Query::Seek { before, after } => {
                let request = Request::History {
                    thread_id: thread.map(str::to_owned),
                    before_seq: before,
                    after_seq: after,
                };
                match execute(request, inbox, selection, source) {
                    Ok(page) => Ok(Batch {
                        direction: self.direction,
                        cursor: Cursor::Seek {
                            before: page.previous_before_seq,
                            newest: page.newest_seq,
                        },
                        more_newer: after.is_some() && page.next_after_seq.is_some(),
                        messages: page.messages,
                        topics: page.topics,
                    }),
                    Err(error)
                        if matches!(self.direction, Direction::Recent)
                            && error.history_unsupported() =>
                    {
                        read_forward(inbox, selection, thread, source, None, self.direction)
                    }
                    Err(error) => Err(error),
                }
            }
            Query::Forward { after } => {
                read_forward(inbox, selection, thread, source, after, self.direction)
            }
        }
    }
}

fn execute(
    request: Request,
    inbox: &dyn Inbox,
    selection: Option<&Selection>,
    source: Option<&InboxSource>,
) -> Result<Page, Failure> {
    let reply = match (source, selection) {
        (Some(source), _) => request.read_at(inbox, source, selection),
        (None, Some(selection)) => request.execute(inbox, selection),
        (None, None) => request.execute_archive(inbox),
    }?;
    match reply {
        Reply::Page(page) => Ok(page),
        _ => Err(Failure {
            message: "Invalid conversation history response.".into(),
            uncertain: false,
        }),
    }
}

fn read_forward(
    inbox: &dyn Inbox,
    selection: Option<&Selection>,
    thread: Option<&str>,
    source: Option<&InboxSource>,
    mut after: Option<u64>,
    direction: Direction,
) -> Result<Batch, Failure> {
    let mut older = Vec::new();
    let mut messages = Vec::new();
    let mut topics = Vec::new();
    loop {
        let request = match thread {
            Some(thread_id) => Request::Thread {
                thread_id: thread_id.to_owned(),
                after_seq: after,
                movement: PageMove::Current,
            },
            None => Request::Page(after, PageMove::Current),
        };
        let page = execute(request, inbox, selection, source)?;
        match direction {
            Direction::Newer => {
                messages.extend(page.messages);
                topics.extend(page.topics);
            }
            Direction::Recent | Direction::Older => {
                messages = page.messages;
                topics = page.topics;
            }
        }
        let next = page
            .next_after_seq
            .filter(|next| *next > after.unwrap_or(0));
        if matches!(direction, Direction::Older) || next.is_none() {
            return Ok(Batch {
                direction,
                messages,
                topics,
                cursor: Cursor::Forward { older, tail: after },
                more_newer: false,
            });
        }
        older.push(after);
        after = next;
    }
}

/// The selected session can have a legacy conversation history and new topics
/// on its own node. Each mailbox keeps its own cursor and availability.
#[derive(Clone)]
pub(super) struct Sources {
    preferred: Option<InboxSource>,
    stores: Vec<Store>,
    more_newer: bool,
}

#[derive(Clone)]
struct Store {
    source: InboxSource,
    cursor: Cursor,
    availability: Availability,
}

#[derive(Clone)]
enum Availability {
    Unknown,
    Ready,
    Failed(String),
}

impl Store {
    fn available(&self) -> bool {
        matches!(self.availability, Availability::Ready)
    }
}

impl Sources {
    pub(super) fn new(routes: ConversationSources) -> Self {
        Self {
            preferred: routes.preferred,
            stores: routes
                .all
                .into_iter()
                .map(|source| Store {
                    source,
                    cursor: Cursor::Unloaded,
                    availability: Availability::Unknown,
                })
                .collect(),
            more_newer: false,
        }
    }

    pub(super) fn preferred(&self) -> Option<(&InboxSource, bool)> {
        let source = self.preferred.as_ref()?;
        Some((
            source,
            self.stores
                .iter()
                .any(|store| store.source == *source && store.available()),
        ))
    }

    pub(super) fn legacy(&self) -> Option<(&InboxSource, bool)> {
        self.stores
            .first()
            .map(|store| (&store.source, store.available()))
    }

    pub(super) fn failure_status(&self) -> Option<String> {
        let unavailable = self
            .stores
            .iter()
            .filter(|store| !store.available())
            .count();
        match unavailable {
            0 => None,
            count if count == self.stores.len() => Some(
                self.preferred
                    .as_ref()
                    .and_then(|source| self.stores.iter().find(|store| &store.source == source))
                    .or_else(|| self.stores.first())
                    .and_then(|store| match &store.availability {
                        Availability::Failed(message) => Some(message.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "Conversation sources unavailable.".into()),
            ),
            _ => Some(
                "One conversation source is unavailable. Showing available and cached messages."
                    .into(),
            ),
        }
    }

    pub(super) fn has_older(&self) -> bool {
        self.stores.iter().any(|store| store.cursor.has_older())
    }

    pub(super) fn read(&self, near_top: bool) -> Read {
        Read {
            direction: if near_top {
                Direction::Older
            } else {
                Direction::Newer
            },
            query: Query::Seek {
                before: None,
                after: None,
            },
        }
    }

    pub(super) fn fetch(
        &mut self,
        read: Read,
        inbox: &dyn Inbox,
        selection: &Selection,
    ) -> Option<Batch> {
        let outcomes = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .stores
                .iter()
                .enumerate()
                .filter_map(|(index, store)| {
                    let read = match read.direction {
                        Direction::Recent => Read::recent(),
                        Direction::Older if store.cursor.has_older() => store.cursor.read(true),
                        Direction::Older => return None,
                        Direction::Newer => store.cursor.read(false),
                    };
                    Some((
                        index,
                        scope.spawn(move || {
                            read.execute_at(inbox, Some(selection), None, Some(&store.source))
                        }),
                    ))
                })
                .collect();
            handles
                .into_iter()
                .map(|(index, handle)| {
                    let result = handle.join().unwrap_or_else(|_| {
                        Err(Failure {
                            message: "Conversation source stopped while reading.".into(),
                            uncertain: false,
                        })
                    });
                    (index, result)
                })
                .collect::<Vec<_>>()
        });
        let mut messages = Vec::new();
        let mut topics = Vec::new();
        let mut any_available = false;
        self.more_newer = false;
        for (index, result) in outcomes {
            let store = &mut self.stores[index];
            match result {
                Ok(mut batch) => {
                    store.availability = Availability::Ready;
                    any_available = true;
                    self.more_newer |= store.cursor.accept(&mut batch);
                    messages.extend(batch.messages);
                    topics.extend(batch.topics);
                }
                Err(error) => store.availability = Availability::Failed(error.message),
            }
        }
        any_available.then_some(Batch {
            direction: read.direction,
            messages,
            topics,
            cursor: Cursor::Unloaded,
            more_newer: self.more_newer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::{protocol::Response, workspace::inbox::InboxOp};

    struct OldInbox;

    impl Inbox for OldInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, op: InboxOp) -> std::io::Result<Response> {
            let (id, next) = match op {
                InboxOp::History { .. } => {
                    return Ok(Response::Error("unknown operator mail request".into()));
                }
                InboxOp::Archive {
                    after_seq: None, ..
                } => ("old", Some(42)),
                InboxOp::Archive {
                    after_seq: Some(42),
                    ..
                } => ("recent", None),
                _ => panic!("unexpected request"),
            };
            Ok(Response::Value(
                serde_json::json!({
                    "messages": [{
                        "message_id": id,
                        "thread_id": id,
                        "from": {"alias": "agent"},
                        "subject": id,
                        "created_at": "2026-12-04T12:00:00Z",
                        "text": id,
                        "is_read": true,
                    }],
                    "next_after_seq": next,
                })
                .to_string(),
            ))
        }
    }

    #[test]
    fn legacy_history_enters_on_the_latest_page_and_keeps_the_older_cursor() {
        let mut cursor = Cursor::Unloaded;
        let mut batch = cursor
            .read(false)
            .execute(&OldInbox, None, None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(batch.messages[0].message_id, "recent");
        cursor.accept(&mut batch);
        assert!(cursor.has_older());
        let mut batch = cursor
            .read(true)
            .execute(&OldInbox, None, None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(batch.messages[0].message_id, "old");
        cursor.accept(&mut batch);
        assert!(!cursor.has_older());
    }
}
