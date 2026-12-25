//! Actions that can be bound to keys, their defaults, and keymap.txt.

use crate::*;

// ----- keybindings -----------------------------------------------------------

/// Every rebindable action.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum KeyAction {
    CommandPalette,
    Search,
    NewTab,
    CloseTab,
    Find,
    SelectAll,
    NewFile,
    NewFolder,
    Rename,
    CopyPath,
    Duplicate,
    MakeAlias,
    MakeSymlink,
    Compress,
    MoveToTrash,
    RevealInFinder,
    Open,
    Refresh,
    SwitchPane,
    FlatView,
    Share,
    GetInfo,
    BatchRename,
    Undo,
    Redo,
    ToggleHidden,
    CopyFiles,
    CutFiles,
    PasteFiles,
    PasteMove,
    GoParent,
    OpenNewTab,
    Back,
    Forward,
    DeletePermanently,
    ViewList,
    ViewIcons,
    ViewColumns,
    ViewGallery,
    GoTo,
    GoHome,
    GoDesktop,
    GoDownloads,
    GoDocuments,
    GoApplications,
    NextTab,
    PrevTab,
    QuickLook,
    ShortcutHelp,
    PreviewScrollUp,
    PreviewScrollDown,
    PreviewZoomIn,
    PreviewZoomOut,
    PreviewZoomReset,
    UiZoomIn,
    UiZoomOut,
    UiZoomReset,
    // Command-palette (Cmd+P) text editing. These act only while the palette is
    // open, so they're excluded from the normal (global) key dispatch.
    PaletteCursorStart,
    PaletteCursorEnd,
    PaletteSelectAll,
    PaletteDeleteToStart,
    PaletteHistoryPrev,
    PaletteHistoryNext,
}

impl KeyAction {
    pub(crate) const ALL: &'static [KeyAction] = &[
        KeyAction::CommandPalette,
        KeyAction::Search,
        KeyAction::NewTab,
        KeyAction::CloseTab,
        KeyAction::Find,
        KeyAction::SelectAll,
        KeyAction::NewFile,
        KeyAction::NewFolder,
        KeyAction::Rename,
        KeyAction::CopyPath,
        KeyAction::Duplicate,
        KeyAction::MakeAlias,
        KeyAction::MakeSymlink,
        KeyAction::Compress,
        KeyAction::MoveToTrash,
        KeyAction::RevealInFinder,
        KeyAction::Open,
        KeyAction::Refresh,
        KeyAction::SwitchPane,
        KeyAction::FlatView,
        KeyAction::Share,
        KeyAction::GetInfo,
        KeyAction::BatchRename,
        KeyAction::Undo,
        KeyAction::Redo,
        KeyAction::ToggleHidden,
        KeyAction::CopyFiles,
        KeyAction::CutFiles,
        KeyAction::PasteFiles,
        KeyAction::PasteMove,
        KeyAction::GoParent,
        KeyAction::OpenNewTab,
        KeyAction::Back,
        KeyAction::Forward,
        KeyAction::DeletePermanently,
        KeyAction::ViewList,
        KeyAction::ViewIcons,
        KeyAction::ViewColumns,
        KeyAction::ViewGallery,
        KeyAction::GoTo,
        KeyAction::GoHome,
        KeyAction::GoDesktop,
        KeyAction::GoDownloads,
        KeyAction::GoDocuments,
        KeyAction::GoApplications,
        KeyAction::NextTab,
        KeyAction::PrevTab,
        KeyAction::QuickLook,
        KeyAction::ShortcutHelp,
        KeyAction::PreviewScrollUp,
        KeyAction::PreviewScrollDown,
        KeyAction::PreviewZoomIn,
        KeyAction::PreviewZoomOut,
        KeyAction::PreviewZoomReset,
        KeyAction::UiZoomIn,
        KeyAction::UiZoomOut,
        KeyAction::UiZoomReset,
        KeyAction::PaletteCursorStart,
        KeyAction::PaletteCursorEnd,
        KeyAction::PaletteSelectAll,
        KeyAction::PaletteDeleteToStart,
        KeyAction::PaletteHistoryPrev,
        KeyAction::PaletteHistoryNext,
    ];

    /// Palette actions apply only inside the Cmd+P palette (skipped by the
    /// normal global key dispatch).
    pub(crate) fn is_palette(self) -> bool {
        matches!(
            self,
            KeyAction::PaletteCursorStart
                | KeyAction::PaletteCursorEnd
                | KeyAction::PaletteSelectAll
                | KeyAction::PaletteDeleteToStart
                | KeyAction::PaletteHistoryPrev
                | KeyAction::PaletteHistoryNext
        )
    }

    pub(crate) fn id(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap()
    }

    /// Stable key used for persistence.
    pub(crate) fn key(self) -> &'static str {
        match self {
            KeyAction::CommandPalette => "command_palette",
            KeyAction::Search => "search",
            KeyAction::NewTab => "new_tab",
            KeyAction::CloseTab => "close_tab",
            KeyAction::Find => "find",
            KeyAction::SelectAll => "select_all",
            KeyAction::NewFile => "new_file",
            KeyAction::NewFolder => "new_folder",
            KeyAction::Rename => "rename",
            KeyAction::CopyPath => "copy_path",
            KeyAction::Duplicate => "duplicate",
            KeyAction::MakeAlias => "make_alias",
            KeyAction::MakeSymlink => "make_symlink",
            KeyAction::Compress => "compress",
            KeyAction::MoveToTrash => "move_to_trash",
            KeyAction::RevealInFinder => "reveal_in_finder",
            KeyAction::Open => "open",
            KeyAction::Refresh => "refresh",
            KeyAction::SwitchPane => "switch_pane",
            KeyAction::FlatView => "flat_view",
            KeyAction::Share => "share",
            KeyAction::GetInfo => "get_info",
            KeyAction::BatchRename => "batch_rename",
            KeyAction::Undo => "undo",
            KeyAction::Redo => "redo",
            KeyAction::ToggleHidden => "toggle_hidden",
            KeyAction::CopyFiles => "copy_files",
            KeyAction::CutFiles => "cut_files",
            KeyAction::PasteFiles => "paste_files",
            KeyAction::PasteMove => "paste_move",
            KeyAction::GoParent => "go_parent",
            KeyAction::OpenNewTab => "open_new_tab",
            KeyAction::Back => "back",
            KeyAction::Forward => "forward",
            KeyAction::DeletePermanently => "delete_permanently",
            KeyAction::ViewList => "view_list",
            KeyAction::ViewIcons => "view_icons",
            KeyAction::ViewColumns => "view_columns",
            KeyAction::ViewGallery => "view_gallery",
            KeyAction::GoTo => "go_to",
            KeyAction::GoHome => "go_home",
            KeyAction::GoDesktop => "go_desktop",
            KeyAction::GoDownloads => "go_downloads",
            KeyAction::GoDocuments => "go_documents",
            KeyAction::GoApplications => "go_applications",
            KeyAction::NextTab => "next_tab",
            KeyAction::PrevTab => "prev_tab",
            KeyAction::QuickLook => "quick_look",
            KeyAction::ShortcutHelp => "shortcut_help",
            KeyAction::PreviewScrollUp => "preview_scroll_up",
            KeyAction::PreviewScrollDown => "preview_scroll_down",
            KeyAction::PreviewZoomIn => "preview_zoom_in",
            KeyAction::PreviewZoomOut => "preview_zoom_out",
            KeyAction::PreviewZoomReset => "preview_zoom_reset",
            KeyAction::UiZoomIn => "ui_zoom_in",
            KeyAction::UiZoomOut => "ui_zoom_out",
            KeyAction::UiZoomReset => "ui_zoom_reset",
            KeyAction::PaletteCursorStart => "palette_cursor_start",
            KeyAction::PaletteCursorEnd => "palette_cursor_end",
            KeyAction::PaletteSelectAll => "palette_select_all",
            KeyAction::PaletteDeleteToStart => "palette_delete_to_start",
            KeyAction::PaletteHistoryPrev => "palette_history_prev",
            KeyAction::PaletteHistoryNext => "palette_history_next",
        }
    }

    /// A fixed (non-rebindable) key that also runs this action, shown under its
    /// label in Settings so it isn't a hidden default.
    pub(crate) fn builtin_hint(self) -> Option<&'static str> {
        match self {
            KeyAction::MoveToTrash => Some(tr("Also ⌦ (forward delete, fn⌫)")),
            KeyAction::GoParent => Some(tr("Also ⌫")),
            _ => None,
        }
    }

    /// Human label shown in Settings.
    pub(crate) fn label(self) -> &'static str {
        match self {
            KeyAction::CommandPalette => tr("Command palette"),
            KeyAction::Search => tr("Search (opens / closes the palette)"),
            KeyAction::NewTab => tr("New tab"),
            KeyAction::CloseTab => tr("Close tab"),
            KeyAction::Find => tr("Filter current folder"),
            KeyAction::SelectAll => tr("Select all"),
            KeyAction::NewFile => tr("New file"),
            KeyAction::NewFolder => tr("New folder"),
            KeyAction::Rename => tr("Rename"),
            KeyAction::CopyPath => tr("Copy path"),
            KeyAction::Duplicate => tr("Duplicate"),
            KeyAction::MakeAlias => tr("Make alias"),
            KeyAction::MakeSymlink => tr("Make symlink (in the other pane when split)"),
            KeyAction::Compress => tr("Compress"),
            KeyAction::MoveToTrash => tr("Move to Trash"),
            KeyAction::RevealInFinder => tr("Reveal in Finder"),
            KeyAction::Open => tr("Open"),
            KeyAction::Refresh => tr("Refresh (syncs cloud folders)"),
            KeyAction::SwitchPane => tr("Switch split pane"),
            KeyAction::FlatView => tr("Flat view: files in all subfolders on / off"),
            KeyAction::Share => tr("Share…"),
            KeyAction::GetInfo => tr("Get Info"),
            KeyAction::BatchRename => tr("Rename selected items…"),
            KeyAction::Undo => tr("Undo last file operation"),
            KeyAction::Redo => tr("Redo"),
            KeyAction::ToggleHidden => tr("Show / hide hidden files"),
            KeyAction::CopyFiles => tr("Copy files"),
            KeyAction::CutFiles => tr("Cut files (paste moves them)"),
            KeyAction::PasteFiles => tr("Paste files"),
            KeyAction::PasteMove => tr("Move pasted files here"),
            KeyAction::GoParent => tr("Enclosing folder"),
            KeyAction::OpenNewTab => tr("Open folder in new tab"),
            KeyAction::Back => tr("Back"),
            KeyAction::Forward => tr("Forward"),
            KeyAction::DeletePermanently => tr("Delete immediately…"),
            KeyAction::ViewList => tr("View as List"),
            KeyAction::ViewIcons => tr("View as Icons"),
            KeyAction::ViewColumns => tr("View as Columns"),
            KeyAction::ViewGallery => tr("View as Gallery"),
            KeyAction::GoTo => tr("Go to folder…"),
            KeyAction::GoHome => tr("Go to Home"),
            KeyAction::GoDesktop => tr("Go to Desktop"),
            KeyAction::GoDownloads => tr("Go to Downloads"),
            KeyAction::GoDocuments => tr("Go to Documents"),
            KeyAction::GoApplications => tr("Go to Applications"),
            KeyAction::NextTab => tr("Next tab"),
            KeyAction::PrevTab => tr("Previous tab"),
            KeyAction::QuickLook => tr("Quick Look"),
            KeyAction::ShortcutHelp => tr("Keyboard shortcuts"),
            KeyAction::PreviewScrollUp => tr("Scroll preview up"),
            KeyAction::PreviewScrollDown => tr("Scroll preview down"),
            KeyAction::PreviewZoomIn => tr("Zoom preview in"),
            KeyAction::PreviewZoomOut => tr("Zoom preview out"),
            KeyAction::PreviewZoomReset => tr("Zoom preview to fit"),
            KeyAction::UiZoomIn => tr("Larger interface"),
            KeyAction::UiZoomOut => tr("Smaller interface"),
            KeyAction::UiZoomReset => tr("Interface to 100%"),
            KeyAction::PaletteCursorStart => tr("Palette: cursor to start"),
            KeyAction::PaletteCursorEnd => tr("Palette: cursor to end"),
            KeyAction::PaletteSelectAll => tr("Palette: select all"),
            KeyAction::PaletteDeleteToStart => tr("Palette: delete to start"),
            KeyAction::PaletteHistoryPrev => tr("Palette: previous history"),
            KeyAction::PaletteHistoryNext => tr("Palette: next history"),
        }
    }

    /// Default keystroke (some actions are unbound by default).
    fn default_binding(self) -> Option<&'static str> {
        match self {
            KeyAction::CommandPalette => Some("cmd-p"),
            KeyAction::Search => Some("cmd-f"),
            KeyAction::NewTab => Some("cmd-t"),
            KeyAction::CloseTab => Some("cmd-w"),
            KeyAction::Find => Some("/"),
            KeyAction::SelectAll => Some("cmd-a"),
            KeyAction::Refresh => Some("cmd-r"),
            KeyAction::SwitchPane => Some("alt-tab"),
            KeyAction::Share => Some("cmd-shift-s"),
            KeyAction::GetInfo => Some("cmd-i"),
            KeyAction::BatchRename => Some("cmd-shift-r"),
            KeyAction::Undo => Some("cmd-z"),
            KeyAction::Redo => Some("cmd-shift-z"),
            // gpui reports ⇧⌘. as "cmd->" (shifted punctuation keeps no ⇧).
            KeyAction::ToggleHidden => Some("cmd->"),
            KeyAction::Open => Some("cmd-down"),
            KeyAction::MoveToTrash => Some("cmd-backspace"),
            KeyAction::NewFolder => Some("cmd-shift-n"),
            KeyAction::Duplicate => Some("cmd-d"),
            KeyAction::Rename => Some("f2"),
            KeyAction::CopyFiles => Some("cmd-c"),
            KeyAction::CutFiles => Some("cmd-x"),
            KeyAction::PasteFiles => Some("cmd-v"),
            KeyAction::PasteMove => Some("cmd-alt-v"),
            KeyAction::GoParent => Some("cmd-up"),
            KeyAction::OpenNewTab => Some("cmd-enter"),
            KeyAction::Back => Some("cmd-["),
            KeyAction::Forward => Some("cmd-]"),
            KeyAction::DeletePermanently => Some("cmd-alt-backspace"),
            KeyAction::ViewList => Some("cmd-1"),
            KeyAction::ViewIcons => Some("cmd-2"),
            KeyAction::ViewColumns => Some("cmd-3"),
            KeyAction::ViewGallery => Some("cmd-4"),
            KeyAction::GoTo => Some("cmd-shift-g"),
            KeyAction::GoHome => Some("cmd-shift-h"),
            KeyAction::GoDesktop => Some("cmd-shift-d"),
            KeyAction::GoDownloads => Some("cmd-alt-l"),
            KeyAction::GoDocuments => Some("cmd-shift-o"),
            KeyAction::GoApplications => Some("cmd-shift-a"),
            KeyAction::NextTab => Some("ctrl-tab"),
            KeyAction::PrevTab => Some("ctrl-shift-tab"),
            KeyAction::QuickLook => Some("cmd-y"),
            KeyAction::ShortcutHelp => Some("f1"),
            KeyAction::PreviewScrollUp => Some("alt-up"),
            KeyAction::PreviewScrollDown => Some("alt-down"),
            KeyAction::PreviewZoomIn => Some("cmd-="),
            KeyAction::PreviewZoomOut => Some("cmd--"),
            KeyAction::PreviewZoomReset => Some("cmd-0"),
            KeyAction::UiZoomIn => Some("cmd-ctrl-="),
            KeyAction::UiZoomOut => Some("cmd-ctrl--"),
            KeyAction::UiZoomReset => Some("cmd-ctrl-0"),
            KeyAction::PaletteCursorStart => Some("cmd-left"),
            KeyAction::PaletteCursorEnd => Some("cmd-right"),
            KeyAction::PaletteSelectAll => Some("cmd-a"),
            KeyAction::PaletteDeleteToStart => Some("ctrl-u"),
            KeyAction::PaletteHistoryPrev => Some("up"),
            KeyAction::PaletteHistoryNext => Some("down"),
            _ => None,
        }
    }
}

/// The active key bindings (one optional keystroke per action).
#[derive(Clone)]
pub(crate) struct Keymap {
    binds: Vec<Option<String>>,
}

impl Keymap {
    pub(crate) fn defaults() -> Self {
        Keymap {
            binds: KeyAction::ALL
                .iter()
                .map(|a| a.default_binding().map(String::from))
                .collect(),
        }
    }
    pub(crate) fn get(&self, a: KeyAction) -> Option<&str> {
        self.binds[a.id()].as_deref()
    }
    pub(crate) fn set(&mut self, a: KeyAction, b: Option<String>) {
        self.binds[a.id()] = b;
    }
    /// Other actions that share `a`'s keystroke in the same context (the
    /// palette's editing keys only act while it's open, so they never clash
    /// with browsing keys), plus a note when it shadows a fixed browsing key.
    pub(crate) fn conflicts(&self, a: KeyAction) -> (Vec<KeyAction>, Option<&'static str>) {
        let Some(ks) = self.get(a) else { return (Vec::new(), None) };
        let others = KeyAction::ALL
            .iter()
            .copied()
            .filter(|o| *o != a && o.is_palette() == a.is_palette() && self.get(*o) == Some(ks))
            .collect();
        // Keys the browser handles itself (they lose to a binding).
        const FIXED: &[(&str, &str)] = &[
            ("space", tn!("Space (Quick Look)")),
            ("shift-space", tn!("⇧Space (preview pane)")),
            ("enter", tn!("↩ (rename / open)")),
            ("backspace", tn!("⌫ (enclosing folder)")),
            ("delete", tn!("fn⌫ (Move to Trash)")),
            ("escape", tn!("Esc (clear selection)")),
            ("up", "↑"),
            ("down", "↓"),
            ("left", "←"),
            ("right", "→"),
            ("home", "Home"),
            ("end", "End"),
            ("pageup", "PgUp"),
            ("pagedown", "PgDn"),
        ];
        let fixed = if a.is_palette() { None } else { FIXED.iter().find(|(k, _)| *k == ks).map(|(_, l)| tr(l)) };
        (others, fixed)
    }

    /// The action bound to keystroke `ks`, if any.
    pub(crate) fn action_for(&self, ks: &str) -> Option<KeyAction> {
        KeyAction::ALL.iter().copied().find(|a| self.get(*a) == Some(ks))
    }
}

#[derive(Clone)]
pub(crate) struct KeymapGlobal(pub(crate) Keymap);
impl gpui::Global for KeymapGlobal {}

thread_local! {
    static ACTIVE_KEYMAP: RefCell<Keymap> = RefCell::new(Keymap::defaults());
}

pub(crate) fn keymap() -> Keymap {
    ACTIVE_KEYMAP.with(|k| k.borrow().clone())
}

pub(crate) fn set_active_keymap(k: Keymap) {
    ACTIVE_KEYMAP.with(|c| *c.borrow_mut() = k);
}

pub(crate) fn apply_keymap(k: Keymap, cx: &mut App) {
    set_active_keymap(k.clone());
    save_keymap(&k);
    cx.set_global(KeymapGlobal(k));
    cx.refresh_windows();
}

/// Whether `c` counts as part of a "word" for Option+Arrow navigation.
/// Only alphanumerics are word characters, so separators like `_`, `-`, `.`,
/// `/` and spaces are boundaries — e.g. in "helix_vault" a word jump lands on
/// "vault".
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Char index of the word boundary to the LEFT of `cursor` in `s`: skip any
/// separators immediately left of the cursor, then skip the word before them.
pub(crate) fn prev_word_boundary(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = cursor.min(chars.len());
    while i > 0 && !is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    i
}

/// Char index of the word boundary to the RIGHT of `cursor` in `s`: skip any
/// separators at the cursor, then skip the following word.
pub(crate) fn next_word_boundary(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    let mut i = cursor.min(len);
    while i < len && !is_word_char(chars[i]) {
        i += 1;
    }
    while i < len && is_word_char(chars[i]) {
        i += 1;
    }
    i
}

/// Byte offset of char index `i` in `s` (or `s.len()` if past the end).
pub(crate) fn char_byte(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map(|(b, _)| b).unwrap_or(s.len())
}

/// Canonical string for a keystroke, e.g. "cmd-shift-p" or "/".
pub(crate) fn canon_keystroke(ks: &gpui::Keystroke) -> String {
    let m = &ks.modifiers;
    let mut s = String::new();
    if m.platform {
        s.push_str("cmd-");
    }
    if m.control {
        s.push_str("ctrl-");
    }
    if m.alt {
        s.push_str("alt-");
    }
    if m.shift {
        s.push_str("shift-");
    }
    s.push_str(&ks.key);
    s
}

/// Persist the keymap as `action=keystroke` lines (empty = unbound).
fn save_keymap(k: &Keymap) {
    if let Some(file) = config_file("keymap.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut body = String::from(KEYMAP_VERSION_LINE);
        body.push('\n');
        body.extend(KeyAction::ALL.iter().map(|a| format!("{}={}\n", a.key(), k.get(*a).unwrap_or(""))));
        let _ = fs::write(&file, body);
    }
}

/// Load the keymap, starting from defaults and applying saved overrides.
/// First line of keymap.txt since v2. Files without it come from before
/// most actions had defaults: there an empty value just meant "unbound by
/// default", so it's ignored rather than unbinding the new default.
const KEYMAP_VERSION_LINE: &str = "#v2";

pub(crate) fn load_keymap() -> Keymap {
    let mut k = Keymap::defaults();
    if let Some(file) = config_file("keymap.txt") {
        if let Ok(s) = fs::read_to_string(&file) {
            let versioned = s.lines().next() == Some(KEYMAP_VERSION_LINE);
            for line in s.lines() {
                let Some((name, val)) = line.split_once('=') else {
                    continue;
                };
                if let Some(a) = KeyAction::ALL.iter().copied().find(|a| a.key() == name.trim()) {
                    let v = val.trim();
                    if v.is_empty() && !versioned {
                        continue;
                    }
                    k.set(a, if v.is_empty() { None } else { Some(v.to_string()) });
                }
            }
        }
    }
    k
}
