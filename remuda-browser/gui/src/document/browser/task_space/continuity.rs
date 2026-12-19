use super::*;
use gpui_kit::base::input::InputState;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Continuity {
    warnings: Vec<String>,
    bindings: Vec<Binding>,
    team: Option<Team>,
    executions: Vec<Execution>,
    patterns: Vec<String>,
    guides: Vec<String>,
}
#[derive(Deserialize)]
struct Binding {
    role: String,
    summary: String,
    member: String,
}
#[derive(Default, Deserialize)]
struct Team {
    roles: Vec<Seat>,
    instructions: Option<String>,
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
    role: String,
    revision: String,
    approval: Option<String>,
    workspace: Workspace,
    last: Option<String>,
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
    &["Team version", "Product version"],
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
const RESUME: Operation = op("resume", "Resume", &[]);
const RETIRE: Operation = op("retire", "Close or archive", &[]);
const RESTORE: Operation = op("restore", "Restore worktree", &[]);

pub(crate) struct Editor {
    id: String,
    operation: Operation,
    inputs: Vec<gpui::Entity<InputState>>,
    args: Vec<String>,
}
impl Editor {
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
        if operation.fields.is_empty() {
            panel = panel.child(format!("Confirm {} for {}?", operation.label, self.args[0]));
        }
        for (name, input) in operation.fields.iter().zip(&self.inputs) {
            panel = panel
                .child(div().text_xs().child(*name))
                .child(crate::widgets::editing::text_field(input, false));
        }
        let inputs = self.inputs.clone();
        let args = self.args.clone();
        let id = self.id.clone();
        panel
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        action_button("task-confirm", "Confirm")
                            .disabled(drive.directory_pending())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let values = if inputs.is_empty() {
                                    args.clone()
                                } else {
                                    inputs
                                        .iter()
                                        .map(|input| input.read(cx).value().trim().to_owned())
                                        .collect()
                                };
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
            .into_any_element()
    }
}

impl Continuity {
    pub(super) fn render(
        &self,
        id: &str,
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
                .child(operation.label)
                .disabled(drive.directory_pending())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let inputs: Vec<_> = operation
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(i, label)| {
                            let input =
                                cx.new(|cx| InputState::new(window, cx).placeholder(*label));
                            if let Some(v) = values.get(i) {
                                input
                                    .update(cx, |state, cx| state.set_value(v.clone(), window, cx));
                            }
                            input
                        })
                        .collect();
                    if let Some(input) = inputs.first() {
                        input.read(cx).focus_handle(cx).focus(window, cx);
                    }
                    if let Some(d) = &mut this.drive {
                        d.task_editor = Some(Editor {
                            id: task.clone(),
                            operation,
                            inputs,
                            args: values.clone(),
                        });
                    }
                    cx.notify();
                }))
        };
        if let Some(editor) = drive.task_editor.as_ref().filter(|e| e.id == id) {
            panel = panel.child(editor.render(drive, cx));
        }
        if let Some(team) = &self.team {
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
            for seat in &team.roles {
                let mut row = div()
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
                if !self.patterns.is_empty() && !self.guides.is_empty() {
                    actions = actions.child(control(
                        APPLY,
                        vec![self.patterns[0].clone(), self.guides[0].clone()],
                        cx,
                    ));
                }
                panel = panel.child(actions);
            }
        }
        for binding in &self.bindings {
            panel = panel
                .child(format!("{} · {}", binding.role, binding.member))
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
            let args = vec![run.role.clone(), run.revision.clone()];
            if !open && !w.archived {
                row = row.child(control(RETIRE, args, cx));
            } else if open && w.archived {
                row = row.child(control(RESTORE, args, cx));
            } else if open {
                if let Some(approval) = &run.approval {
                    row = row.child(control(
                        RESUME,
                        vec![run.role.clone(), approval.clone()],
                        cx,
                    ));
                }
            }
            panel = panel.child(row);
        }
        panel.into_any_element()
    }
}
