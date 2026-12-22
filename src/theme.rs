//! Themes: the color roles, presets, the active theme, following the macOS
//! light/dark appearance, and the saved theme.toml.

use crate::*;

// ----- theming ---------------------------------------------------------------

/// A complete color theme. Every field is a 0xRRGGBB color.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Theme {
    pub(crate) bg: u32,            // app background
    pub(crate) sidebar: u32,       // sidebar background
    pub(crate) surface: u32,       // elevated surfaces (menus, panels, active nav)
    pub(crate) hover: u32,         // row / item hover background (the "mouseover" color)
    pub(crate) selected: u32,      // selected / highlighted background
    pub(crate) border: u32,        // hairline borders
    pub(crate) border_strong: u32, // stronger dividers
    pub(crate) text: u32,          // primary text
    pub(crate) text_muted: u32,    // secondary text (kind / date / size)
    pub(crate) text_dim: u32,      // section headers, placeholders
    pub(crate) accent: u32,        // carets, active highlights
    /// Background of selected file rows (list, icons, columns, gallery).
    pub(crate) row_selected: u32,
    /// Text on selected file rows; `None` keeps each row's normal colors.
    pub(crate) row_selected_text: Option<u32>,
}

impl Theme {
    /// A translucent variant of a base color, for floating panels. `a` is 0..=255.
    pub(crate) fn alpha(color: u32, a: u32) -> Rgba {
        rgba((color << 8) | (a & 0xff))
    }

    /// The color for row text that is normally `normal`, on a row that may be selected.
    pub(crate) fn row_text(&self, selected: bool, normal: u32) -> u32 {
        match (selected, self.row_selected_text) {
            (true, Some(c)) => c,
            _ => normal,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        PRESETS[0].1
    }
}

/// Clamp a channel value to 0..=255.
const fn clamp8(x: u32) -> u32 {
    if x > 0xff {
        0xff
    } else {
        x
    }
}

/// Selected file rows in themes that don't pick their own colour, as in
/// Windows Explorer: light blue on light backgrounds, dark blue on dark ones.
pub(crate) const SELECTION_BLUE_LIGHT: u32 = 0xcce8ff;
pub(crate) const SELECTION_BLUE_DARK: u32 = 0x264f78;

/// The selection blue that suits background `bg`.
const fn selection_blue(bg: u32) -> u32 {
    let (r, g, b) = ((bg >> 16) & 0xff, (bg >> 8) & 0xff, bg & 0xff);
    if r * 299 + g * 587 + b * 114 > 128 * 1000 { SELECTION_BLUE_LIGHT } else { SELECTION_BLUE_DARK }
}

/// Scale every channel of an 0xRRGGBB color by `num/den` (lighten if >1, darken
/// if <1), clamping each channel. Used to derive coherent shades from one base.
pub(crate) const fn scale(c: u32, num: u32, den: u32) -> u32 {
    let r = clamp8(((c >> 16) & 0xff) * num / den);
    let g = clamp8(((c >> 8) & 0xff) * num / den);
    let b = clamp8((c & 0xff) * num / den);
    (r << 16) | (g << 8) | b
}

/// Build a coherent DARK theme from a background, text, and accent color.
/// Surfaces are derived lighter than the background; muted/dim text darker.
pub(crate) const fn dark_theme(bg: u32, text: u32, accent: u32) -> Theme {
    Theme {
        bg,
        sidebar: scale(bg, 8, 10),
        surface: scale(bg, 15, 10),
        hover: scale(bg, 13, 10),
        selected: scale(bg, 19, 10),
        border: scale(bg, 14, 10),
        border_strong: scale(bg, 20, 10),
        text,
        text_muted: scale(text, 7, 10),
        text_dim: scale(text, 5, 10),
        accent,
        row_selected: SELECTION_BLUE_DARK,
        row_selected_text: None,
    }
}

/// Build a coherent LIGHT theme. Surfaces are derived darker than the (light)
/// background; muted/dim text lighter so it recedes.
pub(crate) const fn light_theme(bg: u32, text: u32, accent: u32) -> Theme {
    Theme {
        bg,
        sidebar: scale(bg, 95, 100),
        surface: scale(bg, 90, 100),
        hover: scale(bg, 93, 100),
        selected: scale(bg, 84, 100),
        border: scale(bg, 88, 100),
        border_strong: scale(bg, 80, 100),
        text,
        text_muted: scale(text, 13, 10),
        text_dim: scale(text, 16, 10),
        accent,
        row_selected: SELECTION_BLUE_LIGHT,
        row_selected_text: None,
    }
}

/// Built-in palettes shown in Settings — a broad spread across hues, dark and
/// light. (name, theme)
pub(crate) const PRESETS: &[(&str, Theme)] = &[
    // --- Hand-tuned signatures ---
    (
        "Shuffle Dark",
        Theme {
            bg: 0x1e1e22,
            sidebar: 0x17171a,
            surface: 0x2f2f3a,
            hover: 0x2a2a30,
            selected: 0x33334a,
            border: 0x303036,
            border_strong: 0x3a3a44,
            text: 0xf0f0f4,
            text_muted: 0x8a8a92,
            text_dim: 0x6b6b73,
            accent: 0x7aa2f7,
            row_selected: 0x33334a,
            row_selected_text: None,
        },
    ),
    (
        "Catppuccin Mocha",
        Theme {
            bg: 0x1e1e2e,
            sidebar: 0x181825,
            surface: 0x313244,
            hover: 0x2a2b3c,
            selected: 0x45475a,
            border: 0x313244,
            border_strong: 0x45475a,
            text: 0xcdd6f4,
            text_muted: 0xa6adc8,
            text_dim: 0x6c7086,
            accent: 0x89b4fa,
            row_selected: 0x45475a,
            row_selected_text: None,
        },
    ),
    (
        "Catppuccin Macchiato",
        Theme {
            bg: 0x24273a,
            sidebar: 0x1e2030,
            surface: 0x363a4f,
            hover: 0x2e3148,
            selected: 0x494d64,
            border: 0x363a4f,
            border_strong: 0x494d64,
            text: 0xcad3f5,
            text_muted: 0xa5adcb,
            text_dim: 0x6e738d,
            accent: 0x8aadf4,
            row_selected: 0x494d64,
            row_selected_text: None,
        },
    ),
    (
        "Catppuccin Frappé",
        Theme {
            bg: 0x303446,
            sidebar: 0x292c3c,
            surface: 0x414559,
            hover: 0x3a3e52,
            selected: 0x51576d,
            border: 0x414559,
            border_strong: 0x51576d,
            text: 0xc6d0f5,
            text_muted: 0xa5adce,
            text_dim: 0x737994,
            accent: 0x8caaee,
            row_selected: 0x51576d,
            row_selected_text: None,
        },
    ),
    (
        "Catppuccin Latte",
        Theme {
            bg: 0xeff1f5,
            sidebar: 0xe6e9ef,
            surface: 0xccd0da,
            hover: 0xdce0e8,
            selected: 0xbcc0cc,
            border: 0xccd0da,
            border_strong: 0xbcc0cc,
            text: 0x4c4f69,
            text_muted: 0x6c6f85,
            text_dim: 0x9ca0b0,
            accent: 0x1e66f5,
            row_selected: 0xbcc0cc,
            row_selected_text: None,
        },
    ),
    (
        "Finder Dark",
        Theme {
            bg: 0x1e1e1e,
            sidebar: 0x262626,
            surface: 0x323232,
            hover: 0x2a2a2a,
            selected: 0x3a3a3c,
            border: 0x333333,
            border_strong: 0x454545,
            text: 0xdfdfdf,
            text_muted: 0x9a9a9a,
            text_dim: 0x6e6e6e,
            accent: 0x3b9cf5,
            row_selected: 0x0a5fd0,
            row_selected_text: Some(0xffffff),
        },
    ),
    // --- Popular dark themes (varied accent hues) ---
    ("Dracula", dark_theme(0x282a36, 0xf8f8f2, 0xbd93f9)),
    ("Nord", dark_theme(0x2e3440, 0xe5e9f0, 0x88c0d0)),
    ("Tokyo Night", dark_theme(0x1a1b26, 0xc0caf5, 0x7aa2f7)),
    ("Gruvbox Dark", dark_theme(0x282828, 0xebdbb2, 0xfe8019)),
    ("One Dark", dark_theme(0x282c34, 0xabb2bf, 0x61afef)),
    ("Solarized Dark", dark_theme(0x002b36, 0x93a1a1, 0x268bd2)),
    ("Monokai", dark_theme(0x272822, 0xf8f8f2, 0xa6e22e)),
    ("Everforest", dark_theme(0x2d353b, 0xd3c6aa, 0xa7c080)),
    ("Rosé Pine", dark_theme(0x191724, 0xe0def4, 0xeb6f92)),
    // --- Bold single-hue darks (green / red / blue / …) ---
    ("Forest", dark_theme(0x10211a, 0xd6f5e3, 0x4ade80)),
    ("Crimson", dark_theme(0x211315, 0xf8dcdc, 0xf87171)),
    ("Ocean", dark_theme(0x0e1a26, 0xd6ecff, 0x38bdf8)),
    ("Grape", dark_theme(0x1a1326, 0xece0f8, 0xc084fc)),
    ("Amber", dark_theme(0x221a10, 0xf8ecd6, 0xfbbf24)),
    ("Rose", dark_theme(0x241620, 0xf8dcee, 0xf472b6)),
    ("Teal", dark_theme(0x0e201e, 0xd6f5f0, 0x2dd4bf)),
    ("Sunset", dark_theme(0x241712, 0xfae5d8, 0xfb7185)),
    // --- Light themes ---
    (
        "Finder Light",
        Theme {
            bg: 0xffffff,
            sidebar: 0xf0f0f0,
            surface: 0xe8e8e8,
            hover: 0xf2f2f2,
            selected: 0xcce2fc,
            border: 0xe2e2e2,
            border_strong: 0xcacaca,
            text: 0x1d1d1f,
            text_muted: 0x6e6e73,
            text_dim: 0x8e8e93,
            accent: 0x1f8ff0,
            row_selected: 0x0064e1,
            row_selected_text: Some(0xffffff),
        },
    ),
    ("Solarized Light", light_theme(0xfdf6e3, 0x586e75, 0x268bd2)),
    ("GitHub Light", light_theme(0xffffff, 0x24292f, 0x0969da)),
    ("Rosé Pine Dawn", light_theme(0xfaf4ed, 0x575279, 0xd7827e)),
    ("Mint", light_theme(0xf0faf4, 0x14532d, 0x16a34a)),
    ("Sky", light_theme(0xeff6ff, 0x1e3a5f, 0x2563eb)),
    ("Lavender", light_theme(0xf6f2fe, 0x4c3a66, 0x8b5cf6)),
];

/// Curated per-property options shown in Settings alongside the presets.
/// Convert HSL (h in 0..360, s/l in 0..1) to a 0xRRGGBB color.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> u32 {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| (((v + m).clamp(0.0, 1.0)) * 255.0).round() as u32;
    (to(r1) << 16) | (to(g1) << 8) | to(b1)
}

/// A broad, ordered swatch palette: a grayscale ramp plus a hue × lightness grid
/// — enough variety to set any reasonable background/text/accent color.
pub(crate) fn palette_colors() -> Vec<u32> {
    let mut out = Vec::new();
    // Grayscale ramp (black → white).
    for i in 0..13 {
        let v = (i as f32 / 12.0 * 255.0).round() as u32;
        out.push((v << 16) | (v << 8) | v);
    }
    // Hues across the wheel, each from dark to light.
    let lights = [0.18f32, 0.30, 0.42, 0.55, 0.68, 0.82];
    for hue in (0..360).step_by(30) {
        for &l in &lights {
            out.push(hsl_to_rgb(hue as f32, 0.65, l));
        }
    }
    out
}

/// Wrapper so the theme lives in the GPUI global store and notifies observers.
#[derive(Clone, Copy)]
pub(crate) struct ThemeGlobal(pub(crate) Theme);
impl gpui::Global for ThemeGlobal {}

thread_local! {
    /// The render-side copy of the active theme, read by all draw code on the
    /// main thread without needing an `App` handle.
    static ACTIVE_THEME: RefCell<Theme> = RefCell::new(Theme::default());
}

/// The active theme. Read this anywhere in render code.
pub(crate) fn theme() -> Theme {
    ACTIVE_THEME.with(|t| *t.borrow())
}

pub(crate) fn set_active_theme(t: Theme) {
    ACTIVE_THEME.with(|c| *c.borrow_mut() = t);
}

/// Apply a theme everywhere: update the render-side copy, persist it, and store
/// it in the global so observers (the main window) repaint.
pub(crate) fn apply_theme(t: Theme, cx: &mut App) {
    set_active_theme(t);
    save_theme(&t);
    cx.set_global(ThemeGlobal(t));
    // Keep menus following the theme unless the user chose menu colors.
    let mut m = menu_style();
    if !m.custom {
        m.follow_theme(&t);
        set_active_menu(m);
        save_menu_style(&m);
        cx.set_global(MenuStyleGlobal(m));
    }
    cx.refresh_windows();
}

// ----- following the macOS light/dark appearance -----------------------------

/// "Match macOS appearance" (Settings › Customization): one light and one dark
/// preset, by name, switched with the system. Saved as theme_follow.toml.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct ThemeFollow {
    pub(crate) enabled: bool,
    pub(crate) light: String,
    pub(crate) dark: String,
}

impl Default for ThemeFollow {
    fn default() -> Self {
        ThemeFollow { enabled: false, light: "GitHub Light".into(), dark: "Shuffle Dark".into() }
    }
}

impl ThemeFollow {
    /// The preset for a dark or a light system, if its name still exists.
    pub(crate) fn theme_for(&self, dark: bool) -> Option<Theme> {
        preset_named(if dark { &self.dark } else { &self.light })
    }

    /// Use preset `name` for light or dark mode, whichever its background suits.
    pub(crate) fn assign(&mut self, name: &str) {
        if let Some(t) = preset_named(name) {
            let slot = if is_dark_theme(&t) { &mut self.dark } else { &mut self.light };
            *slot = name.to_string();
        }
    }
}

pub(crate) fn preset_named(name: &str) -> Option<Theme> {
    PRESETS.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// Whether a theme reads as dark: its background's perceived brightness is
/// below half.
pub(crate) fn is_dark_theme(t: &Theme) -> bool {
    let (r, g, b) = ((t.bg >> 16) & 0xff, (t.bg >> 8) & 0xff, t.bg & 0xff);
    (299 * r + 587 * g + 114 * b) / 1000 < 128
}

pub(crate) fn appearance_is_dark(a: gpui::WindowAppearance) -> bool {
    matches!(a, gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark)
}

/// `enabled = true` / `light = "Name"` / `dark = "Name"`, one per line (valid
/// TOML). Missing or unreadable keys keep their defaults.
pub(crate) fn parse_theme_follow(s: &str) -> ThemeFollow {
    let mut f = ThemeFollow::default();
    for line in s.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "enabled" => f.enabled = value == "true",
            "light" => f.light = value.to_string(),
            "dark" => f.dark = value.to_string(),
            _ => {}
        }
    }
    f
}

pub(crate) fn format_theme_follow(f: &ThemeFollow) -> String {
    format!("enabled = {}\nlight = \"{}\"\ndark = \"{}\"\n", f.enabled, f.light, f.dark)
}

thread_local! {
    static THEME_FOLLOW: RefCell<Option<ThemeFollow>> = const { RefCell::new(None) };
}

pub(crate) fn theme_follow() -> ThemeFollow {
    THEME_FOLLOW.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| {
                let file = config_file("theme_follow.toml");
                parse_theme_follow(&file.and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default())
            })
            .clone()
    })
}

pub(crate) fn save_theme_follow(f: ThemeFollow) {
    if let Some(file) = config_file("theme_follow.toml") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, format_theme_follow(&f));
    }
    THEME_FOLLOW.with(|c| *c.borrow_mut() = Some(f));
}

/// With "Match macOS appearance" on, switch to the preset for a dark or light
/// system.
pub(crate) fn follow_appearance(dark: bool, cx: &mut App) {
    let f = theme_follow();
    if let Some(t) = f.theme_for(dark).filter(|t| f.enabled && *t != theme()) {
        apply_theme(t, cx);
    }
}

/// Persist the active theme (see `format_theme`).
fn save_theme(t: &Theme) {
    if let Some(file) = config_file("theme.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, format_theme(t));
    }
}

/// theme.txt contents: one hex color per line, "-" for no selected-row text color.
pub(crate) fn format_theme(t: &Theme) -> String {
    let v = [
        t.bg, t.sidebar, t.surface, t.hover, t.selected, t.border, t.border_strong, t.text,
        t.text_muted, t.text_dim, t.accent, t.row_selected,
    ];
    let mut body: String = v.iter().map(|c| format!("{c:06x}\n")).collect();
    body.push_str(&t.row_selected_text.map_or("-\n".into(), |c| format!("{c:06x}\n")));
    body
}

/// Load the saved theme, falling back to the default if absent/corrupt.
pub(crate) fn load_theme() -> Theme {
    config_file("theme.txt")
        .and_then(|file| fs::read_to_string(file).ok())
        .and_then(|s| parse_theme(&s))
        .unwrap_or_default()
}

/// A theme from theme.txt's one-hex-color-per-line format.
pub(crate) fn parse_theme(s: &str) -> Option<Theme> {
    let v: Vec<u32> = s
        .lines()
        .filter_map(|l| u32::from_str_radix(l.trim(), 16).ok())
        .collect();
    // 11 colors: saved before the selected-row fields existed.
    let (row_selected, row_selected_text) = match v.len() {
        11 => (selection_blue(v[0]), None),
        12 => (v[11], None),
        13 => (v[11], Some(v[12])),
        _ => return None,
    };
    Some(Theme {
        bg: v[0],
        sidebar: v[1],
        surface: v[2],
        hover: v[3],
        selected: v[4],
        border: v[5],
        border_strong: v[6],
        text: v[7],
        text_muted: v[8],
        text_dim: v[9],
        accent: v[10],
        row_selected,
        row_selected_text,
    })
}
