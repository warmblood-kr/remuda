//! Chat over the connected daemon's shared Inbox History.

use super::conversation::{plain_lines, plain_row};
use crate::cluster::membership::addressing::node_label;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use remuda_client_core::inbox::{
    topics, Coverage, Failure, HistoryCursor, HistoryDirection, Inbox, InboxSource, Page, Reply,
    Request, WorkspaceHistory, WorkspaceInboxOp,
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
    thread: Option<Thread>,
    thread_job: Option<mpsc::Receiver<Result<Page, Failure>>>,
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
    selected: usize,
}

struct Row {
    text: String,
    unread: bool,
    target: Option<ThreadTarget>,
}

#[derive(Clone)]
struct ThreadTarget {
    source: InboxSource,
    id: String,
}

struct Thread {
    target: ThreadTarget,
    result: Option<Result<Page, Failure>>,
    offset: usize,
}

impl Overview {
    pub(super) fn new(inbox: Option<Arc<dyn Inbox>>) -> Self {
        Self {
            inbox,
            view: None,
            job: None,
            thread: None,
            thread_job: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.view.is_some()
    }

    fn open(&mut self) {
        self.view = Some(View::recent());
    }

    fn start_thread(&mut self) {
        let target = self
            .view
            .as_ref()
            .and_then(|view| view.visible().nth(view.selected)?.target.clone());
        let (Some(inbox), Some(target)) = (&self.inbox, target) else {
            return;
        };
        let inbox = Arc::clone(inbox);
        let (sender, receiver) = mpsc::sync_channel(1);
        let request = target.clone();
        std::thread::spawn(move || {
            let _ = sender.send(request.open(inbox.as_ref()));
        });
        self.thread_job = Some(receiver);
        self.thread = Some(Thread {
            target,
            result: None,
            offset: 0,
        });
    }

    fn event(&mut self, event: &Event) {
        let Event::Key(key) = event else { return };
        let Some(view) = &mut self.view else { return };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return;
        }
        if let Some(thread) = &mut self.thread {
            match key.code {
                KeyCode::Esc => self.thread = None,
                KeyCode::F(8) => {
                    self.thread = None;
                    self.view = None;
                }
                KeyCode::Up => thread.offset = thread.offset.saturating_sub(1),
                KeyCode::Down => thread.offset = thread.offset.saturating_add(1),
                _ => {}
            }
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
                view.selected = 0;
            }
            KeyCode::Up => view.selected = view.selected.saturating_sub(1),
            KeyCode::Down => view.selected = view.selected.saturating_add(1),
            KeyCode::Enter if self.job.is_none() && self.thread_job.is_none() => {
                self.start_thread();
            }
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
        self.poll_thread();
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
        if let Some(view) = self.view.as_mut().filter(|_| self.thread.is_none()) {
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

    fn poll_thread(&mut self) {
        let Some(job) = &self.thread_job else { return };
        let result = match job.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(Failure {
                message: "Inbox worker stopped".into(),
                uncertain: true,
            }),
        };
        self.thread_job = None;
        if let Some(thread) = &mut self.thread {
            if let (Ok(page), Some(view)) = (&result, &mut self.view) {
                view.confirm_read(&thread.target, page);
            }
            thread.result = Some(result);
        }
    }

    pub(super) fn frame(&mut self, cols: u16, rows: u16) -> Option<String> {
        self.poll();
        if let Some(thread) = &mut self.thread {
            return Some(thread.frame(cols.into(), rows.into()));
        }
        let view = self.view.as_mut()?;
        Some(view.frame(cols, rows, self.job.is_some()))
    }
}

impl ThreadTarget {
    fn open(&self, inbox: &dyn Inbox) -> Result<Page, Failure> {
        // Same request as Browser's recent overview thread. Older and newer
        // list navigation never reaches this route.
        let request = Request::History {
            thread_id: Some(self.id.clone()),
            before_seq: None,
            after_seq: None,
        };
        match request.read_at(inbox, &self.source, None)? {
            Reply::Page(page)
                if page
                    .messages
                    .iter()
                    .all(|message| message.thread_id == self.id) =>
            {
                Ok(page)
            }
            _ => Err(Failure {
                message: "Unexpected thread response".into(),
                uncertain: true,
            }),
        }
    }
}

impl Thread {
    fn frame(&mut self, width: usize, height: usize) -> String {
        let title = format!(
            "Thread · {}",
            source_label(self.target.source.destination())
        );
        let content = match &self.result {
            None => vec!["Opening thread…".into()],
            Some(Err(error)) => plain_lines(&error.message, width),
            Some(Ok(page)) if page.messages.is_empty() => {
                vec!["No messages in this thread.".into()]
            }
            Some(Ok(page)) => page
                .messages
                .iter()
                .flat_map(|message| {
                    let mut lines = vec![plain_row(
                        &format!("{} · {}", message.from.alias, message.created_at),
                        width,
                    )];
                    for line in crate::document::decisions::body(message).lines() {
                        lines.extend(plain_lines(line, width));
                    }
                    lines.push(String::new());
                    lines
                })
                .collect(),
        };
        let room = height.saturating_sub(2);
        self.offset = self.offset.min(content.len().saturating_sub(room));
        let mut lines = vec![plain_row(&title, width)];
        lines.extend(content.into_iter().skip(self.offset).take(room));
        lines.push(plain_row("↑↓ scroll · Esc Chat list", width));
        lines.truncate(height);
        format!("\x1b[?25l{}", lines.join("\r\n"))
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
        self.project_rows();
    }

    fn visible(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|row| !self.unread || row.unread)
    }

    fn confirm_read(&mut self, target: &ThreadTarget, page: &Page) {
        let Some(unread) = page.thread_unread_count else {
            return;
        };
        let origin = Some(target.source.destination());
        for message in &mut self.page.messages {
            if message.thread_id == target.id
                && message.storage_node() == origin
                && (unread == 0
                    || page
                        .messages
                        .iter()
                        .any(|seen| seen.is_read && seen.same_message(message)))
            {
                message.is_read = true;
            }
        }
        for summary in &mut self.page.topics {
            if summary.thread_id == target.id && summary.storage_node() == origin {
                summary.unread_count = Some(unread);
            }
        }
        self.project_rows();
    }

    fn project_rows(&mut self) {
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
                    target: message.source.clone().map(|source| ThreadTarget {
                        source,
                        id: topic.id.to_owned(),
                    }),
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
        let count = self.visible().count();
        self.selected = self.selected.min(count.saturating_sub(1));
        let mut visible: Vec<_> = self
            .visible()
            .enumerate()
            .map(|(index, row)| {
                let pointer = if index == self.selected { '›' } else { ' ' };
                let unread = if row.unread { '●' } else { ' ' };
                format!("{pointer}{unread} {}", row.text)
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
        self.offset = self.offset.min(self.selected);
        self.offset = self
            .offset
            .max(self.selected.saturating_sub(room.saturating_sub(1)));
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
            "Esc back · ↑↓ select · Enter open · u unread · r {reload}{older}"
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
