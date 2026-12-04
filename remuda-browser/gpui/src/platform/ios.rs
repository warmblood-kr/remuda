pub(crate) mod dictation;
pub(crate) mod viewport;

static TERMINAL_FONT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

pub(crate) fn register_terminal_font(cx: &gpui::App) {
    let data = include_bytes!("../../ios/SourceCodePro-Regular.ttf");
    let text = cx.text_system();
    let family = "Source Code Pro";
    if text
        .add_fonts(vec![std::borrow::Cow::Borrowed(data)])
        .is_ok()
        && text.all_font_names().iter().any(|name| name == family)
    {
        let _ = TERMINAL_FONT.set(family);
    }
}

pub(crate) fn terminal_font() -> &'static str {
    TERMINAL_FONT.get().copied().unwrap_or(".SystemUIFont")
}
