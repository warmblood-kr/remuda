//! Headless GUI boundary proof; plain text only, no input or attachment.
use remuda::session_preview::{decode_capture, CaptureIdentity, PreviewOutput};
use remuda::workspace::tui::local::SessionPort;

pub fn preview<P: SessionPort + ?Sized>(
    port: &P,
    name: &str,
    instance: &str,
) -> Result<String, String> {
    let frame = decode_capture(
        port.capture_instance(name, Some(instance), 0),
        Some(instance),
        CaptureIdentity::Exact,
        PreviewOutput::Compact,
        port.remote_node().is_some(),
    )
    .map_err(|error| error.to_string())?;
    let mut text = String::new();
    for row in frame.cells {
        for cell in row {
            for ch in cell.text.chars() {
                if ch.is_control()
                    || remuda_core::protocol::is_secret_prompt_format_or_separator(ch)
                {
                    continue;
                }
                if text.len() + ch.len_utf8() > 65_536 {
                    return Err("Preview exceeds display limits".into());
                }
                text.push(ch);
            }
        }
        if text.len() == 65_536 {
            return Err("Preview exceeds display limits".into());
        }
        text.push('\n');
    }
    Ok(text)
}
