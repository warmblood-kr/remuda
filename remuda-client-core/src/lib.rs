//! Shared interpretation and state for Remuda workspace clients.

pub mod attention;
pub mod catalog;
pub mod document;
pub mod drive_chunk;
pub mod drive_listing;
pub mod drive_upload;
pub mod inbox;
pub mod input;
pub mod ipc;
pub mod local;
pub mod node_installation;
pub mod node_status;
pub mod pairing;
pub mod peer;
pub mod preview;
pub mod reply_limit;
pub mod ssh;
pub mod ssh_wire;
pub mod terminal_links;
pub mod terminal_mouse;
pub mod terminal_output;
pub mod terminal_text;

/// Create one opaque ID per workspace operation, including its retries.
pub fn new_request_id() -> std::io::Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
