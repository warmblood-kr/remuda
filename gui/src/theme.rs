//! Every color the GUI draws, named by role. Views read `theme()`.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
    /// Text on primary fills.
    pub on_primary: u32,
    /// Text on a focused control.
    pub on_control: u32,
    /// Selected terminal text background.
    pub selection: u32,
    /// Selected terminal text.
    pub on_selection: u32,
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
    on_control: 0xffffff,
    selection: 0x386491,
    on_selection: 0xffffff,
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

pub(crate) const LIGHT: Theme = Theme {
    bg: 0xf4f5f7,
    fg: 0x111418,
    panel: 0xf0f2f5,
    surface: 0xe3e7ed,
    divider: 0xd5dbe3,
    track: 0xdde2e8,
    hover: 0xe6eaf0,
    focus: 0xdee5ee,
    control_hover: 0xd3dde9,
    border: 0xc3ccd8,
    selected: 0xd6e4f4,
    browser_sidebar: DARK.browser_sidebar,
    browser_sidebar_fg: DARK.browser_sidebar_fg,
    split: 0xc6cfdb,
    handle: 0x8593a5,
    accent: 0x3a6ea5,
    input: 0xeef2f7,
    primary: 0x2f6aa8,
    on_primary: 0xffffff,
    on_control: 0x1c2027,
    selection: 0xbcd5f0,
    on_selection: 0x1c2027,
    link: 0x0b5cad,
    muted: 0x4a5565,
    subtle: 0x4b5d72,
    info: 0x1f5a91,
    danger: 0xb3261e,
    warning: 0x7a4f00,
    success: 0x146c3f,
    running: 0x116a3b,
    unavailable: 0x80460a,
    thumb: 0xa6b0bd,
    thumb_hover: 0x7d8899,
    // Darker than VS Code Light+ where needed so each color reads on `bg`.
    ansi: [
        0x000000, 0xcd3131, 0x107c10, 0x7a6a00, 0x0451a5, 0xbc05bc, 0x00728f, 0x555555, 0x666666,
        0xb52a2a, 0x1a7f37, 0x8a6d00, 0x1a5fb4, 0xa626a4, 0x007a8c, 0x8a8a8a,
    ],
    // The document reader is already a light page; it looks the same in both.
    ..DARK
};

/// Which palette the user asked for; `System` follows the OS appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Preference {
    #[default]
    System,
    Light,
    Dark,
}

impl Preference {
    /// The next choice for the toolbar button: System, Light, Dark, System.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "Theme: System",
            Self::Light => "Theme: Light",
            Self::Dark => "Theme: Dark",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::System, Self::Light, Self::Dark]
            .into_iter()
            .find(|choice| choice.name() == text.trim())
    }
}

// Views render on the main thread only; thread-local keeps tests independent.
// Another thread calling `theme()` sees the defaults (System, dark).
thread_local! {
    static PREFERENCE: Cell<Preference> = const { Cell::new(Preference::System) };
    static SYSTEM_DARK: Cell<bool> = const { Cell::new(true) };
}

pub(crate) fn theme() -> &'static Theme {
    let dark = match preference() {
        Preference::System => SYSTEM_DARK.get(),
        Preference::Light => false,
        Preference::Dark => true,
    };
    if dark {
        &DARK
    } else {
        &LIGHT
    }
}

/// Colors for the session and Browser sidebars, which stay dark in the light
/// theme too: only the terminal and document side turns light.
pub(crate) fn sidebar_theme() -> &'static Theme {
    &DARK
}

pub(crate) fn preference() -> Preference {
    PREFERENCE.get()
}

pub(crate) fn set_preference(choice: Preference) {
    PREFERENCE.set(choice);
}

/// Records the OS appearance that `Preference::System` follows.
pub(crate) fn set_system_dark(dark: bool) {
    SYSTEM_DARK.set(dark);
}

/// Moves to the next choice and saves it for the next launch.
pub(crate) fn cycle() {
    let choice = preference().next();
    set_preference(choice);
    if let Some(Err(error)) = preference_path().map(|path| save(&path, choice)) {
        eprintln!("Remuda theme: {error}");
    }
}

/// `gui-theme` in the Remuda state directory; see `state_dir`.
pub(crate) fn preference_path() -> Option<PathBuf> {
    // Tests never read or write the developer's real state directory.
    if cfg!(test) {
        return None;
    }
    state_dir(|key| std::env::var_os(key), cfg!(windows)).map(|dir| dir.join("gui-theme"))
}

/// `$XDG_STATE_HOME/remuda`, else `~/.local/state/remuda`, or on Windows
/// `%LOCALAPPDATA%/remuda` (falling back to `%USERPROFILE%/AppData/Local/remuda`).
fn state_dir(env: impl Fn(&str) -> Option<OsString>, windows: bool) -> Option<PathBuf> {
    let absolute = |key| {
        env(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = absolute("XDG_STATE_HOME").or_else(|| {
        if windows {
            absolute("LOCALAPPDATA")
                .or_else(|| absolute("USERPROFILE").map(|profile| profile.join("AppData/Local")))
        } else {
            absolute("HOME").map(|home| home.join(".local/state"))
        }
    })?;
    Some(base.join("remuda"))
}

/// A missing or unreadable file means `System`.
pub(crate) fn load(path: &Path) -> Preference {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| Preference::parse(&text))
        .unwrap_or_default()
}

pub(crate) fn save(path: &Path, choice: Preference) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, format!("{}\n", choice.name()))
}

#[cfg(test)]
fn luminance(color: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((color >> shift) & 0xff) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG contrast ratio between two colors, from 1 to 21.
#[cfg(test)]
pub(crate) fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failures(pairs: &[(&str, u32, u32)], minimum: f64) -> Vec<String> {
        pairs
            .iter()
            .filter(|(_, fg, bg)| contrast(*fg, *bg) < minimum)
            .map(|(name, fg, bg)| {
                format!("{name}: {fg:06x} on {bg:06x} = {:.2}", contrast(*fg, *bg))
            })
            .collect()
    }

    #[test]
    fn light_text_reads_on_every_light_background() {
        let t = &LIGHT;
        let texts = [
            ("fg", t.fg),
            ("muted", t.muted),
            ("subtle", t.subtle),
            ("info", t.info),
            ("link", t.link),
            ("danger", t.danger),
            ("warning", t.warning),
            ("success", t.success),
            ("running", t.running),
            ("unavailable", t.unavailable),
        ];
        let backgrounds = [
            t.bg,
            t.panel,
            t.surface,
            t.hover,
            t.focus,
            t.control_hover,
            t.selected,
            t.input,
        ];
        let mut pairs: Vec<(&str, u32, u32)> = texts
            .iter()
            .flat_map(|&(name, fg)| backgrounds.iter().map(move |&bg| (name, fg, bg)))
            .collect();
        pairs.extend([
            ("on_primary", t.on_primary, t.primary),
            ("on_control", t.on_control, t.control_hover),
            ("on_selection", t.on_selection, t.selection),
            ("on_selected", t.on_selected, t.doc_hover),
            ("on_selected", t.on_selected, t.doc_selected),
            ("doc_ink", t.doc_ink, t.doc_paper),
            ("doc_ink on tab", t.doc_ink, t.doc_tab),
            ("doc_muted", t.doc_muted, t.doc_paper),
            ("doc_link", t.doc_link, t.doc_paper),
        ]);
        assert_eq!(failures(&pairs, 4.5), Vec::<String>::new());
    }

    #[test]
    fn light_ansi_colors_read_on_the_light_terminal() {
        let pairs: Vec<(&str, u32, u32)> = LIGHT
            .ansi
            .iter()
            .map(|&color| ("ansi", color, LIGHT.bg))
            .collect();
        // Black and white (0, 7, 8, 15) mostly paint backgrounds, so they need 3:1.
        let (fill, text): (Vec<_>, Vec<_>) = pairs
            .into_iter()
            .enumerate()
            .partition(|(i, _)| matches!(i, 0 | 7 | 8 | 15));
        let strip = |v: Vec<(usize, (&'static str, u32, u32))>| {
            v.into_iter().map(|(_, p)| p).collect::<Vec<_>>()
        };
        assert_eq!(failures(&strip(text), 4.5), Vec::<String>::new());
        assert_eq!(failures(&strip(fill), 3.0), Vec::<String>::new());
    }

    #[test]
    fn contrast_matches_the_wcag_reference_values() {
        assert_eq!(contrast(0x000000, 0xffffff), 21.0);
        assert!((contrast(0x767676, 0xffffff) - 4.54).abs() < 0.01);
    }

    #[test]
    fn dark_palette_keeps_its_original_colors() {
        let t = &DARK;
        let ui = [
            t.bg,
            t.fg,
            t.panel,
            t.surface,
            t.divider,
            t.track,
            t.hover,
            t.focus,
            t.control_hover,
            t.border,
            t.selected,
            t.browser_sidebar,
            t.browser_sidebar_fg,
            t.split,
            t.handle,
            t.accent,
            t.input,
            t.primary,
            t.on_primary,
            t.on_control,
            t.selection,
            t.on_selection,
            t.link,
            t.muted,
            t.subtle,
            t.info,
            t.danger,
            t.warning,
            t.success,
            t.running,
            t.unavailable,
            t.thumb,
            t.thumb_hover,
            t.on_selected,
            t.doc_hover,
            t.doc_selected,
            t.doc_tab,
            t.doc_bar,
            t.doc_paper,
            t.doc_ink,
            t.doc_rule,
            t.doc_muted,
            t.doc_code,
            t.doc_quote,
            t.doc_link,
        ];
        assert_eq!(
            ui,
            [
                0x101216, 0xe8eaf0, 0x191d24, 0x252d38, 0x262e3a, 0x282f38, 0x2a3340, 0x303a49,
                0x34445a, 0x354454, 0x233e57, 0x232834, 0xebeff8, 0x354055, 0x63768d, 0x799ebe,
                0x233145, 0x346a9f, 0xffffff, 0xffffff, 0x386491, 0xffffff, 0x8bc3ff, 0xb5beca,
                0x9bb0c6, 0xadcceb, 0xffad9f, 0xe7c279, 0x7bdda8, 0x65d89b, 0xd1a163, 0x647083,
                0x8a9bb2, 0xf4f6fc, 0x52647a, 0x365370, 0xd7dcde, 0xe5e8e8, 0xf7f7f5, 0x1c2327,
                0xa8b5c2, 0x465565, 0xe8edf1, 0xf1f4f7, 0x235495,
            ]
        );
        assert_eq!(
            t.ansi,
            [
                0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
                0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
            ]
        );
    }

    #[test]
    fn sidebars_keep_the_dark_colors_in_the_light_theme() {
        set_preference(Preference::Light);
        assert_eq!(theme().bg, LIGHT.bg);
        assert_eq!(sidebar_theme().panel, DARK.panel);
        assert_eq!(sidebar_theme().fg, DARK.fg);
        assert_eq!(sidebar_theme().selected, DARK.selected);
        assert_eq!(
            (LIGHT.browser_sidebar, LIGHT.browser_sidebar_fg),
            (DARK.browser_sidebar, DARK.browser_sidebar_fg)
        );
    }

    #[test]
    fn light_body_is_dimmer_than_pure_white() {
        assert!(luminance(LIGHT.bg) < luminance(0xffffff) - 0.05);
    }

    #[test]
    fn state_dir_prefers_xdg_then_the_platform_default() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let all = &[
            ("XDG_STATE_HOME", "/xdg"),
            ("HOME", "/home/u"),
            ("LOCALAPPDATA", "/c/Users/u/AppData/Local"),
            ("USERPROFILE", "/c/Users/u"),
        ];
        assert_eq!(
            state_dir(env(all), false),
            Some(PathBuf::from("/xdg/remuda"))
        );
        assert_eq!(
            state_dir(env(all), true),
            Some(PathBuf::from("/xdg/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[1..]), false),
            Some(PathBuf::from("/home/u/.local/state/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[1..]), true),
            Some(PathBuf::from("/c/Users/u/AppData/Local/remuda"))
        );
        assert_eq!(
            state_dir(env(&all[3..]), true),
            Some(PathBuf::from("/c/Users/u/AppData/Local/remuda"))
        );
        assert_eq!(state_dir(env(&[("HOME", "/home/u")]), true), None);
        assert_eq!(
            state_dir(env(&[("XDG_STATE_HOME", "relative")]), false),
            None
        );
    }

    #[test]
    fn document_reader_looks_the_same_in_both_themes() {
        let doc = |t: &Theme| {
            [
                t.on_selected,
                t.doc_hover,
                t.doc_selected,
                t.doc_tab,
                t.doc_bar,
                t.doc_paper,
                t.doc_ink,
                t.doc_rule,
                t.doc_muted,
                t.doc_code,
                t.doc_quote,
                t.doc_link,
            ]
        };
        assert_eq!(doc(&LIGHT), doc(&DARK));
    }

    #[test]
    fn preference_picks_the_palette_and_system_follows_the_os() {
        assert_eq!(preference(), Preference::System);
        assert_eq!(theme().bg, DARK.bg);
        set_system_dark(false);
        assert_eq!(theme().bg, LIGHT.bg);
        set_preference(Preference::Dark);
        assert_eq!(theme().bg, DARK.bg);
        set_preference(Preference::Light);
        set_system_dark(true);
        assert_eq!(theme().bg, LIGHT.bg);
        assert_eq!(Preference::System.next().next().next(), Preference::System);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("remuda-theme-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("remuda").join("gui-theme")
    }

    #[test]
    fn saved_preference_survives_a_restart() {
        let path = scratch("roundtrip");
        for choice in [Preference::Light, Preference::Dark, Preference::System] {
            save(&path, choice).unwrap();
            assert_eq!(load(&path), choice);
        }
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn missing_or_garbled_file_means_system() {
        let path = scratch("garbled");
        assert_eq!(load(&path), Preference::System);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [0xff, 0xfe, b'x']).unwrap();
        assert_eq!(load(&path), Preference::System);
        fs::write(&path, "sepia").unwrap();
        assert_eq!(load(&path), Preference::System);
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}
