//! Host-side input contract and shared framing re-exports.

pub(crate) use remuda_core::host_wire::{
    read_bootstrap, read_frame, write_frame, Hello, MAX_FRAME, MAX_HELLO,
};
#[cfg(unix)]
pub(crate) use remuda_core::host_wire::{write_bootstrap, MAGIC, MAJOR};
use serde::{Deserialize, Serialize};

pub(crate) const MAX_INPUT: usize = 8192;
pub(crate) const MAX_STEPS: usize = 64;
pub(crate) const MAX_PAUSE_MS: u64 = remuda_core::Session::MAX_TOTAL_PAUSE.as_millis() as u64;

/// An entire logical act, retained through all its pauses and delayed work.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", deny_unknown_fields)]
pub(crate) enum InputAct {
    Bytes(Vec<u8>),
    SendLine(String),
    InputText(String),
    TypeText { text: String, settle_ms: u64 },
    Submit(String),
    Clear(Vec<u8>),
    Feed(Vec<Step>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", deny_unknown_fields)]
pub(crate) enum Step {
    Bytes(Vec<u8>),
    Pause(u64),
}

impl InputAct {
    /// Hash the typed, normalized act, not attacker-selected digest bytes.
    pub fn digest(&self) -> Result<[u8; 32], &'static str> {
        use sha2::{Digest, Sha256};
        self.validate()?;
        let encoded = serde_json::to_vec(self).map_err(|_| "input serialization failed")?;
        Ok(Sha256::digest(encoded).into())
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        let (bytes, pause) = match self {
            Self::Bytes(b) | Self::Clear(b) => (b.len(), 0),
            Self::SendLine(s) | Self::InputText(s) | Self::Submit(s) => (s.len(), 0),
            Self::TypeText { text, settle_ms } => (text.len(), *settle_ms),
            Self::Feed(steps) => {
                if steps.is_empty() || steps.len() > MAX_STEPS {
                    return Err("invalid input step count");
                }
                steps
                    .iter()
                    .try_fold((0_usize, 0_u64), |(bytes, pause), step| {
                        let next = match step {
                            Step::Bytes(b) => (bytes.checked_add(b.len()), Some(pause)),
                            Step::Pause(ms) => (Some(bytes), pause.checked_add(*ms)),
                        };
                        Ok::<_, &'static str>((
                            next.0.ok_or("input length overflow")?,
                            next.1.ok_or("pause overflow")?,
                        ))
                    })?
            }
        };
        if bytes > MAX_INPUT || pause > MAX_PAUSE_MS {
            return Err("input act limit exceeded");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_act_limits_and_digest_identity() {
        assert_ne!(
            InputAct::Bytes(b"x".to_vec()).digest().unwrap(),
            InputAct::Clear(b"x".to_vec()).digest().unwrap()
        );
        assert_eq!(
            InputAct::SendLine("hello".into()).digest().unwrap(),
            InputAct::SendLine("hello".into()).digest().unwrap()
        );
        assert!(InputAct::Feed(vec![
            Step::Bytes(vec![0; MAX_INPUT]),
            Step::Pause(MAX_PAUSE_MS)
        ])
        .validate()
        .is_ok());
        assert!(InputAct::TypeText {
            text: "x".into(),
            settle_ms: MAX_PAUSE_MS + 1
        }
        .validate()
        .is_err());
        assert!(InputAct::Bytes(vec![0; MAX_INPUT + 1]).validate().is_err());
        assert!(
            InputAct::Feed(vec![Step::Pause(MAX_PAUSE_MS), Step::Pause(1)])
                .validate()
                .is_err()
        );
        assert!(InputAct::Feed(vec![Step::Pause(u64::MAX), Step::Pause(1)])
            .validate()
            .is_err());
    }
}
