use super::*;
use gpui_kit::base::input::InputState;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Continuity {
    role_folders: bool,
    journal: Option<Journal>,
    warnings: Vec<String>,
    pub(super) copies: Vec<String>,
    bindings: Vec<Binding>,
    team: Option<Team>,
    executions: Vec<Execution>,
    patterns: Vec<String>,
    guides: Vec<String>,
}
#[derive(Deserialize)]
struct Journal {
    older: Option<String>,
    before: Option<String>,
    #[serde(default)]
    pending: usize,
    ticket: String,
    entries: Vec<Entry>,
}
#[derive(Deserialize)]
struct Entry {
    review: Option<Review>,
    entry: String,
    body: String,
}
#[derive(Deserialize)]
struct Review {
    run: String,
    role: String,
    invitation: String,
    accepted: i64,
    answer: String,
}
impl Review {
    fn status(&self, active: bool) -> &str {
        if !self.answer.is_empty() {
            return "Answered";
        }
        if self.run.is_empty() {
            return "Private · awaiting assignment";
        }
        if !active {
            return "Execution ended · choose a replacement";
        }
        if self.accepted == 1 {
            return "Accepted · awaiting reply";
        }
        if self.invitation.is_empty() {
            return "Delivery unknown · check Inbox";
        }
        "Invitation queued · waiting for acceptance"
    }
}
#[derive(Deserialize)]
struct Binding {
    role: String,
    summary: String,
    member: String,
    conversation: Option<Conversation>,
}
#[derive(Deserialize)]
struct Conversation {
    text: String,
    original: bool,
}
#[derive(Default, Deserialize)]
struct Team {
    roles: Vec<Seat>,
    instructions: Option<String>,
    pattern_hash: Option<String>,
    guide_hash: Option<String>,
    pattern: Option<String>,
    guide: Option<String>,
}
#[derive(Deserialize)]
struct Seat {
    role: String,
    kind: String,
    model: String,
    report: String,
    peers: String,
    prompt: String,
}
#[derive(Deserialize)]
struct Execution {
    run: Option<String>,
    role: String,
    revision: String,
    approval: Option<String>,
    workspace: Workspace,
    last: Option<String>,
    instance: Option<String>,
    attempt: Option<String>,
    executor: Option<String>,
    status: Option<String>,
}
#[derive(Deserialize)]
struct Workspace {
    kind: String,
    model: String,
    dir: String,
    branch: String,
    head: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    folder: bool,
    #[serde(default)]
    owned: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Operation {
    pub(super) verb: &'static str,
    label: &'static str,
    fields: &'static [&'static str],
}
const fn op(verb: &'static str, label: &'static str, fields: &'static [&'static str]) -> Operation {
    Operation {
        verb,
        label,
        fields,
    }
}
const QUEUE: Operation = op("queue", "Save for review", &[]);
const INVITE: Operation = op("invite", "Request review", &[]);
const RECORD: Operation = op(
    "record",
    "Add private note",
    &["Only on this node · not sent to agents"],
);
const SEAT: Operation = op(
    "seat",
    "Edit role",
    &[
        "Role",
        "Agent",
        "Model",
        "Reports to",
        "Collaborators (comma separated)",
        "Role prompt",
    ],
);
const FOLDER: Operation = op(
    "folder",
    "Choose local folder",
    &["Existing folder outside Git"],
);
const PREPARE: Operation = op(
    "prepare",
    "Use workspace",
    &["Role", "Git worktree root", "Agent", "Model"],
);
const ISOLATE: Operation = op("isolate", "New worktree", PREPARE.fields);
const NOTE: Operation = op(
    "note",
    "Share summary",
    &["Linked role", "Decision", "Next action"],
);
const LINK: Operation = op(
    "link",
    "Link assignment",
    &["Role", "Original assignment message ID"],
);
const APPLY: Operation = op(
    "apply",
    "Apply versions",
    &["Team version", "Product version (- for none)"],
);
const PATTERN: Operation = op("pattern", "Publish team", &["Team name on shared Drive"]);
const GUIDE: Operation = op(
    "guide",
    "Publish guide",
    &["Product name on shared Drive", "Shared instructions"],
);
const OFFER: Operation = op(
    "offer",
    "Offer role",
    &[
        "Linked role",
        "Recipient session",
        "Session instance",
        "Request ID",
        "Approved brief",
    ],
);
const START: Operation = op(
    "start",
    "Start work here",
    &[
        "Local folder (full path)",
        "Agent · codex, claude or opencode",
        "Request · sent privately to the assistant",
    ],
);
const RECONCILE: Operation = op("reconcile", "Check interrupted start", &[]);
const RESUME: Operation = op("resume", "Continue", &[]);
const RETIRE: Operation = op("retire", "Close or archive", &[]);
const RESTORE: Operation = op("restore", "Restore worktree", &[]);

pub(crate) struct Editor {
    id: String,
    operation: Operation,
    inputs: Vec<gpui::Entity<InputState>>,
    args: Vec<String>,
}
fn edge_choice(multiple: bool, current: &str, name: &str) -> String {
    if !multiple || name == "-" {
        return name.into();
    }
    let mut roles: Vec<_> = current
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty() && *r != "-")
        .collect();
    if roles.contains(&name) {
        roles.retain(|r| *r != name);
    } else {
        roles.push(name);
    }
    if roles.is_empty() {
        "-".into()
    } else {
        roles.join(",")
    }
}

impl Team {
    fn hierarchy(&self) -> Vec<(usize, &Seat)> {
        let mut result = Vec::new();
        let mut stack: Vec<_> = self
            .roles
            .iter()
            .rev()
            .filter(|s| s.report == "-")
            .map(|s| (0, s))
            .collect();
        while let Some((depth, seat)) = stack.pop() {
            if result.len() >= self.roles.len() {
                break;
            }
            result.push((depth, seat));
            stack.extend(
                self.roles
                    .iter()
                    .rev()
                    .filter(|s| s.report == seat.role)
                    .map(|s| (depth + 1, s)),
            );
        }
        if result.len() != self.roles.len() {
            return self.roles.iter().map(|s| (0, s)).collect();
        }
        result
    }
}

impl Editor {
    fn new(
        id: String,
        operation: Operation,
        values: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Browser>,
    ) -> Self {
        let inputs: Vec<_> = operation
            .fields
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(*label));
                if let Some(v) = values.get(i) {
                    input.update(cx, |state, cx| state.set_value(v.clone(), window, cx));
                }
                input
            })
            .collect();
        if let Some(input) = inputs.first() {
            input.read(cx).focus_handle(cx).focus(window, cx);
        }
        Self {
            id,
            operation,
            inputs,
            args: values,
        }
    }

    fn render(&self, drive: &Drive, cx: &mut Context<Browser>) -> AnyElement {
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_1()
            .border_color(rgb(theme().muted));
        let operation = self.operation;
        panel = panel.child(operation.label);
        if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
            if let Some(run) = continuity
                .executions
                .iter()
                .find(|r| operation.fields.is_empty() && Some(&r.role) == self.args.first())
            {
                panel = panel.child(format!(
                    "{} · {} / {} · {} · {}",
                    run.role,
                    run.workspace.kind,
                    run.workspace.model,
                    run.workspace.dir,
                    run.workspace.head
                ));
                if let Some(team) = &continuity.team {
                    if let Some(seat) = team.roles.iter().find(|s| s.role == run.role) {
                        panel = panel.child(seat.prompt.clone());
                    }
                    if let Some(g) = &team.instructions {
                        panel = panel.child(g.clone());
                    }
                }
                if let Some(b) = continuity.bindings.iter().find(|b| b.role == run.role) {
                    panel = panel.child(b.summary.clone());
                }
            }
        }
        if operation.verb == "queue" {
            panel = panel.child(format!(
                "Keep this note private until you invite a specific {} execution.",
                self.args[1]
            ));
        }
        if operation.verb == "invite" {
            if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                if let Some(entry) = continuity
                    .journal
                    .as_ref()
                    .and_then(|j| j.entries.iter().find(|e| e.entry == self.args[0]))
                {
                    panel = panel
                        .child(format!(
                            "Share only this note with {} after acceptance?",
                            self.args[1]
                        ))
                        .child(entry.body.clone());
                }
            }
        }
        if operation.verb == "folder" {
            panel=panel.child(format!("Prepare a separate folder for {}. The agent will have access to this folder. Existing files stay in place. This does not start a session.", self.args[1]));
        }
        if operation.verb == "start" {
            panel = panel.child(
                "Confirm the folder and request before starting. Only choose a folder you trust.",
            );
        }
        if operation.fields.is_empty() && operation.verb != "invite" {
            panel = panel.child(format!("Confirm {} for {}?", operation.label, self.args[0]));
        }
        for (index, (name, input)) in operation.fields.iter().zip(&self.inputs).enumerate() {
            panel = panel.child(div().text_xs().child(*name)).child(
                div()
                    .flex_none()
                    .h(px(36.))
                    .child(crate::widgets::editing::text_field(input, false)),
            );
            if matches!(operation.verb, "start" | "folder") && index == 0 {
                let field = input.clone();
                panel = panel.child(action_button("task-folder", "Choose folder…").on_click(
                    cx.listener(move |_, _, window, cx| {
                        let field = field.clone();
                        let picked = cx.prompt_for_paths(PathPromptOptions {
                            files: false,
                            directories: true,
                            multiple: false,
                            prompt: Some("Choose a trusted folder".into()),
                        });
                        cx.spawn_in(window, async move |view, cx| {
                            let Ok(Ok(Some(paths))) = picked.await else {
                                return;
                            };
                            let Some(path) = paths.first().and_then(|p| p.to_str()) else {
                                return;
                            };
                            let _ = view.update_in(cx, |_, window, cx| {
                                field.update(cx, |state, cx| {
                                    state.set_value(path.to_owned(), window, cx)
                                });
                            });
                        })
                        .detach();
                    }),
                ));
            }
            if operation.verb == "seat" && matches!(index, 3 | 4) {
                if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                    let mut edges = div().flex().flex_wrap().gap_1();
                    let names = continuity
                        .team
                        .iter()
                        .flat_map(|t| &t.roles)
                        .map(|s| s.role.as_str());
                    for (i, name) in std::iter::once("-").chain(names).enumerate() {
                        if name == self.inputs[0].read(cx).value().as_ref() {
                            continue;
                        }
                        let field = input.clone();
                        let role = name.to_owned();
                        edges = edges.child(
                            styled_action_button(Button::new(("edge", index * 32 + i)))
                                .child(role.clone())
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    let value =
                                        edge_choice(index == 4, &field.read(cx).value(), &role);
                                    field.update(cx, |s, cx| s.set_value(value, window, cx));
                                })),
                        );
                    }
                    panel = panel.child(edges);
                }
            }
            if operation.verb == "apply" {
                if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                    let keys = if index == 0 {
                        &continuity.patterns
                    } else {
                        &continuity.guides
                    };
                    let mut choices = div().flex().flex_wrap().gap_1();
                    for (i, key) in keys.iter().enumerate() {
                        let input = input.clone();
                        let value = key.clone();
                        choices = choices.child(
                            styled_action_button(Button::new(("version", index * 20 + i)))
                                .child(key.clone())
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    input
                                        .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                                })),
                        );
                    }
                    panel = panel.child(choices);
                }
            }
        }
        let inputs = self.inputs.clone();
        let args = self.args.clone();
        let id = self.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        action_button("task-confirm", "Confirm")
                            .disabled(drive.directory_pending())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut values: Vec<String> = if inputs.is_empty() {
                                    args.clone()
                                } else {
                                    inputs
                                        .iter()
                                        .map(|input| input.read(cx).value().trim().to_owned())
                                        .collect()
                                };
                                if matches!(operation.verb, "record" | "folder") {
                                    values.insert(0, args[1].clone());
                                }
                                if let Some(d) = &mut this.drive {
                                    d.send(DriveAction::Tasks(Action::Change(
                                        id.clone(),
                                        operation,
                                        values,
                                    )));
                                }
                                cx.notify();
                            })),
                    )
                    .child(action_button("task-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(d) = &mut this.drive {
                                d.task_editor = None;
                            }
                            cx.notify();
                        },
                    ))),
            )
            .child(panel)
            .into_any_element()
    }
}

impl Continuity {
    fn solo(&self) -> bool {
        self.team.as_ref().is_some_and(|team| team.roles.is_empty())
            && self.bindings.iter().all(|b| b.role == "assistant")
            && self.executions.iter().all(|e| e.role == "assistant")
    }

    fn can_prepare_folder(&self, role: &str) -> bool {
        self.role_folders
            && self.executions.iter().filter(|e| e.role == role).all(|e| {
                e.workspace.folder && e.status.as_deref() == Some("inactive") && e.attempt.is_none()
            })
    }

    pub(super) fn cursors(&self) -> (Option<&str>, Option<&str>) {
        self.journal
            .as_ref()
            .map(|j| (j.before.as_deref(), j.older.as_deref()))
            .unwrap_or_default()
    }

    pub(super) fn target(&self, role: &str) -> Option<(String, String)> {
        let run = self
            .executions
            .iter()
            .find(|r| r.role == role && r.status.as_deref() == Some("running"))?;
        Some((run.last.clone()?, run.instance.clone()?))
    }

    pub(super) fn render(
        &self,
        id: &str,
        title: &str,
        open: bool,
        drive: &Drive,
        cx: &mut Context<Browser>,
    ) -> AnyElement {
        let mut panel = div().flex().flex_col().gap_2().py_2();
        for warning in &self.warnings {
            panel = panel.child(div().text_color(rgb(0xeab96d)).child(warning.clone()));
        }
        let mut count = 0usize;
        let mut control = |operation: Operation, values: Vec<String>, cx: &mut Context<Browser>| {
            let task = id.to_owned();
            count += 1;
            styled_action_button(Button::new(("task-control", count)))
                .debug_selector(move || format!("task-{}-{count}", operation.verb))
                .child(operation.label)
                .disabled(drive.directory_pending())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(d) = &mut this.drive {
                        d.task_editor = Some(Editor::new(
                            task.clone(),
                            operation,
                            values.clone(),
                            window,
                            cx,
                        ));
                    }
                    cx.notify();
                }))
        };
        if let Some(editor) = drive.task_editor.as_ref().filter(|e| e.id == id) {
            return panel.child(editor.render(drive, cx)).into_any_element();
        }
        if let Some(journal) = &self.journal {
            let running = self
                .executions
                .iter()
                .filter(|e| e.instance.is_some())
                .count();
            panel = panel.child(format!("{} unanswered · {running} active", journal.pending));
            if open && (running > 0 || journal.pending > 0) {
                panel = panel.child(
                    "Completion pauses reviews. Review each session separately before closing it.",
                );
            }
            if !open {
                panel = panel.child("Reopening keeps your notes and does not start agents.");
            }
            if open {
                panel = panel.child(control(
                    RECORD,
                    vec![String::new(), journal.ticket.clone()],
                    cx,
                ));
            }
            for item in &journal.entries {
                let status = match &item.review {
                    None => "Private".to_owned(),
                    Some(r) => {
                        let active = self
                            .executions
                            .iter()
                            .any(|e| e.run.as_ref() == Some(&r.run));
                        format!("{} · {}", r.role, r.status(active))
                    }
                };
                panel = panel
                    .child(div().text_xs().child(format!("{status} · {}", item.entry)))
                    .child(item.body.clone());
                if let Some(review) = &item.review {
                    if !review.answer.is_empty() {
                        panel = panel.child(format!("{} replied · {}", review.role, review.answer));
                        continue;
                    }
                }
                if !open {
                    continue;
                }
                if item.review.is_none() {
                    for seat in self.team.iter().flat_map(|t| &t.roles) {
                        if !self
                            .executions
                            .iter()
                            .any(|e| e.role == seat.role && e.run.is_some())
                        {
                            panel = panel.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(seat.role.clone())
                                    .child(control(
                                        QUEUE,
                                        vec![item.entry.clone(), seat.role.clone()],
                                        cx,
                                    )),
                            );
                        }
                    }
                }
                for execution in &self.executions {
                    let Some(run) = &execution.run else { continue };
                    if item
                        .review
                        .as_ref()
                        .is_some_and(|r| r.role != execution.role || r.run == *run)
                    {
                        continue;
                    }
                    panel = panel.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(execution.role.clone())
                            .child(control(
                                INVITE,
                                vec![item.entry.clone(), execution.role.clone(), run.clone()],
                                cx,
                            )),
                    );
                }
            }
        }
        let solo = self.solo();
        if open && solo && self.executions.is_empty() && self.bindings.is_empty() {
            panel = panel.child(control(
                START,
                vec![String::new(), "codex".into(), title.into()],
                cx,
            ));
        }
        let expanded = drive.team_options_for.as_deref() == Some(id);
        if solo && open {
            let task = id.to_owned();
            let label = if expanded {
                "Hide team options"
            } else {
                "Team options"
            };
            panel = panel.child(
                action_button("task-team-options", label)
                    .disabled(drive.directory_pending())
                    .on_click(cx.listener(move |browser, _, _, cx| {
                        if let Some(drive) = &mut browser.drive {
                            drive.team_options_for = (!expanded).then(|| task.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        if let Some(team) = self.team.as_ref().filter(|_| !solo || expanded) {
            if open {
                let defaults = vec![
                    String::new(),
                    "codex".into(),
                    "default".into(),
                    "-".into(),
                    "-".into(),
                ];
                panel = panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(control(SEAT, defaults, cx))
                        .child(control(LINK, vec![], cx))
                        .child(control(OFFER, vec![], cx))
                        .child(control(NOTE, vec![], cx)),
                );
            }
            if let Some(guide) = &team.instructions {
                panel = panel
                    .child(format!(
                        "{} · {}",
                        team.pattern.as_deref().unwrap_or("Custom team"),
                        team.guide.as_deref().unwrap_or("Project")
                    ))
                    .child(guide.clone());
            }
            if let (Some(pattern), Some(guide)) = (&team.pattern_hash, &team.guide_hash) {
                panel = panel.child(div().text_xs().child(format!(
                    "Saved versions · team {:.10} · project {:.10}",
                    pattern, guide
                )));
            }
            if !team.roles.is_empty() {
                panel = panel.child("↑ Reports to     ↔ Collaborates with");
            }
            for (depth, seat) in team.hierarchy() {
                let mut row = div()
                    .ml(px(10.0 * depth.min(5) as f32))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(theme().muted))
                    .child(format!(
                        "{}   ·   {} / {}",
                        seat.role, seat.kind, seat.model
                    ))
                    .child(format!(
                        "↑ {}     ↔ {}",
                        if seat.report == "-" {
                            "Butler"
                        } else {
                            &seat.report
                        },
                        seat.peers
                    ))
                    .child(seat.prompt.clone());
                if open {
                    let values = vec![
                        seat.role.clone(),
                        seat.kind.clone(),
                        seat.model.clone(),
                        seat.report.clone(),
                        seat.peers.clone(),
                        seat.prompt.clone(),
                    ];
                    let dir = vec![
                        seat.role.clone(),
                        String::new(),
                        seat.kind.clone(),
                        seat.model.clone(),
                    ];
                    if self.can_prepare_folder(&seat.role) {
                        row =
                            row.child(control(FOLDER, vec![String::new(), seat.role.clone()], cx));
                    }
                    row = row.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(control(SEAT, values, cx))
                            .child(control(PREPARE, dir.clone(), cx))
                            .child(control(ISOLATE, dir, cx)),
                    );
                }
                panel = panel.child(row);
            }
            if open {
                let mut actions = div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(control(PATTERN, vec![], cx))
                    .child(control(GUIDE, vec![], cx));
                if !self.patterns.is_empty() && (!self.guides.is_empty() || self.journal.is_some())
                {
                    actions = actions.child(control(
                        APPLY,
                        vec![
                            self.patterns[0].clone(),
                            self.guides.first().cloned().unwrap_or_else(|| "-".into()),
                        ],
                        cx,
                    ));
                }
                panel = panel.child(actions);
            }
        }
        for binding in &self.bindings {
            if let Some(message) = &binding.conversation {
                panel = panel
                    .child(if message.original {
                        "Original request"
                    } else {
                        "Latest message"
                    })
                    .child(message.text.clone());
            }
            panel = panel
                .child(format!("{} · assigned to {}", binding.role, binding.member))
                .child(binding.summary.clone());
        }
        for run in &self.executions {
            let w = &run.workspace;
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .py_2()
                .child(format!("{} · {} / {}", run.role, w.kind, w.model))
                .child(w.dir.clone())
                .child(format!("{} · {}", w.branch, w.head));
            if let Some(alias) = &run.last {
                row = row.child(format!(
                    "{} · {}",
                    alias,
                    run.status.as_deref().unwrap_or("Check status")
                ));
            }
            if let Some(member) = &run.executor {
                row = row.child(format!("Running as {member}"));
            }
            let args = vec![run.role.clone(), run.revision.clone()];
            if !open && !w.archived && self.warnings.is_empty() {
                row = row.child(if w.owned {
                    "Only a clean, dedicated worktree can be archived."
                } else {
                    "The folder and its files will stay in place."
                });
                row = row.child(control(RETIRE, args, cx));
            } else if let (true, Some(attempt)) = (open, &run.attempt) {
                row=row.child("Check whether the previous launch is still live. This does not start another session.")
                    .child(control(RECONCILE,vec![run.role.clone(),attempt.clone()],cx));
            } else if open && w.archived {
                row = row.child(control(RESTORE, args, cx));
            } else if let (true, Some(approval)) = (open, &run.approval) {
                row = row.child(control(
                    RESUME,
                    vec![run.role.clone(), approval.clone()],
                    cx,
                ));
            }
            panel = panel.child(row);
        }
        panel.into_any_element()
    }
}

#[test]
fn continuing_requires_the_matching_live_execution() {
    let page:Page=serde_json::from_str(r#"{"id":"a","title":"Setup","state":"open","roles":[],"files":[],
        "executions":[{"role":"assistant","revision":"r","workspace":{"dir":"/work","kind":"codex","model":"default","branch":"","head":""},
        "status":"running","last":"task-alias","instance":"new"}]}"#).unwrap();
    let change = |id: &str, op, role: &str| Action::Change(id.into(), op, vec![role.into()]);
    assert_eq!(
        change("a", START, "").target(&page),
        Some(("task-alias".into(), "new".into()))
    );
    assert!(change("b", RESUME, "assistant").target(&page).is_none());
    assert!(change("a", RESUME, "other").target(&page).is_none());
    assert!(change("a", NOTE, "assistant").target(&page).is_none());
}

#[test]
fn collaboration_toggles_without_altering_the_manager() {
    assert_eq!(edge_choice(false, "dev", "lead"), "lead");
    assert_eq!(edge_choice(true, "dev", "lead"), "dev,lead");
    assert_eq!(edge_choice(true, "dev,lead", "dev"), "lead");
    assert_eq!(edge_choice(true, "lead", "lead"), "-");
}

#[test]
fn ordinary_folders_require_capability_and_preserve_git_workspaces() {
    assert!(!Continuity::default().can_prepare_folder("review"));
    let state:Continuity=serde_json::from_str(r#"{"role_folders":true,"executions":[
        {"role":"dev","revision":"1","status":"inactive","workspace":{"kind":"codex","dir":"repo","head":"abc","branch":"main","model":"default"}},
        {"role":"lead","revision":"2","status":"running","workspace":{"kind":"codex","dir":"docs","head":"local","branch":"folder","model":"default","folder":true}}
    ]}"#).unwrap();
    assert!(!state.can_prepare_folder("dev"));
    assert!(!state.can_prepare_folder("lead"));
    assert!(state.can_prepare_folder("review"));
}

#[test]
fn team_with_roles_stays_visible_before_any_agent_starts() {
    let task: Continuity = serde_json::from_str(
        r#"{"team":{"roles":[{
        "role":"reviewer","kind":"codex","model":"default",
        "report":"-","peers":"-","prompt":"Review"
    }]}}"#,
    )
    .unwrap();
    assert!(!task.solo());
}
