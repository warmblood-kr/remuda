//! Every color the GUI draws, named by role. Views read `theme()`.

pub(crate) struct Theme {
    /// Window and terminal background.
    pub bg: u32,
    /// Primary text.
    pub fg: u32,
    /// Sidebar and secondary panels.
    pub panel: u32,
    /// Buttons, cards and notices.
    pub surface: u32,
    /// Quiet separators and idle borders.
    pub divider: u32,
    /// Progress bar track.
    pub track: u32,
    /// Row under the pointer.
    pub hover: u32,
    /// Row holding keyboard focus.
    pub focus: u32,
    /// Control under the pointer or focus.
    pub control_hover: u32,
    /// Card and popup borders.
    pub border: u32,
    /// Selected row or active control.
    pub selected: u32,
    /// Browser sidebar background.
    pub browser_sidebar: u32,
    /// Browser sidebar text.
    pub browser_sidebar_fg: u32,
    /// Split divider at rest.
    pub split: u32,
    /// Divider grip and tree guide.
    pub handle: u32,
    /// Focus ring and active edges.
    pub accent: u32,
    /// Line composer background.
    pub input: u32,
    /// Primary action background.
    pub primary: u32,
    /// Text on primary, focused or selected fills.
    pub on_primary: u32,
    /// Selected terminal text background.
    pub selection: u32,
    /// Terminal links.
    pub link: u32,
    /// Secondary text.
    pub muted: u32,
    /// Tertiary text and local nodes.
    pub subtle: u32,
    /// Emphasized labels and active scroll thumb.
    pub info: u32,
    /// Offline, exited and attention states.
    pub danger: u32,
    /// Stale and connecting states.
    pub warning: u32,
    /// Online and fresh states.
    pub success: u32,
    /// Running sessions.
    pub running: u32,
    /// Unavailable sessions.
    pub unavailable: u32,
    /// Scroll thumb at rest.
    pub thumb: u32,
    /// Scroll thumb under the pointer.
    pub thumb_hover: u32,
    /// Text on selected or hovered document controls.
    pub on_selected: u32,
    /// Document control under the pointer or focus.
    pub doc_hover: u32,
    /// Selected document tab or row.
    pub doc_selected: u32,
    /// Document tab at rest.
    pub doc_tab: u32,
    /// Document toolbars.
    pub doc_bar: u32,
    /// Document page.
    pub doc_paper: u32,
    /// Document text.
    pub doc_ink: u32,
    /// Document table and rule lines.
    pub doc_rule: u32,
    /// Document secondary text.
    pub doc_muted: u32,
    /// Document code background.
    pub doc_code: u32,
    /// Document quote background.
    pub doc_quote: u32,
    /// Document links.
    pub doc_link: u32,
    /// The sixteen ANSI terminal colors, normal then bright.
    pub ansi: [u32; 16],
}

pub(crate) const DARK: Theme = Theme {
    bg: 0x101216,
    fg: 0xe8eaf0,
    panel: 0x191d24,
    surface: 0x252d38,
    divider: 0x262e3a,
    track: 0x282f38,
    hover: 0x2a3340,
    focus: 0x303a49,
    control_hover: 0x34445a,
    border: 0x354454,
    selected: 0x233e57,
    browser_sidebar: 0x232834,
    browser_sidebar_fg: 0xebeff8,
    split: 0x354055,
    handle: 0x63768d,
    accent: 0x799ebe,
    input: 0x233145,
    primary: 0x346a9f,
    on_primary: 0xffffff,
    selection: 0x386491,
    link: 0x8bc3ff,
    muted: 0xb5beca,
    subtle: 0x9bb0c6,
    info: 0xadcceb,
    danger: 0xffad9f,
    warning: 0xe7c279,
    success: 0x7bdda8,
    running: 0x65d89b,
    unavailable: 0xd1a163,
    thumb: 0x647083,
    thumb_hover: 0x8a9bb2,
    on_selected: 0xf4f6fc,
    doc_hover: 0x52647a,
    doc_selected: 0x365370,
    doc_tab: 0xd7dcde,
    doc_bar: 0xe5e8e8,
    doc_paper: 0xf7f7f5,
    doc_ink: 0x1c2327,
    doc_rule: 0xa8b5c2,
    doc_muted: 0x465565,
    doc_code: 0xe8edf1,
    doc_quote: 0xf1f4f7,
    doc_link: 0x235495,
    ansi: [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ],
};

pub(crate) fn theme() -> &'static Theme {
    &DARK
}
