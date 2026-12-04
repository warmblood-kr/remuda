//! Newest-first entry and incremental reads for one conversation history.
use super::inbox::{Failure, Inbox, Message, Page, PageMove, Reply, Request, Selection};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Recent,
    Older,
    Newer,
}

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
    cursor: Cursor,
    more_newer: bool,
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
    pub(super) fn execute(
        self,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        thread: Option<&str>,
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
                match execute(request, inbox, selection) {
                    Ok(page) => Ok(Batch {
                        direction: self.direction,
                        cursor: Cursor::Seek {
                            before: page.previous_before_seq,
                            newest: page.newest_seq,
                        },
                        more_newer: after.is_some() && page.next_after_seq.is_some(),
                        messages: page.messages,
                    }),
                    Err(error)
                        if matches!(self.direction, Direction::Recent)
                            && error.history_unsupported() =>
                    {
                        read_forward(inbox, selection, thread, None, self.direction)
                    }
                    Err(error) => Err(error),
                }
            }
            Query::Forward { after } => {
                read_forward(inbox, selection, thread, after, self.direction)
            }
        }
    }
}

fn execute(
    request: Request,
    inbox: &dyn Inbox,
    selection: Option<&Selection>,
) -> Result<Page, Failure> {
    let reply = match selection {
        Some(selection) => request.execute(inbox, selection),
        None => request.execute_archive(inbox),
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
    mut after: Option<u64>,
    direction: Direction,
) -> Result<Batch, Failure> {
    let mut older = Vec::new();
    let mut messages = Vec::new();
    loop {
        let request = match thread {
            Some(thread_id) => Request::Thread {
                thread_id: thread_id.to_owned(),
                after_seq: after,
                movement: PageMove::Current,
            },
            None => Request::Page(after, PageMove::Current),
        };
        let page = execute(request, inbox, selection)?;
        match direction {
            Direction::Newer => messages.extend(page.messages),
            Direction::Recent | Direction::Older => messages = page.messages,
        }
        let next = page
            .next_after_seq
            .filter(|next| *next > after.unwrap_or(0));
        if matches!(direction, Direction::Older) || next.is_none() {
            return Ok(Batch {
                direction,
                messages,
                cursor: Cursor::Forward { older, tail: after },
                more_newer: false,
            });
        }
        older.push(after);
        after = next;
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
