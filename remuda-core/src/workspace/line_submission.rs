//! Confirmation of the active composer draft, independent of view and connector.

/// A composed line was declined before the terminal write began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineRejection {
    Busy,
    RateLimited,
}

/// Evidence about one submitted line after the connector completes its attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineOutcome {
    /// The session accepted and acknowledged the terminal write.
    Written,
    /// Every attempt was ruled out before any terminal bytes were written.
    Refused(LineRejection),
    Unconfirmed,
}

impl LineOutcome {
    pub fn failure_notice(self) -> Option<&'static str> {
        match self {
            Self::Written => None,
            Self::Refused(LineRejection::Busy) => Some("Line was not sent · session input busy"),
            Self::Refused(LineRejection::RateLimited) => {
                Some("Line was not sent · input rate limited")
            }
            Self::Unconfirmed => {
                Some("Input outcome unconfirmed · check the terminal before retrying")
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LineSubmission {
    #[default]
    Ready,
    Pending(Vec<u8>),
    Unconfirmed,
}

impl LineSubmission {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub fn queued(&mut self, bytes: Vec<u8>) {
        *self = Self::Pending(bytes);
    }

    /// Return exactly the confirmed bytes, if this submission was still pending.
    pub fn settle(&mut self, outcome: LineOutcome) -> Option<Vec<u8>> {
        match outcome {
            LineOutcome::Written => match std::mem::take(self) {
                Self::Pending(bytes) => Some(bytes),
                state => {
                    *self = state;
                    None
                }
            },
            LineOutcome::Refused(_) if self.is_pending() => {
                *self = Self::Ready;
                None
            }
            LineOutcome::Unconfirmed => {
                self.interrupt();
                None
            }
            _ => None,
        }
    }

    /// The transport may have applied a pending write. Only a new user
    /// submission can start another one.
    pub fn interrupt(&mut self) -> bool {
        if self.is_pending() {
            *self = Self::Unconfirmed;
        }
        matches!(self, Self::Unconfirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_settles_once_without_discarding_the_draft_on_failure() {
        let mut submission = LineSubmission::default();
        submission.queued(b"refused\r".to_vec());
        assert_eq!(
            submission.settle(LineOutcome::Refused(LineRejection::Busy)),
            None
        );
        assert_eq!(submission, LineSubmission::Ready);
        assert_eq!(submission.settle(LineOutcome::Written), None);

        submission.queued(b"uncertain\r".to_vec());
        assert_eq!(submission.settle(LineOutcome::Unconfirmed), None);
        assert_eq!(
            submission.settle(LineOutcome::Refused(LineRejection::Busy)),
            None
        );
        assert_eq!(submission.settle(LineOutcome::Written), None);
        assert_eq!(submission, LineSubmission::Unconfirmed);

        submission.queued(b"confirmed\r".to_vec());
        assert_eq!(
            submission.settle(LineOutcome::Written),
            Some(b"confirmed\r".to_vec())
        );
        assert_eq!(submission.settle(LineOutcome::Written), None);
    }
}
