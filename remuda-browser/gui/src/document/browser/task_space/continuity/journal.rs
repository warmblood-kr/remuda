//! Task journal and the review choices presented to the operator.
use super::*;

#[derive(Deserialize)]
pub(super) struct Journal {
    pub(super) older: Option<String>,
    pub(super) before: Option<String>,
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target<'a> {
    Queue(&'a str),
    Invite(&'a str, &'a str),
}

// Keep team order for offline roles, then execution order for live runs.
fn targets(task: &Continuity) -> Vec<Target<'_>> {
    let offline = task
        .team
        .iter()
        .flat_map(|team| &team.roles)
        .filter(|seat| {
            !task
                .executions
                .iter()
                .any(|e| e.role == seat.role && e.run.is_some())
        })
        .map(|seat| Target::Queue(&seat.role));
    let live = task
        .executions
        .iter()
        .filter_map(|e| Some(Target::Invite(&e.role, e.run.as_deref()?)));
    offline.chain(live).collect()
}

impl Entry {
    fn allows(&self, open: bool, target: Target<'_>) -> bool {
        if !open {
            return false;
        }
        match (&self.review, target) {
            (None, _) => true,
            (Some(_), Target::Queue(_)) => false,
            (Some(review), Target::Invite(role, run)) => {
                review.answer.is_empty() && review.role == role && review.run != run
            }
        }
    }
}

impl Journal {
    pub(super) fn body(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.entry == key)
            .map(|e| e.body.as_str())
    }

    pub(super) fn render(
        &self,
        mut panel: gpui::Div,
        task: &Continuity,
        open: bool,
        control: &mut impl FnMut(Operation, Vec<String>, &mut Context<Browser>) -> Button,
        cx: &mut Context<Browser>,
    ) -> gpui::Div {
        let running = task
            .executions
            .iter()
            .filter(|e| e.instance.is_some())
            .count();
        panel = panel.child(format!("{} unanswered · {running} active", self.pending));
        if open && (running > 0 || self.pending > 0) {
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
                vec![String::new(), self.ticket.clone()],
                cx,
            ));
        }
        let targets = targets(task);
        for item in &self.entries {
            let status = match &item.review {
                None => "Private".to_owned(),
                Some(r) => {
                    let active = task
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

            for &target in &targets {
                if !item.allows(open, target) {
                    continue;
                }
                let (role, operation, args) = match target {
                    Target::Queue(role) => (role, QUEUE, vec![item.entry.clone(), role.into()]),
                    Target::Invite(role, run) => (
                        role,
                        INVITE,
                        vec![item.entry.clone(), role.into(), run.into()],
                    ),
                };
                panel = panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(role.to_owned())
                        .child(control(operation, args, cx)),
                );
            }
        }
        panel
    }
}

#[test]
fn reviews_follow_the_original_role_and_never_reinvite_the_same_run() {
    let mut item = Entry {
        entry: "note".into(),
        body: "question".into(),
        review: None,
    };
    let offline = Target::Queue("dev");
    let next = Target::Invite("dev", "new");
    assert!(item.allows(true, offline));
    assert!(item.allows(true, next));
    assert!(!item.allows(false, next));
    item.review = Some(Review {
        role: "dev".into(),
        run: "old".into(),
        answer: String::new(),
        invitation: "sent".into(),
        accepted: 1,
    });
    assert!(!item.allows(true, offline));
    assert!(!item.allows(true, Target::Invite("dev", "old")));
    assert!(!item.allows(true, Target::Invite("lead", "new")));
    assert!(item.allows(true, next));
    item.review.as_mut().unwrap().answer = "done".into();
    assert!(!item.allows(true, next));
}

#[test]
fn offline_roles_precede_invitations_without_duplicating_live_roles() {
    let task: Continuity = serde_json::from_str(r#"{
        "team":{"roles":[
            {"role":"dev","kind":"codex","model":"default","report":"-","peers":"-","prompt":"Build"},
            {"role":"lead","kind":"codex","model":"default","report":"-","peers":"-","prompt":"Plan"}
        ]},
        "executions":[{"role":"dev","run":"current","revision":"r",
            "workspace":{"kind":"codex","model":"default","dir":"project","branch":"","head":""}}]
    }"#).unwrap();
    assert_eq!(
        targets(&task),
        [Target::Queue("lead"), Target::Invite("dev", "current")]
    );
}
