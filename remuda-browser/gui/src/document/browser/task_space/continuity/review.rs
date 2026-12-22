//! Read-only views that lead to a single explicit choice.
use super::*;

impl Thread {
    pub(super) fn render(
        &self,
        mut panel: gpui::Div,
        open: bool,
        journal: Option<&Journal>,
        control: &mut impl FnMut(Operation, Vec<String>, &mut Context<Browser>) -> Button,
        cx: &mut Context<Browser>,
    ) -> gpui::Div {
        panel = panel.child(format!(
            "Assignment history · {} · Refresh to return",
            self.role
        ));
        for message in &self.messages {
            panel = panel
                .child(
                    message
                        .sender
                        .clone()
                        .unwrap_or_else(|| "Sender unknown".into()),
                )
                .child(message.text.clone());
            if message.truncated {
                panel = panel.child("Excerpt only · open Inbox for the full message.");
            }
            if let (true, Some(source), Some(journal)) = (open, &message.source, journal) {
                panel = panel.child(control(CHOOSE, journal.mail_choice(&self.role, source), cx));
            }
        }
        if let Some(cursor) = &self.older {
            panel = panel.child(control(
                op("thread", "Earlier messages", &[]),
                vec![self.role.clone(), cursor.clone()],
                cx,
            ));
        }

        panel
    }
}
impl Proposal {
    pub(super) fn render(
        &self,
        mut panel: gpui::Div,
        control: &mut impl FnMut(Operation, Vec<String>, &mut Context<Browser>) -> Button,
        cx: &mut Context<Browser>,
    ) -> gpui::Div {
        let team = &self.team;
        let pattern = team.pattern.clone().unwrap_or_default();
        let guide = team.guide.clone().unwrap_or_else(|| "-".into());
        panel = panel
            .child("Review for future launches · existing sessions and folders stay in place")
            .child(format!("Team · {pattern} / Product · {guide}"));
        if let Some(text) = &team.instructions {
            panel = panel.child(text.clone());
        }
        for (_, seat) in team.hierarchy() {
            panel = panel
                .child(format!(
                    "{} · {} / {} · ↑ {} · ↔ {} · skill {}",
                    seat.role,
                    seat.kind,
                    seat.model,
                    seat.report,
                    seat.peers,
                    seat.skill.as_deref().unwrap_or("none")
                ))
                .child(seat.prompt.clone());
        }
        panel = panel
            .child(control(
                op("apply", "Use reviewed settings", &[]),
                vec![pattern, guide, self.token.clone()],
                cx,
            ))
            .child("Refresh to discard this preview. No sessions have been started.");

        panel
    }
}

#[test]
fn planning_a_team_does_not_replace_the_current_roles() {
    let c:Continuity=serde_json::from_value(serde_json::json!({
        "team":{"roles":[]},
        "proposal":{"token":"snapshot","team":{"pattern":"local:method","guide":"product","instructions":"Use KST",
        "roles":[{"role":"assistant","kind":"codex","model":"default","report":"-","peers":"-","prompt":"Draft"}]}}
    })).unwrap();
    assert!(c.team.unwrap().roles.is_empty());
    let p = c.proposal.unwrap();
    assert_eq!(p.team.hierarchy()[0].1.role, "assistant");
    assert_eq!(p.team.instructions.as_deref(), Some("Use KST"));
}

#[test]
fn inbox_choice_carries_source_and_prior_without_forwarding_the_thread() {
    let c:Continuity=serde_json::from_value(serde_json::json!({
        "conversation":{"role":"assistant","messages":[{"source":"mail","text":"Friday","original":false}],"older":"42"},
        "journal":{"ticket":"ticket","entries":[],"decisions":[{"ticket":"old","entry":"note","reason":"private","body":"text"}]}
    })).unwrap();
    let thread = c.conversation.unwrap();
    assert_eq!(thread.older.as_deref(), Some("42"));
    assert_eq!(
        c.journal
            .unwrap()
            .mail_choice(&thread.role, thread.messages[0].source.as_ref().unwrap()),
        ["", "ticket", "assistant", "mail", "old"]
    );
}
