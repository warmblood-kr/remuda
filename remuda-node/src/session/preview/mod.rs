//! Adapt node connection errors to the shared session frame interpreter.

use remuda_core::protocol::Response;
use std::{io, sync::Arc};

pub(crate) use remuda_client_core::preview::expand_preview_rows;
pub use remuda_client_core::preview::{
    CaptureError, CaptureFailure, CaptureIdentity, PreviewFrame, PreviewOutput,
};

pub fn decode_capture(
    response: io::Result<Response>,
    expected: Option<&str>,
    identity: CaptureIdentity,
    output: PreviewOutput,
    remote: bool,
) -> Result<PreviewFrame, CaptureError> {
    let response = response
        .map_err(|error| CaptureError::from_transport(capture_failure(&error), &error, output))?;
    remuda_client_core::preview::decode_capture(response, expected, identity, output, remote)
}

pub fn capture_failure(error: &io::Error) -> CaptureFailure {
    use crate::cluster::remote::ClientError;
    let source = error.get_ref();
    if let Some(error) = source.and_then(|error| error.downcast_ref::<Arc<io::Error>>()) {
        return capture_failure(error);
    }
    if let Some(failure) = source.and_then(|error| error.downcast_ref::<CaptureFailure>()) {
        return *failure;
    }
    if let Some(client_error) = source.and_then(|error| error.downcast_ref::<ClientError>()) {
        return match client_error {
            ClientError::Timeout => CaptureFailure::TimedOut,
            ClientError::Refused(401 | 403) => CaptureFailure::Refused,
            ClientError::Refused(429 | 503) => CaptureFailure::Busy,
            ClientError::BadResponse | ClientError::PeerTooNew => CaptureFailure::Incompatible,
            _ => CaptureFailure::Unavailable,
        };
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied => CaptureFailure::Refused,
        io::ErrorKind::TimedOut => CaptureFailure::TimedOut,
        io::ErrorKind::WouldBlock => CaptureFailure::Busy,
        io::ErrorKind::InvalidData => {
            let detail = error.to_string();
            if detail.starts_with("daemon reply exceeds the ") {
                CaptureFailure::TooLarge
            } else {
                CaptureFailure::Incompatible
            }
        }
        _ => CaptureFailure::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_transport_failures_keep_their_kind() {
        use crate::cluster::remote::ClientError;

        for (cause, expected) in [
            (ClientError::Timeout, CaptureFailure::TimedOut),
            (ClientError::Refused(403), CaptureFailure::Refused),
            (ClientError::Refused(429), CaptureFailure::Busy),
        ] {
            let source = Arc::new(io::Error::other(cause));
            let error = io::Error::new(source.kind(), source);
            assert_eq!(capture_failure(&error), expected);
        }
    }
}
