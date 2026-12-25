//! The feature preferences (Settings switches and sizes) and prefs.txt.

use crate::*;

// ----- feature preferences (the General tab toggles) -------------------------

/// Terminal text size limits and default, in points.
pub(crate) const TERM_FONT_SIZE_MIN: u8 = 10;
pub(crate) const TERM_FONT_SIZE_MAX: u8 = 20;
pub(crate) const TERM_FONT_SIZE_DEFAULT: u8 = 13;
/// Terminal height limits and default, in rows.
pub(crate) const TERM_LINES_MIN: u8 = 3;
pub(crate) const TERM_LINES_MAX: u8 = 40;
pub(crate) const TERM_LINES_DEFAULT: u8 = 8;
/// Terminal row height, relative to its text size: tight enough for box
/// drawing and full-screen programs to join up, as in Terminal.
pub(crate) const TERM_LINE_HEIGHT: f32 = 1.2;
/// Menlo's advance width over its size: one character cell's width.
pub(crate) const TERM_CHAR_WIDTH: f32 = 0.602;

/// What a modified Backspace deletes in the terminal (Settings › General ›
/// Terminal), sent as the key the shell's line editor binds to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TermDelete {
    /// One character, like plain Backspace.
    Char,
    /// The previous word (Esc Backspace).
    Word,
    /// Back to the previous space (⌃W).
    Segment,
    /// The whole line (⌃U).
    Line,
    /// Nothing. The key is swallowed - to prevent accidental file deletes.
    Nothing,
}

impl TermDelete {
    /// Order of the segments in the settings control.
    pub(crate) const ALL: [TermDelete; 5] =
        [TermDelete::Char, TermDelete::Word, TermDelete::Segment, TermDelete::Line, TermDelete::Nothing];

    pub(crate) fn label(self) -> &'static str {
        match self {
            TermDelete::Char => "Char",
            TermDelete::Word => "Word",
            TermDelete::Segment => "To space",
            TermDelete::Line => "Line",
            TermDelete::Nothing => "Off",
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            TermDelete::Char => "char",
            TermDelete::Word => "word",
            TermDelete::Segment => "segment",
            TermDelete::Line => "line",
            TermDelete::Nothing => "none",
        }
    }

    pub(crate) fn from_key(s: &str) -> Option<TermDelete> {
        TermDelete::ALL.into_iter().find(|d| d.key() == s)
    }

    pub(crate) fn index(self) -> usize {
        TermDelete::ALL.iter().position(|d| *d == self).unwrap_or(0)
    }

    /// The bytes to send, or `None` to swallow the key.
    pub(crate) fn bytes(self) -> Option<&'static [u8]> {
        match self {
            TermDelete::Char => Some(b"\x7f"),
            TermDelete::Word => Some(b"\x1b\x7f"),
            TermDelete::Segment => Some(b"\x17"),
            TermDelete::Line => Some(b"\x15"),
            TermDelete::Nothing => None,
        }
    }
}

/// User-toggleable features.
#[derive(Clone, Copy)]
pub(crate) struct Prefs {
    /// Show a terminal-style command input at the bottom of the explorer.
    pub(crate) terminal: bool,
    /// cd the shell into each folder the explorer opens (the explorer
    /// always follows the shell's cd).
    pub(crate) term_follow: bool,
    /// Terminal input caret: a full character-cell block (like macOS
    /// Terminal) instead of a thin line.
    pub(crate) term_caret_block: bool,
    /// Blink the terminal input caret.
    pub(crate) term_caret_blink: bool,
    /// What Cmd / Option / Ctrl + Backspace delete in the terminal input.
    pub(crate) term_cmd_bksp: TermDelete,
    pub(crate) term_alt_bksp: TermDelete,
    pub(crate) term_ctrl_bksp: TermDelete,
    /// Terminal text size in points (before Interface Size scaling).
    pub(crate) term_font_size: u8,
    /// The terminal's height, in rows.
    pub(crate) term_lines: u8,
    /// Show a file preview in the inspector when a file is selected.
    pub(crate) preview: bool,
    /// Show ‹ › page arrows on multi-page PDF previews in the inspector.
    pub(crate) preview_pages: bool,
    /// Show file information in the inspector when a file is selected.
    pub(crate) info: bool,
    /// Show the leading ".." row that goes up one level.
    pub(crate) show_parent: bool,
    /// Collapse the left sidebar to an icon-only rail.
    pub(crate) sidebar_collapsed: bool,
    /// How many Recents to show in the sidebar (0 hides the section).
    pub(crate) recent_limit: usize,
    /// Give the command palette (Cmd+P) its own Up/Down query history.
    pub(crate) palette_history: bool,
    /// Enable custom sidebar "groups" of files/folders.
    pub(crate) groups_enabled: bool,
    /// Show the always-on "Filter" pill in the bottom-right (/ still works).
    pub(crate) show_filter_button: bool,
    /// Show a live frame-rate meter in the top-right (debug; costs some CPU).
    pub(crate) show_fps: bool,
    /// Run user shell-script actions from the Scripts folder in menus.
    pub(crate) script_actions: bool,
    /// SFTP auth: true = delegate to the user's ~/.ssh (config/keys/known_hosts);
    /// false = use the explicit key path saved per server.
    pub(crate) ssh_use_system: bool,
    /// Whether the user has made the first-run SFTP auth choice yet.
    pub(crate) ssh_configured: bool,
    /// List the hosts from ~/.ssh/config under Servers in the sidebar.
    pub(crate) ssh_config_hosts: bool,
    /// Connect with the built-in SSH engine (off = the `ssh`/`sftp` commands).
    pub(crate) ssh_native: bool,
    /// Show the expandable "waterfall" folder tree at the bottom of the sidebar.
    pub(crate) waterfall: bool,
    /// Explorer-style sidebar: every folder row gets a disclosure triangle to
    /// expand its subfolders in place, plus a "This Mac" section (home + boot
    /// disk) that reveals the open folder — like the Windows Explorer nav pane.
    pub(crate) explorer_tree: bool,
    /// Command palette / search window opacity, as a percent (20–100). Lower is
    /// more see-through; the default is nearly opaque so it doesn't read as a
    /// confusing floating pane over the explorer.
    pub(crate) palette_opacity: u8,
    /// Interface size in percent (UI_SCALE_MIN–UI_SCALE_MAX): scales text,
    /// rows, icons and spacing everywhere. 100 is the original size.
    pub(crate) ui_scale: u8,
    /// Show dotfiles (.DS_Store, .git, …). Off by default, like Finder.
    pub(crate) show_hidden: bool,
    /// Open Settings as a tab in the main window instead of its own window.
    pub(crate) settings_in_tab: bool,
    /// Require a double-click to open a folder in the list/icon views (a single
    /// click only selects it), like Finder. Off by default: a click opens.
    pub(crate) double_click_folders: bool,
    /// Return opens the selected item (folders enter, files open) instead of
    /// renaming it, like orthodox / Windows file managers. Off: Finder-style.
    pub(crate) enter_opens: bool,
    /// "Group by Kind" in the List view (sections per kind). Global: applies to
    /// every tab and pane, and survives restarts.
    pub(crate) group_by_kind: bool,
    /// Open the window at the size it had when Shuffle last quit, instead of
    /// the fixed `window_w` × `window_h` below.
    pub(crate) window_remember: bool,
    /// Launch window size in points (used when `window_remember` is off).
    pub(crate) window_w: u16,
    pub(crate) window_h: u16,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            terminal: false,
            term_follow: true,
            term_caret_block: false,
            term_caret_blink: false,
            term_cmd_bksp: TermDelete::Line,
            term_alt_bksp: TermDelete::Word,
            term_ctrl_bksp: TermDelete::Word,
            term_font_size: TERM_FONT_SIZE_DEFAULT,
            term_lines: TERM_LINES_DEFAULT,
            preview: false,
            preview_pages: true,
            info: false,
            show_parent: true,
            sidebar_collapsed: false,
            recent_limit: 3,
            palette_history: false,
            groups_enabled: false,
            show_filter_button: true,
            show_fps: false,
            script_actions: false,
            ssh_use_system: true,
            ssh_configured: false,
            ssh_config_hosts: true,
            ssh_native: true,
            waterfall: false,
            explorer_tree: false,
            palette_opacity: 92,
            ui_scale: 100,
            show_hidden: false,
            settings_in_tab: false,
            double_click_folders: false,
            enter_opens: false,
            group_by_kind: false,
            window_remember: false,
            window_w: WINDOW_W_DEFAULT,
            window_h: WINDOW_H_DEFAULT,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PrefsGlobal(pub(crate) Prefs);
impl gpui::Global for PrefsGlobal {}

thread_local! {
    static ACTIVE_PREFS: RefCell<Prefs> = const { RefCell::new(Prefs {
        terminal: false,
        term_follow: true,
        term_caret_block: false,
        term_caret_blink: false,
        term_cmd_bksp: TermDelete::Line,
        term_alt_bksp: TermDelete::Word,
        term_ctrl_bksp: TermDelete::Word,
        term_font_size: TERM_FONT_SIZE_DEFAULT,
        term_lines: TERM_LINES_DEFAULT,
        preview: false,
        preview_pages: true,
        info: false,
        show_parent: true,
        sidebar_collapsed: false,
        recent_limit: 3,
        palette_history: false,
        groups_enabled: false,
        show_filter_button: true,
        show_fps: false,
        script_actions: false,
        ssh_use_system: true,
        ssh_configured: false,
        ssh_config_hosts: true,
        ssh_native: true,
        waterfall: false,
        explorer_tree: false,
        palette_opacity: 92,
        ui_scale: 100,
        show_hidden: false,
        settings_in_tab: false,
        double_click_folders: false,
        enter_opens: false,
        group_by_kind: false,
        window_remember: false,
        window_w: WINDOW_W_DEFAULT,
        window_h: WINDOW_H_DEFAULT,
    }) };
}

// ----- interface size --------------------------------------------------------

/// Interface size limits and step, in percent (Settings › Customization).
pub(crate) const UI_SCALE_MIN: u8 = 70;
pub(crate) const UI_SCALE_MAX: u8 = 130;
const UI_SCALE_STEP: u8 = 5;

/// The interface size as a factor (1.0 = 100%), mirrored from `Prefs::ui_scale`
/// so every `px()` call can read it cheaply. Stored as f32 bits.
static UI_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

pub(crate) fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE_BITS.load(Ordering::Relaxed))
}

fn set_ui_scale(pct: u8) {
    let pct = pct.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
    UI_SCALE_BITS.store((pct as f32 / 100.0).to_bits(), Ordering::Relaxed);
}

/// Layout pixels. Sizes in this file are written for 100% and scaled here, so
/// the whole interface follows the Interface size setting. State that holds a
/// size (sidebar width, column widths, scroll targets…) is in the same units.
pub(crate) fn px(v: f32) -> Pixels {
    gpui::px(v * ui_scale())
}

/// Window pixels as given, unscaled (window sizes, rem size).
pub(crate) fn real_px(v: f32) -> Pixels {
    gpui::px(v)
}

/// A window-pixel measurement (mouse position, element bounds, scroll offset)
/// in layout units, so it can be mixed with sizes from `px()`.
pub(crate) fn lu(p: Pixels) -> f32 {
    f32::from(p) / ui_scale()
}

/// GPUI's default rem (16px), scaled, so `text_sm()`, `p_2()`, `gap_1()`… and
/// other rem-based sizes follow the Interface size setting too.
pub(crate) fn apply_ui_scale(window: &mut Window) {
    window.set_rem_size(real_px(16.0 * ui_scale()));
}

/// Step the interface size by `dir` steps (±1), or back to 100% when `dir` is 0.
pub(crate) fn step_ui_scale(dir: i16, cx: &mut App) {
    let mut np = prefs();
    let next = if dir == 0 {
        100
    } else {
        (np.ui_scale as i16 + dir * UI_SCALE_STEP as i16).clamp(UI_SCALE_MIN as i16, UI_SCALE_MAX as i16) as u8
    };
    if next != np.ui_scale {
        np.ui_scale = next;
        apply_prefs(np, cx);
    }
}

/// The active preferences. Read this anywhere in render code.
pub(crate) fn prefs() -> Prefs {
    ACTIVE_PREFS.with(|p| *p.borrow())
}

/// The command palette's background alpha (0–255) from the opacity pref.
pub(crate) fn palette_alpha() -> u32 {
    let pct = prefs().palette_opacity.clamp(20, 100) as u32;
    pct * 255 / 100
}

/// `Prefs::ssh_use_system`, readable from background threads (prefs() is
/// per-thread), for remote operations that run off the main thread.
pub(crate) static SSH_USE_SYSTEM: AtomicBool = AtomicBool::new(true);

pub(crate) fn ssh_use_system() -> bool {
    SSH_USE_SYSTEM.load(Ordering::Relaxed)
}

pub(crate) fn set_active_prefs(p: Prefs) {
    ssh::ENABLED.store(p.ssh_native, Ordering::Relaxed);
    SSH_USE_SYSTEM.store(p.ssh_use_system, Ordering::Relaxed);
    set_ui_scale(p.ui_scale);
    ACTIVE_PREFS.with(|c| *c.borrow_mut() = p);
}

/// Apply prefs everywhere: update the render copy, persist, store in the global.
pub(crate) fn apply_prefs(p: Prefs, cx: &mut App) {
    SHOW_HIDDEN.store(p.show_hidden, Ordering::Relaxed);
    set_active_prefs(p);
    save_prefs(&p);
    cx.set_global(PrefsGlobal(p));
    cx.refresh_windows();
}

/// Persist feature prefs as `key=bool` lines.
fn save_prefs(p: &Prefs) {
    if let Some(file) = config_file("prefs.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "terminal={}\nterm_follow={}\nterm_caret_block={}\nterm_caret_blink={}\nterm_cmd_bksp={}\nterm_alt_bksp={}\nterm_ctrl_bksp={}\nterm_font_size={}\nterm_lines={}\npreview={}\npreview_pages={}\ninfo={}\nshow_parent={}\nsidebar_collapsed={}\nrecent_limit={}\npalette_history={}\ngroups_enabled={}\nshow_filter_button={}\nshow_fps={}\nscript_actions={}\nssh_use_system={}\nssh_configured={}\nssh_config_hosts={}\nssh_native={}\nwaterfall={}\npalette_opacity={}\nshow_hidden={}\nsettings_in_tab={}\ndouble_click_folders={}\nenter_opens={}\ngroup_by_kind={}\nexplorer_tree={}\nwindow_remember={}\nwindow_w={}\nwindow_h={}\nui_scale={}\n",
            p.terminal, p.term_follow, p.term_caret_block, p.term_caret_blink, p.term_cmd_bksp.key(), p.term_alt_bksp.key(), p.term_ctrl_bksp.key(), p.term_font_size, p.term_lines, p.preview, p.preview_pages, p.info, p.show_parent, p.sidebar_collapsed, p.recent_limit, p.palette_history, p.groups_enabled, p.show_filter_button, p.show_fps, p.script_actions, p.ssh_use_system, p.ssh_configured, p.ssh_config_hosts, p.ssh_native, p.waterfall, p.palette_opacity, p.show_hidden, p.settings_in_tab, p.double_click_folders, p.enter_opens, p.group_by_kind, p.explorer_tree, p.window_remember, p.window_w, p.window_h, p.ui_scale
        );
        let _ = fs::write(&file, body);
    }
}

/// Load feature prefs, defaulting everything to off.
pub(crate) fn load_prefs() -> Prefs {
    let mut p = Prefs::default();
    if let Some(file) = config_file("prefs.txt") {
        if let Ok(s) = fs::read_to_string(&file) {
            for line in s.lines() {
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let on = v.trim() == "true";
                match k.trim() {
                    "terminal" => p.terminal = on,
                    "term_follow" => p.term_follow = on,
                    "term_caret_block" => p.term_caret_block = on,
                    "term_caret_blink" => p.term_caret_blink = on,
                    "term_cmd_bksp" => {
                        if let Some(d) = TermDelete::from_key(v.trim()) {
                            p.term_cmd_bksp = d;
                        }
                    }
                    "term_alt_bksp" => {
                        if let Some(d) = TermDelete::from_key(v.trim()) {
                            p.term_alt_bksp = d;
                        }
                    }
                    "term_ctrl_bksp" => {
                        if let Some(d) = TermDelete::from_key(v.trim()) {
                            p.term_ctrl_bksp = d;
                        }
                    }
                    "term_font_size" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            p.term_font_size = n.clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX);
                        }
                    }
                    "term_lines" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            p.term_lines = n.clamp(TERM_LINES_MIN, TERM_LINES_MAX);
                        }
                    }
                    "preview" => p.preview = on,
                    "preview_pages" => p.preview_pages = on,
                    "info" => p.info = on,
                    "show_parent" => p.show_parent = on,
                    "sidebar_collapsed" => p.sidebar_collapsed = on,
                    "recent_limit" => {
                        if let Ok(n) = v.trim().parse::<usize>() {
                            p.recent_limit = n.min(RECENTS_CAP);
                        }
                    }
                    "palette_history" => p.palette_history = on,
                    "groups_enabled" => p.groups_enabled = on,
                    "show_filter_button" => p.show_filter_button = on,
                    "show_fps" => p.show_fps = on,
                    "script_actions" => p.script_actions = on,
                    "ssh_use_system" => p.ssh_use_system = on,
                    "ssh_configured" => p.ssh_configured = on,
                    "ssh_config_hosts" => p.ssh_config_hosts = on,
                    "ssh_native" => p.ssh_native = on,
                    "waterfall" => p.waterfall = on,
                    "show_hidden" => p.show_hidden = on,
                    "settings_in_tab" => p.settings_in_tab = on,
                    "double_click_folders" => p.double_click_folders = on,
                    "enter_opens" => p.enter_opens = on,
                    "group_by_kind" => p.group_by_kind = on,
                    "explorer_tree" => p.explorer_tree = on,
                    "palette_opacity" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            p.palette_opacity = n.clamp(20, 100);
                        }
                    }
                    "window_remember" => p.window_remember = on,
                    "window_w" => {
                        if let Ok(n) = v.trim().parse::<u16>() {
                            p.window_w = n.clamp(WINDOW_W_MIN, WINDOW_W_MAX);
                        }
                    }
                    "window_h" => {
                        if let Ok(n) = v.trim().parse::<u16>() {
                            p.window_h = n.clamp(WINDOW_H_MIN, WINDOW_H_MAX);
                        }
                    }
                    "ui_scale" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            p.ui_scale = n.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    p
}
