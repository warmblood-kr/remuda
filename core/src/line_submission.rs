//! Confirmation of the active composer draft, independent of view and connector.

/// A composed line was declined before the terminal write began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineRejection {
    Busy,
    RateLimited,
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

    pub fn acknowledge(&mut self) -> Option<Vec<u8>> {
        match std::mem::take(self) {
            Self::Pending(bytes) => Some(bytes),
            state => {
                *self = state;
                None
            }
        }
    }

    pub fn reject_before_write(&mut self) {
        if self.is_pending() {
            *self = Self::Ready;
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
