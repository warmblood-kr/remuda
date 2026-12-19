//! Operator operations on a managed agent with a replaceable execution.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub name: String,
    pub id: String,
    pub instance_id: String,
}

impl Target {
    pub fn is_exact(&self) -> bool {
        [(&self.name, 64), (&self.id, 256), (&self.instance_id, 256)]
            .into_iter()
            .all(|(value, limit)| {
                !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
            })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    List,
    Stop {
        name: String,
        instance_id: String,
        confirmed: bool,
    },
    Resume {
        target: Target,
    },
}

impl Operation {
    pub fn permitted_shape(&self) -> bool {
        match self {
            Self::List => true,
            Self::Stop {
                name,
                instance_id,
                confirmed,
            } => {
                *confirmed
                    && !name.is_empty()
                    && name.len() <= 64
                    && !instance_id.is_empty()
                    && instance_id.len() <= 256
            }
            Self::Resume { target } => target.is_exact(),
        }
    }

    pub fn mutates(&self) -> bool {
        !matches!(self, Self::List)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Stopping,
    Stopped,
    Starting,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub name: String,
    pub id: String,
    pub instance_id: String,
    pub phase: Phase,
    pub replacement: Option<String>,
}
