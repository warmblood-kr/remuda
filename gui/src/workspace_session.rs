//! Session identity and display rows for a workspace.

use serde::{Deserialize, Serialize};

/// The exact selected instance within this workspace, independent of its route.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Selection {
    pub(super) peer: Option<String>,
    pub(super) name: String,
    pub(super) instance: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Session {
    pub(super) name: String,
    pub(super) instance_id: Option<String>,
    pub(super) alive: bool,
    pub(super) unavailable: bool,
    #[serde(default)]
    pub(super) mouse_tracking: bool,
    #[serde(default)]
    pub(super) decoration: Option<SessionDecoration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) leader: Option<remuda_core::session::registry::TeamLeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) remote_leader: Option<remuda_core::session::registry::RemoteTeamLeader>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SessionDecoration {
    pub(super) glyph: String,
    pub(super) detail: String,
}

pub(super) fn session_team_decoration(
    team: &remuda_core::session::registry::SessionTeam,
) -> Option<SessionDecoration> {
    let detail = [team.agent_kind.as_deref(), team.model.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    (!detail.is_empty()).then(|| SessionDecoration {
        glyph: "●".into(),
        detail,
    })
}

pub(super) fn session_rows(
    rows: Vec<remuda_core::SessionSummary>,
    view: Option<remuda_core::workspace::session_view::SessionView>,
) -> Vec<Session> {
    let view = view.filter(|view| view.validate().is_ok());
    rows.into_iter()
        .map(|row| {
            let team = row.team.filter(|team| team.validate().is_ok());
            let decoration = row.instance_id.as_ref().and_then(|instance| {
                let entry = view
                    .as_ref()?
                    .entries()
                    .iter()
                    .find(|entry| entry.name == row.name && &entry.instance_id == instance)?;
                let line = entry.plain_line(0)?;
                let line = line.trim_start();
                let (glyph, name_and_detail) = ["🏇", "○", "●", "!"]
                    .into_iter()
                    .find_map(|glyph| {
                        line.strip_prefix(glyph).and_then(|rest| {
                            let rest = rest.trim_start();
                            rest.strip_prefix(&row.name)
                                .filter(|suffix| suffix.is_empty() || suffix.starts_with(' '))
                                .map(|_| (glyph, rest))
                        })
                    })
                    .unwrap_or(("●", line));
                let mut detail = name_and_detail
                    .strip_prefix(&row.name)?
                    .trim()
                    .trim_start_matches('·')
                    .trim()
                    .to_owned();
                for line in (1..entry.lines.len()).filter_map(|i| entry.plain_line(i)) {
                    if !line.trim().is_empty() {
                        if !detail.is_empty() {
                            detail.push_str(" · ");
                        }
                        detail.push_str(line.trim());
                    }
                }
                Some(SessionDecoration {
                    glyph: glyph.into(),
                    detail,
                })
            });
            let decoration = decoration
                .filter(|value| !value.detail.is_empty() || value.glyph != "●")
                .or_else(|| team.as_ref().and_then(session_team_decoration));
            let (leader, remote_leader) = team
                .map(|team| (team.leader, team.remote_leader))
                .unwrap_or_default();
            Session {
                name: row.name,
                instance_id: row.instance_id,
                alive: row.alive,
                unavailable: row.unavailable,
                mouse_tracking: row.mouse_tracking,
                decoration,
                leader,
                remote_leader,
            }
        })
        .collect()
}

pub(super) const SESSION_VIEW_WIDTH: u16 = remuda::net::join::CLIENT_SESSION_VIEW_WIDTH;
