//! Read-only Chat over the connected daemon's shared Inbox History.

use super::conversation::plain_row;
use crate::cluster::membership::addressing::node_label;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use remuda_client_core::inbox::{
    topics, Coverage, HistoryCursor, HistoryDirection, Inbox, Page, WorkspaceHistory,
    WorkspaceInboxOp,
};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    sync::{mpsc, Arc},
};

fn shortcut(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && key.code == KeyCode::F(8) && key.modifiers.is_empty()
}

pub(super) struct Overview {
    inbox: Option<Arc<dyn Inbox>>,
    view: Option<View>,
    job: Option<Job>,
}

struct Job {
    answer: mpsc::Receiver<io::Result<WorkspaceHistory>>,
    read: Read,
    discard: bool,
}

#[derive(Clone)]
struct Read {
    direction: HistoryDirection,
    only_sources: Option<Vec<String>>,
}

#[derive(Default)]
struct View {
    page: Page,
    cursors: BTreeMap<String, HistoryCursor>,
    coverage: BTreeMap<String, (Coverage, HistoryDirection)>,
    rows: Vec<Row>,
    next: Option<Read>,
    retry: Option<Read>,
    error: Option<String>,
    unread: bool,
    offset: usize,
}

struct Row {
    text: String,
    unread: bool,
}

impl Overview {
    pub(super) fn new(inbox: Option<Arc<dyn Inbox>>) -> Self {
        Self {
            inbox,
            view: None,
            job: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.view.is_some()
    }

    fn open(&mut self) {
        self.view = Some(View::recent());
    }

    fn event(&mut self, event: &Event) {
        let Event::Key(key) = event else { return };
        let Some(view) = &mut self.view else { return };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::F(8) => {
                self.view = None;
                if let Some(job) = &mut self.job {
                    job.discard = true;
                }
            }
            KeyCode::Char('u') => {
                view.unread = !view.unread;
                view.offset = 0;
            }
            KeyCode::Up => view.offset = view.offset.saturating_sub(1),
            KeyCode::Down => view.offset = view.offset.saturating_add(1),
            KeyCode::Char('r') if self.job.is_none() => {
                if let Some(retry) = view.retry.take().or_else(|| view.retry_sources()) {
                    view.next = Some(retry);
                } else {
                    *view = View {
                        unread: view.unread,
                        ..View::recent()
                    };
                }
            }
            KeyCode::PageDown if self.job.is_none() && view.has_older() => {
                view.next = Some(Read {
                    direction: HistoryDirection::Older,
                    only_sources: None,
                });
            }
            _ => {}
        }
    }

    pub(super) fn handle(&mut self, event: &Event, can_open: impl FnOnce() -> bool) -> bool {
        if self.active() {
            self.event(event);
        } else if matches!(event, Event::Key(key) if shortcut(*key)) && can_open() {
            self.open();
        } else {
            return false;
        }
        true
    }

    pub(super) fn paint(&mut self, painted: &mut String) -> io::Result<bool> {
        if !self.active() {
            self.poll();
            return Ok(false);
        }
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let Some(frame) = self.frame(cols, rows) else {
            return Ok(false);
        };
        if frame != *painted {
            let mut stdout = io::stdout().lock();
            stdout.write_all(b"\x1b[?25l\x1b[H\x1b[2J")?;
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
            *painted = frame;
        }
        Ok(true)
    }

    fn poll(&mut self) {
        if let Some(job) = &self.job {
            let result = match job.answer.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(io::Error::other("Inbox worker stopped"))
                }
            };
            let job = self.job.take().unwrap();
            if let Some(view) = self.view.as_mut().filter(|_| !job.discard) {
                match result {
                    Ok(history) => view.accept(history, job.read),
                    Err(error) => {
                        view.error = Some(error.to_string());
                        view.retry = Some(job.read);
                    }
                }
            }
        }
        if let Some(view) = &mut self.view {
            if let (Some(inbox), Some(read)) = (&self.inbox, view.next.take()) {
                let inbox = Arc::clone(inbox);
                let request = WorkspaceInboxOp::History {
                    direction: read.direction,
                    only_sources: read.only_sources.clone(),
                    cursors: view.cursors.clone(),
                };
                let (sender, answer) = mpsc::sync_channel(1);
                std::thread::spawn(move || {
                    let _ = sender.send(WorkspaceHistory::load_partial(inbox.as_ref(), &request));
                });
                view.error = None;
                self.job = Some(Job {
                    answer,
                    read,
                    discard: false,
                });
            }
        }
    }

    pub(super) fn frame(&mut self, cols: u16, rows: u16) -> Option<String> {
        self.poll();
        let view = self.view.as_mut()?;
        Some(view.frame(cols, rows, self.job.is_some()))
    }
}

impl View {
    fn recent() -> Self {
        Self {
            next: Some(Read {
                direction: HistoryDirection::Recent,
                only_sources: None,
            }),
            ..Self::default()
        }
    }

    fn has_older(&self) -> bool {
        self.cursors
            .values()
            .any(|cursor| cursor.before_seq.is_some())
    }

    fn retry_sources(&self) -> Option<Read> {
        let mut failed = self.coverage.iter().filter(|(_, (status, _))| {
            matches!(status, Coverage::Deferred | Coverage::Unavailable)
        });
        let (origin, (_, direction)) = failed.next()?;
        let mut only_sources = vec![origin.clone()];
        only_sources.extend(
            failed
                .filter(|(_, (_, attempted))| attempted == direction)
                .map(|(origin, _)| origin.clone()),
        );
        Some(Read {
            direction: *direction,
            only_sources: Some(only_sources),
        })
    }

    fn accept(&mut self, mut history: WorkspaceHistory, read: Read) {
        let allowed = |origin: &str| {
            if history
                .coverage
                .get(origin)
                .is_some_and(|status| matches!(status, Coverage::Denied | Coverage::Rejected))
            {
                return false;
            }
            history.coverage.contains_key(origin)
                || read
                    .only_sources
                    .as_ref()
                    .is_some_and(|only| !only.iter().any(|s| s == origin))
        };
        self.cursors.retain(|origin, _| allowed(origin));
        self.coverage.retain(|origin, _| allowed(origin));
        self.page
            .messages
            .retain(|message| message.storage_node().is_some_and(allowed));
        self.page
            .topics
            .retain(|topic| topic.storage_node().is_some_and(allowed));

        let mut deferred = Vec::new();
        for (origin, status) in &history.coverage {
            match status {
                Coverage::Ok => {
                    if let Some(cursor) = history.cursors.remove(origin) {
                        self.cursors.insert(origin.clone(), cursor);
                    } else {
                        self.cursors.remove(origin);
                    }
                }
                Coverage::Unchanged => continue,
                Coverage::Deferred => deferred.push(origin.clone()),
                Coverage::Legacy => {
                    self.cursors.remove(origin);
                }
                _ => {}
            }
            self.coverage
                .insert(origin.clone(), (*status, read.direction));
        }
        // Reuse the direction and the individual cursor already supplied for
        // each deferred source. A pass that makes no progress ends the retry.
        if !deferred.is_empty() && read.only_sources.as_ref() != Some(&deferred) {
            self.next = Some(Read {
                direction: read.direction,
                only_sources: Some(deferred),
            });
        }

        self.retry = None;
        let page = history.into_page();
        self.page
            .messages
            .extend(page.messages.into_iter().filter(|message| {
                message.storage_node().is_some_and(|source| {
                    self.coverage
                        .get(source)
                        .is_some_and(|(status, _)| *status == Coverage::Ok)
                })
            }));
        self.page.messages.sort_by(|a, b| {
            (&a.created_at, a.storage_node(), &a.message_id).cmp(&(
                &b.created_at,
                b.storage_node(),
                &b.message_id,
            ))
        });
        self.page.messages.dedup_by(|a, b| a.same_message(b));
        for summary in page.topics {
            if let Some(existing) = self.page.topics.iter_mut().find(|existing| {
                existing.storage_node() == summary.storage_node()
                    && existing.thread_id == summary.thread_id
            }) {
                *existing = summary;
            } else {
                self.page.topics.push(summary);
            }
        }
        self.rows = topics(&self.page)
            .into_iter()
            .rev()
            .map(|topic| {
                let message = topic.preview().unwrap_or(topic.latest);
                let origin = message.storage_node().unwrap_or("unknown");
                let preview = message
                    .text
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or(&message.subject);
                Row {
                    text: format!(
                        "{} · {} · {preview}",
                        source_label(origin),
                        message.from.alias
                    ),
                    unread: topic.unread != 0,
                }
            })
            .collect();
    }

    fn frame(&mut self, cols: u16, rows: u16, loading: bool) -> String {
        let title = if self.unread {
            "Chat · Unread"
        } else {
            "Chat · All conversations"
        };
        let available = self
            .coverage
            .values()
            .any(|(status, _)| *status == Coverage::Ok);
        let sources = self
            .coverage
            .iter()
            .filter_map(|(origin, (status, _))| {
                let reason = match status {
                    Coverage::Ok | Coverage::Unchanged => return None,
                    Coverage::Deferred => "deferred",
                    Coverage::Legacy => "unsupported",
                    Coverage::Denied => "denied",
                    Coverage::Unavailable => "unavailable",
                    Coverage::Rejected => "rejected",
                };
                Some(format!("{} · {reason}", source_label(origin)))
            })
            .collect::<Vec<_>>();
        let mut visible: Vec<_> = self
            .rows
            .iter()
            .filter(|row| !self.unread || row.unread)
            .map(|row| {
                let marker = if row.unread { "● " } else { "  " };
                format!("{marker}{}", row.text)
            })
            .collect();
        let status = if let Some(error) = &self.error {
            format!("Could not load Chat · {error}")
        } else if loading {
            "Loading Chat…".into()
        } else if !available {
            "No Inbox source answered".into()
        } else if !sources.is_empty() {
            "Partial Inbox results".into()
        } else if visible.is_empty() {
            if self.unread {
                "No unread conversations in loaded history".into()
            } else {
                "No conversations yet".into()
            }
        } else {
            String::new()
        };
        visible.extend(sources);
        let mut frame = vec![title.to_owned()];
        if !status.is_empty() {
            frame.push(status);
        }
        let room = usize::from(rows).saturating_sub(frame.len() + 1);
        self.offset = self.offset.min(visible.len().saturating_sub(room));
        frame.extend(visible.into_iter().skip(self.offset).take(room));
        let older = if self.has_older() {
            " · PgDn older"
        } else {
            ""
        };
        let reload = if self.retry.is_some() || self.retry_sources().is_some() {
            "retry"
        } else {
            "refresh"
        };
        frame.push(format!(
            "Esc back · ↑↓ scroll · u unread · r {reload}{older}"
        ));
        let body = frame
            .into_iter()
            .take(rows.into())
            .map(|line| plain_row(&line, cols.into()))
            .collect::<Vec<_>>()
            .join("\r\n");
        format!("\x1b[?25l{body}")
    }
}

fn source_label(origin: &str) -> String {
    if origin.starts_with("SHA256:") {
        node_label(origin)
    } else {
        origin.to_owned()
    }
}
