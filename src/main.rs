//! Shuffle — a fast, snappy file manager for Apple Silicon Macs.
//!
//! Milestone 2: a left sidebar of shortcuts.
//! - Recent: directories visited recently (tracked + persisted, most-recent first).
//! - Bookmarks: user-pinned directories (the "+" pins the current folder).
//! - Favorites: Applications, Pictures, Documents, Downloads.
//! - Locations: Macintosh HD (/) and the current user's home directory.
//! Clicking any item navigates the main listing. The active location is
//! highlighted. State lives in ~/Library/Application Support/Shuffle/.

mod ssh;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use gpui::{
    actions, anchored, div, ease_out_quint, img, point, prelude::*, relative, rgb, rgba, size, ElementInputHandler,
    EntityInputHandler, UTF16Selection,
    uniform_list, Animation, AnimationExt, AnyElement, App,
    Application, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle, ElementId, Entity, ExternalPaths, FocusHandle, FontWeight, ImageSource,
    KeyBinding, KeyDownEvent, Menu, MenuItem, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit,
    PathPromptOptions, Rgba,
    HighlightStyle, RenderImage, ScrollHandle, ScrollStrategy, ScrollWheelEvent, SharedString, StyledText, TitlebarOptions,
    Pixels, UniformListScrollHandle, Window, WindowBounds, WindowOptions,
};
use objc2::runtime::NSObjectProtocol;
use objc2::{define_class, AllocAnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSBitmapImageRep, NSCompositingOperation, NSDeviceRGBColorSpace, NSDraggingContext,
    NSDraggingSession, NSDraggingSource, NSDragOperation, NSGraphicsContext, NSImage,
    NSPDFImageRep, NSWorkspace,
};
use objc2_foundation::{NSData, NSFileManager, NSObject, NSString, NSURL};
use rayon::prelude::*;

mod remote;
use remote::*;
mod mtp;
use mtp::*;
mod folder_access;
use folder_access::*;
mod finder_favorites;
use finder_favorites::*;
mod settings;
use settings::*;
mod updater;
use updater::*;
mod search;
use search::*;
mod sftp;
use sftp::*;
mod transfer;
use transfer::*;
mod theme;
use theme::*;

const RECENTS_CAP: usize = 12;

// Menu-bar actions. About/OpenSettings/Quit are app-level; the rest are dispatched to
// the focused explorer window and handled in `Shuffle::render`'s root.
actions!(shuffle, [About, OpenSettings, Quit]);
actions!(
    shuffle,
    [
        NewTab,
        NewFolder,
        CloseTab,
        MoveToTrash,
        ViewList,
        ViewIcons,
        ViewColumns,
        ViewGallery,
        ToggleSidebar,
        GoBack,
        GoForward,
        GoHome,
        GoApplications,
        GoComputer,
        FocusSearch,
    ]
);

// ----- feature preferences (the General tab toggles) -------------------------

/// User-toggleable features.
#[derive(Clone, Copy)]
struct Prefs {
    /// Show a terminal-style command input at the bottom of the explorer.
    terminal: bool,
    /// Also show a scrollback of what you've typed / command output.
    term_history: bool,
    /// Show a file preview in the inspector when a file is selected.
    preview: bool,
    /// Show ‹ › page arrows on multi-page PDF previews in the inspector.
    preview_pages: bool,
    /// Show file information in the inspector when a file is selected.
    info: bool,
    /// Show the leading ".." row that goes up one level.
    show_parent: bool,
    /// Collapse the left sidebar to an icon-only rail.
    sidebar_collapsed: bool,
    /// How many Recents to show in the sidebar (0 hides the section).
    recent_limit: usize,
    /// Give the command palette (Cmd+P) its own Up/Down query history.
    palette_history: bool,
    /// Enable custom sidebar "groups" of files/folders.
    groups_enabled: bool,
    /// Show the always-on "Filter" pill in the bottom-right (/ still works).
    show_filter_button: bool,
    /// Show a live frame-rate meter in the top-right (debug; costs some CPU).
    show_fps: bool,
    /// Run user shell-script actions from the Scripts folder in menus.
    script_actions: bool,
    /// SFTP auth: true = delegate to the user's ~/.ssh (config/keys/known_hosts);
    /// false = use the explicit key path saved per server.
    ssh_use_system: bool,
    /// Whether the user has made the first-run SFTP auth choice yet.
    ssh_configured: bool,
    /// List the hosts from ~/.ssh/config under Servers in the sidebar.
    ssh_config_hosts: bool,
    /// Connect with the built-in SSH engine (off = the `ssh`/`sftp` commands).
    ssh_native: bool,
    /// Show the expandable "waterfall" folder tree at the bottom of the sidebar.
    waterfall: bool,
    /// Explorer-style sidebar: every folder row gets a disclosure triangle to
    /// expand its subfolders in place, plus a "This Mac" section (home + boot
    /// disk) that reveals the open folder — like the Windows Explorer nav pane.
    explorer_tree: bool,
    /// Command palette / search window opacity, as a percent (20–100). Lower is
    /// more see-through; the default is nearly opaque so it doesn't read as a
    /// confusing floating pane over the explorer.
    palette_opacity: u8,
    /// Interface size in percent (UI_SCALE_MIN–UI_SCALE_MAX): scales text,
    /// rows, icons and spacing everywhere. 100 is the original size.
    ui_scale: u8,
    /// Show dotfiles (.DS_Store, .git, …). Off by default, like Finder.
    show_hidden: bool,
    /// Open Settings as a tab in the main window instead of its own window.
    settings_in_tab: bool,
    /// Require a double-click to open a folder in the list/icon views (a single
    /// click only selects it), like Finder. Off by default: a click opens.
    double_click_folders: bool,
    /// Return opens the selected item (folders enter, files open) instead of
    /// renaming it, like orthodox / Windows file managers. Off: Finder-style.
    enter_opens: bool,
    /// "Group by Kind" in the List view (sections per kind). Global: applies to
    /// every tab and pane, and survives restarts.
    group_by_kind: bool,
    /// Open the window at the size it had when Shuffle last quit, instead of
    /// the fixed `window_w` × `window_h` below.
    window_remember: bool,
    /// Launch window size in points (used when `window_remember` is off).
    window_w: u16,
    window_h: u16,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            terminal: false,
            term_history: false,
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
struct PrefsGlobal(Prefs);
impl gpui::Global for PrefsGlobal {}

thread_local! {
    static ACTIVE_PREFS: RefCell<Prefs> = const { RefCell::new(Prefs {
        terminal: false,
        term_history: false,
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
const UI_SCALE_MIN: u8 = 70;
const UI_SCALE_MAX: u8 = 130;
const UI_SCALE_STEP: u8 = 5;

/// The interface size as a factor (1.0 = 100%), mirrored from `Prefs::ui_scale`
/// so every `px()` call can read it cheaply. Stored as f32 bits.
static UI_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE_BITS.load(Ordering::Relaxed))
}

fn set_ui_scale(pct: u8) {
    let pct = pct.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
    UI_SCALE_BITS.store((pct as f32 / 100.0).to_bits(), Ordering::Relaxed);
}

/// Layout pixels. Sizes in this file are written for 100% and scaled here, so
/// the whole interface follows the Interface size setting. State that holds a
/// size (sidebar width, column widths, scroll targets…) is in the same units.
fn px(v: f32) -> Pixels {
    gpui::px(v * ui_scale())
}

/// Window pixels as given, unscaled (window sizes, rem size).
fn real_px(v: f32) -> Pixels {
    gpui::px(v)
}

/// A window-pixel measurement (mouse position, element bounds, scroll offset)
/// in layout units, so it can be mixed with sizes from `px()`.
fn lu(p: Pixels) -> f32 {
    f32::from(p) / ui_scale()
}

/// GPUI's default rem (16px), scaled, so `text_sm()`, `p_2()`, `gap_1()`… and
/// other rem-based sizes follow the Interface size setting too.
fn apply_ui_scale(window: &mut Window) {
    window.set_rem_size(real_px(16.0 * ui_scale()));
}

/// Step the interface size by `dir` steps (±1), or back to 100% when `dir` is 0.
fn step_ui_scale(dir: i16, cx: &mut App) {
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
fn prefs() -> Prefs {
    ACTIVE_PREFS.with(|p| *p.borrow())
}

/// The command palette's background alpha (0–255) from the opacity pref.
fn palette_alpha() -> u32 {
    let pct = prefs().palette_opacity.clamp(20, 100) as u32;
    pct * 255 / 100
}

/// `Prefs::ssh_use_system`, readable from background threads (prefs() is
/// per-thread), for remote operations that run off the main thread.
static SSH_USE_SYSTEM: AtomicBool = AtomicBool::new(true);

fn ssh_use_system() -> bool {
    SSH_USE_SYSTEM.load(Ordering::Relaxed)
}

fn set_active_prefs(p: Prefs) {
    ssh::ENABLED.store(p.ssh_native, Ordering::Relaxed);
    SSH_USE_SYSTEM.store(p.ssh_use_system, Ordering::Relaxed);
    set_ui_scale(p.ui_scale);
    ACTIVE_PREFS.with(|c| *c.borrow_mut() = p);
}

/// Apply prefs everywhere: update the render copy, persist, store in the global.
fn apply_prefs(p: Prefs, cx: &mut App) {
    SHOW_HIDDEN.store(p.show_hidden, Ordering::Relaxed);
    set_active_prefs(p);
    save_prefs(&p);
    cx.set_global(PrefsGlobal(p));
    cx.refresh_windows();
}

// ----- icon packs ------------------------------------------------------------

/// The active icon pack: a folder of images named `folder.png`, `file.png`, and
/// per-extension (e.g. `pdf.png`, `png.png`) that override macOS icons.
#[derive(Clone)]
struct IconPackGlobal(Option<PathBuf>);
impl gpui::Global for IconPackGlobal {}

thread_local! {
    static ACTIVE_ICON_PACK: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn icon_pack() -> Option<PathBuf> {
    ACTIVE_ICON_PACK.with(|p| p.borrow().clone())
}

fn set_active_icon_pack(p: Option<PathBuf>) {
    ACTIVE_ICON_PACK.with(|c| *c.borrow_mut() = p);
}

/// Apply an icon pack (or `None` to revert to macOS icons): persist, rebuild
/// icons, and notify the explorer window.
fn apply_icon_pack(p: Option<PathBuf>, cx: &mut App) {
    set_active_icon_pack(p.clone());
    save_icon_pack(&p);
    cx.set_global(IconPackGlobal(p));
    cx.refresh_windows();
}

// ----- menu style (right-click / dropdown menu appearance) -------------------

/// Customizable look of pop-up menus (right-click menu, dropdowns).
#[derive(Clone, Copy, PartialEq)]
struct MenuStyle {
    /// Menu background color.
    bg: u32,
    /// Menu text ("letter") color.
    text: u32,
    /// Background opacity, 0..=100 percent.
    opacity: u8,
    /// Menu font size in pixels.
    font_px: f32,
    /// True once the user picks explicit menu colors. While false, `bg`/`text`
    /// follow the active theme (so switching to a light theme lightens menus
    /// too); opacity and size are always user-controlled.
    custom: bool,
}

impl Default for MenuStyle {
    fn default() -> Self {
        let d = Theme::default();
        MenuStyle { bg: d.surface, text: d.text, opacity: 100, font_px: 14.0, custom: false }
    }
}

impl MenuStyle {
    /// Re-derive `bg`/`text` from the theme unless the user set explicit colors.
    fn follow_theme(&mut self, t: &Theme) {
        if !self.custom {
            self.bg = t.surface;
            self.text = t.text;
        }
    }
}

impl MenuStyle {
    /// The background as an rgba value with the configured opacity applied.
    fn bg_rgba(&self) -> Rgba {
        let a = (self.opacity.min(100) as u32 * 255) / 100;
        Theme::alpha(self.bg, a)
    }
}

#[derive(Clone, Copy)]
struct MenuStyleGlobal(MenuStyle);
impl gpui::Global for MenuStyleGlobal {}

thread_local! {
    static ACTIVE_MENU: RefCell<MenuStyle> = RefCell::new(MenuStyle::default());
}

fn menu_style() -> MenuStyle {
    ACTIVE_MENU.with(|m| *m.borrow())
}

fn set_active_menu(m: MenuStyle) {
    ACTIVE_MENU.with(|c| *c.borrow_mut() = m);
}

/// Apply a menu style everywhere: render copy, persist, global, repaint.
fn apply_menu_style(m: MenuStyle, cx: &mut App) {
    set_active_menu(m);
    save_menu_style(&m);
    cx.set_global(MenuStyleGlobal(m));
    cx.refresh_windows();
}

// ----- app icon background (the Dock icon) -----------------------------------

/// The default app icon (the exact bundle icon: blue folder on a light rounded
/// square with the standard macOS margin). We recolor only its background so a
/// customized icon keeps the identical size, shape, margin, and logo.
const ICON_BASE_PNG: &[u8] = include_bytes!("../icon_base.png");

/// How the app icon's background is drawn behind the logo.
#[derive(Clone, PartialEq)]
enum IconBg {
    /// Keep the built-in bundle icon (light) as-is.
    Default,
    /// Recolor the background to a solid color.
    Color(u32),
    /// Fill the background with a user-supplied image (copied to the config dir).
    Image(PathBuf),
}

thread_local! {
    static ACTIVE_ICON_BG: RefCell<IconBg> = const { RefCell::new(IconBg::Default) };
    /// Cached decoded preview icon: (config it was built for, decoded image).
    static ICON_PREVIEW: RefCell<Option<(IconBg, Option<Arc<RenderImage>>)>> =
        const { RefCell::new(None) };
}

fn icon_bg() -> IconBg {
    ACTIVE_ICON_BG.with(|b| b.borrow().clone())
}

fn set_active_icon_bg(b: IconBg) {
    ACTIVE_ICON_BG.with(|c| *c.borrow_mut() = b);
}

/// The decoded icon for the settings preview (recolored base, cached per config).
fn preview_icon_render() -> Option<Arc<RenderImage>> {
    let bg = icon_bg();
    ICON_PREVIEW.with(|c| {
        {
            let cache = c.borrow();
            if let Some((cached, render)) = cache.as_ref() {
                if *cached == bg {
                    return render.clone();
                }
            }
        }
        let render = match &bg {
            IconBg::Default => decode_icon(ICON_BASE_PNG),
            _ => compose_icon_png(&bg).and_then(|png| decode_icon(&png)),
        };
        *c.borrow_mut() = Some((bg, render.clone()));
        render
    })
}

/// Apply the icon background: update the render copy, persist, redraw the Dock
/// icon, and repaint (so the Settings preview updates).
fn apply_icon_bg(bg: IconBg, cx: &mut App) {
    set_active_icon_bg(bg.clone());
    save_icon_bg(&bg);
    refresh_dock_icon(&bg);
    cx.refresh_windows();
}

/// Recolor the base icon per `bg` and hand it to the Dock. `Default` leaves the
/// bundle's own icon untouched.
fn refresh_dock_icon(bg: &IconBg) {
    if matches!(bg, IconBg::Default) {
        return; // keep the built-in AppIcon.icns
    }
    if let Some(png) = compose_icon_png(bg) {
        set_dock_icon(&png);
    }
}

/// Whether a base-icon pixel belongs to the (light, low-saturation) background
/// rather than the (saturated blue) folder logo.
fn is_icon_background(r: u8, g: u8, b: u8) -> bool {
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    mx >= 200 && (mx - mn) <= 26
}

/// Build the customized icon PNG by recoloring ONLY the base icon's background,
/// preserving its exact shape, margin, corner radius, logo, and shading.
fn compose_icon_png(bg: &IconBg) -> Option<Vec<u8>> {
    use image::imageops;
    let mut base = image::load_from_memory(ICON_BASE_PNG).ok()?.to_rgba8();
    let (w, h) = base.dimensions();

    // For an image background, cover-fit it to the icon so each background pixel
    // has a source color.
    let bg_img = match bg {
        IconBg::Image(path) => {
            let img = image::open(path).ok()?.to_rgba8();
            let (iw, ih) = img.dimensions();
            let scale = (w as f32 / iw as f32).max(h as f32 / ih as f32);
            let (nw, nh) = ((iw as f32 * scale) as u32, (ih as f32 * scale) as u32);
            Some(imageops::resize(&img, nw.max(1), nh.max(1), imageops::FilterType::Lanczos3))
        }
        _ => None,
    };
    let color = match bg {
        IconBg::Color(c) => Some([(c >> 16) as u8, (c >> 8) as u8, *c as u8]),
        _ => None,
    };

    for (x, y, px) in base.enumerate_pixels_mut() {
        let [r, g, b, a] = px.0;
        if a == 0 || !is_icon_background(r, g, b) {
            continue; // transparent margin or the logo → leave untouched
        }
        if let Some(img) = &bg_img {
            let (bw, bh) = img.dimensions();
            let sp = img.get_pixel(x.min(bw - 1), y.min(bh - 1)).0;
            px.0 = [sp[0], sp[1], sp[2], a];
        } else if let Some([cr, cg, cb]) = color {
            // Preserve the base's subtle gradient by scaling the color by this
            // pixel's brightness (near-white → full color, slightly darker →
            // slightly darker color).
            let lum = r.max(g).max(b) as f32 / 255.0;
            px.0 = [
                (cr as f32 * lum) as u8,
                (cg as f32 * lum) as u8,
                (cb as f32 * lum) as u8,
                a,
            ];
        }
    }

    let mut out = Vec::new();
    base.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .ok()?;
    Some(out)
}

/// Hand a PNG to the running app as its Dock / cmd-tab icon.
fn set_dock_icon(png: &[u8]) {
    use objc2::AllocAnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let data = objc2_foundation::NSData::with_bytes(png);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

/// The pack image overriding the icon for `key` (a file extension, FOLDER_KEY,
/// or FILE_KEY), if the active pack provides one.
fn pack_icon_path(key: &str) -> Option<PathBuf> {
    let pack = icon_pack()?;
    let name = if key == FOLDER_KEY {
        "folder"
    } else if key == FILE_KEY {
        "file"
    } else if let Some(rest) = key.strip_prefix("fav:") {
        // Favorite/location icons (e.g. "fav:documents") map to <name>.png so a
        // pack can override sidebar icons just like file/folder icons.
        rest
    } else {
        key
    };
    for ext in ["png", "jpg", "jpeg", "gif", "tiff", "bmp", "webp"] {
        let p = pack.join(format!("{name}.{ext}"));
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Decode an image file from disk into a 128px GPUI icon (for pack icons).
fn decode_image_file(path: &Path) -> Option<Arc<RenderImage>> {
    let bytes = fs::read(path).ok()?;
    decode_icon(&bytes)
}

fn clear_icon_cache() {
    ICON_CACHE.with(|c| c.borrow_mut().clear());
}

// ----- keybindings -----------------------------------------------------------

/// Every rebindable action.
#[derive(Clone, Copy, PartialEq)]
enum KeyAction {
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
    const ALL: &'static [KeyAction] = &[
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
    fn is_palette(self) -> bool {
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

    fn id(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap()
    }

    /// Stable key used for persistence.
    fn key(self) -> &'static str {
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
    fn builtin_hint(self) -> Option<&'static str> {
        match self {
            KeyAction::MoveToTrash => Some("Also ⌦ (forward delete, fn⌫)"),
            KeyAction::GoParent => Some("Also ⌫"),
            _ => None,
        }
    }

    /// Human label shown in Settings.
    fn label(self) -> &'static str {
        match self {
            KeyAction::CommandPalette => "Command palette",
            KeyAction::Search => "Search (opens / closes the palette)",
            KeyAction::NewTab => "New tab",
            KeyAction::CloseTab => "Close tab",
            KeyAction::Find => "Filter current folder",
            KeyAction::SelectAll => "Select all",
            KeyAction::NewFile => "New file",
            KeyAction::NewFolder => "New folder",
            KeyAction::Rename => "Rename",
            KeyAction::CopyPath => "Copy path",
            KeyAction::Duplicate => "Duplicate",
            KeyAction::MakeAlias => "Make alias",
            KeyAction::MakeSymlink => "Make symlink (in the other pane when split)",
            KeyAction::Compress => "Compress",
            KeyAction::MoveToTrash => "Move to Trash",
            KeyAction::RevealInFinder => "Reveal in Finder",
            KeyAction::Open => "Open",
            KeyAction::Refresh => "Refresh (syncs cloud folders)",
            KeyAction::SwitchPane => "Switch split pane",
            KeyAction::FlatView => "Flat view: files in all subfolders on / off",
            KeyAction::Share => "Share…",
            KeyAction::GetInfo => "Get Info",
            KeyAction::BatchRename => "Rename selected items…",
            KeyAction::Undo => "Undo last file operation",
            KeyAction::Redo => "Redo",
            KeyAction::ToggleHidden => "Show / hide hidden files",
            KeyAction::CopyFiles => "Copy files",
            KeyAction::CutFiles => "Cut files (paste moves them)",
            KeyAction::PasteFiles => "Paste files",
            KeyAction::PasteMove => "Move pasted files here",
            KeyAction::GoParent => "Enclosing folder",
            KeyAction::OpenNewTab => "Open folder in new tab",
            KeyAction::Back => "Back",
            KeyAction::Forward => "Forward",
            KeyAction::DeletePermanently => "Delete immediately…",
            KeyAction::ViewList => "View as List",
            KeyAction::ViewIcons => "View as Icons",
            KeyAction::ViewColumns => "View as Columns",
            KeyAction::ViewGallery => "View as Gallery",
            KeyAction::GoTo => "Go to folder…",
            KeyAction::GoHome => "Go to Home",
            KeyAction::GoDesktop => "Go to Desktop",
            KeyAction::GoDownloads => "Go to Downloads",
            KeyAction::GoDocuments => "Go to Documents",
            KeyAction::GoApplications => "Go to Applications",
            KeyAction::NextTab => "Next tab",
            KeyAction::PrevTab => "Previous tab",
            KeyAction::QuickLook => "Quick Look",
            KeyAction::ShortcutHelp => "Keyboard shortcuts",
            KeyAction::PreviewScrollUp => "Scroll preview up",
            KeyAction::PreviewScrollDown => "Scroll preview down",
            KeyAction::PreviewZoomIn => "Zoom preview in",
            KeyAction::PreviewZoomOut => "Zoom preview out",
            KeyAction::PreviewZoomReset => "Zoom preview to fit",
            KeyAction::UiZoomIn => "Larger interface",
            KeyAction::UiZoomOut => "Smaller interface",
            KeyAction::UiZoomReset => "Interface to 100%",
            KeyAction::PaletteCursorStart => "Palette: cursor to start",
            KeyAction::PaletteCursorEnd => "Palette: cursor to end",
            KeyAction::PaletteSelectAll => "Palette: select all",
            KeyAction::PaletteDeleteToStart => "Palette: delete to start",
            KeyAction::PaletteHistoryPrev => "Palette: previous history",
            KeyAction::PaletteHistoryNext => "Palette: next history",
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
struct Keymap {
    binds: Vec<Option<String>>,
}

impl Keymap {
    fn defaults() -> Self {
        Keymap {
            binds: KeyAction::ALL
                .iter()
                .map(|a| a.default_binding().map(String::from))
                .collect(),
        }
    }
    fn get(&self, a: KeyAction) -> Option<&str> {
        self.binds[a.id()].as_deref()
    }
    fn set(&mut self, a: KeyAction, b: Option<String>) {
        self.binds[a.id()] = b;
    }
    /// Other actions that share `a`'s keystroke in the same context (the
    /// palette's editing keys only act while it's open, so they never clash
    /// with browsing keys), plus a note when it shadows a fixed browsing key.
    fn conflicts(&self, a: KeyAction) -> (Vec<KeyAction>, Option<&'static str>) {
        let Some(ks) = self.get(a) else { return (Vec::new(), None) };
        let others = KeyAction::ALL
            .iter()
            .copied()
            .filter(|o| *o != a && o.is_palette() == a.is_palette() && self.get(*o) == Some(ks))
            .collect();
        // Keys the browser handles itself (they lose to a binding).
        const FIXED: &[(&str, &str)] = &[
            ("space", "Space (preview)"),
            ("shift-space", "⇧Space (Quick Look)"),
            ("enter", "↩ (rename / open)"),
            ("backspace", "⌫ (enclosing folder)"),
            ("delete", "fn⌫ (Move to Trash)"),
            ("escape", "Esc (clear selection)"),
            ("up", "↑"),
            ("down", "↓"),
            ("left", "←"),
            ("right", "→"),
            ("home", "Home"),
            ("end", "End"),
            ("pageup", "PgUp"),
            ("pagedown", "PgDn"),
        ];
        let fixed = if a.is_palette() { None } else { FIXED.iter().find(|(k, _)| *k == ks).map(|(_, l)| *l) };
        (others, fixed)
    }

    /// The action bound to keystroke `ks`, if any.
    fn action_for(&self, ks: &str) -> Option<KeyAction> {
        KeyAction::ALL.iter().copied().find(|a| self.get(*a) == Some(ks))
    }
}

#[derive(Clone)]
struct KeymapGlobal(Keymap);
impl gpui::Global for KeymapGlobal {}

thread_local! {
    static ACTIVE_KEYMAP: RefCell<Keymap> = RefCell::new(Keymap::defaults());
}

fn keymap() -> Keymap {
    ACTIVE_KEYMAP.with(|k| k.borrow().clone())
}

fn set_active_keymap(k: Keymap) {
    ACTIVE_KEYMAP.with(|c| *c.borrow_mut() = k);
}

fn apply_keymap(k: Keymap, cx: &mut App) {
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
fn prev_word_boundary(s: &str, cursor: usize) -> usize {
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
fn next_word_boundary(s: &str, cursor: usize) -> usize {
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
fn char_byte(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map(|(b, _)| b).unwrap_or(s.len())
}

/// Canonical string for a keystroke, e.g. "cmd-shift-p" or "/".
fn canon_keystroke(ks: &gpui::Keystroke) -> String {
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

/// Stable names for persisting a tab's view and sort (session.txt).
fn view_mode_key(v: ViewMode) -> &'static str {
    match v {
        ViewMode::List => "list",
        ViewMode::Icons => "icons",
        ViewMode::Columns => "columns",
        ViewMode::Gallery => "gallery",
    }
}

fn view_mode_from_key(s: &str) -> Option<ViewMode> {
    Some(match s {
        "list" => ViewMode::List,
        "icons" => ViewMode::Icons,
        "columns" => ViewMode::Columns,
        "gallery" => ViewMode::Gallery,
        _ => return None,
    })
}

fn sort_key_name(k: SortKey) -> &'static str {
    match k {
        SortKey::None => "none",
        SortKey::Name => "name",
        SortKey::Kind => "kind",
        SortKey::Modified => "modified",
        SortKey::Created => "created",
        SortKey::Size => "size",
        SortKey::Folder => "folder",
    }
}

fn sort_key_from_name(s: &str) -> Option<SortKey> {
    Some(match s {
        "none" => SortKey::None,
        "name" => SortKey::Name,
        "kind" => SortKey::Kind,
        "modified" => SortKey::Modified,
        "created" => SortKey::Created,
        "size" => SortKey::Size,
        "folder" => SortKey::Folder,
        _ => return None,
    })
}

// Default column widths for the main listing; all are user-resizable.
const ICON_W: f32 = 18.0;
const MIN_COL_W: f32 = 50.0;

// Command-palette result row height, and how many show before scrolling.
const PALETTE_ROW_H: f32 = 26.0;
const PALETTE_MAX_ROWS: usize = 7;
/// Default sidebar width (also what a double-click on its edge restores). The
/// user can drag the edge between the min and max below; the sidebar also never
/// takes more than `SIDEBAR_MAX_SHARE` of the window, so the listing keeps room.
const SIDEBAR_W_DEFAULT: f32 = 220.0;
/// Launch window size (Settings › Window): default, limits, and the step of
/// its −/+ buttons, in points.
const WINDOW_W_DEFAULT: u16 = 1100;
const WINDOW_H_DEFAULT: u16 = 720;
const WINDOW_W_MIN: u16 = 600;
const WINDOW_W_MAX: u16 = 4000;
const WINDOW_H_MIN: u16 = 400;
const WINDOW_H_MAX: u16 = 3000;
const WINDOW_STEP: u16 = 50;
const SIDEBAR_W_MIN: f32 = 160.0;
const SIDEBAR_W_MAX: f32 = 480.0;
const SIDEBAR_MAX_SHARE: f32 = 0.4;
/// Sidebar width when collapsed to an icon-only rail.
const SIDEBAR_COLLAPSED_W: f32 = 52.0;

/// Widest the expanded sidebar may be in this window (never below the minimum).
fn sidebar_max_w(window: &Window) -> f32 {
    let window_w = lu(window.viewport_size().width);
    (window_w * SIDEBAR_MAX_SHARE).clamp(SIDEBAR_W_MIN, SIDEBAR_W_MAX)
}

/// Height of the custom titlebar strip (the OS titlebar is transparent, so this
/// colored bar sits behind the traffic lights).
const TITLEBAR_H: f32 = 34.0;
/// Tab strip row height.
const TAB_H: f32 = 30.0;
/// Fixed list-row height (so marquee selection can map y-coordinates to rows).
const ROW_H: f32 = 24.0;
/// Overlay scrollbar: stays solid this long after the last scroll…
const SCROLLBAR_LINGER: f32 = 1.0;
/// …then fades out over this long (seconds).
const SCROLLBAR_FADE: f32 = 0.35;
/// Duration of the pane split open/close animation.
const SPLIT_ANIM_MS: u64 = 220;
/// Red used for an invalid rename (field border/text + the reason pill).
const RENAME_ERR_COLOR: u32 = 0xef4444;

/// True while a *tab* is being dragged (gpui only exposes "some drag is
/// active", and the file-drop highlight must not appear during tab drags).
/// Set by the chip's drag constructor; cleared on drop or when the drag ends.
static TAB_DRAG_LIVE: AtomicBool = AtomicBool::new(false);

/// The four resizable columns of the main listing.
#[derive(Clone, Copy, PartialEq)]
enum Column {
    Name,
    Kind,
    Date,
    Size,
}

impl Column {
    fn key(self) -> usize {
        match self {
            Column::Name => 0,
            Column::Kind => 1,
            Column::Date => 2,
            Column::Size => 3,
        }
    }
}

/// Current pixel widths of each column.
#[derive(Clone, Copy)]
struct ColumnWidths {
    name: f32,
    kind: f32,
    date: f32,
    size: f32,
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            name: 320.0,
            kind: 165.0,
            date: 185.0,
            size: 90.0,
        }
    }
}

impl ColumnWidths {
    fn get(&self, col: Column) -> f32 {
        match col {
            Column::Name => self.name,
            Column::Kind => self.kind,
            Column::Date => self.date,
            Column::Size => self.size,
        }
    }

    /// Lay the preferred widths out in a pane whose rows are `avail` px wide.
    /// Name takes whatever is left (Finder / File Pilot style). When that would
    /// squeeze it below a readable minimum, the other columns shrink toward
    /// their minimums; past that every column keeps its minimum and the list
    /// scrolls sideways, so all columns stay reachable in a tiny pane. An
    /// unmeasured pane (`avail` ≤ 0, first frame) gets the preferences as-is.
    fn fit(self, avail: f32) -> ColumnWidths {
        const NAME_MIN: f32 = 180.0;
        if avail <= 0.0 {
            return self;
        }
        let pref = [self.kind, self.date, self.size];
        let min = [70.0f32.min(self.kind), 110.0f32.min(self.date), 60.0f32.min(self.size)];
        {
            let visible = [true, true, true];
            let pick = |v: [f32; 3]| (0..3).filter(|&i| visible[i]).map(|i| v[i]).sum::<f32>();
            let (pref_sum, min_sum) = (pick(pref), pick(min));
            let mut out = [0.0f32; 3];
            if avail - pref_sum >= NAME_MIN {
                for i in 0..3 {
                    out[i] = if visible[i] { pref[i] } else { 0.0 };
                }
            } else if avail - min_sum >= NAME_MIN {
                // Shrink each visible column in proportion to its give.
                let need = NAME_MIN - (avail - pref_sum);
                let give = (pref_sum - min_sum).max(1.0);
                for i in 0..3 {
                    out[i] = if visible[i] { pref[i] - (pref[i] - min[i]) * need / give } else { 0.0 };
                }
            } else {
                // Too narrow: everything at its minimum; the rest scrolls.
                return ColumnWidths { name: NAME_MIN, kind: min[0], date: min[1], size: min[2] };
            }
            let rest: f32 = out.iter().sum();
            ColumnWidths { name: avail - rest, kind: out[0], date: out[1], size: out[2] }
        }
    }

    fn set(&mut self, col: Column, w: f32) {
        let w = w.max(MIN_COL_W);
        match col {
            Column::Name => self.name = w,
            Column::Kind => self.kind = w,
            Column::Date => self.date = w,
            Column::Size => self.size = w,
        }
    }
}

/// An in-progress column drag.
#[derive(Clone, Copy)]
struct Resize {
    /// The pane whose columns are being resized.
    pane: usize,
    /// The column whose preferred width the drag changes.
    col: Column,
    start_x: f32,
    start_w: f32,
    /// +1 grows `col` with the drag; -1 shrinks it (dragging Name's edge,
    /// since Name just fills what the other columns leave).
    sign: f32,
    /// The column on the other side of the dragged boundary and its starting
    /// width: it gives up what `col` gains, so the boundary tracks the cursor.
    partner: Option<(Column, f32)>,
}

/// An in-progress scrollbar-thumb drag (which pane's list is being scrolled).
#[derive(Clone, Copy)]
struct ScrollDrag {
    pane: usize,
    start_y: f32,
    start_scrolled: f32,
}

/// Reserved cache keys for the shared generic folder and file icons.
const FOLDER_KEY: &str = "\u{0}folder";
const FILE_KEY: &str = "\u{0}file";

/// What activating a command-palette item does.
/// One entry in the palette's ⌘K actions panel.
#[derive(Clone, Copy, PartialEq)]
enum PaletteAction {
    /// Open the item (navigate into a dir / launch a file's default app).
    Open,
    /// Navigate to the file's enclosing folder and select it.
    RevealShuffle,
    /// Open the folder (or the file's folder) in a new tab.
    OpenNewTab,
    /// Reveal in Finder.
    RevealFinder,
    /// Copy the full path to the clipboard.
    CopyPath,
}

#[derive(Clone)]
enum Action {
    /// Open a path (navigate into it if a dir, else open the file).
    Open(PathBuf, bool),
    /// Copy the current directory's path to the clipboard.
    CopyDir,
    /// Open the Settings window.
    OpenSettings,
    /// Inert (e.g. "path not found").
    None,
}

/// An open right-click context menu: where it sits, and the entry it targets
/// (None when invoked on empty space).
/// A right-click menu action, invoked with full app access so any existing
/// method (rename needs the window, most need `cx`) can back a menu row.
type MenuOp = Rc<dyn Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>)>;

/// One entry in the (data-driven) right-click menu. The whole tree is built
/// once when the menu opens and stored on [`ContextMenu`]; rendering, hover
/// flyouts, and keyboard navigation all walk this data — no per-view closures.
enum MenuNode {
    Item {
        label: String,
        /// Right-aligned dim hint — only FIXED shortcuts ("⌫", "␣", "↩").
        hint: Option<&'static str>,
        /// Leading color dot (Finder tag colors).
        dot: Option<u32>,
        /// Leading ✓ (e.g. the item is already in that group).
        checked: bool,
        /// Destructive — rendered red (Move to Trash, Delete from Server).
        danger: bool,
        on: MenuOp,
    },
    /// A flyout submenu: opens beside the root on hover (or → / ↩).
    Sub { label: String, items: Vec<MenuNode> },
    Sep,
    /// Inert explanatory row ("No applications").
    Disabled(String),
}

impl MenuNode {
    /// Rows the highlight can land on (items and submenu parents).
    fn selectable(&self) -> bool {
        matches!(self, MenuNode::Item { .. } | MenuNode::Sub { .. })
    }

    /// Fixed row heights so the flyout's vertical offset is exact.
    fn height(&self) -> f32 {
        match self {
            MenuNode::Sep => 9.0,
            _ => MENU_ROW_H,
        }
    }
}

/// Where the context menu's panels go (window coords). The root's spot
/// depends only on its own size — never on the flyout — and the flyout's
/// offset is relative to the root's top.
#[derive(Debug, PartialEq)]
struct MenuLayout {
    root_x: f32,
    root_y: f32,
    /// Flyout top relative to the root's top (None when no flyout is open).
    fly_off: Option<f32>,
    /// Flyout goes on the left (no room on the right).
    flip: bool,
}

/// Lay the menu out ourselves (every row height is fixed). The root and the
/// flyout used to share one window-snapped box: near the bottom, opening a
/// tall flyout pushed the whole menu up, the pointer left the parent row,
/// the flyout closed, the menu dropped back… and looped (issue #15).
fn menu_layout(win: (f32, f32), at: (f32, f32), nodes: &[MenuNode], open_sub: Option<usize>) -> MenuLayout {
    const MARGIN: f32 = 8.0;
    const PAD: f32 = 10.0; // py_1 + border
    const EST_W: f32 = 230.0; // panel width estimate (min 210 + labels)
    let (win_w, win_h) = win;
    let panel_h = |nodes: &[MenuNode]| nodes.iter().map(MenuNode::height).sum::<f32>() + PAD;
    let root_y = at.1.min(win_h - panel_h(nodes) - MARGIN).max(MARGIN);
    let root_x = at.0.min(win_w - EST_W - MARGIN).max(MARGIN);
    // Flyout: top aligned to its parent row, slid up just enough to fit.
    let fly_off = open_sub.and_then(|si| match nodes.get(si) {
        Some(MenuNode::Sub { items, .. }) => {
            let off: f32 = nodes[..si].iter().map(MenuNode::height).sum();
            Some(off.min(win_h - MARGIN - panel_h(items) - root_y).max(MARGIN - root_y))
        }
        _ => None,
    });
    MenuLayout { root_x, root_y, fly_off, flip: root_x + 2.0 * EST_W + MARGIN > win_w }
}

/// Context-menu row height (fixed so flyout alignment is deterministic).
const MENU_ROW_H: f32 = 26.0;

fn mi(
    label: impl Into<String>,
    on: impl Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>) + 'static,
) -> MenuNode {
    MenuNode::Item {
        label: label.into(),
        hint: None,
        dot: None,
        checked: false,
        danger: false,
        on: Rc::new(on),
    }
}

/// The fixed-key hint for Rename in menus: ↩, unless Return is set to open
/// items (then Rename is only its rebindable shortcut, shown elsewhere).
fn rename_hint() -> &'static str {
    if prefs().enter_opens { "" } else { "↩" }
}

fn mi_hint(
    label: impl Into<String>,
    hint: &'static str,
    on: impl Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>) + 'static,
) -> MenuNode {
    match mi(label, on) {
        MenuNode::Item { label, dot, checked, danger, on, .. } => {
            MenuNode::Item { label, hint: Some(hint), dot, checked, danger, on }
        }
        other => other,
    }
}

fn mi_danger(
    label: impl Into<String>,
    hint: Option<&'static str>,
    on: impl Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>) + 'static,
) -> MenuNode {
    match mi(label, on) {
        MenuNode::Item { label, dot, checked, on, .. } => {
            MenuNode::Item { label, hint, dot, checked, danger: true, on }
        }
        other => other,
    }
}

fn mi_dot(
    label: impl Into<String>,
    dot: u32,
    on: impl Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>) + 'static,
) -> MenuNode {
    match mi(label, on) {
        MenuNode::Item { label, hint, checked, danger, on, .. } => {
            MenuNode::Item { label, hint, dot: Some(dot), checked, danger, on }
        }
        other => other,
    }
}

fn mi_check(
    label: impl Into<String>,
    checked: bool,
    on: impl Fn(&mut Shuffle, &mut Window, &mut Context<Shuffle>) + 'static,
) -> MenuNode {
    match mi(label, on) {
        MenuNode::Item { label, hint, dot, danger, on, .. } => {
            MenuNode::Item { label, hint, dot, checked, danger, on }
        }
        other => other,
    }
}

struct ContextMenu {
    x: f32,
    y: f32,
    target: Option<(PathBuf, bool)>,
    /// The menu tree, built once at open.
    nodes: Vec<MenuNode>,
    /// Index of the root `Sub` whose flyout panel is open.
    open_sub: Option<usize>,
    /// Highlighted root row (mouse hover or keyboard).
    sel_root: Option<usize>,
    /// Highlighted row inside the open flyout (`None` = focus in the root).
    sel_sub: Option<usize>,
}

/// In-progress inline rename of a file/folder.
struct Rename {
    pane: usize,
    path: PathBuf,
    text: String,
    /// Text cursor (char index) within `text`.
    cursor: usize,
    /// Selection anchor (char index); `Some` and different from `cursor` means
    /// that range is selected (starts as the whole name, like Finder).
    anchor: Option<usize>,
}

/// A user-defined sidebar group: a named collection of files/folders.
#[derive(Clone)]
struct Group {
    name: String,
    paths: Vec<PathBuf>,
}

/// What a right-click in the sidebar targeted (drives its context menu).
#[derive(Clone)]
enum SidebarTarget {
    /// Empty sidebar space → offer "New Group".
    Empty,
    /// A pinned bookmark path → offer "Remove Bookmark".
    Bookmark(PathBuf),
    /// A group's header (by index) → offer "Delete Group".
    GroupHeader(usize),
    /// A member of a group: (group index, path) → offer "Remove from Group".
    GroupMember(usize, PathBuf),
    /// A saved SFTP server → offer "Edit…" / "Remove".
    Sftp(SftpServer),
    /// A tab chip: (pane, tab index) → New Tab / Duplicate / Close / Close Others.
    Tab(usize, usize),
    /// The nav/path bar of a pane → New Tab / Copy Path / Open in Terminal.
    NavBar(usize),
    /// A mounted volume (USB drive, disk image, network share) → Open / Eject.
    Volume(PathBuf),
    /// A row in Favorites → Open / Remove from Favorites.
    Favorite(Favorite),
}

/// One row in the command palette: a title, a gray subtitle (full path), and
/// what happens on activation.
struct PaletteItem {
    title: String,
    subtitle: String,
    action: Action,
    is_dir: bool,
    /// Matched characters to highlight, as byte ranges into `title` /
    /// `subtitle` (empty when the row didn't come from the fuzzy index).
    title_hl: Vec<std::ops::Range<usize>>,
    subtitle_hl: Vec<std::ops::Range<usize>>,
}

/// One row in the main listing, with the metadata we display.
#[derive(Clone)]
struct Entry {
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    /// Whether size/dates have been read (the fast first pass leaves them empty).
    loaded: bool,
    /// A folder macOS shows as one file (an app, a Pages document). It is
    /// listed with `is_dir: false`, so opening it launches it like Finder does.
    package: bool,
}

/// A file's cloud-storage materialization state. Detected from the kernel's
/// `SF_DATALESS` flag, which Finder itself uses — set on iCloud and File
/// Provider (Dropbox, Google Drive, OneDrive, …) placeholders whose bytes live
/// in the cloud, not on disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CloudSync {
    /// Not a cloud placeholder: an ordinary local file, or a fully downloaded
    /// cloud file. No badge.
    Local,
    /// Online-only: content is in the cloud, not materialized on disk.
    OnlineOnly,
    /// Actively downloading (we kicked off a materialize; clears once local).
    Syncing,
}

/// `SF_DATALESS` (super-user file flag): the bytes aren't on disk — a cloud
/// placeholder. See `chflags(2)` / `<sys/stat.h>`.
const SF_DATALESS: u32 = 0x4000_0000;

/// How the listing is sorted. `None` is the default (folders first, by name).
#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    None,
    Name,
    Kind,
    Modified,
    Created,
    Size,
    /// The containing folder (search-results tabs).
    Folder,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            SortKey::None => "None",
            SortKey::Name => "Name",
            SortKey::Kind => "Kind",
            SortKey::Modified => "Date Modified",
            SortKey::Created => "Date Created",
            SortKey::Size => "Size",
            SortKey::Folder => "Folder",
        }
    }
}

/// One display row of a grouped List view.
#[derive(Clone, Copy, PartialEq, Debug)]
enum RowRef {
    /// Section header number `k` (index into `Tab::group_marks`).
    Header(usize),
    /// Blank row separating two sections (rows are all one height, so extra
    /// spacing is a whole empty row).
    Spacer,
    /// A file/folder row: index into `Tab::entries`.
    Entry(usize),
}

impl Tab {
    /// The subfolder this tab just came up from: the previous history entry,
    /// when it lies directly inside the current folder.
    fn came_up_from(&self) -> Option<&Path> {
        let previous = self.history.get(self.hist_pos.checked_sub(1)?)?;
        (previous.parent() == Some(self.current_dir.as_path())).then_some(previous.as_path())
    }

    /// Sort `entries` by this tab's criterion, then (if grouping is on) stable-
    /// group them by kind and rebuild the section boundaries.
    fn resort(&mut self) {
        let (key, asc) = (self.sort_key, self.sort_asc);
        // Search results keep the search's ranking until a column is clicked,
        // and their names are whole paths: Name sorts by the file name.
        match (key, self.search.is_some()) {
            (SortKey::None, true) => {}
            (SortKey::Name, true) => sort_by_file_name(&mut self.entries, asc),
            _ => sort_entries(&mut self.entries, key, asc),
        }
        if prefs().group_by_kind {
            let reverse = key == SortKey::Kind && !asc;
            self.group_marks = group_entries_by_kind(&mut self.entries, reverse);
        } else {
            self.group_marks.clear();
        }
    }

    /// Whether the List view currently shows section headers.
    fn grouped(&self) -> bool {
        prefs().group_by_kind
            && self.view == ViewMode::List
            && self.find_query.is_none()
            && self.group_marks.last().is_some_and(|m| m.0 + m.2 == self.entries.len())
    }

    /// Layout: group `k` is [spacer (k>0)] [header] [entries...], so its header
    /// sits at row `start_k + 2k` and its entries follow at `ix + 2k + 1`.
    fn rows_len(&self) -> usize {
        if self.grouped() {
            self.entries.len() + 2 * self.group_marks.len() - 1
        } else {
            self.entries.len()
        }
    }

    /// Display row (excluding ".." row) of entry index `ix`.
    fn entry_row(&self, ix: usize) -> usize {
        if !self.grouped() {
            return ix;
        }
        let k = self.group_marks.iter().take_while(|m| m.0 <= ix).count().saturating_sub(1);
        ix + 2 * k + 1
    }

    /// What lives at display `row` (excluding ".." row), or `None` past the end.
    fn row_ref(&self, row: usize) -> Option<RowRef> {
        if !self.grouped() {
            return (row < self.entries.len()).then_some(RowRef::Entry(row));
        }
        for (k, m) in self.group_marks.iter().enumerate() {
            let header = m.0 + 2 * k;
            let block_start = header - usize::from(k > 0);
            if row < block_start {
                return Some(RowRef::Entry(row - (2 * k - 1)));
            }
            if k > 0 && row == header - 1 {
                return Some(RowRef::Spacer);
            }
            if row == header {
                return Some(RowRef::Header(k));
            }
        }
        let g = self.group_marks.len();
        let ix = row.checked_sub(2 * g - 1)?;
        (ix < self.entries.len()).then_some(RowRef::Entry(ix))
    }
}

/// Broad category for "Group by Kind": (display rank, name). Related formats
/// share a section (all images, the Office suite…); PDF stays its own.
fn kind_category(name: &str, is_dir: bool) -> (u8, &'static str) {
    if is_dir {
        return (0, "Folders");
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg" | "png" | "gif" | "bmp" | "tiff" | "tif" | "heic" | "heif" | "webp" | "svg" | "ico") => {
            (1, "Images")
        }
        Some("mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v" | "wmv" | "flv") => (2, "Videos"),
        Some("mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "aiff" | "wma" | "opus") => (3, "Audio"),
        Some(
            "doc" | "docx" | "xls" | "xlsx" | "xlsm" | "xlsb" | "ppt" | "pptx" | "odt" | "ods" | "odp"
            | "pages" | "numbers" | "key",
        ) => (4, "Office"),
        Some("pdf") => (5, "PDF"),
        Some(
            "txt" | "md" | "rtf" | "log" | "csv" | "tsv" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c"
            | "cpp" | "h" | "hpp" | "go" | "java" | "rb" | "swift" | "zig" | "sh" | "json" | "toml" | "yaml"
            | "yml" | "html" | "css",
        ) => (6, "Text & Code"),
        Some("zip" | "tar" | "gz" | "7z" | "rar" | "bz2" | "xz") => (7, "Archives"),
        Some("app" | "dmg" | "pkg") => (8, "Apps & Installers"),
        _ => (9, "Other"),
    }
}

/// Stable-group `entries` by broad category (already sorted by the user's
/// criterion) and return the section boundaries. Sections follow a fixed order
/// (reversed when sorting by Kind descending); order inside a section is kept.
fn group_entries_by_kind(entries: &mut [Entry], reverse: bool) -> Vec<(usize, String, usize)> {
    use std::cmp::Reverse;
    if reverse {
        entries.sort_by_cached_key(|e| Reverse(kind_category(&e.name, e.is_dir).0));
    } else {
        entries.sort_by_cached_key(|e| kind_category(&e.name, e.is_dir).0);
    }
    let mut marks: Vec<(usize, String, usize)> = Vec::new();
    let mut last_rank = None;
    for (i, e) in entries.iter().enumerate() {
        let (rank, label) = kind_category(&e.name, e.is_dir);
        if last_rank == Some(rank) {
            if let Some(m) = marks.last_mut() {
                m.2 += 1;
            }
        } else {
            marks.push((i, label.to_string(), 1));
            last_rank = Some(rank);
        }
    }
    marks
}

/// How items are displayed in a pane.
#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    List,
    Icons,
    Columns,
    Gallery,
}

/// One open tab: an independent directory view with its own history, scroll,
/// find, and path-edit state.
struct Tab {
    current_dir: PathBuf,
    entries: Vec<Entry>,
    /// Back/forward navigation history and our position within it.
    history: Vec<PathBuf>,
    hist_pos: usize,
    /// Deepest directory visited along the current lineage. When we move up to
    /// an ancestor, the breadcrumb keeps showing this path's trailing segments
    /// (grayed out) so the user can click forward into them again.
    deepest: Option<PathBuf>,
    /// When `Some`, the path bar is an editable text field holding this string.
    editing_path: Option<String>,
    /// Text-cursor position (char index) within `editing_path`.
    path_cursor: usize,
    /// Selection anchor (char index) within `editing_path`; `Some` and different
    /// from `path_cursor` means a range is selected (Option+Shift+Arrow, Cmd+A).
    path_anchor: Option<usize>,
    /// When `Some`, an in-directory "find" filter is active (opened by `/`).
    /// `find_results` holds the matching `entries` indices, best match first.
    find_query: Option<String>,
    find_results: Vec<usize>,
    /// Text cursor (char index) within `find_query`.
    find_cursor: usize,
    /// Selection anchor (char index) within `find_query`; `Some` and different
    /// from `find_cursor` means a range is selected (Option+Shift+Arrow, Cmd+A).
    find_anchor: Option<usize>,
    /// Result set of the active `content:` Spotlight search (absolute paths in
    /// this folder), and the term it corresponds to. `None` = no content
    /// search resolved yet.
    content_hits: Option<HashSet<PathBuf>>,
    content_for: Option<String>,
    /// Bumps each time a content search is kicked off, so a stale mdfind result
    /// is discarded.
    content_gen: u64,
    scroll_handle: UniformListScrollHandle,
    /// Horizontal scroll of the columns (when they're wider than the pane).
    h_scroll: ScrollHandle,
    /// The path bar's horizontal scroll, and the (shown path, current dir)
    /// it was last pinned for — it re-pins to the current folder's crumb
    /// whenever that changes, so a long path shows where you are.
    crumb_scroll: ScrollHandle,
    crumb_pinned: RefCell<Option<(PathBuf, PathBuf)>>,
    /// The path editor's horizontal scroll (keeps the caret in view).
    path_scroll: ScrollHandle,
    /// This tab shows Settings instead of a folder (the "Settings in a tab"
    /// preference). `current_dir` is just a placeholder then.
    settings: bool,
    /// Flat view: list every file below `current_dir` (names relative to it)
    /// instead of its direct children. Off again when the tab leaves the folder.
    flat: bool,
    /// The set of selected items.
    selection: HashSet<PathBuf>,
    /// The focused item (last clicked): used for shift-range and the inspector.
    anchor: Option<PathBuf>,
    /// Sort criterion and direction for this tab's listing.
    sort_key: SortKey,
    sort_asc: bool,
    /// Section boundaries over `entries` (first entry index, kind label,
    /// count), rebuilt by `sort_tab`. Empty unless grouping is on.
    group_marks: Vec<(usize, String, usize)>,
    /// How items are displayed.
    view: ViewMode,
    /// Column view: the chain of folders selected, one per cascading column.
    col_chain: Vec<PathBuf>,
    /// Column view: which column currently has keyboard focus.
    col_active: usize,
    /// Generation of the latest load, so a stale background metadata fill is
    /// discarded if the user navigated away.
    load_gen: u64,
    /// The folder `entries` currently lists (`None` until a listing lands).
    /// Re-listing that same folder keeps the old rows up until the new ones
    /// arrive; a different folder starts from an empty list.
    listed: Option<PathBuf>,
    /// A load is in flight (from `reload_pane` until its stat pass lands).
    loading: bool,
    /// The watcher saw more changes while `loading`: reload once it finishes
    /// (rather than restarting, which a constantly-written folder would starve).
    reload_queued: bool,
    /// An item to scroll into view once the listing that contains it arrives
    /// (revealing a just-created file before its folder has re-listed).
    pending_reveal: Option<PathBuf>,
    /// Last time this tab's list scrolled; drives the scrollbar's fade-out.
    last_scroll: Instant,
    /// Bumped per scroll so the fade-out animation restarts from opaque.
    scroll_epoch: u64,
    /// The directory's signature as of the last load; the watcher reloads the
    /// tab when the folder changes underneath us (new download, deletion, …).
    dir_sig: Option<DirSig>,
    /// Same, for the deeper Column-view folders (`col_chain`), so a column
    /// showing e.g. Downloads picks up new files too.
    col_sigs: HashMap<PathBuf, DirSig>,
    /// When `Some`, this tab browses a remote SFTP server; `current_dir` is a
    /// remote absolute path on that host. `None` = a normal local tab.
    remote: Option<Remote>,
    /// When `Some`, this tab lists the results of that search (opened with
    /// ⇧↩ in the palette) instead of a folder: `current_dir` is `/` and each
    /// entry's name is its path below it.
    search: Option<String>,
}

impl Tab {
    fn new(dir: PathBuf) -> Self {
        // Starts empty: the listing is read off the UI thread by `reload_pane`.
        Tab {
            current_dir: dir.clone(),
            entries: Vec::new(),
            history: vec![dir.clone()],
            hist_pos: 0,
            deepest: Some(dir),
            editing_path: None,
            path_cursor: 0,
            path_anchor: None,
            find_query: None,
            find_results: Vec::new(),
            find_cursor: 0,
            find_anchor: None,
            content_hits: None,
            content_for: None,
            content_gen: 0,
            scroll_handle: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            crumb_scroll: ScrollHandle::new(),
            crumb_pinned: RefCell::new(None),
            path_scroll: ScrollHandle::new(),
            settings: false,
            flat: false,
            selection: HashSet::new(),
            anchor: None,
            sort_key: SortKey::None,
            sort_asc: true,
            group_marks: Vec::new(),
            view: ViewMode::List,
            col_chain: Vec::new(),
            col_active: 0,
            load_gen: 0,
            listed: None,
            loading: false,
            reload_queued: false,
            pending_reveal: None,
            last_scroll: Instant::now(),
            scroll_epoch: 0,
            dir_sig: None,
            col_sigs: HashMap::new(),
            remote: None,
            search: None,
        }
    }

    /// The Mac folder this tab shows, for the sidebar to highlight. A remote
    /// tab's paths are on the server or phone, so they match no sidebar row.
    fn sidebar_folder(&self) -> Option<&Path> {
        self.remote.is_none().then_some(self.current_dir.as_path())
    }

    /// Whether `path` is a folder: from the listing in a phone or server tab
    /// (the Mac can't stat remote paths), from the disk otherwise.
    fn is_folder(&self, path: &Path) -> bool {
        if self.remote.is_none() {
            return path.is_dir();
        }
        self.entries.iter().any(|e| e.is_dir && self.current_dir.join(&e.name) == path)
    }

    /// Turn a phone or server tab into a Mac tab showing `dir`: a fresh start
    /// (the remote's paths mean nothing here), keeping the view and sort order.
    fn leave_remote(&mut self, dir: PathBuf) {
        let mut local = Tab::new(dir);
        local.view = self.view;
        local.sort_key = self.sort_key;
        local.sort_asc = self.sort_asc;
        *self = local;
    }
}

/// Where a paste's items come from, and so what it does.
#[derive(PartialEq)]
enum PasteSource {
    /// Mac files on the clipboard into a Mac folder: the usual copy or move.
    Mac(Vec<PathBuf>),
    /// Mac files on the clipboard into a phone or server folder.
    Upload(Vec<PathBuf>),
    /// Items copied in a remote tab, into a Mac folder.
    Download(Remote, Vec<PathBuf>),
    /// Items copied in a remote tab, into a remote folder: not supported.
    RemoteToRemote,
    Nothing,
}

/// What a paste into a remote (`into_remote`) or Mac folder takes. Mac files
/// on the clipboard win over items copied in a remote tab, since copying in
/// Finder afterwards replaces them; copying in a remote tab empties the
/// clipboard for that reason.
fn paste_source(into_remote: bool, mac_files: Vec<PathBuf>, remote_copied: Option<&RemoteItems>) -> PasteSource {
    match (mac_files.is_empty(), remote_copied, into_remote) {
        (false, _, false) => PasteSource::Mac(mac_files),
        (false, _, true) => PasteSource::Upload(mac_files),
        (true, Some(items), false) => PasteSource::Download(items.remote.clone(), items.paths.clone()),
        (true, Some(_), true) => PasteSource::RemoteToRemote,
        (true, None, _) => PasteSource::Nothing,
    }
}

/// Items picked up (dragged or copied) in a phone or server tab. Their paths
/// don't exist on the Mac, so they are fetched from `remote`, wherever its
/// tab is by then.
struct RemoteItems {
    remote: Remote,
    paths: Vec<PathBuf>,
}

/// A pane: a column in the canvas holding a stack of tabs.
struct Pane {
    tabs: Vec<Tab>,
    active: usize,
    /// This pane's List-view column preferences. Per pane, so resizing a
    /// column in one half of a split leaves the other half alone.
    widths: ColumnWidths,
}

impl Pane {
    fn new(dir: PathBuf) -> Self {
        Pane {
            tabs: vec![Tab::new(dir)],
            widths: ColumnWidths::default(),
            active: 0,
        }
    }

    fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
}

thread_local! {
    /// The main window's view, so the app-level ⌘, can open Settings in it.
    static MAIN_VIEW: RefCell<Option<gpui::WeakEntity<Shuffle>>> = const { RefCell::new(None) };
}

/// ⌘, / the palette's Settings: a tab in the main window when that
/// preference is on, else the separate Settings window.
fn open_settings(cx: &mut App) {
    if prefs().settings_in_tab {
        if let Some(view) = MAIN_VIEW.with(|v| v.borrow().as_ref().and_then(|w| w.upgrade())) {
            view.update(cx, |this, cx| this.open_settings_tab(cx));
            cx.activate(true);
            return;
        }
    }
    open_settings_window(cx);
}

/// The text field typing goes to — same precedence as `on_key`.
#[derive(Clone, Copy, PartialEq)]
enum TextField {
    Group,
    Help,
    Batch,
    Rename,
    Path(usize),
    Find(usize),
    Term,
    Palette,
}

/// UTF-16 offset of char index `ci` in `s` (macOS text input speaks UTF-16).
fn utf16_at(s: &str, ci: usize) -> usize {
    s.chars().take(ci).map(char::len_utf16).sum()
}

/// Payload for reordering a bookmark by drag: its index.
#[derive(Clone, Copy)]
struct BookmarkDrag(usize);

/// Payload for a tab drag: which pane/tab is being dragged.
#[derive(Clone, Copy)]
struct TabDrag {
    pane: usize,
    tab: usize,
}

/// A small floating tooltip (used by the collapsed sidebar to show a row's
/// name/path on hover).
struct TooltipView {
    text: String,
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(Theme::alpha(t.surface, 0xf2))
            .border_1()
            .border_color(rgb(t.border))
            .text_color(rgb(t.text))
            .text_xs()
            .shadow_lg()
            .child(self.text.clone())
    }
}

/// The floating preview rendered under the cursor while dragging a tab.
struct TabDragPreview {
    label: String,
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(Theme::alpha(t.surface, 0xf2))
            .border_1()
            .border_color(rgb(t.accent))
            .text_color(rgb(t.text))
            .text_sm()
            .shadow_lg()
            .child(self.label.clone())
    }
}

/// How far (px) a two-finger stroke must move sideways to count as a swipe.
const SWIPE_DISTANCE: f32 = 80.0;

/// Which way the fingers moved in a two-finger swipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Swipe {
    Left,
    Right,
}

/// Recognises a two-finger swipe on the trackpad from its scroll events
/// (macOS sends "swipe between pages" as plain scrolling, not as a swipe
/// gesture). Mouse wheels have no Started phase and never count, nor does
/// the momentum after the fingers lift.
#[derive(Default)]
struct SwipeTracker {
    active: bool,
    fired: bool,
    dx: f32,
    dy: f32,
}

impl SwipeTracker {
    /// Feed one scroll event; a direction exactly once per gesture, when it
    /// has become a swipe (mostly sideways, at least `SWIPE_DISTANCE`). A
    /// positive scroll delta is the fingers moving left (with natural
    /// scrolling, macOS's default).
    fn feed(&mut self, phase: gpui::TouchPhase, dx: f32, dy: f32) -> Option<Swipe> {
        match phase {
            gpui::TouchPhase::Started => *self = SwipeTracker { active: true, ..Default::default() },
            gpui::TouchPhase::Ended => self.active = false,
            gpui::TouchPhase::Moved if self.active && !self.fired => {
                self.dx += dx;
                self.dy += dy;
                self.fired = self.dx.abs() >= SWIPE_DISTANCE && self.dx.abs() >= 2.0 * self.dy.abs();
                return self.fired.then(|| if self.dx > 0.0 { Swipe::Left } else { Swipe::Right });
            }
            gpui::TouchPhase::Moved => {}
        }
        None
    }
}

/// The root view: a workspace of one or two side-by-side panes.
struct Shuffle {
    panes: Vec<Pane>,
    active_pane: usize,
    /// Left pane's width fraction when two panes are shown (0.2..0.8).
    split_ratio: f32,
    /// In-progress divider drag: (cursor x at grab, split_ratio at grab).
    divider_drag: Option<(f32, f32)>,
    /// Bumped whenever the pane layout changes (split created or collapsed) so
    /// the one-shot open/close width animations restart.
    split_epoch: usize,
    /// Set when the split collapses back to one pane: the surviving pane's
    /// starting width fraction and whether it's anchored to the right edge
    /// (i.e. the *left* pane was the one removed). Drives the grow animation.
    collapse_anim: Option<(f32, bool)>,
    /// True while the scrollbar-fade repaint ticker task is alive.
    fade_ticker: bool,
    recents: Vec<PathBuf>,
    saved_searches: Vec<SavedSearch>,
    bookmarks: Vec<PathBuf>,
    /// User-defined sidebar groups (when the feature is enabled).
    groups: Vec<Group>,
    /// Open sidebar context menu: (x, y, what was clicked).
    sidebar_menu: Option<(f32, f32, SidebarTarget)>,
    /// Open "New Group" naming dialog: the name being typed (None = closed).
    group_dialog: Option<String>,
    /// Sidebar section titles the user has collapsed (hidden their items).
    collapsed_sections: HashSet<String>,
    resize: Option<Resize>,
    scroll_drag: Option<ScrollDrag>,
    /// In-progress drag of a List view's horizontal scrollbar thumb:
    /// (pane, cursor x at grab, columns scrolled at grab).
    hbar_drag: Option<(usize, f32, f32)>,
    // Command palette (Cmd+P).
    focus: FocusHandle,
    palette_open: bool,
    query: String,
    /// Text-cursor position in `query`, as a char index (0..=char count).
    query_cursor: usize,
    /// Selection anchor (char index). When `Some` and different from the cursor,
    /// the range between them is selected; Cmd+A selects all, Option+Shift+Arrow
    /// extends by word. `None` means no selection.
    query_anchor: Option<usize>,
    /// Past palette queries (newest last), when the history setting is on.
    palette_hist: Vec<String>,
    /// Which history entry is being browsed with Up/Down (None = live query).
    palette_hist_pos: Option<usize>,
    palette_items: Vec<PaletteItem>,
    selected: usize,
    /// The palette's ⌘K actions panel: selected action index (None = closed).
    palette_actions: Option<usize>,
    search_gen: u64,
    palette_scroll: ScrollHandle,
    /// In-memory fuzzy index of ~/ (None until the background build finishes).
    index: Option<Arc<FileIndex>>,
    /// A (re)build is in flight; when the current index finished building;
    /// and whether an in-app file operation has since made it stale.
    index_building: bool,
    index_built: Option<Instant>,
    index_dirty: bool,
    /// How long the last build took (scales the refresh interval).
    index_build_time: Duration,
    /// Folder visits behind the palette's frecency ranking.
    visits: VisitLog,
    context_menu: Option<ContextMenu>,
    /// In-progress inline rename, if any.
    rename: Option<Rename>,
    /// Open "Sort By" dropdown: (pane, x, y) in window coords.
    sort_menu: Option<(usize, f32, f32)>,
    /// Pending "move to Trash" confirmation: (pane, paths).
    confirm_delete: Option<(usize, Vec<PathBuf>)>,
    /// A copy/move asking Replace / Keep Both / Skip for taken names.
    pending_paste: Option<PendingPaste>,
    /// Monotonic counter tagging each directory load (for stale-result guards).
    next_load_gen: u64,
    /// Live FSEvents watching of the shown folders (`None` if it couldn't start;
    /// the 1 s poller then covers everything).
    watcher: Option<FolderWatcher>,
    /// The folder set last handed to `watcher`.
    watch_dirs: Vec<PathBuf>,
    /// In-progress marquee (box) selection: (pane, start, current) window coords.
    marquee: Option<(usize, (f32, f32), (f32, f32))>,
    /// A left-press on a draggable row: (pane, path, press position). Promoted to
    /// a native OS drag once the cursor moves past a small threshold.
    drag_candidate: Option<(usize, PathBuf, (f32, f32))>,
    /// Items last copied (⌘C) in a phone or server tab.
    remote_copied: Option<RemoteItems>,
    /// Open "Connect to Server" dialog: the URL being typed (None = closed).
    server_dialog: Option<ServerForm>,
    /// First-run SSH prompt (choose ~/.ssh vs. credentials) — shown once.
    ssh_ask: bool,
    /// Recently-connected server URLs (most recent first).
    server_history: Vec<String>,
    // Terminal mode (the bottom command bar).
    term_input: String,
    term_output: Vec<String>,
    term_focused: bool,
    term_scroll: ScrollHandle,
    /// State of the self-updater's banner. `None` = up to date / not checked /
    /// dismissed.
    update: Option<UpdateStatus>,
    /// Current page of the inspector's PDF preview (0-based; reset on focus).
    preview_page: usize,
    /// Preview pipeline: newest request id (older results are dropped), the
    /// in-flight (path, started) for the spinner, and the last preview shown
    /// (kept, dimmed, while the next one loads).
    preview_req: u64,
    preview_loading: Option<(PathBuf, Instant)>,
    preview_last: Option<Arc<PreviewContent>>,
    /// The item the preview scroll positions belong to (reset on change).
    preview_for: Option<PathBuf>,
    preview_text_scroll: UniformListScrollHandle,
    preview_scroll: ScrollHandle,
    /// Inspector width, and an in-progress drag of its edge (x, width at grab).
    preview_w: f32,
    preview_drag: Option<(f32, f32)>,
    /// Expanded sidebar width, and an in-progress drag of its right edge
    /// (x, width at grab). The collapsed icon rail ignores both.
    sidebar_w: f32,
    sidebar_drag: Option<(f32, f32)>,
    /// PDF preview zoom (1.0 = fit width) and its page scroll.
    pdf_zoom: f32,
    pdf_scroll: UniformListScrollHandle,
    /// The row the mouse is currently over: (pane, path). Enter renames it
    /// even when nothing is selected (point-and-rename).
    hovered: Option<(usize, PathBuf)>,
    /// Where a file drag would land right now: (pane, Some(display row)) for
    /// a folder row, (pane, None) for the pane's own directory. Computed from
    /// the drag position on every synthesized drag-move — one source of truth,
    /// so the highlight can't flicker between panes.
    drop_hover: Option<(usize, Option<usize>)>,
    /// Rows being dragged out of a server pane. These never become a macOS
    /// file drag (their paths aren't files on this Mac); dropping them on a
    /// local pane or folder downloads them, on a folder of the same server
    /// moves them there.
    remote_drag: Option<RemoteDrag>,
    /// Last SFTP error (connection/listing), shown as a banner until cleared.
    remote_error: Option<String>,
    /// Remote files open for editing: local copies watched for saves, which
    /// are uploaded back to the server.
    remote_edits: Vec<RemoteEdit>,
    /// A server whose host key is new: asking whether to trust it.
    host_trust: Option<(SftpServer, ssh::UnknownHost)>,
    /// Android phones (MTP) plugged in over USB, listed under Devices.
    phones: Vec<MtpPhone>,
    /// Waterfall sidebar tree: which folders are expanded, their cached child
    /// subfolders, and which are being loaded (to avoid duplicate reads).
    waterfall_expanded: HashSet<PathBuf>,
    waterfall_children: HashMap<PathBuf, Vec<PathBuf>>,
    waterfall_pending: HashSet<PathBuf>,
    /// Each cached waterfall folder's mtime, so the folder watcher can spot an
    /// outside change and invalidate just that folder for a live refresh.
    waterfall_mtime: HashMap<PathBuf, SystemTime>,
    /// Explorer folder tree: expanded nodes, keyed by (sidebar section, folder)
    /// so the same folder under Favorites and This Mac opens independently.
    /// Child listings share the waterfall cache above.
    tree_expanded: HashSet<(String, PathBuf)>,
    /// The folder the tree last revealed under This Mac. Revealing happens once
    /// per navigation, so the user can still collapse the path afterwards.
    tree_revealed: Option<PathBuf>,
    /// Sidebar scroll position, so a newly revealed folder can be scrolled
    /// into view once (`tree_scroll_pending`). `tree_active_ix` is the revealed
    /// row's index among the sidebar's children, found while rendering.
    sidebar_scroll: ScrollHandle,
    tree_scroll_pending: Cell<bool>,
    tree_active_ix: Cell<Option<usize>>,
    /// The tree node the last single click in the sidebar hit, so the second
    /// click of a double-click toggles it even if rows moved in between.
    tree_last_click: Option<(String, PathBuf)>,
    /// A folder just opened from the sidebar itself: revealing it under This
    /// Mac must not scroll the sidebar away from the row that was clicked.
    tree_quiet_reveal: Option<PathBuf>,
    /// Cloud files with a download/evict in flight — shown with the syncing
    /// badge until the operation finishes and the listing is re-read.
    cloud_busy: HashSet<PathBuf>,
    /// A short status message (cloud sync, undo, …) shown as a neutral
    /// banner; the generation lets a stale auto-dismiss leave a newer one be.
    notice: Option<String>,
    notice_gen: u64,
    /// A short status-bar badge ("Copied 3 items") and its timer generation.
    status_flash: Option<String>,
    status_flash_gen: u64,
    /// While true, the title strip shows a small "Copied" badge after a click
    /// copied the path; the generation lets a stale timer leave a newer one be.
    title_copied: bool,
    title_copied_gen: u64,
    /// The trackpad stroke in progress, watched for swipes (up / back down).
    swipe: SwipeTracker,
    /// Bumped per Sync Now; the running sync watch stops when it's stale.
    cloud_sync_gen: u64,
    /// Background copies/moves in flight (the progress panel).
    jobs: Vec<FileJob>,
    next_job_id: u64,
    /// File operations that ⌘Z can reverse, newest last.
    undo_stack: Vec<UndoEntry>,
    /// Inverses of undone operations, for redo (cleared by a fresh action).
    redo_stack: Vec<UndoEntry>,
    /// The tabs/split layout as last written to session.txt (skip rewrites).
    saved_session: String,
    /// The window's size at the last render, saved in session.txt so
    /// "Remember window size" can reopen at it.
    window_size: (f32, f32),
    /// The open Get Info card, if any.
    info_panel: Option<InfoPanel>,
    /// The open "Rename N Items" dialog, if any.
    batch_rename: Option<BatchRename>,
    /// Items put on the pasteboard by ⌘X: a paste of the same items moves
    /// them instead of copying.
    clipboard_cut: Option<Vec<PathBuf>>,
    /// The pending delete confirmation is "Delete Immediately" (no Trash).
    delete_permanent: bool,
    /// Where a ⇧-arrow range selection started: (pane, item).
    kb_pivot: Option<(usize, PathBuf)>,
    /// The F1 shortcut reference, with its filter text, when open.
    shortcut_help: Option<String>,
    /// Bumped on every context-menu hover; a delayed flyout switch only
    /// applies if nothing was hovered since.
    menu_hover_gen: u64,
    /// The Settings view shown by a Settings tab (created on first use).
    settings_view: Option<Entity<Settings>>,
    /// Text macOS is still composing (a dead key like ~ or ´ waiting for its
    /// next key, or an IME): the field it sits in and its length in chars,
    /// just before that field's cursor. Replaced when the composition ends.
    ime_marked: Option<(TextField, usize)>,
}

/// Which cloud store a path belongs to, for routing download/evict.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CloudKind {
    /// iCloud Drive — full download + evict via Foundation.
    ICloud,
    /// A third-party File Provider store (Dropbox, Google Drive, OneDrive, …) —
    /// download works when the provider is running; evict is provider-driven.
    Provider,
}

/// Update-check state shared between the Settings window (which drives the
/// "Check for Updates" button) and the main window (which shows the banner
/// and performs the install).
#[derive(Clone, PartialEq, Default)]
enum UpdateCheck {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// A newer tag (like "v0.2.7") is available to install.
    Available(String),
    /// The GitHub query failed (offline, rate limit, …).
    Failed,
    /// Settings asked the main window to download + install this tag now.
    Install(String),
}

#[derive(Clone, Default)]
struct UpdateCheckGlobal(UpdateCheck);
impl gpui::Global for UpdateCheckGlobal {}

/// Drives the update banner under the titlebar.
#[derive(Clone)]
enum UpdateStatus {
    /// A newer release (tag like "v0.2.4") is available to install.
    Available(String),
    /// The user clicked Update; we're downloading + verifying it now.
    Downloading(String),
    /// The install couldn't complete; carries a short reason.
    Failed(String),
}

impl Shuffle {
    fn new(dir: PathBuf, cx: &mut Context<Self>) -> Self {
        ensure_base_icons(); // real folder/file icons ready before first render
        ensure_sidebar_icons(); // Applications/Documents/… + Mac/home icons
        ensure_dynamic_sidebar_icons(); // cloud providers + mounted volumes
        // Sync + repaint whenever the theme changes (e.g. from Settings).
        cx.observe_global::<ThemeGlobal>(|_, cx| {
            set_active_theme(cx.global::<ThemeGlobal>().0);
            cx.notify();
        })
        .detach();
        // Sync + repaint whenever feature prefs change.
        cx.observe_global::<PrefsGlobal>(|_, cx| {
            set_active_prefs(cx.global::<PrefsGlobal>().0);
            cx.notify();
        })
        .detach();
        // Sync + repaint whenever the saved SFTP servers change (from Settings).
        cx.observe_global::<SftpServersGlobal>(|_, cx| {
            set_active_sftp_servers(cx.global::<SftpServersGlobal>().0.clone());
            cx.notify();
        })
        .detach();
        // Sync + repaint whenever the menu style changes (e.g. from Settings).
        cx.observe_global::<MenuStyleGlobal>(|_, cx| {
            set_active_menu(cx.global::<MenuStyleGlobal>().0);
            cx.notify();
        })
        .detach();
        // Sync the keymap when it changes (e.g. from the Settings window).
        cx.observe_global::<KeymapGlobal>(|_, cx| {
            set_active_keymap(cx.global::<KeymapGlobal>().0.clone());
            cx.notify();
        })
        .detach();
        // React to the Settings window's update checks: an explicit check that
        // finds a new version shows the banner here (even a previously
        // dismissed one), and "Install & Relaunch" starts the self-update.
        cx.observe_global::<UpdateCheckGlobal>(|this, cx| {
            match cx.global::<UpdateCheckGlobal>().0.clone() {
                UpdateCheck::Available(tag) => {
                    this.update = Some(UpdateStatus::Available(tag));
                    cx.notify();
                }
                UpdateCheck::Install(tag) => {
                    if !matches!(this.update, Some(UpdateStatus::Downloading(_))) {
                        this.update = Some(UpdateStatus::Available(tag));
                        this.start_self_update(cx);
                    }
                }
                _ => {}
            }
        })
        .detach();
        // Watch the visible folders for outside changes (a finishing download,
        // a file growing in place, files created/deleted by other apps) via
        // FSEvents: the watcher thread sends coalesced batches, drained here on
        // the main thread, and each affected pane/column is re-listed. The
        // reload re-applies the tab's sort and any active filter, so new files
        // land in the right spot immediately.
        let (fs_tx, mut fs_rx) = futures::channel::mpsc::unbounded::<FsBatch>();
        let watcher = FolderWatcher::spawn(fs_tx);
        let covered = watcher.as_ref().map(|w| w.covered.clone());
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(batch) = fs_rx.next().await {
                if this.update(cx, |this, cx| this.apply_fs_batch(batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Drives being plugged in / ejected (here or in Finder): redraw the
        // sidebar when the set of /Volumes entries changes, so a new USB stick
        // shows up without waiting for some unrelated repaint.
        cx.spawn(async move |this, cx| {
            let names = || -> Vec<std::ffi::OsString> {
                let mut v: Vec<_> = fs::read_dir("/Volumes")
                    .map(|rd| rd.flatten().map(|e| e.file_name()).collect())
                    .unwrap_or_default();
                v.sort();
                v
            };
            let mut last = names();
            loop {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let now = names();
                if now != last {
                    last = now;
                    cx.background_spawn(async { rescan_sidebar_now() }).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
        // Phones come and go over USB without touching /Volumes. Listing USB
        // devices reads the IOKit registry only; no session is opened. As often
        // as the sidebar rescans drives.
        cx.spawn(async move |this, cx| {
            loop {
                let phones = cx.background_spawn(async { mtp_phones() }).await;
                let changed = this.update(cx, |this, cx| {
                    if this.phones != phones {
                        this.phones = phones;
                        cx.notify();
                    }
                });
                if changed.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        })
        .detach();
        // Fallback for what FSEvents can't see — network mounts, cloud folders
        // (providers add files without events), anything that failed to watch:
        // poll each such pane directory — and in Column view every open column
        // — once a second, off-thread so a slow network mount can't stall a
        // frame, and reload whatever changed. Background tabs are re-listed the
        // moment they're shown.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1000))
                    .await;
                // Per pane: (root dir, deeper column dirs). Remote tabs aren't
                // on the local filesystem, so they're skipped.
                let dirs = match this.update(cx, |this, _| {
                    this.panes
                        .iter()
                        .map(|p| {
                            let t = p.active_tab();
                            if t.remote.is_some() || t.search.is_some() {
                                return None;
                            }
                            let chain = if t.view == ViewMode::Columns { t.col_chain.clone() } else { Vec::new() };
                            Some((t.current_dir.clone(), chain))
                        })
                        .collect::<Vec<_>>()
                }) {
                    Ok(d) => d,
                    Err(_) => break,
                };
                let sampled = dirs.clone();
                let covered = covered.clone();
                let sigs = cx
                    .background_spawn(async move {
                        // Folders FSEvents covers report `None` (no change).
                        let cov = covered.as_ref().map(|c| c.lock().unwrap().clone()).unwrap_or_default();
                        let sig = |d: &PathBuf| if cov.contains(d) { None } else { dir_sig(d) };
                        sampled
                            .iter()
                            .map(|d| d.as_ref().map(|(root, chain)| (sig(root), chain.iter().map(sig).collect::<Vec<_>>())))
                            .collect::<Vec<_>>()
                    })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    for (pane, (d, sig)) in dirs.into_iter().zip(sigs).enumerate() {
                        let (Some((dir, chain)), Some((root_sig, chain_sigs))) = (d, sig) else {
                            continue;
                        };
                        // Skip if the pane went away or navigated meanwhile, or
                        // is mid-load (its signature is re-stamped on landing).
                        if pane >= this.panes.len() || this.tab(pane).current_dir != dir || this.tab(pane).loading {
                            continue;
                        }
                        match (this.tab(pane).dir_sig, root_sig) {
                            (Some(prev), Some(now)) if prev != now => {
                                forget_column_listing(&dir);
                                this.reload_pane(pane, cx);
                            }
                            (None, Some(now)) => this.tab_mut(pane).dir_sig = Some(now),
                            _ => {}
                        }
                        // Column view: re-list any deeper column that changed.
                        if this.tab(pane).col_chain != chain {
                            continue;
                        }
                        let mut changed = false;
                        let tab = this.tab_mut(pane);
                        tab.col_sigs.retain(|k, _| chain.contains(k));
                        for (c, now) in chain.iter().zip(chain_sigs) {
                            let Some(now) = now else { continue };
                            match tab.col_sigs.insert(c.clone(), now) {
                                Some(prev) if prev != now => {
                                    forget_column_listing(c);
                                    changed = true;
                                }
                                _ => {}
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    }
                    // Same tick: live-refresh the waterfall tree's folders, and
                    // persist the tab/split layout if it changed.
                    this.refresh_waterfall(cx);
                    this.save_session();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        // Hidden debug harness (SHUFFLE_MQ_SIM=1): drive a marquee + edge drag
        // programmatically and log what the auto-scroll loop does. Synthetic OS
        // mouse events don't reach gpui, so this is how the mechanics are
        // verified end-to-end in-process.
        if std::env::var_os("SHUFFLE_MQ_SIM").is_some() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |this, cx| {
                    let (top, bottom) = {
                        let st = this.tab(0).scroll_handle.0.borrow();
                        let b = st.base_handle.bounds();
                        let top = lu(b.origin.y);
                        (top, top + lu(b.size.height))
                    };
                    eprintln!("[mq-sim] viewport top={top:.0} bottom={bottom:.0}");
                    let mid = (top + bottom) / 2.0;
                    this.begin_marquee(0, 400.0, mid, cx);
                    // Drag 60px past the bottom edge and hold.
                    this.update_marquee(400.0, bottom + 60.0, cx);
                    eprintln!("[mq-sim] begin at y={mid:.0}, cur held at y={:.0}", bottom + 60.0);
                });
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |this, cx| {
                    eprintln!(
                        "[mq-sim] after 3s down: scrolled={:.0} selected={}",
                        this.current_scrolled(0),
                        this.tab(0).selection.len()
                    );
                    // Now hold 40px above the top edge — should scroll back up.
                    let top = {
                        let st = this.tab(0).scroll_handle.0.borrow();
                        lu(st.base_handle.bounds().origin.y)
                    };
                    this.update_marquee(400.0, top - 40.0, cx);
                });
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |this, cx| {
                    eprintln!(
                        "[mq-sim] after 3s up: scrolled={:.0} selected={}",
                        this.current_scrolled(0),
                        this.tab(0).selection.len()
                    );
                    this.end_marquee(cx);
                    eprintln!("[mq-sim] done");
                });
            })
            .detach();
        }
        // Rebuild icons when the icon pack changes.
        cx.observe_global::<IconPackGlobal>(|this, cx| {
            set_active_icon_pack(cx.global::<IconPackGlobal>().0.clone());
            clear_icon_cache();
            ensure_base_icons();
            ensure_sidebar_icons();
            ensure_dynamic_sidebar_icons();
            cx.notify();
            this.prewarm_icons(cx);
        })
        .detach();
        Self {
            panes: vec![Pane::new(dir)],
            active_pane: 0,
            split_ratio: 0.5,
            divider_drag: None,
            split_epoch: 0,
            collapse_anim: None,
            fade_ticker: false,
            recents: read_path_list("recents.txt"),
            saved_searches: load_saved_searches(),
            bookmarks: read_path_list("bookmarks.txt"),
            groups: load_groups(),
            sidebar_menu: None,
            group_dialog: None,
            collapsed_sections: read_string_list("collapsed_sections.txt").into_iter().collect(),
            resize: None,
            scroll_drag: None,
            hbar_drag: None,
            focus: cx.focus_handle(),
            palette_open: false,
            query: String::new(),
            query_cursor: 0,
            query_anchor: None,
            palette_hist: read_string_list("palette_history.txt"),
            palette_hist_pos: None,
            palette_items: Vec::new(),
            selected: 0,
            palette_actions: None,
            search_gen: 0,
            palette_scroll: ScrollHandle::new(),
            index: None,
            index_building: false,
            index_built: None,
            index_dirty: false,
            index_build_time: Duration::ZERO,
            visits: VisitLog::load(),
            context_menu: None,
            rename: None,
            sort_menu: None,
            confirm_delete: None,
            pending_paste: None,
            next_load_gen: 0,
            watcher,
            watch_dirs: Vec::new(),
            marquee: None,
            drag_candidate: None,
            remote_copied: None,
            server_dialog: None,
            ssh_ask: false,
            server_history: read_string_list("servers.txt"),
            term_input: String::new(),
            term_output: Vec::new(),
            term_focused: false,
            term_scroll: ScrollHandle::new(),
            update: None,
            preview_page: 0,
            preview_req: 0,
            preview_loading: None,
            preview_last: None,
            preview_for: None,
            preview_text_scroll: UniformListScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            preview_w: PREVIEW_W_DEFAULT,
            preview_drag: None,
            sidebar_w: SIDEBAR_W_DEFAULT,
            sidebar_drag: None,
            pdf_zoom: 1.0,
            pdf_scroll: UniformListScrollHandle::new(),
            hovered: None,
            drop_hover: None,
            remote_drag: None,
            remote_error: None,
            remote_edits: Vec::new(),
            host_trust: None,
            phones: Vec::new(),
            waterfall_expanded: HashSet::new(),
            waterfall_children: HashMap::new(),
            waterfall_pending: HashSet::new(),
            waterfall_mtime: HashMap::new(),
            tree_expanded: HashSet::new(),
            tree_revealed: None,
            sidebar_scroll: ScrollHandle::new(),
            tree_scroll_pending: Cell::new(false),
            tree_active_ix: Cell::new(None),
            tree_last_click: None,
            tree_quiet_reveal: None,
            cloud_busy: HashSet::new(),
            notice: None,
            notice_gen: 0,
            status_flash: None,
            status_flash_gen: 0,
            title_copied: false,
            title_copied_gen: 0,
            swipe: SwipeTracker::default(),
            cloud_sync_gen: 0,
            jobs: Vec::new(),
            next_job_id: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_session: String::new(),
            window_size: (0.0, 0.0),
            info_panel: None,
            batch_rename: None,
            clipboard_cut: None,
            delete_permanent: false,
            kb_pivot: None,
            shortcut_help: None,
            menu_hover_gen: 0,
            settings_view: None,
            ime_marked: None,
        }
    }

    // ----- pane / tab accessors -----

    fn pane(&self, ix: usize) -> &Pane {
        &self.panes[ix]
    }

    fn pane_mut(&mut self, ix: usize) -> &mut Pane {
        &mut self.panes[ix]
    }

    fn tab(&self, pane: usize) -> &Tab {
        self.panes[pane].active_tab()
    }

    fn tab_mut(&mut self, pane: usize) -> &mut Tab {
        self.panes[pane].active_tab_mut()
    }

    fn active_tab(&self) -> &Tab {
        self.tab(self.active_pane)
    }

    /// The window title: the active tab's folder path (none on a Settings tab).
    fn title_text(&self) -> Option<String> {
        let tab = self.active_tab();
        (!tab.settings).then(|| match &tab.remote {
            Some(Remote::Mtp(phone)) => format!("{}: {}", phone.name, tab.current_dir.display()),
            r => title_path(&tab.current_dir, r.as_ref().and_then(Remote::sftp)),
        })
    }

    // ----- right-click context menu -----

    fn open_context_menu(&mut self, pane: usize, x: f32, y: f32, target: Option<(PathBuf, bool)>, cx: &mut Context<Self>) {
        self.active_pane = pane.min(self.panes.len() - 1);
        let pane = self.active_pane;
        self.rename = None;
        // Remote (SFTP) tabs get a reduced menu — the local-only actions
        // (Quick Actions, Compress, Tags, aliases, Reveal in Finder…) don't
        // apply to a remote path.
        let nodes = if self.tab(pane).remote.is_some() {
            self.menu_nodes_remote(pane, target.clone())
        } else {
            self.menu_nodes_root(pane, target.clone())
        };
        self.context_menu = Some(ContextMenu {
            x,
            y,
            target,
            nodes,
            open_sub: None,
            sel_root: None,
            sel_sub: None,
        });
        cx.notify();
    }

    fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Mouse entered a root row: highlight it, and open/close the flyout
    /// (hovering a submenu parent opens it immediately, Finder-style).
    fn menu_hover_root(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(m) = self.context_menu.as_mut() else { return };
        let want_sub = matches!(m.nodes.get(i), Some(MenuNode::Sub { .. })).then_some(i);
        if m.sel_root == Some(i) && m.sel_sub.is_none() && m.open_sub == want_sub {
            return;
        }
        m.sel_root = Some(i);
        m.sel_sub = None;
        self.menu_hover_gen += 1;
        // A flyout is open and the pointer crossed another row — usually on
        // its way diagonally to the flyout. Highlight the row now but switch
        // the flyout only if the pointer is still there a moment later (the
        // grace period native menus use); reaching the flyout cancels it.
        if m.open_sub.is_some() && m.open_sub != Some(i) {
            let gen = self.menu_hover_gen;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(260)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.menu_hover_gen != gen {
                        return;
                    }
                    if let Some(m) = this.context_menu.as_mut() {
                        if m.sel_root == Some(i) && m.sel_sub.is_none() {
                            m.open_sub = want_sub;
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        m.open_sub = want_sub;
        cx.notify();
    }

    /// Mouse entered a flyout row: it's the target, so the flyout's parent
    /// stays the highlighted root row and any pending switch is cancelled.
    fn menu_hover_sub(&mut self, j: usize, cx: &mut Context<Self>) {
        let Some(m) = self.context_menu.as_mut() else { return };
        if m.sel_sub == Some(j) && m.sel_root == m.open_sub {
            return;
        }
        m.sel_sub = Some(j);
        m.sel_root = m.open_sub;
        self.menu_hover_gen += 1;
        cx.notify();
    }

    /// Run the action behind a row (`sub` addresses into the open flyout).
    fn menu_invoke(&mut self, root: usize, sub: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let op = {
            let Some(m) = self.context_menu.as_ref() else { return };
            let node = match (m.nodes.get(root), sub) {
                (Some(MenuNode::Sub { items, .. }), Some(j)) => items.get(j),
                (node, None) => node,
                _ => None,
            };
            match node {
                Some(MenuNode::Item { on, .. }) => on.clone(),
                _ => return,
            }
        };
        op(self, window, cx);
    }

    /// Keyboard navigation while the context menu is open (it's modal: every
    /// key is swallowed). Arrows move, → opens a flyout, ← returns, Enter
    /// invokes, Esc closes.
    fn menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        match key {
            "escape" => self.close_context_menu(cx),
            "down" | "up" => {
                let delta: isize = if key == "down" { 1 } else { -1 };
                if let Some(m) = self.context_menu.as_mut() {
                    if m.sel_sub.is_some() {
                        if let Some(MenuNode::Sub { items, .. }) =
                            m.open_sub.and_then(|i| m.nodes.get(i))
                        {
                            m.sel_sub = step_menu_sel(items, m.sel_sub, delta);
                        }
                    } else {
                        m.sel_root = step_menu_sel(&m.nodes, m.sel_root, delta);
                        // Moving in the root closes any open flyout.
                        m.open_sub = None;
                    }
                    cx.notify();
                }
            }
            "right" => {
                if let Some(m) = self.context_menu.as_mut() {
                    if let Some(i) = m.sel_root {
                        if let Some(MenuNode::Sub { items, .. }) = m.nodes.get(i) {
                            m.open_sub = Some(i);
                            m.sel_sub = step_menu_sel(items, None, 1);
                            cx.notify();
                        }
                    }
                }
            }
            "left" => {
                if let Some(m) = self.context_menu.as_mut() {
                    if m.open_sub.is_some() {
                        m.open_sub = None;
                        m.sel_sub = None;
                        cx.notify();
                    }
                }
            }
            "enter" => {
                let hit = self.context_menu.as_ref().and_then(|m| {
                    let root = m.sel_root?;
                    match (m.nodes.get(root)?, m.sel_sub) {
                        (MenuNode::Sub { .. }, None) => Some((root, None, true)),
                        (MenuNode::Sub { .. }, Some(j)) => Some((root, Some(j), false)),
                        (MenuNode::Item { .. }, _) => Some((root, None, false)),
                        _ => None,
                    }
                });
                match hit {
                    // Enter on a submenu parent opens it, like →.
                    Some((_, None, true)) => self.menu_key("right", window, cx),
                    Some((root, sub, false)) => self.menu_invoke(root, sub, window, cx),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Re-read a pane's current directory contents (after a create/trash).
    fn refresh_pane(&mut self, pane: usize, cx: &mut Context<Self>) {
        clear_column_cache();
        self.reload_pane(pane, cx);
    }

    /// Load (or reload) a pane's directory without blocking the UI thread on
    /// disk I/O: a cheap pass (names + folder bit) for first paint, then a
    /// parallel stat pass that fills in sizes/dates. Both run on the background
    /// executor; a newer load (`load_gen`) makes older results drop on the floor.
    /// Re-listing the folder already shown keeps its rows up until the new ones
    /// land, so a refresh never flickers.
    fn reload_pane(&mut self, pane: usize, cx: &mut Context<Self>) {
        // Remote (SFTP) tabs load over the network on a background thread.
        if self.tab(pane).remote.is_some() {
            self.reload_remote_pane(pane, cx);
            return;
        }
        if let Some(query) = self.tab(pane).search.clone() {
            self.reload_search_tab(pane, query, cx);
            return;
        }
        let dir = self.tab(pane).current_dir.clone();
        let flat = self.tab(pane).flat;
        self.note_folder_opened(&dir, cx);
        ensure_dynamic_sidebar_icons(); // pick up newly-mounted volumes/cloud
        self.next_load_gen += 1;
        let gen = self.next_load_gen;
        let same_dir = self.tab(pane).listed.as_deref() == Some(dir.as_path());
        {
            let tab = self.tab_mut(pane);
            tab.load_gen = gen;
            tab.loading = true;
            tab.reload_queued = false;
        }

        let slot: Arc<(Mutex<Option<Listing>>, Condvar)> = Arc::default();
        let fast = {
            let (slot, d) = (slot.clone(), dir.clone());
            cx.background_spawn(async move {
                // Stamp the signature *before* reading so a change racing the
                // read bumps it again and the poller catches it next tick.
                let sig = dir_sig(&d);
                let entries = if flat { read_entries_flat(&d, FLAT_CAP).0 } else { read_entries_fast(&d) };
                *slot.0.lock().unwrap() = Some((sig, entries));
                slot.1.notify_all();
            })
        };
        if !same_dir {
            // A different folder: give the cheap pass a moment so local folders
            // paint in this same frame instead of flashing empty. A slow mount
            // just misses the budget and shows an empty list until it lands.
            let ready = {
                let guard = slot.0.lock().unwrap();
                let (mut guard, _) = slot.1.wait_timeout_while(guard, FAST_LOAD_BUDGET, |v| v.is_none()).unwrap();
                guard.take()
            };
            match ready {
                Some((sig, entries)) => self.finish_fast_load(pane, sig, entries, cx),
                None => {
                    let tab = self.tab_mut(pane);
                    tab.entries.clear();
                    tab.find_results.clear();
                    tab.listed = None;
                    cx.notify();
                }
            }
        }

        cx.spawn(async move |this, cx| {
            fast.await;
            let pending = slot.0.lock().unwrap().take(); // None = applied above
            let current = this
                .update(cx, |this, cx| {
                    if !this.load_is_current(pane, gen, &dir) {
                        return false;
                    }
                    if let Some((sig, entries)) = pending {
                        this.finish_fast_load(pane, sig, entries, cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            // Fill full metadata in the background, then swap it in if still current.
            let d = dir.clone();
            let full = cx
                .background_spawn(async move { if flat { read_entries_flat(&d, FLAT_CAP).0 } else { read_entries(&d) } })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.load_is_current(pane, gen, &dir) {
                    return;
                }
                this.apply_listing(pane, full, true, cx);
                this.tab_mut(pane).loading = false;
                if std::mem::take(&mut this.tab_mut(pane).reload_queued) {
                    this.reload_pane(pane, cx);
                }
            });
        })
        .detach();
    }

    /// Re-run a search-results tab's search in the background and list its hits.
    fn reload_search_tab(&mut self, pane: usize, query: String, cx: &mut Context<Self>) {
        self.next_load_gen += 1;
        let gen = self.next_load_gen;
        let dir = self.tab(pane).current_dir.clone();
        {
            let tab = self.tab_mut(pane);
            tab.load_gen = gen;
            tab.loading = true;
            tab.reload_queued = false;
        }
        cx.notify();
        let index = self.index.clone();
        let frecency = self.visits.frecency(&home_dir());
        let home = home_dir();
        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_spawn(async move { search_result_entries(&search_all(&query, index.as_deref(), &frecency, &home)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.load_is_current(pane, gen, &dir) {
                    return;
                }
                this.apply_listing(pane, entries, true, cx);
                this.tab_mut(pane).loading = false;
            });
        })
        .detach();
    }

    /// Flat view on / off for `pane`'s current tab (local folders only).
    fn toggle_flat_view(&mut self, pane: usize, cx: &mut Context<Self>) {
        if self.tab(pane).remote.is_some() || self.tab(pane).settings || self.current_search(pane).is_some() {
            return;
        }
        let tab = self.tab_mut(pane);
        tab.flat = !tab.flat;
        tab.selection.clear();
        tab.anchor = None;
        if tab.flat {
            self.set_notice(format!("Flat view: files in all subfolders (up to {FLAT_CAP})"), cx);
        }
        self.reload_pane(pane, cx);
    }

    /// Whether load `gen` of `dir` is still the one `pane` is waiting for.
    fn load_is_current(&self, pane: usize, gen: u64, dir: &Path) -> bool {
        pane < self.panes.len() && self.tab(pane).load_gen == gen && self.tab(pane).current_dir == dir
    }

    /// Swap in a load's cheap (no-stat) listing along with the folder
    /// signature that was taken just before it.
    fn finish_fast_load(&mut self, pane: usize, sig: Option<DirSig>, entries: Vec<Entry>, cx: &mut Context<Self>) {
        self.tab_mut(pane).dir_sig = sig;
        self.apply_listing(pane, entries, false, cx);
    }

    /// Install a fresh listing of the pane's current folder: re-apply the sort
    /// and filter, keep the selection pointed at things that still exist, and
    /// finish any pending reveal. `full` = the stat pass (sizes/dates known).
    fn apply_listing(&mut self, pane: usize, mut entries: Vec<Entry>, full: bool, cx: &mut Context<Self>) {
        let dir = self.tab(pane).current_dir.clone();
        let same_dir = self.tab(pane).listed.as_deref() == Some(dir.as_path());
        // Previous display order, for the selection fallback.
        let old: Vec<String> = if same_dir {
            self.tab(pane).entries.iter().map(|e| e.name.clone()).collect()
        } else {
            Vec::new()
        };
        if same_dir && !full {
            // Re-listing the folder we're showing: carry over the sizes/dates
            // we already know, so rows don't blank to "--" (or jump around in
            // a size/date sort) until the stat pass lands.
            let known: HashMap<&str, &Entry> =
                self.tab(pane).entries.iter().filter(|e| e.loaded).map(|e| (e.name.as_str(), e)).collect();
            for e in &mut entries {
                if let Some(k) = known.get(e.name.as_str()).filter(|k| k.is_dir == e.is_dir) {
                    e.size = k.size;
                    e.modified = k.modified;
                    e.created = k.created;
                    e.loaded = true;
                }
            }
        }
        if full {
            validate_listing_caches(&dir, &entries);
        }
        {
            let tab = self.tab_mut(pane);
            tab.entries = entries;
            tab.listed = Some(dir.clone());
        }
        self.sort_tab(pane);
        if self.tab(pane).find_query.is_some() {
            self.recompute_find(pane);
        }
        if same_dir {
            self.reselect_after_reload(pane, &old, cx);
        }
        if let Some(p) = self.tab_mut(pane).pending_reveal.take() {
            self.scroll_to_path(pane, &p, cx);
        }
        cx.notify();
        self.prewarm_icons(cx);
    }

    /// After a re-listing of the same folder: drop selected items that are
    /// gone, and if the anchor vanished move it to the nearest surviving row
    /// above it (see [`fallback_anchor`]). Only this folder's items are
    /// touched — a Column-view selection can live in a deeper folder.
    fn reselect_after_reload(&mut self, pane: usize, old: &[String], cx: &mut Context<Self>) {
        let dir = self.tab(pane).current_dir.clone();
        let tab = self.tab_mut(pane);
        if tab.selection.is_empty() && tab.anchor.is_none() {
            return;
        }
        let present: HashSet<&str> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        let here = |p: &Path| p.parent() == Some(dir.as_path());
        let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        tab.selection.retain(|p| !here(p) || present.contains(name_of(p).as_str()));
        let fate = match &tab.anchor {
            Some(a) if here(a) => fallback_anchor(old, &name_of(a), |n| present.contains(n)),
            _ => AnchorFallback::Keep,
        };
        match fate {
            AnchorFallback::Keep => {}
            AnchorFallback::Clear => tab.anchor = None,
            AnchorFallback::Move(i) => {
                let p = dir.join(&old[i]);
                if tab.selection.is_empty() {
                    tab.selection.insert(p.clone());
                }
                self.focus_entry(pane, p, cx);
            }
        }
    }

    /// Point the folder watcher at what's on screen: each pane's active local
    /// folder, plus every open column in Column view. Cheap when nothing
    /// changed (called every frame); hidden tabs aren't watched — they're
    /// re-listed when shown.
    fn sync_watches(&mut self) {
        let Some(w) = &self.watcher else { return };
        let mut dirs: Vec<PathBuf> = Vec::new();
        for p in &self.panes {
            let t = p.active_tab();
            if t.remote.is_some() {
                continue;
            }
            dirs.push(t.current_dir.clone());
            if t.view == ViewMode::Columns {
                dirs.extend(t.col_chain.iter().cloned());
            }
        }
        if dirs != self.watch_dirs {
            w.set(dirs.clone());
            self.watch_dirs = dirs;
        }
    }

    /// React to a coalesced batch of filesystem changes: drop caches for the
    /// changed paths and re-list each pane / column showing an affected folder.
    fn apply_fs_batch(&mut self, batch: FsBatch, cx: &mut Context<Self>) {
        for p in &batch.paths {
            invalidate_path_caches(p);
        }
        let mut columns_changed = false;
        for pane in 0..self.panes.len() {
            let tab = self.tab(pane);
            if tab.remote.is_some() {
                continue;
            }
            if batch.dirs.contains(&tab.current_dir) {
                forget_column_listing(&tab.current_dir.clone());
                if self.tab(pane).loading {
                    // Let the in-flight load finish, then go again.
                    self.tab_mut(pane).reload_queued = true;
                } else {
                    self.reload_pane(pane, cx);
                }
            }
            let tab = self.tab(pane);
            if tab.view == ViewMode::Columns {
                for c in tab.col_chain.iter().filter(|c| batch.dirs.contains(*c)) {
                    forget_column_listing(c);
                    columns_changed = true;
                }
            }
        }
        if columns_changed {
            cx.notify();
        }
    }

    /// Load a remote SFTP directory listing on a background thread, then swap
    /// it in if the tab is still on that path.
    fn reload_remote_pane(&mut self, pane: usize, cx: &mut Context<Self>) {
        let Some(remote) = self.tab(pane).remote.clone() else {
            return;
        };
        let dir = self.tab(pane).current_dir.clone();
        let path = dir.to_string_lossy().into_owned();
        self.next_load_gen += 1;
        let gen = self.next_load_gen;
        let same_dir = self.tab(pane).listed.as_deref() == Some(dir.as_path());
        let tab = self.tab_mut(pane);
        tab.load_gen = gen;
        // A new folder shows empty until its listing arrives; a refresh of the
        // same folder keeps the current rows up meanwhile (no flash).
        if !same_dir {
            tab.entries.clear();
            tab.find_results.clear();
            tab.listed = None;
        }
        cx.notify();
        let remote = remote.for_connect();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let result = cx
                .background_spawn(async move { remote.list(&p) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if pane >= this.panes.len()
                    || this.tab(pane).load_gen != gen
                    || this.tab(pane).current_dir != dir
                {
                    return;
                }
                match result {
                    Ok(entries) => {
                        this.tab_mut(pane).entries = entries;
                        this.tab_mut(pane).listed = Some(dir.clone());
                        this.remote_error = None;
                        this.sort_tab(pane);
                        if this.tab(pane).find_query.is_some() {
                            this.recompute_find(pane);
                        }
                        this.prewarm_icons(cx);
                    }
                    Err(e) => {
                        let tab = this.tab_mut(pane);
                        tab.entries.clear();
                        tab.find_results.clear();
                        tab.listed = None;
                        this.remote_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run a remote operation off-thread, then reload the pane (or show the
    /// error). The closure captures the server + parameters it needs.
    fn run_remote<F>(&mut self, pane: usize, op: F, cx: &mut Context<Self>)
    where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { op() }).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.remote_error = None;
                        if pane < this.panes.len() {
                            this.reload_pane(pane, cx);
                        }
                    }
                    Err(e) => {
                        this.remote_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// A unique child name in a remote dir, computed from the current listing.
    fn unique_remote_name(&self, pane: usize, base: &str) -> String {
        let names: Vec<String> = self.tab(pane).entries.iter().map(|e| e.name.clone()).collect();
        if !names.iter().any(|n| n == base) {
            return base.to_string();
        }
        for i in 2..1000 {
            let cand = format!("{base} {i}");
            if !names.iter().any(|n| n == &cand) {
                return cand;
            }
        }
        base.to_string()
    }

    /// Make a new folder (or empty file) on the remote server; the new item is
    /// selected when the listing refreshes (press Enter to rename it).
    fn new_remote_item(&mut self, pane: usize, is_dir: bool, cx: &mut Context<Self>) {
        let Some(remote) = self.tab(pane).remote.clone() else {
            return;
        };
        let base = if is_dir { "untitled folder" } else { "untitled file" };
        let name = self.unique_remote_name(pane, base);
        let path = self.tab(pane).current_dir.join(&name);
        let remote_path = path.to_string_lossy().into_owned();
        let remote = remote.for_connect();
        cx.spawn(async move |this, cx| {
            let rp = remote_path.clone();
            let r = cx
                .background_spawn(async move {
                    if is_dir {
                        remote.make_folder(&rp)
                    } else {
                        remote.make_file(&rp)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if pane >= this.panes.len() {
                    return;
                }
                match r {
                    Ok(()) => {
                        this.remote_error = None;
                        this.tab_mut(pane).selection = std::iter::once(path.clone()).collect();
                        this.tab_mut(pane).anchor = Some(path);
                        this.reload_pane(pane, cx);
                    }
                    Err(e) => {
                        this.remote_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Upload local file(s) into a remote directory on `pane`.
    fn upload_to_remote(&mut self, pane: usize, remote_dir: PathBuf, locals: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(remote) = self.tab(pane).remote.clone() else {
            return;
        };
        let dir = remote_dir.to_string_lossy().into_owned();
        if let Remote::Sftp(server) = remote.clone() {
            let label = format!("Uploading {} to {}", items_label(locals.len()), server.name);
            let job = RemoteJob::Upload { server, dir, locals, plan: Arc::new(Mutex::new(None)) };
            self.start_remote_job(job, label, None, cx);
            return;
        }
        let remote = remote.for_connect();
        self.run_remote(
            pane,
            move || {
                for local in &locals {
                    remote.upload(local, &dir)?;
                }
                Ok(())
            },
            cx,
        );
    }

    /// Re-apply this tab's sort criterion to its entries.
    fn sort_tab(&mut self, pane: usize) {
        self.tab_mut(pane).resort();
    }

    /// Flip the global "Group by Kind" preference and re-sort every tab.
    fn toggle_group_by_kind(&mut self, cx: &mut Context<Self>) {
        let mut np = prefs();
        np.group_by_kind = !np.group_by_kind;
        apply_prefs(np, cx);
        for pane in self.panes.iter_mut() {
            for tab in pane.tabs.iter_mut() {
                tab.resort();
            }
        }
        cx.notify();
    }

    /// Set the sort criterion (clicking the same column toggles direction).
    fn set_sort(&mut self, pane: usize, key: SortKey, cx: &mut Context<Self>) {
        {
            let tab = self.tab_mut(pane);
            if tab.sort_key == key && key != SortKey::None {
                tab.sort_asc = !tab.sort_asc;
            } else {
                tab.sort_key = key;
                tab.sort_asc = true;
            }
        }
        self.sort_tab(pane);
        if self.tab(pane).find_query.is_some() {
            self.recompute_find(pane);
        }
        cx.notify();
    }

    /// Switch how a pane displays its items.
    fn set_view(&mut self, pane: usize, mode: ViewMode, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.tab_mut(pane).view = mode;
        // Gallery needs a focused item + its preview to show something at once.
        if mode == ViewMode::Gallery {
            let sel = self.tab(pane).anchor.clone().or_else(|| {
                let dir = self.tab(pane).current_dir.clone();
                self.tab(pane)
                    .entries
                    .iter()
                    .find(|e| !e.is_dir)
                    .map(|e| dir.join(&e.name))
            });
            if let Some(p) = sel {
                self.tab_mut(pane).anchor = Some(p.clone());
                self.ensure_preview(p, true, cx);
            }
        }
        cx.notify();
    }

    fn new_folder(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab(pane).search.is_some() {
            self.set_notice(SEARCH_NOT_A_FOLDER.into(), cx);
            return;
        }
        if self.tab(pane).remote.is_some() {
            self.new_remote_item(pane, true, cx);
            return;
        }
        let dir = self.tab(pane).current_dir.clone();
        let path = unique_child(&dir, "untitled folder");
        match fs::create_dir(&path) {
            Ok(()) => {
                self.push_undo(UndoOp::Created(vec![path.clone()]));
                self.refresh_pane(pane, cx);
                self.reveal_and_rename(pane, path, window, cx);
            }
            Err(e) => self.set_notice(create_failed_notice("folder", &dir, &e), cx),
        }
    }

    fn new_file(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab(pane).search.is_some() {
            self.set_notice(SEARCH_NOT_A_FOLDER.into(), cx);
            return;
        }
        if self.tab(pane).remote.is_some() {
            self.new_remote_item(pane, false, cx);
            return;
        }
        let dir = self.tab(pane).current_dir.clone();
        let path = unique_child(&dir, "untitled file");
        match fs::File::create(&path) {
            Ok(_) => {
                self.push_undo(UndoOp::Created(vec![path.clone()]));
                self.refresh_pane(pane, cx);
                self.reveal_and_rename(pane, path, window, cx);
            }
            Err(e) => self.set_notice(create_failed_notice("file", &dir, &e), cx),
        }
    }

    /// Scroll an item into view in `pane`, select it, and make it the focused
    /// entry (inspector target / rename target).
    /// Open a folder (or a file's folder, with the file selected) that came
    /// from outside the app, in a new tab of the active pane — unless that
    /// pane is already showing it.
    fn open_external(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let is_dir = path.is_dir();
        let dir = if is_dir { path.clone() } else { path.parent().map(Path::to_path_buf).unwrap_or_else(home_dir) };
        let pane = self.active_pane.min(self.panes.len() - 1);
        if self.tab(pane).current_dir != dir || self.tab(pane).remote.is_some() || self.tab(pane).settings || self.tab(pane).search.is_some() {
            self.new_tab_in(pane, cx);
            self.navigate_in(pane, dir, cx);
        }
        if !is_dir {
            self.reveal_in_pane(pane, path, cx);
        }
        cx.notify();
    }

    fn reveal_in_pane(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        if !self.scroll_to_path(pane, &path, cx) {
            // Not listed yet (the folder is still re-reading): scroll once it is.
            self.tab_mut(pane).pending_reveal = Some(path.clone());
        }
        self.tab_mut(pane).selection = std::iter::once(path.clone()).collect();
        self.focus_entry(pane, path, cx);
    }

    /// Scroll `path` to the middle of the pane's list. `false` if it isn't in
    /// the current listing.
    fn scroll_to_path(&mut self, pane: usize, path: &Path, cx: &mut Context<Self>) -> bool {
        let paths = self.display_paths(pane);
        if let Some(ix) = paths.iter().position(|p| p == path) {
            let (view, off) = {
                let tab = self.tab(pane);
                let off = usize::from(
                    tab.find_query.is_none()
                        && prefs().show_parent
                        && tab.current_dir.parent().is_some(),
                );
                (tab.view, off)
            };
            let item = match view {
                ViewMode::Icons => ix / self.icon_cols(pane),
                _ => self.tab(pane).entry_row(ix) + off,
            };
            self.tab(pane).scroll_handle.scroll_to_item(item, ScrollStrategy::Center);
            self.mark_scrolled(pane, cx);
            return true;
        }
        false
    }

    /// Scroll a freshly-created item into view, select it, and open the name
    /// editor so the user can type the real name immediately. Enter with
    /// nothing typed, Escape, or clicking elsewhere keeps the default name.
    fn reveal_and_rename(
        &mut self,
        pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_in_pane(pane, path.clone(), cx);
        self.begin_rename(pane, path, window, cx);
    }

    /// Quick Look the current selection (⇧Space or ⌘Y). Uses macOS
    /// `qlmanage -p`, which pops the system preview panel. Local files only —
    /// remote (SFTP) items aren't on disk for QuickLook to read.
    fn quick_look(&self, pane: usize) {
        if self.tab(pane).remote.is_some() {
            return;
        }
        let mut paths: Vec<PathBuf> = self.tab(pane).selection.iter().cloned().collect();
        if paths.is_empty() {
            if let Some(a) = self.tab(pane).anchor.clone() {
                paths.push(a);
            }
        }
        if paths.is_empty() {
            return;
        }
        paths.sort();
        let _ = Command::new("qlmanage")
            .arg("-p")
            .args(&paths)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    fn open_path(&mut self, pane: usize, path: PathBuf, is_dir: bool, cx: &mut Context<Self>) {
        // Packages (apps, Pages documents…) are directories, but opening one
        // should *launch* it like Finder — browse inside via right-click →
        // Show Package Contents. Listed entries already say `is_dir: false`
        // for them; this catches callers that pass a plain folder check.
        let local = self.tab(pane).remote.is_none();
        let package = is_dir && local && is_package(&path);
        if is_dir && !package {
            self.navigate_in(pane, path, cx);
        } else if !package && !local {
            // Remote file → download to ~/Downloads, then open it.
            self.download_remote(pane, path, None, true, cx);
        } else {
            let _ = Command::new("open").arg(&path).spawn();
        }
    }

    /// Download a remote file to a local directory (default: ~/Downloads) on a
    /// background thread; optionally `open` it when finished.
    fn download_remote(
        &mut self,
        pane: usize,
        remote_path: PathBuf,
        dest_dir: Option<PathBuf>,
        open_after: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = self.tab(pane).remote.clone() else {
            return;
        };
        let name = remote_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".into());
        let dest_dir = dest_dir.unwrap_or_else(|| home_dir().join("Downloads"));
        // Finder-style "name 2.ext" when the name is taken, like uploads.
        let taken = names_in(&dest_dir);
        let local = dest_dir.join(unique_name_among(&name, false, &taken));
        if let Remote::Sftp(server) = remote.clone() {
            let remote = remote_path.to_string_lossy().into_owned();
            let label = format!("Downloading “{name}”");
            self.start_remote_job(RemoteJob::Download { server, remote, local, open_after }, label, None, cx);
            return;
        }
        let path = remote_path.to_string_lossy().into_owned();
        let remote = remote.for_connect();
        cx.spawn(async move |this, cx| {
            let l = local.clone();
            let result = cx
                .background_spawn(async move {
                    let _ = fs::create_dir_all(l.parent().unwrap_or(&l));
                    remote.download(&path, &l).map(|_| l)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(local) => {
                        this.remote_error = None;
                        if open_after {
                            let _ = Command::new("open").arg(&local).spawn();
                        }
                    }
                    Err(e) => this.remote_error = Some(format!("Download failed: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Copy items on `remote` (files or, from a phone, whole folders) into
    /// the local folder `dest`, keeping both when a name is taken there. The
    /// folder watcher refreshes whichever pane shows `dest`.
    fn download_remote_into(&mut self, remote: Remote, paths: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        // Servers: one transfer per file, with progress, pause and resume.
        if let Remote::Sftp(server) = &remote {
            let mut taken = names_in(&dest);
            for p in paths {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let unique = unique_name_among(&name, false, &taken);
                taken.insert(unique.clone());
                let job = RemoteJob::Download {
                    server: server.clone(),
                    remote: p.to_string_lossy().into_owned(),
                    local: dest.join(unique),
                    open_after: false,
                };
                self.start_remote_job(job, format!("Downloading “{name}”"), None, cx);
            }
            return;
        }
        let remote = remote.for_connect();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    for p in &paths {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let local = dest.join(unique_name_among(&name, false, &names_in(&dest)));
                        remote.download(&p.to_string_lossy(), &local)?;
                    }
                    Ok::<(), String>(())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.remote_error = result.err().map(|e| format!("Download failed: {e}"));
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask to move the current selection (or the focused item) to Trash.
    fn request_delete(&mut self, pane: usize, cx: &mut Context<Self>) {
        let mut paths: Vec<PathBuf> = self.tab(pane).selection.iter().cloned().collect();
        if paths.is_empty() {
            if let Some(a) = self.tab(pane).anchor.clone() {
                paths.push(a);
            }
        }
        if paths.is_empty() {
            return;
        }
        paths.sort();
        self.confirm_delete = Some((pane, paths));
        self.delete_permanent = false;
        cx.notify();
    }

    /// Carry out a confirmed delete: Trash locally, or permanently remove on a
    /// remote server (no Trash exists there).
    fn perform_delete(&mut self, cx: &mut Context<Self>) {
        if let Some((pane, paths)) = self.confirm_delete.take() {
            {
                let tab = self.tab_mut(pane);
                tab.selection.clear();
                tab.anchor = None;
            }
            if let Some(remote) = self.tab(pane).remote.as_ref().map(Remote::for_connect) {
                let remote_paths: Vec<String> =
                    paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                self.run_remote(
                    pane,
                    move || {
                        for rp in &remote_paths {
                            remote.delete(rp)?;
                        }
                        Ok(())
                    },
                    cx,
                );
            } else if std::mem::take(&mut self.delete_permanent) {
                // ⌥⌘⌫: gone for good (the dialog said so) — no Trash, no undo.
                let mut failed = 0;
                for p in &paths {
                    let r = if fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
                        fs::remove_dir_all(p)
                    } else {
                        fs::remove_file(p)
                    };
                    failed += usize::from(r.is_err());
                }
                if failed > 0 {
                    self.remote_error = Some(format!("Couldn't delete {}", items_label(failed)));
                }
                self.refresh_pane(pane, cx);
            } else {
                self.trash_items(pane, &paths, cx);
            }
        }
        cx.notify();
    }

    /// Move local items to the Trash, remembering where each went so ⌘Z can
    /// put them back.
    fn trash_items(&mut self, pane: usize, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut failed: Vec<PathBuf> = Vec::new();
        for p in paths {
            match trash_path(p) {
                Some(t) => moved.push((p.clone(), t)),
                None => failed.push(p.clone()),
            }
        }
        if !failed.is_empty() {
            self.remote_error = Some(failed_notice("move", &failed, " to the Trash"));
            cx.notify();
        }
        if moved.is_empty() {
            return;
        }
        if moved.iter().all(|(_, t)| !t.as_os_str().is_empty()) {
            self.push_undo(UndoOp::Trashed(moved));
        }
        self.refresh_pane(pane, cx);
    }

    /// Re-read every pane's directory (after a move that may affect two panes).
    fn refresh_all_panes(&mut self, cx: &mut Context<Self>) {
        clear_column_cache();
        for p in 0..self.panes.len() {
            self.reload_pane(p, cx);
        }
    }

    /// Move `srcs` into `dest_dir` (drag-and-drop between folders/panes, or
    /// "Move to Other Pane") as one undoable background job. Skips items
    /// already there and a folder into itself/its own descendant; a taken
    /// name asks Replace / Keep Both / Skip.
    fn move_items(&mut self, dest_dir: PathBuf, srcs: Vec<PathBuf>, cx: &mut Context<Self>) {
        if dest_dir.is_dir() {
            self.paste_items(TransferKind::Move, dest_dir, srcs, cx);
        }
    }

    /// Copy `srcs` into `dest_dir` as one undoable background job. A copy
    /// into its own folder is named "name copy"; a taken name asks Replace /
    /// Keep Both / Skip.
    fn copy_items(&mut self, dest_dir: PathBuf, srcs: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.paste_items(TransferKind::Copy, dest_dir, srcs, cx);
    }

    /// Plan a copy/move; run it now, or first ask about taken names.
    fn paste_items(&mut self, kind: TransferKind, dest_dir: PathBuf, srcs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let plan = plan_paste(kind, &dest_dir, srcs, |p| fs::symlink_metadata(p).is_ok());
        let pending = PendingPaste::new(kind, dest_dir, plan);
        if pending.asking().is_some() {
            self.pending_paste = Some(pending);
            cx.notify();
        } else {
            self.run_paste(pending, cx);
        }
    }

    /// Answer the replace dialog's current question; runs the paste once
    /// every taken name is decided.
    fn decide_conflict(&mut self, choice: ConflictChoice, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_paste.as_mut() else { return };
        if pending.decide(choice) {
            if let Some(pending) = self.pending_paste.take() {
                self.run_paste(pending, cx);
            }
        }
        cx.notify();
    }

    /// "Stop" in the replace dialog: nothing of that paste happens.
    fn stop_paste(&mut self, cx: &mut Context<Self>) {
        self.pending_paste = None;
        cx.notify();
    }

    fn run_paste(&mut self, pending: PendingPaste, cx: &mut Context<Self>) {
        let count = pending.job.len();
        if count == 0 {
            return;
        }
        let verb = match pending.kind {
            TransferKind::Copy => "Copying",
            TransferKind::Move => "Moving",
        };
        let label = format!("{verb} {} to {}", items_label(count), path_label(&pending.dest_dir));
        self.start_transfer(pending.job, pending.kind, label, Record::Fresh, cx);
    }

    fn begin_file_job(&mut self, label: String, cx: &mut Context<Self>) -> (u64, Arc<JobProgress>) {
        let prog = Arc::new(JobProgress::default());
        self.next_job_id += 1;
        let id = self.next_job_id;
        let was_idle = self.jobs.is_empty();
        self.jobs.push(FileJob { id, label, started: Instant::now(), prog: prog.clone(), remote: None, error: None });
        if was_idle {
            self.start_job_ticker(cx);
        }
        (id, prog)
    }

    /// Redraw the progress panel while any job is running (failed jobs
    /// waiting for Retry don't need it).
    fn start_job_ticker(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let running = this.update(cx, |this, cx| {
                cx.notify();
                this.jobs.iter().any(|j| j.error.is_none())
            });
            if !matches!(running, Ok(true)) { break; }
        }).detach();
    }

    /// Start (or, with `retry_id`, resume) a server transfer in the progress
    /// panel: bytes, pause/resume, cancel, and Retry if the connection drops.
    fn start_remote_job(&mut self, job: RemoteJob, label: String, retry_id: Option<u64>, cx: &mut Context<Self>) {
        let resume = retry_id.is_some();
        let (id, prog) = match retry_id.and_then(|rid| self.jobs.iter_mut().find(|j| j.id == rid)) {
            Some(_) => {
                let ticking = self.jobs.iter().any(|j| j.error.is_none());
                let j = self.jobs.iter_mut().find(|j| Some(j.id) == retry_id).expect("found above");
                j.prog = Arc::new(JobProgress::default());
                j.error = None;
                j.started = Instant::now() - Duration::from_secs(1);
                let out = (j.id, j.prog.clone());
                if !ticking {
                    self.start_job_ticker(cx);
                }
                out
            }
            None => {
                let (id, prog) = self.begin_file_job(label, cx);
                if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
                    j.remote = Some(job.clone());
                }
                (id, prog)
            }
        };
        let use_system = prefs().ssh_use_system;
        let work = job.clone();
        cx.spawn(async move |this, cx| {
            let p = prog.clone();
            let result = cx.background_spawn(async move { run_remote_job(&work, resume, &p, use_system) }).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.jobs.retain(|j| j.id != id);
                        match &job {
                            RemoteJob::Upload { server, dir, locals, .. } => {
                                this.set_notice(format!("Uploaded {} to {}", items_label(locals.len()), server.name), cx);
                                this.reload_remote_dir(server, dir, cx);
                            }
                            RemoteJob::Download { local, open_after, .. } => {
                                if *open_after {
                                    let _ = Command::new("open").arg(local).spawn();
                                } else {
                                    this.set_notice(format!("Downloaded “{}”", path_label(local)), cx);
                                }
                            }
                        }
                    }
                    Err(e) if e == "cancelled" => {
                        this.jobs.retain(|j| j.id != id);
                        // Remove what the cancelled job had started writing
                        // (always new names, so nothing that existed before).
                        let use_system = prefs().ssh_use_system;
                        match &job {
                            RemoteJob::Upload { server, dir, plan, .. } => {
                                let planned = plan.lock().ok().and_then(|p| p.clone()).unwrap_or_default();
                                let (server, dir) = (server.clone(), dir.clone());
                                cx.spawn(async move |this, cx| {
                                    let s = server.clone();
                                    cx.background_spawn(async move {
                                        for (_, remote) in planned {
                                            let _ = sftp_delete(&s, &remote, use_system);
                                        }
                                    })
                                    .await;
                                    let _ = this.update(cx, |this, cx| this.reload_remote_dir(&server, &dir, cx));
                                })
                                .detach();
                            }
                            RemoteJob::Download { local, .. } => {
                                let _ = fs::remove_file(local);
                            }
                        }
                        this.set_notice("Transfer cancelled".into(), cx);
                    }
                    Err(e) => {
                        if let Some(j) = this.jobs.iter_mut().find(|j| j.id == id) {
                            j.error = Some(e);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Drop remote rows (see `remote_drag`): onto a local pane or folder →
    /// download the files there; onto a folder of the same server → move
    /// them into it. Anything else is ignored.
    fn finish_remote_drag(&mut self, d: RemoteDrag, x: f32, y: f32, cx: &mut Context<Self>) {
        self.drop_hover = None;
        cx.notify();
        let Some((pane, row)) = self.compute_drop_hover(x, y) else { return };
        let tab = self.tab(pane);
        if tab.search.is_some() || tab.settings {
            return;
        }
        let dest = match row {
            None => tab.current_dir.clone(),
            Some(row) => match self.display_row_path(pane, row) {
                Some(p) => p,
                None => return,
            },
        };
        match self.tab(pane).remote.clone() {
            // A phone copies whole folders.
            None if matches!(d.remote, Remote::Mtp(_)) => {
                let paths = d.items.into_iter().map(|(p, _)| p).collect();
                self.download_remote_into(d.remote, paths, dest, cx);
            }
            None => {
                let mut skipped = 0;
                for (path, is_dir) in d.items {
                    if is_dir {
                        skipped += 1;
                    } else {
                        self.download_remote(d.pane, path, Some(dest.clone()), false, cx);
                    }
                }
                if skipped > 0 {
                    self.set_notice("Folders can't be downloaded by dragging yet: drag the files inside them".into(), cx);
                }
            }
            Some(r) if r.display() == d.remote.display() => {
                let moves: Vec<(String, String)> = d
                    .items
                    .into_iter()
                    .filter(|(p, _)| p.parent() != Some(dest.as_path()) && !dest.starts_with(p))
                    .filter_map(|(p, _)| {
                        let to = dest.join(p.file_name()?);
                        Some((p.to_string_lossy().into_owned(), to.to_string_lossy().into_owned()))
                    })
                    .collect();
                if moves.is_empty() {
                    return;
                }
                let remote = d.remote.for_connect();
                let src_pane = d.pane;
                self.run_remote(
                    pane,
                    move || {
                        for (from, to) in &moves {
                            remote.rename(from, to)?;
                        }
                        Ok(())
                    },
                    cx,
                );
                if src_pane != pane && src_pane < self.panes.len() {
                    self.reload_pane(src_pane, cx);
                }
            }
            Some(_) => self.set_notice("Drag between two servers or phones isn't supported: download, then upload".into(), cx),
        }
    }

    /// The path shown at display row `row` of a List pane (".." included).
    fn display_row_path(&self, pane: usize, row: usize) -> Option<PathBuf> {
        let tab = self.tab(pane);
        let find_active = tab.find_query.is_some();
        let has_parent = !find_active && prefs().show_parent && tab.current_dir.parent().is_some();
        if has_parent && row == 0 {
            return tab.current_dir.parent().map(Path::to_path_buf);
        }
        let ix = if find_active {
            *tab.find_results.get(row)?
        } else {
            match tab.row_ref(row - usize::from(has_parent))? {
                RowRef::Entry(ix) => ix,
                _ => return None,
            }
        };
        let e = tab.entries.get(ix)?;
        Some(tab.current_dir.join(&e.name))
    }

    /// Reload every pane showing `dir` on `server`.
    fn reload_remote_dir(&mut self, server: &SftpServer, dir: &str, cx: &mut Context<Self>) {
        for p in 0..self.panes.len() {
            let t = self.tab(p);
            if t.remote.as_ref().is_some_and(|s| s.display() == server.display())
                && t.current_dir.as_path() == Path::new(dir)
            {
                self.reload_pane(p, cx);
            }
        }
    }

    /// Run a copy/move off the main thread. The progress panel shows it once
    /// it has taken longer than a blink; when it finishes the panes reload and
    /// the completed part lands on the undo (or, per `record`, redo) stack.
    fn start_transfer(
        &mut self,
        job: TransferJob,
        kind: TransferKind,
        label: String,
        record: Record,
        cx: &mut Context<Self>,
    ) {
        let (id, prog) = self.begin_file_job(label, cx);
        cx.spawn(async move |this, cx| {
            let as_placed = matches!(record, Record::Revert { as_placed: true, .. });
            let out = cx
                .background_spawn(async move {
                    let mut out = run_transfer_job(&job, kind, &prog);
                    if as_placed {
                        for p in &mut out.placed {
                            p.stamp.get_or_insert_with(|| tree_stamp(&p.dest));
                        }
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.retain(|j| j.id != id);
                let fresh = matches!(record, Record::Fresh);
                let placed: Vec<PathBuf> = out.placed.iter().map(|p| p.dest.clone()).collect();
                if !out.placed.is_empty() || !out.replaced.is_empty() {
                    let n = out.placed.len();
                    let op = if out.replaced.is_empty() {
                        transfer_undo_op(kind, out.placed, as_placed)
                    } else {
                        paste_undo_op(kind, out.placed, out.replaced)
                    };
                    match record {
                        Record::Fresh => {
                            let label = match kind {
                                TransferKind::Copy => format!("Copy of {}", items_label(n)),
                                TransferKind::Move => format!("Move of {}", items_label(n)),
                            };
                            this.push_entry(UndoEntry { label, op }, true);
                        }
                        Record::Revert { label, to_redo, .. } => this.record_inverse(UndoEntry { label, op }, to_redo),
                    }
                }
                if let Some(e) = out.err {
                    this.remote_error = Some(e);
                }
                this.refresh_all_panes(cx);
                if fresh {
                    this.show_transfer_result(kind, placed, cx);
                }
            });
        })
        .detach();
    }

    /// After a copy/move: select what it placed in every pane showing that
    /// folder, scroll to it, and flash "Copied 3 items" in the status bar.
    fn show_transfer_result(&mut self, kind: TransferKind, placed: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(first) = placed.first().cloned() else { return };
        let Some(dir) = first.parent().map(Path::to_path_buf) else { return };
        for pane in 0..self.panes.len() {
            if self.tab(pane).current_dir != dir {
                continue;
            }
            self.tab_mut(pane).selection = placed.iter().filter(|p| p.parent() == Some(dir.as_path())).cloned().collect();
            if !self.scroll_to_path(pane, &first, cx) {
                self.tab_mut(pane).pending_reveal = Some(first.clone());
            }
        }
        self.flash_status(transfer_done_label(kind, placed.len()), cx);
    }

    /// Show `msg` as a badge in the status bar for two seconds.
    fn flash_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status_flash = Some(msg);
        self.status_flash_gen += 1;
        let gen_ = self.status_flash_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                if this.status_flash_gen == gen_ {
                    this.status_flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The tab/split layout, one line per fact: split ratio, active pane,
    /// then per pane its active tab index and each local tab's view, sort and
    /// folder (tab-separated; paths can't contain tabs in practice). Remote
    /// tabs aren't restored.
    fn session_string(&self) -> String {
        let mut out = format!(
            "ratio\t{}\nactive\t{}\npreview_w\t{}\nsidebar_w\t{}\n",
            self.split_ratio, self.active_pane, self.preview_w, self.sidebar_w
        );
        let (w, h) = self.window_size;
        if w > 0.0 && h > 0.0 {
            out.push_str(&format!("window\t{}\t{}\n", w.round(), h.round()));
        }
        for p in &self.panes {
            let locals: Vec<(usize, &Tab)> =
                p.tabs.iter().enumerate().filter(|(_, t)| t.remote.is_none() && !t.settings && t.search.is_none()).collect();
            if locals.is_empty() {
                continue;
            }
            let active = locals.iter().position(|(i, _)| *i == p.active).unwrap_or(0);
            out.push_str(&format!("pane\t{active}\n"));
            for (_, t) in locals {
                out.push_str(&format!(
                    "tab\t{}\t{}\t{}\t{}\n",
                    view_mode_key(t.view),
                    sort_key_name(t.sort_key),
                    u8::from(t.sort_asc),
                    t.current_dir.to_string_lossy()
                ));
            }
        }
        out
    }

    /// Write session.txt if the layout changed since the last write.
    fn save_session(&mut self) {
        let s = self.session_string();
        if s != self.saved_session {
            if let Some(path) = config_file("session.txt") {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&path, &s);
            }
            self.saved_session = s;
        }
    }

    /// Reopen the tabs and split from the last run. Folders that no longer
    /// exist are dropped; returns false (leaving the default single tab) if
    /// nothing usable was saved.
    fn restore_session(&mut self) -> bool {
        let Some(text) = config_file("session.txt").and_then(|p| fs::read_to_string(p).ok()) else {
            return false;
        };
        let (mut ratio, mut active_pane) = (0.5f32, 0usize);
        let mut panes: Vec<Pane> = Vec::new();
        let mut wanted_active: Vec<usize> = Vec::new();
        for line in text.lines() {
            let f: Vec<&str> = line.splitn(5, '\t').collect();
            match f.as_slice() {
                ["ratio", v] => ratio = v.parse().unwrap_or(0.5),
                ["active", v] => active_pane = v.parse().unwrap_or(0),
                ["preview_w", v] => {
                    if let Ok(w) = v.parse::<f32>() {
                        self.preview_w = w.clamp(260.0, 1100.0);
                    }
                }
                ["sidebar_w", v] => {
                    if let Some(w) = v.parse::<f32>().ok().filter(|w| w.is_finite()) {
                        self.sidebar_w = w.clamp(SIDEBAR_W_MIN, SIDEBAR_W_MAX);
                    }
                }
                ["pane", v] => {
                    panes.push(Pane { tabs: Vec::new(), active: 0, widths: ColumnWidths::default() });
                    wanted_active.push(v.parse().unwrap_or(0));
                }
                ["tab", view, sort, asc, path] => {
                    let dir = PathBuf::from(path);
                    let Some(p) = panes.last_mut() else { continue };
                    if !dir.is_dir() {
                        continue;
                    }
                    let mut t = Tab::new(dir);
                    t.view = view_mode_from_key(view).unwrap_or(t.view);
                    if let Some(k) = sort_key_from_name(sort) {
                        t.sort_key = k;
                        t.sort_asc = *asc == "1";
                    }
                    p.tabs.push(t);
                }
                _ => {}
            }
        }
        let mut kept = Vec::new();
        for (p, want) in panes.into_iter().zip(wanted_active) {
            if !p.tabs.is_empty() {
                let active = want.min(p.tabs.len() - 1);
                kept.push(Pane { active, ..p });
            }
        }
        kept.truncate(2);
        if kept.is_empty() {
            return false;
        }
        self.active_pane = active_pane.min(kept.len() - 1);
        self.split_ratio = ratio.clamp(0.2, 0.8);
        self.panes = kept;
        self.saved_session = self.session_string();
        true
    }

    // ----- Get Info -----

    /// Open the Get Info card for `path`. Cheap facts show at once; a folder's
    /// total size and item count are summed in the background.
    fn open_get_info(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        let md = fs::symlink_metadata(&path).ok();
        let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
        let perms = md.as_ref().map(|m| {
            use std::os::unix::fs::PermissionsExt;
            mode_string(m.permissions().mode(), is_dir)
        });
        self.info_panel = Some(InfoPanel {
            path: path.clone(),
            is_dir,
            info: gather_info(&path),
            perms: perms.unwrap_or_default(),
            owner: String::new(),
            total: if is_dir { None } else { md.as_ref().map(|m| (m.len(), 1)) },
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let (owner, total) = cx
                .background_spawn(async move {
                    let owner = Command::new("stat")
                        .args(["-f", "%Su (%Sg)"])
                        .arg(&p)
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                        .unwrap_or_default();
                    (owner, is_dir.then(|| tree_size_count(&p)))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(ip) = this.info_panel.as_mut().filter(|ip| ip.path == path) {
                    ip.owner = owner;
                    if total.is_some() {
                        ip.total = total;
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_info_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let ip = self.info_panel.as_ref().expect("only when open");
        let name = path_label(&ip.path);
        let size = match ip.total {
            Some((bytes, _)) if !ip.is_dir => format!("{} ({} bytes)", format_size(false, bytes), group_digits(bytes)),
            Some((bytes, items)) => format!("{} on disk · {}", format_size(false, bytes), items_label(items as usize)),
            None => "Calculating…".to_string(),
        };
        let row = |label: &str, value: String| {
            div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(84.0)).text_color(rgb(t.text_dim)).child(label.to_string()))
                .child(div().flex_1().min_w_0().text_color(rgb(t.text)).child(value))
        };
        let mut rows = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .text_xs()
            .child(row("Kind", ip.info.kind.clone()))
            .child(row("Size", size))
            .child(row("Where", ip.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()))
            .child(row("Created", ip.info.created.clone()))
            .child(row("Modified", ip.info.modified.clone()))
            .child(row("Last opened", ip.info.accessed.clone()));
        if let Some(d) = &ip.info.dimensions {
            rows = rows.child(row("Dimensions", d.clone()));
        }
        if let Some(c) = &ip.info.color {
            rows = rows.child(row("Color", c.clone()));
        }
        if let Some(sig) = &ip.info.signed {
            rows = rows.child(row("Signed", sig.clone()));
        }
        rows = rows
            .child(row("Owner", if ip.owner.is_empty() { "…".into() } else { ip.owner.clone() }))
            .child(row("Permissions", ip.perms.clone()));

        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(t.text))
                .bg(rgb(t.hover))
                .hover(|s| s.bg(rgb(t.selected)))
                .child(label)
        };
        let copy_path = ip.path.clone();
        let reveal = ip.path.clone();
        modal_backdrop(cx.listener(|this, _, _, cx| {
            this.info_panel = None;
            cx.notify();
        }))
        .child(
            div()
                .w(px(420.0))
                .flex()
                .flex_col()
                .gap_4()
                .p_5()
                .rounded_lg()
                .bg(rgb(t.surface))
                .border_1()
                .border_color(rgb(t.border_strong))
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(icon_element_sized(&ip.path, ip.is_dir, 48.0))
                        .child(div().flex_1().min_w_0().text_color(rgb(t.text)).child(name)),
                )
                .child(rows)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("info-copy", "Copy Path").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.to_string_lossy().into_owned()));
                            this.set_notice("Path copied".into(), cx);
                        })))
                        .child(button("info-reveal", "Reveal in Finder").on_click(move |_, _, _| {
                            let _ = Command::new("open").arg("-R").arg(&reveal).spawn();
                        }))
                        .child(button("info-close", "Done").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.info_panel = None;
                            cx.notify();
                        }))),
                ),
        )
    }

    // ----- shortcut reference (F1) -----

    /// Every shortcut: the live keymap (so it reflects rebinding) plus the
    /// fixed browsing keys. Typing filters by action or key.
    fn render_shortcut_help(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let q = self.shortcut_help.clone().unwrap_or_default().to_lowercase();
        let km = keymap();
        let mut rows: Vec<(String, String)> = KeyAction::ALL
            .iter()
            .filter(|a| !a.is_palette())
            .filter_map(|a| km.get(*a).map(|b| (a.label().to_string(), pretty_keystroke(b))))
            .collect();
        rows.extend(
            [
                ("Move the selection", "↑ ↓ ← →"),
                ("Extend the selection", "⇧ + arrows"),
                ("First / last item", "Home / End"),
                ("Page up / down", "PgUp / PgDn"),
                ("Show / hide the preview", "Space"),
                ("System Quick Look", "⇧Space"),
                if prefs().enter_opens { ("Open the selection", "↩") } else { ("Rename", "↩") },
                ("Enclosing folder", "⌫"),
                ("Move to Trash", "fn ⌫"),
                ("Clear the selection", "Esc"),
                ("Filter this folder", "type any letter"),
                ("Palette actions for a result", "⌘K (in the palette)"),
            ]
            .iter()
            .map(|(a, k)| (a.to_string(), k.to_string())),
        );
        rows.retain(|(a, k)| q.is_empty() || a.to_lowercase().contains(&q) || k.to_lowercase().contains(&q));
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let list = div()
            .id("shortcut-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(rows.into_iter().map(|(action, keys)| {
                div()
                    .flex()
                    .items_center()
                    .h(px(26.0))
                    .px_2()
                    .rounded_md()
                    .hover(|s| s.bg(rgb(t.hover)))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(t.text)).child(action))
                    .child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .rounded_sm()
                            .bg(rgb(t.hover))
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child(keys),
                    )
            }));
        modal_backdrop(cx.listener(|this, _, _, cx| {
            this.shortcut_help = None;
            cx.notify();
        }))
        .child(
            div()
                .w(px(520.0))
                .h(px(560.0))
                .flex()
                .flex_col()
                .gap_3()
                .p_5()
                .rounded_lg()
                .bg(rgb(t.surface))
                .border_1()
                .border_color(rgb(t.border_strong))
                .shadow_lg()
                .text_sm()
                .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1().text_color(rgb(t.text)).font_weight(FontWeight::SEMIBOLD).child("Keyboard Shortcuts"))
                        .child(div().text_xs().text_color(rgb(t.text_dim)).child("Rebind in Settings · F1 / Esc to close")),
                )
                .child(
                    div()
                        .h(px(26.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .bg(rgb(t.bg))
                        .border_1()
                        .border_color(rgb(t.border_strong))
                        .text_color(rgb(if q.is_empty() { t.text_dim } else { t.text }))
                        .child(if q.is_empty() { "Type to filter…".to_string() } else { q.clone() }),
                )
                .child(list),
        )
    }

    /// Status text for a local folder with nothing selected: at a drive's
    /// root its free and total space, elsewhere the folder's total size.
    fn idle_folder_status(&self, dir: PathBuf, items: usize, cx: &mut Context<Self>) -> String {
        if may_be_volume_root(&dir) {
            self.ensure_volume_space(dir.clone(), cx);
            match volume_space_lookup(&dir) {
                Some(Some(space)) => return volume_status(items, space),
                None => return items_label(items), // not read yet
                Some(None) => {} // not a mount point: a plain folder
            }
        }
        let size = folder_size_lookup(&dir);
        if size.is_none() {
            self.ensure_folder_size(dir, cx);
        }
        folder_status(items, size)
    }

    /// The slim status bar under the panes: shortcut hint, clipboard state,
    /// and what's selected (with its size) — like Strata's footer.
    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let pane = self.active_pane;
        let tab = self.tab(pane);
        let total = tab.entries.len();
        let sel = tab.selection.len();
        let summary = if tab.settings {
            "Settings".to_string()
        } else if tab.search.is_some() && sel == 0 {
            if tab.loading { "Searching…".to_string() } else { format!("{} found", items_label(total)) }
        } else if sel == 0 && tab.remote.is_none() {
            self.idle_folder_status(tab.current_dir.clone(), total, cx)
        } else if sel == 0 {
            items_label(total)
        } else {
            let dir = &tab.current_dir;
            let (mut files, mut folders, mut bytes) = (0usize, 0usize, 0u64);
            if sel <= 5000 {
                for e in tab.entries.iter() {
                    if tab.selection.contains(&dir.join(&e.name)) {
                        if e.is_dir {
                            folders += 1;
                        } else {
                            files += 1;
                            bytes += e.size;
                        }
                    }
                }
            }
            let mut parts = Vec::new();
            if folders > 0 {
                parts.push(if folders == 1 { "1 folder".to_string() } else { format!("{folders} folders") });
            }
            if files > 0 {
                parts.push(if files == 1 { "1 file".to_string() } else { format!("{files} files") });
            }
            let what = if parts.is_empty() { items_label(sel) } else { parts.join(", ") };
            if bytes > 0 {
                format!("{what} selected ({}) of {total}", format_size(false, bytes))
            } else {
                format!("{what} selected of {total}")
            }
        };
        let clip = self.clipboard_cut.as_ref().map(|c| format!("✂ {} to move", items_label(c.len())));
        div()
            .flex_none()
            .h(px(24.0))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.bg))
            .text_xs()
            .text_color(rgb(t.text_dim))
            .child(
                div()
                    .id("footer-help")
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(t.text)))
                    .child("F1 · Shortcuts")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.shortcut_help = Some(String::new());
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .children(self.status_flash.clone().map(|msg| {
                div().px_2().rounded_md().bg(rgb(t.surface)).text_color(rgb(t.text_muted)).child(msg)
            }))
            .children(clip.map(|c| {
                div().px_1p5().rounded_full().bg(Theme::alpha(t.accent, 0x33)).text_color(rgb(t.text)).child(c)
            }))
            .child(div().text_color(rgb(t.text_muted)).child(summary))
            .into_any_element()
    }

    // ----- Batch rename -----

    fn open_batch_rename(&mut self, pane: usize, targets: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        // A single item is just an inline rename.
        if targets.len() == 1 {
            let p = targets[0].clone();
            self.begin_rename(pane, p, window, cx);
            return;
        }
        self.batch_rename = Some(BatchRename {
            pane,
            targets,
            mode: BatchMode::Replace,
            a: String::new(),
            b: String::new(),
            field: 0,
            after: true,
        });
        window.focus(&self.focus);
        cx.notify();
    }

    fn handle_batch_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        let Some(br) = self.batch_rename.as_mut() else { return };
        let fields = br.mode.field_count();
        match ks.key.as_str() {
            "escape" => self.batch_rename = None,
            "enter" => {
                self.apply_batch_rename(cx);
                return;
            }
            "tab" => br.field = (br.field + 1) % fields,
            "backspace" => {
                br.field_mut().pop();
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    br.field_mut().push_str(t.lines().next().unwrap_or(""));
                }
            }
            _ => {
                if cmd {
                    return;
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
        cx.notify();
    }

    /// Rename every target per the dialog, as one undoable step. Refuses (and
    /// keeps the dialog open) if any new name is invalid or collides.
    fn apply_batch_rename(&mut self, cx: &mut Context<Self>) {
        let Some(br) = self.batch_rename.as_ref() else { return };
        let plan = br.plan();
        if plan.iter().any(|(_, _, problem)| problem.is_some()) {
            cx.notify();
            return;
        }
        let pane = br.pane;
        let moves: Vec<(PathBuf, PathBuf)> = plan
            .into_iter()
            .filter(|(from, to, _)| from != to)
            .map(|(from, to, _)| (from, to))
            .collect();
        self.batch_rename = None;
        // Two passes via temporary names, so swaps/cycles ("a"→"b", "b"→"a")
        // can't trip over each other.
        let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
        for (i, (from, to)) in moves.iter().enumerate() {
            let tmp = from.with_file_name(format!(".shuffle-rename-{}-{i}", std::process::id()));
            if rename_excl(from, &tmp).is_ok() {
                staged.push((from.clone(), tmp, to.clone()));
            }
        }
        let mut done = Vec::new();
        for (from, tmp, to) in staged {
            if rename_excl(&tmp, &to).is_ok() {
                done.push((from, to));
            } else {
                let _ = rename_excl(&tmp, &from);
            }
        }
        if !done.is_empty() {
            let tab = self.tab_mut(pane);
            for (from, to) in &done {
                if tab.selection.remove(from) {
                    tab.selection.insert(to.clone());
                }
            }
            let n = done.len();
            self.push_undo(UndoOp::Renamed(done));
            self.set_notice(format!("Renamed {}", items_label(n)), cx);
        }
        self.refresh_pane(pane, cx);
    }

    fn render_batch_rename(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let br = self.batch_rename.as_ref().expect("only when open");
        let plan = br.plan();
        let blocked = plan.iter().any(|(_, _, p)| p.is_some());

        let mode_tab = |mode: BatchMode, label: &'static str| {
            let on = br.mode == mode;
            div()
                .id(("batch-mode", mode as usize))
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(if on { t.text } else { t.text_dim }))
                .when(on, |s| s.bg(rgb(t.selected)))
                .hover(|s| s.text_color(rgb(t.text)))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(br) = this.batch_rename.as_mut() {
                        br.mode = mode;
                        br.field = 0;
                    }
                    cx.notify();
                }))
        };
        let field = |ix: usize, label: &'static str, value: &str| {
            let focused = br.field == ix;
            div()
                .id(("batch-field", ix))
                .flex()
                .items_center()
                .gap_3()
                .text_xs()
                .child(div().flex_none().w(px(80.0)).text_color(rgb(t.text_dim)).child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(24.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .bg(rgb(t.bg))
                        .border_1()
                        .border_color(rgb(if focused { t.accent } else { t.border_strong }))
                        .text_color(rgb(t.text))
                        .child(value.to_string())
                        .when(focused, |s| s.child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(br) = this.batch_rename.as_mut() {
                        br.field = ix;
                    }
                    cx.notify();
                }))
        };
        let fields = match br.mode {
            BatchMode::Replace => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(field(0, "Find", &br.a))
                .child(field(1, "Replace with", &br.b)),
            BatchMode::Add => {
                let after = br.after;
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field(0, "Text", &br.a))
                    .child(
                        div()
                            .id("batch-where")
                            .flex()
                            .gap_3()
                            .text_xs()
                            .child(div().flex_none().w(px(80.0)).text_color(rgb(t.text_dim)).child("Where"))
                            .child(
                                div()
                                    .cursor_pointer()
                                    .text_color(rgb(t.accent))
                                    .child(if after { "after name ▾" } else { "before name ▾" }),
                            )
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(br) = this.batch_rename.as_mut() {
                                    br.after = !br.after;
                                }
                                cx.notify();
                            })),
                    )
            }
            BatchMode::Number => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(field(0, "Name", &br.a))
                .child(field(1, "Start at", &br.b)),
        };

        let mut preview = div().flex().flex_col().gap_0p5().text_xs();
        for (from, to, problem) in plan.iter().take(8) {
            let bad = problem.is_some();
            preview = preview.child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(t.text_dim)).child(path_label(from)))
                    .child(div().flex_none().text_color(rgb(t.text_dim)).child("→"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(if bad { RENAME_ERR_COLOR } else { t.text }))
                            .child(problem.map(String::from).unwrap_or_else(|| path_label(to))),
                    ),
            );
        }
        if plan.len() > 8 {
            preview = preview.child(div().text_color(rgb(t.text_dim)).child(format!("…and {} more", plan.len() - 8)));
        }

        let n = br.targets.len();
        modal_backdrop(cx.listener(|this, _, _, cx| {
            this.batch_rename = None;
            cx.notify();
        }))
        .child(
            div()
                .w(px(480.0))
                .flex()
                .flex_col()
                .gap_4()
                .p_5()
                .rounded_lg()
                .bg(rgb(t.surface))
                .border_1()
                .border_color(rgb(t.border_strong))
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                .child(div().text_color(rgb(t.text)).child(format!("Rename {n} Items")))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(mode_tab(BatchMode::Replace, "Replace Text"))
                        .child(mode_tab(BatchMode::Add, "Add Text"))
                        .child(mode_tab(BatchMode::Number, "Number")),
                )
                .child(fields)
                .child(preview)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            div()
                                .id("batch-cancel")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .text_color(rgb(t.text))
                                .bg(rgb(t.hover))
                                .hover(|s| s.bg(rgb(t.selected)))
                                .child("Cancel")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.batch_rename = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("batch-apply")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .text_color(rgb(0xffffff))
                                .bg(rgb(t.accent))
                                .when(blocked, |s| s.opacity(0.5))
                                .child("Rename")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.apply_batch_rename(cx);
                                })),
                        ),
                ),
        )
    }

    /// Record a fresh user action (drops anything redoable). New items are
    /// fingerprinted now, so undo won't trash them once they've been edited.
    fn push_undo(&mut self, op: UndoOp) {
        let label = op.label();
        let op = match op {
            UndoOp::Created(paths) => UndoOp::Placed(
                paths
                    .into_iter()
                    .map(|p| {
                        let s = tree_stamp(&p);
                        (p, Some(s))
                    })
                    .collect(),
            ),
            op => op,
        };
        self.push_entry(UndoEntry { label, op }, true);
    }

    fn push_entry(&mut self, entry: UndoEntry, fresh: bool) {
        self.index_dirty = true; // files changed: refresh the palette index soon
        if fresh {
            self.redo_stack.clear();
        }
        push_capped(&mut self.undo_stack, entry);
    }

    /// File an undo's inverse for redo, or a redo's back for undo.
    fn record_inverse(&mut self, entry: UndoEntry, to_redo: bool) {
        push_capped(if to_redo { &mut self.redo_stack } else { &mut self.undo_stack }, entry);
    }

    /// ⌘Z: reverse the most recent file operation, if everything it touched
    /// is still where it left it (otherwise say why and leave it alone).
    fn undo_last(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.undo_stack.pop() else {
            self.set_notice("Nothing to undo".into(), cx);
            return;
        };
        self.revert(entry, true, cx);
    }

    /// ⇧⌘Z: redo the most recently undone file operation.
    fn redo_last(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.redo_stack.pop() else {
            self.set_notice("Nothing to redo".into(), cx);
            return;
        };
        self.revert(entry, false, cx);
    }

    /// Carry out `entry`'s reversal; its own inverse goes on the redo stack
    /// (`to_redo`: this is an undo) or back on the undo stack (a redo).
    fn revert(&mut self, entry: UndoEntry, to_redo: bool, cx: &mut Context<Self>) {
        let (did, doing, verb) = if to_redo { ("Undid", "Undoing", "undo") } else { ("Redid", "Redoing", "redo") };
        let UndoEntry { label, op } = entry;
        let gone = |p: &Path| fs::symlink_metadata(p).is_err();
        let from_trash = matches!(op, UndoOp::Trashed(_));
        match op {
            UndoOp::Steps(steps) => {
                let (id, prog) = self.begin_file_job(format!("{doing} {label}"), cx);
                cx.spawn(async move |this, cx| {
                    let (inverse, err) = cx.background_spawn(async move { reverse_steps(steps, &prog) }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.jobs.retain(|j| j.id != id);
                        if !inverse.is_empty() {
                            this.record_inverse(UndoEntry { label: label.clone(), op: UndoOp::Steps(inverse) }, to_redo);
                        }
                        this.set_notice(err.unwrap_or_else(|| format!("{did} {label}")), cx);
                        this.refresh_all_panes(cx);
                    });
                }).detach();
                return;
            }
            UndoOp::Created(paths) => {
                let op = UndoOp::Placed(paths.into_iter().map(|p| (p, None)).collect());
                return self.revert(UndoEntry { label, op }, to_redo, cx);
            }
            UndoOp::Placed(items) => {
                let (trashed, changed) = trash_unchanged(items);
                let any = !trashed.is_empty();
                if any {
                    self.record_inverse(UndoEntry { label: label.clone(), op: UndoOp::Trashed(trashed) }, to_redo);
                }
                let note = match (any, changed.len()) {
                    (_, 0) => format!("{did} {label}"),
                    (false, _) => format!("Couldn't {verb} {label} — changed since, so left in place"),
                    (true, n) => format!("{did} {label}; left {} changed since in place", items_label(n)),
                };
                self.set_notice(note, cx);
                self.refresh_all_panes(cx);
                return;
            }
            UndoOp::Moved(pairs) | UndoOp::Trashed(pairs) => {
                // Move each item back from where it went; skip any that moved
                // on since or whose original spot has been taken.
                let back: Vec<(PathBuf, PathBuf)> = pairs
                    .into_iter()
                    .filter(|(orig, now)| !gone(now) && gone(orig))
                    .map(|(orig, now)| (now, orig))
                    .collect();
                if back.is_empty() {
                    self.set_notice(format!("Couldn't {verb} {label} — the items have moved since"), cx);
                    return;
                }
                let record = Record::Revert { label: label.clone(), to_redo, as_placed: from_trash };
                let job = TransferJob::uniform(back, ConflictPolicy::Skip);
                self.start_transfer(job, TransferKind::Move, format!("{doing} {label}"), record, cx);
            }
            UndoOp::Renamed(pairs) => {
                let done = revert_renames(&pairs);
                if done.is_empty() {
                    self.set_notice(format!("Couldn't {verb} {label}"), cx);
                    return;
                }
                let inverse = UndoOp::Renamed(done.into_iter().map(|(from, to)| (to, from)).collect());
                self.record_inverse(UndoEntry { label: label.clone(), op: inverse }, to_redo);
            }
        }
        self.set_notice(format!("{did} {label}"), cx);
        self.refresh_all_panes(cx);
    }

    /// Floating panel (bottom-right) listing copies/moves that have run for
    /// more than a moment: label, bar, bytes, and a cancel button.
    fn render_jobs_panel(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let t = theme();
        let visible: Vec<&FileJob> = self
            .jobs
            .iter()
            .filter(|j| j.error.is_some() || j.started.elapsed() >= Duration::from_millis(500))
            .collect();
        if visible.is_empty() {
            return None;
        }
        let mut panel = div()
            .absolute()
            .bottom(px(16.0))
            .right(px(16.0))
            .w(px(340.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(t.border_strong))
            .shadow_lg()
            .text_xs()
            .text_color(rgb(t.text));
        let icon_button = |id: (&'static str, usize), glyph: &'static str, tip_text: &'static str| {
            div()
                .id(id)
                .flex_none()
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .text_color(rgb(t.text_dim))
                .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                .child(glyph)
                .tooltip(tip(tip_text))
        };
        for j in visible {
            let total = j.prog.total.load(Ordering::Relaxed);
            let done = j.prog.done.load(Ordering::Relaxed).min(total);
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            let paused = j.prog.paused.load(Ordering::Relaxed);
            let id = j.id;
            let mut head = div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().child(j.label.clone()));
            if j.error.is_some() {
                head = head
                    .child(icon_button(("job-retry", id as usize), "↻", "Retry (continues where it stopped)").on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.retry_remote_job(id, cx)),
                    ))
                    .child(icon_button(("job-dismiss", id as usize), "✕", "Dismiss").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.jobs.retain(|j| j.id != id);
                            cx.notify();
                        },
                    )));
            } else {
                if j.remote.is_some() {
                    let prog = j.prog.clone();
                    let (glyph, tip_text) = if paused { ("▶", "Resume") } else { ("⏸", "Pause") };
                    head = head.child(icon_button(("job-pause", id as usize), glyph, tip_text).on_click(cx.listener(
                        move |_, _: &ClickEvent, _, cx| {
                            prog.paused.fetch_xor(true, Ordering::Relaxed);
                            cx.notify();
                        },
                    )));
                }
                let prog = j.prog.clone();
                head = head.child(icon_button(("job-cancel", id as usize), "✕", "Cancel").on_click(
                    move |_, _, _| {
                        prog.paused.store(false, Ordering::Relaxed);
                        prog.cancel.store(true, Ordering::Relaxed);
                    },
                ));
            }
            let detail = if let Some(err) = &j.error {
                div().text_color(rgb(0xef4444)).child(err.clone())
            } else {
                let mut text = if total > 0 {
                    format!("{} of {}", format_size(false, done), format_size(false, total))
                } else {
                    "Preparing…".to_string()
                };
                if paused {
                    text.push_str(" — Paused");
                } else if total > 0 && done > 0 && j.remote.is_some() {
                    let secs = j.started.elapsed().as_secs_f64().max(0.5);
                    text.push_str(&format!(" — {}/s", format_size(false, (done as f64 / secs) as u64)));
                }
                div().text_color(rgb(t.text_dim)).child(text)
            };
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(head)
                    .child(
                        div()
                            .h(px(4.0))
                            .w_full()
                            .rounded_full()
                            .bg(rgb(t.border))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(rgb(if j.error.is_some() { 0xef4444 } else if paused { t.text_dim } else { t.accent })),
                            ),
                    )
                    .child(detail),
            );
        }
        Some(panel.into_any_element())
    }

    /// Retry a failed server transfer, continuing partial files.
    fn retry_remote_job(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((job, label)) = self.jobs.iter().find(|j| j.id == id).and_then(|j| Some((j.remote.clone()?, j.label.clone()))) else {
            return;
        };
        self.start_remote_job(job, label, Some(id), cx);
    }

    /// Handle files dropped onto `dest_dir` in `pane`: upload to the server when
    /// the pane is remote, otherwise move locally. Dropped `ExternalPaths` are
    /// always local (from Finder or another pane), so remote = upload.
    fn drop_files(&mut self, pane: usize, dest_dir: PathBuf, srcs: Vec<PathBuf>, cx: &mut Context<Self>) {
        // A drop on a results tab's background has no folder to land in (a
        // drop on a folder row in the results still moves into that folder).
        if self.tab(pane).search.is_some() && dest_dir == self.tab(pane).current_dir {
            self.set_notice(SEARCH_NOT_A_FOLDER.into(), cx);
            return;
        }
        if self.tab(pane).remote.is_some() {
            let locals: Vec<PathBuf> = srcs.into_iter().filter(|p| p.exists()).collect();
            if !locals.is_empty() {
                self.upload_to_remote(pane, dest_dir, locals, cx);
            }
        } else {
            self.move_items(dest_dir, srcs, cx);
        }
    }

    // ----- inline rename -----

    /// Begin renaming `path`: the row's name becomes an editable field.
    fn begin_rename(&mut self, pane: usize, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let text = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Start with the whole name selected, like Finder.
        let end = text.chars().count();
        self.rename = Some(Rename {
            pane,
            path,
            text,
            cursor: end,
            anchor: if end > 0 { Some(0) } else { None },
        });
        window.focus(&self.focus);
        cx.notify();
    }

    /// Why the current rename text can't be committed (`None` = it can).
    /// Shown live under the pane and blocks Enter while present.
    fn rename_error(&self) -> Option<&'static str> {
        let r = self.rename.as_ref()?;
        let name = r.text.trim();
        if name.is_empty() {
            return None; // Enter on an empty name just cancels, like Finder
        }
        if name.contains('/') {
            return Some("Names can’t contain “/”");
        }
        if name.contains(':') {
            return Some("Names can’t contain “:”");
        }
        if name == "." || name == ".." {
            return Some("That name is reserved");
        }
        if name.len() > 255 {
            return Some("That name is too long");
        }
        let current = r.path.file_name().map(|n| n.to_string_lossy().into_owned());
        // Renaming to itself (or a case-only variant on this case-insensitive
        // filesystem) is fine; anything else that exists is taken.
        let same = current
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(name));
        if !same && r.path.parent().is_some_and(|p| p.join(name).exists()) {
            return Some("Another item here already has this name");
        }
        None
    }

    /// Commit the in-progress rename (Enter), renaming the file on disk.
    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        // An invalid name keeps the field open with the error showing — Enter
        // shouldn't silently discard the edit. Escape still cancels.
        if self.rename.is_some() && self.rename_error().is_some() {
            cx.notify();
            return;
        }
        if let Some(r) = self.rename.take() {
            let new = r.text.trim();
            if !new.is_empty() {
                if let Some(parent) = r.path.parent() {
                    let dest = parent.join(new);
                    if dest == r.path {
                        cx.notify();
                        return;
                    }
                    // Remote rename runs over SFTP on a background thread.
                    if let Some(remote) = self.tab(r.pane).remote.as_ref().map(Remote::for_connect) {
                        let from = r.path.to_string_lossy().into_owned();
                        let to = dest.to_string_lossy().into_owned();
                        let pane = r.pane;
                        self.run_remote(
                            pane,
                            move || remote.rename(&from, &to),
                            cx,
                        );
                        cx.notify();
                        return;
                    }
                    // Never clobbers; case-only renames (legal even though the
                    // destination "exists" on case-insensitive APFS) are staged.
                    if rename_no_clobber(&r.path, &dest).is_ok() {
                        self.push_undo(UndoOp::Renamed(vec![(r.path.clone(), dest.clone())]));
                        let tab = self.tab_mut(r.pane);
                        if tab.selection.remove(&r.path) {
                            tab.selection.insert(dest.clone());
                        }
                        if tab.anchor.as_deref() == Some(r.path.as_path()) {
                            tab.anchor = Some(dest);
                        }
                        self.refresh_pane(r.pane, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// The rename field's selected range as (lo, hi) char indices, if any.
    fn rename_sel(&self) -> Option<(usize, usize)> {
        let r = self.rename.as_ref()?;
        let a = r.anchor?;
        if a == r.cursor {
            return None;
        }
        Some((a.min(r.cursor), a.max(r.cursor)))
    }

    /// Delete the rename selection; returns whether there was one.
    fn rename_delete_sel(&mut self) -> bool {
        if let Some((lo, hi)) = self.rename_sel() {
            if let Some(r) = self.rename.as_mut() {
                let (bl, bh) = (char_byte(&r.text, lo), char_byte(&r.text, hi));
                r.text.replace_range(bl..bh, "");
                r.cursor = lo;
                r.anchor = None;
            }
            true
        } else {
            if let Some(r) = self.rename.as_mut() {
                r.anchor = None;
            }
            false
        }
    }

    /// Insert `s` at the rename cursor, replacing any selection first.
    fn rename_insert(&mut self, s: &str) {
        self.rename_delete_sel();
        if let Some(r) = self.rename.as_mut() {
            let b = char_byte(&r.text, r.cursor);
            r.text.insert_str(b, s);
            r.cursor += s.chars().count();
        }
    }

    /// Move (or extend) the rename cursor. `word` jumps by word, `select`
    /// extends the selection (Option+Shift selects a word at a time).
    fn rename_move_h(&mut self, left: bool, word: bool, select: bool) {
        let Some(r) = self.rename.as_ref() else {
            return;
        };
        let s = r.text.clone();
        let end = s.chars().count();
        let cursor = r.cursor.min(end);
        let target = match (left, word) {
            (true, true) => prev_word_boundary(&s, cursor),
            (true, false) => cursor.saturating_sub(1),
            (false, true) => next_word_boundary(&s, cursor),
            (false, false) => (cursor + 1).min(end),
        };
        let sel = self.rename_sel();
        let Some(r) = self.rename.as_mut() else {
            return;
        };
        if select {
            if r.anchor.is_none() {
                r.anchor = Some(cursor);
            }
            r.cursor = target;
            if r.anchor == Some(target) {
                r.anchor = None;
            }
        } else if let Some((lo, hi)) = sel {
            r.cursor = if word {
                target
            } else if left {
                lo
            } else {
                hi
            };
            r.anchor = None;
        } else {
            r.cursor = target;
            r.anchor = None;
        }
    }

    /// Keystrokes while a rename field is active. Full text editing: arrows
    /// move, Option jumps words, Cmd jumps to the ends, Shift extends the
    /// selection, Cmd+A/C/X/V work on the selection.
    fn handle_rename_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        let alt = ks.modifiers.alt;
        let shift = ks.modifiers.shift;
        match ks.key.as_str() {
            "escape" => {
                self.rename = None;
                cx.notify();
            }
            "enter" => self.commit_rename(cx),
            "left" | "right" => {
                let left = ks.key == "left";
                if cmd {
                    if let Some(r) = self.rename.as_mut() {
                        let end = r.text.chars().count();
                        let cursor = r.cursor;
                        if shift && r.anchor.is_none() {
                            r.anchor = Some(cursor);
                        }
                        r.cursor = if left { 0 } else { end };
                        if !shift {
                            r.anchor = None;
                        }
                    }
                } else {
                    self.rename_move_h(left, alt, shift);
                }
                cx.notify();
            }
            "a" if cmd => {
                if let Some(r) = self.rename.as_mut() {
                    let end = r.text.chars().count();
                    if end == 0 {
                        r.anchor = None;
                    } else {
                        r.anchor = Some(0);
                        r.cursor = end;
                    }
                }
                cx.notify();
            }
            "c" if cmd => {
                let text = match self.rename_sel() {
                    Some((lo, hi)) => self.rename.as_ref().map(|r| {
                        r.text[char_byte(&r.text, lo)..char_byte(&r.text, hi)].to_string()
                    }),
                    None => self.rename.as_ref().map(|r| r.text.clone()),
                };
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "x" if cmd => {
                if let Some((lo, hi)) = self.rename_sel() {
                    if let Some(r) = self.rename.as_ref() {
                        let cut =
                            r.text[char_byte(&r.text, lo)..char_byte(&r.text, hi)].to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(cut));
                    }
                    self.rename_delete_sel();
                    cx.notify();
                }
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.rename_insert(t.trim());
                    cx.notify();
                }
            }
            "backspace" => {
                if !self.rename_delete_sel() {
                    if let Some(r) = self.rename.as_mut() {
                        if r.cursor > 0 {
                            let start = char_byte(&r.text, r.cursor - 1);
                            let stop = char_byte(&r.text, r.cursor);
                            r.text.replace_range(start..stop, "");
                            r.cursor -= 1;
                        }
                    }
                }
                cx.notify();
            }
            "delete" => {
                if !self.rename_delete_sel() {
                    if let Some(r) = self.rename.as_mut() {
                        let end = r.text.chars().count();
                        if r.cursor < end {
                            let start = char_byte(&r.text, r.cursor);
                            let stop = char_byte(&r.text, r.cursor + 1);
                            r.text.replace_range(start..stop, "");
                        }
                    }
                }
                cx.notify();
            }
            _ => {
                if cmd {
                    return;
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    /// Duplicate a file/folder as "name copy" (Finder-style), recursively.
    fn duplicate_entry(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else { return };
        let dest = unique_child(parent, &copy_base_name(&path));
        let _ = pane;
        let label = format!("Duplicating {}", path_label(&path));
        let job = TransferJob::uniform(vec![(path, dest)], ConflictPolicy::KeepBoth);
        self.start_transfer(job, TransferKind::Copy, label, Record::Fresh, cx);
    }

    /// Make a Finder alias of `path` in the same folder.
    fn make_alias(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else { return };
        let _ = osascript_argv(
            &[
                "set src to (POSIX file (item 1 of argv)) as alias",
                "set dst to (POSIX file (item 2 of argv)) as alias",
                "tell application \"Finder\" to make alias file to src at dst",
            ],
            &[path.as_os_str(), parent.as_os_str()],
        )
        .status();
        self.refresh_pane(pane, cx);
    }

    /// Where "Make Symlink" puts links made from `pane`: the other pane's
    /// folder in split view (Double Commander-style), else None (beside the
    /// originals).
    fn symlink_dest(&self, pane: usize) -> Option<PathBuf> {
        if self.panes.len() < 2 {
            return None;
        }
        let other = 1 - pane.min(1);
        let tab = self.tab(other);
        (tab.remote.is_none() && !tab.settings && tab.search.is_none()).then(|| tab.current_dir.clone())
    }

    /// Create a symbolic link to each of `targets`: in the other pane's folder
    /// when split (keeping the name), otherwise beside the original as
    /// "name symlink". Undo removes the links.
    fn make_symlinks(&mut self, pane: usize, targets: Vec<PathBuf>, cx: &mut Context<Self>) {
        if targets.is_empty() || self.tab(pane).remote.is_some() {
            return;
        }
        let dest = self.symlink_dest(pane);
        let mut made = Vec::new();
        let mut failed = None;
        for t in &targets {
            let (Some(parent), Some(name)) = (t.parent(), t.file_name()) else { continue };
            let name = name.to_string_lossy();
            let link = match &dest {
                Some(d) if d.as_path() != parent => unique_child(d, &name),
                _ => unique_child(parent, &format!("{name} symlink")),
            };
            match std::os::unix::fs::symlink(t, &link) {
                Ok(()) => made.push(link),
                Err(e) => failed = Some(format!("Couldn't create a symlink to “{name}”: {e}")),
            }
        }
        if !made.is_empty() {
            self.push_undo(UndoOp::Created(made));
        }
        if let Some(msg) = failed {
            self.set_notice(msg, cx);
        }
        for p in 0..self.panes.len() {
            self.refresh_pane(p, cx);
        }
    }

    /// Compress a file/folder into a `.zip` beside it (Finder uses `ditto`).
    /// Zip a file/folder beside itself, off-thread so a big folder can't
    /// freeze the UI while `ditto` runs.
    fn compress_entry(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else { return };
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let dest = unique_child(parent, &format!("{stem}.zip"));
        cx.spawn(async move |this, cx| {
            let src = path.clone();
            let ok = cx
                .background_spawn(async move {
                    ran_ok(
                        Command::new("ditto")
                            .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
                            .arg(&path)
                            .arg(&dest),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !ok {
                    this.remote_error = Some(failed_notice("compress", &[src], ""));
                }
                if pane < this.panes.len() {
                    this.refresh_pane(pane, cx);
                }
            });
        })
        .detach();
    }

    /// "Extract Here" (context menu on archives): unpack into a folder named
    /// after the archive, beside it. Runs off-thread; the listing refreshes
    /// when it finishes.
    fn extract_archive(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else { return };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // "proj.tar.gz" extracts into "proj", not "proj.tar".
        let stem = match archive_suffix(&path) {
            Some(sfx) => name[..name.len() - sfx.len()].to_string(),
            None => return,
        };
        let dest = unique_child(parent, &stem);
        cx.spawn(async move |this, cx| {
            let src = path.clone();
            let ok = cx
                .background_spawn(async move {
                    fs::create_dir_all(&dest).is_ok()
                        && archive_extract_command(&path)
                            .is_some_and(|mut c| ran_ok(c.arg(&dest).stdout(Stdio::null()).stderr(Stdio::null())))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !ok {
                    this.remote_error = Some(failed_notice("extract", &[src], ""));
                }
                if pane < this.panes.len() {
                    this.refresh_pane(pane, cx);
                }
            });
        })
        .detach();
    }

    /// Run a user script action on `targets`, off the UI thread. The paths are
    /// passed as arguments and as `$SHUFFLE_PATHS`; `$SHUFFLE_DIR` is the pane's
    /// folder (also the working directory). Refreshes the pane when it finishes
    /// (the script may have created/renamed/deleted files).
    fn run_script_action(
        &mut self,
        pane: usize,
        script: PathBuf,
        targets: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let dir = self.tab(pane).current_dir.clone();
        let paths_env = targets
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            cx.background_spawn(async move {
                let _ = Command::new(&script)
                    .args(&targets)
                    .current_dir(&d)
                    .env("SHUFFLE_DIR", &d)
                    .env("SHUFFLE_PATHS", &paths_env)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if pane < this.panes.len() {
                    this.refresh_pane(pane, cx);
                }
            });
        })
        .detach();
    }

    /// Open `path` with a specific application.
    fn open_with(&mut self, app: &Path, path: &Path, cx: &mut Context<Self>) {
        let _ = Command::new("open").arg("-a").arg(app).arg(path).spawn();
        self.close_context_menu(cx);
    }

    /// Set (or clear, index 0) the Finder color label / tag on `path`.
    fn set_tag(&mut self, pane: usize, path: PathBuf, label: u8, cx: &mut Context<Self>) {
        let label = label.to_string();
        let _ = osascript_argv(
            &[
                "set f to (POSIX file (item 1 of argv)) as alias",
                "tell application \"Finder\" to set label index of f to ((item 2 of argv) as integer)",
            ],
            &[path.as_os_str(), OsStr::new(&label)],
        )
        .status();
        self.close_context_menu(cx);
        self.refresh_pane(pane, cx);
    }

    /// Rotate an image in place by `degrees` (Quick Action).
    fn rotate_image(&mut self, pane: usize, path: PathBuf, degrees: i32, cx: &mut Context<Self>) {
        let _ = Command::new("sips").arg("-r").arg(degrees.to_string()).arg(&path).status();
        self.close_context_menu(cx);
        self.refresh_after_edit(pane, path, cx);
    }

    /// Convert an image to another format beside the original (Quick Action).
    /// `fmt` is the sips format name; `ext` the new file extension.
    fn convert_image(&mut self, pane: usize, path: PathBuf, fmt: &str, ext: &str, cx: &mut Context<Self>) {
        if let Some(parent) = path.parent() {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let dest = unique_child(parent, &format!("{stem}.{ext}"));
            let _ = Command::new("sips")
                .args(["-s", "format", fmt])
                .arg(&path)
                .arg("--out")
                .arg(&dest)
                .status();
        }
        self.close_context_menu(cx);
        self.refresh_pane(pane, cx);
    }

    /// Remove an image's background via the native Vision helper, writing a new
    /// transparent PNG beside it. Runs in the background (Vision can take a sec).
    fn remove_background(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        let Some(tool) = removebg_path() else { return };
        let Some(parent) = path.parent() else { return };
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let dest = unique_child(parent, &format!("{stem} (no background).png"));
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_spawn(async move {
                    Command::new(&tool)
                        .arg(&path)
                        .arg(&dest)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                })
                .await;
            if ok {
                let _ = this.update(cx, |this, cx| this.refresh_pane(pane, cx));
            }
        })
        .detach();
    }

    /// Re-read the space of the drive possibly mounted at `dir` in the
    /// background once the cached value is stale, then repaint. No-op while
    /// fresh or already reading.
    fn ensure_volume_space(&self, dir: PathBuf, cx: &mut Context<Self>) {
        if volume_space_is_fresh(&dir) {
            return;
        }
        let pending = VOLUME_SPACE_PENDING.get_or_init(|| Mutex::new(HashSet::new()));
        if !pending.lock().unwrap().insert(dir.clone()) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            let space = cx.background_spawn(async move { volume_space_at_mount(&d) }).await;
            let _ = this.update(cx, |_, cx| {
                volume_space_store(dir.clone(), space);
                VOLUME_SPACE_PENDING.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap().remove(&dir);
                cx.notify();
            });
        })
        .detach();
    }

    /// Compute a folder's total size in the background (once) and cache it, then
    /// repaint so List view can show it. No-op if cached, already computing, or
    /// if the walk would enter a protected folder the user hasn't opened yet.
    fn ensure_folder_size(&self, dir: PathBuf, cx: &mut Context<Self>) {
        if folder_size_lookup(&dir).is_some() || !may_walk_folder(&dir) {
            return;
        }
        let pending = FOLDER_SIZE_PENDING.get_or_init(|| Mutex::new(HashSet::new()));
        if !pending.lock().unwrap().insert(dir.clone()) {
            return; // already in flight
        }
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            let (mtime, size) = cx
                .background_spawn(async move {
                    // mtime first: a change racing the walk leaves a newer one
                    // on disk, so the next listing invalidates this total.
                    let mtime = fs::metadata(&d).and_then(|m| m.modified()).ok();
                    (mtime, dir_total_size(&d))
                })
                .await;
            let _ = this.update(cx, |_, cx| {
                folder_size_store(dir.clone(), mtime, size);
                FOLDER_SIZE_PENDING
                    .get_or_init(|| Mutex::new(HashSet::new()))
                    .lock()
                    .unwrap()
                    .remove(&dir);
                cx.notify();
            });
        })
        .detach();
    }

    /// The badge state for an item: syncing if a download/evict is in flight,
    /// online-only if it's a cloud placeholder, else local (no badge). Only
    /// files under a cloud root are stat'd (cheap, cached) — everything else is
    /// free.
    fn cloud_state(&self, path: &Path, is_dir: bool) -> CloudSync {
        if self.cloud_busy.contains(path) {
            return CloudSync::Syncing;
        }
        if !is_dir && cloud_kind(path).is_some() && cached_dataless(path) {
            return CloudSync::OnlineOnly;
        }
        CloudSync::Local
    }

    /// Download (materialize) online-only cloud files to disk. `path` may be a
    /// file or a folder (downloads its online-only descendants). Runs the
    /// `cloudctl` helper per file in the background; badges show ↻ meanwhile.
    fn cloud_download(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        let Some(tool) = cloudctl_path() else { return };
        // Gather the online-only files to fetch (the file itself, or a folder's
        // dataless descendants — capped so a giant tree can't spawn thousands).
        let targets = collect_cloud_files(&path, /* want_dataless */ true, 2000);
        if targets.is_empty() {
            return;
        }
        for t in &targets {
            self.cloud_busy.insert(t.clone());
        }
        cx.notify();
        let dir = self.tab(pane).current_dir.clone();
        cx.spawn(async move |this, cx| {
            let mut failed: Vec<(PathBuf, String)> = Vec::new();
            for f in targets {
                // The helper bounds itself (300 s for a third-party download);
                // this parent-side deadline is the backstop if it wedges anyway,
                // so one stuck file can't hold up the rest of the batch.
                let (t, path) = (tool.clone(), f.clone());
                let res = cx
                    .background_spawn(async move {
                        let mut cmd = Command::new(&t);
                        cmd.arg("download").arg(&path);
                        run_with_deadline(cmd, CLOUDCTL_DEADLINE)
                    })
                    .await;
                if let Err(e) = res {
                    failed.push((f.clone(), e));
                }
                // Clear each file's ↻ badge as soon as it's done.
                if this
                    .update(cx, |this, cx| {
                        this.cloud_busy.remove(&f);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if let Some((f, e)) = failed.first() {
                    let name = path_label(f);
                    this.remote_error = Some(if failed.len() == 1 {
                        format!("Couldn\u{2019}t download \u{201c}{name}\u{201d}: {e}")
                    } else {
                        format!("Couldn\u{2019}t download {} files (e.g. \u{201c}{name}\u{201d}: {e})", failed.len())
                    });
                }
                // Re-read the folder so freshly-materialized files lose the badge.
                if this.tab(pane).current_dir == dir {
                    this.refresh_pane(pane, cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// "Sync Now" for a cloud folder: start the provider's sync app if it's
    /// quit (a File Provider store only syncs while it runs) and have the File
    /// Provider daemon re-enumerate the folder, then watch it until the sync
    /// settles and reload once to show the result. The regular folder watcher
    /// can't be relied on here: providers apply remote changes without bumping
    /// the folder's mtime, so without this you'd have to leave and come back.
    fn cloud_sync(&mut self, pane: usize, dir: PathBuf, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        let Some(tool) = cloudctl_path() else { return };
        let name = cloud_provider_name(&dir);
        // A newer Sync Now (or leaving the folder) retires this session's watch.
        self.cloud_sync_gen += 1;
        let sync_gen = self.cloud_sync_gen;
        self.set_notice_sticky(format!("Syncing changes with {name}…"), cx);
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            let t = tool.clone();
            let (out, base) = cx
                .background_spawn(async move {
                    // Snapshot before the nudge so changes it triggers count.
                    let base = cloud_fingerprint(&d);
                    (Command::new(&t).arg("sync").arg(&d).output(), base)
                })
                .await;
            let launched = match out {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().starts_with("launched"),
                other => {
                    let err = match other {
                        Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
                        Err(e) => format!("Sync failed: {e}"),
                    };
                    let _ = this.update(cx, |this, cx| {
                        if this.cloud_sync_gen == sync_gen {
                            this.notice = None;
                            this.remote_error = Some(err);
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            if launched {
                let _ = this.update(cx, |this, cx| {
                    if this.cloud_sync_gen == sync_gen {
                        this.set_notice_sticky(format!("Started {name} — syncing changes…"), cx);
                    }
                });
            }

            // Watch: poll the listing + in-flight transfers once a second. It's
            // settled once nothing is transferring and the listing has held
            // still for a couple of seconds after a change; with no change at
            // all, give up after a quiet spell (longer when the app just
            // started and has to catch up). Hard cap so it can't run forever.
            let started = Instant::now();
            let quiet = Duration::from_secs(if launched { 30 } else { 8 });
            const SETTLE: Duration = Duration::from_secs(2);
            const CAP: Duration = Duration::from_secs(300);
            let mut last = base.clone();
            let mut last_change: Option<Instant> = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                // Still the live session, still looking at this folder?
                let live = this.update(cx, |this, cx| {
                    let ok = this.cloud_sync_gen == sync_gen
                        && pane < this.panes.len()
                        && this.tab(pane).current_dir == dir;
                    if !ok && this.cloud_sync_gen == sync_gen {
                        this.notice = None;
                        cx.notify();
                    }
                    ok
                });
                if !matches!(live, Ok(true)) {
                    return;
                }
                let d = dir.clone();
                let t = tool.clone();
                let (fp, busy) = cx
                    .background_spawn(async move { (cloud_fingerprint(&d), cloud_busy_count(&t, &d)) })
                    .await;
                if fp != last {
                    last = fp;
                    last_change = Some(Instant::now());
                }
                let changes = fingerprint_diff(&base, &last);
                let settled = busy == 0 && last_change.is_some_and(|t| t.elapsed() >= SETTLE);
                let idle = busy == 0 && last_change.is_none() && started.elapsed() >= quiet;
                let timed_out = started.elapsed() >= CAP;
                let _ = this.update(cx, |this, cx| {
                    if settled || idle || timed_out {
                        this.refresh_pane(pane, cx);
                        let msg = if timed_out && (busy > 0 || !settled) {
                            format!("{name} is still syncing in the background — folder reloaded with what's arrived so far.")
                        } else if changes == 0 {
                            format!("Up to date with {name}.")
                        } else {
                            let s = if changes == 1 { "" } else { "s" };
                            format!("Synced {changes} change{s} from {name} — folder updated.")
                        };
                        this.set_notice(msg, cx);
                    } else {
                        let mut msg = format!("Syncing changes with {name}…");
                        if busy > 0 {
                            msg.push_str(&format!(" {busy} item{} transferring", if busy == 1 { "" } else { "s" }));
                        } else if changes > 0 {
                            msg.push_str(&format!(" {changes} so far"));
                        }
                        this.set_notice_sticky(msg, cx);
                    }
                });
                if settled || idle || timed_out {
                    return;
                }
            }
        })
        .detach();
    }

    /// Show the title strip's "Copied" badge for a moment.
    fn flash_title_copied(&mut self, cx: &mut Context<Self>) {
        self.title_copied = true;
        self.title_copied_gen += 1;
        let gen_ = self.title_copied_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                if this.title_copied_gen == gen_ {
                    this.title_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Show a cloud status banner that clears itself after a few seconds.
    fn set_notice(&mut self, msg: String, cx: &mut Context<Self>) {
        self.set_notice_sticky(msg, cx);
        let gen_ = self.notice_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(6)).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice_gen == gen_ {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Show a cloud status banner that stays until replaced (cancels any
    /// pending auto-dismiss of the previous one).
    fn set_notice_sticky(&mut self, msg: String, cx: &mut Context<Self>) {
        self.notice_gen += 1;
        if self.notice.as_deref() != Some(msg.as_str()) {
            self.notice = Some(msg);
            cx.notify();
        }
    }

    /// Free up space: evict downloaded cloud files back to online-only. iCloud
    /// only (third-party eviction is driven by the provider's own app). `path`
    /// may be a file or a folder (evicts its materialized descendants).
    fn cloud_evict(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.close_context_menu(cx);
        let Some(tool) = cloudctl_path() else { return };
        let targets = collect_cloud_files(&path, /* want_dataless */ false, 5000);
        if targets.is_empty() {
            return;
        }
        for t in &targets {
            self.cloud_busy.insert(t.clone());
        }
        cx.notify();
        let dir = self.tab(pane).current_dir.clone();
        cx.spawn(async move |this, cx| {
            let all = targets.clone();
            let err = cx
                .background_spawn(async move {
                    let mut last_err = None;
                    for f in &targets {
                        let out = Command::new(&tool).arg("evict").arg(f).output();
                        if let Ok(o) = out {
                            if !o.status.success() {
                                last_err = Some(String::from_utf8_lossy(&o.stderr).trim().to_string());
                            }
                        }
                    }
                    last_err
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for f in &all {
                    this.cloud_busy.remove(f);
                }
                if let Some(e) = err.filter(|e| !e.is_empty()) {
                    this.remote_error = Some(e);
                }
                if this.tab(pane).current_dir == dir {
                    this.refresh_pane(pane, cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Set the file as the desktop picture on every display (Service).
    fn set_desktop_picture(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let _ = osascript_argv(
            &["tell application \"System Events\" to set picture of every desktop to (item 1 of argv)"],
            &[path.as_os_str()],
        )
        .status();
        self.close_context_menu(cx);
    }

    /// After an in-place edit, drop stale caches and refresh the listing.
    fn refresh_after_edit(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        PREVIEW_CACHE.with(|c| {
            c.borrow_mut().remove(&path);
        });
        INFO_CACHE.with(|c| {
            c.borrow_mut().remove(&path);
        });
        self.refresh_pane(pane, cx);
        if self.tab(pane).anchor.as_deref() == Some(path.as_path()) {
            let gallery = self.tab(pane).view == ViewMode::Gallery;
            self.ensure_preview(path.clone(), gallery, cx);
            self.ensure_info(path, cx);
        }
    }

    /// Build the context-menu tree for a local tab. `target` is the
    /// right-clicked entry (`None` = the background of the folder).
    fn menu_nodes_root(&self, pane: usize, target: Option<(PathBuf, bool)>) -> Vec<MenuNode> {
        let mut nodes: Vec<MenuNode> = Vec::new();
        let paste_n = pasteboard_file_paths().len();
        let on_background = target.is_none();
        if let Some((path, is_dir)) = target {
            // Clicking inside a multi-selection acts on the whole selection
            // (Finder semantics); clicking outside it acts on just that item.
            let sel = &self.tab(pane).selection;
            let targets: Vec<PathBuf> = if sel.len() > 1 && sel.contains(&path) {
                let mut v: Vec<PathBuf> = sel.iter().cloned().collect();
                v.sort();
                v
            } else {
                vec![path.clone()]
            };
            let n = targets.len();
            let many = n > 1;

            // --- open / preview ---
            {
                let ts = targets.clone();
                let label = if many { format!("Open {n} Items") } else { "Open".to_string() };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    if ts.len() == 1 {
                        this.open_path(pane, ts[0].clone(), is_dir, cx);
                    } else {
                        // Multi-open goes through LaunchServices, like Finder.
                        for p in &ts {
                            let _ = Command::new("open").arg(p).spawn();
                        }
                    }
                }));
            }
            if !many {
                nodes.push(MenuNode::Sub {
                    label: "Open With".into(),
                    items: self.open_with_nodes(&path),
                });
            }
            {
                let ts = targets.clone();
                let label = if many { format!("Quick Look {n} Items") } else { "Quick Look".to_string() };
                nodes.push(mi_hint(label, "⇧␣", move |this, _, cx| {
                    this.close_context_menu(cx);
                    quick_look_paths(&ts);
                }));
            }
            push_menu_sep(&mut nodes);

            // --- cloud + type-specific (single target only) ---
            if !many {
                // Cloud storage: download-on-demand / free up space. Offered for
                // files/folders in a cloud store, when the helper is present.
                if let (Some(kind), true) = (cloud_kind(&path), cloudctl_path().is_some()) {
                    if is_dir {
                        let p = path.clone();
                        nodes.push(mi("Sync Now", move |this, _, cx| {
                            this.cloud_sync(pane, p.clone(), cx);
                        }));
                    }
                    let has_online = collect_cloud_files(&path, true, 1).len() == 1;
                    let has_local = collect_cloud_files(&path, false, 1).len() == 1;
                    if has_online {
                        let label = if is_dir { "Download Contents" } else { "Download Now" };
                        let p = path.clone();
                        nodes.push(mi(label, move |this, _, cx| {
                            this.cloud_download(pane, p.clone(), cx);
                        }));
                    }
                    // Eviction is iCloud-only here (third-party is provider-driven).
                    if has_local && kind == CloudKind::ICloud {
                        let label = if is_dir { "Free Up Space in Folder" } else { "Free Up Space" };
                        let p = path.clone();
                        nodes.push(mi(label, move |this, _, cx| {
                            this.cloud_evict(pane, p.clone(), cx);
                        }));
                    }
                }
                // Type-specific actions, Finder-style: archives extract in
                // place, app bundles reveal their contents.
                if archive_suffix(&path).is_some() {
                    let p = path.clone();
                    nodes.push(mi("Extract Here", move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.extract_archive(pane, p.clone(), cx);
                    }));
                }
                if self.tab(pane).remote.is_none() && is_package(&path) {
                    let p = path.clone();
                    nodes.push(mi("Show Package Contents", move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.navigate_in(pane, p.clone(), cx);
                    }));
                }
            }

            // User script actions that apply to the clicked item; they receive
            // the whole selection as arguments.
            if prefs().script_actions {
                let fname = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let acts: Vec<ScriptAction> = discover_script_actions()
                    .into_iter()
                    .filter(|a| script_action_applies(a, &fname, is_dir))
                    .collect();
                for a in acts.into_iter().take(12) {
                    let script = a.path.clone();
                    let ts = targets.clone();
                    nodes.push(mi(a.name, move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.run_script_action(pane, script.clone(), ts.clone(), cx);
                    }));
                }
            }
            push_menu_sep(&mut nodes);

            // --- clipboard ---
            {
                let ts = targets.clone();
                let label = if many { format!("Copy {n} Items") } else { "Copy".to_string() };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    copy_files_to_pasteboard(&ts);
                }));
            }
            {
                let ts = targets.clone();
                let label = if many { "Copy Paths" } else { "Copy Path" };
                nodes.push(mi(label, move |this, _, cx| {
                    let text = ts
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("\n");
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.close_context_menu(cx);
                }));
            }
            if !many && is_dir && paste_n > 0 {
                let d = path.clone();
                let label = if paste_n == 1 {
                    "Paste 1 Item Into Folder".to_string()
                } else {
                    format!("Paste {paste_n} Items Into Folder")
                };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.paste_into(pane, d.clone(), cx);
                }));
            }
            push_menu_sep(&mut nodes);

            // --- file ops ---
            if !many {
                let p = path.clone();
                nodes.push(mi_hint("Rename", rename_hint(), move |this, window, cx| {
                    this.close_context_menu(cx);
                    this.begin_rename(pane, p.clone(), window, cx);
                }));
            }
            {
                let ts = targets.clone();
                let label = if many { format!("Duplicate {n} Items") } else { "Duplicate".to_string() };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    for p in &ts {
                        this.duplicate_entry(pane, p.clone(), cx);
                    }
                }));
            }
            if !many {
                let p = path.clone();
                nodes.push(mi("Make Alias", move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.make_alias(pane, p.clone(), cx);
                }));
            }
            if self.tab(pane).remote.is_none() {
                let ts = targets.clone();
                let label = match (self.symlink_dest(pane).is_some(), many) {
                    (true, false) => "Make Symlink in Other Pane".to_string(),
                    (true, true) => format!("Make {n} Symlinks in Other Pane"),
                    (false, false) => "Make Symlink".to_string(),
                    (false, true) => format!("Make {n} Symlinks"),
                };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.make_symlinks(pane, ts.clone(), cx);
                }));
            }
            {
                let ts = targets.clone();
                let label = if many { format!("Compress {n} Items") } else { "Compress".to_string() };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.compress_targets(pane, ts.clone(), cx);
                }));
            }
            {
                // The native share popover (AirDrop, Messages, Mail, Notes, …),
                // anchored where the menu was opened — same as Finder's Share….
                let ts = targets.clone();
                nodes.push(mi("Share…", move |this, window, cx| {
                    let at = this.context_menu.as_ref().map(|m| (m.x, m.y)).unwrap_or_default();
                    this.close_context_menu(cx);
                    if let Some(view) = ns_view_ptr(window) {
                        show_share_picker(view, at, &ts);
                    }
                }));
            }
            if !many {
                let p = path.clone();
                nodes.push(mi("Get Info", move |this, _, cx| {
                    this.open_get_info(p.clone(), cx);
                }));
            } else {
                let ts = targets.clone();
                nodes.push(mi(format!("Rename {n} Items…"), move |this, window, cx| {
                    this.open_batch_rename(pane, ts.clone(), window, cx);
                }));
            }
            // Split view: send the selection straight to the other pane's folder.
            if self.panes.len() > 1 {
                let other = 1 - pane.min(1);
                let other_tab = self.tab(other);
                if other_tab.remote.is_none() {
                    let dest = other_tab.current_dir.clone();
                    let where_ = path_label(&dest);
                    let (ts, d) = (targets.clone(), dest.clone());
                    nodes.push(mi(format!("Copy to “{where_}”"), move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.copy_items(d.clone(), ts.clone(), cx);
                    }));
                    let (ts, d) = (targets.clone(), dest);
                    nodes.push(mi(format!("Move to “{where_}”"), move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.move_items(d.clone(), ts.clone(), cx);
                    }));
                }
            }
            if !many {
                let p = path.clone();
                nodes.push(mi("Reveal in Finder", move |this, _, cx| {
                    this.close_context_menu(cx);
                    let _ = Command::new("open").arg("-R").arg(&p).spawn();
                }));
                let p = path.clone();
                let already = self.bookmarks.iter().any(|b| b == &p);
                let label = if already { "Remove Bookmark" } else { "Add to Bookmarks" };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    if already {
                        this.remove_bookmark(&p, cx);
                    } else {
                        this.bookmark_path(p.clone(), cx);
                    }
                }));
                // "Add to Group ▸" (only when groups are enabled and exist).
                if prefs().groups_enabled && !self.groups.is_empty() {
                    nodes.push(MenuNode::Sub {
                        label: "Add to Group".into(),
                        items: self.add_to_group_nodes(&path),
                    });
                }
            }
            push_menu_sep(&mut nodes);

            // --- tags / actions ---
            nodes.push(MenuNode::Sub {
                label: "Tags".into(),
                items: self.tags_nodes(pane, &targets),
            });
            if !many {
                nodes.push(MenuNode::Sub {
                    label: "Quick Actions".into(),
                    items: self.quick_actions_nodes(pane, &path),
                });
                nodes.push(MenuNode::Sub {
                    label: "Services".into(),
                    items: self.services_nodes(&path, is_dir),
                });
            }
            push_menu_sep(&mut nodes);

            // --- destructive, at the bottom like Finder ---
            {
                let ts = targets.clone();
                let label = if many { format!("Move {n} Items to Trash") } else { "Move to Trash".to_string() };
                nodes.push(mi_danger(label, Some("⌫"), move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.trash_items(pane, &ts, cx);
                }));
            }
            push_menu_sep(&mut nodes);
        } else if paste_n > 0 {
            let label = if paste_n == 1 { "Paste 1 Item".to_string() } else { format!("Paste {paste_n} Items") };
            nodes.push(mi(label, move |this, _, cx| {
                this.close_context_menu(cx);
                let dir = this.tab(pane).current_dir.clone();
                this.paste_into(pane, dir, cx);
            }));
            push_menu_sep(&mut nodes);
        }
        // Background of a cloud folder: ask the provider to sync it.
        if on_background {
            let dir = self.tab(pane).current_dir.clone();
            if cloud_kind(&dir).is_some() && cloudctl_path().is_some() {
                let label = format!("Sync Now with {}", cloud_provider_name(&dir));
                nodes.push(mi(label, move |this, _, cx| {
                    this.cloud_sync(pane, dir.clone(), cx);
                }));
                push_menu_sep(&mut nodes);
            }
            if let Some(search) = self.current_search(pane) {
                let label = if self.saved_searches.contains(&search) {
                    "Forget This Saved Search".to_string()
                } else {
                    format!("Save Search {}", search.label())
                };
                nodes.push(mi(label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.toggle_saved_search(pane, cx);
                }));
                push_menu_sep(&mut nodes);
            }
            if self.tab(pane).remote.is_none() && self.current_search(pane).is_none() {
                let flat_label = if self.tab(pane).flat { "Hide Files in Subfolders" } else { "Show Files in Subfolders" };
                nodes.push(mi(flat_label, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.toggle_flat_view(pane, cx);
                }));
                push_menu_sep(&mut nodes);
            }
        }
        nodes.push(mi("New Folder", move |this, window, cx| {
            this.close_context_menu(cx);
            this.new_folder(pane, window, cx);
        }));
        nodes.push(mi("New File", move |this, window, cx| {
            this.close_context_menu(cx);
            this.new_file(pane, window, cx);
        }));
        nodes
    }

    /// The right-click menu for a remote tab (SFTP server or phone): only
    /// actions that work there.
    fn menu_nodes_remote(&self, pane: usize, target: Option<(PathBuf, bool)>) -> Vec<MenuNode> {
        let mut nodes: Vec<MenuNode> = Vec::new();
        // Phone downloads copy folders whole (DCIM, a camera folder); SFTP's only files.
        let on_phone = matches!(self.tab(pane).remote, Some(Remote::Mtp(_)));
        if let Some((path, is_dir)) = target {
            let p = path.clone();
            let label = if is_dir { "Open" } else { "Open (Download)" };
            nodes.push(mi(label, move |this, _, cx| {
                this.close_context_menu(cx);
                this.open_path(pane, p.clone(), is_dir, cx);
            }));
            if !is_dir && !on_phone {
                let p = path.clone();
                nodes.push(mi("Edit (Saves Back to Server)", move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.edit_remote(pane, p.clone(), cx);
                }));
            }
            if !is_dir || on_phone {
                let p = path.clone();
                nodes.push(mi("Download to Downloads", move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.download_remote(pane, p.clone(), None, false, cx);
                }));
            } else {
                let p = path.clone();
                nodes.push(mi("Open in Terminal", move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.remote_terminal(pane, p.clone(), cx);
                }));
            }
            nodes.push(MenuNode::Sep);
            let p = path.clone();
            nodes.push(mi_hint("Rename", rename_hint(), move |this, window, cx| {
                this.close_context_menu(cx);
                this.begin_rename(pane, p.clone(), window, cx);
            }));
            let p = path.clone();
            nodes.push(mi("Copy Path", move |this, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(p.to_string_lossy().into_owned()));
                this.close_context_menu(cx);
            }));
            nodes.push(MenuNode::Sep);
            let p = path.clone();
            let delete_label = if on_phone { "Delete from Phone" } else { "Delete from Server" };
            nodes.push(mi_danger(delete_label, Some("⌫"), move |this, _, cx| {
                this.close_context_menu(cx);
                this.confirm_delete = Some((pane, vec![p.clone()]));
                this.delete_permanent = false;
                cx.notify();
            }));
            nodes.push(MenuNode::Sep);
        }
        nodes.push(mi("New Folder", move |this, window, cx| {
            this.close_context_menu(cx);
            this.new_folder(pane, window, cx);
        }));
        nodes.push(mi("New File", move |this, window, cx| {
            this.close_context_menu(cx);
            this.new_file(pane, window, cx);
        }));
        if !on_phone {
            nodes.push(MenuNode::Sep);
            let here = self.tab(pane).current_dir.clone();
            nodes.push(mi("Open in Terminal", move |this, _, cx| {
                this.close_context_menu(cx);
                this.remote_terminal(pane, here.clone(), cx);
            }));
        }
        nodes
    }

    /// Open a terminal window with an ssh session on this pane's server,
    /// already `cd`'d into `dir`. Reuses the pane's connection when it's up;
    /// otherwise ssh asks for any password right in the terminal.
    fn remote_terminal(&mut self, pane: usize, dir: PathBuf, cx: &mut Context<Self>) {
        let Some(server) = self.tab(pane).remote.as_ref().and_then(Remote::sftp).cloned() else { return };
        let opened = remote_terminal_script(&server, &dir.to_string_lossy(), prefs().ssh_use_system)
            .and_then(|script| Command::new("open").arg(&script).spawn().map(|_| ()).map_err(|e| e.to_string()));
        if let Err(e) = opened {
            self.remote_error = Some(format!("Couldn't open a terminal: {e}"));
            cx.notify();
        }
    }

    /// Download a remote file to a private temp copy, open it in its default
    /// app, and upload it back to the same path every time it's saved.
    fn edit_remote(&mut self, pane: usize, remote_path: PathBuf, cx: &mut Context<Self>) {
        let Some(server) = self.tab(pane).remote.as_ref().and_then(Remote::sftp).cloned() else { return };
        let remote = remote_path.to_string_lossy().into_owned();
        // Already open: just bring it up again.
        if let Some(e) = self
            .remote_edits
            .iter()
            .find(|e| e.server.display() == server.display() && e.remote == remote)
        {
            let _ = Command::new("open").arg(&e.local).spawn();
            return;
        }
        let Some(local) = remote_edit_path(&server, &remote) else { return };
        let use_system = prefs().ssh_use_system;
        let name = remote_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.set_notice_sticky(format!("Downloading “{name}” for editing…"), cx);
        cx.spawn(async move |this, cx| {
            let (s, r, l) = (server.clone(), remote.clone(), local.clone());
            let got = cx
                .background_spawn(async move {
                    sftp_get(&s, &r, &l, use_system)?;
                    Ok::<_, String>(file_mtime(&l))
                })
                .await;
            let _ = this.update(cx, |this, cx| match got {
                Ok(mtime) => {
                    let _ = Command::new("open").arg(&local).spawn();
                    this.set_notice(format!("Editing “{name}”: each save uploads it to the server"), cx);
                    let start = this.remote_edits.is_empty();
                    this.remote_edits.push(RemoteEdit {
                        server,
                        remote,
                        local,
                        synced: mtime,
                        uploading: false,
                        retry_at: None,
                        opened: Instant::now(),
                    });
                    if start {
                        this.watch_remote_edits(cx);
                    }
                }
                Err(e) => {
                    this.notice = None;
                    this.remote_error = Some(format!("Couldn't open “{name}” for editing: {e}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Poll the edited copies once a second and upload each one that changed,
    /// once it has stopped changing (so a save in progress isn't sent half
    /// written). Stops when nothing is left to watch.
    fn watch_remote_edits(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(1000)).await;
            let keep = this.update(cx, |this, cx| {
                // Stop watching copies that were deleted or are a day old.
                this.remote_edits
                    .retain(|e| e.local.exists() && e.opened.elapsed() < Duration::from_secs(24 * 3600));
                let use_system = prefs().ssh_use_system;
                let mut start: Vec<usize> = Vec::new();
                for (i, e) in this.remote_edits.iter().enumerate() {
                    let now = file_mtime(&e.local);
                    let settled = now
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age >= Duration::from_secs(1));
                    let waiting = e.retry_at.is_some_and(|t| Instant::now() < t);
                    if !e.uploading && !waiting && now.is_some() && now != e.synced && settled {
                        start.push(i);
                    }
                }
                for i in start {
                    this.remote_edits[i].uploading = true;
                    let e = &this.remote_edits[i];
                    let (server, remote, local) = (e.server.clone(), e.remote.clone(), e.local.clone());
                    let sent = file_mtime(&local);
                    this.upload_remote_edit(server, remote, local, sent, use_system, cx);
                }
                !this.remote_edits.is_empty()
            });
            if !matches!(keep, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    /// Upload one edited copy back over its remote file.
    fn upload_remote_edit(
        &mut self,
        server: SftpServer,
        remote: String,
        local: PathBuf,
        sent: Option<SystemTime>,
        use_system: bool,
        cx: &mut Context<Self>,
    ) {
        let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let (s, r, l) = (server.clone(), remote.clone(), local.clone());
            let res = cx.background_spawn(async move { sftp_upload(&s, &l, &r, use_system) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(e) = this.remote_edits.iter_mut().find(|e| e.local == local) {
                    e.uploading = false;
                    if res.is_ok() {
                        e.synced = sent;
                        e.retry_at = None;
                    } else {
                        e.retry_at = Some(Instant::now() + Duration::from_secs(15));
                    }
                }
                match res {
                    Ok(()) => {
                        this.set_notice(format!("Saved “{name}” to {}", server.name), cx);
                        // Refresh any pane showing that folder (size/date).
                        let folder = Path::new(&remote).parent().map(Path::to_path_buf);
                        for p in 0..this.panes.len() {
                            let t = this.tab(p);
                            if t.remote.as_ref().is_some_and(|s| s.display() == server.display())
                                && folder.as_deref() == Some(t.current_dir.as_path())
                            {
                                this.reload_pane(p, cx);
                            }
                        }
                    }
                    // Left unsynced: tried again in 15 s, or on the next save.
                    Err(err) => {
                        this.remote_error = Some(format!("Couldn't save “{name}” to the server: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// "Open With" flyout — apps that can open the target (via LaunchServices).
    fn open_with_nodes(&self, path: &Path) -> Vec<MenuNode> {
        let apps = apps_for_file(path);
        if apps.is_empty() {
            return vec![MenuNode::Disabled("No applications".into())];
        }
        apps.into_iter()
            .map(|(name, app)| {
                let p = path.to_path_buf();
                mi(name, move |this, _, cx| {
                    this.open_with(&app, &p, cx);
                })
            })
            .collect()
    }

    /// "Add to Group" flyout — one row per group, ✓ when already a member.
    fn add_to_group_nodes(&self, path: &Path) -> Vec<MenuNode> {
        if self.groups.is_empty() {
            return vec![MenuNode::Disabled("No groups".into())];
        }
        self.groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let p = path.to_path_buf();
                let has = g.paths.contains(&p);
                mi_check(g.name.clone(), has, move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.add_to_group(i, p.clone(), cx);
                })
            })
            .collect()
    }

    /// "Tags" flyout — Finder color labels, applied to the whole selection.
    fn tags_nodes(&self, pane: usize, targets: &[PathBuf]) -> Vec<MenuNode> {
        // (name, color dot, Finder label index)
        const TAGS: &[(&str, u32, u8)] = &[
            ("None", 0x6b6b73, 0),
            ("Red", 0xff5f57, 6),
            ("Orange", 0xff9f0a, 7),
            ("Yellow", 0xffd60a, 5),
            ("Green", 0x34c759, 2),
            ("Blue", 0x0a84ff, 4),
            ("Purple", 0xbf5af0, 3),
            ("Gray", 0x8e8e93, 1),
        ];
        TAGS.iter()
            .map(|&(name, color, label)| {
                let ts = targets.to_vec();
                mi_dot(name, color, move |this, _, cx| {
                    for p in &ts {
                        this.set_tag(pane, p.clone(), label, cx);
                    }
                })
            })
            .collect()
    }

    /// "Quick Actions" flyout — image/PDF operations via built-in tools.
    fn quick_actions_nodes(&self, pane: usize, path: &Path) -> Vec<MenuNode> {
        let mut items: Vec<MenuNode> = Vec::new();
        let img = is_image(path);
        let pdf = is_pdf(path);

        if img {
            let p = path.to_path_buf();
            items.push(mi("Rotate Left", move |this, _, cx| {
                this.rotate_image(pane, p.clone(), -90, cx);
            }));
            let p = path.to_path_buf();
            items.push(mi("Rotate Right", move |this, _, cx| {
                this.rotate_image(pane, p.clone(), 90, cx);
            }));
        }
        if img || pdf {
            let p = path.to_path_buf();
            items.push(mi("Markup", move |this, _, cx| {
                this.close_context_menu(cx);
                let _ = Command::new("open").arg("-a").arg("Preview").arg(&p).spawn();
            }));
        }
        if img {
            let p = path.to_path_buf();
            items.push(mi("Create PDF", move |this, _, cx| {
                this.convert_image(pane, p.clone(), "pdf", "pdf", cx);
            }));
            // Convert Image to … (sips formats).
            for (label, fmt, ext) in [
                ("Convert to JPEG", "jpeg", "jpg"),
                ("Convert to PNG", "png", "png"),
                ("Convert to HEIC", "heic", "heic"),
            ] {
                let (fmt, ext) = (fmt.to_string(), ext.to_string());
                let p = path.to_path_buf();
                items.push(mi(label, move |this, _, cx| {
                    this.convert_image(pane, p.clone(), &fmt, &ext, cx);
                }));
            }
            // Remove Background (native Vision helper, if compiled in).
            if removebg_path().is_some() {
                let p = path.to_path_buf();
                items.push(mi("Remove Background", move |this, _, cx| {
                    this.remove_background(pane, p.clone(), cx);
                }));
            }
        }
        if items.is_empty() {
            items.push(MenuNode::Disabled("No quick actions".into()));
        }
        items
    }

    /// "Services" flyout — a useful, implementable subset of Finder's services.
    fn services_nodes(&self, path: &Path, is_dir: bool) -> Vec<MenuNode> {
        let mut items: Vec<MenuNode> = Vec::new();
        if is_image(path) {
            let p = path.to_path_buf();
            items.push(mi("Set Desktop Picture", move |this, _, cx| {
                this.set_desktop_picture(p.clone(), cx);
            }));
        }
        // "Open in <terminal>" — opens the folder (or the file's folder).
        let dir = if is_dir {
            path.to_path_buf()
        } else {
            path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.to_path_buf())
        };
        for (name, app) in installed_terminals() {
            let d = dir.clone();
            items.push(mi(format!("Open in {name}"), move |this, _, cx| {
                this.close_context_menu(cx);
                let _ = Command::new("open").arg("-a").arg(&app).arg(&d).spawn();
            }));
        }
        if items.is_empty() {
            items.push(MenuNode::Disabled("No services".into()));
        }
        items
    }

    /// Paste the pasteboard's files into `dir` (background copy, then refresh).
    fn paste_into(&mut self, pane: usize, dir: PathBuf, cx: &mut Context<Self>) {
        if self.tab(pane).search.is_some() && dir == self.tab(pane).current_dir {
            self.set_notice(SEARCH_NOT_A_FOLDER.into(), cx);
            return;
        }
        let srcs = pasteboard_file_paths();
        if srcs.is_empty() {
            return;
        }
        self.copy_items(dir, srcs, cx);
    }

    /// Compress one entry (ditto, like before) or several into one Archive.zip.
    fn compress_targets(&mut self, pane: usize, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.len() == 1 {
            let p = paths.into_iter().next().unwrap();
            return self.compress_entry(pane, p, cx);
        }
        let Some(parent) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) else {
            return;
        };
        let dest = unique_child(&parent, "Archive.zip");
        cx.spawn(async move |this, cx| {
            let srcs = paths.clone();
            let ok = cx
                .background_spawn(async move {
                    let names: Vec<String> = paths
                        .iter()
                        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .collect();
                    // ditto can't zip several roots into one archive; zip can.
                    ran_ok(&mut zip_command(&parent, &dest, &names))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !ok {
                    this.remote_error = Some(failed_notice("compress", &srcs, ""));
                }
                if pane < this.panes.len() {
                    this.refresh_pane(pane, cx);
                }
            });
        })
        .detach();
    }

    /// One row of the context menu. `sub` is `None` for root-panel rows,
    /// `Some(j)` for the j-th row of the open flyout under root index `root`.
    fn menu_row(&self, node: &MenuNode, selected: bool, root: usize, sub: Option<usize>, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        // Unique per (root, sub) — flyouts never exceed 1023 rows.
        let idx = root * 1024 + sub.map_or(0, |j| j + 1);
        match node {
            MenuNode::Sep => div()
                .my_1()
                .mx_2()
                .h(px(1.0))
                .bg(rgb(t.border_strong))
                .into_any_element(),
            MenuNode::Disabled(text) => div()
                .h(px(MENU_ROW_H))
                .mx_1()
                .px_2()
                .flex()
                .items_center()
                .text_color(rgb(t.text_dim))
                .child(text.clone())
                .into_any_element(),
            MenuNode::Item { label, hint, dot, checked, danger, .. } => {
                let mut row = div()
                    .id(("cmrow", idx))
                    .h(px(MENU_ROW_H))
                    .mx_1()
                    .px_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            match sub {
                                None => this.menu_hover_root(root, cx),
                                Some(j) => this.menu_hover_sub(j, cx),
                            }
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.menu_invoke(root, sub, window, cx);
                    }));
                if selected {
                    row = row.bg(rgb(t.selected));
                }
                if let Some(c) = *dot {
                    row = row.child(div().flex_none().w(px(9.0)).h(px(9.0)).rounded_full().bg(rgb(c)));
                }
                if *checked {
                    row = row.child(div().flex_none().text_color(rgb(t.text_dim)).child("✓"));
                }
                row = row.child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .when(*danger, |d| d.text_color(rgb(0xff5f57)))
                        .child(label.clone()),
                );
                if let Some(h) = hint {
                    row = row.child(div().flex_none().text_color(rgb(t.text_dim)).child(*h));
                }
                row.into_any_element()
            }
            MenuNode::Sub { label, .. } => div()
                .id(("cmrow", idx))
                .h(px(MENU_ROW_H))
                .mx_1()
                .px_2()
                .rounded_md()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .when(selected, |d| d.bg(rgb(t.selected)))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.menu_hover_root(root, cx);
                    }
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.menu_hover_root(root, cx);
                }))
                .child(div().flex_1().child(label.clone()))
                .child(div().flex_none().text_color(rgb(t.text_dim)).child("›"))
                .into_any_element(),
        }
    }

    fn render_context_menu(&self, viewport: gpui::Size<gpui::Pixels>, cx: &Context<Self>) -> impl IntoElement {
        let menu = self.context_menu.as_ref().expect("called only when open");
        let ms = menu_style();
        let panel = move |rows: Vec<AnyElement>| {
            div()
                .min_w(px(210.0))
                .py_1()
                .bg(ms.bg_rgba())
                .text_color(rgb(ms.text))
                .text_size(px(ms.font_px))
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().border_strong))
                .shadow_lg()
                // Clicks inside the menu shouldn't close it via the backdrop.
                .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                .children(rows)
        };
        let root_rows: Vec<AnyElement> = menu
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                // A submenu parent stays highlighted while its flyout is open.
                let selected = (menu.sel_root == Some(i) && menu.sel_sub.is_none())
                    || menu.open_sub == Some(i);
                self.menu_row(node, selected, i, None, cx)
            })
            .collect();
        // Lay the menu out ourselves (every row height is fixed) so the root
        // panel's position depends only on its own size. It used to share one
        // snapped box with the flyout: near the bottom, opening a tall flyout
        // pushed the whole menu up, the pointer left the parent row, the
        // flyout closed, the menu dropped back… and looped (issue #15).
        let layout = menu_layout(
            (lu(viewport.width), lu(viewport.height)),
            (menu.x, menu.y),
            &menu.nodes,
            menu.open_sub,
        );
        let (root_x, root_y, flip) = (layout.root_x, layout.root_y, layout.flip);
        let flyout = layout.fly_off.zip(menu.open_sub).and_then(|(off, si)| match menu.nodes.get(si) {
            Some(MenuNode::Sub { items, .. }) => {
                let rows: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(j, node)| self.menu_row(node, menu.sel_sub == Some(j), si, Some(j), cx))
                    .collect();
                Some((off, rows))
            }
            _ => None,
        });

        // Full-window backdrop: any click/right-click outside closes the menu.
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
            )
            .child(
                // The root panel at its clamped spot; the flyout hangs off its
                // side, positioned relative to it and outside its layout box,
                // so opening it can never move the root.
                div()
                    .absolute()
                    .left(px(root_x))
                    .top(px(root_y))
                    .child(div().relative().child(panel(root_rows)).when_some(flyout, |el, (off, rows)| {
                        let fly = div().absolute().top(px(off)).child(panel(rows));
                        el.child(if flip { fly.right_full().mr(px(2.0)) } else { fly.left_full().ml(px(2.0)) })
                    })),
            )
    }

    /// The "Sort By" dropdown (the Finder-style arrange list).
    fn render_sort_menu(&self, pane: usize, x: f32, y: f32, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let cur = self.tab(pane).sort_key;
        let asc = self.tab(pane).sort_asc;
        const OPTS: &[SortKey] = &[
            SortKey::None,
            SortKey::Name,
            SortKey::Kind,
            SortKey::Modified,
            SortKey::Created,
            SortKey::Size,
        ];
        let mut items: Vec<AnyElement> = Vec::new();
        for (i, k) in OPTS.iter().enumerate() {
            let k = *k;
            let active = k == cur;
            let marker = if active {
                if k == SortKey::None {
                    "•".to_string()
                } else if asc {
                    "▲".to_string()
                } else {
                    "▼".to_string()
                }
            } else {
                " ".to_string()
            };
            items.push(
                div()
                    .id(("sortopt", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .mx_1()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(t.text))
                    .hover(|s| s.bg(rgb(t.selected)))
                    .child(div().flex_none().w(px(12.0)).text_color(rgb(t.accent)).child(marker))
                    .child(k.label().to_string())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.sort_menu = None;
                        this.set_sort(pane, k, cx);
                    }))
                    .into_any_element(),
            );
        }

        // Separator + "Group by Kind" toggle (sections in the List view).
        let grouped = prefs().group_by_kind;
        items.push(div().mx_2().my_1().h(px(1.0)).bg(rgb(t.border)).into_any_element());
        items.push(
            div()
                .id("sortopt-group")
                .flex()
                .items_center()
                .gap_2()
                .mx_1()
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(t.text))
                .hover(|s| s.bg(rgb(t.selected)))
                .child(
                    div()
                        .flex_none()
                        .w(px(12.0))
                        .text_color(rgb(t.accent))
                        .child(if grouped { "✓" } else { " " }),
                )
                .child("Group by Kind")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.sort_menu = None;
                    this.toggle_group_by_kind(cx);
                }))
                .into_any_element(),
        );

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.sort_menu = None;
                cx.notify();
            }))
            .child(
                anchored()
                    .position(point(px(x), px(y)))
                    .snap_to_window()
                    .child(
                        div()
                            .min_w(px(180.0))
                            .py_1()
                            .bg(rgb(t.surface))
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(t.border_strong))
                            .shadow_lg()
                            .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                            .children(items),
                    ),
            )
    }

    /// The "Move to Trash" confirmation modal.
    fn render_confirm_delete(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let (_, paths) = self.confirm_delete.as_ref().expect("only when open");
        let permanent = self.delete_permanent;
        let what = if paths.len() == 1 { format!("“{}”", path_label(&paths[0])) } else { format!("{} items", paths.len()) };
        let msg = if permanent {
            format!("Delete {what} immediately?")
        } else {
            format!("Move {what} to the Trash?")
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.confirm_delete = None;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(360.0))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                    .child(div().text_color(rgb(t.text)).child(msg))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child(if permanent {
                                "This can’t be undone — they won’t go to the Trash."
                            } else {
                                "They can be recovered from the Trash."
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("del-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(t.text))
                                    .bg(rgb(t.hover))
                                    .hover(|s| s.bg(rgb(t.selected)))
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_delete = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("del-confirm")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(0xffffff))
                                    .bg(rgb(0xd9544f))
                                    .hover(|s| s.bg(rgb(0xc6433e)))
                                    .child(if permanent { "Delete" } else { "Move to Trash" })
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.perform_delete(cx);
                                    })),
                            ),
                    ),
            )
    }

    /// "Trust this server?" — the first connection to a host whose key isn't
    /// in known_hosts. Trusting records it there (like typing "yes" to ssh).
    fn render_host_trust(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let (server, u) = self.host_trust.as_ref().expect("only when open");
        let target = if u.port == 22 { u.name.clone() } else { format!("{}:{}", u.name, u.port) };
        let label = if server.name != u.name { format!("{} ({target})", server.name) } else { target };
        let button = |id: &'static str, text: &'static str, primary: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .when(primary, |d| d.text_color(rgb(0xffffff)).bg(rgb(t.accent)).hover(|s| s.opacity(0.9)))
                .when(!primary, |d| d.text_color(rgb(t.text)).bg(rgb(t.hover)).hover(|s| s.bg(rgb(t.selected))))
                .child(text)
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.host_trust = None;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(440.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                    .child(div().text_color(rgb(t.text)).child(format!("Trust “{label}”?")))
                    .child(
                        div().text_xs().text_color(rgb(t.text_muted)).child(
                            "This is the first connection to this server from this Mac. Check that the \
                             fingerprint below matches the server's (its admin can tell you, or run \
                             ssh-keygen -lf on its host key) before trusting it.",
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(t.bg))
                            .text_xs()
                            .child(div().text_color(rgb(t.text_dim)).child(u.algorithm.clone()))
                            .child(div().font_family("Menlo").text_color(rgb(t.text)).child(u.fingerprint.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("trust-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.host_trust = None;
                                    cx.notify();
                                },
                            )))
                            .child(button("trust-ok", "Trust and Connect", true).on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    if let Some((server, u)) = this.host_trust.take() {
                                        ssh::approve_host(&u);
                                        this.connect_sftp(server, cx);
                                    }
                                },
                            ))),
                    ),
            )
    }

    /// The Finder-style "already exists" dialog of a pending copy/move.
    fn render_paste_conflict(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let pending = self.pending_paste.as_ref().expect("only when open");
        let (_, dest) = pending.asking().expect("open only while asking");
        let folder = dest.parent().map(path_label).unwrap_or_default();
        let msg = format!("An item named “{}” already exists in “{folder}”.", path_label(dest));
        let left = pending.undecided_count();
        let apply_all = pending.apply_to_all;

        let button = |id: &'static str, text: &'static str, primary: bool| {
            let b = div().id(id).px_3().py_1().rounded_md().cursor_pointer().child(text);
            if primary {
                b.text_color(rgb(0xffffff)).bg(rgb(t.accent)).hover(|s| s.opacity(0.85))
            } else {
                b.text_color(rgb(t.text)).bg(rgb(t.hover)).hover(|s| s.bg(rgb(t.selected)))
            }
        };
        let decide = |choice: ConflictChoice| {
            cx.listener(move |this, _: &ClickEvent, _, cx| this.decide_conflict(choice, cx))
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .child(
                div()
                    .w(px(440.0))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .child(div().text_color(rgb(t.text)).child(msg))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child("Replace moves the existing item to the Trash; Undo brings it back."),
                    )
                    .children((left > 1).then(|| {
                        div()
                            .id("conflict-apply-all")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_color(rgb(t.text))
                            .child(
                                div()
                                    .size(px(14.0))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(t.border_strong))
                                    .when(apply_all, |d| d.bg(rgb(t.accent))),
                            )
                            .child(format!("Apply to all ({left} items)"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(p) = this.pending_paste.as_mut() {
                                    p.apply_to_all = !p.apply_to_all;
                                }
                                cx.notify();
                            }))
                    }))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                button("conflict-stop", "Stop", false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_paste(cx))),
                            )
                            .child(button("conflict-skip", "Skip", false).on_click(decide(ConflictChoice::Skip)))
                            .child(button("conflict-keep", "Keep Both", false).on_click(decide(ConflictChoice::KeepBoth)))
                            .child(button("conflict-replace", "Replace", true).on_click(decide(ConflictChoice::Replace))),
                    ),
            )
    }

    // ----- Connect to Server -----

    fn open_server_dialog(&mut self, cx: &mut Context<Self>) {
        // First run: ask how to authenticate over SSH (a permission-style
        // prompt), then open the connect dialog. Afterwards, go straight in.
        if !prefs().ssh_configured {
            self.ssh_ask = true;
        } else {
            let mut form = ServerForm::default();
            form.mode = if prefs().ssh_use_system {
                ServerMode::Quick
            } else {
                ServerMode::Credentials
            };
            self.server_dialog = Some(form);
        }
        cx.notify();
    }

    /// Answer the first-run SSH prompt, remember the default, and open the
    /// connect dialog on the matching tab.
    fn choose_ssh_mode(&mut self, use_system: bool, cx: &mut Context<Self>) {
        let mut np = prefs();
        np.ssh_use_system = use_system;
        np.ssh_configured = true;
        apply_prefs(np, cx);
        self.ssh_ask = false;
        let mut form = ServerForm::default();
        form.mode = if use_system {
            ServerMode::Quick
        } else {
            ServerMode::Credentials
        };
        self.server_dialog = Some(form);
        cx.notify();
    }

    /// Submit whichever connect tab is active.
    fn submit_server_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.server_dialog.clone() else {
            return;
        };
        match form.mode {
            ServerMode::Quick => self.connect_to_server(&form.addr, cx),
            ServerMode::Credentials => self.submit_credentials(cx),
        }
    }

    /// Save an SFTP server from the Credentials tab (password → Keychain) and
    /// connect to it.
    fn submit_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.server_dialog.clone() else {
            return;
        };
        let host = form.host.trim().to_string();
        if host.is_empty() {
            return;
        }
        let name = if form.name.trim().is_empty() {
            host.clone()
        } else {
            form.name.trim().to_string()
        };
        let server = SftpServer {
            name,
            host,
            user: form.user.trim().to_string(),
            port: form.port.trim().parse().unwrap_or(0),
            key: String::new(),
            use_password: true,
            auto_reopen: form.auto_reopen,
        };
        // Only overwrite the Keychain when a password was entered (editing an
        // existing server without retyping keeps the stored one).
        if !form.password.is_empty() {
            keychain_set_password(&server, &form.password);
        }
        let mut list = sftp_servers();
        // When editing, drop the original entry (its target may have changed).
        if let Some(old) = &form.editing {
            if *old != server.display() {
                if let Some(prev) = list.iter().find(|s| &s.display() == old).cloned() {
                    keychain_delete_password(&prev);
                }
            }
            list.retain(|s| &s.display() != old);
        }
        if let Some(existing) = list.iter_mut().find(|s| s.display() == server.display()) {
            *existing = server.clone();
        } else {
            list.push(server.clone());
        }
        apply_sftp_servers(list, cx);
        self.server_dialog = None;
        self.connect_sftp(server, cx);
    }

    /// Open the connect dialog pre-filled to edit an existing server.
    fn edit_server(&mut self, server: &SftpServer, cx: &mut Context<Self>) {
        self.sidebar_menu = None;
        self.server_dialog = Some(ServerForm::editing_server(server));
        cx.notify();
    }

    /// Hand a server URL off to macOS (`open smb://…`), which shows the native
    /// auth prompt and mounts the share under /Volumes. Records it in history.
    /// `sftp://[user@]host[:port]` instead saves an SFTP server and connects to
    /// it in-app (browsing over SSH, no mount).
    fn connect_to_server(&mut self, raw: &str, cx: &mut Context<Self>) {
        let mut url = raw.trim().to_string();
        if url.is_empty() {
            return;
        }
        // sftp:// / ssh:// → an in-app SFTP server (saved + connected).
        if let Some(rest) = url
            .strip_prefix("sftp://")
            .or_else(|| url.strip_prefix("ssh://"))
        {
            if let Some(mut server) = parse_sftp_url(rest) {
                // Carry the dialog's "reconnect on launch" toggle onto the server.
                server.auto_reopen =
                    self.server_dialog.as_ref().map(|f| f.auto_reopen).unwrap_or(false);
                let mut list = sftp_servers();
                if let Some(existing) = list.iter_mut().find(|s| s.display() == server.display()) {
                    existing.auto_reopen = server.auto_reopen;
                } else {
                    list.push(server.clone());
                }
                apply_sftp_servers(list, cx);
                self.server_dialog = None;
                self.connect_sftp(server, cx);
                return;
            }
        }
        // Default to SMB when no scheme is given.
        if !url.contains("://") {
            url = format!("smb://{url}");
        }
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("webdav://") {
            // WebDAV: `open` would hand an http(s) URL to the browser, so ask
            // macOS to mount it the way Finder's Connect to Server does (it
            // shows its own sign-in prompt). The URL goes in argv, never into
            // the script text.
            let mount = url.replacen("webdav://", "https://", 1);
            let _ = Command::new("osascript")
                .args(["-e", "on run argv", "-e", "mount volume (item 1 of argv)", "-e", "end run"])
                .arg(&mount)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        } else {
            let _ = Command::new("open").arg(&url).spawn();
        }

        // Most-recent-first, de-duplicated, capped.
        self.server_history.retain(|u| u != &url);
        self.server_history.insert(0, url);
        self.server_history.truncate(10);
        write_string_list("servers.txt", &self.server_history);

        self.server_dialog = None;
        cx.notify();
    }

    fn handle_server_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        match ks.key.as_str() {
            "escape" => {
                self.server_dialog = None;
                cx.notify();
            }
            "enter" => self.submit_server_dialog(cx),
            "tab" => {
                if let Some(f) = self.server_dialog.as_mut() {
                    if f.mode == ServerMode::Credentials {
                        f.next_field();
                    }
                }
                cx.notify();
            }
            "backspace" => {
                if let Some(f) = self.server_dialog.as_mut() {
                    f.active_field().pop();
                }
                cx.notify();
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    if let Some(f) = self.server_dialog.as_mut() {
                        let s = t.trim().to_string();
                        f.active_field().push_str(&s);
                    }
                    cx.notify();
                }
            }
            _ => {
                if cmd {
                    return;
                }
                if let Some(ch) = ks.key_char.as_ref() {
                    if !ch.is_empty() && !ch.chars().any(char::is_control) {
                        if let Some(f) = self.server_dialog.as_mut() {
                            f.active_field().push_str(ch);
                        }
                        cx.notify();
                    }
                }
            }
        }
    }

    fn render_server_dialog(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let form = self.server_dialog.clone().unwrap_or_default();
        let mode = form.mode;

        // Mode tabs (Quick Connect | Credentials).
        let mode_tab = |label: &'static str, m: ServerMode| {
            let active = mode == m;
            div()
                .id(label)
                .flex_1()
                .flex()
                .justify_center()
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_color(if active { rgb(t.text) } else { rgb(t.text_muted) })
                .bg(if active { rgb(t.surface) } else { rgba(0x00000000) })
                .hover(|s| s.bg(rgb(t.hover)))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(f) = this.server_dialog.as_mut() {
                        f.mode = m;
                    }
                    cx.notify();
                }))
        };
        let tabs = div()
            .flex()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgb(t.bg))
            .child(mode_tab("Quick Connect", ServerMode::Quick))
            .child(mode_tab("Credentials", ServerMode::Credentials));

        // A labeled input row for the Credentials tab.
        let field_row = |label: &'static str, cf: CredField, value: &str, secret: bool| {
            let focused = mode == ServerMode::Credentials && form.field == cf;
            let empty = value.is_empty();
            let shown = if empty {
                label.to_string()
            } else if secret {
                "\u{2022}".repeat(value.chars().count())
            } else {
                value.to_string()
            };
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(rgb(t.text_muted)).child(label))
                .child(
                    div()
                        .id(label)
                        .flex()
                        .items_center()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(t.bg))
                        .border_1()
                        .border_color(if focused { rgb(t.accent) } else { rgb(t.border) })
                        .text_color(rgb(if empty { t.text_dim } else { t.text }))
                        .cursor_pointer()
                        .child(shown)
                        .when(focused, |d| {
                            d.child(div().w(px(1.5)).h(px(15.0)).ml(px(1.0)).bg(rgb(t.text)))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(f) = this.server_dialog.as_mut() {
                                f.field = cf;
                            }
                            cx.notify();
                        })),
                )
        };

        let body: AnyElement = match mode {
            ServerMode::Quick => {
                let empty = form.addr.is_empty();
                let shown = if empty {
                    "smb://host/share  or  sftp://user@host".to_string()
                } else {
                    form.addr.clone()
                };
                let mut recent = div().flex().flex_col().gap_1();
                if !self.server_history.is_empty() {
                    recent = recent
                        .child(div().text_xs().text_color(rgb(t.text_dim)).child("Recent"));
                    for u in self.server_history.iter().take(5) {
                        let target = u.clone();
                        recent = recent.child(
                            div()
                                .id(SharedString::from(format!("srv-{u}")))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .text_color(rgb(t.text_muted))
                                .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                                .child(u.clone())
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.connect_to_server(&target, cx);
                                })),
                        );
                    }
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_xs().text_color(rgb(t.text_muted)).child(
                        "Address — smb://, afp://, ftp://, https:// (WebDAV), or sftp://user@host to browse over SSH.",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(t.bg))
                            .border_1()
                            .border_color(rgb(t.accent))
                            .text_color(rgb(if empty { t.text_dim } else { t.text }))
                            .child(shown)
                            .child(div().w(px(1.5)).h(px(15.0)).ml(px(1.0)).bg(rgb(t.text))),
                    )
                    .child(recent)
                    .into_any_element()
            }
            ServerMode::Credentials => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(field_row("Name (optional)", CredField::Name, &form.name, false))
                .child(field_row("Host", CredField::Host, &form.host, false))
                .child(field_row("Username", CredField::User, &form.user, false))
                .child(field_row("Port (optional)", CredField::Port, &form.port, false))
                .child(field_row("Password", CredField::Password, &form.password, true))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(t.text_dim))
                        .child("Password is stored in your macOS Keychain — Tab moves between fields."),
                )
                .into_any_element(),
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.server_dialog = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(440.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("Connect to Server"),
                    )
                    .child(tabs)
                    .child(body)
                    .child(
                        // "Reconnect on launch" toggle for this server.
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .id("srv-autoreopen")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(f) = this.server_dialog.as_mut() {
                                    f.auto_reopen = !f.auto_reopen;
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(t.border_strong))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(form.auto_reopen, |s| {
                                        s.bg(rgb(t.accent)).text_color(rgb(0xffffff))
                                    })
                                    .child(if form.auto_reopen { "✓" } else { "" }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(t.text_muted))
                                    .child("Reconnect on launch"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("srv-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(t.text))
                                    .bg(rgb(t.hover))
                                    .hover(|s| s.bg(rgb(t.selected)))
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.server_dialog = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("srv-connect")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(0xffffff))
                                    .bg(rgb(t.accent))
                                    .hover(|s| s.bg(Theme::alpha(t.accent, 0xdd)))
                                    .child("Connect")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.submit_server_dialog(cx);
                                    })),
                            ),
                    ),
            )
    }

    /// First-run SSH prompt: choose how Shuffle authenticates over SSH.
    fn render_ssh_prompt(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let choice =
            |id: &'static str, title: &'static str, desc: &'static str, use_system: bool, primary: bool| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(t.bg))
                    .border_1()
                    .border_color(if primary { rgb(t.accent) } else { rgb(t.border) })
                    .hover(|s| s.border_color(rgb(t.accent)))
                    .child(div().text_color(rgb(t.text)).child(title))
                    .child(div().text_xs().text_color(rgb(t.text_muted)).child(desc))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose_ssh_mode(use_system, cx);
                    }))
            };
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.ssh_ask = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(460.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("Connect over SSH"),
                    )
                    .child(div().text_xs().text_color(rgb(t.text_muted)).child(
                        "How should Shuffle authenticate to SFTP servers? You can change this \
                         anytime in Settings \u{2192} Connections.",
                    ))
                    .child(choice(
                        "ssh-use-system",
                        "Use my ~/.ssh configuration",
                        "Connect with your existing SSH keys, config aliases, and known_hosts. \
                         Nothing is stored in the app. Recommended.",
                        true,
                        true,
                    ))
                    .child(choice(
                        "ssh-credentials",
                        "Enter credentials per server",
                        "Type a username and password for each server; passwords are saved in \
                         your macOS Keychain.",
                        false,
                        false,
                    )),
            )
    }

    /// The "New Group" naming dialog.
    fn render_group_dialog(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let name = self.group_dialog.clone().unwrap_or_default();
        let placeholder = name.is_empty();
        let shown = if placeholder { "Group name".to_string() } else { name.clone() };

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.group_dialog = None;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(360.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border_strong))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                    .child(div().text_color(rgb(t.text)).child("New Group"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(t.bg))
                            .border_1()
                            .border_color(rgb(t.accent))
                            .text_color(rgb(if placeholder { t.text_dim } else { t.text }))
                            .child(shown),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("grp-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(t.text))
                                    .bg(rgb(t.hover))
                                    .hover(|s| s.bg(rgb(t.selected)))
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.group_dialog = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("grp-create")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .text_color(rgb(0xffffff))
                                    .bg(rgb(t.accent))
                                    .hover(|s| s.bg(Theme::alpha(t.accent, 0xdd)))
                                    .child("Create")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        if let Some(name) = this.group_dialog.clone() {
                                            this.create_group(&name, cx);
                                        }
                                    })),
                            ),
                    ),
            )
    }

    /// The sidebar right-click context menu (New Group / Remove / Delete Group).
    fn render_sidebar_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let (x, y, target) = self.sidebar_menu.clone().expect("only when open");
        let groups_on = prefs().groups_enabled;
        let mut items: Vec<AnyElement> = Vec::new();
        match target {
            SidebarTarget::Empty => {
                if groups_on {
                    items.push(
                        ctx_item("New Group", cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.close_sidebar_menu(cx);
                            this.open_group_dialog(cx);
                        }))
                        .into_any_element(),
                    );
                }
            }
            SidebarTarget::Bookmark(p) => {
                if let Some(ix) = self.bookmarks.iter().position(|b| *b == p) {
                    if ix > 0 {
                        items.push(
                            ctx_item("Move Up", cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.close_sidebar_menu(cx);
                                this.move_bookmark(ix, ix - 1, cx);
                            }))
                            .into_any_element(),
                        );
                    }
                    if ix + 1 < self.bookmarks.len() {
                        items.push(
                            ctx_item("Move Down", cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.close_sidebar_menu(cx);
                                this.move_bookmark(ix, ix + 1, cx);
                            }))
                            .into_any_element(),
                        );
                    }
                    if self.bookmarks.len() > 1 {
                        items.push(ctx_separator().into_any_element());
                    }
                }
                items.push(
                    ctx_item("Remove Bookmark", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.remove_bookmark(&p, cx);
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::GroupHeader(idx) => {
                if groups_on {
                    items.push(
                        ctx_item("New Group", cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.close_sidebar_menu(cx);
                            this.open_group_dialog(cx);
                        }))
                        .into_any_element(),
                    );
                    items.push(ctx_separator().into_any_element());
                }
                items.push(
                    ctx_item("Delete Group", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.delete_group(idx, cx);
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::GroupMember(idx, p) => {
                items.push(
                    ctx_item("Remove from Group", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.remove_from_group(idx, &p, cx);
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::Volume(p) => {
                let open = p.clone();
                items.push(
                    ctx_item("Open", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.navigate_to(open.clone(), cx);
                    }))
                    .into_any_element(),
                );
                items.push(ctx_separator().into_any_element());
                items.push(
                    ctx_item("Eject", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.eject_volume(p.clone(), cx);
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::Favorite(fav) => {
                let open = fav.path.clone();
                items.push(
                    ctx_item("Open", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.navigate_to(open.clone(), cx);
                    }))
                    .into_any_element(),
                );
                items.push(ctx_separator().into_any_element());
                items.push(
                    ctx_item("Remove from Favorites", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        set_favorite_hidden(&fav.id, true);
                        cx.notify();
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::Sftp(server) => {
                let s = server.clone();
                items.push(
                    ctx_item("Connect", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.connect_sftp(s.clone(), cx);
                    }))
                    .into_any_element(),
                );
                let s = server.clone();
                items.push(
                    ctx_item("Edit\u{2026}", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.edit_server(&s, cx);
                    }))
                    .into_any_element(),
                );
                let s = server.clone();
                items.push(
                    ctx_item("Remove", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        if s.use_password {
                            keychain_delete_password(&s);
                        }
                        let list: Vec<SftpServer> = sftp_servers()
                            .into_iter()
                            .filter(|x| x.display() != s.display())
                            .collect();
                        apply_sftp_servers(list, cx);
                    }))
                    .into_any_element(),
                );
            }
            SidebarTarget::Tab(pane, tab) => {
                items.push(
                    ctx_item("New Tab", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.new_tab_in(pane, cx);
                    }))
                    .into_any_element(),
                );
                items.push(
                    ctx_item("Duplicate Tab", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.duplicate_tab(pane, tab, cx);
                    }))
                    .into_any_element(),
                );
                items.push(ctx_separator().into_any_element());
                items.push(
                    ctx_item("Close Tab", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.close_tab(pane, tab, cx);
                    }))
                    .into_any_element(),
                );
                // Only offer "Close Other Tabs" when there's more than one.
                if self.pane(pane).tabs.len() > 1 {
                    items.push(
                        ctx_item("Close Other Tabs", cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.close_sidebar_menu(cx);
                            this.close_other_tabs(pane, tab, cx);
                        }))
                        .into_any_element(),
                    );
                }
            }
            SidebarTarget::NavBar(pane) => {
                items.push(
                    ctx_item("New Tab", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        this.new_tab_in(pane, cx);
                    }))
                    .into_any_element(),
                );
                let dir = self.tab(pane).current_dir.clone();
                let is_remote = self.tab(pane).remote.is_some();
                let dc = dir.clone();
                items.push(
                    ctx_item("Copy Path", cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_sidebar_menu(cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            dc.to_string_lossy().into_owned(),
                        ));
                    }))
                    .into_any_element(),
                );
                // Reveal-in-Finder / terminal only make sense for local folders.
                if !is_remote {
                    let dr = dir.clone();
                    items.push(
                        ctx_item("Reveal in Finder", cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.close_sidebar_menu(cx);
                            let _ = Command::new("open").arg(&dr).spawn();
                        }))
                        .into_any_element(),
                    );
                }
            }
        }
        if items.is_empty() {
            items.push(ctx_disabled("No actions").into_any_element());
        }

        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_sidebar_menu(cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| this.close_sidebar_menu(cx)))
            .child(
                anchored().position(point(px(x), px(y))).snap_to_window().child(
                    div()
                        .min_w(px(180.0))
                        .py_1()
                        .bg(menu_style().bg_rgba())
                        .text_color(rgb(menu_style().text))
                        .text_size(px(menu_style().font_px))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme().border_strong))
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
                        .children(items),
                ),
            )
    }

    /// (Re)build the ~/ fuzzy index on a background thread, then swap it in.
    /// The previous index keeps serving searches until the new one lands.
    fn build_index(&mut self, cx: &mut Context<Self>) {
        if self.index_building {
            return;
        }
        self.index_building = true;
        self.index_dirty = false;
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let index = cx
                .background_spawn(async move { FileIndex::build(home_dir(), folder_access()) })
                .await;
            this.update(cx, |this, cx| {
                this.index = Some(Arc::new(index));
                this.index_building = false;
                this.index_built = Some(Instant::now());
                this.index_build_time = started.elapsed();
                // Re-run a live query against the fresh index — unless the
                // user is already arrowing through the current results.
                if this.palette_open
                    && !this.query.trim().is_empty()
                    && this.selected == 0
                    && this.palette_actions.is_none()
                {
                    this.refresh_palette(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The user opened `dir`: the first time for a protected folder (see
    /// `folder_access`), index it now that macOS has asked about it.
    fn note_folder_opened(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if !folder_opened(dir) {
            return;
        }
        if self.index_building {
            self.index_dirty = true; // picked up when the palette next opens
        } else {
            self.build_index(cx);
        }
    }

    /// Rebuild the index in the background if it has gone stale: older than
    /// `INDEX_MAX_AGE`, or `INDEX_DIRTY_AGE` after an in-app file operation —
    /// both stretched for slow walks (big cloud drives) so the rebuild never
    /// runs more than a small fraction of the time. Called when the palette
    /// opens, so nothing re-walks the disk while nobody is searching.
    fn refresh_index_if_stale(&mut self, cx: &mut Context<Self>) {
        let Some(built) = self.index_built else {
            return; // the first build is still running
        };
        let max_age = if self.index_dirty {
            INDEX_DIRTY_AGE.max(self.index_build_time * 2)
        } else {
            INDEX_MAX_AGE.max(self.index_build_time * 10)
        };
        if built.elapsed() >= max_age {
            self.build_index(cx);
        }
    }

    /// Quietly ask GitHub for the latest published release and, if it's newer
    /// than this build (and the user hasn't dismissed that exact version),
    /// surface the update banner. Best-effort: any failure (offline, timeout,
    /// unparseable) just leaves the banner hidden. Never blocks the UI.
    fn check_for_update(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Some(tag) = cx.background_spawn(async move { fetch_latest_tag() }).await else {
                return;
            };
            // Only surface real upgrades over the running build.
            if parse_version(&tag) <= parse_version(env!("CARGO_PKG_VERSION")) {
                return;
            }
            // Respect a prior "dismiss" of this exact version so we don't nag.
            if config_string("update_skip.txt").as_deref() == Some(tag.as_str()) {
                return;
            }
            this.update(cx, |this, cx| {
                this.update = Some(UpdateStatus::Available(tag));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hide the update banner and remember the dismissed version so it doesn't
    /// come back on the next launch (until a still-newer release appears).
    fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        if let Some(UpdateStatus::Available(ver)) = self.update.take() {
            write_config_string("update_skip.txt", &ver);
        }
        cx.notify();
    }

    /// Download the newest release, verify it's genuinely ours (notarized +
    /// signed by our Team ID), then swap the running bundle and relaunch. Kicked
    /// off by the banner's "Update" button. All network/disk work is off-thread;
    /// the actual replace happens in a tiny helper that waits for us to quit.
    fn start_self_update(&mut self, cx: &mut Context<Self>) {
        let ver = match &self.update {
            Some(UpdateStatus::Available(v)) => v.clone(),
            _ => return,
        };
        let bundle = current_app_bundle();
        self.update = Some(UpdateStatus::Downloading(ver));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_spawn(async move {
                    let bundle = bundle.ok_or_else(|| "couldn't locate the app bundle".to_string())?;
                    let ready = download_and_verify_update()?;
                    Ok::<_, String>((bundle, ready))
                })
                .await;
            match prepared {
                Ok((bundle, ready)) => {
                    if let Err(e) = launch_swap_and_relaunch(&bundle, &ready) {
                        ready.detach(); // unmount the dmg we couldn't hand off
                        this.update(cx, |this, cx| {
                            this.update = Some(UpdateStatus::Failed(e));
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                    // Helper is armed and waiting for us to exit; quit so it can
                    // replace the bundle and relaunch the new version.
                    let _ = cx.update(|cx| cx.quit());
                }
                Err(e) => {
                    this.update(cx, |this, cx| {
                        this.update = Some(UpdateStatus::Failed(e));
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// The slim update bar shown under the titlebar (available / downloading /
    /// failed). Returns `None` when there's nothing to show.
    fn render_update_banner(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let status = self.update.clone()?;
        let t = theme();
        let bar = div()
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_1p5()
            .bg(rgb(t.accent))
            .text_color(rgb(0xffffff))
            .text_xs();

        let bar = match status {
            UpdateStatus::Available(ver) => bar
                .child(div().child("↑").text_sm())
                .child(div().flex_1().child(format!(
                    "Shuffle {ver} is available (you have v{}).",
                    env!("CARGO_PKG_VERSION")
                )))
                .child(
                    div()
                        .id("update-install")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgba(0xffffff33))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(0xffffff55)))
                        .child("Update")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.start_self_update(cx)),
                        ),
                )
                .child(
                    div()
                        .id("update-dismiss")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(0xffffff33)))
                        .child("✕")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.dismiss_update(cx)),
                        ),
                ),
            UpdateStatus::Downloading(ver) => bar.child(div().child("↓").text_sm()).child(
                div()
                    .flex_1()
                    .child(format!("Downloading Shuffle {ver}… the app will relaunch itself.")),
            ),
            UpdateStatus::Failed(reason) => bar
                .child(div().child("⚠").text_sm())
                .child(div().flex_1().child(format!("Update failed: {reason}.")))
                .child(
                    div()
                        .id("update-manual")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgba(0xffffff33))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(0xffffff55)))
                        .child("Download manually")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let _ = Command::new("open").arg(DMG_URL).spawn();
                                this.update = None;
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .id("update-dismiss-failed")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(0xffffff33)))
                        .child("✕")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.update = None;
                                cx.notify();
                            }),
                        ),
                ),
        };
        Some(bar.into_any_element())
    }

    /// Current scrolled distance from the top, in pixels.
    fn current_scrolled(&self, pane: usize) -> f32 {
        let state = self.tab(pane).scroll_handle.0.borrow();
        (-(lu(state.base_handle.offset().y))).max(0.0)
    }

    fn begin_scroll_drag(&mut self, pane: usize, y: f32) {
        self.scroll_drag = Some(ScrollDrag {
            pane,
            start_y: y,
            start_scrolled: self.current_scrolled(pane),
        });
    }

    fn update_scroll_drag(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.scroll_drag else {
            return;
        };
        if drag.pane >= self.panes.len() {
            return;
        }
        let state = self.tab(drag.pane).scroll_handle.0.borrow();
        let base = &state.base_handle;
        let viewport = lu(base.bounds().size.height);
        let max = lu(base.max_offset().height);
        if viewport <= 1.0 || max <= 1.0 {
            return;
        }
        let content = viewport + max;
        let thumb_h = (viewport * viewport / content).clamp(28.0, viewport);
        let travel = (viewport - thumb_h).max(1.0);
        // Thumb moves `delta` px; scale that to content-scroll distance.
        let delta = y - drag.start_y;
        let new_scrolled = (drag.start_scrolled + delta * (max / travel)).clamp(0.0, max);
        let x = base.offset().x;
        base.set_offset(point(x, px(-new_scrolled)));
        drop(state);
        cx.notify();
    }

    fn end_scroll_drag(&mut self, cx: &mut Context<Self>) {
        // Releasing the thumb counts as the last scroll: starts the fade timer.
        if let Some(drag) = self.scroll_drag.take() {
            if drag.pane < self.panes.len() {
                self.mark_scrolled(drag.pane, cx);
            }
        }
    }

    // ----- command palette (Cmd+P) -----

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = !self.palette_open;
        if self.palette_open {
            self.query.clear();
            self.query_cursor = 0;
            self.query_anchor = None;
            self.palette_hist_pos = None;
            self.selected = 0;
            self.refresh_palette(cx);
            self.refresh_index_if_stale(cx);
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// Search (⌘F): open the palette, or close it when it's already open.
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.close_palette(cx);
        } else {
            self.toggle_palette(window, cx);
        }
    }

    fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_actions = None;
        cx.notify();
    }

    /// Open the command palette pre-targeted at `path`: a single selected item
    /// for that folder with the ⌘K actions dropdown already open (Copy path,
    /// Reveal in Finder, Open in new tab, …). Reached by clicking the
    /// breadcrumb's current-location crumb, which previously just re-navigated
    /// to where you already were. Typing still searches as usual.
    fn open_palette_for_path(
        &mut self,
        pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_pane = pane;
        self.palette_open = true;
        self.query.clear();
        self.query_cursor = 0;
        self.query_anchor = None;
        self.palette_hist_pos = None;
        self.selected = 0;
        self.search_gen = self.search_gen.wrapping_add(1); // drop in-flight results
        self.palette_scroll.set_offset(point(px(0.0), px(0.0)));
        self.palette_items = vec![PaletteItem {
            title: path_label(&path),
            subtitle: path.to_string_lossy().into_owned(),
            action: Action::Open(path, true),
            is_dir: true,
            title_hl: Vec::new(),
            subtitle_hl: Vec::new(),
        }];
        self.palette_actions = Some(0); // land straight on the actions list
        window.focus(&self.focus);
        cx.notify();
    }

    /// Default items shown when the query is empty: the available commands.
    fn default_commands(&self) -> Vec<PaletteItem> {
        vec![PaletteItem {
            title: "Copy current directory".to_string(),
            subtitle: self.active_tab().current_dir.to_string_lossy().into_owned(),
            action: Action::CopyDir,
            is_dir: true,
            title_hl: Vec::new(),
            subtitle_hl: Vec::new(),
        }]
    }

    /// Recompute the palette contents for the current query. Path-like queries
    /// resolve synchronously; name queries kick off a debounced async search.
    fn refresh_palette(&mut self, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let gen = self.search_gen;
        self.selected = 0;
        self.palette_actions = None;
        self.palette_scroll.set_offset(point(px(0.0), px(0.0)));
        let q = self.query.trim().to_string();

        if q.is_empty() {
            self.palette_items = self.default_commands();
            cx.notify();
            return;
        }

        // Path mode: browse a directory live. Split the query into a base dir
        // and a partial name; list the base's entries, ranked (typo-tolerant)
        // by how well they match the partial.
        if q.starts_with('/') || q.starts_with('~') {
            let (base, partial) = split_path_query(&q);
            if !base.is_dir() {
                self.palette_items = vec![PaletteItem {
                    title: "Path not found".to_string(),
                    subtitle: base.to_string_lossy().into_owned(),
                    action: Action::None,
                    is_dir: false,
                    title_hl: Vec::new(),
                    subtitle_hl: Vec::new(),
                }];
                cx.notify();
                return;
            }

            let mut scored: Vec<(i32, String, bool)> = list_dir_names(&base)
                .into_iter()
                .map(|(name, is_dir)| {
                    let score = if partial.is_empty() {
                        0
                    } else {
                        match_score(&partial, &name)
                    };
                    (score, name, is_dir)
                })
                .collect();

            if partial.is_empty() {
                // Directories first, then alphabetical.
                scored.sort_by(|a, b| {
                    b.2.cmp(&a.2)
                        .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                });
            } else {
                // Best match first; ties → dirs first, then alphabetical.
                scored.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                });
            }

            self.palette_items = scored
                .into_iter()
                .take(50)
                .map(|(_, name, is_dir)| {
                    let path = base.join(&name);
                    let subtitle = path.to_string_lossy().into_owned();
                    PaletteItem {
                        title: name,
                        subtitle,
                        action: Action::Open(path, is_dir),
                        is_dir,
                        title_hl: Vec::new(),
                        subtitle_hl: Vec::new(),
                    }
                })
                .collect();
            cx.notify();
            return;
        }

        // Operator-driven search: content:/kind:/ext:/size:/date: run a
        // dedicated global search (Spotlight for content, the index otherwise)
        // instead of the plain fuzzy name lookup below.
        let fq = FilterQuery::parse(&q);
        if fq.content.is_some() || fq.has_local_filters() {
            self.palette_items = Vec::new();
            self.selected = 0;
            cx.notify();
            let index = self.index.clone();
            let home = home_dir();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                if !this.update(cx, |this, _| this.search_gen == gen).unwrap_or(false) {
                    return;
                }
                let results = cx
                    .background_spawn(async move {
                        palette_operator_search(&fq, index.as_deref(), &home)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if this.search_gen != gen {
                        return;
                    }
                    this.palette_items = results;
                    this.selected = 0;
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }

        // Search from the very first character (the in-memory index is fast
        // enough). Empty queries were already handled above.

        // Built-in commands (e.g. Settings) show instantly, ahead of the
        // async file results, so typing "settings" surfaces it immediately.
        self.palette_items = command_matches(&q);
        self.selected = 0;
        cx.notify();
        let index = self.index.clone();
        let frecency = self.visits.frecency(&home_dir());
        cx.spawn(async move |this, cx| {
            // Debounce: bail if a newer keystroke superseded us.
            cx.background_executor()
                .timer(Duration::from_millis(40))
                .await;
            let current = this.update(cx, |this, _| this.search_gen == gen).unwrap_or(false);
            if !current {
                return;
            }
            // In-memory index (fast, true fuzzy) once built; Spotlight until then.
            let qs = q.clone();
            let hits = match index {
                Some(idx) => {
                    cx.background_spawn(async move { idx.search(&qs, 40, &frecency) })
                        .await
                }
                None => cx.background_spawn(async move { search_filesystem(&qs) }).await,
            };
            this.update(cx, |this, cx| {
                if this.search_gen != gen {
                    return;
                }
                let mut items = command_matches(&q);
                items.extend(hits.into_iter().map(|hit| PaletteItem {
                    title: hit.name,
                    subtitle: hit.path.to_string_lossy().into_owned(),
                    action: Action::Open(hit.path, hit.is_dir),
                    is_dir: hit.is_dir,
                    title_hl: hit.title_hl,
                    subtitle_hl: hit.subtitle_hl,
                }));
                this.palette_items = items;
                this.selected = 0;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn move_selection(&mut self, delta: i64, cx: &mut Context<Self>) {
        let n = self.palette_items.len();
        if n == 0 {
            return;
        }
        let next = (self.selected as i64 + delta).clamp(0, n as i64 - 1);
        self.selected = next as usize;
        // Keep the highlighted row in view as you arrow through a long list.
        self.palette_scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    /// Read-only scroll indicator for the palette results list.
    fn palette_scrollbar_thumb(&self) -> Option<AnyElement> {
        static_scrollbar_thumb(&self.palette_scroll)
    }

    fn activate_selection(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.palette_items.get(self.selected) else {
            return;
        };
        let action = item.action.clone();
        self.record_palette_history();
        match action {
            Action::Open(path, is_dir) => {
                self.close_palette(cx);
                if is_dir {
                    self.navigate_to(path, cx);
                } else {
                    // Enter opens the file itself (Spotlight-style); ⌘K offers
                    // "Show in enclosing folder" for the old navigate behavior.
                    let _ = Command::new("open").arg(&path).spawn();
                }
            }
            Action::CopyDir => {
                let text = self.active_tab().current_dir.to_string_lossy().into_owned();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.close_palette(cx);
            }
            Action::OpenSettings => {
                self.close_palette(cx);
                if prefs().settings_in_tab {
                    self.open_settings_tab(cx);
                } else {
                    open_settings_window(cx);
                }
            }
            Action::None => {}
        }
    }

    /// Whether the palette's selected item is a file (not a folder or command).
    fn palette_selection_is_file(&self) -> bool {
        matches!(self.palette_items.get(self.selected).map(|i| &i.action), Some(Action::Open(_, false)))
    }

    /// Whether the palette's query is a file search that can be listed in a
    /// results tab (not empty, not a /path or ~/path browse).
    fn palette_can_list_results(&self) -> bool {
        let q = self.query.trim();
        !q.is_empty() && !q.starts_with('/') && !q.starts_with('~')
    }

    /// Show every hit of the palette's search in a new results tab in the
    /// active pane (⇧↩), like a Commander's search window.
    fn open_search_results(&mut self, cx: &mut Context<Self>) {
        if !self.palette_can_list_results() {
            return;
        }
        self.record_palette_history();
        let query = self.query.trim().to_string();
        self.close_palette(cx);
        let pane = self.active_pane;
        let mut tab = Tab::new(PathBuf::from("/"));
        tab.search = Some(query);
        let p = self.pane_mut(pane);
        p.tabs.push(tab);
        p.active = p.tabs.len() - 1;
        self.reload_pane(pane, cx);
    }

    /// The ⌘K actions available for the palette's selected item, with labels.
    fn palette_action_list(&self) -> Vec<(PaletteAction, &'static str)> {
        match self.palette_items.get(self.selected).map(|i| &i.action) {
            Some(Action::Open(_, true)) => vec![
                (PaletteAction::Open, "Open folder"),
                (PaletteAction::OpenNewTab, "Open in new tab"),
                (PaletteAction::RevealFinder, "Reveal in Finder"),
                (PaletteAction::CopyPath, "Copy path"),
            ],
            Some(Action::Open(_, false)) => vec![
                (PaletteAction::Open, "Open file"),
                (PaletteAction::RevealShuffle, "Show in enclosing folder"),
                (PaletteAction::OpenNewTab, "Open folder in new tab"),
                (PaletteAction::RevealFinder, "Reveal in Finder"),
                (PaletteAction::CopyPath, "Copy path"),
            ],
            _ => Vec::new(),
        }
    }

    /// Run one of the ⌘K actions on the palette's selected item.
    fn run_palette_action(&mut self, act: PaletteAction, cx: &mut Context<Self>) {
        let Some(item) = self.palette_items.get(self.selected) else {
            return;
        };
        let Action::Open(path, is_dir) = item.action.clone() else {
            return;
        };
        self.record_palette_history();
        let parent = || path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
        match act {
            PaletteAction::Open => {
                self.close_palette(cx);
                if is_dir {
                    self.navigate_to(path, cx);
                } else {
                    let _ = Command::new("open").arg(&path).spawn();
                }
            }
            PaletteAction::RevealShuffle => {
                self.close_palette(cx);
                self.navigate_to(parent(), cx);
                let pane = self.active_pane;
                self.reveal_in_pane(pane, path, cx);
            }
            PaletteAction::OpenNewTab => {
                self.close_palette(cx);
                let pane = self.active_pane;
                self.new_tab_in(pane, cx);
                let dir = if is_dir { path.clone() } else { parent() };
                self.navigate_in(pane, dir, cx);
                if !is_dir {
                    self.reveal_in_pane(pane, path, cx);
                }
            }
            PaletteAction::RevealFinder => {
                let _ = Command::new("open").arg("-R").arg(&path).spawn();
                self.close_palette(cx);
            }
            PaletteAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    path.to_string_lossy().into_owned(),
                ));
                self.close_palette(cx);
            }
        }
    }

    /// Where ⌘V lands: the focused column's folder in Column view, else the
    /// pane's folder.
    fn paste_destination(&self, pane: usize) -> PathBuf {
        let tab = self.tab(pane);
        if tab.view == ViewMode::Columns && tab.col_active > 0 {
            if let Some(d) = tab.col_chain.get(tab.col_active - 1) {
                return d.clone();
            }
        }
        tab.current_dir.clone()
    }

    /// Extend the selection from the pivot to `delta` rows away (⇧-arrows,
    /// ⇧Home/End, ⇧PgUp/PgDn) in List/Icons/Gallery.
    fn extend_selection(&mut self, pane: usize, delta: i32, cx: &mut Context<Self>) {
        let paths = self.display_paths(pane);
        if paths.is_empty() {
            return;
        }
        let cur = self.tab(pane).anchor.as_ref().and_then(|a| paths.iter().position(|p| p == a));
        let pivot = match &self.kb_pivot {
            Some((p, item)) if *p == pane => paths.iter().position(|x| x == item),
            _ => None,
        }
        .or(cur)
        .unwrap_or(0);
        self.kb_pivot = Some((pane, paths[pivot].clone()));
        let ni = (cur.unwrap_or(pivot) as i32 + delta).clamp(0, paths.len() as i32 - 1) as usize;
        let (lo, hi) = (pivot.min(ni), pivot.max(ni));
        let target = paths[ni].clone();
        {
            let tab = self.tab_mut(pane);
            tab.selection = paths[lo..=hi].iter().cloned().collect();
        }
        let offset = usize::from(
            self.tab(pane).find_query.is_none() && prefs().show_parent && self.tab(pane).current_dir.parent().is_some(),
        );
        let item = match self.tab(pane).view {
            ViewMode::Icons => ni / self.icon_cols(pane),
            _ => self.tab(pane).entry_row(ni) + offset,
        };
        self.tab(pane).scroll_handle.scroll_to_item(item, ScrollStrategy::Center);
        self.mark_scrolled(pane, cx);
        self.focus_entry(pane, target, cx);
        // focus_entry set the anchor; keep the range we just built.
        cx.notify();
    }

    /// Rows that fit in a pane's list viewport (for PgUp / PgDn).
    fn page_rows(&self, pane: usize) -> i32 {
        let st = self.tab(pane).scroll_handle.0.borrow();
        let h = lu(st.base_handle.bounds().size.height);
        let per = if self.tab(pane).view == ViewMode::Icons { 108.0 } else { ROW_H };
        let rows = ((h / per).floor() as i32 - 1).max(1);
        if self.tab(pane).view == ViewMode::Icons {
            rows * self.icon_cols(pane) as i32
        } else {
            rows
        }
    }

    // ----- text input (macOS composition: dead keys, accents, IMEs) -----

    /// The text field keystrokes currently type into, if any. While one is
    /// active, characters arrive through `EntityInputHandler` (so macOS can
    /// compose ~ + Space → "~", ´ + e → "é", Japanese input, …) instead of
    /// raw key events.
    fn text_field(&self) -> Option<TextField> {
        if self.ssh_ask || self.server_dialog.is_some() {
            return None;
        }
        if self.group_dialog.is_some() {
            return Some(TextField::Group);
        }
        if self.confirm_delete.is_some() {
            return None;
        }
        if self.shortcut_help.is_some() {
            return Some(TextField::Help);
        }
        if self.batch_rename.is_some() {
            return Some(TextField::Batch);
        }
        if self.info_panel.is_some() {
            return None;
        }
        if self.rename.is_some() {
            return Some(TextField::Rename);
        }
        let p = self.active_pane;
        if self.tab(p).editing_path.is_some() {
            return Some(TextField::Path(p));
        }
        if self.tab(p).find_query.is_some() {
            return Some(TextField::Find(p));
        }
        if self.term_focused && prefs().terminal {
            return Some(TextField::Term);
        }
        if self.context_menu.is_some() {
            return None;
        }
        self.palette_open.then_some(TextField::Palette)
    }

    /// A field's text and cursor (char index).
    fn field_state(&self, f: TextField) -> (String, usize) {
        let end = |s: &str| (s.to_string(), s.chars().count());
        match f {
            TextField::Group => end(self.group_dialog.as_deref().unwrap_or("")),
            TextField::Help => end(self.shortcut_help.as_deref().unwrap_or("")),
            TextField::Batch => self
                .batch_rename
                .as_ref()
                .map(|b| end(if b.field == 0 { &b.a } else { &b.b }))
                .unwrap_or_default(),
            TextField::Term => end(&self.term_input),
            TextField::Rename => self.rename.as_ref().map(|r| (r.text.clone(), r.cursor)).unwrap_or_default(),
            TextField::Path(p) => {
                let t = self.tab(p);
                (t.editing_path.clone().unwrap_or_default(), t.path_cursor)
            }
            TextField::Find(p) => {
                let t = self.tab(p);
                (t.find_query.clone().unwrap_or_default(), t.find_cursor)
            }
            TextField::Palette => (self.query.clone(), self.query_cursor),
        }
    }

    /// Type `s` at the field's cursor (replacing its selection), with the
    /// same side effects as typing it key by key.
    fn field_insert(&mut self, f: TextField, s: &str, cx: &mut Context<Self>) {
        if s.is_empty() || s.chars().any(char::is_control) {
            return;
        }
        match f {
            TextField::Group => {
                if let Some(g) = self.group_dialog.as_mut() {
                    g.push_str(s);
                }
            }
            TextField::Help => {
                if let Some(q) = self.shortcut_help.as_mut() {
                    q.push_str(s);
                }
            }
            TextField::Batch => {
                if let Some(b) = self.batch_rename.as_mut() {
                    b.field_mut().push_str(s);
                }
            }
            TextField::Term => self.term_input.push_str(s),
            TextField::Rename => self.rename_insert(s),
            TextField::Path(p) => self.path_insert(p, s),
            TextField::Find(p) => {
                self.find_insert(p, s);
                self.recompute_find(p);
                self.update_content_search(p, cx);
            }
            TextField::Palette => {
                self.palette_insert(s);
                self.refresh_palette(cx);
            }
        }
        cx.notify();
    }

    /// Delete the `n` chars just before the field's cursor (the composing
    /// text being replaced).
    fn field_delete_before(&mut self, f: TextField, n: usize) {
        if n == 0 {
            return;
        }
        let pop = |s: &mut String| {
            for _ in 0..n {
                s.pop();
            }
        };
        match f {
            TextField::Group => {
                if let Some(g) = self.group_dialog.as_mut() {
                    pop(g);
                }
            }
            TextField::Help => {
                if let Some(q) = self.shortcut_help.as_mut() {
                    pop(q);
                }
            }
            TextField::Batch => {
                if let Some(b) = self.batch_rename.as_mut() {
                    pop(b.field_mut());
                }
            }
            TextField::Term => pop(&mut self.term_input),
            TextField::Rename => {
                if let Some(r) = self.rename.as_mut() {
                    r.anchor = Some(r.cursor.saturating_sub(n));
                }
                self.rename_delete_sel();
            }
            TextField::Path(p) => {
                let t = self.tab_mut(p);
                t.path_anchor = Some(t.path_cursor.saturating_sub(n));
                self.path_delete_sel(p);
            }
            TextField::Find(p) => {
                let t = self.tab_mut(p);
                t.find_anchor = Some(t.find_cursor.saturating_sub(n));
                self.find_delete_sel(p);
            }
            TextField::Palette => {
                self.query_anchor = Some(self.query_cursor.saturating_sub(n));
                self.query_delete_sel();
            }
        }
    }

    /// Chars to remove before inserting: the composing text if any, else the
    /// part of `range` (UTF-16) that ends at the cursor — how press-and-hold
    /// accents replace the letter they decorate.
    fn ime_replaced_chars(&mut self, f: TextField, range: Option<std::ops::Range<usize>>) -> usize {
        if let Some((mf, n)) = self.ime_marked.take() {
            if mf == f {
                return n;
            }
        }
        let Some(r) = range.filter(|r| r.start < r.end) else { return 0 };
        let (text, cursor) = self.field_state(f);
        if r.end != utf16_at(&text, cursor) {
            return 0;
        }
        text.chars().take(cursor).collect::<Vec<_>>().iter().rev().scan(0usize, |acc, c| {
            *acc += c.len_utf16();
            Some(*acc)
        })
        .take_while(|u| *u <= r.end - r.start)
        .count()
    }

    /// What a keyboard action acts on: the selection (sorted), else the
    /// focused item.
    fn action_targets(&self, pane: usize) -> Vec<PathBuf> {
        let tab = self.tab(pane);
        let mut v: Vec<PathBuf> = tab.selection.iter().cloned().collect();
        if v.is_empty() {
            v.extend(tab.anchor.clone());
        }
        v.sort();
        v
    }

    /// Run a bound key action against the active pane.
    fn run_key_action(&mut self, action: KeyAction, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let anchor = self.tab(pane).anchor.clone();
        match action {
            KeyAction::CommandPalette => self.toggle_palette(window, cx),
            KeyAction::Search => self.toggle_search(window, cx),
            KeyAction::NewTab => self.new_tab_in(pane, cx),
            KeyAction::CloseTab => {
                let a = self.panes[pane].active;
                self.close_tab(pane, a, cx);
            }
            KeyAction::Find => self.open_find(pane, cx),
            KeyAction::SelectAll => {
                let all: HashSet<PathBuf> = self.display_paths(pane).into_iter().collect();
                self.tab_mut(pane).selection = all;
                cx.notify();
            }
            KeyAction::NewFile => self.new_file(pane, window, cx),
            KeyAction::NewFolder => self.new_folder(pane, window, cx),
            KeyAction::Rename => {
                if let Some(p) = anchor {
                    self.begin_rename(pane, p, window, cx);
                }
            }
            KeyAction::CopyPath => {
                if let Some(p) = anchor {
                    cx.write_to_clipboard(ClipboardItem::new_string(p.to_string_lossy().into_owned()));
                }
            }
            KeyAction::Duplicate => {
                if let Some(p) = anchor {
                    self.duplicate_entry(pane, p, cx);
                }
            }
            KeyAction::MakeAlias => {
                if let Some(p) = anchor {
                    self.make_alias(pane, p, cx);
                }
            }
            KeyAction::MakeSymlink => {
                let targets = self.action_targets(pane);
                self.make_symlinks(pane, targets, cx);
            }
            KeyAction::Compress => {
                if let Some(p) = anchor {
                    self.compress_entry(pane, p, cx);
                }
            }
            KeyAction::MoveToTrash => self.request_delete(pane, cx),
            KeyAction::RevealInFinder => {
                if let Some(p) = anchor {
                    let _ = Command::new("open").arg("-R").arg(&p).spawn();
                }
            }
            KeyAction::Open => {
                if let Some(p) = anchor {
                    let is_dir = self.tab(pane).is_folder(&p);
                    self.open_path(pane, p, is_dir, cx);
                }
            }
            KeyAction::SwitchPane => {
                if self.panes.len() > 1 {
                    self.active_pane = (self.active_pane + 1) % self.panes.len();
                    cx.notify();
                }
            }
            KeyAction::FlatView => self.toggle_flat_view(pane, cx),
            KeyAction::Share => {
                let targets = self.action_targets(pane);
                if !targets.is_empty() && self.tab(pane).remote.is_none() {
                    let m = window.mouse_position();
                    if let Some(view) = ns_view_ptr(window) {
                        show_share_picker(view, (lu(m.x), lu(m.y)), &targets);
                    }
                }
            }
            KeyAction::GetInfo => {
                let targets = self.action_targets(pane);
                if let Some(p) = targets.first() {
                    self.open_get_info(p.clone(), cx);
                }
            }
            KeyAction::BatchRename => {
                let targets = self.action_targets(pane);
                if !targets.is_empty() && self.tab(pane).remote.is_none() {
                    self.open_batch_rename(pane, targets, window, cx);
                }
            }
            KeyAction::Undo => self.undo_last(cx),
            KeyAction::Redo => self.redo_last(cx),
            KeyAction::ToggleHidden => {
                let mut np = prefs();
                np.show_hidden = !np.show_hidden;
                let shown = np.show_hidden;
                apply_prefs(np, cx);
                self.refresh_all_panes(cx);
                self.set_notice(if shown { "Showing hidden files" } else { "Hiding hidden files" }.into(), cx);
            }
            KeyAction::CopyFiles | KeyAction::CutFiles => {
                let targets = self.action_targets(pane);
                if let (Some(remote), false) = (self.tab(pane).remote.clone(), targets.is_empty()) {
                    if action == KeyAction::CutFiles {
                        self.set_notice("Cut works on the Mac only — copy, paste, then delete".into(), cx);
                        return;
                    }
                    // Phone paths mean nothing to Finder: Shuffle keeps them, and
                    // the emptied clipboard lets a later Finder copy take over.
                    copy_files_to_pasteboard(&[]);
                    self.clipboard_cut = None;
                    let n = targets.len();
                    self.remote_copied = Some(RemoteItems { remote, paths: targets });
                    self.set_notice(format!("Copied {} — paste in a Mac folder", items_label(n)), cx);
                } else if !targets.is_empty() && self.tab(pane).remote.is_none() {
                    self.remote_copied = None;
                    copy_files_to_pasteboard(&targets);
                    let cut = action == KeyAction::CutFiles;
                    let n = targets.len();
                    self.clipboard_cut = cut.then_some(targets);
                    let verb = if cut { "Cut" } else { "Copied" };
                    self.set_notice(format!("{verb} {}{}", items_label(n), if cut { " — paste to move" } else { "" }), cx);
                }
            }
            KeyAction::PasteFiles | KeyAction::PasteMove => {
                if self.tab(pane).search.is_some() {
                    self.set_notice(SEARCH_NOT_A_FOLDER.into(), cx);
                    return;
                }
                let dest = self.paste_destination(pane);
                let into_remote = self.tab(pane).remote.is_some();
                let srcs = match paste_source(into_remote, pasteboard_file_paths(), self.remote_copied.as_ref()) {
                    PasteSource::Mac(srcs) => srcs,
                    PasteSource::Upload(srcs) => return self.upload_to_remote(pane, dest, srcs, cx),
                    PasteSource::Download(remote, paths) => return self.download_remote_into(remote, paths, dest, cx),
                    PasteSource::RemoteToRemote => {
                        return self.set_notice("Paste these in a Mac folder — not from one phone or server to another".into(), cx);
                    }
                    PasteSource::Nothing => return self.set_notice("Nothing to paste".into(), cx),
                };
                // A paste after ⌘X (same items still on the pasteboard), or
                // ⌥⌘V, moves; otherwise it copies.
                let was_cut = self.clipboard_cut.as_ref().is_some_and(|c| {
                    let mut a = c.clone();
                    let mut b = srcs.clone();
                    a.sort();
                    b.sort();
                    a == b
                });
                if action == KeyAction::PasteMove || was_cut {
                    self.clipboard_cut = None;
                    self.move_items(dest, srcs, cx);
                } else {
                    self.copy_items(dest, srcs, cx);
                }
            }
            KeyAction::GoParent => self.go_parent(pane, cx),
            KeyAction::OpenNewTab => {
                if let Some(p) = anchor.filter(|p| p.is_dir()) {
                    self.new_tab_in(pane, cx);
                    self.navigate_in(pane, p, cx);
                }
            }
            KeyAction::Back => self.go_back(pane, cx),
            KeyAction::Forward => self.go_forward(pane, cx),
            KeyAction::DeletePermanently => {
                let targets = self.action_targets(pane);
                if !targets.is_empty() && self.tab(pane).remote.is_none() {
                    self.confirm_delete = Some((pane, targets));
                    self.delete_permanent = true;
                    cx.notify();
                }
            }
            KeyAction::ViewList => self.set_view(pane, ViewMode::List, cx),
            KeyAction::ViewIcons => self.set_view(pane, ViewMode::Icons, cx),
            KeyAction::ViewColumns => self.set_view(pane, ViewMode::Columns, cx),
            KeyAction::ViewGallery => self.set_view(pane, ViewMode::Gallery, cx),
            KeyAction::GoTo => self.begin_path_edit(pane, window, cx),
            KeyAction::GoHome => self.navigate_in(pane, home_dir(), cx),
            KeyAction::GoDesktop => self.navigate_in(pane, home_dir().join("Desktop"), cx),
            KeyAction::GoDownloads => self.navigate_in(pane, home_dir().join("Downloads"), cx),
            KeyAction::GoDocuments => self.navigate_in(pane, home_dir().join("Documents"), cx),
            KeyAction::GoApplications => self.navigate_in(pane, PathBuf::from("/Applications"), cx),
            KeyAction::NextTab | KeyAction::PrevTab => {
                let n = self.panes[pane].tabs.len();
                if n > 1 {
                    let a = self.panes[pane].active;
                    let next = if action == KeyAction::NextTab { (a + 1) % n } else { (a + n - 1) % n };
                    self.select_tab(pane, next, cx);
                }
            }
            KeyAction::QuickLook => self.quick_look(pane),
            KeyAction::ShortcutHelp => {
                self.shortcut_help = Some(String::new());
                cx.notify();
            }
            KeyAction::PreviewScrollUp => self.scroll_preview(false, cx),
            KeyAction::PreviewScrollDown => self.scroll_preview(true, cx),
            KeyAction::PreviewZoomIn => self.zoom_pdf(1, cx),
            KeyAction::PreviewZoomOut => self.zoom_pdf(-1, cx),
            KeyAction::PreviewZoomReset => self.zoom_pdf(0, cx),
            KeyAction::UiZoomIn => step_ui_scale(1, cx),
            KeyAction::UiZoomOut => step_ui_scale(-1, cx),
            KeyAction::UiZoomReset => step_ui_scale(0, cx),
            KeyAction::Refresh => {
                let dir = self.tab(pane).current_dir.clone();
                if self.tab(pane).remote.is_none() && cloud_kind(&dir).is_some() && cloudctl_path().is_some() {
                    self.cloud_sync(pane, dir, cx);
                } else {
                    self.refresh_pane(pane, cx);
                }
            }
            // Palette editing actions run inside the palette handler, not here.
            KeyAction::PaletteCursorStart
            | KeyAction::PaletteCursorEnd
            | KeyAction::PaletteSelectAll
            | KeyAction::PaletteDeleteToStart
            | KeyAction::PaletteHistoryPrev
            | KeyAction::PaletteHistoryNext => {}
        }
    }

    /// Top-level key handling: Cmd+P toggles; while open, drive the palette.
    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        let key = ks.key.as_str();

        // A Settings tab has no files to act on: only tab / window shortcuts
        // apply there (Settings' own fields stop the keys they consume).
        if self.active_tab().settings && !self.palette_open {
            if let Some(action) = keymap().action_for(&canon_keystroke(ks)) {
                if matches!(
                    action,
                    KeyAction::CloseTab
                        | KeyAction::NewTab
                        | KeyAction::NextTab
                        | KeyAction::PrevTab
                        | KeyAction::SwitchPane
                        | KeyAction::CommandPalette
                        | KeyAction::Search
                        | KeyAction::ShortcutHelp
                ) {
                    self.run_key_action(action, window, cx);
                }
            }
            return;
        }

        // The first-run SSH prompt: Escape dismisses; clicks pick a mode.
        if self.ssh_ask {
            if key == "escape" {
                self.ssh_ask = false;
                cx.notify();
            }
            return;
        }
        // The Connect-to-Server dialog captures all typing while open.
        if self.server_dialog.is_some() {
            self.handle_server_key(ev, cx);
            return;
        }

        // The New Group dialog captures all typing while open.
        if self.group_dialog.is_some() {
            self.handle_group_key(ev, cx);
            return;
        }

        // The replace dialog captures Enter (Replace) / Esc (Stop).
        if self.pending_paste.is_some() {
            match key {
                "enter" => self.decide_conflict(ConflictChoice::Replace, cx),
                "escape" => self.stop_paste(cx),
                _ => {}
            }
            return;
        }

        // The delete-confirmation dialog captures Enter (confirm) / Esc (cancel).
        if self.confirm_delete.is_some() {
            match key {
                "enter" => self.perform_delete(cx),
                "escape" => {
                    self.confirm_delete = None;
                    cx.notify();
                }
                _ => {}
            }
            return;
        }

        // The F1 shortcut reference: typing filters it; F1 / Esc close it.
        if let Some(q) = self.shortcut_help.as_mut() {
            match key {
                "escape" | "f1" => self.shortcut_help = None,
                "backspace" => {
                    q.pop();
                }
                // Typed characters arrive via the text input handler.
                _ => {}
            }
            cx.notify();
            return;
        }
        // The batch-rename dialog captures typing while open.
        if self.batch_rename.is_some() {
            self.handle_batch_key(ev, cx);
            return;
        }
        // Get Info: Esc / Enter / ⌘I close it; other keys are swallowed.
        if self.info_panel.is_some() {
            if matches!(key, "escape" | "enter") || (cmd && key == "i") {
                self.info_panel = None;
                cx.notify();
            }
            return;
        }

        // While an inline rename is active, keys feed the rename field.
        if self.rename.is_some() {
            self.handle_rename_key(ev, cx);
            return;
        }

        // While editing the path bar, keys feed the text field.
        if self.active_tab().editing_path.is_some() {
            self.handle_path_edit_key(ev, cx);
            return;
        }

        // While the in-directory find bar is open, keys feed the filter.
        if self.active_tab().find_query.is_some() {
            self.handle_find_key(ev, cx);
            return;
        }

        // While the terminal input is focused, keys feed it (except Cmd+P, which
        // still opens the palette).
        if self.term_focused && prefs().terminal && !(cmd && key == "p") {
            self.handle_term_key(ev, cx);
            return;
        }

        // An open context menu is modal: arrows navigate, → / ← open and close
        // flyouts, Enter invokes, Esc closes — and every other key is swallowed
        // so keybindings can't fire underneath it.
        if self.context_menu.is_some() {
            self.menu_key(key, window, cx);
            return;
        }

        // Dispatch a configured keybinding. When the palette is open only its
        // own toggle acts, so typed characters still reach the query.
        let kc = canon_keystroke(ks);
        if let Some(action) = keymap().action_for(&kc) {
            // Palette editing actions are handled inside the palette block only.
            if !action.is_palette() && (!self.palette_open || matches!(action, KeyAction::CommandPalette | KeyAction::Search)) {
                self.run_key_action(action, window, cx);
                return;
            }
        }
        if !self.palette_open {
            // Arrow keys move the selection within the active pane.
            if !cmd {
                let pane = self.active_pane;
                let shift = ks.modifiers.shift;
                let delta = match key {
                    "up" => Some((0, -1)),
                    "down" => Some((0, 1)),
                    "left" => Some((-1, 0)),
                    "right" => Some((1, 0)),
                    _ => None,
                };
                // Keyboard navigation takes over from the mouse: Enter should act
                // on the row the arrows reached, not one the pointer rests on.
                // (Hover is re-armed the next time the pointer enters a row.)
                if delta.is_some() || matches!(key, "home" | "end" | "pageup" | "pagedown") {
                    self.hovered = None;
                }
                let view = self.tab(pane).view;
                let linear = view != ViewMode::Columns;
                // ⇧-arrows extend the selection (List / Icons / Gallery).
                if let (true, true, Some((dx, dy))) = (shift, linear, delta) {
                    let step = if view == ViewMode::Icons { dx + dy * self.icon_cols(pane) as i32 } else { dy };
                    if step != 0 {
                        self.extend_selection(pane, step, cx);
                    }
                    return;
                }
                if let Some((dx, dy)) = delta {
                    self.kb_pivot = None;
                    self.arrow_move(pane, dx, dy, cx);
                    return;
                }
                // Home / End / PgUp / PgDn (⇧ extends), like Strata.
                if linear && matches!(key, "home" | "end" | "pageup" | "pagedown") {
                    let n = self.display_paths(pane).len() as i32;
                    let page = self.page_rows(pane);
                    let step = match key {
                        "home" => -n,
                        "end" => n,
                        "pageup" => -page,
                        _ => page,
                    };
                    if shift {
                        self.extend_selection(pane, step, cx);
                    } else {
                        self.kb_pivot = None;
                        self.arrow_grid(pane, step, cx);
                    }
                    return;
                }
                // ⌫ goes up to the enclosing folder (trash is ⌘⌫).
                if key == "backspace" && !shift {
                    self.run_key_action(KeyAction::GoParent, window, cx);
                    return;
                }
                // Esc clears the selection.
                if key == "escape" {
                    let tab = self.tab_mut(pane);
                    if !tab.selection.is_empty() {
                        tab.selection.clear();
                        self.kb_pivot = None;
                        cx.notify();
                    }
                    return;
                }
                // Type-to-filter: a printable key opens the folder filter
                // with that character (Strata-style). Space is never captured.
                if !ks.modifiers.control && !ks.modifiers.alt && key != "space" {
                    if let Some(ch) = ks.key_char.as_ref().filter(|c| {
                        c.chars().count() == 1 && c.chars().all(|c| !c.is_control() && !c.is_whitespace())
                    }) {
                        let ch = ch.clone();
                        self.open_find(pane, cx);
                        let tab = self.tab_mut(pane);
                        if let Some(q) = tab.find_query.as_mut() {
                            q.push_str(&ch);
                            tab.find_cursor = q.chars().count();
                        }
                        self.recompute_find(pane);
                        cx.notify();
                        return;
                    }
                }
                // Space shows / hides the preview pane (Strata-style);
                // ⇧Space is system Quick Look.
                if key == "space" {
                    if ks.modifiers.shift {
                        self.quick_look(pane);
                    } else {
                        self.toggle_preview(cx);
                    }
                    return;
                }
            }
            // Enter renames the item under the mouse first (point-and-rename),
            // else the focused one (Finder-style; not rebindable). The hover
            // target must still live in that pane's current folder — a stale
            // hover from before a navigation must never rename off-screen.
            if !cmd && key == "enter" && prefs().enter_opens {
                // Opens the keyboard selection (never the item under the mouse).
                self.run_key_action(KeyAction::Open, window, cx);
            } else if !cmd && key == "enter" {
                let hovered = self.hovered.clone().filter(|(hp, p)| {
                    *hp < self.panes.len()
                        && p.parent() == Some(self.tab(*hp).current_dir.as_path())
                        && p.exists()
                });
                if let Some((hpane, p)) = hovered {
                    self.begin_rename(hpane, p, window, cx);
                } else {
                    let pane = self.active_pane;
                    if let Some(sel) = self.tab(pane).anchor.clone() {
                        self.begin_rename(pane, sel, window, cx);
                    }
                }
            }
            // Forward-delete (fn-⌫) still asks to move the selection to Trash.
            if !cmd && key == "delete" {
                self.request_delete(self.active_pane, cx);
            }
            return;
        }

        // Rebindable palette editing actions (resolved against the keymap so
        // they can be changed in Settings › Keybinds). History actions apply
        // only when the palette-history setting is on.
        let km = keymap();
        let end = self.query.chars().count();
        if km.get(KeyAction::PaletteCursorStart) == Some(kc.as_str()) {
            self.query_cursor = 0;
            self.query_anchor = None;
            cx.notify();
            return;
        }
        if km.get(KeyAction::PaletteCursorEnd) == Some(kc.as_str()) {
            self.query_cursor = end;
            self.query_anchor = None;
            cx.notify();
            return;
        }
        if km.get(KeyAction::PaletteSelectAll) == Some(kc.as_str()) {
            if self.query.is_empty() {
                self.query_anchor = None;
            } else {
                self.query_anchor = Some(0);
                self.query_cursor = end;
            }
            cx.notify();
            return;
        }
        if km.get(KeyAction::PaletteDeleteToStart) == Some(kc.as_str()) {
            self.palette_kill_before();
            self.refresh_palette(cx);
            return;
        }
        if prefs().palette_history {
            if km.get(KeyAction::PaletteHistoryPrev) == Some(kc.as_str()) {
                self.palette_history_prev(cx);
                return;
            }
            if km.get(KeyAction::PaletteHistoryNext) == Some(kc.as_str()) {
                self.palette_history_next(cx);
                return;
            }
        }

        // ⌘K toggles the actions panel for the selected file/folder.
        if cmd && key == "k" {
            if self.palette_actions.is_some() {
                self.palette_actions = None;
            } else if !self.palette_action_list().is_empty() {
                self.palette_actions = Some(0);
            }
            cx.notify();
            return;
        }
        // While the actions panel is open, arrows/Enter drive it; anything
        // else closes it and falls through to normal palette handling.
        if let Some(sel) = self.palette_actions {
            let acts = self.palette_action_list();
            let handled = match key {
                "escape" => {
                    self.palette_actions = None;
                    true
                }
                "up" => {
                    self.palette_actions = Some(sel.saturating_sub(1));
                    true
                }
                "down" => {
                    self.palette_actions =
                        Some((sel + 1).min(acts.len().saturating_sub(1)));
                    true
                }
                "enter" => {
                    self.palette_actions = None;
                    if let Some(&(act, _)) = acts.get(sel) {
                        self.run_palette_action(act, cx);
                    }
                    true
                }
                _ => {
                    self.palette_actions = None;
                    false
                }
            };
            cx.notify();
            if handled {
                return;
            }
        }

        match key {
            "escape" => self.close_palette(cx),
            // ⌘↩ on a file goes to its folder instead of opening it (on a
            // folder it goes in, like ↩).
            "enter" if cmd && self.palette_selection_is_file() => {
                self.run_palette_action(PaletteAction::RevealShuffle, cx);
            }
            "enter" if ks.modifiers.shift => self.open_search_results(cx),
            "enter" => self.activate_selection(cx),
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            // Left/Right move the text cursor. Option jumps by word; Shift
            // extends the selection (Option+Shift selects a word at a time).
            "left" => self.palette_move_h(true, ks.modifiers.alt, ks.modifiers.shift, cx),
            "right" => self.palette_move_h(false, ks.modifiers.alt, ks.modifiers.shift, cx),
            "backspace" => {
                self.palette_backspace();
                self.refresh_palette(cx);
            }
            "v" if cmd => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.palette_insert(text.trim());
                    self.refresh_palette(cx);
                }
            }
            _ => {
                if cmd {
                    return; // ignore other Cmd-combos
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    // ----- palette text editing (cursor-aware) -----

    /// Byte offset of char index `i` in the query (or its end).
    fn query_byte(&self, i: usize) -> usize {
        self.query
            .char_indices()
            .nth(i)
            .map(|(b, _)| b)
            .unwrap_or(self.query.len())
    }

    /// The current selection as a sorted `(start, end)` char range, if any.
    fn query_sel(&self) -> Option<(usize, usize)> {
        match self.query_anchor {
            Some(a) if a != self.query_cursor => {
                Some((a.min(self.query_cursor), a.max(self.query_cursor)))
            }
            _ => None,
        }
    }

    /// Delete the selected range (if any), leaving the cursor at its start.
    /// Returns true when a selection was removed. Always clears the anchor.
    fn query_delete_sel(&mut self) -> bool {
        if let Some((lo, hi)) = self.query_sel() {
            let (bl, bh) = (self.query_byte(lo), self.query_byte(hi));
            self.query.replace_range(bl..bh, "");
            self.query_cursor = lo;
            self.query_anchor = None;
            true
        } else {
            self.query_anchor = None;
            false
        }
    }

    /// New cursor char index one step (or one word) left/right of the cursor.
    fn query_h_target(&self, left: bool, word: bool) -> usize {
        let end = self.query.chars().count();
        match (left, word) {
            (true, true) => prev_word_boundary(&self.query, self.query_cursor),
            (true, false) => self.query_cursor.saturating_sub(1),
            (false, true) => next_word_boundary(&self.query, self.query_cursor),
            (false, false) => (self.query_cursor + 1).min(end),
        }
    }

    /// Move (or extend) the palette text cursor. `word` jumps by word,
    /// `select` extends the selection instead of collapsing it.
    fn palette_move_h(&mut self, left: bool, word: bool, select: bool, cx: &mut Context<Self>) {
        if select {
            if self.query_anchor.is_none() {
                self.query_anchor = Some(self.query_cursor);
            }
            self.query_cursor = self.query_h_target(left, word);
            if self.query_anchor == Some(self.query_cursor) {
                self.query_anchor = None;
            }
        } else if let Some((lo, hi)) = self.query_sel() {
            // Plain arrow collapses a selection: char-move to the edge, word-move
            // continues past it.
            self.query_cursor = if word {
                self.query_h_target(left, word)
            } else if left {
                lo
            } else {
                hi
            };
            self.query_anchor = None;
        } else {
            self.query_cursor = self.query_h_target(left, word);
            self.query_anchor = None;
        }
        cx.notify();
    }

    /// Insert `s` at the cursor (replacing the selection first, if any).
    fn palette_insert(&mut self, s: &str) {
        self.query_delete_sel();
        let b = self.query_byte(self.query_cursor);
        self.query.insert_str(b, s);
        self.query_cursor += s.chars().count();
        self.palette_hist_pos = None;
    }

    /// Delete the char before the cursor (or the whole selection).
    fn palette_backspace(&mut self) {
        if self.query_delete_sel() {
            return;
        }
        if self.query_cursor == 0 {
            return;
        }
        let start = self.query_byte(self.query_cursor - 1);
        let end = self.query_byte(self.query_cursor);
        self.query.replace_range(start..end, "");
        self.query_cursor -= 1;
    }

    /// Ctrl+U: delete everything before the cursor, keeping what's after.
    fn palette_kill_before(&mut self) {
        let b = self.query_byte(self.query_cursor);
        self.query.replace_range(0..b, "");
        self.query_cursor = 0;
        self.query_anchor = None;
    }

    /// Up in history mode: step to the previous (older) query.
    fn palette_history_prev(&mut self, cx: &mut Context<Self>) {
        if self.palette_hist.is_empty() {
            return;
        }
        let pos = match self.palette_hist_pos {
            None => self.palette_hist.len() - 1,
            Some(0) => 0,
            Some(p) => p - 1,
        };
        self.palette_hist_pos = Some(pos);
        self.query = self.palette_hist[pos].clone();
        self.query_cursor = self.query.chars().count();
        self.query_anchor = None;
        self.refresh_palette(cx);
    }

    /// Down in history mode: step to the next (newer) query, past the newest
    /// returns to an empty live query.
    fn palette_history_next(&mut self, cx: &mut Context<Self>) {
        match self.palette_hist_pos {
            None => {}
            Some(p) if p + 1 >= self.palette_hist.len() => {
                self.palette_hist_pos = None;
                self.query.clear();
                self.query_cursor = 0;
                self.query_anchor = None;
                self.refresh_palette(cx);
            }
            Some(p) => {
                let np = p + 1;
                self.palette_hist_pos = Some(np);
                self.query = self.palette_hist[np].clone();
                self.query_cursor = self.query.chars().count();
                self.query_anchor = None;
                self.refresh_palette(cx);
            }
        }
    }

    /// Record a submitted query into the palette history (when enabled).
    fn record_palette_history(&mut self) {
        if !prefs().palette_history {
            return;
        }
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.palette_hist.retain(|h| h != &q);
        self.palette_hist.push(q);
        let overflow = self.palette_hist.len().saturating_sub(50);
        if overflow > 0 {
            self.palette_hist.drain(0..overflow);
        }
        write_string_list("palette_history.txt", &self.palette_hist);
    }

    fn render_palette(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        // Fit the list to its content, capped — so there's no empty gray space
        // below a short result set, and it scrolls once it's long.
        let visible = self.palette_items.len().min(PALETTE_MAX_ROWS);
        let list_h = visible as f32 * PALETTE_ROW_H;

        let rows: Vec<AnyElement> = self
            .palette_items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let selected = i == self.selected;
                // Commands get a glyph (gear for Settings); files/dirs get real
                // Finder icons.
                let icon: AnyElement = if matches!(item.action, Action::OpenSettings) {
                    div().text_color(rgb(t.text_muted)).child("⚙").into_any_element()
                } else {
                    let dir_like = item.is_dir || matches!(item.action, Action::CopyDir);
                    icon_element(Path::new(&item.subtitle), dir_like)
                };
                let base = div()
                    .id(("pal", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(PALETTE_ROW_H))
                    .cursor_pointer();
                let base = if selected {
                    base.bg(rgb(t.selected))
                } else {
                    base.hover(|s| s.bg(rgb(t.hover)))
                };
                base.child(div().flex_none().w(px(18.0)).flex().justify_center().child(icon))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(t.text))
                                    .child(highlighted_text(&item.title, &item.title_hl, t.accent)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(t.text_muted))
                                    .child(highlighted_text(
                                        &item.subtitle,
                                        &item.subtitle_hl,
                                        t.accent,
                                    )),
                            ),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.selected = i;
                        this.activate_selection(cx);
                    }))
                    .into_any_element()
            })
            .collect();

        // Input line: query with a caret, or a dim placeholder. A selection
        // (whole via Cmd+A, or a word range via Option+Shift+Arrow) is drawn as
        // a highlighted span between the unselected head and tail.
        let input = if self.query.is_empty() {
            div()
                .text_color(rgb(t.text_dim))
                .child("Type a path, or a file/folder name…")
        } else if let Some((lo, hi)) = self.query_sel() {
            let (bl, bh) = (self.query_byte(lo), self.query_byte(hi));
            div()
                .flex()
                .text_color(rgb(t.text))
                .child(div().child(self.query[..bl].to_string()))
                .child(
                    div()
                        .bg(Theme::alpha(t.accent, 0x66))
                        .rounded_sm()
                        .child(self.query[bl..bh].to_string()),
                )
                .child(div().child(self.query[bh..].to_string()))
        } else {
            // Insert a caret bar at the cursor position.
            let cursor = self.query_cursor.min(self.query.chars().count());
            let b = self.query_byte(cursor);
            let (before, after) = self.query.split_at(b);
            div()
                .text_color(rgb(t.text))
                .child(format!("{before}\u{2502}{after}"))
        };

        // What Enter would do to the current selection (footer hint).
        let enter_label = match self.palette_items.get(self.selected).map(|i| &i.action) {
            Some(Action::Open(_, true)) => "Open folder",
            Some(Action::Open(_, false)) => "Open file",
            Some(_) => "Run",
            None => "Open",
        };
        let has_actions = !self.palette_action_list().is_empty();

        let panel = div()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            // Opacity is user-configurable (Settings → Appearance); default is
            // nearly opaque so the palette doesn't read as a confusing overlay.
            .bg(Theme::alpha(t.surface, palette_alpha()))
            .rounded_lg()
            .border_1()
            .border_color(rgb(t.border_strong))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(t.border_strong))
                    .child(div().flex_none().text_color(rgb(t.accent)).child("›"))
                    .child(input),
            )
            // Scrollable, height-capped results with a scroll indicator.
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("palette-results")
                            .h(px(list_h))
                            .overflow_y_scroll()
                            .track_scroll(&self.palette_scroll)
                            .on_scroll_wheel(cx.listener(|_, _: &ScrollWheelEvent, _, cx| {
                                cx.notify()
                            }))
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .children(self.palette_scrollbar_thumb()),
            )
            // Footer: what you can do with the selection.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(t.border_strong))
                    .text_xs()
                    .text_color(rgb(t.text_dim))
                    .child(palette_hint("↩", enter_label))
                    .when(self.palette_selection_is_file(), |f| f.child(palette_hint("⌘↩", "Show in folder")))
                    .when(self.palette_can_list_results(), |f| f.child(palette_hint("⇧↩", "All results")))
                    .when(has_actions, |f| f.child(palette_hint("⌘K", "Actions")))
                    .child(palette_hint("↑↓", "Navigate"))
                    .child(palette_hint("esc", "Close"))
                    // Index status, right-aligned: file results may be
                    // Spotlight-backed (still indexing) or incomplete.
                    .children(
                        match self.index.as_deref() {
                            None => Some("Indexing…"),
                            Some(idx) if idx.partial => Some("Partial index"),
                            _ => None,
                        }
                        .map(|note| div().ml_auto().child(note)),
                    ),
            );

        // Wrapper: positions the palette and hosts the ⌘K dropdown OUTSIDE the
        // panel's overflow_hidden, so the menu is never clipped.
        let mut wrap = div().relative().mt(px(90.0)).w(px(680.0)).child(panel);

        // The ⌘K actions panel: drops down from the palette's bottom-right
        // corner (there's always window space below — the palette hugs the top).
        if let Some(sel) = self.palette_actions {
            let acts = self.palette_action_list();
            if !acts.is_empty() {
                let sel = sel.min(acts.len() - 1);
                wrap = wrap.child(
                    div()
                        .absolute()
                        .top(relative(1.0))
                        .right(px(10.0))
                        .mt(px(6.0))
                        .w(px(240.0))
                        .flex()
                        .flex_col()
                        .py_1()
                        .bg(Theme::alpha(t.surface, 0xf7))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(t.border_strong))
                        .shadow_lg()
                        .children(acts.into_iter().enumerate().map(|(i, (act, label))| {
                            let selected = i == sel;
                            div()
                                .id(("pal-act", i))
                                .px_3()
                                .py_1()
                                .cursor_pointer()
                                .text_color(rgb(t.text))
                                .when(selected, |s| s.bg(rgb(t.selected)))
                                .when(!selected, |s| s.hover(|s| s.bg(rgb(t.hover))))
                                .child(label)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.palette_actions = None;
                                    this.run_palette_action(act, cx);
                                }))
                                .into_any_element()
                        })),
                );
            }
        }

        // Backdrop covering the window, with the panel near the top.
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .justify_center()
            // Align to top so the panel hugs its content height instead of
            // stretching to fill the whole window.
            .items_start()
            .bg(rgba(0x00000033))
            // Block scroll/click from reaching the file list behind the palette.
            .occlude()
            .child(wrap)
    }

    /// A floating, draggable scrollbar thumb sized/positioned from the list's
    /// scroll state. Returns `None` when the content fits (or isn't measured yet).
    fn scrollbar_thumb(&self, pane: usize, cx: &Context<Self>) -> Option<AnyElement> {
        let state = self.tab(pane).scroll_handle.0.borrow();
        let base = &state.base_handle;
        let viewport = lu(base.bounds().size.height);
        let max = lu(base.max_offset().height);
        if viewport <= 1.0 || max <= 1.0 {
            return None;
        }
        let scrolled = (-(lu(base.offset().y))).clamp(0.0, max);
        let content = viewport + max;
        let min_thumb = 28.0_f32;
        let thumb_h = (viewport * viewport / content).clamp(min_thumb, viewport);
        let thumb_top = (viewport - thumb_h) * (scrolled / max);

        // macOS-style overlay bar: solid while scrolling or dragging, fades out
        // shortly after the last scroll, and disappears entirely once faded.
        let dragging = self.scroll_drag.is_some_and(|d| d.pane == pane);
        let tab = self.tab(pane);
        let idle = tab.last_scroll.elapsed().as_secs_f32();
        if !dragging && idle > SCROLLBAR_LINGER + SCROLLBAR_FADE {
            return None;
        }
        // Derive the thumb from the theme's text color so it stays visible on
        // light themes (a hardcoded white thumb vanished on light backgrounds).
        let color = if dragging {
            Theme::alpha(theme().text, 0x66)
        } else {
            Theme::alpha(theme().text, 0x33)
        };

        let thumb = div()
            .id(("scrollbar-thumb", pane))
            .absolute()
            .top(px(thumb_top))
            .right(px(2.0))
            .w(px(8.0))
            .h(px(thumb_h))
            .rounded_full()
            .bg(color)
            .cursor(CursorStyle::PointingHand)
            .hover(|s| s.bg(Theme::alpha(theme().text, 0x55)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.begin_scroll_drag(pane, lu(ev.position.y));
                    cx.notify();
                }),
            );

        if dragging || idle < SCROLLBAR_LINGER {
            Some(thumb.into_any_element())
        } else {
            // Idle: ease the thumb's opacity out. The epoch keys the animation
            // so each scroll burst restarts the fade from opaque.
            Some(
                thumb
                    .with_animation(
                        SharedString::from(format!("sb-fade-{pane}-{}", tab.scroll_epoch)),
                        Animation::new(Duration::from_millis((SCROLLBAR_FADE * 1000.0) as u64))
                            .with_easing(ease_out_quint()),
                        move |el, t| el.opacity(1.0 - t),
                    )
                    .into_any_element(),
            )
        }
    }

    /// Start a header drag. Widths start from what's on screen (the fitted
    /// layout), so a squeezed column doesn't jump to its preference. Name's
    /// edge moves the boundary with the next visible column instead.
    fn begin_resize(&mut self, pane: usize, col: Column, x: f32) {
        let f = self.fitted_widths(pane);
        let order = [Column::Kind, Column::Date, Column::Size];
        // The next column to the right of `col`.
        let next = |after: Column| order.into_iter().skip_while(|c| *c != after).nth(1);
        let resize = match col {
            // Name has no width of its own (it fills): its edge shrinks/grows
            // the next column instead.
            Column::Name => Resize { pane, col: Column::Kind, start_x: x, start_w: f.get(Column::Kind), sign: -1.0, partner: None },
            c => Resize {
                pane,
                col: c,
                start_x: x,
                start_w: f.get(c),
                sign: 1.0,
                // The last column's edge is the pane edge: widen it leftward.
                partner: next(c).map(|n| (n, f.get(n))),
            },
        };
        let last = resize.col == Column::Size || (resize.partner.is_none() && col != Column::Name);
        self.resize = Some(if last && col != Column::Name { Resize { sign: -1.0, ..resize } } else { resize });
    }

    fn update_resize(&mut self, x: f32, cx: &mut Context<Self>) {
        if let Some(resize) = self.resize {
            if resize.pane >= self.panes.len() {
                return;
            }
            let dx = x - resize.start_x;
            let widths = &mut self.panes[resize.pane].widths;
            widths.set(resize.col, resize.start_w + resize.sign * dx);
            if let Some((p, w)) = resize.partner {
                widths.set(p, w - dx);
            }
            cx.notify();
        }
    }

    /// The List-view column widths as laid out in this pane right now.
    fn fitted_widths(&self, pane: usize) -> ColumnWidths {
        let vw = lu(self.tab(pane).h_scroll.bounds().size.width);
        // Rows are padded px_3 on both sides.
        self.pane(pane).widths.fit(vw - 24.0)
    }

    fn end_resize(&mut self) {
        self.resize = None;
    }

    /// Load `dir` as a pane's current directory: re-read contents, update the
    /// breadcrumb's deepest-tail, record it as most-recent, and persist. Does
    /// NOT touch back/forward history (callers manage that).
    fn load_dir_in(&mut self, pane: usize, dir: PathBuf, cx: &mut Context<Self>) {
        self.rename = None;
        clear_column_cache();
        {
            let tab = self.tab_mut(pane);
            // Keep the grayed-out forward tail in the breadcrumb when moving to an
            // ancestor of where we were; otherwise the tail resets to here.
            let keep = tab.deepest.as_ref().is_some_and(|d| d.starts_with(&dir));
            if !keep {
                tab.deepest = Some(dir.clone());
            }
            tab.current_dir = dir.clone();
            tab.editing_path = None;
            tab.find_query = None;
            tab.find_results.clear();
            tab.content_hits = None;
            tab.content_for = None;
            tab.selection.clear();
            tab.anchor = None;
            tab.pending_reveal = None;
            tab.col_chain.clear();
            tab.col_active = 0;
            tab.search = None;
            tab.flat = false;
        }
        // Recents / last-dir are for local browsing only — a remote path would
        // be treated as a (missing) local folder on next launch.
        if self.tab(pane).remote.is_none() {
            save_last_dir(&dir);
            self.visits.record(&dir); // palette frecency
            self.recents.retain(|p| p != &dir);
            self.recents.insert(0, dir);
            self.recents.truncate(RECENTS_CAP);
            write_path_list("recents.txt", &self.recents);
        }

        // Fast first paint + background metadata fill.
        self.reload_pane(pane, cx);
    }

    /// Navigate a pane into `dir` if it is a directory. New navigation truncates
    /// any forward history, then appends `dir` as the new tip.
    fn navigate_in(&mut self, pane: usize, dir: PathBuf, cx: &mut Context<Self>) {
        if dir == self.tab(pane).current_dir {
            return;
        }
        // Local dirs are validated with a stat; remote dirs come from a listing
        // (we can't stat them locally), so trust the caller.
        if self.tab(pane).remote.is_none() && !dir.is_dir() {
            return;
        }
        self.active_pane = pane;
        let tab = self.tab_mut(pane);
        tab.history.truncate(tab.hist_pos + 1);
        tab.history.push(dir.clone());
        tab.hist_pos = tab.history.len() - 1;
        self.load_dir_in(pane, dir, cx);
    }

    /// Navigate the active pane (used by the palette).
    fn navigate_to(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        // `dir` is a Mac folder (sidebar, toolbar, palette): a phone or server
        // tab would look for it on the remote, so it becomes a Mac tab instead.
        if self.tab(pane).remote.is_some() {
            if dir.is_dir() {
                self.tab_mut(pane).leave_remote(dir);
                self.remote_error = None;
                self.reload_pane(pane, cx);
            }
            return;
        }
        self.navigate_in(pane, dir, cx);
    }

    /// Watch the trackpad for two-finger swipes over `pane`: left goes up a
    /// folder, right goes back down into the subfolder we came up from (if
    /// any). A list scrolled sideways keeps the swipe for itself until it is
    /// back at its left edge.
    fn track_swipe(&mut self, pane: usize, ev: &ScrollWheelEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = ev.delta.pixel_delta(window.line_height());
        let Some(swipe) = self.swipe.feed(ev.touch_phase, f32::from(delta.x), f32::from(delta.y)) else {
            return;
        };
        if f32::from(self.tab(pane).h_scroll.offset().x) < 0.0 {
            return;
        }
        self.active_pane = pane;
        match swipe {
            Swipe::Left => self.go_parent(pane, cx),
            Swipe::Right if self.tab(pane).came_up_from().is_some() => self.go_back(pane, cx),
            Swipe::Right => {}
        }
    }

    /// Go up to the parent folder, with the folder we came from selected.
    fn go_parent(&mut self, pane: usize, cx: &mut Context<Self>) {
        if let Some(parent) = self.tab(pane).current_dir.parent().map(Path::to_path_buf) {
            let from = self.tab(pane).current_dir.clone();
            self.navigate_in(pane, parent, cx);
            self.reveal_in_pane(pane, from, cx);
        }
    }

    /// Go to the previous directory in a pane's history (the back arrow).
    fn go_back(&mut self, pane: usize, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let tab = self.tab_mut(pane);
        if tab.hist_pos == 0 {
            return;
        }
        tab.hist_pos -= 1;
        let dir = tab.history[tab.hist_pos].clone();
        self.load_dir_in(pane, dir, cx);
    }

    /// Go to the next directory in a pane's history (the forward arrow).
    fn go_forward(&mut self, pane: usize, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let tab = self.tab_mut(pane);
        if tab.hist_pos + 1 >= tab.history.len() {
            return;
        }
        tab.hist_pos += 1;
        let dir = tab.history[tab.hist_pos].clone();
        self.load_dir_in(pane, dir, cx);
    }

    /// Enter path-edit mode for a pane: the bar becomes an editable text field.
    fn begin_path_edit(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let text = self.tab(pane).current_dir.display().to_string();
        let end = text.chars().count();
        let tab = self.tab_mut(pane);
        tab.editing_path = Some(text);
        tab.path_cursor = end;
        tab.path_anchor = None;
        window.focus(&self.focus);
        cx.notify();
    }

    /// The path editor's selection as a sorted `(start, end)` char range.
    fn path_sel(&self, pane: usize) -> Option<(usize, usize)> {
        let tab = self.tab(pane);
        match tab.path_anchor {
            Some(a) if a != tab.path_cursor => {
                Some((a.min(tab.path_cursor), a.max(tab.path_cursor)))
            }
            _ => None,
        }
    }

    /// Delete the path editor's selected range (if any), placing the cursor at
    /// its start. Returns true when something was removed. Clears the anchor.
    fn path_delete_sel(&mut self, pane: usize) -> bool {
        if let Some((lo, hi)) = self.path_sel(pane) {
            let tab = self.tab_mut(pane);
            if let Some(s) = tab.editing_path.as_mut() {
                let (bl, bh) = (char_byte(s, lo), char_byte(s, hi));
                s.replace_range(bl..bh, "");
            }
            tab.path_cursor = lo;
            tab.path_anchor = None;
            true
        } else {
            self.tab_mut(pane).path_anchor = None;
            false
        }
    }

    /// Insert `s` at the path cursor, replacing any selection first.
    fn path_insert(&mut self, pane: usize, s: &str) {
        self.path_delete_sel(pane);
        let tab = self.tab_mut(pane);
        if let Some(buf) = tab.editing_path.as_mut() {
            let b = char_byte(buf, tab.path_cursor);
            buf.insert_str(b, s);
            tab.path_cursor += s.chars().count();
        }
    }

    /// Move (or extend) the path text cursor. `word` jumps by word, `select`
    /// extends the selection (Option+Shift selects a word at a time).
    fn path_move_h(&mut self, pane: usize, left: bool, word: bool, select: bool) {
        let tab = self.tab(pane);
        let Some(s) = tab.editing_path.clone() else {
            return;
        };
        let end = s.chars().count();
        let cursor = tab.path_cursor.min(end);
        let target = match (left, word) {
            (true, true) => prev_word_boundary(&s, cursor),
            (true, false) => cursor.saturating_sub(1),
            (false, true) => next_word_boundary(&s, cursor),
            (false, false) => (cursor + 1).min(end),
        };
        let sel = self.path_sel(pane);
        let tab = self.tab_mut(pane);
        if select {
            if tab.path_anchor.is_none() {
                tab.path_anchor = Some(cursor);
            }
            tab.path_cursor = target;
            if tab.path_anchor == Some(target) {
                tab.path_anchor = None;
            }
        } else if let Some((lo, hi)) = sel {
            tab.path_cursor = if word {
                target
            } else if left {
                lo
            } else {
                hi
            };
            tab.path_anchor = None;
        } else {
            tab.path_cursor = target;
            tab.path_anchor = None;
        }
    }

    /// Keystrokes while the path bar is being edited (acts on the active pane).
    fn handle_path_edit_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        let alt = ks.modifiers.alt;
        let shift = ks.modifiers.shift;
        let pane = self.active_pane;
        match ks.key.as_str() {
            "escape" => {
                self.tab_mut(pane).editing_path = None;
                cx.notify();
            }
            "enter" => {
                if let Some(text) = self.tab_mut(pane).editing_path.take() {
                    let path = expand_path(text.trim());
                    if path.is_dir() {
                        self.navigate_in(pane, path, cx);
                    }
                }
                cx.notify();
            }
            // Cmd+Left/Right jump to start/end (extending with Shift); otherwise
            // Left/Right move by char, Option by word, Shift extends selection.
            "left" => {
                if cmd {
                    let tab = self.tab_mut(pane);
                    if shift && tab.path_anchor.is_none() {
                        tab.path_anchor = Some(tab.path_cursor);
                    }
                    tab.path_cursor = 0;
                    if !shift {
                        tab.path_anchor = None;
                    }
                } else {
                    self.path_move_h(pane, true, alt, shift);
                }
                cx.notify();
            }
            "right" => {
                if cmd {
                    let end = self
                        .tab(pane)
                        .editing_path
                        .as_ref()
                        .map_or(0, |s| s.chars().count());
                    let tab = self.tab_mut(pane);
                    if shift && tab.path_anchor.is_none() {
                        tab.path_anchor = Some(tab.path_cursor);
                    }
                    tab.path_cursor = end;
                    if !shift {
                        tab.path_anchor = None;
                    }
                } else {
                    self.path_move_h(pane, false, alt, shift);
                }
                cx.notify();
            }
            "a" if cmd => {
                let end = self
                    .tab(pane)
                    .editing_path
                    .as_ref()
                    .map_or(0, |s| s.chars().count());
                let tab = self.tab_mut(pane);
                if end == 0 {
                    tab.path_anchor = None;
                } else {
                    tab.path_anchor = Some(0);
                    tab.path_cursor = end;
                }
                cx.notify();
            }
            "backspace" => {
                if !self.path_delete_sel(pane) {
                    let tab = self.tab_mut(pane);
                    if tab.path_cursor > 0 {
                        if let Some(s) = tab.editing_path.as_mut() {
                            let start = char_byte(s, tab.path_cursor - 1);
                            let stop = char_byte(s, tab.path_cursor);
                            s.replace_range(start..stop, "");
                        }
                        tab.path_cursor -= 1;
                    }
                }
                cx.notify();
            }
            "c" if cmd => {
                // Copy the selection if there is one, else the whole path.
                let text = match self.path_sel(pane) {
                    Some((lo, hi)) => self.tab(pane).editing_path.as_ref().map(|s| {
                        s[char_byte(s, lo)..char_byte(s, hi)].to_string()
                    }),
                    None => self.tab(pane).editing_path.clone(),
                };
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.path_insert(pane, t.trim());
                    cx.notify();
                }
            }
            _ => {
                if cmd {
                    return; // leave other Cmd-combos alone
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    // ----- in-directory find (the "/" filter) -----

    /// The search `pane` shows right now, if its filter has a query.
    fn current_search(&self, pane: usize) -> Option<SavedSearch> {
        let tab = self.tab(pane);
        let query = tab.find_query.clone().filter(|q| !q.trim().is_empty())?;
        (tab.remote.is_none() && !tab.settings).then(|| SavedSearch { dir: tab.current_dir.clone(), query })
    }

    /// Save `pane`'s current search to the sidebar, or forget it if it's saved.
    fn toggle_saved_search(&mut self, pane: usize, cx: &mut Context<Self>) {
        let Some(search) = self.current_search(pane) else { return };
        if let Some(i) = self.saved_searches.iter().position(|s| *s == search) {
            self.saved_searches.remove(i);
        } else {
            self.saved_searches.push(search);
        }
        save_saved_searches(&self.saved_searches);
        cx.notify();
    }

    /// Re-run a saved search in the active pane.
    fn open_saved_search(&mut self, search: &SavedSearch, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        self.navigate_to(search.dir.clone(), cx);
        if self.tab(pane).current_dir != search.dir {
            return; // folder gone
        }
        let tab = self.tab_mut(pane);
        tab.find_query = Some(search.query.clone());
        tab.find_cursor = search.query.chars().count();
        tab.find_anchor = None;
        self.recompute_find(pane);
        cx.notify();
    }

    /// Open the find bar for a pane, filtering only its current directory.
    fn open_find(&mut self, pane: usize, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let tab = self.tab_mut(pane);
        tab.find_query = Some(String::new());
        tab.find_cursor = 0;
        tab.find_anchor = None;
        self.recompute_find(pane);
        cx.notify();
    }

    /// The find query's selected range (char indices), if any.
    fn find_sel(&self, pane: usize) -> Option<(usize, usize)> {
        let tab = self.tab(pane);
        match tab.find_anchor {
            Some(a) if a != tab.find_cursor => {
                Some((a.min(tab.find_cursor), a.max(tab.find_cursor)))
            }
            _ => None,
        }
    }

    /// Delete the find query's selected range (if any); cursor goes to its start.
    fn find_delete_sel(&mut self, pane: usize) -> bool {
        if let Some((lo, hi)) = self.find_sel(pane) {
            let tab = self.tab_mut(pane);
            if let Some(s) = tab.find_query.as_mut() {
                let (bl, bh) = (char_byte(s, lo), char_byte(s, hi));
                s.replace_range(bl..bh, "");
            }
            tab.find_cursor = lo;
            tab.find_anchor = None;
            true
        } else {
            self.tab_mut(pane).find_anchor = None;
            false
        }
    }

    /// Insert `s` at the find cursor, replacing any selection first.
    fn find_insert(&mut self, pane: usize, s: &str) {
        self.find_delete_sel(pane);
        let tab = self.tab_mut(pane);
        if let Some(buf) = tab.find_query.as_mut() {
            let b = char_byte(buf, tab.find_cursor);
            buf.insert_str(b, s);
            tab.find_cursor += s.chars().count();
        }
    }

    /// Move (or extend) the find text cursor. `word` jumps by word, `select`
    /// extends the selection (Option+Shift selects a word at a time).
    fn find_move_h(&mut self, pane: usize, left: bool, word: bool, select: bool) {
        let tab = self.tab(pane);
        let Some(s) = tab.find_query.clone() else {
            return;
        };
        let end = s.chars().count();
        let cursor = tab.find_cursor.min(end);
        let target = match (left, word) {
            (true, true) => prev_word_boundary(&s, cursor),
            (true, false) => cursor.saturating_sub(1),
            (false, true) => next_word_boundary(&s, cursor),
            (false, false) => (cursor + 1).min(end),
        };
        let sel = self.find_sel(pane);
        let tab = self.tab_mut(pane);
        if select {
            if tab.find_anchor.is_none() {
                tab.find_anchor = Some(cursor);
            }
            tab.find_cursor = target;
            if tab.find_anchor == Some(target) {
                tab.find_anchor = None;
            }
        } else if let Some((lo, hi)) = sel {
            tab.find_cursor = if word {
                target
            } else if left {
                lo
            } else {
                hi
            };
            tab.find_anchor = None;
        } else {
            tab.find_cursor = target;
            tab.find_anchor = None;
        }
    }

    /// Recompute a pane's `find_results`. Empty query shows every entry;
    /// otherwise filters + ranks by similarity (typo-tolerant).
    fn recompute_find(&mut self, pane: usize) {
        let tab = self.tab_mut(pane);
        let Some(q) = tab.find_query.as_deref() else {
            return;
        };
        let q = q.trim();
        if q.is_empty() {
            tab.find_results = (0..tab.entries.len()).collect();
            return;
        }
        let fq = FilterQuery::parse(q);
        let has_text = !fq.text.is_empty();
        // Content search resolves asynchronously; until its hits for THIS term
        // land, a content: query matches nothing (the spinner-free "searching"
        // state). update_content_search() recomputes when mdfind returns.
        let content_ready = match &fq.content {
            None => None,
            Some(term) => {
                if tab.content_for.as_deref() == Some(term.as_str()) {
                    tab.content_hits.as_ref()
                } else {
                    tab.find_results.clear();
                    return;
                }
            }
        };
        let dir = tab.current_dir.clone();
        let plain = fq.text.clone();

        // Sort order: when a column sort is active OR there's no free text to
        // rank by, keep the list's existing order; otherwise rank by match.
        let keep_order = tab.sort_key != SortKey::None || !has_text;

        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (i, e) in tab.entries.iter().enumerate() {
            if !fq.matches_entry(&e.name, e.is_dir, e.size, e.modified) {
                continue;
            }
            if let Some(hits) = content_ready {
                if !hits.contains(&dir.join(&e.name)) {
                    continue;
                }
            }
            let score = if has_text {
                match find_score(&plain, &e.name) {
                    Some(s) => s,
                    None => continue,
                }
            } else {
                0
            };
            scored.push((score, i));
        }

        if !keep_order {
            // Best score first; ties → dirs first, then alphabetical.
            let entries = &tab.entries;
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| entries[b.1].is_dir.cmp(&entries[a.1].is_dir))
                    .then_with(|| {
                        entries[a.1].name.to_lowercase().cmp(&entries[b.1].name.to_lowercase())
                    })
            });
        }
        tab.find_results = scored.into_iter().map(|(_, i)| i).collect();
    }

    /// Kick off (or clear) the Spotlight content search for a pane's filter.
    /// Called whenever the filter text changes. Runs `mdfind` scoped to the
    /// folder off-thread, then recomputes the filtered list.
    fn update_content_search(&mut self, pane: usize, cx: &mut Context<Self>) {
        let term = self
            .tab(pane)
            .find_query
            .as_deref()
            .map(|q| FilterQuery::parse(q).content)
            .unwrap_or(None);

        let Some(term) = term else {
            // No content: operator — drop any stale hits.
            let tab = self.tab_mut(pane);
            if tab.content_for.is_some() {
                tab.content_hits = None;
                tab.content_for = None;
            }
            return;
        };
        // Already resolved for this exact term → nothing to do.
        if self.tab(pane).content_for.as_deref() == Some(term.as_str()) {
            return;
        }
        let dir = self.tab(pane).current_dir.clone();
        let gen = {
            let tab = self.tab_mut(pane);
            tab.content_gen += 1;
            tab.content_gen
        };
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            let t = term.clone();
            let hits = cx
                .background_spawn(async move { mdfind_content(&d, &t) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if pane >= this.panes.len() || this.tab(pane).content_gen != gen {
                    return;
                }
                let tab = this.tab_mut(pane);
                tab.content_hits = Some(hits);
                tab.content_for = Some(term);
                this.recompute_find(pane);
                cx.notify();
            });
        })
        .detach();
    }

    /// Keystrokes while the find bar is open (acts on the active pane).
    fn handle_find_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        let alt = ks.modifiers.alt;
        let shift = ks.modifiers.shift;
        let pane = self.active_pane;
        match ks.key.as_str() {
            "escape" => {
                let tab = self.tab_mut(pane);
                tab.find_query = None;
                tab.find_results.clear();
                tab.content_hits = None;
                tab.content_for = None;
                cx.notify();
            }
            "enter" => {
                // Open the top match: navigate into dirs, open files.
                let tab = self.tab(pane);
                if let Some(&i) = tab.find_results.first() {
                    let entry = &tab.entries[i];
                    let target = tab.current_dir.join(&entry.name);
                    let is_dir = entry.is_dir;
                    let t = self.tab_mut(pane);
                    t.find_query = None;
                    t.find_results.clear();
                    self.open_path(pane, target, is_dir, cx);
                } else {
                    cx.notify();
                }
            }
            // Cmd+Left/Right jump to start/end (Shift extends); otherwise Left/
            // Right move by char, Option by word, Shift extends the selection.
            "left" => {
                if cmd {
                    let tab = self.tab_mut(pane);
                    if shift && tab.find_anchor.is_none() {
                        tab.find_anchor = Some(tab.find_cursor);
                    }
                    tab.find_cursor = 0;
                    if !shift {
                        tab.find_anchor = None;
                    }
                } else {
                    self.find_move_h(pane, true, alt, shift);
                }
                cx.notify();
            }
            "right" => {
                if cmd {
                    let end = self
                        .tab(pane)
                        .find_query
                        .as_ref()
                        .map_or(0, |s| s.chars().count());
                    let tab = self.tab_mut(pane);
                    if shift && tab.find_anchor.is_none() {
                        tab.find_anchor = Some(tab.find_cursor);
                    }
                    tab.find_cursor = end;
                    if !shift {
                        tab.find_anchor = None;
                    }
                } else {
                    self.find_move_h(pane, false, alt, shift);
                }
                cx.notify();
            }
            "a" if cmd => {
                let end = self
                    .tab(pane)
                    .find_query
                    .as_ref()
                    .map_or(0, |s| s.chars().count());
                let tab = self.tab_mut(pane);
                if end == 0 {
                    tab.find_anchor = None;
                } else {
                    tab.find_anchor = Some(0);
                    tab.find_cursor = end;
                }
                cx.notify();
            }
            "backspace" => {
                if !self.find_delete_sel(pane) {
                    let tab = self.tab_mut(pane);
                    if tab.find_cursor > 0 {
                        if let Some(s) = tab.find_query.as_mut() {
                            let start = char_byte(s, tab.find_cursor - 1);
                            let stop = char_byte(s, tab.find_cursor);
                            s.replace_range(start..stop, "");
                        }
                        tab.find_cursor -= 1;
                    }
                }
                self.recompute_find(pane);
                self.update_content_search(pane, cx);
                cx.notify();
            }
            "c" if cmd => {
                let text = match self.find_sel(pane) {
                    Some((lo, hi)) => self.tab(pane).find_query.as_ref().map(|s| {
                        s[char_byte(s, lo)..char_byte(s, hi)].to_string()
                    }),
                    None => self.tab(pane).find_query.clone(),
                };
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.find_insert(pane, t.trim());
                    self.recompute_find(pane);
                    self.update_content_search(pane, cx);
                    cx.notify();
                }
            }
            _ => {
                if cmd {
                    return;
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    // ----- tabs & split panes -----

    /// Record that the split just collapsed so the surviving pane animates out
    /// of its old footprint. `removed_left` = the removed pane was the left one
    /// (the survivor grows leftward from the right edge). Call after removing
    /// the pane but *before* resetting `split_ratio`.
    fn begin_collapse_anim(&mut self, removed_left: bool) {
        let survivor_w = if removed_left {
            1.0 - self.split_ratio
        } else {
            self.split_ratio
        };
        self.collapse_anim = Some((survivor_w, removed_left));
        self.split_epoch += 1;
    }

    /// Record scroll activity on a pane's list (keeps its overlay scrollbar
    /// visible) and make sure a low-rate ticker is alive to repaint once the
    /// fade-out is due — without it the thumb would linger until the next
    /// unrelated repaint.
    fn mark_scrolled(&mut self, pane: usize, cx: &mut Context<Self>) {
        {
            let tab = self.tab_mut(pane);
            tab.last_scroll = Instant::now();
            tab.scroll_epoch += 1;
        }
        if self.fade_ticker {
            return;
        }
        self.fade_ticker = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let all_faded = this.update(cx, |this, cx| {
                    cx.notify();
                    let done = this.panes.iter().flat_map(|p| p.tabs.iter()).all(|t| {
                        t.last_scroll.elapsed().as_secs_f32() > SCROLLBAR_LINGER + SCROLLBAR_FADE
                    });
                    if done {
                        this.fade_ticker = false;
                    }
                    done
                });
                match all_faded {
                    Ok(false) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Open a new tab in `pane`, starting in that pane's current directory.
    fn new_tab_in(&mut self, pane: usize, cx: &mut Context<Self>) {
        let dir = self.tab(pane).current_dir.clone();
        let p = self.pane_mut(pane);
        p.tabs.push(Tab::new(dir));
        p.active = p.tabs.len() - 1;
        self.active_pane = pane;
        // Fill the new tab's metadata in the background.
        self.reload_pane(pane, cx);
    }

    /// Open a phone's storages in a new tab of the active pane. The listing
    /// opens the MTP session; a locked phone shows its error in the banner.
    fn open_phone(&mut self, phone: MtpPhone, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let mut tab = Tab::new(home_dir()); // temporary local dir; replaced below
        tab.remote = Some(Remote::Mtp(phone));
        tab.current_dir = PathBuf::from("/");
        tab.deepest = Some(PathBuf::from("/"));
        tab.history = vec![PathBuf::from("/")];
        tab.hist_pos = 0;
        tab.entries.clear();
        let p = self.pane_mut(pane);
        p.tabs.push(tab);
        p.active = p.tabs.len() - 1;
        self.remote_error = None;
        self.reload_pane(pane, cx);
    }

    /// Connect to a saved SFTP server: open a new tab, resolve the remote home
    /// directory in the background, and browse it. Errors surface in the banner.
    fn connect_sftp(&mut self, server: SftpServer, cx: &mut Context<Self>) {
        // Open a placeholder remote tab in the active pane immediately.
        let pane = self.active_pane;
        let mut tab = Tab::new(home_dir()); // temporary local dir; replaced below
        tab.remote = Some(Remote::Sftp(server.clone()));
        tab.current_dir = PathBuf::from("/");
        tab.history = vec![PathBuf::from("/")];
        tab.hist_pos = 0;
        tab.entries.clear();
        let p = self.pane_mut(pane);
        p.tabs.push(tab);
        p.active = p.tabs.len() - 1;
        let tab_ix = p.active;
        self.active_pane = pane;
        self.remote_error = None;
        cx.notify();

        let remote = Remote::Sftp(server.clone()).for_connect();
        cx.spawn(async move |this, cx| {
            let home = cx
                .background_spawn(async move { remote.home() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if pane >= this.panes.len() || tab_ix >= this.panes[pane].tabs.len() {
                    return;
                }
                match home {
                    Ok(home) => {
                        let dir = PathBuf::from(&home);
                        {
                            let tab = &mut this.panes[pane].tabs[tab_ix];
                            tab.current_dir = dir.clone();
                            tab.deepest = Some(dir.clone());
                            tab.history = vec![dir];
                            tab.hist_pos = 0;
                        }
                        this.reload_pane(pane, cx);
                    }
                    Err(e) => {
                        // Drop the failed placeholder tab and reopen the editor
                        // pre-filled so the user can fix the settings and retry.
                        if pane < this.panes.len() && tab_ix < this.panes[pane].tabs.len() {
                            this.close_tab(pane, tab_ix, cx);
                        }
                        // A server we haven't seen: ask before trusting it.
                        if let Some(u) = ssh::parse_unknown_host(&e) {
                            this.host_trust = Some((server.clone(), u));
                            cx.notify();
                            return;
                        }
                        this.remote_error = Some(format!("{}: {e}", server.name));
                        this.edit_server(&server, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Show Settings as a tab: switch to it if one is open in any pane,
    /// else add one to the active pane.
    fn open_settings_tab(&mut self, cx: &mut Context<Self>) {
        for (pi, p) in self.panes.iter().enumerate() {
            if let Some(ti) = p.tabs.iter().position(|t| t.settings) {
                self.select_tab(pi, ti, cx);
                return;
            }
        }
        if self.settings_view.is_none() {
            self.settings_view = Some(cx.new(Settings::new));
        }
        let pane = self.active_pane;
        let mut tab = Tab::new(home_dir());
        tab.settings = true;
        let p = self.pane_mut(pane);
        p.tabs.push(tab);
        p.active = p.tabs.len() - 1;
        cx.notify();
    }

    /// Select a tab in a pane.
    fn select_tab(&mut self, pane: usize, tab: usize, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let p = self.pane_mut(pane);
        if tab < p.tabs.len() {
            p.active = tab;
        }
        cx.notify();
        self.prewarm_icons(cx);
        // Re-list it: a hidden tab isn't watched, so its folder may have
        // changed (or it never finished loading). Its rows stay up meanwhile.
        if self.tab(pane).remote.is_none() || self.tab(pane).listed.is_none() {
            self.reload_pane(pane, cx);
        }
    }

    /// Close a tab. Closing a pane's last tab removes the pane (collapsing the
    /// split); closing the last tab of the last pane is a no-op.
    /// Open a copy of `tab` (same folder) right after it in the same pane.
    fn duplicate_tab(&mut self, pane: usize, tab: usize, cx: &mut Context<Self>) {
        if pane >= self.panes.len() || tab >= self.panes[pane].tabs.len() {
            return;
        }
        let dir = self.panes[pane].tabs[tab].current_dir.clone();
        let remote = self.panes[pane].tabs[tab].remote.clone();
        let mut new = Tab::new(dir);
        new.remote = remote;
        let p = self.pane_mut(pane);
        p.tabs.insert(tab + 1, new);
        p.active = tab + 1;
        self.active_pane = pane;
        self.reload_pane(pane, cx);
    }

    /// Close every tab in `pane` except `keep`.
    fn close_other_tabs(&mut self, pane: usize, keep: usize, cx: &mut Context<Self>) {
        if pane >= self.panes.len() || keep >= self.panes[pane].tabs.len() {
            return;
        }
        let kept = self.panes[pane].tabs.remove(keep);
        let p = self.pane_mut(pane);
        p.tabs.clear();
        p.tabs.push(kept);
        p.active = 0;
        self.active_pane = pane;
        cx.notify();
    }

    fn close_tab(&mut self, pane: usize, tab: usize, cx: &mut Context<Self>) {
        if pane >= self.panes.len() || tab >= self.panes[pane].tabs.len() {
            return;
        }
        if self.panes[pane].tabs.len() > 1 {
            let p = self.pane_mut(pane);
            p.tabs.remove(tab);
            if p.active >= p.tabs.len() {
                p.active = p.tabs.len() - 1;
            } else if tab < p.active {
                p.active -= 1;
            }
        } else if self.panes.len() > 1 {
            self.panes.remove(pane);
            self.begin_collapse_anim(pane == 0);
            self.split_ratio = 0.5;
        } else {
            return; // last tab of the only pane — keep it
        }
        if self.active_pane >= self.panes.len() {
            self.active_pane = self.panes.len() - 1;
        }
        cx.notify();
    }

    /// Move a dragged tab to a destination pane at `to_index`. `to_pane ==
    /// panes.len()` means "create a new pane on the right" (the drag-to-split).
    fn move_tab(&mut self, from: TabDrag, to_pane: usize, to_index: usize, cx: &mut Context<Self>) {
        TAB_DRAG_LIVE.store(false, Ordering::Relaxed);
        if from.pane >= self.panes.len() || from.tab >= self.panes[from.pane].tabs.len() {
            return;
        }
        // Two panes max: a split-zone drop while the canvas is already split
        // moves the tab to the end of the right pane instead of creating an
        // invisible third pane.
        let (to_pane, to_index) = if to_pane >= self.panes.len() && self.panes.len() >= 2 {
            let right = self.panes.len() - 1;
            (right, self.panes[right].tabs.len())
        } else {
            (to_pane, to_index)
        };
        let splitting = to_pane >= self.panes.len();
        // Don't bother splitting when the source pane has a single tab and we'd
        // just move it to a brand-new pane (no visible change).
        if splitting && self.panes[from.pane].tabs.len() == 1 && self.panes.len() == 1 {
            return;
        }
        let tab = self.panes[from.pane].tabs.remove(from.tab);
        // Fix up the source pane's active index after removal.
        {
            let p = &mut self.panes[from.pane];
            if !p.tabs.is_empty() {
                if p.active >= p.tabs.len() {
                    p.active = p.tabs.len() - 1;
                } else if from.tab < p.active {
                    p.active -= 1;
                }
            }
        }

        if splitting {
            // New pane on the right with just this tab.
            // The new pane starts with the source pane's column widths.
            let widths = self.panes[from.pane].widths;
            self.panes.push(Pane { tabs: vec![tab], active: 0, widths });
            self.split_ratio = 0.5;
            self.split_epoch += 1;
            self.collapse_anim = None;
            // Drop the source pane if it's now empty.
            if self.panes[from.pane].tabs.is_empty() {
                self.panes.remove(from.pane);
            }
            self.active_pane = self.panes.len() - 1;
        } else {
            // Account for removal shifting indices when within the same pane.
            let mut dst = to_pane;
            let mut idx = to_index;
            if to_pane == from.pane && from.tab < to_index {
                idx = idx.saturating_sub(1);
            }
            // Insert, then prune an emptied source pane (which may shift dst).
            let src_now_empty = self.panes[from.pane].tabs.is_empty();
            let at = idx.min(self.panes[dst].tabs.len());
            self.panes[dst].tabs.insert(at, tab);
            let new_len = self.panes[dst].tabs.len();
            self.panes[dst].active = at.min(new_len - 1);
            if src_now_empty && from.pane != dst {
                self.panes.remove(from.pane);
                if from.pane < dst {
                    dst -= 1;
                }
                self.begin_collapse_anim(from.pane == 0);
                self.split_ratio = 0.5;
            }
            self.active_pane = dst;
        }
        if self.active_pane >= self.panes.len() {
            self.active_pane = self.panes.len() - 1;
        }
        cx.notify();
        self.prewarm_icons(cx);
        // The moved tab is now visible. Like `select_tab`, re-list it: a tab
        // that sat in the background (e.g. restored from the last session)
        // may never have loaded, and would otherwise show an empty folder.
        let pane = self.active_pane;
        if self.tab(pane).remote.is_none() || self.tab(pane).listed.is_none() {
            self.reload_pane(pane, cx);
        }
    }

    // ----- selection -----

    /// The paths shown in `pane`, in display order (respecting the find filter).
    fn display_paths(&self, pane: usize) -> Vec<PathBuf> {
        let tab = self.tab(pane);
        let dir = &tab.current_dir;
        if tab.find_query.is_some() {
            tab.find_results
                .iter()
                .map(|&i| dir.join(&tab.entries[i].name))
                .collect()
        } else {
            tab.entries.iter().map(|e| dir.join(&e.name)).collect()
        }
    }

    /// Make `path` the inspector focus and load its preview/info.
    fn focus_entry(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.tab_mut(pane).anchor = Some(path.clone());
        self.preview_page = 0;
        // Remote files aren't on the local disk, so QuickLook/PDF rendering
        // can't read them directly. Fetch a copy to a temp cache and preview
        // that (images & PDFs only, size-capped). Info (local stat) is skipped.
        if self.tab(pane).remote.is_some() {
            let size = {
                let tab = self.tab(pane);
                let dir = tab.current_dir.clone();
                tab.entries
                    .iter()
                    .find(|e| dir.join(&e.name) == path)
                    .map(|e| e.size)
                    .unwrap_or(0)
            };
            self.ensure_remote_preview(path, size, cx);
            cx.notify();
            return;
        }
        // Gallery's big image uses the thumbnail cache; the pane its own.
        if self.tab(pane).view == ViewMode::Gallery {
            self.ensure_preview(path.clone(), true, cx);
        }
        self.request_preview(path.clone(), cx);
        if prefs().preview && prefs().preview_pages {
            self.ensure_pdf_page(path.clone(), 0, cx);
        }
        self.ensure_info(path, cx);
    }

    /// Single-click: select just this item.
    fn select_entry(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.rename = None;
        {
            let tab = self.tab_mut(pane);
            tab.selection.clear();
            tab.selection.insert(path.clone());
        }
        cx.notify();
        self.focus_entry(pane, path, cx);
    }

    /// Cmd-click: toggle this item's membership in the selection.
    fn toggle_entry(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.rename = None;
        let now_selected = {
            let tab = self.tab_mut(pane);
            if tab.selection.contains(&path) {
                tab.selection.remove(&path);
                false
            } else {
                tab.selection.insert(path.clone());
                true
            }
        };
        cx.notify();
        if now_selected {
            self.focus_entry(pane, path, cx);
        }
    }

    /// Shift-click: select the contiguous range from the anchor to this item.
    fn range_select(&mut self, pane: usize, path: PathBuf, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.rename = None;
        let paths = self.display_paths(pane);
        let to = paths.iter().position(|p| p == &path);
        let from = self
            .tab(pane)
            .anchor
            .as_ref()
            .and_then(|a| paths.iter().position(|p| p == a));
        let sel: HashSet<PathBuf> = match (from, to) {
            (Some(a), Some(b)) => {
                let (lo, hi) = (a.min(b), a.max(b));
                paths[lo..=hi].iter().cloned().collect()
            }
            _ => std::iter::once(path.clone()).collect(),
        };
        self.tab_mut(pane).selection = sel;
        cx.notify();
        // Keep the existing anchor; just refresh the inspector to the clicked one.
        self.focus_entry(pane, path, cx);
    }

    /// Shift-click range select within one Column-view column: select every item
    /// between the anchor and `target` in that column's listing. Falls back to a
    /// single selection when the anchor isn't in this column.
    fn range_select_column(
        &mut self,
        pane: usize,
        col_index: usize,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) {
        // The directory this column lists: column 0 is the current dir, deeper
        // columns come from the drill-in chain.
        let dir = if col_index == 0 {
            self.tab(pane).current_dir.clone()
        } else {
            match self.tab(pane).col_chain.get(col_index - 1) {
                Some(d) => d.clone(),
                None => return,
            }
        };
        let paths: Vec<PathBuf> = column_entries(&dir, cx)
            .iter()
            .map(|e| dir.join(&e.name))
            .collect();
        let to = paths.iter().position(|p| p == &target);
        let from = self
            .tab(pane)
            .anchor
            .as_ref()
            .and_then(|a| paths.iter().position(|p| p == a));
        let sel: HashSet<PathBuf> = match (from, to) {
            (Some(a), Some(b)) => {
                let (lo, hi) = (a.min(b), a.max(b));
                paths[lo..=hi].iter().cloned().collect()
            }
            _ => std::iter::once(target.clone()).collect(),
        };
        // Don't extend the drill-in past this column while range-selecting.
        self.tab_mut(pane).col_chain.truncate(col_index);
        self.tab_mut(pane).selection = sel;
        cx.notify();
    }

    /// Whether a marquee drag is in flight with real displacement — used to
    /// swallow the row click that lands on the same mouse-up (row `on_click`
    /// bubbles before the root's `end_marquee`), so finishing a box-select over
    /// a row doesn't replace the fresh multi-selection with that one row.
    /// Stationary press-releases (displacement ≈ 0) still click through.
    fn marquee_click_suppressed(&self) -> bool {
        self.marquee.is_some_and(|(pane, s, c)| {
            // The anchor is content-space; convert the cursor before comparing
            // (comparing across spaces would suppress every click once the
            // list is scrolled). Scroll during the marquee counts as movement —
            // exactly then must the click not collapse the selection.
            let (top, scrolled) = self.list_geometry(pane);
            let cur_c = c.1 - top + scrolled;
            (c.0 - s.0).abs().max((cur_c - s.1).abs()) > 6.0
        })
    }

    /// Dispatch a left-click on an item, honoring Cmd / Shift modifiers.
    fn click_entry(
        &mut self,
        pane: usize,
        path: PathBuf,
        is_dir: bool,
        ev: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        if self.marquee_click_suppressed() {
            return;
        }
        self.active_pane = pane;
        self.term_focused = false;
        let mods = ev.modifiers();
        if mods.platform {
            self.toggle_entry(pane, path, cx);
        } else if mods.shift {
            self.range_select(pane, path, cx);
        } else if is_dir {
            // With "double-click to open folders", the first click only selects.
            if prefs().double_click_folders && ev.click_count() < 2 {
                self.select_entry(pane, path, cx);
            } else {
                self.navigate_in(pane, path, cx);
            }
        } else if ev.click_count() >= 2 {
            self.open_path(pane, path, false, cx);
        } else {
            self.select_entry(pane, path, cx);
        }
    }

    /// A pane list's `(viewport_top, scrolled)` in window coords / content px —
    /// the numbers needed to convert between window y and content y.
    fn list_geometry(&self, pane: usize) -> (f32, f32) {
        let st = self.tab(pane).scroll_handle.0.borrow();
        let top = lu(st.base_handle.bounds().origin.y);
        let scrolled = (-(lu(st.base_handle.offset().y))).max(0.0);
        (top, scrolled)
    }

    /// Start a marquee (rubber-band) selection from empty list space.
    ///
    /// The anchor is stored in CONTENT coordinates (`y - list_top + scrolled`),
    /// not window coordinates: the list can scroll underneath an in-flight
    /// marquee (wheel/trackpad, or edge auto-scroll), and a window-space anchor
    /// would slide with the scroll — moving the box off the rows it had already
    /// swept and re-selecting the wrong ones.
    fn begin_marquee(&mut self, pane: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        if mq_log() {
            eprintln!("[mq] begin pane={pane} at ({x:.0},{y:.0})");
        }
        self.active_pane = pane;
        self.term_focused = false;
        self.rename = None;
        {
            let tab = self.tab_mut(pane);
            tab.selection.clear();
            tab.anchor = None;
        }
        let (top, scrolled) = self.list_geometry(pane);
        self.marquee = Some((pane, (x, y - top + scrolled), (x, y)));
        // Auto-scroll while the drag sits past the top/bottom edge of the list,
        // so a marquee can keep selecting through folders taller than the view.
        // A timer loop (not mouse-move driven) so it scrolls even while the
        // cursor holds still past the edge; it exits when the marquee ends.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.marquee.is_none() {
                            return false;
                        }
                        this.marquee_autoscroll_tick(cx);
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// One 16ms step for an active marquee. Recomputes the selection against
    /// the CURRENT scroll position (the wheel/trackpad can scroll the list
    /// mid-marquee with no mouse-move event — the content-space anchor stays
    /// glued, and the rows under the box change), then, if the pointer sits in
    /// an edge zone, auto-scrolls — slow near the edge, faster further past it.
    fn marquee_autoscroll_tick(&mut self, cx: &mut Context<Self>) {
        let Some((pane, _, cur)) = self.marquee else {
            return;
        };
        if pane >= self.panes.len() {
            return;
        }
        // Track external scrolls: re-derive selection + box from the live
        // scroll offset every tick (cheap — only the covered rows).
        self.update_marquee(cur.0, cur.1, cx);
        let Some((pane, start, cur)) = self.marquee else {
            return;
        };
        // Distance past the viewport edge decides direction and speed.
        let (top, bottom, scrolled, max) = {
            let st = self.tab(pane).scroll_handle.0.borrow();
            let b = st.base_handle.bounds();
            let top = lu(b.origin.y);
            let bottom = top + lu(b.size.height);
            let scrolled = (-(lu(st.base_handle.offset().y))).max(0.0);
            let max = lu(st.base_handle.max_offset().height);
            (top, bottom, scrolled, max)
        };
        if max <= 1.0 {
            return; // everything fits; nothing to scroll
        }
        // Scroll when the cursor is within an edge ZONE inside the viewport, not
        // only past the edge — when the list reaches the window bottom the
        // cursor may never report coordinates beyond it. Zone-scrolling only
        // engages once the box has actually been dragged a little, so a plain
        // press inside a zone doesn't scroll; after that the zone side alone
        // picks the direction (an anchor-side gate here would block reversing:
        // after a long down-scroll the glued anchor clamps to the top edge and
        // no reachable in-zone position passes it).
        const ZONE: f32 = 28.0;
        // `start` is content-space; convert the cursor for the displacement gate.
        let cur_content_y = cur.1 - top + scrolled;
        let moved =
            (cur.0 - start.0).abs().max((cur_content_y - start.1).abs()) > 8.0;
        let overshoot = if moved && cur.1 < top + ZONE {
            (cur.1 - (top + ZONE)).min(-0.1) // negative → scroll up
        } else if moved && cur.1 > bottom - ZONE {
            (cur.1 - (bottom - ZONE)).max(0.1) // positive → scroll down
        } else {
            if mq_log() {
                eprintln!(
                    "[mq] tick idle: cur.y={:.0} top={top:.0} bottom={bottom:.0} moved={moved} zone={ZONE}",
                    cur.1
                );
            }
            return; // outside both zones, or the box hasn't been dragged yet
        };
        if mq_log() {
            eprintln!(
                "[mq] tick scroll: cur.y={:.0} overshoot={overshoot:.0} scrolled={scrolled:.0}/{max:.0}",
                cur.1
            );
        }
        // ~2px/tick at the zone boundary up to ~28px/tick (≈1700px/s) far past
        // the edge — "slowly or faster depending on where the mouse is".
        let speed = (overshoot.abs() * 0.22).clamp(2.0, 28.0);
        let target = (scrolled + speed.copysign(overshoot)).clamp(0.0, max);
        let applied = target - scrolled;
        if applied.abs() < 0.5 {
            return; // already at that end of the list
        }
        {
            let st = self.tab(pane).scroll_handle.0.borrow();
            let x = st.base_handle.offset().x;
            st.base_handle.set_offset(point(x, px(-target)));
        }
        let _ = applied; // the content-space anchor is scroll-invariant
        self.mark_scrolled(pane, cx); // show the scrollbar while auto-scrolling
        // Recompute the covered rows against the new scroll position.
        self.update_marquee(cur.0, cur.1, cx);
    }

    /// Update the marquee end point and recompute which rows it covers.
    fn update_marquee(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some((pane, start, _)) = self.marquee else {
            return;
        };
        if mq_log() {
            eprintln!("[mq] move ({x:.0},{y:.0})");
        }
        self.marquee = Some((pane, start, (x, y)));

        // Map the vertical span to row indices using the list's geometry.
        let (list_top, scrolled) = self.list_geometry(pane);
        // The anchor (`start.1`) is content-space; only the cursor converts.
        let cur_c = y - list_top + scrolled;
        let c0 = start.1.min(cur_c).max(0.0);
        let c1 = start.1.max(cur_c).max(0.0);
        let i0 = (c0 / ROW_H).floor() as i64;
        let i1 = (c1 / ROW_H).floor() as i64;
        // Row 0 is the ".." entry when present; offset to display indices.
        let has_parent =
            self.tab(pane).find_query.is_none() && prefs().show_parent && self.tab(pane).current_dir.parent().is_some();
        let off = i64::from(has_parent);
        let grouped = self.tab(pane).grouped();
        // Only touch the covered rows — cloning every path in the directory per
        // mouse-move made marquee drags crawl in large folders.
        let mut sel = HashSet::new();
        {
            let tab = self.tab(pane);
            let find = tab.find_query.is_some();
            let len = if find {
                tab.find_results.len()
            } else {
                tab.rows_len()
            };
            for i in i0..=i1 {
                let di = i - off;
                if di < 0 {
                    continue;
                }
                let di = di as usize;
                if di >= len {
                    break;
                }
                let ix = if find {
                    tab.find_results[di]
                } else if grouped {
                    match tab.row_ref(di) {
                        Some(RowRef::Entry(e)) => e,
                        _ => continue, // section header: not selectable
                    }
                } else {
                    di
                };
                sel.insert(tab.current_dir.join(&tab.entries[ix].name));
            }
        }
        self.tab_mut(pane).selection = sel;
        cx.notify();
    }

    fn end_marquee(&mut self, cx: &mut Context<Self>) {
        if let Some((pane, _, _)) = self.marquee.take() {
            // Give the marquee'd selection a focused item so Enter (rename),
            // the inspector, and shift-extension have a target.
            if self.tab(pane).anchor.is_none() {
                let last = self
                    .display_paths(pane)
                    .into_iter()
                    .rev()
                    .find(|p| self.tab(pane).selection.contains(p));
                if let Some(p) = last {
                    self.focus_entry(pane, p, cx);
                }
            }
            cx.notify();
        }
    }

    /// Recompute [`Self::drop_hover`] from the drag position. Runs on every
    /// (synthesized) mouse move while a drag is in flight; notifies only when
    /// the target actually changes.
    fn update_drop_hover(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            TAB_DRAG_LIVE.store(false, Ordering::Relaxed);
        }
        let dragging = (cx.has_active_drag() && !TAB_DRAG_LIVE.load(Ordering::Relaxed)) || self.remote_drag.is_some();
        let next = if dragging {
            self.compute_drop_hover(x, y)
        } else {
            None
        };
        if self.drop_hover != next {
            self.drop_hover = next;
            cx.notify();
        }
    }

    /// Which drop target is under (x, y): a folder row's name cell → that
    /// folder, anywhere else in a pane → the pane's directory. Mirrors the
    /// actual drop hitboxes (name cell = 12px row padding + name column).
    fn compute_drop_hover(&self, x: f32, y: f32) -> Option<(usize, Option<usize>)> {
        for pane in 0..self.panes.len() {
            let tab = self.tab(pane);
            let (origin, size, scrolled) = {
                let st = tab.scroll_handle.0.borrow();
                let b = st.base_handle.bounds();
                let scr = (-(lu(st.base_handle.offset().y))).max(0.0);
                (b.origin, b.size, scr)
            };
            let (y0, h) = (lu(origin.y), lu(size.height));
            // The pane's horizontal extent must come from the VIEWPORT (the
            // hscroll wrapper) — the list's own bounds grow to the full column
            // width, which can silently extend underneath the neighbor pane
            // when the columns are wider than a split pane.
            let vp = tab.h_scroll.bounds();
            let (mut x0, mut w) = (
                lu(vp.origin.x),
                lu(vp.size.width),
            );
            if w <= 1.0 {
                // Views that don't track the hscroll wrapper (Icons, …) use
                // the list bounds, which don't overflow there.
                x0 = lu(origin.x);
                w = lu(size.width);
            }
            if w <= 1.0 || x < x0 || x >= x0 + w {
                continue;
            }
            // Fine-grained folder targeting only in the List view.
            if tab.view != ViewMode::List || y < y0 || y >= y0 + h {
                return Some((pane, None));
            }
            let row = ((y - y0 + scrolled) / ROW_H).floor();
            if row < 0.0 {
                return Some((pane, None));
            }
            let row = row as usize;
            let find_active = tab.find_query.is_some();
            let has_parent =
                !find_active && prefs().show_parent && tab.current_dir.parent().is_some();
            let count = if find_active {
                tab.find_results.len()
            } else {
                tab.rows_len() + usize::from(has_parent)
            };
            if row >= count {
                return Some((pane, None));
            }
            // Inside the name cell horizontally? (Row padding is px_3 = 12,
            // shifted by any horizontal column scroll.)
            let hx = lu(tab.h_scroll.offset().x);
            let name_x0 = x0 + hx + 12.0;
            if x < name_x0 || x >= name_x0 + self.fitted_widths(pane).name {
                return Some((pane, None));
            }
            // ".." row targets the parent; entries target real folders only.
            let is_folder = if has_parent && row == 0 {
                true
            } else {
                if find_active {
                    tab.entries.get(tab.find_results[row]).is_some_and(|e| e.is_dir)
                } else {
                    match tab.row_ref(row - usize::from(has_parent)) {
                        Some(RowRef::Entry(ix)) => tab.entries.get(ix).is_some_and(|e| e.is_dir),
                        _ => false,
                    }
                }
            };
            return Some((pane, is_folder.then_some(row)));
        }
        None
    }

    /// If a left-press on a row has moved past the drag threshold, hand the
    /// current selection to a native macOS drag session so the files can be
    /// dropped into Finder, Claude, Mail, or any other app (and back into
    /// Shuffle's own folders/panes, which arrive as an external-file drop).
    fn maybe_start_os_drag(&mut self, x: f32, y: f32, window: &Window, cx: &mut Context<Self>) {
        let Some((pane, path, (sx, sy))) = self.drag_candidate.clone() else {
            return;
        };
        if (x - sx).abs() < 6.0 && (y - sy).abs() < 6.0 {
            return; // still within the click slop; not a drag yet
        }
        self.drag_candidate = None;
        self.marquee = None;

        // Drag the whole selection if the pressed item is part of it; otherwise
        // just the pressed item.
        let sel = &self.tab(pane).selection;
        let mut paths: Vec<PathBuf> = if sel.contains(&path) {
            sel.iter().cloned().collect()
        } else {
            vec![path.clone()]
        };
        paths.sort();

        if let Some(remote) = self.tab(pane).remote.clone() {
            let tab = self.tab(pane);
            let items = paths
                .into_iter()
                .map(|p| {
                    let is_dir = p.file_name().is_some_and(|n| {
                        tab.entries.iter().any(|e| e.is_dir && Path::new(&e.name).file_name() == Some(n))
                    });
                    (p, is_dir)
                })
                .collect();
            self.remote_drag = Some(RemoteDrag { pane, remote, items, pos: (x, y) });
            cx.notify();
            return;
        }
        if let Some(view) = ns_view_ptr(window) {
            start_os_file_drag(view, &paths);
        }
        cx.notify();
    }

    /// The visible marquee rectangle for `pane` (in the listing-local frame).
    fn marquee_rect(&self, pane: usize) -> Option<AnyElement> {
        let (mp, start, cur) = self.marquee?;
        if mp != pane {
            return None;
        }
        let (ox, oy) = {
            let st = self.tab(pane).scroll_handle.0.borrow();
            let o = st.base_handle.bounds().origin;
            (lu(o.x), lu(o.y))
        };
        // The anchor is content-space: convert to window y with the LIVE scroll
        // offset, so the box's fixed edge glides with the content when the list
        // scrolls under an in-flight marquee.
        let (_, scrolled) = self.list_geometry(pane);
        let start_y = start.1 + oy - scrolled;
        let x = start.0.min(cur.0) - ox;
        let y = start_y.min(cur.1) - oy;
        let w = (start.0 - cur.0).abs();
        let mut h = (start_y - cur.1).abs();
        // Clamp to the container: when the anchored edge has scrolled off the
        // top, shrink the height by the clipped amount (clamping only `top`
        // would push the box's far edge past the cursor).
        if y < 0.0 {
            h = (h + y).max(0.0);
        }
        let t = theme();
        Some(
            div()
                .absolute()
                .left(px(x.max(0.0)))
                .top(px(y.max(0.0)))
                .w(px(w))
                .h(px(h))
                .bg(Theme::alpha(t.accent, 0x22))
                .border_1()
                .border_color(rgb(t.accent))
                .into_any_element(),
        )
    }

    // ----- column (Miller) view -----

    /// Handle a click in column `col_index` of the Column view.
    fn column_click(
        &mut self,
        pane: usize,
        col_index: usize,
        target: PathBuf,
        is_dir: bool,
        ev: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        self.active_pane = pane;
        self.term_focused = false;
        let mods = ev.modifiers();
        // Cmd-click: toggle this item in a multi-selection without navigating or
        // collapsing the columns to its right (Finder-style non-contiguous pick).
        if mods.platform {
            let tab = self.tab_mut(pane);
            if !tab.selection.remove(&target) {
                tab.selection.insert(target.clone());
            }
            tab.anchor = tab.selection.iter().next().cloned();
            cx.notify();
            return;
        }
        // Shift-click: select the inclusive range from the anchor to here within
        // this column (everything in between), like Finder.
        if mods.shift {
            self.range_select_column(pane, col_index, target, cx);
            return;
        }
        if is_dir {
            if ev.click_count() >= 2 {
                // Double-click drills in as the new root.
                self.navigate_in(pane, target, cx);
                return;
            }
            let tab = self.tab_mut(pane);
            tab.col_chain.truncate(col_index);
            tab.col_chain.push(target.clone());
            tab.selection.clear();
            tab.selection.insert(target.clone());
            // Anchor this item so a following Shift-click can range from it.
            tab.anchor = Some(target);
            cx.notify();
        } else {
            {
                let tab = self.tab_mut(pane);
                tab.col_chain.truncate(col_index);
                tab.selection.clear();
                tab.selection.insert(target.clone());
            }
            if ev.click_count() >= 2 {
                self.open_path(pane, target, false, cx);
            } else {
                cx.notify();
                self.focus_entry(pane, target, cx);
            }
        }
    }

    // ----- keyboard arrow navigation -----

    /// Columns across the grid in Icons view (from the last measured width).
    fn icon_cols(&self, pane: usize) -> usize {
        let width = self.pane_list_width(pane).max(240.0);
        ((width / 108.0).floor() as usize).max(1)
    }

    /// Move the selection with an arrow key. `dx`/`dy` are -1/0/1.
    fn arrow_move(&mut self, pane: usize, dx: i32, dy: i32, cx: &mut Context<Self>) {
        self.active_pane = pane;
        match self.tab(pane).view {
            ViewMode::Columns => self.arrow_columns(pane, dx, dy, cx),
            ViewMode::Icons => {
                let cols = self.icon_cols(pane) as i32;
                self.arrow_grid(pane, dx + dy * cols, cx);
            }
            // List & Gallery are 1-D: only up/down move.
            _ => {
                if dy != 0 {
                    self.arrow_grid(pane, dy, cx);
                }
            }
        }
    }

    /// Move the anchor by `delta` positions in display order (List/Icons/Gallery).
    fn arrow_grid(&mut self, pane: usize, delta: i32, cx: &mut Context<Self>) {
        let paths = self.display_paths(pane);
        if paths.is_empty() {
            return;
        }
        let cur = self
            .tab(pane)
            .anchor
            .as_ref()
            .and_then(|a| paths.iter().position(|p| p == a));
        let ni = match cur {
            Some(i) => (i as i32 + delta).clamp(0, paths.len() as i32 - 1),
            None => 0,
        };
        let target = paths[ni as usize].clone();
        {
            let tab = self.tab_mut(pane);
            tab.selection.clear();
            tab.selection.insert(target.clone());
        }
        // Keep the row/cell visible (List uses a ".." offset; Icons rows of N).
        let view = self.tab(pane).view;
        let offset = usize::from(
            self.tab(pane).find_query.is_none()
                && prefs().show_parent
                && self.tab(pane).current_dir.parent().is_some(),
        );
        let item = match view {
            ViewMode::Icons => ni as usize / self.icon_cols(pane),
            _ => self.tab(pane).entry_row(ni as usize) + offset,
        };
        self.tab(pane).scroll_handle.scroll_to_item(item, ScrollStrategy::Center);
        // Keyboard scrolling shows the overlay scrollbar too.
        self.mark_scrolled(pane, cx);
        // Repaint now. Don't lean on the scrollbar fade ticker: its timer
        // shares GPUI's background thread pool, so if that pool is saturated
        // (e.g. by hung QuickLook calls) the ticker never fires and the new
        // selection doesn't show until something else (a mouse move) repaints.
        cx.notify();
        self.focus_entry(pane, target, cx);
    }

    /// Arrow navigation within the Column (Miller) view.
    fn arrow_columns(&mut self, pane: usize, dx: i32, dy: i32, cx: &mut Context<Self>) {
        let base = self.tab(pane).current_dir.clone();
        let mut dirs: Vec<PathBuf> = vec![base];
        dirs.extend(self.tab(pane).col_chain.iter().cloned());
        let mut k = self.tab(pane).col_active.min(dirs.len() - 1);

        if dx < 0 {
            // Move focus to the parent column.
            if k > 0 {
                self.tab_mut(pane).col_active = k - 1;
                cx.notify();
            }
            return;
        }
        if dx > 0 {
            // Move into the selected folder's column, if any.
            if k + 1 < dirs.len() {
                self.tab_mut(pane).col_active = k + 1;
                k += 1;
                // Select the first entry of the new column.
                self.column_set(pane, k, &dirs, 0, cx);
            }
            return;
        }

        // Up / down within column k.
        let dir = dirs[k].clone();
        let entries = column_entries(&dir, cx);
        if entries.is_empty() {
            return;
        }
        let sel_k = if k < self.tab(pane).col_chain.len() {
            Some(self.tab(pane).col_chain[k].clone())
        } else {
            self.tab(pane).anchor.clone()
        };
        let cur = sel_k.and_then(|p| entries.iter().position(|e| dir.join(&e.name) == p));
        let ni = match cur {
            Some(i) => (i as i32 + dy).clamp(0, entries.len() as i32 - 1) as usize,
            None => 0,
        };
        self.column_set(pane, k, &dirs, ni, cx);
    }

    /// Select entry `idx` in column `k` of the Column view (keyboard-driven).
    fn column_set(&mut self, pane: usize, k: usize, dirs: &[PathBuf], idx: usize, cx: &mut Context<Self>) {
        let dir = dirs[k].clone();
        let entries = column_entries(&dir, cx);
        let Some(e) = entries.get(idx) else { return };
        let target = dir.join(&e.name);
        let is_dir = e.is_dir;
        {
            let tab = self.tab_mut(pane);
            tab.col_chain.truncate(k);
            if is_dir {
                tab.col_chain.push(target.clone());
            }
            tab.col_active = k;
            tab.selection.clear();
            tab.selection.insert(target.clone());
        }
        cx.notify();
        self.focus_entry(pane, target, cx);
    }

    /// Gather file info for `path` in the background (once), then repaint.
    fn ensure_info(&self, path: PathBuf, cx: &mut Context<Self>) {
        // Only gather info when the Information panel is actually shown.
        if !prefs().info || lookup_info(&path).is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let (info, fp) = cx.background_spawn(async move { (gather_info(&p), fingerprint(&p)) }).await;
            let _ = this.update(cx, |_, cx| {
                info_cache_insert(path, info, fp);
                cx.notify();
            });
        })
        .detach();
    }

    /// Build a preview for `path` in the background (once), then repaint.
    /// `force` generates it even when the Preview pref is off (Gallery view).
    fn ensure_preview(&self, path: PathBuf, force: bool, cx: &mut Context<Self>) {
        if (!force && !prefs().preview) || lookup_preview(&path).is_some() {
            return;
        }
        // One QuickLook run per path at a time.
        if !PREVIEW_PENDING.with(|s| s.borrow_mut().insert(path.clone())) {
            return;
        }
        cx.spawn(async move |this, cx| {
            // Debounce: holding an arrow key focuses a new item every few ms.
            // Only preview the item the selection settles on, rather than
            // queueing a QuickLook request for every row passed over.
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let still_focused = this
                .update(cx, |this, _| {
                    this.panes
                        .iter()
                        .flat_map(|p| p.tabs.iter())
                        .any(|t| t.anchor.as_deref() == Some(path.as_path()))
                })
                .unwrap_or(false);
            if !still_focused {
                PREVIEW_PENDING.with(|s| s.borrow_mut().remove(&path));
                return;
            }
            let p = path.clone();
            let img = cx.background_spawn(async move { build_preview(&p) }).await;
            PREVIEW_PENDING.with(|s| s.borrow_mut().remove(&path));
            let _ = this.update(cx, |_, cx| {
                PREVIEW_CACHE.with(|c| {
                    c.borrow_mut().insert(path, img);
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Render one page of a PDF for the inspector pager in the background
    /// (once), recording the document's page count along the way.
    fn ensure_pdf_page(&self, path: PathBuf, page: usize, cx: &mut Context<Self>) {
        if !is_pdf(&path) || lookup_pdf_page(&path, page).is_some() {
            return;
        }
        // Remote PDFs live in a downloaded temp copy; render pages from there
        // but key the cache by the remote path (what the inspector looks up).
        let src = if self.active_tab().remote.is_some() {
            remote_preview_temp(&path)
        } else {
            path.clone()
        };
        cx.spawn(async move |this, cx| {
            let p = src.clone();
            let out = cx.background_spawn(async move { render_pdf_page(&p, page) }).await;
            let _ = this.update(cx, |this, cx| {
                match out {
                    Some((img, count)) => {
                        insert_pdf_page(path.clone(), page, Some(img));
                        PDF_COUNT_CACHE.with(|c| {
                            c.borrow_mut().insert(path.clone(), count);
                        });
                        // Have the second page ready before the first ‹ › click.
                        if page == 0 && count > 1 {
                            this.ensure_pdf_page(path, 1, cx);
                        }
                    }
                    None => insert_pdf_page(path, page, None),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Preview a remote (SFTP) file: download it once to a temp cache, build the
    /// preview from that local copy, and store the result under the *remote*
    /// path so the inspector's cache lookups find it. Limited to images and
    /// PDFs under a size cap so we never pull a huge binary just to preview it.
    fn ensure_remote_preview(&self, remote_path: PathBuf, size: u64, cx: &mut Context<Self>) {
        if !prefs().preview || lookup_preview(&remote_path).is_some() {
            return;
        }
        let Some(remote) = self.active_tab().remote.clone() else {
            return;
        };
        // Only fetch types worth previewing.
        if !is_image(&remote_path) && !is_pdf(&remote_path) {
            return;
        }
        // Cap the download; mark oversized files unavailable so we don't retry.
        const MAX_PREVIEW_BYTES: u64 = 40 * 1024 * 1024;
        if size > MAX_PREVIEW_BYTES {
            PREVIEW_CACHE.with(|c| c.borrow_mut().insert(remote_path, None));
            cx.notify();
            return;
        }
        let remote = remote.for_connect();
        let want_pdf = is_pdf(&remote_path);
        cx.spawn(async move |this, cx| {
            let rp = remote_path.clone();
            let built = cx
                .background_spawn(async move {
                    let local = remote_preview_temp(&rp);
                    if let Some(parent) = local.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    // Fetch a fresh copy (the remote file may have changed).
                    match remote.download(&rp.to_string_lossy(), &local) {
                        Ok(_) => {
                            let img = build_preview(&local);
                            let pdf = if want_pdf { render_pdf_page(&local, 0) } else { None };
                            Some((img, pdf))
                        }
                        Err(_) => None,
                    }
                })
                .await;
            let _ = this.update(cx, |_this, cx| {
                match built {
                    Some((img, pdf)) => {
                        PREVIEW_CACHE.with(|c| c.borrow_mut().insert(remote_path.clone(), img));
                        if let Some((pimg, count)) = pdf {
                            insert_pdf_page(remote_path.clone(), 0, Some(pimg));
                            PDF_COUNT_CACHE
                                .with(|c| c.borrow_mut().insert(remote_path.clone(), count));
                        }
                    }
                    // Download/build failed → cache "unavailable" (shows the icon).
                    None => {
                        PREVIEW_CACHE.with(|c| c.borrow_mut().insert(remote_path.clone(), None));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ----- preview pane -----

    /// Load the preview for `path`: instant from the cache when the file is
    /// unchanged, otherwise built off-thread after a short debounce (so
    /// holding an arrow key doesn't build every row). Only the newest request
    /// lands; older ones are dropped when they finish. The previous preview
    /// stays up meanwhile, and a spinner shows only if the load runs long.
    fn request_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !prefs().preview {
            return;
        }
        if self.preview_for.as_ref() != Some(&path) {
            self.preview_for = Some(path.clone());
            self.preview_text_scroll = UniformListScrollHandle::new();
            self.preview_scroll = ScrollHandle::new();
            self.pdf_scroll = UniformListScrollHandle::new();
            self.pdf_zoom = 1.0;
            if is_pdf(&path) && prefs().preview_pages {
                self.ensure_pdf_meta(path.clone(), cx);
            }
        }
        if cached_preview(&path).is_some() {
            self.preview_loading = None;
            cx.notify();
            return;
        }
        self.preview_req += 1;
        let req = self.preview_req;
        self.preview_loading = Some((path.clone(), Instant::now()));
        let dark = theme_is_dark();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(75)).await;
            if !matches!(this.update(cx, |this, _| this.preview_req == req), Ok(true)) {
                return;
            }
            let p = path.clone();
            let (stamp, content) = cx
                .background_spawn(async move { (preview_stamp(&p), build_preview_content(&p, dark)) })
                .await;
            let content = Arc::new(content);
            let _ = this.update(cx, |this, cx| {
                // Cache it even if superseded — moving back is then instant.
                cache_preview(path, stamp, content.clone());
                if this.preview_req == req {
                    this.preview_loading = None;
                    this.preview_last = Some(content);
                }
                cx.notify();
            });
        })
        .detach();
        // Repaint once the spinner threshold passes, if still loading.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(130)).await;
            let _ = this.update(cx, |this, cx| {
                if this.preview_req == req && this.preview_loading.is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Space: show / hide the preview pane (persisted), loading the focused
    /// item's preview when it opens.
    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let mut np = prefs();
        np.preview = !np.preview;
        let on = np.preview;
        apply_prefs(np, cx);
        if on {
            let pane = self.active_pane;
            if let Some(p) = self.tab(pane).anchor.clone() {
                if self.tab(pane).remote.is_none() {
                    self.request_preview(p, cx);
                }
            }
        }
        cx.notify();
    }

    /// Scroll the preview from the file list (⌥↑ / ⌥↓): text by lines,
    /// everything else by pixels.
    fn scroll_preview(&mut self, down: bool, cx: &mut Context<Self>) {
        let step = if down { -120.0 } else { 120.0 };
        let text = self.preview_text_scroll.0.borrow().base_handle.clone();
        let pdf = self.pdf_scroll.0.borrow().base_handle.clone();
        for h in [&text, &pdf, &self.preview_scroll] {
            let o = h.offset();
            let max = h.max_offset();
            let y = (lu(o.y) + step).clamp(-lu(max.height), 0.0);
            h.set_offset(point(o.x, px(y)));
        }
        cx.notify();
    }

    /// Header of the preview: icon, name, and "kind · size · modified".
    fn render_preview_header(&self, sel: &Path) -> AnyElement {
        let t = theme();
        let is_dir = sel.is_dir();
        let sub = lookup_info(sel)
            .map(|i| {
                let mut parts = vec![i.kind.clone()];
                if !is_dir {
                    parts.push(i.size.clone());
                }
                parts.push(i.modified.clone());
                parts.join(" · ")
            })
            .unwrap_or_default();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .child(icon_element_sized(sel, is_dir, 36.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_color(rgb(t.text)).font_weight(FontWeight::SEMIBOLD).child(path_label(sel)))
                    .child(div().truncate().text_xs().text_color(rgb(t.text_dim)).child(sub)),
            )
            .into_any_element()
    }

    /// The preview itself, filling its container: the built content for
    /// `sel`, or the previous preview (dimmed) / a spinner while it loads.
    fn render_preview_body(&self, sel: &Path, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        let p = prefs();
        // Local PDFs: every page in a continuous, zoomable scroll.
        if p.preview_pages && is_pdf(sel) && self.active_tab().remote.is_none() {
            if let Some(Some(meta)) = cached_pdf_meta(sel) {
                return self.render_pdf_view(sel, meta, cx);
            }
        }
        // Remote PDFs page through the downloaded copy's pages.
        if p.preview_pages && is_pdf(sel) {
            let count = lookup_pdf_count(sel);
            let page = self.preview_page.min(count.unwrap_or(1).saturating_sub(1));
            if let Some(handle) = lookup_pdf_page(sel, page).flatten() {
                let mut body = preview_frame(img(ImageSource::Render(handle)).size_full().object_fit(ObjectFit::Contain).into_any_element(), true);
                if let Some(count) = count.filter(|&c| c > 1) {
                    body = body.child(self.pdf_pager(sel, page, count, cx));
                }
                return body.into_any_element();
            }
        }
        let loading = self.preview_loading.as_ref().filter(|(lp, _)| lp == sel);
        let (content, stale) = match cached_preview(sel) {
            Some(c) => (Some(c), false),
            None => (self.preview_last.clone().filter(|_| loading.is_some()), true),
        };
        let spinner = loading.is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(120));
        let body = match content {
            Some(c) => self.render_preview_content(sel, &c, cx),
            None if loading.is_some() => div().into_any_element(),
            None => preview_placeholder(sel, "No preview"),
        };
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().flex().flex_col().when(stale, |d| d.opacity(0.45)).child(body))
            .when(spinner, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded_full()
                                .bg(Theme::alpha(t.surface, 0xee))
                                .text_xs()
                                .text_color(rgb(t.text_muted))
                                .child("Loading preview…"),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_preview_content(&self, sel: &Path, content: &Arc<PreviewContent>, _cx: &Context<Self>) -> AnyElement {
        let t = theme();
        match &**content {
            PreviewContent::Image(handle) => {
                preview_frame(img(ImageSource::Render(handle.clone())).size_full().object_fit(ObjectFit::Contain).into_any_element(), is_pdf(sel))
                    .into_any_element()
            }
            PreviewContent::Text { lines, truncated } => {
                let n = lines.len();
                let gutter = (n.max(1).ilog10() as f32 + 1.0) * 7.5 + 10.0;
                let content = content.clone();
                let truncated = *truncated;
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .bg(rgb(t.bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .overflow_hidden()
                    .child(
                        uniform_list("preview-text", n, move |range, _, _| {
                            let PreviewContent::Text { lines, .. } = &*content else { return Vec::new() };
                            let t = theme();
                            range
                                .map(|ix| {
                                    let line = &lines[ix];
                                    let styled = StyledText::new(line.text.clone()).with_highlights(
                                        line.spans.iter().map(|(r, c)| {
                                            (r.clone(), HighlightStyle { color: Some(rgb(*c).into()), ..Default::default() })
                                        }),
                                    );
                                    div()
                                        .flex()
                                        .h(px(17.0))
                                        .text_xs()
                                        .font_family("Menlo")
                                        .whitespace_nowrap()
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(px(gutter))
                                                .pr_2()
                                                .flex()
                                                .justify_end()
                                                .text_color(rgb(t.text_dim))
                                                .child((ix + 1).to_string()),
                                        )
                                        .child(div().flex_1().min_w_0().overflow_hidden().text_color(rgb(t.text)).child(styled))
                                        .into_any_element()
                                })
                                .collect()
                        })
                        .flex_1()
                        .py_1()
                        .track_scroll(self.preview_text_scroll.clone()),
                    )
                    .when(truncated, |d| d.child(preview_note("Showing the first 1 MB")))
                    .into_any_element()
            }
            PreviewContent::Markdown(blocks) => div()
                .id("preview-md")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.preview_scroll)
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgb(t.bg))
                .border_1()
                .border_color(rgb(t.border))
                .text_sm()
                .text_color(rgb(t.text))
                .children(blocks.iter().map(render_md_block))
                .into_any_element(),
            PreviewContent::Table { rows, truncated } => {
                let mut grid = div().flex().flex_col().text_xs();
                for (r, row) in rows.iter().enumerate() {
                    let mut line = div().flex().when(r == 0, |d| d.font_weight(FontWeight::SEMIBOLD).bg(rgb(t.surface)));
                    for cell in row {
                        line = line.child(
                            div()
                                .flex_none()
                                .w(px(120.0))
                                .px_2()
                                .py_0p5()
                                .truncate()
                                .border_r_1()
                                .border_b_1()
                                .border_color(rgb(t.border))
                                .child(cell.clone()),
                        );
                    }
                    grid = grid.child(line);
                }
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .bg(rgb(t.bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .overflow_hidden()
                    .child(
                        div()
                            .id("preview-table")
                            .flex_1()
                            .min_h_0()
                            .overflow_scroll()
                            .track_scroll(&self.preview_scroll)
                            .text_color(rgb(t.text))
                            .child(grid),
                    )
                    .when(*truncated, |d| d.child(preview_note("Showing the first rows")))
                    .into_any_element()
            }
            PreviewContent::Listing { total, items, archive } => {
                let head = match (archive, total) {
                    (true, n) => format!("Archive · {}", items_label(*n)),
                    (false, 0) => "Empty folder".to_string(),
                    (false, n) => items_label(*n),
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().flex_none().text_xs().text_color(rgb(t.text_dim)).child(head))
                    .child(
                        div()
                            .id("preview-listing")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.preview_scroll)
                            .flex()
                            .flex_col()
                            .children(items.iter().map(|(name, is_dir)| {
                                let icon_path = if *archive { PathBuf::from(name) } else { sel.join(name) };
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .h(px(22.0))
                                    .child(icon_element_sized(&icon_path, *is_dir, 16.0))
                                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(rgb(t.text)).child(name.clone()))
                            }))
                            .when(items.len() < *total, |d| {
                                d.child(div().text_xs().text_color(rgb(t.text_dim)).child(format!("…and {} more", total - items.len())))
                            }),
                    )
                    .into_any_element()
            }
            PreviewContent::Media { poster, video, playable, details } => {
                let live = *playable && self.media_target().as_deref() == Some(sel);
                let (path, video) = (sel.to_path_buf(), *video);
                // The slot the native player is positioned over each frame.
                let slot = div()
                    .relative()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(0x000000))
                    // Video: take the free height and no more — a tall
                    // (portrait) poster must not stretch the slot past the
                    // pane, or the native player positioned over it runs off
                    // the bottom. The poster is letterboxed inside instead.
                    .when(video, |d| d.flex_1().min_h(px(120.0)).h_0())
                    .when(!video, |d| d.flex_none().h(px(46.0)))
                    .when_some(poster.clone().filter(|_| video), |d, p| {
                        d.child(
                            img(ImageSource::Render(p))
                                .absolute()
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                    })
                    .when(live, |d| {
                        d.child(
                            gpui::canvas(
                                move |b, window, _| {
                                    if let Some(v) = ns_view_ptr(window) {
                                        let o = b.origin;
                                        let sz = b.size;
                                        media_show(v, &path, video, (f32::from(o.x), f32::from(o.y), f32::from(sz.width), f32::from(sz.height)));
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                    });
                let rows = div().flex_none().flex().flex_col().gap_0p5().text_xs().children(details.iter().map(|(k, v)| {
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_none().w(px(84.0)).text_color(rgb(t.text_dim)).child(k.clone()))
                        .child(div().flex_1().min_w_0().truncate().text_color(rgb(t.text)).child(v.clone()))
                }));
                let note = (!*playable).then(|| preview_note("This format can’t play here — open it in its app"));
                let mut col = div().flex_1().min_h_0().flex().flex_col().gap_3();
                if !video {
                    // Audio: artwork (or the icon) above the player bar.
                    col = col.child(
                        div().flex_1().min_h_0().flex().items_center().justify_center().child(match poster.clone() {
                            Some(p) => div().size_full().max_w(px(320.0)).max_h(px(320.0)).child(img(ImageSource::Render(p)).size_full().object_fit(ObjectFit::Contain)).into_any_element(),
                            None => icon_element_sized(sel, false, 128.0),
                        }),
                    );
                }
                col.child(slot).children(note).child(rows).into_any_element()
            }
            PreviewContent::Nothing => preview_placeholder(sel, "No preview"),
        }
    }

    /// The media file whose native player should be live right now: the
    /// active tab's focused file, while the preview shows it and no gpui
    /// overlay is open (a native view would draw over it).
    fn media_target(&self) -> Option<PathBuf> {
        let p = prefs();
        let overlay = self.context_menu.is_some()
            || self.palette_open
            || self.confirm_delete.is_some()
            || self.info_panel.is_some()
            || self.batch_rename.is_some()
            || self.shortcut_help.is_some()
            || self.server_dialog.is_some()
            || self.sidebar_menu.is_some()
            || self.group_dialog.is_some()
            || self.sort_menu.is_some()
            || self.ssh_ask;
        let tab = self.active_tab();
        if !p.preview || overlay || tab.remote.is_some() || tab.view == ViewMode::Gallery {
            return None;
        }
        let a = tab.anchor.clone()?;
        media_kind(&a)?;
        Some(a)
    }

    // ----- PDF continuous view -----

    /// Read a PDF's page count / page size in the background (once per mtime).
    fn ensure_pdf_meta(&self, path: PathBuf, cx: &mut Context<Self>) {
        if cached_pdf_meta(&path).is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let (mtime, meta) = cx
                .background_spawn(async move { (fs::metadata(&p).ok().and_then(|m| m.modified().ok()), pdf_meta(&p)) })
                .await;
            let _ = this.update(cx, |_, cx| {
                PDF_META.with(|m| m.borrow_mut().insert(path, (mtime, meta)));
                cx.notify();
            });
        })
        .detach();
    }

    /// Render one page at `width` px in the background, once.
    fn ensure_pdf_page_at(&self, path: PathBuf, page: usize, width: u32, cx: &mut Context<Self>) {
        let key = (path, page, width);
        if !PDF_INFLIGHT.with(|f| f.borrow_mut().insert(key.clone())) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let k = key.clone();
            let img = cx.background_spawn(async move { render_pdf_page_cg(&k.0, k.1, k.2) }).await;
            let _ = this.update(cx, |_, cx| {
                PDF_INFLIGHT.with(|f| f.borrow_mut().remove(&key));
                if let Some(img) = img {
                    cache_pdf_page(key, img);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// ⌘= / ⌘- / ⌘0: zoom the PDF preview (1.0 = fit width).
    fn zoom_pdf(&mut self, step: i32, cx: &mut Context<Self>) {
        const LEVELS: [f32; 9] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0];
        let cur = LEVELS.iter().position(|z| (*z - self.pdf_zoom).abs() < 0.01).unwrap_or(2) as i32;
        self.pdf_zoom = if step == 0 { 1.0 } else { LEVELS[(cur + step).clamp(0, LEVELS.len() as i32 - 1) as usize] };
        cx.notify();
    }

    /// Every page of a PDF in one continuous, lazily rendered scroll, with a
    /// zoom pill (− 100% + Fit) and the current page number.
    fn render_pdf_view(&self, sel: &Path, meta: PdfMeta, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        let view_w = PDF_VIEW_W.with(|w| w.get()).max(200.0);
        let page_w = ((view_w - 20.0) * self.pdf_zoom).max(80.0);
        let page_h = page_w * (meta.h / meta.w) as f32;
        let item_h = page_h + 10.0;
        let width_px = pdf_width_bucket(page_w);
        let scrolled = -lu(self.pdf_scroll.0.borrow().base_handle.offset().y);
        let current = ((scrolled + item_h * 0.4) / item_h).floor().max(0.0) as usize + 1;
        let path = sel.to_path_buf();
        let list = uniform_list(
            "pdf-pages",
            meta.count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| {
                        let (img, sharp) = cached_pdf_page(&path, ix, width_px);
                        if !sharp {
                            this.ensure_pdf_page_at(path.clone(), ix, width_px, cx);
                        }
                        let page = div()
                            .w(px(page_w))
                            .h(px(page_h))
                            .bg(rgb(0xffffff))
                            .shadow_sm()
                            .when_some(img, |d, img| d.child(img_el(img)));
                        div().w_full().h(px(item_h)).flex().justify_center().pt(px(5.0)).child(page).into_any_element()
                    })
                    .collect()
            }),
        )
        .w(px(page_w + 20.0))
        .h_full()
        .track_scroll(self.pdf_scroll.clone());
        let btn = |id: &'static str, label: String| {
            div()
                .id(id)
                .px_1p5()
                .rounded_full()
                .cursor_pointer()
                .text_color(rgba(0xffffffee))
                .hover(|s| s.bg(rgba(0xffffff33)))
                .child(label)
        };
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .rounded_md()
            .bg(Theme::alpha(t.text, 0x10))
            .overflow_hidden()
            // Measure the view so pages lay out at "fit width".
            .child(
                gpui::canvas(move |b, _, _| PDF_VIEW_W.with(|w| w.set(lu(b.size.width))), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .id("pdf-hscroll")
                    .size_full()
                    .when(self.pdf_zoom > 1.0, |d| d.overflow_x_scroll())
                    .flex()
                    .when(self.pdf_zoom <= 1.0, |d| d.justify_center())
                    .child(list),
            )
            .child(
                div().absolute().bottom_2().left_0().right_0().flex().justify_center().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgba(0x000000b0))
                        .text_xs()
                        .child(div().px_1().text_color(rgba(0xffffffcc)).child(format!("{} / {}", current.min(meta.count), meta.count)))
                        .child(btn("pdf-zoom-out", "−".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_pdf(-1, cx))))
                        .child(div().text_color(rgba(0xffffffdd)).child(format!("{}%", (self.pdf_zoom * 100.0).round())))
                        .child(btn("pdf-zoom-in", "+".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_pdf(1, cx))))
                        .child(btn("pdf-zoom-fit", "Fit".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_pdf(0, cx)))),
                ),
            )
            .into_any_element()
    }

    /// The ‹ 2 / 14 › pager over a PDF preview.
    fn pdf_pager(&self, sel: &Path, page: usize, count: usize, cx: &Context<Self>) -> AnyElement {
        let prev_sel = sel.to_path_buf();
        let next_sel = sel.to_path_buf();
        let pager_btn = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .px_1p5()
                .rounded_full()
                .cursor_pointer()
                .text_color(if enabled { rgba(0xffffffff) } else { rgba(0xffffff44) })
                .when(enabled, |s| s.hover(|s| s.bg(rgba(0xffffff33))))
                .child(label)
        };
        div()
            .absolute()
            .bottom_2()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py_0p5()
                    .rounded_full()
                    .bg(rgba(0x000000aa))
                    .text_xs()
                    .child(pager_btn("pdf-prev", "‹", page > 0).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.preview_page > 0 {
                            this.preview_page -= 1;
                            let pg = this.preview_page;
                            this.ensure_pdf_page(prev_sel.clone(), pg, cx);
                            if pg > 0 {
                                this.ensure_pdf_page(prev_sel.clone(), pg - 1, cx);
                            }
                            cx.notify();
                        }
                    })))
                    .child(div().text_color(rgba(0xffffffdd)).child(format!("{} / {}", page + 1, count)))
                    .child(pager_btn("pdf-next", "›", page + 1 < count).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let count = lookup_pdf_count(&next_sel).unwrap_or(1);
                        if this.preview_page + 1 < count {
                            this.preview_page += 1;
                            let pg = this.preview_page;
                            this.ensure_pdf_page(next_sel.clone(), pg, cx);
                            if pg + 1 < count {
                                this.ensure_pdf_page(next_sel.clone(), pg + 1, cx);
                            }
                            cx.notify();
                        }
                    }))),
            )
            .into_any_element()
    }

    /// The Information rows (when that feature is on).
    fn render_info_rows(&self, sel: &Path) -> AnyElement {
        let t = theme();
        let Some(info) = lookup_info(sel) else {
            return div().text_xs().text_color(rgb(t.text_dim)).child("Loading…").into_any_element();
        };
        let mut rows = div().flex().flex_col().gap_1();
        rows = rows.child(info_row("Kind", &info.kind));
        rows = rows.child(info_row("Size", &info.size));
        rows = rows.child(info_row("Created", &info.created));
        rows = rows.child(info_row("Modified", &info.modified));
        rows = rows.child(info_row("Last opened", &info.accessed));
        if let Some(d) = &info.dimensions {
            rows = rows.child(info_row("Dimensions", d));
        }
        if let Some(c) = &info.color {
            rows = rows.child(info_row("Color", c));
        }
        if let Some(s) = &info.signed {
            rows = rows.child(info_row("Signature", s));
        }
        rows.into_any_element()
    }

    /// Header + preview + (optional) info, filling the given container.
    fn render_preview_stack(&self, sel: &Path, show_preview: bool, cx: &Context<Self>) -> gpui::Div {
        let p = prefs();
        let mut stack = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.render_preview_header(sel));
        if show_preview {
            stack = stack.child(self.render_preview_body(sel, cx));
        }
        if p.info {
            stack = stack.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(settings_title("Information"))
                    .child(self.render_info_rows(sel)),
            );
        }
        stack
    }

    /// The floating "why this name won't work" pill shown over `pane` while an
    /// in-progress rename there has an invalid name.
    fn rename_error_pill(&self, pane: usize) -> Option<AnyElement> {
        let r = self.rename.as_ref()?;
        if r.pane != pane {
            return None;
        }
        let msg = self.rename_error()?;
        let t = theme();
        Some(
            div()
                .absolute()
                .bottom(px(16.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(Theme::alpha(t.surface, 0xf2))
                        .border_1()
                        .border_color(rgb(RENAME_ERR_COLOR))
                        .shadow_lg()
                        .text_color(rgb(RENAME_ERR_COLOR))
                        .child("⚠")
                        .child(div().text_color(rgb(t.text)).child(msg)),
                )
                .into_any_element(),
        )
    }

    /// The right-hand inspector: preview and/or information for the focused
    /// item, as a resizable pane (drag its left edge). `None` when neither
    /// feature is on, nothing is focused, or the view shows the preview
    /// itself (Gallery, and Column view's preview column).
    fn render_inspector(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = prefs();
        let view = self.active_tab().view;
        let show_preview = p.preview && view != ViewMode::Gallery;
        if (!show_preview && !p.info) || (p.preview && view == ViewMode::Columns) {
            return None;
        }
        let sel = self.active_tab().anchor.clone()?;
        let t = theme();
        let dragging = self.preview_drag.is_some();
        Some(
            div()
                .id("inspector")
                .relative()
                .flex_none()
                .w(px(self.preview_w))
                .h_full()
                .flex()
                .flex_col()
                .p_4()
                .bg(rgb(t.sidebar))
                .border_l_1()
                .border_color(rgb(t.border))
                .child(self.render_preview_stack(&sel, show_preview, cx))
                // Resize grip along the left edge.
                .child(
                    div()
                        .id("inspector-grip")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-3.0))
                        .w(px(6.0))
                        .cursor(CursorStyle::ResizeLeftRight)
                        .when(dragging, |d| d.bg(Theme::alpha(t.accent, 0x55)))
                        .hover(|d| d.bg(Theme::alpha(t.accent, 0x33)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                if ev.click_count >= 2 {
                                    this.preview_w = PREVIEW_W_DEFAULT;
                                } else {
                                    this.preview_drag = Some((lu(ev.position.x), this.preview_w));
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Drag the inspector's left edge: wider to the left, within limits.
    fn update_preview_drag(&mut self, x: f32, cx: &mut Context<Self>) {
        if let Some((start_x, start_w)) = self.preview_drag {
            self.preview_w = (start_w - (x - start_x)).clamp(260.0, 1100.0);
            cx.notify();
        }
    }

    /// The sidebar's on-screen width: the fixed icon rail when collapsed,
    /// otherwise the user's width, held to a share of the window so a narrow
    /// window still leaves the listing usable (the stored width is kept).
    fn sidebar_width(&self, window: &Window) -> f32 {
        if prefs().sidebar_collapsed {
            return SIDEBAR_COLLAPSED_W;
        }
        self.sidebar_w.min(sidebar_max_w(window))
    }

    /// The resize grip on the expanded sidebar's right edge: drag to resize,
    /// double-click to restore the default width. Straddles the border.
    fn render_sidebar_grip(&self, width: f32, cx: &Context<Self>) -> Option<AnyElement> {
        if prefs().sidebar_collapsed {
            return None;
        }
        let t = theme();
        let dragging = self.sidebar_drag.is_some();
        Some(
            div()
                .id("sidebar-grip")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(width - 3.0))
                .w(px(6.0))
                .cursor(CursorStyle::ResizeLeftRight)
                .when(dragging, |d| {
                    d.bg(Theme::alpha(t.accent, 0x55))
                        // Keep the resize cursor while the pointer runs ahead
                        // of the grip during a fast drag.
                        .child(
                            gpui::canvas(
                                |_, _, _| {},
                                |_, _, window, _| window.set_window_cursor_style(CursorStyle::ResizeLeftRight),
                            )
                            .size_full(),
                        )
                })
                .hover(|d| d.bg(Theme::alpha(t.accent, 0x33)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if ev.click_count >= 2 {
                            this.sidebar_drag = None;
                            this.sidebar_w = SIDEBAR_W_DEFAULT;
                            this.save_session();
                        } else {
                            // Continue from the width as shown (it may be held
                            // below the stored one by a narrow window).
                            this.sidebar_drag = Some((lu(ev.position.x), width));
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    /// Drag the sidebar's right edge: wider to the right, within limits.
    fn update_sidebar_drag(&mut self, x: f32, window: &Window, cx: &mut Context<Self>) {
        if let Some((start_x, start_w)) = self.sidebar_drag {
            let w = (start_w + (x - start_x)).clamp(SIDEBAR_W_MIN, sidebar_max_w(window));
            if w != self.sidebar_w {
                self.sidebar_w = w;
                cx.notify();
            }
        }
    }

    // ----- terminal mode (the bottom command bar) -----

    /// Append a line to the terminal scrollback, capped to a sane length.
    fn term_push(&mut self, line: impl Into<String>) {
        self.term_output.push(line.into());
        let n = self.term_output.len();
        if n > 400 {
            self.term_output.drain(0..n - 400);
        }
    }

    /// Run the current terminal input against the active pane's directory.
    fn run_term_command(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let cwd = self.tab(pane).current_dir.clone();
        let cmd = self.term_input.trim().to_string();
        self.term_input.clear();
        if cmd.is_empty() {
            return;
        }
        self.term_push(format!("{} ❯ {}", path_label(&cwd), cmd));

        if cmd == "clear" {
            self.term_output.clear();
            cx.notify();
            return;
        }

        // `cd` navigates the explorer instead of spawning a shell.
        if cmd == "cd" || cmd.starts_with("cd ") {
            let arg = cmd[2..].trim();
            let target = resolve_dir(&cwd, arg);
            if target.is_dir() {
                self.navigate_in(pane, target, cx);
            } else {
                self.term_push(format!("cd: no such directory: {arg}"));
                cx.notify();
            }
            return;
        }

        // Everything else runs in a shell, rooted at the current directory.
        let output = Command::new("sh")
            .arg("-lc")
            .arg(&cmd)
            .current_dir(&cwd)
            .output();
        match output {
            Ok(out) => {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    self.term_push(line.to_string());
                }
                for line in String::from_utf8_lossy(&out.stderr).lines() {
                    self.term_push(line.to_string());
                }
            }
            Err(e) => self.term_push(format!("error: {e}")),
        }
        // The command may have changed the directory contents.
        self.refresh_pane(pane, cx);
        self.term_scroll.set_offset(point(px(0.0), px(-1e6)));
        cx.notify();
    }

    /// Tab-completion for the terminal input: completes the last token against
    /// directory entries (and built-in commands for the first token).
    fn term_autocomplete(&mut self, cx: &mut Context<Self>) {
        let cwd = self.tab(self.active_pane).current_dir.clone();
        let input = self.term_input.clone();
        let (prefix, last) = match input.rfind(' ') {
            Some(i) => (input[..=i].to_string(), input[i + 1..].to_string()),
            None => (String::new(), input.clone()),
        };
        let is_command = prefix.is_empty();

        // Split the last token into a base directory and a partial name.
        let (base, partial) = match last.rfind('/') {
            Some(i) => (resolve_dir(&cwd, &last[..=i]), last[i + 1..].to_string()),
            None => (cwd.clone(), last.clone()),
        };

        let mut cands: Vec<(String, bool)> = list_dir_names(&base)
            .into_iter()
            .filter(|(n, _)| n.to_lowercase().starts_with(&partial.to_lowercase()))
            .collect();
        if is_command && last.rfind('/').is_none() {
            for c in ["cd", "ls", "clear", "mkdir", "rm", "cp", "mv", "open", "cat", "grep", "git"] {
                if c.starts_with(&partial) {
                    cands.push((c.to_string(), false));
                }
            }
        }
        if cands.is_empty() {
            return;
        }

        // Complete to the longest common prefix of the candidates.
        let common = longest_common_prefix(cands.iter().map(|(n, _)| n.as_str()));
        let base_str = match last.rfind('/') {
            Some(i) => last[..=i].to_string(),
            None => String::new(),
        };
        if cands.len() == 1 {
            let (name, is_dir) = &cands[0];
            let suffix = if *is_dir { "/" } else { "" };
            self.term_input = format!("{prefix}{base_str}{name}{suffix}");
        } else {
            if common.len() > partial.len() {
                self.term_input = format!("{prefix}{base_str}{common}");
            }
            // Show the options.
            let names: Vec<String> = cands.iter().map(|(n, _)| n.clone()).take(40).collect();
            self.term_push(names.join("    "));
        }
        cx.notify();
    }

    /// Keystrokes while the terminal input is focused.
    fn handle_term_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        match ks.key.as_str() {
            "escape" => {
                self.term_focused = false;
                cx.notify();
            }
            "enter" => self.run_term_command(cx),
            "tab" => self.term_autocomplete(cx),
            "backspace" => {
                self.term_input.pop();
                cx.notify();
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.term_input.push_str(t.trim());
                    cx.notify();
                }
            }
            _ => {
                if cmd {
                    return;
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    /// The bottom terminal-mode bar: scrollback + a prompt input line.
    fn render_terminal_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let cwd = path_label(&self.active_tab().current_dir);
        let focused = self.term_focused;

        let mut bar = div()
            .id("terminal-bar")
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .bg(rgb(t.sidebar))
            .border_t_1()
            .border_color(rgb(if focused { t.accent } else { t.border }))
            .text_color(rgb(t.text))
            .font_family("monospace")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.term_focused = true;
                    window.focus(&this.focus);
                    cx.notify();
                }),
            );

        // Scrollback — only when the history toggle is on and there's output.
        if prefs().term_history && !self.term_output.is_empty() {
            let lines: Vec<AnyElement> = self
                .term_output
                .iter()
                .map(|l| {
                    div()
                        .text_xs()
                        .text_color(rgb(t.text_muted))
                        .child(l.clone())
                        .into_any_element()
                })
                .collect();
            bar = bar.child(
                div()
                    .id("terminal-out")
                    .max_h(px(140.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.term_scroll)
                    .px_3()
                    .py_1()
                    .flex()
                    .flex_col()
                    .children(lines),
            );
        }

        // Prompt line.
        bar.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgb(t.border))
                .child(div().flex_none().text_color(rgb(t.accent)).child(format!("{cwd} ❯")))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(if self.term_input.is_empty() && !focused {
                            "Type a command… (cd to navigate, Tab to autocomplete)".to_string()
                        } else if focused {
                            format!("{}\u{2502}", self.term_input)
                        } else {
                            self.term_input.clone()
                        }),
                ),
        )
    }

    /// The floating filter box, anchored bottom-right while find is active.
    fn render_find_box(&self, pane: usize, query: &str) -> impl IntoElement {
        let t = theme();
        let tab = self.tab(pane);
        let count = tab.find_results.len();
        // Operator awareness: colour the label when filters are active, and show
        // a "searching…" state while a content: query resolves via Spotlight.
        let fq = FilterQuery::parse(query);
        let filtered = fq.has_local_filters() || fq.content.is_some();
        let content_pending = fq
            .content
            .as_deref()
            .is_some_and(|term| tab.content_for.as_deref() != Some(term));
        // The editable text: placeholder, a highlighted selection span, or the
        // text split around a static caret at the cursor.
        let field = if query.is_empty() {
            div()
                .min_w(px(80.0))
                .text_color(rgb(t.text_dim))
                .child("filter…  kind: ext: size: date: content:")
        } else if let Some((lo, hi)) = self.find_sel(pane) {
            let (bl, bh) = (char_byte(query, lo), char_byte(query, hi));
            div()
                .flex()
                .items_center()
                .min_w(px(80.0))
                .child(div().flex_none().child(query[..bl].to_string()))
                .child(
                    div()
                        .flex_none()
                        .bg(Theme::alpha(t.accent, 0x66))
                        .rounded_sm()
                        .child(query[bl..bh].to_string()),
                )
                .child(div().flex_none().child(query[bh..].to_string()))
        } else {
            let cursor = tab.find_cursor.min(query.chars().count());
            let b = char_byte(query, cursor);
            div()
                .flex()
                .items_center()
                .min_w(px(80.0))
                .child(div().flex_none().child(query[..b].to_string()))
                .child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))
                .child(div().flex_none().child(query[b..].to_string()))
        };
        div()
            .absolute()
            .bottom(px(16.0))
            .right(px(16.0))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .bg(Theme::alpha(t.surface, 0xf2))
            .border_1()
            .border_color(rgb(t.accent))
            .shadow_lg()
            .text_color(rgb(t.text))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(if filtered { t.accent } else { t.text_muted }))
                    .child("Filter"),
            )
            .child(field)
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(t.text_muted))
                    .text_xs()
                    .child(if content_pending {
                        "searching…".to_string()
                    } else {
                        format!("{count}")
                    }),
            )
    }

    /// Bottom-right filter affordance for a pane. When a find is active it shows
    /// the live editable box; otherwise it shows a compact, clickable "Filter"
    /// pill so mouse users can start filtering without pressing "/".
    fn render_filter_box(&self, pane: usize, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        match self.tab(pane).find_query.clone() {
            Some(q) => self.render_find_box(pane, &q).into_any_element(),
            // The always-on pill can be hidden in Settings; "/" still opens it.
            None if !prefs().show_filter_button => gpui::Empty.into_any_element(),
            None => div()
                .id(("filter-pill", pane))
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .py_1()
                .rounded_lg()
                .cursor_pointer()
                .bg(Theme::alpha(t.surface, 0xe6))
                .border_1()
                .border_color(rgb(t.border_strong))
                .shadow_lg()
                .text_color(rgb(t.text_muted))
                .hover(|s| s.text_color(rgb(t.text)).border_color(rgb(t.accent)))
                .child(div().flex_none().text_xs().child("🔍"))
                .child(div().flex_none().child("Filter"))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.active_pane = pane;
                    this.open_find(pane, cx);
                    window.focus(&this.focus);
                }))
                .into_any_element(),
        }
    }

    /// Build macOS file-type icons for the current directory off the render
    /// thread, one file-type at a time, yielding between each so scrolling stays
    /// smooth. Until an icon is ready the row shows the emoji placeholder.
    fn prewarm_icons(&self, cx: &mut Context<Self>) {
        let mut seen: HashSet<String> = HashSet::new();
        let mut jobs: Vec<(String, PathBuf)> = Vec::new();
        ICON_CACHE.with(|cache| {
            let cache = cache.borrow();
            let mut has_dir = false;
            // Warm icons for the active tab of every visible pane.
            for pane in &self.panes {
                let tab = pane.active_tab();
                for entry in &tab.entries {
                    if entry.is_dir {
                        has_dir = true;
                        continue;
                    }
                    let path = tab.current_dir.join(&entry.name);
                    if let Some(key) = icon_key(&path) {
                        // Skip types we've already built or already queued.
                        if cache.contains_key(&key) || !seen.insert(key.clone()) {
                            continue;
                        }
                        jobs.push((key, path));
                    }
                }
            }
            // The shared generic folder icon, built once for all directories.
            if has_dir && !cache.contains_key(FOLDER_KEY) {
                jobs.push((FOLDER_KEY.to_string(), folder_dir_path()));
            }
        });
        if jobs.is_empty() {
            return;
        }

        cx.spawn(async move |this, cx| {
            for (key, path) in jobs {
                // An active icon pack overrides the macOS icon. Pack images are
                // read + decoded entirely off the main thread.
                let built = if let Some(pack_file) = pack_icon_path(&key) {
                    cx.background_spawn(async move { decode_image_file(&pack_file) })
                        .await
                } else {
                    // AppKit's icon fetch must stay on the main thread (calling it
                    // off-main can deadlock), but it's the cheap part. The heavy
                    // decode/resize runs on a background thread.
                    let tiff = icon_tiff(&path);
                    match tiff {
                        Some(t) => cx.background_spawn(async move { decode_icon(&t) }).await,
                        None => None,
                    }
                };
                ICON_CACHE.with(|cache| {
                    cache.borrow_mut().insert(key, built);
                });
                // Repaint so the freshly-built icon appears; stop if the view
                // is gone. (The decode already happened off-thread above.)
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Move bookmark `from` to position `to` (drag-and-drop / Move Up / Down).
    fn move_bookmark(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.bookmarks.len() || from == to {
            return;
        }
        let item = self.bookmarks.remove(from);
        let to = to.min(self.bookmarks.len());
        self.bookmarks.insert(to, item);
        write_path_list("bookmarks.txt", &self.bookmarks);
        cx.notify();
    }

    /// Pin the current directory to bookmarks (no-op if already pinned).
    fn add_bookmark(&mut self, cx: &mut Context<Self>) {
        let dir = self.active_tab().current_dir.clone();
        self.bookmark_path(dir, cx);
    }

    /// Pin an arbitrary path (file or folder) to the Bookmarks section.
    fn bookmark_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.bookmarks.iter().any(|b| b == &path) {
            self.bookmarks.push(path);
            write_path_list("bookmarks.txt", &self.bookmarks);
            cx.notify();
        }
    }

    /// Whether `path` is the target of the currently-open right-click menu
    /// (so its row can keep the hovered look while the menu is up).
    fn is_ctx_target(&self, path: &Path) -> bool {
        self.context_menu
            .as_ref()
            .and_then(|m| m.target.as_ref())
            .is_some_and(|(p, _)| p.as_path() == path)
    }

    /// Remove a bookmark (from the right-click "Remove Bookmark" action).
    fn remove_bookmark(&mut self, path: &Path, cx: &mut Context<Self>) {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|b| b != path);
        if self.bookmarks.len() != before {
            write_path_list("bookmarks.txt", &self.bookmarks);
            cx.notify();
        }
    }

    // ----- sidebar groups -----

    /// Open the "New Group" naming dialog.
    fn open_group_dialog(&mut self, cx: &mut Context<Self>) {
        self.sidebar_menu = None;
        self.group_dialog = Some(String::new());
        cx.notify();
    }

    /// Create a group with the given name (ignored if blank or a duplicate).
    fn create_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if !name.is_empty() && !self.groups.iter().any(|g| g.name == name) {
            self.groups.push(Group { name, paths: Vec::new() });
            save_groups(&self.groups);
        }
        self.group_dialog = None;
        cx.notify();
    }

    /// Delete a group entirely.
    fn delete_group(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.groups.len() {
            self.groups.remove(idx);
            save_groups(&self.groups);
            cx.notify();
        }
    }

    /// Add a path (file or folder) to a group.
    fn add_to_group(&mut self, idx: usize, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(g) = self.groups.get_mut(idx) {
            if !g.paths.contains(&path) {
                g.paths.push(path);
                save_groups(&self.groups);
                cx.notify();
            }
        }
    }

    /// Remove a path from a group.
    fn remove_from_group(&mut self, idx: usize, path: &Path, cx: &mut Context<Self>) {
        if let Some(g) = self.groups.get_mut(idx) {
            let before = g.paths.len();
            g.paths.retain(|p| p != path);
            if g.paths.len() != before {
                save_groups(&self.groups);
                cx.notify();
            }
        }
    }

    /// Eject the volume at `vol` off the main thread. Panes showing a folder on
    /// it move to the home folder first, so Shuffle itself doesn't hold it busy.
    fn eject_volume(&mut self, vol: PathBuf, cx: &mut Context<Self>) {
        let name = path_label(&vol);
        let keep_active = self.active_pane;
        for pane in 0..self.panes.len() {
            let t = self.tab(pane);
            if t.remote.is_none() && t.current_dir.starts_with(&vol) {
                self.navigate_in(pane, home_dir(), cx);
            }
        }
        self.active_pane = keep_active;
        clear_column_cache();
        self.set_notice_sticky(format!("Ejecting \u{201c}{name}\u{201d}\u{2026}"), cx);
        cx.spawn(async move |this, cx| {
            let target = vol.clone();
            // Rescan the sidebar now rather than on the next 2 s refresh.
            let res = cx
                .background_spawn(async move {
                    let r = eject_mount(&target);
                    rescan_sidebar_now();
                    r
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(()) => this.set_notice(format!("Ejected \u{201c}{name}\u{201d}"), cx),
                    Err(e) => this.set_notice(format!("Couldn\u{2019}t eject \u{201c}{name}\u{201d}: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_sidebar_menu(&mut self, x: f32, y: f32, target: SidebarTarget, cx: &mut Context<Self>) {
        self.sidebar_menu = Some((x, y, target));
        cx.notify();
    }

    fn close_sidebar_menu(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_menu.take().is_some() {
            cx.notify();
        }
    }

    fn handle_group_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd = ks.modifiers.platform;
        match ks.key.as_str() {
            "escape" => {
                self.group_dialog = None;
                cx.notify();
            }
            "enter" => {
                if let Some(name) = self.group_dialog.clone() {
                    self.create_group(&name, cx);
                }
            }
            "backspace" => {
                if let Some(s) = self.group_dialog.as_mut() {
                    s.pop();
                }
                cx.notify();
            }
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    if let Some(s) = self.group_dialog.as_mut() {
                        s.push_str(t.trim());
                    }
                    cx.notify();
                }
            }
            _ => {
                if cmd {
                    return;
                }
                // Characters arrive via the text input handler (so macOS
                // can compose dead keys / IME input); nothing to do here.
            }
        }
    }

    /// Toggle whether a sidebar section (by title) is collapsed, and persist it.
    fn toggle_section(&mut self, title: String, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(&title) {
            self.collapsed_sections.insert(title);
        }
        let list: Vec<String> = self.collapsed_sections.iter().cloned().collect();
        write_string_list("collapsed_sections.txt", &list);
        cx.notify();
    }

    /// A collapsible section header: a ▾/▸ arrow + title that toggles the
    /// section, plus an optional trailing element (e.g. the Bookmarks "+").
    fn section_header_el(
        &self,
        title: &'static str,
        trailing: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = theme();
        let is_col = self.collapsed_sections.contains(title);
        let arrow = if is_col { "▸" } else { "▾" };
        let title_owned = title.to_string();
        let mut row = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .pt_4()
            .pb_1()
            .child(
                div()
                    .id(SharedString::from(format!("sec-{title}")))
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(t.text_dim))
                    .hover(|s| s.text_color(rgb(t.text)))
                    .child(div().w(px(10.0)).child(arrow.to_string()))
                    .child(title.to_string())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_section(title_owned.clone(), cx);
                    })),
            );
        if let Some(tr) = trailing {
            row = row.child(tr);
        }
        row.into_any_element()
    }

    /// Push a collapsible section header (expanded sidebar) or a divider
    /// (icon-only rail). Returns whether the section's items should be rendered.
    /// Ensure a folder's subfolders are loaded into the waterfall cache. Reads
    /// the directory off the main thread; when it lands, the tree re-renders.
    fn ensure_waterfall_children(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.waterfall_children.contains_key(&dir) || self.waterfall_pending.contains(&dir) || folder_closed(&dir) {
            return;
        }
        self.waterfall_pending.insert(dir.clone());
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            let (subs, mtime) = cx.background_spawn(async move { read_subdirs(&d) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(m) = mtime {
                    this.waterfall_mtime.insert(dir.clone(), m);
                }
                this.waterfall_children.insert(dir.clone(), subs);
                this.waterfall_pending.remove(&dir);
                cx.notify();
            });
        })
        .detach();
    }

    /// Make sure every folder the tree will render has its children loading —
    /// the root, each expanded folder's children, and one level beyond the
    /// visible frontier so we know which rows get a disclosure triangle.
    /// Called each render, before the tree is built (which only has `&self`).
    fn ensure_waterfall_loaded(&mut self, cx: &mut Context<Self>) {
        if !prefs().waterfall || prefs().sidebar_collapsed {
            return;
        }
        // The waterfall is local-only; remote tabs have no cheap subdir listing.
        if self.active_tab().remote.is_some() {
            return;
        }
        let root = self.active_tab().current_dir.clone();
        self.waterfall_prefetch(root, cx);
    }

    /// Load `dir`'s children, and — so every visible row knows whether to show a
    /// triangle — each child's children too. Recurse only into expanded folders.
    fn waterfall_prefetch(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.ensure_waterfall_children(dir.clone(), cx);
        let Some(children) = self.waterfall_children.get(&dir).cloned() else {
            return; // still loading; we'll prefetch its children next frame
        };
        for child in children {
            if self.waterfall_expanded.contains(&child) {
                self.waterfall_prefetch(child, cx);
            } else {
                // One level ahead: enough to know if it has subfolders.
                self.ensure_waterfall_children(child, cx);
            }
        }
    }

    /// Expand or collapse a folder in the waterfall tree.
    fn toggle_waterfall(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.waterfall_expanded.contains(&dir) {
            self.waterfall_expanded.remove(&dir);
        } else {
            self.waterfall_expanded.insert(dir.clone());
            self.ensure_waterfall_children(dir, cx);
        }
        cx.notify();
    }

    /// Watcher hook: re-stat every cached waterfall folder and invalidate any
    /// whose mtime changed, so the tree live-refreshes when files appear or
    /// disappear. Runs off the main thread; returns true if anything changed.
    fn refresh_waterfall(&mut self, cx: &mut Context<Self>) {
        if !(prefs().waterfall || prefs().explorer_tree) || self.waterfall_mtime.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = self.waterfall_mtime.keys().cloned().collect();
        cx.spawn(async move |this, cx| {
            let sampled = paths.clone();
            let stats = cx
                .background_spawn(async move {
                    sampled
                        .iter()
                        .map(|d| fs::metadata(d).ok().and_then(|m| m.modified().ok()))
                        .collect::<Vec<Option<SystemTime>>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let mut dirty = false;
                for (dir, cur) in paths.into_iter().zip(stats) {
                    match (this.waterfall_mtime.get(&dir).copied(), cur) {
                        // Folder changed on disk: drop the cache so the next
                        // render reloads it via `ensure_waterfall_children`.
                        (Some(prev), Some(now)) if prev != now => {
                            this.waterfall_children.remove(&dir);
                            this.waterfall_mtime.remove(&dir);
                            dirty = true;
                        }
                        // Folder vanished: forget it entirely.
                        (Some(_), None) => {
                            this.waterfall_children.remove(&dir);
                            this.waterfall_mtime.remove(&dir);
                            this.waterfall_expanded.remove(&dir);
                            this.tree_expanded.retain(|(_, p)| p != &dir);
                            dirty = true;
                        }
                        _ => {}
                    }
                }
                if dirty {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Append the waterfall folder tree (rooted at the active dir) to `items`.
    fn render_waterfall(
        &self,
        items: &mut Vec<AnyElement>,
        key: &mut usize,
        current: &Path,
        cx: &Context<Self>,
    ) {
        let root = self.active_tab().current_dir.clone();
        items.push(self.section_header_el("WATERFALL", None, cx));
        if self.collapsed_sections.contains("WATERFALL") {
            return;
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        self.waterfall_rows(&root, 0, key, current, &mut rows, cx);
        if rows.is_empty() {
            items.push(empty_hint("No subfolders").into_any_element());
        } else {
            items.append(&mut rows);
        }
    }

    /// Depth-first: render each subfolder of `dir`, recursing into expanded ones
    /// so children appear indented directly beneath their parent.
    fn waterfall_rows(
        &self,
        dir: &Path,
        depth: usize,
        key: &mut usize,
        current: &Path,
        out: &mut Vec<AnyElement>,
        cx: &Context<Self>,
    ) {
        let Some(children) = self.waterfall_children.get(dir) else {
            return;
        };
        let t = theme();
        for child in children {
            *key += 1;
            let expanded = self.waterfall_expanded.contains(child);
            let active = child.as_path() == current;
            let label = path_label(child);
            let indent = 8.0 + depth as f32 * 12.0;
            // Only folders with subfolders get a triangle. `None` means the
            // child's listing hasn't loaded yet (prefetch fills it in shortly),
            // so we show a spacer to avoid a triangle that flips to nothing.
            let has_subdirs = self
                .waterfall_children
                .get(child)
                .map(|v| !v.is_empty())
                .unwrap_or(false);

            let toggle_target = child.clone();
            let nav_target = child.clone();
            let mut row = div()
                .id(("wf", *key))
                .flex()
                .items_center()
                .gap_1()
                .mx_2()
                .py_1()
                .pr_2()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(if active { t.text } else { t.text_muted }));
            row = if active {
                row.bg(rgb(t.surface))
            } else {
                row.hover(|s| s.bg(rgb(t.hover))).active(|s| s.bg(rgb(t.selected)))
            };
            // Disclosure triangle (or a blank spacer of the same width so names
            // stay aligned whether or not a folder can expand).
            let tri = if has_subdirs {
                let arrow = if expanded { "▾" } else { "▸" };
                div()
                    .id(("wf-tri", *key))
                    .w(px(12.0))
                    .flex()
                    .justify_center()
                    .text_color(rgb(t.text_dim))
                    .hover(|s| s.text_color(rgb(t.text)))
                    .child(arrow)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_waterfall(toggle_target.clone(), cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element()
            } else {
                div().w(px(12.0)).into_any_element()
            };
            let row = row
                .pl(px(indent))
                .child(tri)
                .child(icon_element(child, true))
                .child(div().min_w_0().truncate().child(label))
                // Clicking the row (name/icon) opens the folder in the pane.
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.navigate_to(nav_target.clone(), cx);
                }));
            out.push(row.into_any_element());

            if expanded && has_subdirs {
                self.waterfall_rows(child, depth + 1, key, current, out, cx);
            }
        }
    }

    // ----- Explorer folder tree (Settings › Sidebar › Explorer folder tree) -----

    /// True when sidebar rows should carry tree disclosure triangles.
    fn tree_on(&self) -> bool {
        prefs().explorer_tree && !prefs().sidebar_collapsed
    }

    /// Every folder the sidebar shows as a top-level row. The tree needs each
    /// one's subfolders loaded to know whether it gets a ▸.
    fn tree_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = sidebar_favorites().into_iter().map(|f| f.path).collect();
        roots.extend(self.bookmarks.iter().cloned());
        if prefs().groups_enabled {
            for g in &self.groups {
                roots.extend(g.paths.iter().cloned());
            }
        }
        roots.extend(self.recents.iter().take(prefs().recent_limit).cloned());
        let loc = sidebar_locations();
        roots.extend(loc.cloud.into_iter().chain(loc.devices).chain(loc.shares).map(|(_, p)| p));
        roots.extend(this_mac_roots().into_iter().map(|(_, _, p)| p));
        roots
    }

    /// Load what the tree is about to render: each root's subfolders, plus, for
    /// every expanded folder, its children's subfolders (one level ahead, so
    /// each visible row knows whether to show a triangle). Also reveals the open
    /// folder under This Mac once per navigation, like Explorer's "Expand to
    /// open folder". Called each render, before the sidebar is built.
    fn ensure_tree_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.tree_on() {
            return;
        }
        if self.active_tab().remote.is_none() {
            let cur = self.active_tab().current_dir.clone();
            if self.tree_revealed.as_ref() != Some(&cur) {
                let home = home_dir();
                let root = if cur.starts_with(&home) { home } else { PathBuf::from("/") };
                for dir in cur.ancestors().skip(1).take_while(|a| a.starts_with(&root)) {
                    self.tree_expanded.insert((THIS_MAC.to_string(), dir.to_path_buf()));
                }
                let quiet = self.tree_quiet_reveal.as_ref() == Some(&cur);
                self.tree_revealed = Some(cur);
                self.tree_scroll_pending.set(!quiet);
            }
        }
        self.tree_quiet_reveal = None;
        let mut want: Vec<PathBuf> = self.tree_roots();
        let expanded: HashSet<&PathBuf> = self.tree_expanded.iter().map(|(_, p)| p).collect();
        for dir in expanded {
            want.push(dir.clone());
            if let Some(children) = self.waterfall_children.get(dir) {
                want.extend(children.iter().cloned());
            }
        }
        want.retain(|d| !self.waterfall_children.contains_key(d) && !self.waterfall_pending.contains(d));
        for dir in want {
            self.ensure_waterfall_children(dir, cx);
        }
    }

    /// Handle a click on a sidebar folder row before it opens `target`. With
    /// the tree on, a double-click toggles the folder in the tree, as in
    /// Windows Explorer; the first click has already opened it. The toggle goes
    /// to the node that first click hit, since opening a folder can shift rows
    /// (Recents reorder, This Mac expands). Returns true when the click is
    /// fully handled and the row must not open anything.
    fn sidebar_click(
        &mut self,
        ev: &ClickEvent,
        node: Option<(String, PathBuf)>,
        target: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tree_on() {
            return false;
        }
        if ev.click_count() >= 2 {
            if let Some((scope, dir)) = self.tree_last_click.take() {
                self.toggle_tree(scope, dir, cx);
            }
            return true;
        }
        self.tree_last_click = node;
        self.tree_quiet_reveal = Some(target.to_path_buf());
        false
    }

    /// Expand or collapse `dir` in the given sidebar section's tree.
    fn toggle_tree(&mut self, scope: String, dir: PathBuf, cx: &mut Context<Self>) {
        let node = (scope, dir);
        if !self.tree_expanded.remove(&node) {
            self.ensure_waterfall_children(node.1.clone(), cx);
            self.tree_expanded.insert(node);
        }
        cx.notify();
    }

    /// The tree slot for a folder row in `scope`: its disclosure triangle, or
    /// a same-width spacer when it has no subfolders (or they haven't loaded
    /// yet) so names stay aligned. `None` when the tree is off: rows keep their
    /// usual layout and click behavior.
    fn tree_slot(&self, scope: &str, dir: &Path, cx: &Context<Self>) -> Option<TreeSlot> {
        if !self.tree_on() {
            return None;
        }
        if !self.waterfall_children.get(dir).is_some_and(|v| !v.is_empty()) {
            let spacer = div().flex_none().w(px(12.0)).into_any_element();
            return Some(TreeSlot { lead: spacer, node: None });
        }
        let t = theme();
        let node = (scope.to_string(), dir.to_path_buf());
        let arrow = if self.tree_expanded.contains(&node) { "▾" } else { "▸" };
        let toggle = node.clone();
        let lead = div()
            .id(SharedString::from(format!("tree-tri:{scope}:{}", dir.display())))
            .flex_none()
            .w(px(12.0))
            .flex()
            .justify_center()
            .text_color(rgb(t.text_dim))
            .hover(|s| s.text_color(rgb(t.text)))
            .child(arrow)
            // Toggle only; keep the row's own click (navigate) from firing.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.toggle_tree(toggle.0.clone(), toggle.1.clone(), cx);
            }))
            .into_any_element();
        Some(TreeSlot { lead, node: Some(node) })
    }

    /// If `dir` is expanded in `scope`, append its subfolder rows (recursively)
    /// right under the row just pushed for it.
    fn push_tree_children(
        &self,
        items: &mut Vec<AnyElement>,
        key: &mut usize,
        scope: &str,
        dir: &Path,
        current: &Path,
        cx: &Context<Self>,
    ) {
        if self.tree_on() && self.tree_expanded.contains(&(scope.to_string(), dir.to_path_buf())) {
            self.tree_rows(scope, dir, 1, key, current, items, cx);
        }
    }

    /// Depth-first subfolder rows of `dir`, styled like the sidebar's own rows
    /// and indented one step per level.
    #[allow(clippy::too_many_arguments)]
    fn tree_rows(
        &self,
        scope: &str,
        dir: &Path,
        depth: usize,
        key: &mut usize,
        current: &Path,
        out: &mut Vec<AnyElement>,
        cx: &Context<Self>,
    ) {
        let Some(children) = self.waterfall_children.get(dir) else {
            return;
        };
        let t = theme();
        for child in children {
            *key += 1;
            let active = child.as_path() == current;
            if active && scope == THIS_MAC {
                self.tree_active_ix.set(Some(out.len()));
            }
            let nav_target = child.clone();
            let mut row = div()
                .id(("tree", *key))
                .flex()
                .items_center()
                .gap_2()
                .mx_2()
                .py_1()
                .pr_2()
                .pl(px(8.0 + depth as f32 * 16.0))
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(if active { t.text } else { t.text_muted }));
            row = if active {
                row.bg(rgb(t.surface))
            } else {
                row.hover(|s| s.bg(rgb(t.hover))).active(|s| s.bg(rgb(t.selected)))
            };
            let (lead, node) = TreeSlot::split(self.tree_slot(scope, child, cx));
            out.push(
                row.children(lead)
                    .child(icon_element(child, true))
                    .child(div().flex_1().min_w_0().truncate().child(path_label(child)))
                    .tooltip(tip(display_path(child)))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if !this.sidebar_click(ev, node.clone(), &nav_target, cx) {
                            this.navigate_to(nav_target.clone(), cx);
                        }
                    }))
                    .into_any_element(),
            );
            if self.tree_expanded.contains(&(scope.to_string(), child.clone())) {
                self.tree_rows(scope, child, depth + 1, key, current, out, cx);
            }
        }
    }

    fn begin_section(
        &self,
        items: &mut Vec<AnyElement>,
        title: &'static str,
        sidebar_collapsed: bool,
        cx: &Context<Self>,
    ) -> bool {
        if sidebar_collapsed {
            push_divider(items);
            return true;
        }
        items.push(self.section_header_el(title, None, cx));
        !self.collapsed_sections.contains(title)
    }

    fn render_sidebar(&self, width: f32, cx: &Context<Self>) -> impl IntoElement {
        let current = self.active_tab().sidebar_folder().map(Path::to_path_buf).unwrap_or_default();
        let current = current.as_path();
        let collapsed = prefs().sidebar_collapsed;
        let tree_on = self.tree_on();
        let mut items: Vec<AnyElement> = Vec::new();
        let mut key = 0usize;
        self.tree_active_ix.set(None);

        // --- Collapse / expand toggle (always present) ---
        let chevron = if collapsed { "»" } else { "«" };
        items.push(
            div()
                .id("sidebar-toggle")
                .flex()
                .items_center()
                .when(collapsed, |d| d.justify_center())
                .when(!collapsed, |d| d.justify_end())
                .px_2()
                .pt_2()
                .pb_1()
                .cursor_pointer()
                .text_color(rgb(theme().text_dim))
                .hover(|s| s.text_color(rgb(theme().text)))
                .child(chevron)
                .tooltip(tip(if collapsed { "Expand sidebar" } else { "Collapse sidebar" }))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.sidebar_collapsed = !np.sidebar_collapsed;
                    apply_prefs(np, cx);
                    cx.notify();
                }))
                .into_any_element(),
        );

        // --- Favorites (Finder's own, or Applications, Documents, …) ---
        if self.begin_section(&mut items, "FAVORITES", collapsed, cx) {
            for fav in shown_favorites(sidebar_favorites(), &hidden_favorites()) {
                let path = fav.path.clone();
                if !cached_is_dir(&path) {
                    continue;
                }
                let lead = self.tree_slot("FAVORITES", &path, cx);
                push_nav(
                    &mut items,
                    cx,
                    &mut key,
                    fav.label.clone(),
                    fav.icon_key(),
                    path.clone(),
                    current,
                    collapsed,
                    lead,
                    Some(SidebarTarget::Favorite(fav)),
                );
                self.push_tree_children(&mut items, &mut key, "FAVORITES", &path, current, cx);
            }
        }

        // --- Devices (the boot disk and local drives, like Finder's Locations) ---
        let locations = sidebar_locations();
        if self.begin_section(&mut items, "DEVICES", collapsed, cx) {
            let (label, icon_key, path) = boot_disk_location();
            let lead = self.tree_slot("DEVICES", &path, cx);
            push_nav(&mut items, cx, &mut key, label, icon_key, path.clone(), current, collapsed, lead, None);
            self.push_tree_children(&mut items, &mut key, "DEVICES", &path, current, cx);
            for (label, path) in locations.devices {
                let lead = self.tree_slot("DEVICES", &path, cx);
                push_volume_nav(&mut items, cx, &mut key, label, path.clone(), current, collapsed, lead);
                self.push_tree_children(&mut items, &mut key, "DEVICES", &path, current, cx);
            }
            for phone in &self.phones {
                push_phone_nav(&mut items, cx, &mut key, phone.clone(), collapsed);
            }
        }

        // --- Bookmarks (with a "+" to pin the current folder) ---
        let show_bookmarks = if collapsed {
            push_divider(&mut items);
            items.push(
                div()
                    .id("add-bookmark")
                    .flex()
                    .items_center()
                    .justify_center()
                    .mx_1()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(theme().text_dim))
                    .hover(|s| s.bg(rgb(theme().hover)).text_color(rgb(theme().text)))
                    .child("+")
                    .tooltip(tip("Pin current folder"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.add_bookmark(cx);
                    }))
                    .into_any_element(),
            );
            true
        } else {
            let plus = div()
                .id("add-bookmark")
                .cursor_pointer()
                .px_1()
                .text_color(rgb(theme().text_dim))
                .hover(|s| s.text_color(rgb(theme().text)))
                .child("+")
                .tooltip(tip("Pin current folder"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.add_bookmark(cx);
                }))
                .into_any_element();
            items.push(self.section_header_el("BOOKMARKS", Some(plus), cx));
            !self.collapsed_sections.contains("BOOKMARKS")
        };
        if show_bookmarks {
            if self.bookmarks.is_empty() {
                if !collapsed {
                    items.push(empty_hint("Click + to pin a folder").into_any_element());
                }
            } else {
                for (i, p) in self.bookmarks.iter().enumerate() {
                    let lead = self.tree_slot("BOOKMARKS", p, cx);
                    push_bookmark_nav(&mut items, cx, &mut key, i, p.clone(), current, collapsed, lead);
                    self.push_tree_children(&mut items, &mut key, "BOOKMARKS", p, current, cx);
                }
            }
        }

        // --- Groups (user-defined; only when the feature is enabled) ---
        if prefs().groups_enabled {
            for (gidx, g) in self.groups.iter().enumerate() {
                if collapsed {
                    push_divider(&mut items);
                    for p in &g.paths {
                        push_group_member(&mut items, cx, &mut key, gidx, p.clone(), current, true, None);
                    }
                    continue;
                }
                let ckey = format!("group:{}", g.name);
                let is_col = self.collapsed_sections.contains(&ckey);
                let arrow = if is_col { "▸" } else { "▾" };
                let toggle_key = ckey.clone();
                items.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .pt_4()
                        .pb_1()
                        .child(
                            div()
                                .id(SharedString::from(format!("grp-{gidx}")))
                                .flex()
                                .items_center()
                                .min_w_0()
                                .gap_1()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(theme().text_dim))
                                .hover(|s| s.text_color(rgb(theme().text)))
                                .child(div().flex_none().w(px(10.0)).child(arrow.to_string()))
                                .child(div().min_w_0().truncate().child(g.name.to_uppercase()))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.toggle_section(toggle_key.clone(), cx);
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        let (x, y) = (
                                            lu(ev.position.x),
                                            lu(ev.position.y),
                                        );
                                        this.open_sidebar_menu(
                                            x,
                                            y,
                                            SidebarTarget::GroupHeader(gidx),
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .into_any_element(),
                );
                if !is_col {
                    if g.paths.is_empty() {
                        items.push(empty_hint("Right-click a file to add it").into_any_element());
                    } else {
                        for p in &g.paths {
                            let lead = self.tree_slot(&ckey, p, cx);
                            push_group_member(&mut items, cx, &mut key, gidx, p.clone(), current, false, lead);
                            self.push_tree_children(&mut items, &mut key, &ckey, p, current, cx);
                        }
                    }
                }
            }
        }

        // --- Recents (count is user-configurable; 0 hides the section) ---
        let recent_limit = prefs().recent_limit;
        if recent_limit > 0 && self.begin_section(&mut items, "RECENTS", collapsed, cx) {
            if self.recents.is_empty() {
                if !collapsed {
                    items.push(empty_hint("No recent folders").into_any_element());
                }
            } else {
                for p in self.recents.iter().take(recent_limit) {
                    let lead = self.tree_slot("RECENTS", p, cx);
                    push_nav(
                        &mut items,
                        cx,
                        &mut key,
                        path_label(p),
                        FOLDER_KEY.to_string(),
                        p.clone(),
                        current,
                        collapsed,
                        lead,
                        None,
                    );
                    self.push_tree_children(&mut items, &mut key, "RECENTS", p, current, cx);
                }
            }
        }

        // --- Saved searches (only once there is one) ---
        if !self.saved_searches.is_empty() && self.begin_section(&mut items, "SAVED SEARCHES", collapsed, cx) {
            for search in &self.saved_searches {
                key += 1;
                let s = search.clone();
                let tooltip = format!("{}\n{}", search.label(), display_path(&search.dir));
                let row = nav_item(
                    search.label(),
                    tooltip,
                    sidebar_icon(FOLDER_KEY, 16.0),
                    key,
                    false,
                    collapsed,
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.open_saved_search(&s, cx)),
                    |_, _, _| {},
                    tree_on.then(|| div().flex_none().w(px(12.0)).into_any_element()),
                );
                items.push(row.into_any_element());
            }
        }

        // --- Cloud (Dropbox, Google Drive, iCloud, …) ---
        if !locations.cloud.is_empty() && self.begin_section(&mut items, "CLOUD", collapsed, cx) {
            for (label, path) in locations.cloud {
                let icon_key = path.to_string_lossy().into_owned();
                let lead = self.tree_slot("CLOUD", &path, cx);
                push_nav(&mut items, cx, &mut key, label, icon_key, path.clone(), current, collapsed, lead, None);
                self.push_tree_children(&mut items, &mut key, "CLOUD", &path, current, cx);
            }
        }

        // --- This Mac (Explorer tree only): home + boot disk as tree roots,
        // like "This PC" in Windows Explorer. The open folder is revealed here.
        if prefs().explorer_tree && self.begin_section(&mut items, THIS_MAC, collapsed, cx) {
            for (label, icon_key, path) in this_mac_roots() {
                if path.as_path() == current {
                    self.tree_active_ix.set(Some(items.len()));
                }
                let lead = self.tree_slot(THIS_MAC, &path, cx);
                push_nav(&mut items, cx, &mut key, label, icon_key, path.clone(), current, collapsed, lead, None);
                self.push_tree_children(&mut items, &mut key, THIS_MAC, &path, current, cx);
            }
        }

        // --- Servers (mounted network shares, SFTP, Connect to Server) ---
        if self.begin_section(&mut items, "SERVERS", collapsed, cx) {
            // Servers holds real servers/shares: mounted network shares, saved
            // SFTP servers, and Connect to Server. Local drives are listed
            // under Devices.
            for (label, path) in locations.shares {
                let lead = self.tree_slot("SERVERS", &path, cx);
                push_volume_nav(&mut items, cx, &mut key, label, path.clone(), current, collapsed, lead);
                self.push_tree_children(&mut items, &mut key, "SERVERS", &path, current, cx);
            }
            // Saved SFTP servers — click to connect and browse remotely.
            for server in sftp_servers() {
                key += 1;
                let s = server.clone();
                let label = server.name.clone();
                let tip_text = format!("{}\nsftp://{}", server.name, server.display());
                let row = div()
                    .id(("sftp", key))
                    .flex()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(theme().text_muted))
                    .hover(|s| s.bg(rgb(theme().hover)).text_color(rgb(theme().text)));
                let row = if collapsed {
                    row.mx_1().py_1().justify_center().child("🖧")
                } else {
                    row.mx_2()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .when(tree_on, |d| d.child(div().flex_none().w(px(12.0))))
                        .child(div().w(px(16.0)).flex().justify_center().child("🖧"))
                        .child(div().min_w_0().truncate().child(label))
                };
                let s2 = server.clone();
                items.push(
                    row.tooltip(tip(tip_text))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.connect_sftp(s.clone(), cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                let (x, y) = (
                                    lu(ev.position.x),
                                    lu(ev.position.y),
                                );
                                this.open_sidebar_menu(x, y, SidebarTarget::Sftp(s2.clone()), cx);
                                cx.stop_propagation();
                            }),
                        )
                        .into_any_element(),
                );
            }
            // Hosts from ~/.ssh/config that aren't saved servers already.
            if prefs().ssh_config_hosts {
                let saved = sftp_servers();
                for alias in ssh_config_hosts() {
                    if saved.iter().any(|s| s.host.trim() == alias || s.name == alias) {
                        continue;
                    }
                    let Some(server) = parse_sftp_url(&alias) else { continue };
                    key += 1;
                    let row = div()
                        .id(("ssh-config-host", key))
                        .flex()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .text_color(rgb(theme().text_dim))
                        .hover(|s| s.bg(rgb(theme().hover)).text_color(rgb(theme().text)));
                    let row = if collapsed {
                        row.mx_1().py_1().justify_center().child("🖧")
                    } else {
                        row.mx_2()
                            .px_2()
                            .py_1()
                            .gap_2()
                            .when(tree_on, |d| d.child(div().flex_none().w(px(12.0))))
                            .child(div().w(px(16.0)).flex().justify_center().child("🖧"))
                            .child(div().min_w_0().truncate().child(alias.clone()))
                    };
                    items.push(
                        row.tooltip(tip(format!("{alias}\nFrom ~/.ssh/config — click to connect")))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.connect_sftp(server.clone(), cx);
                            }))
                            .into_any_element(),
                    );
                }
            }
            // "Connect to Server…" action row.
            let base = div()
                .id("connect-server")
                .flex()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(theme().text_muted))
                .hover(|s| s.bg(rgb(theme().hover)).text_color(rgb(theme().text)));
            let base = if collapsed {
                base.mx_1().py_1().justify_center().child("🌐")
            } else {
                base.mx_2()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .when(tree_on, |d| d.child(div().flex_none().w(px(12.0))))
                    .child(div().flex_none().w(px(16.0)).flex().justify_center().child("🌐"))
                    .child(div().min_w_0().truncate().child("Connect to Server…"))
            };
            items.push(
                base.tooltip(tip("Connect to Server…"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.open_server_dialog(cx);
                    }))
                    .into_any_element(),
            );
        }

        // --- Waterfall: an inline, expandable folder tree of the active dir ---
        if prefs().waterfall && !collapsed && self.active_tab().remote.is_none() {
            self.render_waterfall(&mut items, &mut key, current, cx);
        }

        // Scroll a just-revealed folder into view, once its row exists (its
        // ancestors' listings may still be loading for a frame or two).
        if self.tree_scroll_pending.get() {
            if let Some(ix) = self.tree_active_ix.get() {
                self.sidebar_scroll.scroll_to_item(ix);
                self.tree_scroll_pending.set(false);
            }
        }

        let groups_on = prefs().groups_enabled;
        div()
            .id("sidebar")
            .track_scroll(&self.sidebar_scroll)
            .flex_none()
            .w(px(width))
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb_3()
            .bg(rgb(theme().sidebar))
            .border_r_1()
            .border_color(rgb(theme().border))
            // Right-click empty sidebar space → "New Group" (when enabled).
            .when(groups_on, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        let (x, y) = (
                            lu(ev.position.x),
                            lu(ev.position.y),
                        );
                        this.open_sidebar_menu(x, y, SidebarTarget::Empty, cx);
                    }),
                )
            })
            .children(items)
    }

    /// The top bar for a pane: back/forward arrows then either the clickable
    /// breadcrumb or, in edit mode, an editable text field.
    fn render_path_bar(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let tab = self.tab(pane);
        let can_back = tab.hist_pos > 0;
        let can_fwd = tab.hist_pos + 1 < tab.history.len();

        let content: AnyElement = if tab.editing_path.is_some() {
            self.render_path_editor(pane).into_any_element()
        } else if let Some(query) = &tab.search {
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(theme().text_muted))
                .child(format!("Search results for “{query}”"))
                .into_any_element()
        } else {
            self.render_breadcrumb(pane, cx).into_any_element()
        };

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .min_w_0()
            .overflow_hidden()
            .border_b_1()
            .border_color(rgb(theme().border))
            // Right-click the nav bar → New Tab / Copy Path / Reveal in Finder.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let (x, y) = (
                        lu(ev.position.x),
                        lu(ev.position.y),
                    );
                    this.open_sidebar_menu(x, y, SidebarTarget::NavBar(pane), cx);
                    cx.stop_propagation();
                }),
            )
            .child(nav_arrow(
                ("nav-back", pane),
                "‹",
                can_back,
                cx.listener(move |this, _, _, cx| this.go_back(pane, cx)),
            ))
            .child(nav_arrow(
                ("nav-fwd", pane),
                "›",
                can_fwd,
                cx.listener(move |this, _, _, cx| this.go_forward(pane, cx)),
            ))
            .child(content)
            .child(self.render_view_toolbar(pane, cx))
    }

    /// View-mode switcher (list / icons / gallery) + the Sort-By button.
    fn render_view_toolbar(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let view = self.tab(pane).view;
        let btn = |id: &'static str, glyph: &'static str, name: &'static str, mode: ViewMode, cx: &Context<Self>| {
            let on = view == mode;
            div()
                .id((id, pane)) // ids must be unique per pane, or only one pane works
                .flex_none()
                .w(px(24.0))
                .h(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .cursor_pointer()
                .text_color(if on { rgb(t.text) } else { rgb(t.text_dim) })
                .when(on, |s| s.bg(rgb(t.surface)))
                .hover(|s| s.bg(rgb(t.hover)))
                .child(glyph)
                .tooltip(tip(name))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_view(pane, mode, cx);
                }))
        };
        // Magnifier that opens the command palette (Cmd+P) — a mouse-reachable
        // entry point sitting alongside the view-mode icons.
        let search_btn = div()
            .id(("palette-search", pane))
            .flex_none()
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(t.text_dim))
            .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
            .child("🔍")
            .tooltip(tip("Search (⌘P)"))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.active_pane = pane;
                if !this.palette_open {
                    this.toggle_palette(window, cx);
                }
            }));
        // New Folder — creates a folder in this pane and drops into rename.
        // Remote tabs can't create folders locally, so hide it there.
        let is_remote = self.tab(pane).remote.is_some();
        let new_folder_btn = div()
            .id(("tb-new-folder", pane))
            .flex_none()
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(t.text_dim))
            .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
            .child("🗀")
            .tooltip(tip("New Folder (⇧⌘N)"))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.active_pane = pane;
                this.new_folder(pane, window, cx);
            }));
        // Delete — Trash the selection; greyed out when nothing is selected.
        let has_sel =
            !self.tab(pane).selection.is_empty() || self.tab(pane).anchor.is_some();
        let delete_btn = div()
            .id(("tb-delete", pane))
            .flex_none()
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .when(has_sel, |d| d.text_color(rgb(t.text_dim)))
            .when(!has_sel, |d| d.text_color(Theme::alpha(t.text_dim, 0x66)))
            .child("🗑")
            .tooltip(tip(if has_sel { "Move to Trash (⌫)" } else { "Move to Trash (select an item first)" }))
            .when(has_sel, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.active_pane = pane;
                        this.request_delete(pane, cx);
                    }))
            });
        // Sort has no effect in Column view (columns are always folders-first,
        // by name), so grey it out and make it inert there rather than misleading.
        let sort_enabled = view != ViewMode::Columns;
        let sort_btn = div()
            .id(("sort-by", pane))
            .flex_none()
            .px_2()
            .h(px(22.0))
            .flex()
            .items_center()
            .rounded_md()
            .when(sort_enabled, |d| d.text_color(rgb(t.text_dim)))
            .when(!sort_enabled, |d| d.text_color(Theme::alpha(t.text_dim, 0x66)))
            .child("⇅")
            .tooltip(tip(if sort_enabled { "Sort By" } else { "Sort By (not available in Column view)" }))
            .when(sort_enabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let (x, y) = (
                                lu(ev.position.x),
                                lu(ev.position.y),
                            );
                            this.sort_menu = Some((pane, x, y));
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
            });
        // Share the selection (the native share popover, at the button).
        let share_btn = div()
            .id(("tb-share", pane))
            .flex_none()
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .when(has_sel, |d| d.text_color(rgb(t.text_dim)))
            .when(!has_sel, |d| d.text_color(Theme::alpha(t.text_dim, 0x66)))
            .child("⇪")
            .tooltip(tip(if has_sel { "Share… (⇧⌘S)" } else { "Share (select an item first)" }))
            .when(has_sel, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            this.active_pane = pane;
                            let targets = this.action_targets(pane);
                            if let Some(view) = ns_view_ptr(window) {
                                let at = (lu(ev.position.x), lu(ev.position.y));
                                show_share_picker(view, at, &targets);
                            }
                            cx.stop_propagation();
                        }),
                    )
            });
        // A narrow pane (split view) can't fit every button beside a useful
        // breadcrumb: the four view buttons fold into one that opens a view
        // menu, and in a very narrow pane the extras step aside too.
        let w = pane_width(pane);
        let compact = w > 0.0 && w < 640.0;
        let tiny = w > 0.0 && w < 470.0;
        let (cur_glyph, cur_name) = match view {
            ViewMode::List => ("☰", "List"),
            ViewMode::Icons => ("▦", "Icons"),
            ViewMode::Columns => ("▥", "Columns"),
            ViewMode::Gallery => ("▭", "Gallery"),
        };
        let view_menu_btn = div()
            .id(("view-menu", pane))
            .flex_none()
            .px_1p5()
            .h(px(22.0))
            .flex()
            .items_center()
            .gap_0p5()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(t.text))
            .bg(rgb(t.surface))
            .hover(|s| s.bg(rgb(t.hover)))
            .child(cur_glyph)
            .child(div().text_xs().text_color(rgb(t.text_dim)).child("▾"))
            .tooltip(tip(format!("View: {cur_name}")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let (x, y) = (lu(ev.position.x), lu(ev.position.y));
                    this.open_view_menu(pane, x, y, cx);
                    cx.stop_propagation();
                }),
            );
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            // File actions (hidden on remote tabs, which can't create locally).
            .when(!is_remote && !tiny, |d| d.child(new_folder_btn))
            .when(!is_remote, |d| d.child(share_btn).child(delete_btn))
            .when(!tiny, |d| d.child(search_btn))
            .when(compact, |d| d.child(view_menu_btn))
            .when(!compact, |d| {
                d.child(btn("view-list", "☰", "List view", ViewMode::List, cx))
                    .child(btn("view-icons", "▦", "Icon view", ViewMode::Icons, cx))
                    .child(btn("view-columns", "▥", "Column view", ViewMode::Columns, cx))
                    .child(btn("view-gallery", "▭", "Gallery view", ViewMode::Gallery, cx))
            })
            .child(sort_btn)
    }

    /// The compact toolbar's view picker, as a small menu at (x, y).
    fn open_view_menu(&mut self, pane: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        self.active_pane = pane;
        let cur = self.tab(pane).view;
        let nodes = [
            (ViewMode::List, "as List"),
            (ViewMode::Icons, "as Icons"),
            (ViewMode::Columns, "as Columns"),
            (ViewMode::Gallery, "as Gallery"),
        ]
        .into_iter()
        .map(|(mode, label)| {
            mi_check(label, cur == mode, move |this, _, cx| {
                this.close_context_menu(cx);
                this.set_view(pane, mode, cx);
            })
        })
        .collect();
        self.context_menu = Some(ContextMenu {
            x,
            y,
            target: None,
            nodes,
            open_sub: None,
            sel_root: None,
            sel_sub: None,
        });
        cx.notify();
    }

    /// Clickable breadcrumb for a pane. Segments up to and including the current
    /// directory are bright; any deeper "forward tail" is grayed but still
    /// clickable. Empty space to the right enters edit mode.
    fn render_breadcrumb(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        use std::path::Component;

        let tab = self.tab(pane);
        let current_dir = tab.current_dir.clone();
        // Show the deepest tail if the current dir is an ancestor of it.
        let display = match &tab.deepest {
            Some(d) if d.starts_with(&current_dir) => d.clone(),
            _ => current_dir.clone(),
        };

        // A remote tab's root is the server, not the local disk.
        let root_label = match &tab.remote {
            Some(r) => r.name(),
            None => "Macintosh HD".to_string(),
        };
        let mut segs: Vec<AnyElement> = Vec::new();
        let mut current_child = None;
        let mut acc = PathBuf::new();
        let mut idx = 0usize;
        for comp in display.components() {
            let (label, full) = match comp {
                Component::RootDir => {
                    acc.push("/");
                    (root_label.clone(), acc.clone())
                }
                Component::Normal(s) => {
                    acc.push(s);
                    (s.to_string_lossy().into_owned(), acc.clone())
                }
                _ => continue,
            };
            if idx > 0 {
                segs.push(breadcrumb_sep());
            }
            let active = current_dir.starts_with(&full);
            // Palette-on-click only for the crumb of the CURRENT dir, and only
            // on local tabs (Reveal in Finder etc. make no sense for a remote
            // path — there the crumb keeps its refresh/navigate behavior).
            let is_current = full == current_dir && tab.remote.is_none();
            if full == current_dir {
                current_child = Some(segs.len());
            }
            segs.push(breadcrumb_seg(pane * 4096 + idx, pane, label, full, active, is_current, cx));
            idx += 1;
        }

        // A long path scrolls sideways (trackpad, or the mouse wheel — which
        // gpui maps onto x for an x-only scroller). On navigation it jumps to
        // keep the current folder's crumb in view.
        let key = (display.clone(), current_dir.clone());
        if tab.crumb_pinned.borrow().as_ref() != Some(&key) {
            if let Some(ix) = current_child {
                tab.crumb_scroll.scroll_to_item(ix);
            }
            *tab.crumb_pinned.borrow_mut() = Some(key);
        }
        div()
            .id(("breadcrumb", pane))
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            // Scroll (and clip) so long paths can't paint over the toolbar or
            // bleed into the neighbouring pane when a pane is narrow.
            .overflow_x_scroll()
            .track_scroll(&tab.crumb_scroll)
            .h(px(22.0))
            .children(segs)
            // Filler captures clicks on the empty part of the bar → edit mode.
            .child(
                div()
                    .id(("path-edit-zone", pane))
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .cursor_text()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.begin_path_edit(pane, window, cx)
                    })),
            )
    }

    /// The editable address-bar field shown in edit mode.
    fn render_path_editor(&self, pane: usize) -> impl IntoElement {
        let t = theme();
        let tab = self.tab(pane);
        let text = tab.editing_path.clone().unwrap_or_default();

        // The editable text: either a highlighted selection span, or the text
        // split around a static caret at the cursor.
        let field = if let Some((lo, hi)) = self.path_sel(pane) {
            let (bl, bh) = (char_byte(&text, lo), char_byte(&text, hi));
            div()
                .flex()
                .items_center()
                .child(div().flex_none().child(text[..bl].to_string()))
                .child(
                    div()
                        .flex_none()
                        .bg(Theme::alpha(t.accent, 0x66))
                        .rounded_sm()
                        .child(text[bl..bh].to_string()),
                )
                .child(div().flex_none().child(text[bh..].to_string()))
        } else {
            let cursor = tab.path_cursor.min(text.chars().count());
            let b = char_byte(&text, cursor);
            div()
                .flex()
                .items_center()
                .child(div().flex_none().child(text[..b].to_string()))
                // Blinking would need a timer; a static caret reads clearly.
                .child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))
                .child(div().flex_none().child(text[b..].to_string()))
        };

        // A long path scrolls inside the field (clipped, never spilling over
        // the toolbar or the next pane), kept scrolled so the caret / selection
        // — child 1 of the text row — stays in view while editing.
        tab.path_scroll.scroll_to_item(1);
        let field = field
            .id(("path-field", pane))
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&tab.path_scroll);

        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .px_2()
            .h(px(22.0))
            .rounded_md()
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(t.accent))
            .text_color(rgb(t.text))
            .child(field)
    }

    /// The canvas: one full-width pane, or two panes split by a draggable
    /// divider, plus a right-edge drop zone (shown while dragging a tab).
    fn render_content(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut row = div().flex_1().flex().min_w_0().h_full().relative();

        if self.panes.len() == 1 {
            // After a split collapses, the survivor eases from its old width to
            // full; anchored right when the *left* pane was the one closed, so
            // it grows toward where its sibling was.
            if let Some((start_w, anchor_right)) = self.collapse_anim {
                if anchor_right {
                    row = row.justify_end();
                }
                row = row.child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .h_full()
                        .child(self.render_pane(0, cx))
                        .with_animation(
                            ("split-close", self.split_epoch),
                            Animation::new(Duration::from_millis(SPLIT_ANIM_MS))
                                .with_easing(ease_out_quint()),
                            move |el, t| el.w(relative(start_w + (1.0 - start_w) * t)),
                        ),
                );
            } else {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_pane(0, cx)),
                );
            }
        } else {
            // On split creation the left pane eases from full width down to the
            // ratio, so the right pane slides in from the edge. Once finished
            // the animation pins at t=1, i.e. exactly `split_ratio`, which the
            // divider drag then updates live.
            let ratio = self.split_ratio;
            row = row
                .child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .h_full()
                        .child(self.render_pane(0, cx))
                        .with_animation(
                            ("split-open", self.split_epoch),
                            Animation::new(Duration::from_millis(SPLIT_ANIM_MS))
                                .with_easing(ease_out_quint()),
                            move |el, t| el.w(relative(1.0 + (ratio - 1.0) * t)),
                        ),
                )
                .child(self.render_divider(cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_pane(1, cx)),
                );
        }

        // Right-edge split target — only present while a *tab* is being
        // dragged, so it never blocks normal interaction and its border never
        // shows up as a stray line during file drags.
        if cx.has_active_drag() && TAB_DRAG_LIVE.load(Ordering::Relaxed) {
            let new_pane = self.panes.len();
            row = row.child(
                div()
                    .id("split-zone")
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(relative(0.32))
                    .border_l_2()
                    .border_color(rgb(theme().border))
                    .drag_over::<TabDrag>(|s, _, _, _| {
                        s.bg(Theme::alpha(theme().accent, 0x33))
                            .border_color(rgb(theme().accent))
                    })
                    .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                        this.move_tab(*drag, new_pane, 0, cx);
                    })),
            );
        }
        row
    }

    /// The draggable divider between two panes.
    fn render_divider(&self, cx: &Context<Self>) -> impl IntoElement {
        // Accent + slightly thicker while grabbed, so the drag feels "held".
        let dragging = self.divider_drag.is_some();
        div()
            .id("pane-divider")
            .flex_none()
            .w(px(6.0))
            .h_full()
            .flex()
            .justify_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .child(
                div()
                    .w(px(if dragging { 2.0 } else { 1.0 }))
                    .h_full()
                    .bg(if dragging {
                        rgb(theme().accent)
                    } else {
                        rgb(theme().border_strong)
                    }),
            )
            .when(dragging, |s| s.bg(Theme::alpha(theme().accent, 0x22)))
            .hover(|s| s.bg(rgb(theme().hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    // Double-click puts the divider back in the middle.
                    if ev.click_count >= 2 {
                        this.divider_drag = None;
                        this.split_ratio = 0.5;
                        this.save_session();
                        cx.notify();
                        return;
                    }
                    // Remember where the grab started and the ratio at that
                    // moment, so the drag continues from the current size rather
                    // than snapping the divider to the cursor.
                    this.divider_drag = Some((lu(ev.position.x), this.split_ratio));
                    cx.notify();
                }),
            )
    }

    /// Width of a pane's list viewport (≈ pane width), from its scroll state.
    fn pane_list_width(&self, pane: usize) -> f32 {
        let st = self.tab(pane).scroll_handle.0.borrow();
        lu(st.base_handle.bounds().size.width)
    }

    /// Update the split ratio while dragging the divider. `x` is window-relative.
    /// Delta-based: new ratio = ratio-at-grab + (cursor moved) / content width.
    fn update_divider(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some((start_x, start_ratio)) = self.divider_drag else {
            return;
        };
        if self.panes.len() < 2 {
            return;
        }
        let content_w = (self.pane_list_width(0) + self.pane_list_width(1)).max(1.0);
        let delta = (x - start_x) / content_w;
        self.split_ratio = (start_ratio + delta).clamp(0.2, 0.8);
        cx.notify();
    }

    /// The tab strip atop a pane: draggable tab chips + a "+" button.
    fn render_tab_strip(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let t = theme();
        let p = self.pane(pane);
        let mut chips: Vec<AnyElement> = Vec::new();
        for (i, tab) in p.tabs.iter().enumerate() {
            let active = i == p.active && pane == self.active_pane;
            // A remote tab at its root shows the server name, not "Macintosh HD".
            let label = match &tab.remote {
                _ if tab.settings => "⚙ Settings".to_string(),
                _ if tab.search.is_some() => format!("Search: {}", tab.search.as_deref().unwrap_or_default()),
                Some(r) if tab.current_dir == Path::new("/") => r.name(),
                _ => path_label(&tab.current_dir),
            };
            let drag_label = label.clone();
            let drag = TabDrag { pane, tab: i };
            chips.push(
                div()
                    .id(("tab", pane * 4096 + i))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h(px(TAB_H - 6.0))
                    .max_w(px(180.0))
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(if active { rgb(t.text) } else { rgb(t.text_muted) })
                    .bg(if active { rgb(t.surface) } else { rgba(0x00000000) })
                    .hover(|s| s.bg(rgb(t.hover)))
                    .active(|s| s.bg(rgb(t.selected)))
                    // Drag this tab (live floating preview).
                    .on_drag(drag, move |_, _, _, cx| {
                        TAB_DRAG_LIVE.store(true, Ordering::Relaxed);
                        cx.new(|_| TabDragPreview {
                            label: drag_label.clone(),
                        })
                    })
                    // Drop another tab here → insert at this position.
                    .drag_over::<TabDrag>(|s, _, _, _| s.bg(Theme::alpha(theme().accent, 0x33)))
                    .on_drop(cx.listener(move |this, from: &TabDrag, _, cx| {
                        this.move_tab(*from, pane, i, cx);
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_tab(pane, i, cx);
                    }))
                    // Right-click → tab context menu (New/Duplicate/Close/…).
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let (x, y) = (
                                lu(ev.position.x),
                                lu(ev.position.y),
                            );
                            this.open_sidebar_menu(x, y, SidebarTarget::Tab(pane, i), cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .id(("tab-close", pane * 4096 + i))
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .text_color(rgb(t.text_dim))
                            .hover(|s| s.text_color(rgb(t.text)).bg(rgb(t.selected)))
                            .child("×")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.close_tab(pane, i, cx);
                                cx.stop_propagation();
                            })),
                    )
                    .into_any_element(),
            );
        }

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .h(px(TAB_H))
            .bg(rgb(t.sidebar))
            .border_b_1()
            .border_color(rgb(t.border))
            // Dropping on empty strip space appends to this pane.
            .drag_over::<TabDrag>(|s, _, _, _| s.bg(rgb(theme().hover)))
            .on_drop(cx.listener(move |this, from: &TabDrag, _, cx| {
                let len = this.pane(pane).tabs.len();
                this.move_tab(*from, pane, len, cx);
            }))
            .children(chips)
            .child(
                div()
                    .id(("tab-add", pane))
                    .flex_none()
                    .w(px(22.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(t.text_muted))
                    .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                    .active(|s| s.bg(rgb(t.selected)))
                    .child("+")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.new_tab_in(pane, cx);
                    })),
            )
    }

    /// Render one pane: tab strip → path bar → column header → virtualized
    /// listing + scrollbar, plus the right-edge split drop zone.
    fn render_pane(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        // A Settings tab: just the tab strip over the embedded Settings view.
        if let (true, Some(sv)) = (self.tab(pane).settings, self.settings_view.clone()) {
            let active = pane == self.active_pane && self.panes.len() > 1;
            return div()
                .flex()
                .flex_col()
                .min_w_0()
                .h_full()
                .when(self.panes.len() > 1, |s| {
                    s.border_t_2().border_color(if active { rgb(theme().accent) } else { rgba(0x00000000) })
                })
                .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    if this.active_pane != pane {
                        this.active_pane = pane;
                        cx.notify();
                    }
                }))
                .child(self.render_tab_strip(pane, cx))
                .child(div().flex_1().min_h_0().child(sv))
                .into_any_element();
        }
        let view = self.tab(pane).view;
        // Highlight the active pane's border (only meaningful when split).
        let split = self.panes.len() > 1;
        let active = pane == self.active_pane;
        let body: AnyElement = match view {
            ViewMode::List => self.render_list_body(pane, cx),
            ViewMode::Icons => self.render_icons_body(pane, cx),
            ViewMode::Columns => self.render_columns_body(pane, cx),
            ViewMode::Gallery => self.render_gallery_body(pane, cx),
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .min_w_0()
            .h_full()
            // Measure the pane each frame (the toolbar compacts when narrow).
            .child(
                gpui::canvas(
                    move |bounds, _, _| {
                        PANE_W.with(|w| w.borrow_mut()[pane.min(1)] = lu(bounds.size.width))
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            // When split, a thin accent rule marks the pane that keystrokes
            // go to (the other pane's rule is transparent so nothing shifts).
            .when(split, |s| {
                s.border_t_2().border_color(if active {
                    rgb(theme().accent)
                } else {
                    rgba(0x00000000)
                })
            })
            // Any press inside the pane makes it the active one (and leaves
            // terminal input) — in the capture phase, so rows, headers, buttons
            // and scrollbars that stop propagation can't swallow it (keyboard
            // actions like ⇧⌘G then target the pane you clicked).
            .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.active_pane != pane || this.term_focused {
                    this.active_pane = pane;
                    this.term_focused = false;
                    cx.notify();
                }
            }))
            .child(self.render_tab_strip(pane, cx))
            // Path bar: back/forward arrows + breadcrumb + view/sort toolbar.
            .child(self.render_path_bar(pane, cx))
            // Body plus the always-present bottom-right filter affordance,
            // overlaid in a shared relative container so it covers every view.
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    // Two-finger swipes: up a folder and back down (scroll
                    // events from every view bubble up to here).
                    .on_scroll_wheel(cx.listener(move |this, ev: &ScrollWheelEvent, window, cx| {
                        this.track_swipe(pane, ev, window, cx);
                    }))
                    .child(body)
                    .children(self.rename_error_pill(pane))
                    .child(self.render_filter_box(pane, cx)),
            )
            .into_any_element()
    }

    /// The List view body: clickable column header + virtualized rows.
    fn render_list_body(&self, pane: usize, cx: &Context<Self>) -> AnyElement {
        let tab = self.tab(pane);
        // In find mode the list shows the filtered results (no ".." row);
        // otherwise the full directory with a leading ".." when there's a parent.
        let find_active = tab.find_query.is_some();
        let has_parent = !find_active && prefs().show_parent && tab.current_dir.parent().is_some();
        let item_count = if find_active {
            tab.find_results.len()
        } else {
            tab.rows_len() + usize::from(has_parent)
        };
        let scroll = tab.scroll_handle.clone();
        let h_scroll = tab.h_scroll.clone();
        let pane_dir = tab.current_dir.clone();
        let fw = self.fitted_widths(pane);
        let total_w = fw.name + fw.kind + fw.date + fw.size + 24.0;
        // Only engage horizontal scrolling when the columns genuinely overflow
        // the pane — otherwise the small x component of a trackpad flick
        // jiggles the listing sideways while scrolling vertically.
        let h_vw = lu(h_scroll.bounds().size.width);
        let h_overflows = h_vw > 1.0 && total_w > h_vw + 1.0;
        let h_max = (total_w - h_vw).max(0.0);
        let hx = lu(h_scroll.offset().x);
        if hx < -h_max || hx > 0.0 {
            let y = h_scroll.offset().y;
            h_scroll.set_offset(point(px(hx.clamp(-h_max, 0.0)), y));
        }

                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    // Dropping file(s) on empty pane space moves them here. The
                    // tint comes from our tracked drop target rather than
                    // gpui's per-element drag hover, so it can't flicker
                    // between the source and destination panes.
                    .when(
                        (cx.has_active_drag() || self.remote_drag.is_some()) && self.drop_hover == Some((pane, None)),
                        |s| s.bg(Theme::alpha(theme().accent, 0x22)),
                    )
                    .on_drop(cx.listener(move |this, drag: &ExternalPaths, _, cx| {
                        this.drop_files(pane, pane_dir.clone(), drag.paths().to_vec(), cx);
                    }))
                    .child(
                        // Horizontal scroller holding the column header + rows, so
                        // they scroll sideways together and never overflow the pane.
                        div()
                            .id(("hscroll", pane))
                            .size_full()
                            // Horizontal scrolling is driven by hand, not by
                            // overflow_x_scroll: gpui turns a plain vertical
                            // wheel into a sideways scroll on an x-only
                            // scroller, and trackpad drift nudged it too
                            // (issue #13). Only a mostly-horizontal gesture
                            // (or Shift+wheel) moves the columns sideways; the
                            // offset still lives in `h_scroll` via track_scroll.
                            .overflow_hidden()
                            .track_scroll(&h_scroll)
                            .when(h_overflows, |d| {
                                d.on_scroll_wheel(cx.listener(move |this, ev: &ScrollWheelEvent, window, cx| {
                                    let delta = ev.delta.pixel_delta(window.line_height());
                                    let (dx, dy) = (lu(delta.x), lu(delta.y));
                                    let sideways = if ev.modifiers.shift && dx == 0.0 {
                                        dy
                                    } else if dx.abs() > dy.abs() * 1.5 {
                                        dx
                                    } else {
                                        return;
                                    };
                                    let h = this.tab(pane).h_scroll.clone();
                                    let vw = lu(h.bounds().size.width);
                                    let max = (total_w - vw).max(0.0);
                                    let cur = lu(h.offset().x);
                                    let y = h.offset().y;
                                    h.set_offset(point(px((cur + sideways).clamp(-max, 0.0)), y));
                                    cx.notify();
                                }))
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .h_full()
                                    .w_full()
                                    .min_w(px(total_w))
                                    .child(self.column_header(pane, cx))
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_h_0()
                                            // Right-click empty space → New menu.
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                    let (x, y) = (
                                                        lu(ev.position.x),
                                                        lu(ev.position.y),
                                                    );
                                                    this.open_context_menu(pane, x, y, None, cx);
                                                }),
                                            )
                                            // Press on blank space (not on a row,
                                            // which arms a file drag) → start a
                                            // marquee. Skip modified presses so
                                            // Cmd/Shift-click keep their toggle /
                                            // range-extend meaning (a marquee
                                            // start would clear the selection).
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                    if ev.modifiers.platform || ev.modifiers.shift {
                                                        return;
                                                    }
                                                    // A press on a row armed a
                                                    // file drag (runs first, it's deeper);
                                                    // that gesture is a click-or-drag, never
                                                    // a marquee. drag_candidate is cleared on
                                                    // every mouse-up, so this can't go stale.
                                                    if this.drag_candidate.is_some() {
                                                        return;
                                                    }
                                                    this.begin_marquee(
                                                        pane,
                                                        lu(ev.position.x),
                                                        lu(ev.position.y),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .children(self.marquee_rect(pane))
                                            .child(uniform_list(
                    ("file-list", pane),
                    item_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let widths = this.fitted_widths(pane);
                        let tab = this.tab(pane);
                        let find_active = tab.find_query.is_some();
                        let has_parent = !find_active && prefs().show_parent && tab.current_dir.parent().is_some();
                        let base_dir = tab.current_dir.clone();
                        let mut items: Vec<AnyElement> = Vec::with_capacity(range.len());

                        for ix in range {
                            let row_key = pane * 100_000 + ix;
                            if has_parent && ix == 0 {
                                let parent =
                                    base_dir.parent().unwrap_or(Path::new("/")).to_path_buf();
                                let icon = icon_element(&parent, true);
                                items.push(
                                    file_row(
                                        "..",
                                        true,
                                        0,
                                        None,        // no size for the ".." row
                                        None,
                                        true,        // ".." has no metadata to load
                                        row_key,
                                        false,
                                        false,       // ".." is never the menu target
                                        widths,
                                        icon,
                                        true,        // accepts drops (move into parent)
                                        this.drop_hover == Some((pane, Some(ix))),
                                        None,        // never renamed
                                        None,
                                        cx.listener({
                                            let parent = parent.clone();
                                            move |this, _: &ClickEvent, _, cx| {
                                                // Finishing a marquee over ".." must
                                                // not navigate away.
                                                if this.marquee_click_suppressed() {
                                                    return;
                                                }
                                                this.navigate_in(pane, parent.clone(), cx);
                                            }
                                        }),
                                        // ".." → background (New Folder/File) menu.
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            let (x, y) = (
                                                lu(ev.position.x),
                                                lu(ev.position.y),
                                            );
                                            this.open_context_menu(pane, x, y, None, cx);
                                            cx.stop_propagation();
                                        }),
                                        cx.listener(move |this, drag: &ExternalPaths, _, cx| {
                                            this.drop_files(pane, parent.clone(), drag.paths().to_vec(), cx);
                                        }),
                                        // ".." isn't draggable — no drag candidate. Let the
                                        // press bubble so the row's click (navigate up)
                                        // registers; swallowing it here dead-ends clicks
                                        // on the ".." name. A marquee starting from this
                                        // press is fine: a stationary release still
                                        // navigates (zero displacement isn't suppressed).
                                        |_: &MouseDownEvent, _, _| {},
                                        // ".." can't be renamed; no hover tracking.
                                        |_: &bool, _, _| {},
                                    )
                                    .into_any_element(),
                                );
                                continue;
                            }

                            let tab = this.tab(pane);
                            let entry_ix = if find_active {
                                tab.find_results[ix]
                            } else {
                                let row = ix - usize::from(has_parent);
                                match tab.row_ref(row) {
                                    Some(RowRef::Entry(e)) => e,
                                    Some(RowRef::Spacer) => {
                                        items.push(div().flex_none().w_full().h(px(ROW_H)).into_any_element());
                                        continue;
                                    }
                                    Some(RowRef::Header(k)) => {
                                        let (_, label, count) = &tab.group_marks[k];
                                        items.push(group_header_row(label, *count, widths).into_any_element());
                                        continue;
                                    }
                                    None => continue,
                                }
                            };
                            let Some(entry) = tab.entries.get(entry_ix) else { continue };
                            let name = entry.name.clone();
                            let is_dir = entry.is_dir;
                            let entry_size = entry.size;
                            let modified = entry.modified;
                            let entry_loaded = entry.loaded;
                            let target = base_dir.join(&name);
                            let cloud = this.cloud_state(&target, is_dir);
                            // Folder sizes: look up the cached total, kicking off
                            // a background sum on first sight (List view only).
                            // Packages show their total size too ("--" until summed).
                            let package = entry.package;
                            let folder_size = if (is_dir || package) && tab.remote.is_none() {
                                let fs = folder_size_lookup(&target);
                                if fs.is_none() {
                                    this.ensure_folder_size(target.clone(), cx);
                                }
                                if package { Some(fs.unwrap_or(u64::MAX)) } else { fs }
                            } else {
                                None
                            };
                            let ctx_target = target.clone();
                            let drop_target = target.clone();
                            let hover_target = target.clone();
                            let is_selected = tab.selection.contains(&target);
                            let ctx_active = this.is_ctx_target(&target);
                            let rename_text = this
                                .rename
                                .as_ref()
                                .filter(|r| r.pane == pane && r.path == target)
                                .map(|r| (r.text.clone(), r.cursor, r.anchor, this.rename_error().is_some()));
                            // Don't drag the row while it's being renamed.
                            let drag_target = if rename_text.is_some() {
                                None
                            } else {
                                Some(target.clone())
                            };
                            let icon = cloud_badged_icon(icon_element(&target, is_dir), cloud, 11.0);
                            let found_in = this
                                .tab(pane)
                                .search
                                .is_some()
                                .then(|| display_path(&Path::new("/").join(entry_folder(&name))));

                            items.push(
                                file_row(
                                    &name,
                                    is_dir,
                                    entry_size,
                                    folder_size,
                                    modified,
                                    entry_loaded,
                                    row_key,
                                    is_selected,
                                    ctx_active,
                                    widths,
                                    icon,
                                    is_dir,            // folders accept drops
                                    this.drop_hover == Some((pane, Some(ix))),
                                    rename_text,       // editable name when renaming
                                    found_in,
                                    cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                        // Cmd/Shift extend the selection; otherwise
                                        // folders open and files select / double-open.
                                        this.click_entry(pane, target.clone(), is_dir, ev, cx);
                                    }),
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        let (x, y) = (
                                            lu(ev.position.x),
                                            lu(ev.position.y),
                                        );
                                        this.open_context_menu(
                                            pane,
                                            x,
                                            y,
                                            Some((ctx_target.clone(), is_dir)),
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                    cx.listener(move |this, drag: &ExternalPaths, _, cx| {
                                        // Drop onto a folder → move (or upload) the file(s) into it.
                                        this.drop_files(pane, drop_target.clone(), drag.paths().to_vec(), cx);
                                    }),
                                    cx.listener(move |this, ev: &MouseDownEvent, _, _cx| {
                                        // Arm a file drag, but DON'T stop propagation:
                                        // the row's own click handler is an ANCESTOR of
                                        // the name cell this press lands on, and gpui
                                        // only registers a click if the row sees the
                                        // mouse-down too (swallowing it here made name
                                        // clicks select nothing). The marquee container
                                        // skips presses that armed a drag instead.
                                        if let Some(dp) = &drag_target {
                                            let (x, y) = (
                                                lu(ev.position.x),
                                                lu(ev.position.y),
                                            );
                                            this.drag_candidate = Some((pane, dp.clone(), (x, y)));
                                        }
                                    }),
                                    cx.listener(move |this, on: &bool, _, _| {
                                        if *on {
                                            this.hovered = Some((pane, hover_target.clone()));
                                        } else if this
                                            .hovered
                                            .as_ref()
                                            .is_some_and(|(hp, p)| *hp == pane && *p == hover_target)
                                        {
                                            this.hovered = None;
                                        }
                                    }),
                                )
                                .into_any_element(),
                            );
                        }
                        items
                    }),
                )
                .size_full()
                .track_scroll(scroll)
                .on_scroll_wheel(cx.listener(move |this, _: &ScrollWheelEvent, _, cx| {
                    this.active_pane = pane;
                    this.mark_scrolled(pane, cx);
                    cx.notify()
                }))
                // Vertical only: gpui would otherwise feed a purely sideways
                // swipe into the vertical scroll.
                .map(restrict_scroll_axis),
                                            ) // close listing div .child(uniform_list)
                                    ) // close content flex_col .child(listing div)
                            ) // close hscroll .child(content)
                    ) // close body .child(hscroll)
                    // Vertical scrollbar, pinned to the pane's right edge.
                    .children(self.scrollbar_thumb(pane, cx))
                    // Horizontal scrollbar, shown when columns overflow.
                    .children(self.h_scrollbar_thumb(pane, total_w, cx))
                    // (The filter box is rendered once at the pane level.)
                    .into_any_element()
    }

    /// The Icons view body: a virtualized grid of large icons.
    fn render_icons_body(&self, pane: usize, cx: &Context<Self>) -> AnyElement {
        let tab = self.tab(pane);
        let scroll = tab.scroll_handle.clone();
        let pane_dir = tab.current_dir.clone();
        let width = self.pane_list_width(pane).max(240.0);
        let cell_w = 108.0_f32;
        let cols = ((width / cell_w).floor() as usize).max(1);
        let n = if tab.find_query.is_some() {
            tab.find_results.len()
        } else {
            tab.entries.len()
        };
        let rows = n.div_ceil(cols);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            // Tracked drop target (see render_list_body) — no flicker.
            .when(
                (cx.has_active_drag() || self.remote_drag.is_some()) && self.drop_hover == Some((pane, None)),
                |s| s.bg(Theme::alpha(theme().accent, 0x22)),
            )
            .on_drop(cx.listener(move |this, drag: &ExternalPaths, _, cx| {
                this.drop_files(pane, pane_dir.clone(), drag.paths().to_vec(), cx);
            }))
            .child(
                uniform_list(
                    ("icons", pane),
                    rows,
                    cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                        let tab = this.tab(pane);
                        let find_active = tab.find_query.is_some();
                        let base_dir = tab.current_dir.clone();
                        let n = if find_active {
                            tab.find_results.len()
                        } else {
                            tab.entries.len()
                        };
                        let mut out: Vec<AnyElement> = Vec::with_capacity(range.len());
                        for row in range {
                            let mut cells: Vec<AnyElement> = Vec::with_capacity(cols);
                            for c in 0..cols {
                                let i = row * cols + c;
                                if i >= n {
                                    break;
                                }
                                let tab = this.tab(pane);
                                let entry_ix = if find_active { tab.find_results[i] } else { i };
                                let Some(entry) = tab.entries.get(entry_ix) else { continue };
                                let name = entry.name.clone();
                                let is_dir = entry.is_dir;
                                let target = base_dir.join(&name);
                                let selected = tab.selection.contains(&target);
                                let ctx_active = this.is_ctx_target(&target);
                                cells.push(icon_cell(pane, name, target, is_dir, selected, ctx_active, cell_w, cx));
                            }
                            out.push(div().flex().w_full().px_2().children(cells).into_any_element());
                        }
                        out
                    }),
                )
                .size_full()
                .track_scroll(scroll)
                .on_scroll_wheel(cx.listener(move |this, _: &ScrollWheelEvent, _, cx| {
                    this.active_pane = pane;
                    this.mark_scrolled(pane, cx);
                    cx.notify()
                })),
            )
            .children(self.scrollbar_thumb(pane, cx))
            // (The filter box is rendered once at the pane level.)
            .into_any_element()
    }

    /// The Column (Miller) view body: cascading folder columns.
    fn render_columns_body(&self, pane: usize, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        let tab = self.tab(pane);
        let mut dirs: Vec<PathBuf> = vec![tab.current_dir.clone()];
        dirs.extend(tab.col_chain.iter().cloned());
        let anchor = tab.anchor.clone();

        let mut cols: Vec<AnyElement> = Vec::new();
        for (i, dir) in dirs.iter().enumerate() {
            let entries = column_entries(dir, cx);
            let next_dir = dirs.get(i + 1).cloned();
            let mut rows: Vec<AnyElement> = Vec::new();
            for e in &entries {
                let target = dir.join(&e.name);
                let selected = next_dir.as_deref() == Some(target.as_path())
                    || anchor.as_deref() == Some(target.as_path())
                    || tab.selection.contains(&target);
                let ctx_active = self.is_ctx_target(&target);
                rows.push(column_row(pane, i, &e.name, target, e.is_dir, selected, ctx_active, cx));
            }
            let vscroll = col_scroll(pane, i);
            let thumb = static_scrollbar_thumb(&vscroll);
            cols.push(
                div()
                    .id(("col", pane * 100 + i))
                    .relative()
                    .flex_none()
                    .w(px(230.0))
                    .h_full()
                    .border_r_1()
                    .border_color(rgb(t.border))
                    .child(
                        div()
                            .id(("col-scroll", pane * 100 + i))
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&vscroll)
                            .flex()
                            .flex_col()
                            .py_1()
                            .children(rows),
                    )
                    .children(thumb)
                    .into_any_element(),
            );
        }

        // A focused file gets the preview as the last column, filling the free
        // space (Strata-style) — the side inspector steps aside in this view.
        let p = prefs();
        if p.preview && tab.remote.is_none() {
            if let Some(file) = anchor.as_ref().filter(|a| !a.is_dir()) {
                cols.push(
                    div()
                        .id(("col-preview", pane))
                        .flex_1()
                        .min_w(px(320.0))
                        .h_full()
                        .flex()
                        .flex_col()
                        .p_4()
                        .bg(rgb(t.sidebar))
                        .child(self.render_preview_stack(file, true, cx))
                        .into_any_element(),
                );
            }
        }
        div()
            .id(("columns", pane))
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .track_scroll(&tab.h_scroll)
            .flex()
            .flex_row()
            .children(cols)
            .into_any_element()
    }

    /// The Gallery view body: a large preview on top + a filmstrip below.
    fn render_gallery_body(&self, pane: usize, cx: &Context<Self>) -> AnyElement {
        let t = theme();
        let tab = self.tab(pane);
        let pane_dir = tab.current_dir.clone();
        let sel = tab.anchor.clone();

        // Top preview area (white page so documents stay readable). An image
        // fills a card that shrinks with the pane (up to 600pt), so a narrow
        // pane — e.g. with the inspector open — never lets it spill over.
        let card = || div().p_2().rounded_md().bg(rgb(0xffffff));
        let preview: AnyElement = match &sel {
            Some(p) => match lookup_preview(p) {
                Some(Some(handle)) => card()
                    .size_full()
                    .max_w(px(600.0))
                    .max_h(px(600.0))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(img(ImageSource::Render(handle)).absolute().size_full().object_fit(ObjectFit::Contain)),
                    )
                    .into_any_element(),
                // Not ready yet or unavailable → show the file's large icon.
                _ => card().child(icon_element_sized(p, false, 128.0)).into_any_element(),
            },
            None => card().text_color(rgb(t.text_dim)).child("Select an item").into_any_element(),
        };

        // Filmstrip (capped for very large directories).
        let mut strip: Vec<AnyElement> = Vec::new();
        for entry in tab.entries.iter().take(400) {
            let name = entry.name.clone();
            let is_dir = entry.is_dir;
            let target = pane_dir.join(&name);
            let cloud = self.cloud_state(&target, is_dir);
            let selected = tab.selection.contains(&target);
            let nav_t = target.clone();
            strip.push(
                div()
                    .id(SharedString::from(format!("film:{}", target.to_string_lossy())))
                    .flex_none()
                    .w(px(80.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(rgb(t.row_selected)))
                    .hover(|s| s.bg(rgb(t.hover)))
                    .child(cloud_badged_icon(icon_element_sized(&target, is_dir, 44.0), cloud, 16.0))
                    .child(div().w_full().truncate().text_xs().text_color(rgb(t.row_text(selected, t.text_muted))).child(name))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        let mods = ev.modifiers();
                        if mods.platform {
                            this.toggle_entry(pane, nav_t.clone(), cx);
                        } else if mods.shift {
                            this.range_select(pane, nav_t.clone(), cx);
                        } else if ev.click_count() >= 2 {
                            this.open_path(pane, nav_t.clone(), is_dir, cx);
                        } else {
                            this.select_entry(pane, nav_t.clone(), cx);
                        }
                    }))
                    .into_any_element(),
            );
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(preview),
            )
            .child(
                div()
                    .id(("filmstrip", pane))
                    .flex_none()
                    .h(px(108.0))
                    .overflow_x_scroll()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .border_t_1()
                    .border_color(rgb(t.border))
                    .bg(rgb(t.sidebar))
                    .children(strip),
            )
            .into_any_element()
    }

    /// Read-only horizontal scroll indicator for a pane's columns. Returns
    /// `None` when the columns fit (no horizontal overflow).
    /// Geometry of a pane's horizontal scrollbar: (viewport, max scroll,
    /// thumb width, thumb left) — `None` when the columns fit.
    fn hbar_geometry(&self, pane: usize, total_w: f32) -> Option<(f32, f32, f32, f32)> {
        let base = &self.tab(pane).h_scroll;
        let viewport = lu(base.bounds().size.width);
        let max = total_w - viewport;
        if viewport <= 1.0 || max <= 1.0 {
            return None;
        }
        let scrolled = (-(lu(base.offset().x))).clamp(0.0, max);
        let thumb_w = (viewport * viewport / total_w).clamp(28.0, viewport);
        let thumb_left = (viewport - thumb_w) * (scrolled / max);
        Some((viewport, max, thumb_w, thumb_left))
    }

    /// The horizontal scrollbar: drag the thumb, or press the track to jump
    /// there (and keep dragging).
    fn h_scrollbar_thumb(&self, pane: usize, total_w: f32, cx: &Context<Self>) -> Option<AnyElement> {
        let (_, _, thumb_w, thumb_left) = self.hbar_geometry(pane, total_w)?;
        let dragging = self.hbar_drag.is_some_and(|d| d.0 == pane);
        Some(
            div()
                .id(("hbar", pane))
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.begin_hbar_drag(pane, total_w, lu(ev.position.x), cx);
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(2.0))
                        .left(px(thumb_left))
                        .h(px(8.0))
                        .w(px(thumb_w))
                        .rounded_full()
                        .bg(Theme::alpha(theme().text, if dragging { 0x66 } else { 0x33 }))
                        .hover(|s| s.bg(Theme::alpha(theme().text, 0x55))),
                )
                .into_any_element(),
        )
    }

    /// Press on the horizontal scrollbar: on the thumb, grab it where it is;
    /// on the track, jump the thumb's center to the cursor first.
    fn begin_hbar_drag(&mut self, pane: usize, total_w: f32, x: f32, cx: &mut Context<Self>) {
        let Some((viewport, max, thumb_w, thumb_left)) = self.hbar_geometry(pane, total_w) else {
            return;
        };
        self.active_pane = pane;
        let h = self.tab(pane).h_scroll.clone();
        let origin = lu(h.bounds().origin.x);
        let local = x - origin;
        let travel = (viewport - thumb_w).max(1.0);
        let mut scrolled = (-(lu(h.offset().x))).clamp(0.0, max);
        if local < thumb_left || local > thumb_left + thumb_w {
            let left = (local - thumb_w / 2.0).clamp(0.0, travel);
            scrolled = left / travel * max;
            let y = h.offset().y;
            h.set_offset(point(px(-scrolled), y));
        }
        self.hbar_drag = Some((pane, x, scrolled));
        cx.stop_propagation();
        cx.notify();
    }

    fn update_hbar_drag(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some((pane, start_x, start_scrolled)) = self.hbar_drag else { return };
        if pane >= self.panes.len() {
            return;
        }
        let fw = self.fitted_widths(pane);
        let total_w = fw.name + fw.kind + fw.date + fw.size + 24.0;
        let Some((viewport, max, thumb_w, _)) = self.hbar_geometry(pane, total_w) else { return };
        let travel = (viewport - thumb_w).max(1.0);
        let scrolled = (start_scrolled + (x - start_x) * (max / travel)).clamp(0.0, max);
        let h = self.tab(pane).h_scroll.clone();
        let y = h.offset().y;
        h.set_offset(point(px(-scrolled), y));
        cx.notify();
    }

    /// The non-scrolling header row with labels and drag-to-resize handles.
    fn column_header(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let w = self.fitted_widths(pane);
        let key = self.tab(pane).sort_key;
        let asc = self.tab(pane).sort_asc;
        // Search results show where each hit is instead of its kind.
        let (second, second_sort) =
            if self.tab(pane).search.is_some() { ("Found in", SortKey::Folder) } else { ("Kind", SortKey::Kind) };
        div()
            .flex()
            .items_center()
            .flex_none()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(rgb(theme().text_dim))
            .border_b_1()
            .border_color(rgb(theme().border))
            .child(header_cell(pane, "Name", w.name, Column::Name, SortKey::Name, ICON_W + 8.0, false, key, asc, cx))
            .child(header_cell(pane, second, w.kind, Column::Kind, second_sort, 0.0, false, key, asc, cx))
            .child(header_cell(pane, "Date Modified", w.date, Column::Date, SortKey::Modified, 0.0, false, key, asc, cx))
            .child(header_cell(pane, "Size", w.size, Column::Size, SortKey::Size, 0.0, true, key, asc, cx))
            // Slack space after the last column.
            .child(div().flex_1())
    }
}

/// A header cell: a clickable sort label plus a drag handle on its right edge
/// that resizes the column. `left_pad` aligns the Name label past the row icon;
/// `align_right` right-justifies (for Size).
#[allow(clippy::too_many_arguments)]
fn header_cell(
    pane: usize,
    label: &str,
    width: f32,
    col: Column,
    sort: SortKey,
    left_pad: f32,
    align_right: bool,
    cur_key: SortKey,
    cur_asc: bool,
    cx: &Context<Shuffle>,
) -> impl IntoElement {
    let active = cur_key == sort;
    let arrow = if active {
        if cur_asc { " ▲" } else { " ▼" }
    } else {
        ""
    };
    let mut label_box = div()
        .id(("hdr", pane * 10 + col.key()))
        .flex_1()
        .min_w_0()
        .truncate()
        .cursor_pointer()
        .when(active, |s| s.text_color(rgb(theme().text)))
        .hover(|s| s.text_color(rgb(theme().text)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.set_sort(pane, sort, cx);
        }));
    if left_pad > 0.0 {
        label_box = label_box.pl(px(left_pad));
    }
    if align_right {
        label_box = label_box.flex().justify_end().pr_2();
    }

    div()
        .flex_none()
        .w(px(width))
        .h_full()
        .flex()
        .items_center()
        .child(label_box.child(format!("{label}{arrow}")))
        // Drag handle: a wide grab zone centered on a visible 1px divider line.
        .child(
            div()
                .id(("resize", col.key()))
                .flex_none()
                .w(px(11.0))
                .h_full()
                .flex()
                .justify_center()
                .cursor(CursorStyle::ResizeLeftRight)
                .child(div().w(px(1.0)).h_full().bg(rgb(theme().border_strong)))
                .hover(|s| s.bg(rgb(theme().selected)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.begin_resize(pane, col, lu(ev.position.x));
                        cx.notify();
                    }),
                ),
        )
}

impl EntityInputHandler for Shuffle {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let f = self.text_field()?;
        let (text, _) = self.field_state(f);
        let units: Vec<u16> = text.encode_utf16().collect();
        let (a, b) = (range.start.min(units.len()), range.end.min(units.len()));
        *adjusted = Some(a..b);
        Some(String::from_utf16_lossy(&units[a..b]))
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let f = self.text_field()?;
        let (text, cursor) = self.field_state(f);
        let at = utf16_at(&text, cursor);
        Some(UTF16Selection { range: at..at, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        let (f, n) = self.ime_marked?;
        if self.text_field() != Some(f) {
            return None;
        }
        let (text, cursor) = self.field_state(f);
        Some(utf16_at(&text, cursor.saturating_sub(n))..utf16_at(&text, cursor))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.ime_marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(f) = self.text_field() else { return };
        let n = self.ime_replaced_chars(f, range);
        self.field_delete_before(f, n);
        self.field_insert(f, text, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(f) = self.text_field() else { return };
        let n = self.ime_replaced_chars(f, range);
        self.field_delete_before(f, n);
        self.field_insert(f, new_text, cx);
        let len = new_text.chars().count();
        self.ime_marked = (len > 0).then_some((f, len));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element_bounds: Bounds<gpui::Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<gpui::Pixels>> {
        // Near the top of the window, where the fields live — good enough
        // for placing an IME candidate window.
        Some(Bounds { origin: element_bounds.origin + point(px(240.0), px(80.0)), size: size(px(2.0), px(18.0)) })
    }

    fn character_index_for_point(&mut self, _: gpui::Point<gpui::Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Render for Shuffle {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        apply_ui_scale(window);
        let t = theme();
        let size = window.bounds().size;
        self.window_size = (f32::from(size.width), f32::from(size.height));
        MAIN_WINDOW_SIZE.set(self.window_size);
        // Kick off any pending waterfall folder reads before rendering the tree.
        self.ensure_waterfall_loaded(cx);
        self.ensure_tree_loaded(cx);
        // Leaving a Settings tab (focus was inside it): hand the keyboard back
        // to the browser, or keystrokes would go nowhere.
        if !self.active_tab().settings {
            if let Some(sv) = &self.settings_view {
                if sv.read(cx).focus.is_focused(window) {
                    window.focus(&self.focus);
                }
            }
        }
        // The native media player shows only while its file is previewed and
        // nothing gpui-drawn needs to sit on top of it.
        let target = self.media_target();
        let showing = MEDIA.with(|m| m.borrow().as_ref().and_then(|mv| mv.path.clone()));
        if showing.is_some() && showing != target {
            media_hide();
        }
        // Keep the folder watcher on whatever is now on screen.
        self.sync_watches();
        // Main row: sidebar | content (canvas) | optional inspector.
        let sidebar_w = self.sidebar_width(window);
        let mut main_row = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .child(self.render_sidebar(sidebar_w, cx))
            .child(self.render_content(cx));
        if let Some(inspector) = self.render_inspector(cx) {
            main_row = main_row.child(inspector);
        }
        // Last, so it sits above the content it overlaps by a few pixels.
        if let Some(grip) = self.render_sidebar_grip(sidebar_w, cx) {
            main_row = main_row.child(grip);
        }

        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(t.bg))
            .text_color(rgb(t.text))
            .text_sm()
            // Focusable so it receives key events (Cmd+P, palette typing).
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            // Native menu-bar actions (File / View / Go menus).
            .on_action(cx.listener(|this, _: &NewTab, _, cx| {
                let p = this.active_pane;
                this.new_tab_in(p, cx);
            }))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| {
                let p = this.active_pane;
                this.new_folder(p, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| {
                let p = this.active_pane;
                let t = this.pane(p).active;
                this.close_tab(p, t, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveToTrash, _, cx| {
                let p = this.active_pane;
                this.request_delete(p, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewList, _, cx| {
                let p = this.active_pane;
                this.set_view(p, ViewMode::List, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewIcons, _, cx| {
                let p = this.active_pane;
                this.set_view(p, ViewMode::Icons, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewColumns, _, cx| {
                let p = this.active_pane;
                this.set_view(p, ViewMode::Columns, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewGallery, _, cx| {
                let p = this.active_pane;
                this.set_view(p, ViewMode::Gallery, cx);
            }))
            .on_action(cx.listener(|_, _: &ToggleSidebar, _, cx| {
                let mut np = prefs();
                np.sidebar_collapsed = !np.sidebar_collapsed;
                apply_prefs(np, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| {
                let p = this.active_pane;
                this.go_back(p, cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| {
                let p = this.active_pane;
                this.go_forward(p, cx);
            }))
            .on_action(cx.listener(|this, _: &GoHome, _, cx| {
                this.navigate_to(home_dir(), cx);
            }))
            .on_action(cx.listener(|this, _: &GoApplications, _, cx| {
                this.navigate_to(PathBuf::from("/Applications"), cx);
            }))
            .on_action(cx.listener(|this, _: &GoComputer, _, cx| {
                this.navigate_to(PathBuf::from("/"), cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.toggle_search(window, cx);
            }))
            // Track column drags anywhere in the window so the cursor can leave
            // the thin handle without dropping the resize.
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                let x = lu(ev.position.x);
                let y = lu(ev.position.y);
                // A press-then-move on a file row becomes a native OS drag (so
                // files can be dropped into Finder or any other app).
                this.maybe_start_os_drag(x, y, window, cx);
                if let Some(d) = this.remote_drag.as_mut() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        d.pos = (x, y);
                    } else {
                        // Released outside the window: drop nothing.
                        this.remote_drag = None;
                        this.drop_hover = None;
                    }
                    cx.notify();
                }
                this.update_resize(x, cx);
                this.update_scroll_drag(y, cx);
                this.update_hbar_drag(x, cx);
                this.update_preview_drag(x, cx);
                this.update_sidebar_drag(x, window, cx);
                this.update_divider(x, cx);
                this.update_marquee(x, y, cx);
                this.update_drop_hover(x, y, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &gpui::MouseUpEvent, _, cx| {
                    this.drag_candidate = None;
                    if let Some(d) = this.remote_drag.take() {
                        let (x, y) = (lu(ev.position.x), lu(ev.position.y));
                        this.finish_remote_drag(d, x, y, cx);
                    }
                    this.end_resize();
                    this.end_scroll_drag(cx);
                    this.hbar_drag = None;
                    this.preview_drag = None;
                    if this.sidebar_drag.take().is_some() {
                        cx.notify();
                    }
                    this.divider_drag = None;
                    this.end_marquee(cx);
                    // A native file drag ends as a synthesized mouse-up.
                    if this.drop_hover.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            // A slim titlebar strip in the app's own background color. With the
            // OS titlebar transparent, this is what shows behind the traffic
            // lights, and it keeps the content clear of them.
            .child(title_strip(self.title_text(), self.title_copied, window, cx));

        // The update bar (available / downloading / failed), just under the titlebar.
        if let Some(banner) = self.render_update_banner(cx) {
            root = root.child(banner);
        }
        // SFTP error bar (connection / transfer failure).
        if let Some(err) = self.remote_error.clone() {
            let err = match ssh::parse_unknown_host(&err) {
                Some(u) => format!("“{}” presented a server key Shuffle hasn't seen. Connect to it from the sidebar to review it.", u.display),
                None => err,
            };
            root = root.child(
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1p5()
                    .bg(rgb(0xef4444))
                    .text_color(rgb(0xffffff))
                    .child(div().flex_none().child("⚠"))
                    .child(div().flex_1().min_w_0().truncate().child(err))
                    .child(
                        div()
                            .id("sftp-err-dismiss")
                            .flex_none()
                            .px_2()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(0xffffff33)))
                            .child("✕")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.remote_error = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        // Cloud sync status (neutral; clears itself).
        if let Some(msg) = self.notice.clone() {
            root = root.child(
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1p5()
                    .bg(rgb(t.accent))
                    .text_color(rgb(0xffffff))
                    .child(div().flex_none().child("↻"))
                    .child(div().flex_1().min_w_0().truncate().child(msg)),
            );
        }

        root = root.child(main_row);
        root = root.child(self.render_footer(cx));

        // Terminal-mode command bar at the bottom.
        if prefs().terminal {
            root = root.child(self.render_terminal_bar(cx));
        }

        if let Some(panel) = self.render_jobs_panel(cx) {
            root = root.child(panel);
        }
        // While a text field is active, take typing through macOS's text
        // input system (dead keys, accents, IMEs) instead of raw keys.
        if self.text_field().is_some() {
            let focus = self.focus.clone();
            let entity = cx.entity();
            root = root.child(
                gpui::canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                    },
                )
                .absolute()
                .size_full(),
            );
        } else {
            self.ime_marked = None;
        }
        if self.palette_open {
            root = root.child(self.render_palette(cx));
        }
        if self.context_menu.is_some() {
            root = root.child(self.render_context_menu(window.viewport_size(), cx));
        }
        if let Some((p, x, y)) = self.sort_menu {
            root = root.child(self.render_sort_menu(p, x, y, cx));
        }
        if let Some(d) = &self.remote_drag {
            let label = match d.items.as_slice() {
                [(p, _)] => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                items => format!("{} items", items.len()),
            };
            let t = theme();
            root = root.child(gpui::deferred(
                anchored().position(point(px(d.pos.0 + 14.0), px(d.pos.1 + 10.0))).child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(t.surface))
                        .border_1()
                        .border_color(rgb(t.border_strong))
                        .shadow_lg()
                        .text_sm()
                        .text_color(rgb(t.text))
                        .child(label),
                ),
            ));
        }
        if self.confirm_delete.is_some() {
            root = root.child(self.render_confirm_delete(cx));
        }
        if self.host_trust.is_some() {
            root = root.child(self.render_host_trust(cx));
        }
        if self.pending_paste.is_some() {
            root = root.child(self.render_paste_conflict(cx));
        }
        if self.info_panel.is_some() {
            root = root.child(self.render_info_panel(cx));
        }
        if self.batch_rename.is_some() {
            root = root.child(self.render_batch_rename(cx));
        }
        if self.shortcut_help.is_some() {
            root = root.child(self.render_shortcut_help(cx));
        }
        if self.ssh_ask {
            root = root.child(self.render_ssh_prompt(cx));
        }
        if self.server_dialog.is_some() {
            root = root.child(self.render_server_dialog(cx));
        }
        if self.sidebar_menu.is_some() {
            root = root.child(self.render_sidebar_menu(cx));
        }
        if self.group_dialog.is_some() {
            root = root.child(self.render_group_dialog(cx));
        }
        if prefs().show_fps {
            root = root.child(fps_overlay());
        }
        root
    }
}

/// Build a sidebar nav item that navigates to `target`, and push it onto `items`.
#[allow(clippy::too_many_arguments)]
fn push_nav(
    items: &mut Vec<AnyElement>,
    cx: &Context<Shuffle>,
    key: &mut usize,
    label: String,
    icon_key: String,
    target: PathBuf,
    current: &Path,
    collapsed: bool,
    tree: Option<TreeSlot>,
    menu: Option<SidebarTarget>,
) {
    *key += 1;
    let (leading, node) = TreeSlot::split(tree);
    let active = target.as_path() == current;
    let nav_target = target.clone();
    // Tooltip: the friendly path (`~/Documents/Projects`). When expanded the
    // label is already visible, so lead with it for clarity.
    let path_str = display_path(&target);
    let tooltip = if collapsed || path_str == label {
        format!("{label}\n{path_str}")
    } else {
        path_str
    };
    let item = nav_item(
        label,
        tooltip,
        sidebar_icon(&icon_key, 16.0),
        *key,
        active,
        collapsed,
        cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if !this.sidebar_click(ev, node.clone(), &nav_target, cx) {
                this.navigate_to(nav_target.clone(), cx);
            }
        }),
        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            if let Some(menu) = &menu {
                let (x, y) = (lu(ev.position.x), lu(ev.position.y));
                this.open_sidebar_menu(x, y, menu.clone(), cx);
                cx.stop_propagation();
            }
        }),
        leading,
    );
    items.push(item.into_any_element());
}

/// A phone's sidebar row: click opens its storages in a new tab.
fn push_phone_nav(items: &mut Vec<AnyElement>, cx: &Context<Shuffle>, key: &mut usize, phone: MtpPhone, collapsed: bool) {
    *key += 1;
    let label = phone.name.clone();
    let icon = div().w(px(16.0)).flex().justify_center().child("📱").into_any_element();
    let item = nav_item(
        label.clone(),
        format!("{label}\nAndroid phone (MTP) on USB"),
        icon,
        *key,
        false,
        collapsed,
        cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.open_phone(phone.clone(), cx);
        }),
        |_, _, _| {},
        None,
    );
    items.push(item.into_any_element());
}

/// A mounted volume row in the sidebar: navigates like [`push_nav`], with a ⏏
/// button and a right-click menu (Open / Eject).
#[allow(clippy::too_many_arguments)]
fn push_volume_nav(
    items: &mut Vec<AnyElement>,
    cx: &Context<Shuffle>,
    key: &mut usize,
    label: String,
    target: PathBuf,
    current: &Path,
    collapsed: bool,
    tree: Option<TreeSlot>,
) {
    *key += 1;
    let (leading, node) = TreeSlot::split(tree);
    let t = theme();
    let active = target.as_path() == current;
    let tooltip = format!("{label}\n{}", display_path(&target));
    let nav_target = target.clone();
    let right_target = target.clone();
    let eject_target = target.clone();
    let eject = div()
        .id(("eject", *key))
        .flex_none()
        .px_1()
        .rounded_sm()
        .text_color(rgb(t.text_dim))
        .hover(|s| s.bg(rgb(t.selected)).text_color(rgb(t.text)))
        .child("\u{23cf}")
        .tooltip(tip(format!("Eject \u{201c}{label}\u{201d}")))
        // Keep the row's own click (navigate) from firing underneath.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.eject_volume(eject_target.clone(), cx);
        }))
        .into_any_element();
    let item = nav_item_with(
        label,
        tooltip,
        sidebar_icon(&target.to_string_lossy(), 16.0),
        *key,
        active,
        collapsed,
        cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if !this.sidebar_click(ev, node.clone(), &nav_target, cx) {
                this.navigate_to(nav_target.clone(), cx);
            }
        }),
        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            let (x, y) = (lu(ev.position.x), lu(ev.position.y));
            this.open_sidebar_menu(x, y, SidebarTarget::Volume(right_target.clone()), cx);
            cx.stop_propagation();
        }),
        leading,
        Some(eject),
    );
    items.push(item.into_any_element());
}

/// Eject (or, for network shares, unmount) the volume mounted at `path`.
/// Returns an error message on failure (e.g. "in use by …").
fn eject_mount(path: &Path) -> Result<(), String> {
    let run = |verb: &str| {
        Command::new("diskutil")
            .arg(verb)
            .arg(path)
            .output()
            .map_err(|e| e.to_string())
            .and_then(|o| {
                if o.status.success() {
                    Ok(())
                } else {
                    let mut msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if msg.is_empty() {
                        msg = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    }
                    Err(msg.lines().last().unwrap_or("unknown error").to_string())
                }
            })
    };
    // `eject` takes the whole physical disk (all its partitions) offline, as
    // Finder does; shares and some images only support `unmount`.
    run("eject").or_else(|e| if path.exists() { run("unmount").map_err(|_| e) } else { Ok(()) })
}

/// Like [`push_nav`] but for a bookmark, which may be a file or a folder:
/// folders navigate, files open in their default app, and the icon reflects the
/// file type.
#[allow(clippy::too_many_arguments)]
fn push_bookmark_nav(
    items: &mut Vec<AnyElement>,
    cx: &Context<Shuffle>,
    key: &mut usize,
    index: usize,
    target: PathBuf,
    current: &Path,
    collapsed: bool,
    tree: Option<TreeSlot>,
) {
    *key += 1;
    let (leading, node) = TreeSlot::split(tree);
    let is_dir = cached_is_dir(&target);
    let active = is_dir && target.as_path() == current;
    let label = path_label(&target);
    let path_str = display_path(&target);
    let tooltip = if collapsed || path_str == label {
        format!("{label}\n{path_str}")
    } else {
        path_str
    };
    let nav_target = target.clone();
    let right_target = target.clone();
    let item = nav_item(
        label,
        tooltip,
        icon_element(&target, is_dir),
        *key,
        active,
        collapsed,
        cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if this.sidebar_click(ev, node.clone(), &nav_target, cx) {
                return;
            }
            if nav_target.is_dir() {
                this.navigate_to(nav_target.clone(), cx);
            } else {
                let _ = Command::new("open").arg(&nav_target).spawn();
            }
        }),
        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            let (x, y) = (lu(ev.position.x), lu(ev.position.y));
            this.open_sidebar_menu(x, y, SidebarTarget::Bookmark(right_target.clone()), cx);
            cx.stop_propagation();
        }),
        leading,
    );
    // Drag a bookmark onto another to move it there.
    let drag_label = path_label(&target);
    items.push(
        div()
            .id(("bm-drag", index))
            .rounded_md()
            .on_drag(BookmarkDrag(index), move |_, _, _, cx| cx.new(|_| TabDragPreview { label: drag_label.clone() }))
            .drag_over::<BookmarkDrag>(|s, _, _, _| s.bg(Theme::alpha(theme().accent, 0x33)))
            .on_drop(cx.listener(move |this, from: &BookmarkDrag, _, cx| {
                this.move_bookmark(from.0, index, cx);
            }))
            .child(item)
            .into_any_element(),
    );
}

/// A group member row: click opens/navigates, right-click offers "Remove from
/// Group". `gidx` is the owning group's index.
#[allow(clippy::too_many_arguments)]
fn push_group_member(
    items: &mut Vec<AnyElement>,
    cx: &Context<Shuffle>,
    key: &mut usize,
    gidx: usize,
    target: PathBuf,
    current: &Path,
    collapsed: bool,
    tree: Option<TreeSlot>,
) {
    *key += 1;
    let (leading, node) = TreeSlot::split(tree);
    let is_dir = cached_is_dir(&target);
    let active = is_dir && target.as_path() == current;
    let label = path_label(&target);
    let path_str = display_path(&target);
    let tooltip = if collapsed || path_str == label {
        format!("{label}\n{path_str}")
    } else {
        path_str
    };
    let nav_target = target.clone();
    let right_target = target.clone();
    let item = nav_item(
        label,
        tooltip,
        icon_element(&target, is_dir),
        *key,
        active,
        collapsed,
        cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if this.sidebar_click(ev, node.clone(), &nav_target, cx) {
                return;
            }
            if nav_target.is_dir() {
                this.navigate_to(nav_target.clone(), cx);
            } else {
                let _ = Command::new("open").arg(&nav_target).spawn();
            }
        }),
        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            let (x, y) = (lu(ev.position.x), lu(ev.position.y));
            this.open_sidebar_menu(
                x,
                y,
                SidebarTarget::GroupMember(gidx, right_target.clone()),
                cx,
            );
            cx.stop_propagation();
        }),
        leading,
    );
    items.push(item.into_any_element());
}

/// A 1px separator used between sections in the collapsed rail.
fn push_divider(items: &mut Vec<AnyElement>) {
    items.push(
        div()
            .mx_2()
            .my_1()
            .h(px(1.0))
            .bg(rgb(theme().border))
            .into_any_element(),
    );
}

/// The active folder as the title strip shows and copies it: the full local
/// path, or an `sftp://` URL for a folder on a server.
fn title_path(dir: &Path, remote: Option<&SftpServer>) -> String {
    match remote {
        Some(server) => format!("sftp://{}{}", server.display(), dir.display()),
        None => dir.display().to_string(),
    }
}

/// `path` as it fits the title strip: whole, or with leading folders replaced
/// by "…/" until `fits` accepts it. The last folder's name always stays.
fn shorten_path_start(path: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(path) {
        return path.to_string();
    }
    let tails: Vec<String> = path
        .match_indices('/')
        .map(|(i, _)| &path[i + 1..])
        .filter(|rest| !rest.is_empty() && !rest.starts_with('/'))
        .map(|rest| format!("…/{rest}"))
        .collect();
    match tails.iter().find(|tail| fits(tail)) {
        Some(tail) => tail.clone(),
        None => tails.last().cloned().unwrap_or_else(|| path.to_string()),
    }
}

/// The titlebar strip's horizontal padding on each side (clear of the
/// traffic lights).
const TITLE_STRIP_PAD: f32 = 80.0;

/// `path` shortened from the start to fit the title strip of `window`,
/// measured in the strip's font (GPUI can only cut text at the end, which
/// would hide the folder's own name).
fn fitted_title(path: String, window: &Window) -> String {
    let room = lu(window.viewport_size().width) - 2.0 * TITLE_STRIP_PAD;
    let font_size = window.rem_size() * 0.875; // text_sm
    let style = window.text_style();
    shorten_path_start(&path, |s| {
        let line = window.text_system().layout_line(s, font_size, &[style.to_run(s.len())], None);
        lu(line.width) <= room
    })
}

/// The titlebar strip in the app's own background color, with `title`
/// centred in it, clear of the traffic lights. It shows the title shortened
/// to fit; clicking copies it whole (with a short "Copied" badge while
/// `copied`). A double-click anywhere on the strip does what macOS's
/// title-bar double-click setting says (zoom by default), as a native title
/// bar would.
fn title_strip(title: Option<String>, copied: bool, window: &Window, cx: &Context<Shuffle>) -> AnyElement {
    let t = theme();
    div()
        .id("title-strip")
        .on_click(|ev: &ClickEvent, window, _| {
            if ev.click_count() == 2 {
                window.titlebar_double_click();
            }
        })
        .flex_none()
        .w_full()
        .h(px(TITLEBAR_H))
        .bg(rgb(t.bg))
        .flex()
        .items_center()
        .justify_center()
        .px(px(TITLE_STRIP_PAD))
        .children(title.map(|title| {
            let copy = title.clone();
            let title = fitted_title(title, window);
            div()
                .id("title-path")
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(rgb(t.text_dim))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(t.text)))
                .child(title)
                .tooltip(tip("Click to copy path"))
                .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                    if ev.click_count() == 1 {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        this.flash_title_copied(cx);
                    }
                }))
        }))
        .when(copied, |strip| {
            strip.child(
                div()
                    .flex_none()
                    .ml_2()
                    .px_2()
                    .rounded_md()
                    .bg(rgb(t.surface))
                    .text_xs()
                    .text_color(rgb(t.text_muted))
                    .child("Copied"),
            )
        })
        .into_any_element()
}

/// A path shown with the home directory abbreviated to `~`.
fn display_path(p: &Path) -> String {
    let home = home_dir();
    if let Ok(rest) = p.strip_prefix(&home) {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    p.display().to_string()
}

/// A back/forward navigation arrow. Dimmed and inert when `enabled` is false.
fn nav_arrow(
    id: impl Into<ElementId>,
    glyph: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let t = theme();
    let base = div()
        .id(id)
        .flex_none()
        .w(px(22.0))
        .h(px(22.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .text_color(if enabled { rgb(t.text) } else { rgb(t.text_dim) })
        .child(glyph);
    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgb(t.hover)))
            .on_click(on_click)
            .into_any_element()
    } else {
        base.into_any_element()
    }
}

/// One clickable breadcrumb segment that navigates `pane` to `full` when clicked.
fn breadcrumb_seg(
    key: usize,
    pane: usize,
    label: String,
    full: PathBuf,
    active: bool,
    // The crumb for the pane's CURRENT directory: clicking it would only
    // re-navigate to where you already are, so it opens the command palette
    // targeted at that folder instead (Copy path / Reveal / new tab / …).
    is_current: bool,
    cx: &Context<Shuffle>,
) -> AnyElement {
    let t = theme();
    div()
        .id(("crumb", key))
        .flex_none()
        .px_1()
        .h(px(20.0))
        .flex()
        .items_center()
        .rounded_md()
        .cursor_pointer()
        .text_color(if active { rgb(t.text) } else { rgb(t.text_dim) })
        .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
        .child(label)
        .when(is_current, |d| d.tooltip(tip("Actions for this folder…")))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            if is_current {
                this.open_palette_for_path(pane, full.clone(), window, cx);
            } else {
                this.navigate_in(pane, full.clone(), cx);
            }
            cx.stop_propagation();
        }))
        .into_any_element()
}

/// The "/" divider between breadcrumb segments.
fn breadcrumb_sep() -> AnyElement {
    div()
        .flex_none()
        .px(px(2.0))
        .text_color(rgb(theme().text_dim))
        .child("/")
        .into_any_element()
}

/// Expand a leading `~` to the home directory.
fn expand_path(s: &str) -> PathBuf {
    if s == "~" {
        home_dir()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(s)
    }
}

/// Resolve a `cd` argument against `cwd` (handles `~`, absolute, relative, `..`).
fn resolve_dir(cwd: &Path, arg: &str) -> PathBuf {
    let arg = arg.trim();
    if arg.is_empty() || arg == "~" {
        return if arg == "~" { home_dir() } else { cwd.to_path_buf() };
    }
    if let Some(rest) = arg.strip_prefix("~/") {
        return normalize_path(&home_dir().join(rest));
    }
    let p = PathBuf::from(arg);
    let joined = if p.is_absolute() { p } else { cwd.join(p) };
    normalize_path(&joined)
}

/// Lexically normalize a path, collapsing `.` and `..` without touching disk.
fn normalize_path(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Longest common string prefix across the given strings.
fn longest_common_prefix<'a>(it: impl Iterator<Item = &'a str>) -> String {
    let mut prefix: Option<String> = None;
    for s in it {
        match prefix {
            None => prefix = Some(s.to_string()),
            Some(ref mut p) => {
                let common: String = p
                    .chars()
                    .zip(s.chars())
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a)
                    .collect();
                *p = common;
            }
        }
    }
    prefix.unwrap_or_default()
}

/// Open the Settings window (shared by the menu action and the palette).
fn open_settings_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(real_px(760.0), real_px(560.0)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Settings".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(Settings::new);
            window.focus(&view.read(cx).focus);
            view
        },
    )
    .ok();
    cx.activate(true);
}

/// One clickable row in the right-click context menu.
/// Append a separator, unless the menu is empty or one is already last
/// (sections are conditional, so back-to-back separators would show up).
fn push_menu_sep(nodes: &mut Vec<MenuNode>) {
    if !matches!(nodes.last(), None | Some(MenuNode::Sep)) {
        nodes.push(MenuNode::Sep);
    }
}

/// Move a menu highlight by `delta`, wrapping and skipping rows that can't be
/// selected (separators, disabled). `None` starts from the appropriate end.
fn step_menu_sel(nodes: &[MenuNode], cur: Option<usize>, delta: isize) -> Option<usize> {
    let n = nodes.len() as isize;
    if n == 0 {
        return None;
    }
    let mut i = match cur {
        Some(c) => c as isize,
        None => {
            if delta > 0 {
                -1
            } else {
                n
            }
        }
    };
    for _ in 0..n {
        i += delta;
        if i < 0 {
            i = n - 1;
        } else if i >= n {
            i = 0;
        }
        if nodes[i as usize].selectable() {
            return Some(i as usize);
        }
    }
    cur
}

/// Preview files with Quick Look (the same viewer as pressing ⇧Space).
fn quick_look_paths(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let _ = Command::new("qlmanage")
        .arg("-p")
        .args(paths)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Put files on the general pasteboard as file URLs — Finder, Terminal, and
/// every other app understand a paste after this (same writer the drag-out
/// code uses).
fn copy_files_to_pasteboard(paths: &[PathBuf]) {
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::NSArray;
    let pb = NSPasteboard::generalPasteboard();
    let _ = pb.clearContents();
    let urls: Vec<_> = paths
        .iter()
        .map(|p| NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())))
        .collect();
    let writers: Vec<&ProtocolObject<dyn NSPasteboardWriting>> =
        urls.iter().map(|u| ProtocolObject::from_ref(&**u)).collect();
    let _ = pb.writeObjects(&NSArray::from_slice(&writers));
}

/// Read file URLs off the general pasteboard (whatever Copy above — or
/// Finder's ⌘C — put there).
fn pasteboard_file_paths() -> Vec<PathBuf> {
    use objc2_app_kit::NSPasteboard;
    let pb = NSPasteboard::generalPasteboard();
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter() {
        let Some(s) = item.stringForType(&NSString::from_str("public.file-url")) else {
            continue;
        };
        if let Some(p) = file_url_to_path(&s.to_string()) {
            if p.exists() {
                out.push(p);
            }
        }
    }
    out
}

/// "file:///Users/x/My%20File.txt" → PathBuf (strips the host, percent-decodes).
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // Skip a host component if present (file://localhost/…).
    let rest = if rest.starts_with('/') {
        rest
    } else {
        &rest[rest.find('/')?..]
    };
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let bytes = rest.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    if s.is_empty() || s == "/" {
        None
    } else {
        Some(PathBuf::from(s.trim_end_matches('/')))
    }
}

fn ctx_item(
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(label)
        .flex()
        .items_center()
        .mx_1()
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_color(rgb(menu_style().text))
        .hover(|s| s.bg(rgb(theme().selected)))
        .child(label)
        .on_click(on_click)
}

fn ctx_separator() -> impl IntoElement {
    div().my_1().mx_2().h(px(1.0)).bg(rgb(theme().border_strong))
}

/// A non-interactive, dimmed context-menu row.
fn ctx_disabled(label: &'static str) -> impl IntoElement {
    div()
        .mx_1()
        .px_3()
        .py_1()
        .text_color(rgb(theme().text_dim))
        .child(label)
}

/// Whether `path` looks like a raster image we can act on.
fn is_image(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref(),
        Some("jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "tiff" | "tif" | "bmp" | "webp")
    )
}

/// Whether `path` is a PDF.
fn is_pdf(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref() == Some("pdf")
}

/// Archive suffixes "Extract Here" can unpack with built-in tools, longest
/// first so `foo.tar.gz` strips as a tarball rather than a ".gz".
const ARCHIVE_SUFFIXES: &[&str] = &[
    ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tbz", ".txz", ".tar", ".zip",
];

/// The matched archive suffix of `path`, if it's an extractable archive.
fn archive_suffix(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    ARCHIVE_SUFFIXES.iter().find(|s| name.ends_with(*s)).copied()
}

/// The extraction command for `path`, ready for the destination directory to
/// be appended as its final argument (`ditto -xk src DEST` / `tar -xf src -C DEST`).
fn archive_extract_command(path: &Path) -> Option<Command> {
    let suffix = archive_suffix(path)?;
    let mut c;
    if suffix == ".zip" {
        c = Command::new("ditto");
        c.arg("-xk").arg(path);
    } else {
        c = Command::new("tar");
        c.arg("-xf").arg(path).arg("-C");
    }
    Some(c)
}

// ----- user shell-script actions (the "Scripts" extension point) -----

/// A user-provided shell-script action discovered in the Scripts folder. The
/// user drops an executable script there; Shuffle offers it in the right-click
/// menu for matching items and runs it with the selected paths as arguments.
struct ScriptAction {
    name: String,
    path: PathBuf,
    /// Type matchers (OR'd): `any`, `folder`/`file`, a kind word (image/video/
    /// pdf/…), or a bare extension (`png`).
    types: Vec<String>,
}

/// The folder scripts live in: `…/Application Support/Shuffle/actions`.
fn script_actions_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("actions"))
}

/// A regular file the current user can execute (a runnable script).
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

/// Match a `@shuffle.KEY: value` metadata line (case-insensitive key).
fn script_header_value(line: &str, key: &str) -> Option<String> {
    let prefix = format!("@shuffle.{key}:");
    line.to_lowercase()
        .starts_with(&prefix)
        .then(|| line[prefix.len()..].trim().to_string())
}

/// Read a script's leading metadata: display name (defaults to the file stem)
/// and the item types it applies to (defaults to `any`).
fn parse_script_header(path: &Path, fname: &str) -> (String, Vec<String>) {
    let mut name = fname.rsplit_once('.').map(|(s, _)| s).unwrap_or(fname).to_string();
    let mut types = vec!["any".to_string()];
    if let Ok(f) = fs::File::open(path) {
        for line in BufReader::new(f).lines().take(40).map_while(Result::ok) {
            let Some(rest) = line.trim().strip_prefix('#') else {
                continue;
            };
            let rest = rest.trim();
            if let Some(v) = script_header_value(rest, "name") {
                if !v.is_empty() {
                    name = v;
                }
            } else if let Some(v) = script_header_value(rest, "types") {
                let parsed: Vec<String> = v
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !parsed.is_empty() {
                    types = parsed;
                }
            }
        }
    }
    (name, types)
}

/// Scan the Scripts folder for executable actions. Cheap (small folder), called
/// when a context menu opens. Skips dotfiles, the README, and non-executables.
fn discover_script_actions() -> Vec<ScriptAction> {
    let Some(dir) = script_actions_dir() else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fname.starts_with('.') || fname.eq_ignore_ascii_case("readme.md") {
            continue;
        }
        if !is_executable_file(&path) {
            continue;
        }
        let (name, types) = parse_script_header(&path, &fname);
        out.push(ScriptAction { name, path, types });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Whether a script action applies to an item of this name/kind.
fn script_action_applies(a: &ScriptAction, name: &str, is_dir: bool) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase());
    a.types.iter().any(|t| match t.as_str() {
        "any" | "*" | "all" => true,
        "folder" | "dir" | "directory" => is_dir,
        "file" => !is_dir,
        other => match KindClass::from_word(other) {
            Some(k) => k.matches(name, is_dir),
            None => ext.as_deref() == Some(other),
        },
    })
}

/// Create the Scripts folder (and, on first creation, a README + a couple of
/// safe example scripts) and return its path. Idempotent.
fn ensure_scripts_dir() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = script_actions_dir()?;
    let fresh = !dir.exists();
    fs::create_dir_all(&dir).ok()?;
    if fresh {
        let readme = r#"# Shuffle — Script Actions

Drop an **executable** script in this folder and Shuffle shows it in the
right-click menu for matching items. The selected paths are passed as arguments
(`"$@"`), and also as `$SHUFFLE_PATHS` (newline-separated) with `$SHUFFLE_DIR`
set to the current folder.

Add an optional metadata header (any comment style) to control how it appears:

    # @shuffle.name: Optimize Image
    # @shuffle.types: png,jpg,jpeg      # extensions, or: image video audio pdf
    #                                   # doc archive code app folder file any

- No `name` → the file's name is used.
- No `types` → shows for everything (`any`).
- The file must be executable: `chmod +x "your script"`.

Turn the feature on in Settings → Script Actions.
"#;
        let _ = fs::write(dir.join("README.md"), readme);

        let copy_path = "#!/bin/bash\n# @shuffle.name: Copy Path\n# @shuffle.types: any\nprintf '%s' \"$1\" | pbcopy\n";
        let open_term = "#!/bin/bash\n# @shuffle.name: Open in Terminal\n# @shuffle.types: folder\nopen -a Terminal \"$1\"\n";
        for (fname, body) in [("Copy Path.sh", copy_path), ("Open in Terminal.sh", open_term)] {
            let p = dir.join(fname);
            if fs::write(&p, body).is_ok() {
                if let Ok(md) = fs::metadata(&p) {
                    let mut perm = md.permissions();
                    perm.set_mode(0o755);
                    let _ = fs::set_permissions(&p, perm);
                }
            }
        }
    }
    Some(dir)
}

/// Path to the bundled `removebg` Swift helper, if it was compiled in.
fn removebg_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let cand = exe.parent()?.join("removebg");
    cand.exists().then_some(cand)
}

/// Parent-side cap on one `cloudctl` run: the helper's own deadline (300 s for
/// a third-party download) plus slack. Only reached if the helper wedges.
const CLOUDCTL_DEADLINE: Duration = Duration::from_secs(330);

/// Run `cmd` to completion, but kill and reap it if it's still running after
/// `limit`. Returns `Err` with the helper's message (stderr) on failure, or a
/// timeout message.
fn run_with_deadline(mut cmd: Command, limit: Duration) -> Result<(), String> {
    use std::io::Read;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Drain stderr on a thread so a chatty child can't block on a full pipe.
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let err = reader.join().unwrap_or_default();
    match status {
        None => Err("timed out talking to the cloud provider".into()),
        Some(st) if st.success() => Ok(()),
        Some(_) => Err(err.trim().lines().last().unwrap_or("failed").to_string()),
    }
}

/// Path to the bundled `cloudctl` Swift helper (download/evict cloud files).
fn cloudctl_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let cand = exe.parent()?.join("cloudctl");
    cand.exists().then_some(cand)
}

/// A folder's visible entries → (size, mtime, online-only), for spotting when
/// a cloud provider has changed anything in it. Hidden files are skipped
/// (`.DS_Store` churns on its own and providers don't sync it).
type CloudFingerprint = BTreeMap<OsString, (u64, Option<SystemTime>, bool)>;

fn cloud_fingerprint(dir: &Path) -> CloudFingerprint {
    use std::os::macos::fs::MetadataExt;
    let mut out = BTreeMap::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name();
            if name.as_encoded_bytes().first() == Some(&b'.') || name == "Icon\r" {
                continue;
            }
            if let Ok(m) = fs::symlink_metadata(e.path()) {
                out.insert(name, (m.len(), m.modified().ok(), m.st_flags() & SF_DATALESS != 0));
            }
        }
    }
    out
}

/// How many entries differ (added, removed, or changed) between two snapshots.
fn fingerprint_diff(a: &CloudFingerprint, b: &CloudFingerprint) -> usize {
    let changed = a.iter().filter(|(k, v)| b.get(*k) != Some(v)).count();
    changed + b.keys().filter(|k| !a.contains_key(*k)).count()
}

/// Items in `dir` mid-download/upload, per the `cloudctl status` helper.
fn cloud_busy_count(tool: &Path, dir: &Path) -> usize {
    Command::new(tool)
        .arg("status")
        .arg(dir)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().strip_prefix("busy ").and_then(|n| n.parse().ok()))
        .unwrap_or(0)
}

/// Friendly name of the cloud store holding `path` ("Dropbox", "OneDrive",
/// "iCloud Drive", …), for menu labels and sync notices.
fn cloud_provider_name(path: &Path) -> String {
    let cs = home_dir().join("Library/CloudStorage");
    match path.strip_prefix(&cs).ok().and_then(|r| r.components().next()) {
        Some(c) => pretty_cloud_name(&c.as_os_str().to_string_lossy()),
        None => "iCloud Drive".to_string(),
    }
}

/// Which cloud store `path` lives in, or `None` if it isn't under one. iCloud
/// Drive is `~/Library/Mobile Documents`; third-party File Provider stores live
/// under `~/Library/CloudStorage`.
fn cloud_kind(path: &Path) -> Option<CloudKind> {
    let home = home_dir();
    if path.starts_with(home.join("Library/Mobile Documents")) {
        return Some(CloudKind::ICloud);
    }
    if path.starts_with(home.join("Library/CloudStorage")) {
        return Some(CloudKind::Provider);
    }
    None
}

/// Whether `path` is an online-only cloud placeholder (kernel `SF_DATALESS`).
/// Whether marquee debug logging is on (`SHUFFLE_MARQUEE_LOG=1`).
fn mq_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHUFFLE_MARQUEE_LOG").is_some())
}

fn is_dataless(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    fs::metadata(path)
        .map(|m| m.st_flags() & SF_DATALESS != 0)
        .unwrap_or(false)
}

/// `SF_DATALESS` cache for render, keyed by path with a short TTL. The flag
/// isn't reliably captured during bulk directory enumeration (it lags on a
/// background thread), so the badge reads it lazily here instead. The stat is a
/// local metadata read (cloud placeholders live on-disk; only their bytes are
/// remote), so it's fast on the main thread — no network blocking like a dead
/// mount, hence no background dance.
static DATALESS_STAT: OnceLock<Mutex<HashMap<PathBuf, (bool, Instant)>>> = OnceLock::new();

fn cached_dataless(path: &Path) -> bool {
    const TTL: Duration = Duration::from_secs(3);
    let map = DATALESS_STAT.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((v, at)) = map.lock().unwrap().get(path).copied() {
        if at.elapsed() <= TTL {
            return v;
        }
    }
    let v = is_dataless(path);
    let mut m = map.lock().unwrap();
    // Bounded: past the cap, drop expired entries (and if that's not enough,
    // everything — it's only a 3 s TTL cache).
    if m.len() >= DATALESS_STAT_CAP {
        m.retain(|_, (_, at)| at.elapsed() <= TTL);
        if m.len() >= DATALESS_STAT_CAP {
            m.clear();
        }
    }
    m.insert(path.to_path_buf(), (v, Instant::now()));
    v
}

/// Most paths `DATALESS_STAT` holds.
const DATALESS_STAT_CAP: usize = 20_000;

/// Files to act on for a cloud download/evict: `path` itself when it's a file,
/// or the matching descendants when it's a folder. `want_dataless` selects
/// online-only files (download) or materialized ones (evict). Capped at `cap`
/// so a huge tree can't spawn an unbounded number of helper calls.
fn collect_cloud_files(path: &Path, want_dataless: bool, cap: usize) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if path.is_file() {
        if is_dataless(path) == want_dataless {
            out.push(path.to_path_buf());
        }
        return out;
    }
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= cap {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            if out.len() >= cap {
                break;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => {
                    let p = e.path();
                    if is_dataless(&p) == want_dataless {
                        out.push(p);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Installed terminal emulators, for the "Open in …" services.
fn installed_terminals() -> Vec<(&'static str, PathBuf)> {
    [
        ("Terminal", "/System/Applications/Utilities/Terminal.app"),
        ("iTerm", "/Applications/iTerm.app"),
        ("Ghostty", "/Applications/Ghostty.app"),
        ("kitty", "/Applications/kitty.app"),
        ("WezTerm", "/Applications/WezTerm.app"),
        ("Warp", "/Applications/Warp.app"),
        ("Alacritty", "/Applications/Alacritty.app"),
    ]
    .into_iter()
    .filter(|(_, p)| Path::new(p).exists())
    .map(|(n, p)| (n, PathBuf::from(p)))
    .collect()
}

/// Applications that can open `path`, via LaunchServices (Finder's "Open With").
/// A text file no app claims (e.g. `.rs` without an IDE installed) gets the
/// plain-text editors instead of an empty list.
fn apps_for_file(path: &Path) -> Vec<(String, PathBuf)> {
    let Some(s) = path.to_str() else {
        return Vec::new();
    };
    let ws = NSWorkspace::sharedWorkspace();
    let url = NSURL::fileURLWithPath(&NSString::from_str(s));
    let apps = app_names(&ws.URLsForApplicationsToOpenURL(&url));
    if apps.is_empty() && looks_like_text(path) {
        // SAFETY: an immutable framework constant, valid for the process lifetime.
        let plain_text = unsafe { objc2_uniform_type_identifiers::UTTypePlainText };
        return app_names(&ws.URLsForApplicationsToOpenContentType(plain_text));
    }
    apps
}

/// True when the start of the file is UTF-8 without NUL bytes.
fn looks_like_text(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let Ok(n) = fs::File::open(path).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    let head = &head[..n];
    // A multi-byte char cut off at the 4 KiB boundary is still text.
    let valid = match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    valid && !head.contains(&0)
}

/// (name, bundle path) for up to 16 app URLs, de-duplicated by name and sorted.
fn app_names(arr: &objc2_foundation::NSArray<NSURL>) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for i in 0..arr.count() {
        let u = arr.objectAtIndex(i);
        if let Some(p) = u.path() {
            let pb = PathBuf::from(p.to_string());
            let name = pb
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !name.is_empty() && seen.insert(name.clone()) {
                out.push((name, pb));
            }
        }
        if out.len() >= 16 {
            break;
        }
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

/// A non-existing child path under `dir` based on `base` (adds " 2", " 3" …).
fn unique_child(dir: &Path, base: &str) -> PathBuf {
    let mut path = dir.join(base);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{base} {n}"));
        n += 1;
    }
    path
}

/// Move a path to the macOS Trash (recoverable). Returns whether it succeeded.
// ----- Get Info / batch rename models ---------------------------------------

/// The open Get Info card.
struct InfoPanel {
    path: PathBuf,
    is_dir: bool,
    info: FileInfo,
    /// "rwxr-xr-x"-style, with the octal mode.
    perms: String,
    /// "user (group)", filled in off-thread.
    owner: String,
    /// (bytes, items); `None` while a folder is still being summed.
    total: Option<(u64, u64)>,
}

#[derive(Clone, Copy, PartialEq)]
enum BatchMode {
    /// Find → replace within each name (extension untouched).
    Replace,
    /// Insert text before or after each name (before the extension).
    Add,
    /// "Name 1", "Name 2", … keeping each extension.
    Number,
}

impl BatchMode {
    fn field_count(self) -> usize {
        match self {
            BatchMode::Add => 1,
            _ => 2,
        }
    }
}

/// The open "Rename N Items" dialog.
struct BatchRename {
    pane: usize,
    targets: Vec<PathBuf>,
    mode: BatchMode,
    /// Find / Text / Name, depending on the mode.
    a: String,
    /// Replace with / Start at.
    b: String,
    /// Which text field has focus (0 = `a`, 1 = `b`).
    field: usize,
    /// Add mode: insert after the name (else before).
    after: bool,
}

impl BatchRename {
    fn field_mut(&mut self) -> &mut String {
        if self.field == 0 { &mut self.a } else { &mut self.b }
    }

    /// The rename each target would get: (from, to, problem). A problem
    /// (bad character, empty, or two items ending up with the same name /
    /// clobbering an item not being renamed) blocks applying.
    fn plan(&self) -> Vec<(PathBuf, PathBuf, Option<&'static str>)> {
        let start: u64 = self.b.trim().parse().unwrap_or(1);
        let mut out: Vec<(PathBuf, PathBuf, Option<&'static str>)> = self
            .targets
            .iter()
            .enumerate()
            .map(|(i, from)| {
                let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // Folders and dotfiles have no extension to protect.
                let (stem, ext) = match name.rfind('.') {
                    Some(dot) if dot > 0 && !from.is_dir() => (name[..dot].to_string(), name[dot..].to_string()),
                    _ => (name.clone(), String::new()),
                };
                let new = match self.mode {
                    BatchMode::Replace if self.a.is_empty() => name.clone(),
                    BatchMode::Replace => format!("{}{ext}", stem.replace(&self.a, &self.b)),
                    BatchMode::Add if self.after => format!("{stem}{}{ext}", self.a),
                    BatchMode::Add => format!("{}{stem}{ext}", self.a),
                    BatchMode::Number if self.a.trim().is_empty() => name.clone(),
                    BatchMode::Number => format!("{} {}{ext}", self.a.trim(), start + i as u64),
                };
                let problem = if new.trim().is_empty() {
                    Some("Name can't be empty")
                } else if new.contains('/') || new.contains(':') {
                    Some("Names can’t contain “/” or “:”")
                } else {
                    None
                };
                (from.clone(), from.with_file_name(new), problem)
            })
            .collect();
        // Collisions: within the batch, or with an existing item that isn't
        // itself being renamed away.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (from, to, _) in &out {
            if from != to {
                *seen.entry(to.to_string_lossy().to_lowercase()).or_default() += 1;
            }
        }
        let renamed_away: HashSet<String> = out
            .iter()
            .filter(|(f, t, _)| f != t)
            .map(|(f, _, _)| f.to_string_lossy().to_lowercase())
            .collect();
        for (from, to, problem) in out.iter_mut() {
            if problem.is_some() || from == to {
                continue;
            }
            let key = to.to_string_lossy().to_lowercase();
            let case_only = key == from.to_string_lossy().to_lowercase();
            if seen.get(&key).copied().unwrap_or(0) > 1
                || (!case_only && to.exists() && !renamed_away.contains(&key))
            {
                *problem = Some("Name already taken");
            }
        }
        out
    }
}

/// `ls -l`-style permission string plus octal, e.g. "rwxr-xr-x (755)".
fn mode_string(mode: u32, is_dir: bool) -> String {
    let bits = ['r', 'w', 'x'];
    let mut s = String::from(if is_dir { "d" } else { "-" });
    for i in (0..9).rev() {
        s.push(if mode & (1 << i) != 0 { bits[(8 - i) % 3] } else { '-' });
    }
    format!("{s} ({:o})", mode & 0o777)
}

/// Total bytes and item count under a folder (symlinks not followed).
fn tree_size_count(p: &Path) -> (u64, u64) {
    let (mut bytes, mut items) = (0u64, 0u64);
    let mut stack = vec![p.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            items += 1;
            match e.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(e.path()),
                Ok(ft) if ft.is_file() => bytes += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    (bytes, items)
}

/// 1234567 → "1,234,567".
fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Make a scroller ignore the other axis's wheel delta (gpui maps a pure
/// x-swipe onto y — and vice versa — for single-axis scrollers by default).
fn restrict_scroll_axis<E: Styled>(mut e: E) -> E {
    e.style().restrict_scroll_to_axis = Some(true);
    e
}

/// Dimmed full-window backdrop for a modal card; clicking it runs `on_dismiss`.
fn modal_backdrop(on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x00000066))
        .occlude()
        .on_mouse_down(MouseButton::Left, on_dismiss)
}

fn zip_command(parent: &Path, dest: &Path, names: &[String]) -> Command {
    let mut command = Command::new("zip");
    command.current_dir(parent).args(["-r", "-q", "-y"]).arg(dest).arg("--").args(names);
    command
}

fn validate_copy_destination(src: &Path, dir: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(src)?.is_dir() && fs::canonicalize(dir)?.starts_with(fs::canonicalize(src)?) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
            "a folder cannot be copied into itself or its own descendant"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn nav_item(
    label: String,
    tooltip: String,
    icon: AnyElement,
    key: usize,
    active: bool,
    collapsed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_right: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    leading: Option<AnyElement>,
) -> impl IntoElement {
    nav_item_with(label, tooltip, icon, key, active, collapsed, on_click, on_right, leading, None)
}

/// [`nav_item`] with an optional element pinned to the row's right edge (the
/// ⏏ button on volumes) and one before the icon (the Explorer tree's
/// disclosure triangle). Both are dropped in the collapsed rail.
#[allow(clippy::too_many_arguments)]
fn nav_item_with(
    label: String,
    tooltip: String,
    icon: AnyElement,
    key: usize,
    active: bool,
    collapsed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_right: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
) -> impl IntoElement {
    let t = theme();
    let mut base = div()
        .id(("nav", key))
        .flex()
        .items_center()
        .rounded_md()
        .cursor_pointer()
        .text_color(rgb(if active { t.text } else { t.text_muted }));
    base = if collapsed {
        base.mx_1().px_0().py_1().justify_center()
    } else {
        base.mx_2().px_2().py_1().gap_2()
    };
    let base = if active {
        base.bg(rgb(t.surface))
    } else {
        base.hover(|s| s.bg(rgb(t.hover)))
            .active(|s| s.bg(rgb(t.selected)))
    };
    let base = base.children(leading.filter(|_| !collapsed)).child(icon);
    let base = if collapsed {
        base
    } else {
        base.child(div().flex_1().min_w_0().truncate().child(label))
            .children(trailing)
    };
    base.tooltip(tip(tooltip))
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, on_right)
}

/// A "key chip + label" pair for the palette's footer hints ("↩ Open file").
fn palette_hint(key: &'static str, label: &'static str) -> impl IntoElement {
    let t = theme();
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .px_1()
                .rounded_sm()
                .bg(Theme::alpha(t.text_dim, 0x22))
                .text_color(rgb(t.text_muted))
                .child(key),
        )
        .child(label)
}

fn empty_hint(text: &str) -> impl IntoElement {
    div()
        .px_3()
        .py_1()
        .text_color(rgb(theme().text_dim))
        .child(text.to_string())
}

/// One clickable listing row in the main pane: icon · name · kind · date · size.
#[allow(clippy::too_many_arguments)]
fn file_row(
    name: &str,
    is_dir: bool,
    size: u64,
    // For folders: the recursively-summed size once computed (else None → "--").
    folder_size: Option<u64>,
    modified: Option<SystemTime>,
    loaded: bool,
    key: usize,
    selected: bool,
    // True while this row is the open right-click menu's target — keep it looking
    // hovered even though the cursor is over the menu backdrop.
    ctx_active: bool,
    widths: ColumnWidths,
    icon: AnyElement,
    // Drag-and-drop: `accept_drop` true => it's a drop target (a folder or the
    // ".." row) that runs `on_drop_file` when files are dropped on it.
    accept_drop: bool,
    // True while the tracked drag target is this row's folder: highlights the
    // name cell (driven by Shuffle::drop_hover, not gpui's drag hover).
    drop_hilite: bool,
    // When Some, this row is being renamed: the name shows as an editable field
    // with (text, cursor char-index, selection-anchor char-index, invalid).
    // Invalid names render the field in red (the pane shows the reason).
    rename_text: Option<(String, usize, Option<usize>, bool)>,
    // In a search-results tab: the hit's folder, shown in Kind's place; the
    // name cell then shows only the file name.
    found_in: Option<String>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_right: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    on_drop_file: impl Fn(&ExternalPaths, &mut Window, &mut App) + 'static,
    // Left-press handler: records a drag candidate + stops marquee propagation.
    on_press: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    // Hover tracking, so Enter can rename the row under the mouse.
    on_hover_row: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let t = theme();
    let label = if found_in.is_some() { entry_file_name(name) } else { name };
    let second = found_in.unwrap_or_else(|| kind_label(name, is_dir));
    let name_color = t.row_text(selected, t.text);
    let meta_color = rgb(t.row_text(selected, t.text_muted));
    // The name element: an editable field while renaming, else the label.
    let name_el: AnyElement = match &rename_text {
        Some((txt, cursor, anchor, invalid)) => {
            let edge = if *invalid { RENAME_ERR_COLOR } else { t.accent };
            let field = div()
                .flex_1()
                .min_w_0()
                .px_1()
                .rounded_sm()
                .bg(rgb(t.bg))
                .border_1()
                .border_color(rgb(edge))
                .text_color(rgb(if *invalid { RENAME_ERR_COLOR } else { t.text }))
                .overflow_hidden()
                .whitespace_nowrap()
                .flex()
                .items_center();
            let n = txt.chars().count();
            let cursor = (*cursor).min(n);
            let sel = anchor
                .filter(|&a| a != cursor)
                .map(|a| (a.min(cursor), a.max(cursor)));
            // The text (char range a..b) as plain / selected spans.
            let spans = |a: usize, b: usize| -> Vec<AnyElement> {
                let mut cuts = vec![a, b];
                if let Some((lo, hi)) = sel {
                    cuts.extend([lo.clamp(a, b), hi.clamp(a, b)]);
                }
                cuts.sort_unstable();
                cuts.dedup();
                cuts.windows(2)
                    .map(|w| {
                        let s = txt[char_byte(txt, w[0])..char_byte(txt, w[1])].to_string();
                        let selected = sel.is_some_and(|(lo, hi)| w[0] >= lo && w[1] <= hi);
                        div()
                            .flex_none()
                            .when(selected, |d| d.bg(Theme::alpha(edge, 0x66)).rounded_sm())
                            .child(s)
                            .into_any_element()
                    })
                    .collect()
            };
            // Split at the caret so a name longer than the column scrolls to
            // keep the caret in view instead of spilling into the next columns:
            // the head is right-aligned (its start clips first) and the tail is
            // left-aligned and gives up its space before the head does.
            let head = div()
                .flex_shrink()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .justify_end()
                .children(spans(0, cursor));
            let mut tail = div()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .children(spans(cursor, n));
            tail.style().flex_shrink = Some(1000.0);
            field
                .child(head)
                .when(sel.is_none(), |f| {
                    f.child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))
                })
                .child(tail)
                .into_any_element()
        }
        None => div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_color(rgb(name_color))
            .child(label.to_string())
            .into_any_element(),
    };

    div()
        .id(("row", key))
        .flex()
        .items_center()
        .px_3()
        .h(px(ROW_H))
        .cursor_pointer()
        .when(selected, |s| s.bg(rgb(t.row_selected)))
        .when(ctx_active && !selected, |s| s.bg(rgb(t.hover)))
        .hover(|s| s.bg(rgb(t.hover)))
        // Instant press feedback (the click action lands on mouse-up).
        .active(|s| s.bg(rgb(t.selected)))
        .on_hover(on_hover_row)
        // A press anywhere on the row (any column) arms a file drag: moving
        // past the threshold drags the row, or the whole selection when the
        // row is part of it. A marquee starts from the blank area below the
        // rows (or with nothing under the cursor).
        .on_mouse_down(MouseButton::Left, on_press)
        // Name (icon + label). Long names truncate with an ellipsis. Only this
        // cell is the "drop into this folder" target — dropping further along
        // the row (Kind/Date/Size) falls through to the pane and lands in the
        // current directory instead, like Finder.
        .child(
            div()
                .flex_none()
                .w(px(widths.name))
                .flex()
                .items_center()
                .gap_2()
                .pr_2()
                .when(accept_drop, |c| c.rounded_sm().on_drop(on_drop_file))
                .when(drop_hilite, |c| c.bg(rgb(theme().selected)))
                .child(
                    div()
                        .flex_none()
                        .w(px(ICON_W))
                        .flex()
                        .justify_center()
                        .child(icon),
                )
                .child(name_el),
        )
        // Kind (or, in search results, the folder the hit is in).
        .child(
            div()
                .flex_none()
                .w(px(widths.kind))
                .pr_3()
                .truncate()
                .text_color(meta_color)
                .child(second),
        )
        // Date modified ("--" until the background metadata pass fills it in).
        .child(
            div()
                .flex_none()
                .w(px(widths.date))
                .pr_3()
                .truncate()
                .text_color(meta_color)
                .child(if loaded { format_date(modified) } else { "--".to_string() }),
        )
        // Size (right-aligned).
        .child(
            div()
                .flex_none()
                .w(px(widths.size))
                .flex()
                .justify_end()
                .text_color(meta_color)
                .child(if !loaded {
                    "--".to_string()
                } else if is_dir || folder_size.is_some() {
                    // Folder (or package) size once summed; sentinel/none → "--".
                    match folder_size {
                        Some(s) if s != u64::MAX => format_size(false, s),
                        _ => "--".to_string(),
                    }
                } else {
                    format_size(is_dir, size)
                }),
        )
        // Slack space after the last column (keeps row hover full-width).
        .child(div().flex_1())
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, on_right)
}

/// One cell in the Icons view: a large icon above a (truncated) name, with the
/// same click / drag / drop / context-menu behavior as a list row.
fn icon_cell(
    pane: usize,
    name: String,
    target: PathBuf,
    is_dir: bool,
    selected: bool,
    ctx_active: bool,
    cell_w: f32,
    cx: &Context<Shuffle>,
) -> AnyElement {
    let t = theme();
    let press_t = target.clone();
    let drop_t = target.clone();
    let ctx_t = target.clone();
    let click_t = target.clone();
    let hover_t = target.clone();
    let mut cell = div()
        .id(SharedString::from(format!("cell:{}", target.to_string_lossy())))
        .flex_none()
        .w(px(cell_w))
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .p_2()
        .rounded_md()
        .cursor_pointer()
        .when(selected, |s| s.bg(rgb(t.row_selected)))
        .when(ctx_active && !selected, |s| s.bg(rgb(t.hover)))
        .hover(|s| s.bg(rgb(t.hover)))
        // Instant press feedback (the click action lands on mouse-up).
        .active(|s| s.bg(rgb(t.selected)))
        // Track the hovered item so Enter renames the cell under the mouse.
        .on_hover(cx.listener(move |this, on: &bool, _, _| {
            if *on {
                this.hovered = Some((pane, hover_t.clone()));
            } else if this
                .hovered
                .as_ref()
                .is_some_and(|(hp, p)| *hp == pane && *p == hover_t)
            {
                this.hovered = None;
            }
        }))
        // Press records a drag candidate; moving past the threshold starts a
        // native OS drag (drop into Finder / other apps or back into Shuffle).
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let (x, y) = (
                    lu(ev.position.x),
                    lu(ev.position.y),
                );
                this.drag_candidate = Some((pane, press_t.clone(), (x, y)));
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .h(px(56.0))
                .flex()
                .items_center()
                .child(icon_element_sized(&target, is_dir, 52.0)),
        )
        .child(
            // Centered under the icon and wrapped onto up to two lines like
            // Finder, ending in "…" beyond that. A fixed two-line box keeps
            // every cell (and so every grid row) the same height.
            div()
                .w_full()
                .h(px(32.0))
                .overflow_hidden()
                .text_center()
                .line_clamp(2)
                .text_ellipsis()
                .text_xs()
                .line_height(px(16.0))
                .text_color(rgb(t.row_text(selected, t.text)))
                .child(name),
        )
        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
            this.click_entry(pane, click_t.clone(), is_dir, ev, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let (x, y) = (
                    lu(ev.position.x),
                    lu(ev.position.y),
                );
                this.open_context_menu(pane, x, y, Some((ctx_t.clone(), is_dir)), cx);
                cx.stop_propagation();
            }),
        );
    if is_dir {
        cell = cell
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgb(theme().selected)))
            .on_drop(cx.listener(move |this, d: &ExternalPaths, _, cx| {
                this.drop_files(pane, drop_t.clone(), d.paths().to_vec(), cx);
            }));
    }
    cell.into_any_element()
}

/// One row in a Column-view column: icon · name · (chevron for folders).
fn column_row(
    pane: usize,
    col_index: usize,
    name: &str,
    target: PathBuf,
    is_dir: bool,
    selected: bool,
    ctx_active: bool,
    cx: &Context<Shuffle>,
) -> AnyElement {
    let t = theme();
    let icon = icon_element(&target, is_dir);
    let click_t = target.clone();
    let ctx_t = target.clone();
    div()
        .id(SharedString::from(format!("colrow:{col_index}:{}", target.to_string_lossy())))
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(ROW_H))
        .cursor_pointer()
        .when(selected, |s| s.bg(rgb(t.row_selected)))
        .when(ctx_active && !selected, |s| s.bg(rgb(t.hover)))
        .hover(|s| s.bg(rgb(t.hover)))
        .child(div().flex_none().w(px(ICON_W)).flex().justify_center().child(icon))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(t.row_text(selected, t.text)))
                .child(name.to_string()),
        )
        .when(is_dir, |r| {
            r.child(div().flex_none().text_color(rgb(t.row_text(selected, t.text_dim))).child("›"))
        })
        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
            this.column_click(pane, col_index, click_t.clone(), is_dir, ev, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let (x, y) = (
                    lu(ev.position.x),
                    lu(ev.position.y),
                );
                this.open_context_menu(pane, x, y, Some((ctx_t.clone(), is_dir)), cx);
                cx.stop_propagation();
            }),
        )
        .into_any_element()
}

/// A section header row in a grouped List view: "Kind  ·  N items".
fn group_header_row(label: &str, count: usize, widths: ColumnWidths) -> impl IntoElement {
    let _ = widths;
    let noun = if count == 1 { "item" } else { "items" };
    div()
        .flex()
        .items_center()
        .flex_none()
        .w_full()
        .h(px(ROW_H))
        .px_3()
        .gap_2()
        .bg(Theme::alpha(theme().border, 0x55))
        .text_xs()
        .child(div().text_color(rgb(theme().text)).child(label.to_string()))
        .child(div().text_color(rgb(theme().text_dim)).child(format!("{count} {noun}")))
}

/// A human-readable kind label for a file (e.g. "Microsoft Excel", "DWG File").
fn kind_label(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "Directory".to_string();
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase());

    match ext.as_deref() {
        Some("xlsx" | "xls" | "xlsm" | "xlsb") => "Microsoft Excel".to_string(),
        Some("docx" | "doc") => "Microsoft Word".to_string(),
        Some("pptx" | "ppt") => "Microsoft PowerPoint".to_string(),
        Some("pdf") => "PDF Document".to_string(),
        Some("txt" | "md" | "rtf" | "log") => "Text Document".to_string(),
        Some("csv" | "tsv") => "CSV File".to_string(),
        Some("dwg") => "DWG File".to_string(),
        Some("dxf") => "DXF File".to_string(),
        // Images/video/audio/archives show their format, e.g. "PNG Image".
        Some("jpg" | "jpeg") => "JPEG Image".to_string(),
        Some(e @ ("png" | "gif" | "bmp" | "tiff" | "heic" | "webp" | "svg")) => {
            format!("{} Image", e.to_uppercase())
        }
        Some(e @ ("mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v")) => {
            format!("{} Video", e.to_uppercase())
        }
        Some(e @ ("mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg")) => {
            format!("{} Audio", e.to_uppercase())
        }
        Some(e @ ("zip" | "tar" | "gz" | "7z" | "rar" | "bz2" | "xz" | "dmg")) => {
            format!("{} Archive", e.to_uppercase())
        }
        Some(
            "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "go" | "java"
            | "rb" | "swift" | "zig" | "sh" | "json" | "toml" | "yaml" | "yml" | "html" | "css",
        ) => "Source Code".to_string(),
        Some("app") => "Application".to_string(),
        Some(other) => format!("{} File", other.to_uppercase()),
        None => "Document".to_string(),
    }
}

/// Build the icon element for an entry: a real macOS file-type icon when we can
/// fetch one, otherwise an emoji fallback. Directories always use the folder
/// emoji (per design — folder icon stays as-is for now).
fn icon_element(path: &Path, is_dir: bool) -> AnyElement {
    icon_element_sized(path, is_dir, 16.0)
}

/// Wrap a file icon with a small corner badge showing its cloud-sync state:
/// a cloud for online-only files, a rotating arrow while downloading. Local
/// (fully-present) files get no badge. `badge` is the badge diameter in px.
fn cloud_badged_icon(icon: AnyElement, cloud: CloudSync, badge: f32) -> AnyElement {
    if cloud == CloudSync::Local {
        return icon;
    }
    let t = theme();
    // A small corner chip. `☁`/`↻` aren't in the UI font (they render blank),
    // so use a solid colored disc with a glyph the app already draws: `▾`
    // (points down = "download this") in blue for online-only, amber while a
    // download/evict is in flight. A ring in the surface color separates it.
    let (bg, glyph) = match cloud {
        CloudSync::OnlineOnly => (0x3b82f6u32, "\u{25BE}"), // blue ▾ — online-only
        CloudSync::Syncing => (0xf59e0bu32, "\u{25BE}"),    // amber ▾ — working
        CloudSync::Local => unreachable!(),
    };
    div()
        .relative()
        .flex()
        .child(icon)
        .child(
            div()
                .absolute()
                .bottom(px(-3.0))
                .right(px(-4.0))
                .w(px(badge))
                .h(px(badge))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(t.bg))
                .text_size(px(badge * 0.64))
                .text_color(rgb(0xffffff))
                .child(glyph),
        )
        .into_any_element()
}

/// Like [`icon_element`] but at an explicit pixel size (for the icon/gallery views).
fn icon_element_sized(path: &Path, is_dir: bool, size: f32) -> AnyElement {
    // Cache-only lookup — never build on the render thread. Directories use the
    // shared generic folder icon (built synchronously at startup, so no emoji
    // placeholder). Files use their type-specific icon once the background
    // pre-warm has it, otherwise the shared generic file icon.
    let handle = if is_dir {
        lookup_cached(FOLDER_KEY)
    } else {
        lookup_icon(path).or_else(|| lookup_cached(FILE_KEY))
    };
    if let Some(handle) = handle {
        return img(ImageSource::Render(handle))
            .w(px(size))
            .h(px(size))
            .into_any_element();
    }
    // Last resort only if the base icons couldn't be built.
    div()
        .child(if is_dir { "📁" } else { "📄" })
        .into_any_element()
}

thread_local! {
    // Cache macOS icons by lowercase extension so we hit AppKit once per type,
    // not once per file. `None` records "couldn't build one" to avoid retrying.
    static ICON_CACHE: RefCell<HashMap<String, Option<Arc<RenderImage>>>> =
        RefCell::new(HashMap::new());
}

fn icon_key(path: &Path) -> Option<String> {
    let key = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())?;
    // Every app has its own icon, so apps are cached by path, not by type.
    if key == "app" {
        return Some(path.to_string_lossy().into_owned());
    }
    if key.is_empty() {
        None
    } else {
        Some(key)
    }
}

/// Read a previously-built icon from the cache by its key. Never builds.
fn lookup_cached(key: &str) -> Option<Arc<RenderImage>> {
    ICON_CACHE.with(|cache| cache.borrow().get(key).cloned().flatten())
}

/// Read a previously-built file icon from the cache (keyed by extension). Never
/// builds, so it's safe to call every frame from `render`.
fn lookup_icon(path: &Path) -> Option<Arc<RenderImage>> {
    let key = icon_key(path)?;
    lookup_cached(&key)
}

/// A guaranteed-plain folder whose icon is the generic macOS folder icon (our
/// own config dir — we create it, so it never has a custom icon).
fn folder_dir_path() -> PathBuf {
    let dir = config_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
    let _ = fs::create_dir_all(&dir);
    dir
}

/// A guaranteed-plain, extensionless file whose icon is the generic macOS
/// document icon.
fn file_probe_path() -> PathBuf {
    let probe = folder_dir_path().join("icon_probe");
    if !probe.exists() {
        let _ = fs::write(&probe, b"");
    }
    probe
}

/// Build the generic folder + file icons synchronously (a few ms, once) so the
/// very first render shows real Finder icons — no emoji placeholder / swap.
fn ensure_base_icons() {
    if ICON_CACHE.with(|c| !c.borrow().contains_key(FOLDER_KEY)) {
        let icon = pack_icon_path(FOLDER_KEY)
            .and_then(|p| decode_image_file(&p))
            .or_else(|| build_macos_icon(&folder_dir_path()));
        ICON_CACHE.with(|c| {
            c.borrow_mut().insert(FOLDER_KEY.to_string(), icon);
        });
    }
    if ICON_CACHE.with(|c| !c.borrow().contains_key(FILE_KEY)) {
        let icon = pack_icon_path(FILE_KEY)
            .and_then(|p| decode_image_file(&p))
            .or_else(|| build_macos_icon(&file_probe_path()));
        ICON_CACHE.with(|c| {
            c.borrow_mut().insert(FILE_KEY.to_string(), icon);
        });
    }
}

/// The standard folders, and the Favorites when Finder's can't be read, as
/// slugs: each names the cache key (`fav:<slug>`) and the pack override file
/// (`<slug>.png`). The real path is resolved by [`fav_path`].
const SIDEBAR_FAVORITES: &[&str] = &["applications", "desktop", "documents", "downloads", "pictures", "music", "movies"];

thread_local! {
    static HIDDEN_FAVORITES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Ids of the Favorites the user removed from the sidebar (right-click →
/// Remove from Favorites; Settings › General › Sidebar shows them again).
/// Saved as hidden_favorites.txt, one id per line.
fn hidden_favorites() -> Vec<String> {
    HIDDEN_FAVORITES.with(|h| h.borrow_mut().get_or_insert_with(|| read_string_list("hidden_favorites.txt")).clone())
}

fn set_favorite_hidden(slug: &str, hidden: bool) {
    let list = with_favorite_hidden(hidden_favorites(), slug, hidden);
    write_string_list("hidden_favorites.txt", &list);
    HIDDEN_FAVORITES.with(|h| *h.borrow_mut() = Some(list));
}

/// `list` with `slug` added (once) or removed.
fn with_favorite_hidden(mut list: Vec<String>, slug: &str, hidden: bool) -> Vec<String> {
    list.retain(|s| s != slug);
    if hidden {
        list.push(slug.to_string());
    }
    list
}

/// The path a favorite/location slug points at (used for navigation and to fetch
/// the real macOS special-folder icon when no pack overrides it).
fn fav_path(slug: &str) -> PathBuf {
    let home = home_dir();
    match slug {
        "applications" => PathBuf::from("/Applications"),
        "computer" => PathBuf::from("/"),
        "home" => home,
        "desktop" => home.join("Desktop"),
        "documents" => home.join("Documents"),
        "downloads" => home.join("Downloads"),
        "pictures" => home.join("Pictures"),
        "music" => home.join("Music"),
        "movies" => home.join("Movies"),
        other => home.join(other),
    }
}

fn fav_key(slug: &str) -> String {
    format!("fav:{slug}")
}

/// Sidebar section holding the Explorer tree's top-level roots.
const THIS_MAC: &str = "THIS MAC";

/// The Explorer tree's part of a sidebar row: the disclosure triangle (or a
/// spacer that keeps names aligned) and, for a folder that can expand, the
/// `(section, folder)` node a double-click toggles.
struct TreeSlot {
    lead: AnyElement,
    node: Option<(String, PathBuf)>,
}

impl TreeSlot {
    fn split(slot: Option<TreeSlot>) -> (Option<AnyElement>, Option<(String, PathBuf)>) {
        match slot {
            Some(s) => (Some(s.lead), s.node),
            None => (None, None),
        }
    }
}

/// The This Mac roots (like "This PC" in Windows Explorer), as
/// `(label, icon key, path)`: the home folder and the boot disk.
fn this_mac_roots() -> Vec<(String, String, PathBuf)> {
    let home = home_dir();
    vec![
        (path_label(&home), fav_key("home"), home),
        (path_label(Path::new("/")), fav_key("computer"), PathBuf::from("/")),
    ]
}

/// Build the special sidebar icons (Applications, Documents, the Mac, home, …)
/// synchronously. There are only a handful and each is a few ms, so this is fine
/// at startup and on icon-pack changes. A pack override (`<slug>.png`) wins;
/// otherwise we use the real macOS special-folder icon for that path.
fn ensure_sidebar_icons() {
    let mut slugs: Vec<&str> = SIDEBAR_FAVORITES.to_vec();
    slugs.push("home");
    slugs.push("computer");
    for slug in slugs {
        let key = fav_key(slug);
        if ICON_CACHE.with(|c| c.borrow().contains_key(&key)) {
            continue;
        }
        let icon = pack_icon_path(&key)
            .and_then(|p| decode_image_file(&p))
            .or_else(|| build_macos_icon(&fav_path(slug)));
        ICON_CACHE.with(|c| {
            c.borrow_mut().insert(key, icon);
        });
    }
}

thread_local! {
    /// Render timestamps from the last second, for the FPS meter.
    static FRAME_TIMES: RefCell<std::collections::VecDeque<Instant>> =
        RefCell::new(std::collections::VecDeque::new());
}

/// Record this render and return how many happened in the last second.
fn fps_sample() -> usize {
    let now = Instant::now();
    FRAME_TIMES.with(|q| {
        let mut q = q.borrow_mut();
        q.push_back(now);
        while q.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
            q.pop_front();
        }
        q.len()
    })
}

/// The live FPS readout (Settings → "Frame rate meter"). The repeating no-op
/// animation forces a redraw every vsync, so the number reflects the real
/// achievable frame rate rather than going stale between repaints.
fn fps_overlay() -> AnyElement {
    let fps = fps_sample();
    let color = if fps >= 55 {
        rgb(0x4ade80) // green: smooth
    } else if fps >= 30 {
        rgb(0xfacc15) // yellow: noticeable
    } else {
        rgb(0xf87171) // red: janky
    };
    div()
        .absolute()
        .top(px(TITLEBAR_H + 8.0))
        .right(px(12.0))
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgba(0x000000aa))
        .text_xs()
        .text_color(color)
        .child(format!("{fps} fps"))
        .with_animation(
            "fps-tick",
            Animation::new(Duration::from_millis(100)).repeat(),
            |el, _| el,
        )
        .into_any_element()
}

/// Snapshot of the sidebar's cloud + volume scans, refreshed off-thread.
static SIDEBAR_SCAN: OnceLock<Mutex<Option<SidebarScan>>> = OnceLock::new();
static SIDEBAR_SCANNING: AtomicBool = AtomicBool::new(false);
type SidebarScan = (Instant, SidebarLocations);

/// What the sidebar lists besides fixed folders: cloud providers, local drives
/// (internal and USB) and network shares, each as (label, mount path).
#[derive(Clone)]
struct SidebarLocations {
    cloud: Vec<(String, PathBuf)>,
    devices: Vec<(String, PathBuf)>,
    shares: Vec<(String, PathBuf)>,
}

impl SidebarLocations {
    /// Scan now. Blocking (a stale network mount can stall it).
    fn scan() -> Self {
        let (devices, shares) = split_local_volumes(mounted_volumes(), is_local_volume);
        SidebarLocations { cloud: cloud_locations(), devices, shares }
    }
}

/// Split mounted volumes into local drives and network shares, keeping order.
fn split_local_volumes(
    volumes: Vec<(String, PathBuf)>,
    is_local: impl Fn(&Path) -> bool,
) -> (Vec<(String, PathBuf)>, Vec<(String, PathBuf)>) {
    volumes.into_iter().partition(|(_, path)| is_local(path))
}

/// Whether a mount point lives on a local disk (internal, USB, disk image)
/// rather than a network share. A path that can't be stat'd is not local.
fn is_local_volume(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path is NUL-terminated and outlives the call; stat is a
    // zeroed, writable statfs that the call fills in.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0;
    ok && stat.f_flags & libc::MNT_LOCAL as u32 != 0
}

/// The boot disk ("Macintosh HD", `/`) as a sidebar row: label, icon key, path.
fn boot_disk_location() -> (String, String, PathBuf) {
    (path_label(Path::new("/")), fav_key("computer"), PathBuf::from("/"))
}

/// The sidebar's cloud providers + mounted volumes, from a short-lived cache.
/// `render` calls this every frame; the actual `read_dir`/`stat` walk (which
/// can block for seconds on a stale network mount) runs at most every couple of
/// seconds, on a background thread. The very first call scans synchronously so
/// the sidebar is complete on first paint.
fn sidebar_locations() -> SidebarLocations {
    const TTL: Duration = Duration::from_secs(2);
    let cell = SIDEBAR_SCAN.get_or_init(|| Mutex::new(None));
    let cached = cell.lock().unwrap().clone();
    match cached {
        Some((at, locations)) => {
            if at.elapsed() > TTL && !SIDEBAR_SCANNING.swap(true, Ordering::SeqCst) {
                std::thread::spawn(|| {
                    let fresh = (Instant::now(), SidebarLocations::scan());
                    *SIDEBAR_SCAN.get().unwrap().lock().unwrap() = Some(fresh);
                    SIDEBAR_SCANNING.store(false, Ordering::SeqCst);
                });
            }
            locations
        }
        None => {
            let locations = SidebarLocations::scan();
            *cell.lock().unwrap() = Some((Instant::now(), locations.clone()));
            locations
        }
    }
}

/// Rescan cloud locations and volumes and store them for the sidebar. Blocking
/// (a stale network mount can stall it), so call it off the main thread.
fn rescan_sidebar_now() {
    let fresh = (Instant::now(), SidebarLocations::scan());
    *SIDEBAR_SCAN.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(fresh);
}

/// List a folder's visible subdirectories (sorted case-insensitively) plus its
/// current mtime. Used by the waterfall sidebar tree; runs off the main thread
/// (may block on I/O). The mtime lets the watcher detect outside changes.
fn read_subdirs(dir: &Path) -> (Vec<PathBuf>, Option<SystemTime>) {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let is_dir = match e.file_type() {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => p.is_dir(),
                _ => false,
            };
            let hidden = p
                .file_name()
                .map(|n| n.to_string_lossy().starts_with('.'))
                .unwrap_or(false);
            if is_dir && !hidden {
                out.push(p);
            }
        }
    }
    out.sort_by_cached_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    let mtime = fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    (out, mtime)
}

/// A size-capped map with least-recently-used eviction. Once over `cap` it
/// drops the oldest quarter in one go, so eviction stays amortized O(1).
struct Lru<K, V> {
    map: HashMap<K, (V, u64)>,
    tick: u64,
    cap: usize,
}

impl<K: std::hash::Hash + Eq, V> Lru<K, V> {
    fn new(cap: usize) -> Self {
        Lru { map: HashMap::new(), tick: 0, cap: cap.max(4) }
    }

    fn get<Q>(&mut self, k: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(k).map(|(v, t)| {
            *t = tick;
            &*v
        })
    }

    fn insert(&mut self, k: K, v: V) {
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        if self.map.len() > self.cap {
            let mut ticks: Vec<u64> = self.map.values().map(|(_, t)| *t).collect();
            let cut = self.map.len() / 4;
            let (_, &mut nth, _) = ticks.select_nth_unstable(cut);
            self.map.retain(|_, (_, t)| *t > nth);
        }
    }

    fn remove<Q>(&mut self, k: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.map.remove(k).map(|(v, _)| v)
    }

    fn len(&self) -> usize {
        self.map.len()
    }
}

/// A file's identity for cache validation: size + mtime from one `stat`
/// (following symlinks, like the listing). Anything cached against a stale
/// fingerprint is dropped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fingerprint {
    size: u64,
    mtime: Option<SystemTime>,
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let m = fs::metadata(path).ok()?;
    Some(Fingerprint { size: m.len(), mtime: m.modified().ok() })
}

impl Entry {
    fn fingerprint(&self) -> Fingerprint {
        Fingerprint { size: self.size, mtime: self.modified }
    }
}

/// Recursively-summed folder sizes for List view, computed off-thread and
/// cached (a folder can hold millions of files; we never walk on the render
/// thread). `u64::MAX` is a sentinel: the folder blew past the entry cap, so we
/// show "--" rather than a wrong number. Each total is stored with the folder's
/// mtime at the time of the walk: a re-listing that shows a newer mtime (a
/// child added/removed) or a watcher event inside it drops the total.
static FOLDER_SIZE: OnceLock<Mutex<Lru<PathBuf, (Option<SystemTime>, u64)>>> = OnceLock::new();
static FOLDER_SIZE_PENDING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
/// Stop summing a folder past this many entries (bounds cost on huge trees like
/// `/` or a home with node_modules); such folders show "--".
const FOLDER_SIZE_CAP: usize = 400_000;
/// How many folder totals are kept.
const FOLDER_SIZE_CACHE_CAP: usize = 4096;

fn folder_sizes() -> std::sync::MutexGuard<'static, Lru<PathBuf, (Option<SystemTime>, u64)>> {
    FOLDER_SIZE.get_or_init(|| Mutex::new(Lru::new(FOLDER_SIZE_CACHE_CAP))).lock().unwrap()
}

/// Drive space per possible drive root, with when it was read; None for a
/// path that turned out not to be a mount point.
static VOLUME_SPACE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Option<VolumeSpace>)>>> = OnceLock::new();
static VOLUME_SPACE_PENDING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
/// How long a drive's free space is shown before it is read again.
const VOLUME_SPACE_TTL: Duration = Duration::from_secs(5);

fn volume_spaces() -> std::sync::MutexGuard<'static, HashMap<PathBuf, (Instant, Option<VolumeSpace>)>> {
    VOLUME_SPACE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

/// The last space read for `path`: outer None if never read, inner None if
/// it is not a mount point.
fn volume_space_lookup(path: &Path) -> Option<Option<VolumeSpace>> {
    volume_spaces().get(path).map(|(_, space)| *space)
}

fn volume_space_is_fresh(path: &Path) -> bool {
    volume_spaces().get(path).is_some_and(|(read_at, _)| read_at.elapsed() < VOLUME_SPACE_TTL)
}

fn volume_space_store(path: PathBuf, space: Option<VolumeSpace>) {
    volume_spaces().insert(path, (Instant::now(), space));
}

/// Free and total bytes of a drive.
#[derive(Clone, Copy, Debug, PartialEq)]
struct VolumeSpace {
    available: u64,
    total: u64,
}

/// Whether `path` could be a drive's root: `/` or an entry of `/Volumes`.
/// No I/O, so it can gate the `statfs` that confirms it.
fn may_be_volume_root(path: &Path) -> bool {
    path == Path::new("/") || path.parent() == Some(Path::new("/Volumes"))
}

/// The drive's space if `path` is where it is mounted (a `/Volumes` link to
/// the boot disk counts), else None. Blocking: call it off the main thread.
fn volume_space_at_mount(path: &Path) -> Option<VolumeSpace> {
    use std::os::unix::ffi::OsStrExt;
    let stat = file_system_stats(path)?;
    // SAFETY: statfs fills f_mntonname with a NUL-terminated path.
    let mount = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    let is_mount_point = fs::canonicalize(path).ok()? == Path::new(std::ffi::OsStr::from_bytes(mount.to_bytes()));
    is_mount_point.then(|| {
        let block = u64::from(stat.f_bsize);
        VolumeSpace { available: stat.f_bavail * block, total: stat.f_blocks * block }
    })
}

/// `statfs` for the file system holding `path`; None if it can't be stat'd.
fn file_system_stats(path: &Path) -> Option<libc::statfs> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: c_path is NUL-terminated and outlives the call; stat is a
    // zeroed, writable statfs that the call fills in.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0).then_some(stat)
}

fn folder_size_lookup(path: &Path) -> Option<u64> {
    folder_sizes().get(path).map(|(_, size)| *size)
}

fn folder_size_store(dir: PathBuf, mtime: Option<SystemTime>, size: u64) {
    folder_sizes().insert(dir, (mtime, size));
}

/// Something changed at `path`: every cached folder total that includes it
/// (each ancestor) is now wrong.
fn forget_folder_sizes_above(path: &Path) {
    let mut sizes = folder_sizes();
    for a in path.ancestors() {
        sizes.remove(a);
    }
}

thread_local! {
    /// Fingerprint + last-use tick for each `INFO_CACHE` entry, so a reload
    /// can drop info for files that changed and the cache stays bounded.
    static INFO_META: RefCell<Lru<PathBuf, Option<Fingerprint>>> = RefCell::new(Lru::new(INFO_CACHE_CAP));
}

/// How many files' gathered info is kept.
const INFO_CACHE_CAP: usize = 1024;

/// Cache gathered info for `path`, stamped with its fingerprint. Info evicted
/// from the bounded metadata map is dropped from `INFO_CACHE` too.
fn info_cache_insert(path: PathBuf, info: FileInfo, fp: Option<Fingerprint>) {
    INFO_META.with(|m| {
        let mut m = m.borrow_mut();
        m.insert(path.clone(), fp);
        INFO_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            c.insert(path, info);
            if c.len() > m.len() {
                c.retain(|k, _| m.map.contains_key(k));
            }
        });
    });
}

fn info_cache_forget(path: &Path) {
    INFO_META.with(|m| m.borrow_mut().remove(path));
    INFO_CACHE.with(|c| c.borrow_mut().remove(path));
}

/// A fresh stat'd listing of `dir` arrived: drop cached folder totals and file
/// info whose fingerprint no longer matches what's on disk. Walks the (small,
/// bounded) caches rather than the listing, so a 100k-entry folder costs no
/// more than an empty one when nothing in it is cached.
fn validate_listing_caches(dir: &Path, entries: &[Entry]) {
    let in_dir = |p: &Path| p.parent() == Some(dir);
    let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let stale_sizes: Vec<(PathBuf, String, Option<SystemTime>)> = folder_sizes()
        .map
        .iter()
        .filter(|(p, _)| in_dir(p))
        .filter_map(|(p, ((m, _), _))| Some((p.clone(), name_of(p)?, *m)))
        .collect();
    let stale_info: Vec<(PathBuf, String, Option<Fingerprint>)> = INFO_META.with(|m| {
        m.borrow()
            .map
            .iter()
            .filter(|(p, _)| in_dir(p))
            .filter_map(|(p, (fp, _))| Some((p.clone(), name_of(p)?, *fp)))
            .collect()
    });
    if stale_sizes.is_empty() && stale_info.is_empty() {
        return;
    }
    let by_name: HashMap<&str, &Entry> = entries.iter().map(|e| (e.name.as_str(), e)).collect();
    let mut sizes = folder_sizes();
    for (p, name, mtime) in stale_sizes {
        if by_name.get(name.as_str()).map(|e| e.modified) != Some(mtime) {
            sizes.remove(&p);
        }
    }
    drop(sizes);
    for (p, name, fp) in stale_info {
        if by_name.get(name.as_str()).map(|e| e.fingerprint()) != fp {
            info_cache_forget(&p);
        }
    }
}

/// The watcher saw a change at `path`: drop everything cached about it (and
/// about the folders whose totals/counts include it).
fn invalidate_path_caches(path: &Path) {
    forget_folder_sizes_above(path);
    info_cache_forget(path);
    if let Some(parent) = path.parent() {
        info_cache_forget(parent);
    }
    if let Some(m) = DATALESS_STAT.get() {
        m.lock().unwrap().remove(path);
    }
}

/// Total bytes of all files under `dir` (jwalk, parallel, symlinks not
/// followed). Returns `u64::MAX` if the tree exceeds [`FOLDER_SIZE_CAP`].
fn dir_total_size(dir: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut count: usize = 0;
    for entry in jwalk::WalkDir::new(dir).skip_hidden(false) {
        count += 1;
        if count > FOLDER_SIZE_CAP {
            return u64::MAX;
        }
        if let Ok(e) = entry {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    total += m.len();
                }
            }
        }
    }
    total
}

/// `stat` results for sidebar rows (bookmarks, group members, favorites),
/// cached so `render` never touches the filesystem per frame — a single dead
/// network bookmark would otherwise freeze every repaint. Stale entries are
/// re-checked on a background thread.
static DIR_STAT: OnceLock<Mutex<HashMap<PathBuf, (bool, Instant)>>> = OnceLock::new();
static DIR_STAT_SCANNING: AtomicBool = AtomicBool::new(false);

fn cached_is_dir(path: &Path) -> bool {
    const TTL: Duration = Duration::from_secs(3);
    let map = DIR_STAT.get_or_init(|| Mutex::new(HashMap::new()));
    let hit = map.lock().unwrap().get(path).copied();
    match hit {
        Some((v, at)) => {
            if at.elapsed() > TTL && !DIR_STAT_SCANNING.swap(true, Ordering::SeqCst) {
                std::thread::spawn(|| {
                    let map = DIR_STAT.get().unwrap();
                    let stale: Vec<PathBuf> = {
                        let m = map.lock().unwrap();
                        m.iter()
                            .filter(|(_, (_, at))| at.elapsed() > TTL)
                            .map(|(p, _)| p.clone())
                            .collect()
                    };
                    for p in stale {
                        let v = p.is_dir(); // may block; we're off-thread
                        map.lock().unwrap().insert(p, (v, Instant::now()));
                    }
                    DIR_STAT_SCANNING.store(false, Ordering::SeqCst);
                });
            }
            v
        }
        None => {
            // First sighting (startup / newly added): one synchronous stat so
            // the answer is correct immediately.
            let v = path.is_dir();
            map.lock().unwrap().insert(path.to_path_buf(), (v, Instant::now()));
            v
        }
    }
}

/// Cloud-storage locations macOS syncs to disk: iCloud Drive plus every
/// provider under `~/Library/CloudStorage` (Dropbox, Google Drive, OneDrive,
/// Box, …), and a legacy `~/Dropbox` if present. Returns `(label, path)`.
fn cloud_locations() -> Vec<(String, PathBuf)> {
    let home = home_dir();
    let mut out: Vec<(String, PathBuf)> = Vec::new();

    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    if icloud.is_dir() {
        out.push(("iCloud Drive".to_string(), icloud));
    }

    let cs = home.join("Library/CloudStorage");
    if let Ok(rd) = fs::read_dir(&cs) {
        let mut providers: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .map(|p| {
                let raw = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                (pretty_cloud_name(&raw), p)
            })
            .collect();
        providers.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        out.extend(providers);
    }

    // Legacy Dropbox install (pre-CloudStorage) at ~/Dropbox.
    let legacy_dropbox = home.join("Dropbox");
    if legacy_dropbox.is_dir() && !out.iter().any(|(l, _)| l == "Dropbox") {
        out.push(("Dropbox".to_string(), legacy_dropbox));
    }

    out
}

/// Turn a raw CloudStorage folder name ("GoogleDrive-me@x.com", "OneDrive-Personal")
/// into a friendly label ("Google Drive", "OneDrive").
fn pretty_cloud_name(raw: &str) -> String {
    let base = raw.split('-').next().unwrap_or(raw).trim();
    match base {
        "GoogleDrive" => "Google Drive".to_string(),
        "" => raw.to_string(),
        other => other.to_string(),
    }
}

/// Mounted volumes under `/Volumes` (external drives + network shares),
/// excluding the boot volume. Returns `(label, path)`.
fn mounted_volumes() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    // Mount points flagged `nobrowse` (installer DMGs, simulator runtimes, …)
    // are hidden from Finder's sidebar; hide them here too.
    let hidden = nobrowse_mounts();
    if let Ok(rd) = fs::read_dir("/Volumes") {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            // Skip the boot volume (a /Volumes entry that resolves to "/").
            if fs::canonicalize(&p).map(|t| t == Path::new("/")).unwrap_or(false) {
                continue;
            }
            // Skip nobrowse mounts (and their resolved targets).
            let resolved = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if hidden.contains(&p) || hidden.contains(&resolved) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            out.push((name, p));
        }
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

/// The set of currently-mounted paths flagged `nobrowse` (per `mount`), which
/// macOS hides from Finder — mounted installer disk images, OS simulator
/// runtimes, cryptex mounts, and the like.
fn nobrowse_mounts() -> HashSet<PathBuf> {
    let mut set = HashSet::new();
    if let Ok(out) = Command::new("/sbin/mount").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                // Format: "<dev> on <mount point> (<fstype>, <flags…>)".
                let Some(on) = line.find(" on ") else { continue };
                let rest = &line[on + 4..];
                let Some(paren) = rest.rfind(" (") else { continue };
                let mount_point = &rest[..paren];
                let flags = &rest[paren + 2..];
                if flags.contains("nobrowse") {
                    set.insert(PathBuf::from(mount_point));
                }
            }
        }
    }
    set
}

/// Paths whose real macOS icon should be cached for the sidebar (cloud
/// providers + mounted volumes). These are dynamic, so their icons are keyed by
/// the path string and (re)built by [`ensure_dynamic_sidebar_icons`].
fn dynamic_sidebar_paths() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = cloud_locations().into_iter().map(|(_, p)| p).collect();
    v.extend(mounted_volumes().into_iter().map(|(_, p)| p));
    // The standard Favorites have their icons from `ensure_sidebar_icons`.
    v.extend(sidebar_favorites().into_iter().filter(|f| f.icon_key() == f.id).map(|f| f.path));
    v
}

/// Build the real macOS icons for the currently-mounted volumes, synced cloud
/// folders and Finder favorites, keyed by path. Cheap (icon_tiff is a few ms) and main-thread,
/// so it's safe to call on navigation / startup — never from render.
fn ensure_dynamic_sidebar_icons() {
    for p in dynamic_sidebar_paths() {
        let key = p.to_string_lossy().into_owned();
        if ICON_CACHE.with(|c| c.borrow().contains_key(&key)) {
            continue;
        }
        let icon = build_macos_icon(&p);
        ICON_CACHE.with(|c| {
            c.borrow_mut().insert(key, icon);
        });
    }
}

// ----- native OS file drag-out (drag files into Finder / other apps) ---------

define_class!(
    // A minimal NSDraggingSource: it only needs to say the drag is a "copy".
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShuffleDragSource"]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            // Copy only: dragging out to another app never moves/deletes the
            // original file.
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, _point: objc2_foundation::NSPoint, _op: NSDragOperation) {
            end_gpui_drag();
        }
    }
);

thread_local! {
    /// The GPUI view that started the current native drag.
    static DRAG_VIEW: RefCell<Option<objc2::rc::Retained<objc2_app_kit::NSView>>> = const { RefCell::new(None) };
}

/// The native drag session swallows the mouse-up, so gpui never learns the
/// button was released: its macOS backend keeps replaying the last
/// pressed-button move every 16 ms, which drags hover (and the marquee) back to
/// where the drag began (#30). Hand gpui's view the missing mouse-up, far
/// outside the window so it can't complete a click on any row.
fn end_gpui_drag() {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    let Some(view) = DRAG_VIEW.with(|v| v.borrow_mut().take()) else { return };
    let Some(window) = view.window() else { return };
    let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp,
        objc2_foundation::NSPoint::new(-100_000.0, -100_000.0),
        NSEventModifierFlags::empty(),
        objc2_foundation::NSProcessInfo::processInfo().systemUptime(),
        window.windowNumber(),
        None,
        0,
        1,
        0.0,
    );
    if let Some(up) = up {
        unsafe {
            let _: () = objc2::msg_send![&*view, mouseUp: &*up];
        }
    }
}

thread_local! {
    /// One shared dragging-source instance, reused for every drag.
    static DRAG_SOURCE: RefCell<Option<objc2::rc::Retained<DragSource>>> = RefCell::new(None);
}

fn drag_source(mtm: objc2::MainThreadMarker) -> objc2::rc::Retained<DragSource> {
    DRAG_SOURCE.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| unsafe { objc2::msg_send![DragSource::alloc(mtm), init] })
            .clone()
    })
}

/// The GPUI content `NSView` pointer for this window (for native drag sessions).
fn ns_view_ptr(window: &Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr()),
        _ => None,
    }
}

thread_local! {
    /// Each pane's width as of the last paint (0 = not yet measured).
    static PANE_W: RefCell<[f32; 2]> = const { RefCell::new([0.0; 2]) };
}

fn pane_width(pane: usize) -> f32 {
    PANE_W.with(|w| w.borrow()[pane.min(1)])
}

thread_local! {
    /// The open share picker, kept alive while its popover is showing.
    static SHARE_PICKER: RefCell<Option<objc2::rc::Retained<objc2_app_kit::NSSharingServicePicker>>> =
        const { RefCell::new(None) };
}

/// Show macOS's share popover (AirDrop, Messages, Mail, Notes, share
/// extensions…) for `paths`, pointing at `at` (window coords, top-left origin).
/// Picking a service runs it; the system handles everything from there.
fn show_share_picker(view_ptr: *mut std::ffi::c_void, at: (f32, f32), paths: &[PathBuf]) {
    // `at` is in layout units; AppKit wants window points.
    let at = (at.0 * ui_scale(), at.1 * ui_scale());
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSSharingServicePicker, NSView};
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSRectEdge, NSSize};

    if paths.is_empty() || view_ptr.is_null() || objc2::MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: the GPUI content view is a live NSView on the main thread.
    let view: &NSView = unsafe { &*(view_ptr as *const NSView) };
    let urls: Vec<Retained<AnyObject>> = paths
        .iter()
        .filter_map(|p| p.to_str())
        .map(|s| Retained::into_super(Retained::into_super(NSURL::fileURLWithPath(&NSString::from_str(s)))))
        .collect();
    if urls.is_empty() {
        return;
    }
    let items = NSArray::from_retained_slice(&urls);
    // SAFETY: file NSURLs conform to NSPasteboardWriting, as the picker requires.
    let picker = unsafe { NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &items) };
    let (x, y) = (at.0 as f64, at.1 as f64);
    let y = if view.isFlipped() { y } else { view.bounds().size.height - y };
    let rect = NSRect { origin: NSPoint { x, y }, size: NSSize { width: 1.0, height: 1.0 } };
    picker.showRelativeToRect_ofView_preferredEdge(rect, view, NSRectEdge::MinY);
    SHARE_PICKER.with(|p| *p.borrow_mut() = Some(picker));
}

/// Start a native macOS drag session carrying `paths` as file URLs. macOS then
/// drives the drag through the normal run loop; dropping on another app copies
/// the files there, and dropping back on Shuffle arrives as an external-file
/// drop (handled by our `ExternalPaths` drop targets).
fn start_os_file_drag(view_ptr: *mut std::ffi::c_void, paths: &[PathBuf]) {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, ProtocolObject};
    use objc2::AllocAnyThread;
    use objc2_app_kit::{
        NSApplication, NSDraggingItem, NSDraggingSource, NSPasteboardWriting, NSView, NSWorkspace,
    };
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};

    if paths.is_empty() || view_ptr.is_null() {
        return;
    }
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    // SAFETY: the GPUI content view is a live NSView on the main thread.
    let view: &NSView = unsafe { &*(view_ptr as *const NSView) };
    let app = NSApplication::sharedApplication(mtm);
    let Some(event) = app.currentEvent() else {
        return;
    };
    let base = event.locationInWindow();
    let workspace = NSWorkspace::sharedWorkspace();

    let mut items: Vec<Retained<NSDraggingItem>> = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let Some(s) = p.to_str() else { continue };
        let ns = NSString::from_str(s);
        let url = NSURL::fileURLWithPath(&ns);
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*url);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);

        let icon = workspace.iconForFile(&ns);
        let size = NSSize { width: 48.0, height: 48.0 };
        icon.setSize(size);
        // Fan the icons out slightly so a multi-file drag reads as a stack.
        let off = i as f64 * 6.0;
        let frame = NSRect {
            origin: NSPoint { x: base.x - 24.0 + off, y: base.y - 24.0 - off },
            size,
        };
        let contents: &AnyObject = &icon;
        unsafe { item.setDraggingFrame_contents(frame, Some(contents)) };
        items.push(item);
    }
    if items.is_empty() {
        return;
    }
    let array = NSArray::from_retained_slice(&items);

    let source = drag_source(mtm);
    let source_proto: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(&*source);
    DRAG_VIEW.with(|v| *v.borrow_mut() = Some(objc2::Message::retain(view)));
    let _ = view.beginDraggingSessionWithItems_event_source(&array, &event, source_proto);
}

thread_local! {
    /// Persistent vertical scroll handles for Column view, keyed by (pane,
    /// column index) so each column keeps its scroll position across frames and
    /// we can read its offset to draw a scrollbar thumb.
    static COL_SCROLLS: RefCell<HashMap<(usize, usize), gpui::ScrollHandle>> =
        RefCell::new(HashMap::new());
}

/// The persistent scroll handle for one Column-view column.
fn col_scroll(pane: usize, col: usize) -> gpui::ScrollHandle {
    COL_SCROLLS.with(|m| {
        m.borrow_mut()
            .entry((pane, col))
            .or_insert_with(gpui::ScrollHandle::new)
            .clone()
    })
}

/// A minimal, non-interactive vertical scrollbar thumb for any tracked
/// `ScrollHandle`. Returns `None` when the content fits (nothing to scroll).
/// Used by the palette, Settings, and column view (the main list has its own
/// richer draggable/fading bar).
fn static_scrollbar_thumb(base: &gpui::ScrollHandle) -> Option<AnyElement> {
    let viewport = lu(base.bounds().size.height);
    let max = lu(base.max_offset().height);
    if viewport <= 1.0 || max <= 1.0 {
        return None;
    }
    let scrolled = (-(lu(base.offset().y))).clamp(0.0, max);
    let content = viewport + max;
    let thumb_h = (viewport * viewport / content).clamp(20.0, viewport);
    let thumb_top = (viewport - thumb_h) * (scrolled / max);
    Some(
        div()
            .absolute()
            .top(px(thumb_top))
            .right(px(2.0))
            .w(px(6.0))
            .h(px(thumb_h))
            .rounded_full()
            .bg(Theme::alpha(theme().text, 0x44))
            .into_any_element(),
    )
}

/// Build a `.tooltip(...)` callback showing `text` in a small floating label.
fn tip(text: impl Into<String>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| TooltipView { text: text.clone() }).into()
}

/// A sidebar icon element by cache key, falling back to the generic folder icon
/// so a row is never blank.
fn sidebar_icon(key: &str, size: f32) -> AnyElement {
    let handle = lookup_cached(key).or_else(|| lookup_cached(FOLDER_KEY));
    if let Some(handle) = handle {
        return img(ImageSource::Render(handle))
            .w(px(size))
            .h(px(size))
            .into_any_element();
    }
    div().child("📁").into_any_element()
}

/// Ask NSWorkspace for `path`'s icon, decode it, and convert to a GPUI image.
/// This is the expensive part (AppKit + TIFF decode + resize), so it runs only
/// off the render path, in the background pre-warm task.
/// Fetch a file's macOS icon as TIFF bytes, rendered at a small fixed size.
///
/// `iconForFile` is instant, but `NSImage::TIFFRepresentation` renders *every*
/// representation up to 1024px (tens to hundreds of ms). Instead we draw the
/// icon once into a 128px bitmap and serialize only that — a few ms. Touches
/// AppKit, so it must run on the main thread.
fn icon_tiff(path: &Path) -> Option<Vec<u8>> {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let path_str = path.to_str()?;
    let workspace = NSWorkspace::sharedWorkspace();
    let ns_path = NSString::from_str(path_str);
    let image: objc2::rc::Retained<NSImage> = workspace.iconForFile(&ns_path);

    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            128,
            128,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    let dst = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(128.0, 128.0));
    let zero = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    image.drawInRect_fromRect_operation_fraction(dst, zero, NSCompositingOperation::Copy, 1.0);
    NSGraphicsContext::restoreGraphicsState_class();

    let data: objc2::rc::Retained<NSData> = rep.TIFFRepresentation()?;
    if data.len() == 0 {
        return None;
    }
    Some(data.to_vec())
}

/// Decode TIFF icon bytes and convert to a 128px GPUI image. Pure CPU (the
/// expensive part — the large TIFF decode), safe to run off the main thread.
fn decode_icon(tiff: &[u8]) -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory(tiff).ok()?;
    // 128px stays crisp in the Icons/Gallery views; the GPU downscales cleanly
    // to 16px in list view. One cached icon per file type.
    let decoded = decoded.resize_exact(128, 128, image::imageops::FilterType::Lanczos3);
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    // RenderImage expects BGRA; the decoded buffer is RGBA, so swap R and B.
    for px in raw.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(w, h, raw)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Build a file's icon synchronously (AppKit fetch + decode). Used only at
/// startup for the base folder/file icons; the per-type prewarm splits these
/// across threads to keep navigation smooth.
fn build_macos_icon(path: &Path) -> Option<Arc<RenderImage>> {
    let tiff = icon_tiff(path)?;
    decode_icon(&tiff)
}

thread_local! {
    /// Cache of generated file previews. `None` = generation failed/unavailable.
    static PREVIEW_CACHE: RefCell<HashMap<PathBuf, Option<Arc<RenderImage>>>> =
        RefCell::new(HashMap::new());
    /// Local previews currently being generated (so they aren't started twice).
    static PREVIEW_PENDING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    /// Cache of gathered file information.
    static INFO_CACHE: RefCell<HashMap<PathBuf, FileInfo>> = RefCell::new(HashMap::new());
}

fn lookup_preview(path: &Path) -> Option<Option<Arc<RenderImage>>> {
    PREVIEW_CACHE.with(|c| c.borrow().get(path).cloned())
}

thread_local! {
    /// Rendered PDF pages for the inspector pager: (path, page) → image.
    /// `None` = that page couldn't be rendered.
    static PDF_PAGE_CACHE: RefCell<HashMap<(PathBuf, usize), Option<Arc<RenderImage>>>> =
        RefCell::new(HashMap::new());
    /// Page counts of PDFs we've rendered at least one page of.
    static PDF_COUNT_CACHE: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

fn lookup_pdf_page(path: &Path, page: usize) -> Option<Option<Arc<RenderImage>>> {
    PDF_PAGE_CACHE.with(|c| c.borrow().get(&(path.to_path_buf(), page)).cloned())
}

fn lookup_pdf_count(path: &Path) -> Option<usize> {
    PDF_COUNT_CACHE.with(|c| c.borrow().get(path).copied())
}

/// Insert a rendered page, evicting far-away pages so flipping through a long
/// PDF can't accumulate unbounded image memory (each page is a few MB).
fn insert_pdf_page(path: PathBuf, page: usize, img: Option<Arc<RenderImage>>) {
    PDF_PAGE_CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if m.len() >= 12 {
            let lo = page.saturating_sub(3);
            let hi = page + 3;
            m.retain(|(p, pg), _| p == &path && (lo..=hi).contains(pg));
        }
        m.insert((path, page), img);
    });
}

/// Rasterize one page of a PDF via AppKit's `NSPDFImageRep`, off the render
/// thread. Returns the page image and the document's page count.
fn render_pdf_page(path: &Path, page: usize) -> Option<(Arc<RenderImage>, usize)> {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let bytes = fs::read(path).ok()?;
    let data = NSData::with_bytes(&bytes);
    let rep = NSPDFImageRep::imageRepWithData(&data)?;
    let count = rep.pageCount().max(1) as usize;
    rep.setCurrentPage(page.min(count - 1) as isize);

    let size = rep.size();
    if size.width < 1.0 || size.height < 1.0 {
        return None;
    }
    // ~800px on the long edge: crisp at the inspector's 288px (incl. retina)
    // without ballooning the page cache.
    let scale = (800.0 / size.width.max(size.height)).clamp(0.5, 4.0);
    let (w, h) = (
        (size.width * scale).round() as isize,
        (size.height * scale).round() as isize,
    );

    let bmp = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            w,
            h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bmp)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    let dst = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w as f64, h as f64));
    let ok = rep.drawInRect(dst);
    NSGraphicsContext::restoreGraphicsState_class();
    if !ok {
        return None;
    }

    let tiff = bmp.TIFFRepresentation()?;
    if tiff.len() == 0 {
        return None;
    }
    let decoded = image::load_from_memory(&tiff.to_vec()).ok()?;
    let rgba = decoded.to_rgba8();
    let (dw, dh) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    for px in raw.chunks_exact_mut(4) {
        px.swap(0, 2); // RGBA → BGRA
    }
    let buffer = image::RgbaImage::from_raw(dw, dh, raw)?;
    Some((
        Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])),
        count,
    ))
}

fn lookup_info(path: &Path) -> Option<FileInfo> {
    INFO_CACHE.with(|c| c.borrow().get(path).cloned())
}

/// Do a remote transfer job's work on a background thread. With `resume`
/// (a Retry), finished files are skipped and partial ones continued.
fn run_remote_job(job: &RemoteJob, resume: bool, prog: &Arc<JobProgress>, use_system: bool) -> Result<(), String> {
    match job {
        RemoteJob::Download { server, remote, local, .. } => {
            if let Some(r) = ssh::download(server, remote, local, resume, prog, use_system) {
                return r;
            }
            // The ssh-command path has no byte progress: report it whole.
            sftp_get(server, remote, local, use_system)?;
            let n = fs::metadata(local).map(|m| m.len()).unwrap_or(0);
            prog.add_total(n);
            prog.done.fetch_add(n, Ordering::Relaxed);
            Ok(())
        }
        RemoteJob::Upload { server, dir, locals, plan } => {
            // Pick names once (never overwriting: a taken name gets " 2").
            let planned = match plan.lock().ok().and_then(|p| p.clone()) {
                Some(p) => p,
                None => {
                    let mut taken: HashSet<String> =
                        sftp_list(server, dir, use_system)?.into_iter().map(|e| e.name).collect();
                    let mut out = Vec::new();
                    for local in locals {
                        let Some(name) = local.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                            continue;
                        };
                        let name = unique_name_among(&name, local.is_dir(), &taken);
                        out.push((local.clone(), format!("{}/{}", dir.trim_end_matches('/'), name)));
                        taken.insert(name);
                    }
                    if let Ok(mut p) = plan.lock() {
                        *p = Some(out.clone());
                    }
                    out
                }
            };
            for (local, dest) in &planned {
                if prog.cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                match ssh::upload(server, local, dest, resume, prog, use_system) {
                    Some(r) => r?,
                    None => sftp_upload(server, local, dest, use_system)?,
                }
            }
            Ok(())
        }
    }
}

/// A remote file open for editing in a local app (see `edit_remote`).
struct RemoteEdit {
    server: SftpServer,
    remote: String,
    local: PathBuf,
    /// The local copy's mtime when it last matched the server.
    synced: Option<SystemTime>,
    uploading: bool,
    /// After a failed upload: don't retry before this.
    retry_at: Option<Instant>,
    opened: Instant,
}

fn file_mtime(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// A private (0700) folder per edited file, keyed by server + path, that keeps
/// the file's own name so the right app opens it.
fn remote_edit_path(server: &SftpServer, remote: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::DirBuilderExt;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (server.display(), remote).hash(&mut h);
    let name = Path::new(remote).file_name()?;
    let root = std::env::temp_dir().join("shuffle-remote-edit");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).ok()?;
    let dir = root.join(format!("{:016x}", h.finish()));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
    Some(dir.join(name))
}

/// Write a one-shot `.command` script that ssh's into `server` with a login
/// shell in `dir`; `open`ing it starts it in the user's terminal. It deletes
/// itself as it starts.
fn remote_terminal_script(server: &SftpServer, dir: &str, use_system: bool) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let mut args: Vec<String> = vec!["ssh".into(), "-t".into(), "-o".into()];
    args.push(format!("ControlPath={}", ssh_control_path(server).to_string_lossy()));
    // The same host-key policy as browsing, so both trust the same servers.
    args.push("-o".into());
    args.push("StrictHostKeyChecking=accept-new".into());
    if let Some(kh) = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS") {
        args.push("-o".into());
        args.push(format!("UserKnownHostsFile={}", kh.to_string_lossy()));
    }
    if !server.use_password {
        args.push("-o".into());
        args.push("ControlMaster=auto".into());
        if !use_system && !server.key.trim().is_empty() {
            args.push("-i".into());
            args.push(server.key.trim().to_string());
        }
    }
    if server.port != 0 {
        args.push("-p".into());
        args.push(server.port.to_string());
    }
    args.push("--".into());
    args.push(server.target());
    args.push(format!("cd {} && exec \"$SHELL\" -l", shell_quote(dir)));
    let line: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
    let body = format!("#!/bin/sh\nrm -f \"$0\"\nclear\nexec {}\n", line.join(" "));
    let out_dir = std::env::temp_dir().join("shuffle-terminal");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&out_dir).map_err(|e| e.to_string())?;
    let stamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path = out_dir.join(format!("ssh-{}-{stamp}.command", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .map_err(|e| e.to_string())?;
    f.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Deterministic local temp path for previewing a remote file. Keeps the
/// original file name (so the extension drives QuickLook/PDF rendering) and
/// hashes the full remote path so distinct files never collide.
fn remote_preview_temp(remote: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    remote.to_string_lossy().hash(&mut h);
    let name = remote
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    std::env::temp_dir()
        .join("shuffle-remote-preview")
        .join(format!("{:016x}-{name}", h.finish()))
}

/// Generate a preview image for any file via macOS QuickLook
/// (`QLThumbnailGenerator`), then decode it into a GPUI `RenderImage`. Runs off
/// the render thread; blocks it until QuickLook answers.
fn build_preview(path: &Path) -> Option<Arc<RenderImage>> {
    // In-process QuickLook (no qlmanage spawn, no shared temp file).
    ql_thumbnail(path, 1200.0)
}

// ----- preview pane: content model, builders, bounded cache ----------------
//
// The pane shows a real preview for the focused item: a QuickLook thumbnail
// for images / video / Office docs, syntax-highlighted text and code, rendered
// Markdown, a CSV table, a folder's or archive's contents. Content is built
// off the main thread (debounced, stale requests dropped — see
// `request_preview`) and kept in a small LRU keyed by path and validated by
// (mtime, size), so an edited file never shows a stale preview. Limits follow
// Strata's: text is read up to 1 MiB, highlighting stops on big files.

/// One line of a text preview: its text plus colored byte ranges.
struct PreviewLine {
    text: SharedString,
    spans: Vec<(std::ops::Range<usize>, u32)>,
}

/// Inline styling inside a Markdown block.
#[derive(Clone, Copy, Default, PartialEq)]
struct MdStyle {
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
}

/// A run of Markdown inline text with styled ranges.
#[derive(Default)]
struct MdText {
    text: String,
    spans: Vec<(std::ops::Range<usize>, MdStyle)>,
}

enum MdBlock {
    Heading(u8, MdText),
    Para(MdText),
    /// List item: nesting depth, ordered number (if any), text.
    Item(u8, Option<u64>, MdText),
    Quote(MdText),
    Code(String),
    Rule,
}

/// What the preview pane shows for one item.
enum PreviewContent {
    Image(Arc<RenderImage>),
    Text { lines: Vec<PreviewLine>, truncated: bool },
    Markdown(Vec<MdBlock>),
    Table { rows: Vec<Vec<String>>, truncated: bool },
    /// A folder or archive listing: total entries and the first few
    /// (name, is_dir).
    Listing { total: usize, items: Vec<(String, bool)>, archive: bool },
    /// Video / audio: poster frame or artwork, whether AVFoundation can play
    /// it, and Spotlight details (duration, codecs, …).
    Media { poster: Option<Arc<RenderImage>>, video: bool, playable: bool, details: Vec<(String, String)> },
    /// Nothing better than the icon (unknown binary, unreadable, …).
    Nothing,
}

impl PreviewContent {
    /// Rough memory cost, for the cache budget.
    fn cost(&self) -> usize {
        match self {
            PreviewContent::Image(img) => {
                let s = img.size(0);
                (s.width.0.max(0) as usize) * (s.height.0.max(0) as usize) * 4
            }
            PreviewContent::Text { lines, .. } => lines.iter().map(|l| l.text.len() + l.spans.len() * 24 + 48).sum(),
            PreviewContent::Markdown(b) => b.len() * 256,
            PreviewContent::Table { rows, .. } => rows.iter().flatten().map(|c| c.len() + 24).sum(),
            PreviewContent::Listing { items, .. } => items.iter().map(|(n, _)| n.len() + 32).sum(),
            PreviewContent::Media { poster, .. } => poster.as_ref().map_or(0, |img| {
                let s = img.size(0);
                (s.width.0.max(0) as usize) * (s.height.0.max(0) as usize) * 4
            }),
            PreviewContent::Nothing => 0,
        }
    }
}

/// The inspector's default width (double-click its edge to restore).
const PREVIEW_W_DEFAULT: f32 = 380.0;

/// Text is read up to this many bytes; past it the preview says "truncated".
const PREVIEW_TEXT_MAX: usize = 1024 * 1024;
const PREVIEW_TEXT_MAX_LINES: usize = 20_000;
/// Above these, text is shown plain (highlighting a huge file costs too much).
const PREVIEW_HIGHLIGHT_MAX: usize = 256 * 1024;
const PREVIEW_HIGHLIGHT_MAX_LINES: usize = 4_000;
/// Longest side of an image preview, in pixels.
const PREVIEW_IMAGE_PX: f64 = 1280.0;

/// Build the preview for `path` (blocking; call off the main thread). `dark`
/// picks the syntax-highlighting palette.
fn build_preview_content(path: &Path, dark: bool) -> PreviewContent {
    let Ok(md) = fs::metadata(path) else { return PreviewContent::Nothing };
    if md.is_dir() {
        // App bundles and other packages read better as their icon/thumbnail.
        if is_package(path) {
            return ql_thumbnail(path, PREVIEW_IMAGE_PX).map(PreviewContent::Image).unwrap_or(PreviewContent::Nothing);
        }
        return folder_listing(path);
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some(listing) = archive_listing(path, &name) {
        return listing;
    }
    if let Some(video) = media_kind(path) {
        return build_media_preview(path, video);
    }
    match ext.as_str() {
        "md" | "markdown" | "mdown" | "mkd" => {
            if let Some(text) = read_text_prefix(path).map(|(t, _)| t) {
                return PreviewContent::Markdown(parse_markdown(&text));
            }
        }
        "csv" | "tsv" => {
            if let Some((text, truncated)) = read_text_prefix(path) {
                let sep = if ext == "tsv" { '\t' } else { ',' };
                let (rows, cut) = parse_delimited(&text, sep, 500, 40);
                return PreviewContent::Table { rows, truncated: truncated || cut };
            }
        }
        _ => {}
    }
    // Media and documents QuickLook renders better than we could.
    let ql_first = is_image(path)
        || is_pdf(path)
        || matches!(
            ext.as_str(),
            "mov" | "mp4" | "m4v" | "avi" | "mkv" | "webm" | "mp3" | "m4a" | "aac" | "wav" | "flac" | "aiff"
                | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pages" | "numbers" | "key"
                | "rtf" | "rtfd" | "psd" | "ai" | "eps" | "svg" | "heic" | "heif" | "dng" | "cr2" | "cr3"
                | "nef" | "arw" | "raf" | "orf" | "usdz" | "obj" | "stl" | "ttf" | "otf" | "epub"
        );
    if !ql_first {
        if let Some((text, truncated)) = read_text_prefix(path) {
            return PreviewContent::Text { lines: highlight_text(&text, &ext, &name, dark), truncated };
        }
    }
    ql_thumbnail(path, PREVIEW_IMAGE_PX).map(PreviewContent::Image).unwrap_or(PreviewContent::Nothing)
}

/// Read up to `PREVIEW_TEXT_MAX` bytes as text, or `None` if the file looks
/// binary. Decodes UTF-8 (lossy) and UTF-16 with a byte-order mark. Returns
/// the text and whether it was truncated.
fn read_text_prefix(path: &Path) -> Option<(String, bool)> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(64 * 1024);
    f.by_ref().take(PREVIEW_TEXT_MAX as u64 + 1).read_to_end(&mut buf).ok()?;
    let truncated = buf.len() > PREVIEW_TEXT_MAX;
    buf.truncate(PREVIEW_TEXT_MAX);
    let utf16 = |be: bool| {
        let units: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let text = match buf.as_slice() {
        [0xFF, 0xFE, ..] => utf16(false),
        [0xFE, 0xFF, ..] => utf16(true),
        _ => {
            // A NUL in the first 8 KiB, or mostly-invalid UTF-8, means binary.
            let sample = &buf[..buf.len().min(8192)];
            if sample.contains(&0) {
                return None;
            }
            let lossy = String::from_utf8_lossy(&buf).into_owned();
            let bad = lossy.chars().take(8192).filter(|&c| c == '\u{FFFD}').count();
            if bad > 32 {
                return None;
            }
            lossy
        }
    };
    Some((text, truncated))
}

/// Split text into preview lines, syntax-highlighted when the file is small
/// enough and syntect knows the language.
fn highlight_text(text: &str, ext: &str, name: &str, dark: bool) -> Vec<PreviewLine> {
    use syntect::easy::HighlightLines;
    use syntect::highlighting::ThemeSet;
    use syntect::parsing::SyntaxSet;
    use syntect::util::LinesWithEndings;
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();

    let plain = |t: &str| PreviewLine { text: SharedString::from(t.trim_end_matches(['\r', '\n']).replace('\t', "    ")), spans: Vec::new() };
    let line_count = text.lines().count();
    let small = text.len() <= PREVIEW_HIGHLIGHT_MAX && line_count <= PREVIEW_HIGHLIGHT_MAX_LINES;
    let ss = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let syntax = if small {
        ss.find_syntax_by_extension(ext)
            .or_else(|| ss.find_syntax_by_token(name))
            .or_else(|| text.lines().next().and_then(|l| ss.find_syntax_by_first_line(l)))
            .filter(|s| s.name != "Plain Text")
    } else {
        None
    };
    let Some(syntax) = syntax else {
        return text.lines().take(PREVIEW_TEXT_MAX_LINES).map(plain).collect();
    };
    let ts = THEMES.get_or_init(ThemeSet::load_defaults);
    let theme = &ts.themes[if dark { "base16-ocean.dark" } else { "InspiredGitHub" }];
    let mut h = HighlightLines::new(syntax, theme);
    let mut out = Vec::with_capacity(line_count.min(PREVIEW_TEXT_MAX_LINES));
    for line in LinesWithEndings::from(text).take(PREVIEW_TEXT_MAX_LINES) {
        let Ok(ranges) = h.highlight_line(line, ss) else {
            out.push(plain(line));
            continue;
        };
        let mut s = String::with_capacity(line.len());
        let mut spans = Vec::new();
        for (style, piece) in ranges {
            let piece = piece.trim_end_matches(['\r', '\n']).replace('\t', "    ");
            if piece.is_empty() {
                continue;
            }
            let start = s.len();
            s.push_str(&piece);
            let c = style.foreground;
            spans.push((start..s.len(), (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)));
        }
        out.push(PreviewLine { text: SharedString::from(s), spans });
    }
    out
}

/// Minimal Markdown → blocks (headings, paragraphs, lists, quotes, code,
/// rules) with bold / italic / code / link inline styles.
fn parse_markdown(src: &str) -> Vec<MdBlock> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut blocks = Vec::new();
    let mut cur = MdText::default();
    let mut style = MdStyle::default();
    // (ordered next number, nesting) per open list.
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut heading: Option<u8> = None;
    let mut quote = 0usize;
    let mut code: Option<String> = None;
    let mut item_num: Option<Option<u64>> = None;

    let flush = |cur: &mut MdText, blocks: &mut Vec<MdBlock>, heading: Option<u8>, quote: usize, item: &mut Option<Option<u64>>, depth: usize| {
        if cur.text.trim().is_empty() {
            *cur = MdText::default();
            return;
        }
        let t = std::mem::take(cur);
        blocks.push(if let Some(lvl) = heading {
            MdBlock::Heading(lvl, t)
        } else if let Some(num) = item.take() {
            MdBlock::Item(depth.saturating_sub(1) as u8, num, t)
        } else if quote > 0 {
            MdBlock::Quote(t)
        } else {
            MdBlock::Para(t)
        });
    };
    for ev in Parser::new(src) {
        if blocks.len() > 2000 {
            break;
        }
        match ev {
            Event::Start(Tag::Heading { level, .. }) => heading = Some(level as u8),
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
                heading = None;
            }
            Event::Start(Tag::BlockQuote(_)) => quote += 1,
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
                quote = quote.saturating_sub(1);
            }
            Event::Start(Tag::List(start)) => {
                flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
                lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
                let num = lists.last_mut().and_then(|n| {
                    let v = *n;
                    if let Some(x) = n.as_mut() {
                        *x += 1;
                    }
                    v
                });
                item_num = Some(num);
            }
            Event::End(TagEnd::Item) | Event::End(TagEnd::Paragraph) => {
                flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
            }
            Event::Start(Tag::CodeBlock(_)) => code = Some(String::new()),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(c) = code.take() {
                    blocks.push(MdBlock::Code(c.trim_end().to_string()));
                }
            }
            Event::Start(Tag::Strong) => style.bold = true,
            Event::End(TagEnd::Strong) => style.bold = false,
            Event::Start(Tag::Emphasis) => style.italic = true,
            Event::End(TagEnd::Emphasis) => style.italic = false,
            Event::Start(Tag::Link { .. }) => style.link = true,
            Event::End(TagEnd::Link) => style.link = false,
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                if let Some(c) = code.as_mut() {
                    c.push_str(&t);
                } else {
                    let start = cur.text.len();
                    cur.text.push_str(&t);
                    if style != MdStyle::default() {
                        cur.spans.push((start..cur.text.len(), style));
                    }
                }
            }
            Event::Code(t) => {
                let start = cur.text.len();
                cur.text.push_str(&t);
                cur.spans.push((start..cur.text.len(), MdStyle { code: true, ..style }));
            }
            Event::SoftBreak => cur.text.push(' '),
            Event::HardBreak => cur.text.push('\n'),
            Event::Rule => blocks.push(MdBlock::Rule),
            Event::TaskListMarker(done) => cur.text.push_str(if done { "☑ " } else { "☐ " }),
            _ => {}
        }
    }
    flush(&mut cur, &mut blocks, heading, quote, &mut item_num, lists.len());
    blocks
}

/// Parse delimited text (CSV / TSV) with quoted fields. Returns at most
/// `max_rows` × `max_cols` cells and whether anything was cut.
fn parse_delimited(text: &str, sep: char, max_rows: usize, max_cols: usize) -> (Vec<Vec<String>>, bool) {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut cut = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                if row.len() > max_cols {
                    row.truncate(max_cols);
                    cut = true;
                }
                rows.push(std::mem::take(&mut row));
                if rows.len() >= max_rows {
                    return (rows, chars.peek().is_some());
                }
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        row.truncate(max_cols);
        rows.push(row);
    }
    (rows, cut)
}

/// A folder's entry count and its first entries (folders first, natural-ish
/// name order). Hidden files are skipped like the listing does.
fn folder_listing(path: &Path) -> PreviewContent {
    let Ok(rd) = fs::read_dir(path) else { return PreviewContent::Nothing };
    let mut items: Vec<(String, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.')).then(|| (name, e.file_type().is_ok_and(|t| t.is_dir())))
        })
        .collect();
    let total = items.len();
    items.sort_by_cached_key(|(n, d)| (!*d, n.to_lowercase()));
    items.truncate(300);
    PreviewContent::Listing { total, items, archive: false }
}

/// Entries of a zip / tar archive via the system `zipinfo` / `tar` (fast,
/// no extraction). `None` when `name` isn't an archive we can list.
fn archive_listing(path: &Path, name: &str) -> Option<PreviewContent> {
    let tar = [".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tar.xz", ".txz"];
    let out = if name.ends_with(".zip") {
        Command::new("zipinfo").arg("-1").arg(path).output().ok()?
    } else if tar.iter().any(|s| name.ends_with(s)) {
        Command::new("tar").arg("-tf").arg(path).output().ok()?
    } else {
        return None;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let all: Vec<&str> = text.lines().filter(|l| !l.is_empty() && !l.starts_with("__MACOSX/")).collect();
    let total = all.len();
    let items = all
        .into_iter()
        .take(300)
        .map(|l| (l.trim_end_matches('/').to_string(), l.ends_with('/')))
        .collect();
    Some(PreviewContent::Listing { total, items, archive: true })
}

/// A QuickLook thumbnail of `path` no larger than `max_px` on its longest
/// side, generated in-process by QLThumbnailGenerator (images, video poster
/// frames, PDFs, Office/iWork docs, fonts, 3D…). Blocks the calling (worker)
/// thread until QuickLook answers, at most a few seconds.
fn ql_thumbnail(path: &Path, max_px: f64) -> Option<Arc<RenderImage>> {
    use objc2_quick_look_thumbnailing::{
        QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes, QLThumbnailGenerator,
        QLThumbnailRepresentation,
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
    let size = objc2_foundation::NSSize { width: max_px / 2.0, height: max_px / 2.0 };
    let (tx, rx) = std::sync::mpsc::channel::<Option<(Vec<u8>, u32, u32)>>();
    let tx = Mutex::new(Some(tx));
    let handler = block2::RcBlock::new(move |rep: *mut QLThumbnailRepresentation, _err: *mut objc2_foundation::NSError| {
        // Called once on a QuickLook queue: rasterize there, hand back pixels.
        let pixels = unsafe { rep.as_ref() }.and_then(|rep| {
            let cg = unsafe { rep.CGImage() };
            cgimage_bgra(&*cg as *const _ as *const std::ffi::c_void)
        });
        if let Some(tx) = tx.lock().ok().and_then(|mut t| t.take()) {
            let _ = tx.send(pixels);
        }
    });
    unsafe {
        let req = QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
            QLThumbnailGenerationRequest::alloc(),
            &url,
            size,
            2.0,
            QLThumbnailGenerationRequestRepresentationTypes::Thumbnail,
        );
        let gen = QLThumbnailGenerator::sharedGenerator();
        gen.generateBestRepresentationForRequest_completionHandler(&req, &handler);
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Some((bgra, w, h))) => {
                let buffer = image::RgbaImage::from_raw(w, h, bgra)?;
                Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
            }
            Ok(None) => None,
            Err(_) => {
                gen.cancelRequest(&req);
                None
            }
        }
    }
}

/// Rasterize a CGImage into premultiplied BGRA bytes (what gpui's
/// `RenderImage` expects). Thread-safe: a private bitmap context, no AppKit.
fn cgimage_bgra(img: *const std::ffi::c_void) -> Option<(Vec<u8>, u32, u32)> {
    #[repr(C)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGImageGetWidth(img: *const std::ffi::c_void) -> usize;
        fn CGImageGetHeight(img: *const std::ffi::c_void) -> usize;
        fn CGColorSpaceCreateDeviceRGB() -> *mut std::ffi::c_void;
        fn CGColorSpaceRelease(cs: *mut std::ffi::c_void);
        fn CGBitmapContextCreate(
            data: *mut std::ffi::c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut std::ffi::c_void,
            bitmap_info: u32,
        ) -> *mut std::ffi::c_void;
        fn CGContextDrawImage(ctx: *mut std::ffi::c_void, rect: Rect, img: *const std::ffi::c_void);
        fn CGContextRelease(ctx: *mut std::ffi::c_void);
    }
    // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA.
    const BGRA: u32 = 2 | (2 << 12);
    if img.is_null() {
        return None;
    }
    unsafe {
        let (w, h) = (CGImageGetWidth(img), CGImageGetHeight(img));
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return None;
        }
        let mut buf = vec![0u8; w * h * 4];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr().cast(), w, h, 8, w * 4, cs, BGRA);
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return None;
        }
        CGContextDrawImage(ctx, Rect { x: 0.0, y: 0.0, w: w as f64, h: h as f64 }, img);
        CGContextRelease(ctx);
        Some((buf, w as u32, h as u32))
    }
}

thread_local! {
    /// Built previews, most recently used last: (path, (mtime, size), content).
    static PREVIEW_LRU: RefCell<Vec<(PathBuf, (Option<SystemTime>, u64), Arc<PreviewContent>)>> =
        const { RefCell::new(Vec::new()) };
}

/// The cache stays under this many entries and roughly this many bytes.
const PREVIEW_LRU_ENTRIES: usize = 48;
const PREVIEW_LRU_BYTES: usize = 160 * 1024 * 1024;

/// (mtime, size) — what a cached preview must still match to be reused.
fn preview_stamp(path: &Path) -> (Option<SystemTime>, u64) {
    fs::metadata(path).map(|m| (m.modified().ok(), m.len())).unwrap_or((None, 0))
}

/// A cached preview for `path`, if one exists and the file hasn't changed.
fn cached_preview(path: &Path) -> Option<Arc<PreviewContent>> {
    let stamp = preview_stamp(path);
    PREVIEW_LRU.with(|c| {
        let mut c = c.borrow_mut();
        let ix = c.iter().position(|(p, s, _)| p == path && *s == stamp)?;
        let hit = c.remove(ix);
        let content = hit.2.clone();
        c.push(hit);
        Some(content)
    })
}

fn cache_preview(path: PathBuf, stamp: (Option<SystemTime>, u64), content: Arc<PreviewContent>) {
    PREVIEW_LRU.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(p, _, _)| *p != path);
        c.push((path, stamp, content));
        while c.len() > PREVIEW_LRU_ENTRIES
            || (c.len() > 1 && c.iter().map(|(_, _, x)| x.cost()).sum::<usize>() > PREVIEW_LRU_BYTES)
        {
            c.remove(0);
        }
    });
}

// ----- PDF continuous view: Core Graphics page rendering + bounded cache ---

/// A PDF's page count and its first page's size in points (pages are laid out
/// at that aspect; nearly every PDF is uniform).
#[derive(Clone, Copy)]
struct PdfMeta {
    count: usize,
    w: f64,
    h: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPDFDocumentCreateWithURL(url: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGPDFDocumentRelease(doc: *mut std::ffi::c_void);
    fn CGPDFDocumentGetNumberOfPages(doc: *mut std::ffi::c_void) -> usize;
    fn CGPDFDocumentGetPage(doc: *mut std::ffi::c_void, page: usize) -> *mut std::ffi::c_void;
    fn CGPDFPageGetBoxRect(page: *mut std::ffi::c_void, rect_box: i32) -> CgRect;
    fn CGPDFPageGetRotationAngle(page: *mut std::ffi::c_void) -> i32;
    fn CGColorSpaceCreateDeviceRGB() -> *mut std::ffi::c_void;
    fn CGColorSpaceRelease(cs: *mut std::ffi::c_void);
    fn CGBitmapContextCreate(
        data: *mut std::ffi::c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut std::ffi::c_void,
        bitmap_info: u32,
    ) -> *mut std::ffi::c_void;
    fn CGContextRelease(ctx: *mut std::ffi::c_void);
    fn CGContextSetRGBFillColor(ctx: *mut std::ffi::c_void, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(ctx: *mut std::ffi::c_void, rect: CgRect);
    fn CGContextScaleCTM(ctx: *mut std::ffi::c_void, sx: f64, sy: f64);
    fn CGContextTranslateCTM(ctx: *mut std::ffi::c_void, tx: f64, ty: f64);
    fn CGContextRotateCTM(ctx: *mut std::ffi::c_void, angle: f64);
    fn CGContextDrawPDFPage(ctx: *mut std::ffi::c_void, page: *mut std::ffi::c_void);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CgRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Open a PDF with Core Graphics (memory-mapped; cheap). Null on failure.
fn cg_pdf_open(path: &Path) -> *mut std::ffi::c_void {
    let Some(s) = path.to_str() else { return std::ptr::null_mut() };
    let url = NSURL::fileURLWithPath(&NSString::from_str(s));
    // NSURL is toll-free bridged to CFURLRef.
    unsafe { CGPDFDocumentCreateWithURL(&*url as *const NSURL as *const std::ffi::c_void) }
}

/// A page's visible size in points, honoring its rotation.
fn cg_page_size(page: *mut std::ffi::c_void) -> (f64, f64) {
    const CROP_BOX: i32 = 1;
    let r = unsafe { CGPDFPageGetBoxRect(page, CROP_BOX) };
    let rot = unsafe { CGPDFPageGetRotationAngle(page) }.rem_euclid(360);
    if rot == 90 || rot == 270 { (r.h, r.w) } else { (r.w, r.h) }
}

fn pdf_meta(path: &Path) -> Option<PdfMeta> {
    let doc = cg_pdf_open(path);
    if doc.is_null() {
        return None;
    }
    let out = unsafe {
        let count = CGPDFDocumentGetNumberOfPages(doc);
        let page = CGPDFDocumentGetPage(doc, 1);
        let meta = (!page.is_null() && count > 0).then(|| {
            let (w, h) = cg_page_size(page);
            PdfMeta { count, w: w.max(1.0), h: h.max(1.0) }
        });
        CGPDFDocumentRelease(doc);
        meta
    };
    out
}

/// Render page `page` (0-based) `px_w` pixels wide on white, straight into
/// BGRA — no AppKit, no TIFF round-trip, safe on a worker thread.
fn render_pdf_page_cg(path: &Path, page: usize, px_w: u32) -> Option<Arc<RenderImage>> {
    const CROP_BOX: i32 = 1;
    const BGRA: u32 = 2 | (2 << 12); // premultiplied-first, 32-bit little-endian
    let doc = cg_pdf_open(path);
    if doc.is_null() {
        return None;
    }
    let result = unsafe {
        let pg = CGPDFDocumentGetPage(doc, page + 1);
        if pg.is_null() {
            CGPDFDocumentRelease(doc);
            return None;
        }
        let (pw, ph) = cg_page_size(pg);
        let scale = f64::from(px_w) / pw.max(1.0);
        let (w, h) = (px_w as usize, ((ph * scale).round() as usize).clamp(1, 12_000));
        let mut buf = vec![0u8; w * h * 4];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr().cast(), w, h, 8, w * 4, cs, BGRA);
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            CGPDFDocumentRelease(doc);
            return None;
        }
        CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
        CGContextFillRect(ctx, CgRect { x: 0.0, y: 0.0, w: w as f64, h: h as f64 });
        CGContextScaleCTM(ctx, scale, scale);
        // Map the page's crop box (with rotation) onto the bitmap.
        let r = CGPDFPageGetBoxRect(pg, CROP_BOX);
        let rot = CGPDFPageGetRotationAngle(pg).rem_euclid(360);
        match rot {
            90 => {
                CGContextTranslateCTM(ctx, 0.0, ph);
                CGContextRotateCTM(ctx, -std::f64::consts::FRAC_PI_2);
            }
            180 => {
                CGContextTranslateCTM(ctx, pw, ph);
                CGContextRotateCTM(ctx, std::f64::consts::PI);
            }
            270 => {
                CGContextTranslateCTM(ctx, pw, 0.0);
                CGContextRotateCTM(ctx, std::f64::consts::FRAC_PI_2);
            }
            _ => {}
        }
        CGContextTranslateCTM(ctx, -r.x, -r.y);
        CGContextDrawPDFPage(ctx, pg);
        CGContextRelease(ctx);
        CGPDFDocumentRelease(doc);
        image::RgbaImage::from_raw(w as u32, h as u32, buf)
    };
    result.map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])))
}

/// Pixel widths pages are rendered at; the view picks the smallest that's
/// sharp for its zoom (×2 for Retina), so zooming re-renders only when needed.
const PDF_WIDTHS: [u32; 5] = [700, 1000, 1400, 2000, 2800];

fn pdf_width_bucket(display_w: f32) -> u32 {
    let need = (display_w * 2.0) as u32;
    PDF_WIDTHS.iter().copied().find(|w| *w >= need).unwrap_or(PDF_WIDTHS[PDF_WIDTHS.len() - 1])
}

thread_local! {
    static PDF_META: RefCell<HashMap<PathBuf, (Option<SystemTime>, Option<PdfMeta>)>> = RefCell::new(HashMap::new());
    /// Rendered pages, most recent last: ((path, page, width), image).
    static PDF_PAGES: RefCell<Vec<((PathBuf, usize, u32), Arc<RenderImage>)>> = const { RefCell::new(Vec::new()) };
    /// Pages being rendered right now (so each is requested once).
    static PDF_INFLIGHT: RefCell<HashSet<(PathBuf, usize, u32)>> = RefCell::new(HashSet::new());
}

/// Rendered pages stay under this many bytes in total.
const PDF_CACHE_BYTES: usize = 220 * 1024 * 1024;

fn cached_pdf_meta(path: &Path) -> Option<Option<PdfMeta>> {
    let mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    PDF_META.with(|m| m.borrow().get(path).filter(|(t, _)| *t == mtime).map(|(_, v)| *v))
}

/// A rendered page at `width`, or the nearest other width already rendered
/// (shown while the sharp one renders, so zooming never flashes blank).
fn cached_pdf_page(path: &Path, page: usize, width: u32) -> (Option<Arc<RenderImage>>, bool) {
    PDF_PAGES.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(ix) = c.iter().position(|((p, n, w), _)| p == path && *n == page && *w == width) {
            let hit = c.remove(ix);
            let img = hit.1.clone();
            c.push(hit);
            return (Some(img), true);
        }
        let near = c
            .iter()
            .filter(|((p, n, _), _)| p == path && *n == page)
            .min_by_key(|((_, _, w), _)| (i64::from(*w) - i64::from(width)).abs())
            .map(|(_, img)| img.clone());
        (near, false)
    })
}

fn cache_pdf_page(key: (PathBuf, usize, u32), img: Arc<RenderImage>) {
    PDF_PAGES.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(k, _)| *k != key);
        c.push((key, img));
        let cost = |img: &Arc<RenderImage>| {
            let s = img.size(0);
            (s.width.0.max(0) as usize) * (s.height.0.max(0) as usize) * 4
        };
        while c.len() > 1 && c.iter().map(|(_, i)| cost(i)).sum::<usize>() > PDF_CACHE_BYTES {
            c.remove(0);
        }
    });
}

thread_local! {
    /// Width of the PDF view as last painted (pages lay out to fit it).
    static PDF_VIEW_W: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// A rendered page filling its box.
fn img_el(handle: Arc<RenderImage>) -> AnyElement {
    img(ImageSource::Render(handle)).size_full().into_any_element()
}

// ----- media playback: a native AVPlayerView over the preview pane ---------
//
// Video and audio play in AVKit's own player view (standard macOS controls:
// play/pause, scrubber, volume, AirPlay). It's an NSView added on top of
// gpui's content view and positioned each frame over the preview's media
// placeholder; it's hidden whenever the preview isn't showing that file or
// a gpui overlay (menu, palette, dialog) is open, since a native view always
// draws above gpui's content.

const VIDEO_EXTS: &[&str] = &["mov", "mp4", "m4v", "avi", "mkv", "webm", "3gp", "mts"];
const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "aiff", "aif", "caf", "opus", "m4b", "alac"];
/// Containers AVFoundation can't play; they still get a poster frame.
const UNPLAYABLE_EXTS: &[&str] = &["mkv", "webm", "opus"];

/// Some(true) for video, Some(false) for audio, None otherwise.
fn media_kind(path: &Path) -> Option<bool> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    if VIDEO_EXTS.contains(&ext.as_str()) {
        Some(true)
    } else if AUDIO_EXTS.contains(&ext.as_str()) {
        Some(false)
    } else {
        None
    }
}

/// Poster/artwork plus Spotlight metadata for a media file.
fn build_media_preview(path: &Path, video: bool) -> PreviewContent {
    let poster = ql_thumbnail(path, PREVIEW_IMAGE_PX);
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    PreviewContent::Media {
        poster,
        video,
        playable: !UNPLAYABLE_EXTS.contains(&ext.as_str()),
        details: media_details(path),
    }
}

/// Duration, dimensions, codecs, bitrate, sample rate and tags from
/// Spotlight (`mdls`), as display pairs. Missing fields are skipped.
fn media_details(path: &Path) -> Vec<(String, String)> {
    let keys = [
        "kMDItemTitle",
        "kMDItemAuthors",
        "kMDItemAlbum",
        "kMDItemDurationSeconds",
        "kMDItemPixelWidth",
        "kMDItemPixelHeight",
        "kMDItemCodecs",
        "kMDItemTotalBitRate",
        "kMDItemAudioSampleRate",
        "kMDItemAudioChannelCount",
    ];
    let mut cmd = Command::new("mdls");
    for k in keys {
        cmd.arg("-name").arg(k);
    }
    let Ok(out) = cmd.arg(path).output() else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    // Values are `key = value` or `key = (\n "a",\n "b"\n)`.
    let mut vals: HashMap<String, String> = HashMap::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some((k, v)) = line.split_once(" = ") else { continue };
        let k = k.trim().to_string();
        let v = v.trim();
        let v = if v == "(" {
            let mut items = Vec::new();
            for l in lines.by_ref() {
                let l = l.trim();
                if l == ")" {
                    break;
                }
                items.push(l.trim_end_matches(',').trim_matches('"').to_string());
            }
            items.join(", ")
        } else {
            v.trim_matches('"').to_string()
        };
        if v != "(null)" && !v.is_empty() {
            vals.insert(k, v);
        }
    }
    let mut out = Vec::new();
    let mut push = |label: &str, v: Option<String>| {
        if let Some(v) = v {
            out.push((label.to_string(), v));
        }
    };
    push("Title", vals.get("kMDItemTitle").cloned());
    push("Artist", vals.get("kMDItemAuthors").cloned());
    push("Album", vals.get("kMDItemAlbum").cloned());
    push(
        "Duration",
        vals.get("kMDItemDurationSeconds").and_then(|s| s.parse::<f64>().ok()).map(format_duration),
    );
    if let (Some(w), Some(h)) = (vals.get("kMDItemPixelWidth"), vals.get("kMDItemPixelHeight")) {
        push("Dimensions", Some(format!("{w} × {h}")));
    }
    push("Codecs", vals.get("kMDItemCodecs").cloned());
    push(
        "Bit rate",
        vals.get("kMDItemTotalBitRate").and_then(|s| s.parse::<f64>().ok()).map(|b| format!("{:.0} kbps", b / 1000.0)),
    );
    push(
        "Sample rate",
        vals.get("kMDItemAudioSampleRate").and_then(|s| s.parse::<f64>().ok()).map(|r| format!("{:.1} kHz", r / 1000.0)),
    );
    push(
        "Channels",
        vals.get("kMDItemAudioChannelCount").map(|c| match c.as_str() {
            "1" => "Mono".to_string(),
            "2" => "Stereo".to_string(),
            n => format!("{n} channels"),
        }),
    );
    out
}

/// 3725.4 → "1:02:05", 65 → "1:05".
fn format_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The live native player: the file it's showing and the AppKit objects.
struct MediaView {
    path: Option<PathBuf>,
    view: objc2::rc::Retained<objc2_av_kit::AVPlayerView>,
}

thread_local! {
    static MEDIA: RefCell<Option<MediaView>> = const { RefCell::new(None) };
}

/// Show the native player for `path` over `rect` (window coords, top-left
/// origin), creating it or switching files as needed. Video starts playing
/// muted (unmute from the controls); audio waits for a click.
fn media_show(view_ptr: *mut std::ffi::c_void, path: &Path, video: bool, rect: (f32, f32, f32, f32)) {
    use objc2_app_kit::NSView;
    use objc2_av_foundation::AVPlayer;
    use objc2_av_kit::{AVPlayerView, AVPlayerViewControlsStyle};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    if view_ptr.is_null() {
        return;
    }
    // SAFETY: gpui's content view, alive on the main thread.
    let parent: &NSView = unsafe { &*(view_ptr as *const NSView) };
    let (x, y, w, h) = (rect.0 as f64, rect.1 as f64, rect.2.max(1.0) as f64, rect.3.max(1.0) as f64);
    let y = if parent.isFlipped() { y } else { parent.bounds().size.height - y - h };
    let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    MEDIA.with(|m| {
        let mut m = m.borrow_mut();
        let mv = m.get_or_insert_with(|| {
            let view = unsafe { AVPlayerView::initWithFrame(AVPlayerView::alloc(mtm), frame) };
            unsafe {
                view.setControlsStyle(AVPlayerViewControlsStyle::Inline);
            }
            parent.addSubview(&view);
            MediaView { path: None, view }
        });
        if mv.path.as_deref() != Some(path) {
            let Some(s) = path.to_str() else { return };
            let url = NSURL::fileURLWithPath(&NSString::from_str(s));
            unsafe {
                if let Some(old) = mv.view.player() {
                    old.pause();
                }
                let player = AVPlayer::playerWithURL(&url, mtm);
                if video {
                    player.setMuted(true);
                    player.play();
                }
                mv.view.setPlayer(Some(&player));
            }
            mv.path = Some(path.to_path_buf());
        }
        mv.view.setFrame(frame);
        mv.view.setHidden(false);
    });
}

/// Stop and hide the native player (no-op when there isn't one).
fn media_hide() {
    MEDIA.with(|m| {
        if let Some(mv) = m.borrow_mut().as_mut() {
            if mv.path.take().is_some() {
                unsafe {
                    if let Some(p) = mv.view.player() {
                        p.pause();
                    }
                    mv.view.setPlayer(None);
                }
            }
            mv.view.setHidden(true);
        }
    });
}

/// Whether the active theme is dark (picks the code-highlighting palette).
fn theme_is_dark() -> bool {
    is_dark_theme(&theme())
}

/// A centered frame for image-like previews. Documents (PDF pages) get a
/// white page so black-on-transparent content stays readable on dark themes.
fn preview_frame(content: AnyElement, white_page: bool) -> gpui::Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .p_2()
        .rounded_md()
        .when(white_page, |d| d.bg(rgb(0xffffff)))
        .child(content)
}

/// The big icon + a short note, for items without a richer preview.
fn preview_placeholder(path: &Path, note: &str) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .child(icon_element_sized(path, path.is_dir(), 96.0))
        .child(div().text_xs().text_color(rgb(theme().text_dim)).child(note.to_string()))
        .into_any_element()
}

/// A dim one-line footnote under a preview ("Showing the first 1 MB").
fn preview_note(text: &str) -> AnyElement {
    div()
        .flex_none()
        .px_2()
        .py_1()
        .border_t_1()
        .border_color(rgb(theme().border))
        .text_xs()
        .text_color(rgb(theme().text_dim))
        .child(text.to_string())
        .into_any_element()
}

/// Inline Markdown text with its bold / italic / code / link runs.
fn md_styled(text: &MdText) -> StyledText {
    let t = theme();
    StyledText::new(text.text.clone()).with_highlights(text.spans.iter().map(|(r, s)| {
        let mut h = HighlightStyle::default();
        if s.bold {
            h.font_weight = Some(FontWeight::BOLD);
        }
        if s.italic {
            h.font_style = Some(gpui::FontStyle::Italic);
        }
        if s.code {
            h.background_color = Some(Theme::alpha(t.text, 0x18).into());
        }
        if s.link {
            h.color = Some(rgb(t.accent).into());
            h.underline = Some(gpui::UnderlineStyle { thickness: px(1.0), ..Default::default() });
        }
        (r.clone(), h)
    }))
}

fn render_md_block(b: &MdBlock) -> AnyElement {
    let t = theme();
    match b {
        MdBlock::Heading(level, text) => div()
            .font_weight(FontWeight::BOLD)
            .when(*level == 1, |d| d.text_xl().pb_1().border_b_1().border_color(rgb(t.border)))
            .when(*level == 2, |d| d.text_lg())
            .when(*level >= 3, |d| d.text_base())
            .child(md_styled(text))
            .into_any_element(),
        MdBlock::Para(text) => div().child(md_styled(text)).into_any_element(),
        MdBlock::Item(depth, num, text) => div()
            .flex()
            .gap_2()
            .pl(px(*depth as f32 * 16.0))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(t.text_dim))
                    .child(num.map(|n| format!("{n}.")).unwrap_or_else(|| "•".to_string())),
            )
            .child(div().flex_1().min_w_0().child(md_styled(text)))
            .into_any_element(),
        MdBlock::Quote(text) => div()
            .pl_3()
            .border_l_2()
            .border_color(rgb(t.border_strong))
            .text_color(rgb(t.text_muted))
            .child(md_styled(text))
            .into_any_element(),
        MdBlock::Code(code) => div()
            .p_2()
            .rounded_md()
            .bg(Theme::alpha(t.text, 0x10))
            .text_xs()
            .font_family("Menlo")
            .children(code.lines().take(400).map(|l| div().whitespace_nowrap().child(l.replace('\t', "    "))))
            .into_any_element(),
        MdBlock::Rule => div().h(px(1.0)).bg(rgb(t.border)).into_any_element(),
    }
}

/// Everything we display in the Information inspector for one file.
#[derive(Clone)]
struct FileInfo {
    kind: String,
    size: String,
    created: String,
    modified: String,
    accessed: String,
    dimensions: Option<String>,
    color: Option<String>,
    signed: Option<String>,
}

/// Gather file information (cheap calls only; image header read, optional
/// codesign check). Safe to call off the render thread.
fn gather_info(path: &Path) -> FileInfo {
    let md = fs::metadata(path).ok();
    let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let size = md.as_ref().map(|m| format_size(is_dir, m.len())).unwrap_or_else(|| "--".into());
    let created = format_date(md.as_ref().and_then(|m| m.created().ok()));
    let modified = format_date(md.as_ref().and_then(|m| m.modified().ok()));
    let accessed = format_date(md.as_ref().and_then(|m| m.accessed().ok()));

    // Image dimensions + color, both from the header only (no full decode).
    let (mut dimensions, mut color) = (None, None);
    if let Ok((w, h)) = image::image_dimensions(path) {
        dimensions = Some(format!("{w} × {h}"));
        use image::ImageDecoder;
        if let Ok(reader) = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
            if let Ok(decoder) = reader.into_decoder() {
                color = Some(color_label(decoder.color_type()));
            }
        }
    }

    // Code signature (apps / binaries). Cheap-ish; only run for plausible items.
    let signed = code_signature(path, is_dir);

    FileInfo {
        kind: kind_label(path.file_name().and_then(|n| n.to_str()).unwrap_or(""), is_dir),
        size,
        created,
        modified,
        accessed,
        dimensions,
        color,
        signed,
    }
}

fn color_label(c: image::ColorType) -> String {
    use image::ColorType::*;
    match c {
        L8 | L16 => "Grayscale",
        La8 | La16 => "Grayscale + Alpha",
        Rgb8 | Rgb16 | Rgb32F => "RGB",
        Rgba8 | Rgba16 | Rgba32F => "RGB + Alpha",
        _ => "Other",
    }
    .to_string()
}

/// Returns a short code-signature status for apps/executables, else `None`.
fn code_signature(path: &Path, is_dir: bool) -> Option<String> {
    let is_app = path.extension().and_then(|e| e.to_str()) == Some("app");
    if !is_app && is_dir {
        return None;
    }
    let out = Command::new("codesign")
        .args(["-dv", "--verbose=2"])
        .arg(path)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return is_app.then(|| "Not signed".to_string());
    }
    let authority = text
        .lines()
        .find_map(|l| l.strip_prefix("Authority="))
        .map(|a| a.to_string());
    Some(authority.unwrap_or_else(|| "Signed".to_string()))
}

/// Format a modification time as a local date/time, or "--" if unknown.
fn format_date(modified: Option<SystemTime>) -> String {
    match modified {
        Some(time) => {
            let dt: DateTime<Local> = time.into();
            dt.format("%b %e, %Y %l:%M %p").to_string()
        }
        None => "--".to_string(),
    }
}

/// Human-readable size; directories show "--".
fn format_size(is_dir: bool, size: u64) -> String {
    if is_dir {
        return "--".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A cheap listing plus the folder signature taken just before it was read.
type Listing = (Option<DirSig>, Vec<Entry>);

/// How long navigating to a folder waits on the UI thread for its cheap
/// listing before painting an empty list and letting it arrive async. Local
/// folders list well inside this (no empty flash); a slow or dead network
/// mount can never stall a frame for longer.
const FAST_LOAD_BUDGET: Duration = Duration::from_millis(12);

/// Most entries a single listing will hold. A folder past this (millions of
/// files dumped by some tool) is cut off rather than allowed to eat memory and
/// stall the stat pass for minutes.
const LISTING_CAP: usize = 500_000;

/// Read a directory's entries with full metadata (one `stat` per entry), sorted
/// directories-first then by natural name. This is the slow path; the UI shows
/// `read_entries_fast` first and swaps this in from the background. The names
/// come from one readdir; the stats then run in parallel on the rayon pool —
/// they dominate on big folders, and on network mounts overlapping them hides
/// the per-request round trip.
/// Mirror of `Prefs::show_hidden` that the background listing threads read.
static SHOW_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether a listing should include `name` (dotfiles only when shown).
fn listed_name(name: &std::ffi::OsStr) -> bool {
    SHOW_HIDDEN.load(Ordering::Relaxed) || name.as_encoded_bytes().first() != Some(&b'.')
}

/// Whether the folder `path` is a package: an app, a `.bundle`, a Pages
/// document… anything macOS shows as one file. Packages practically always
/// carry an extension, so folders without one skip the system call.
fn is_package(path: &Path) -> bool {
    use objc2_foundation::{NSNumber, NSURLIsPackageKey};
    if path.extension().is_none() {
        return false;
    }
    // A symlink (e.g. /Applications/Safari.app -> the Safari cryptex) isn't a
    // package itself, so ask about the folder it points to.
    let resolved;
    let path = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        resolved.as_path()
    } else {
        path
    };
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let mut value = None;
        // SAFETY: NSURLIsPackageKey's value is an NSNumber, checked by the downcast.
        let read = unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsPackageKey) };
        read.is_ok() && value.and_then(|v| v.downcast::<NSNumber>().ok()).is_some_and(|n| n.boolValue())
    })
}

/// Most files a flat view lists; deeper trees are cut off (and say so).
const FLAT_CAP: usize = 20_000;

/// Flat view: every file below `dir`, named by its path relative to `dir`,
/// up to `cap` files. Hidden folders (unless shown) and app bundles aren't
/// descended into. Returns the entries and whether the cap cut the list short.
fn read_entries_flat(dir: &Path, cap: usize) -> (Vec<Entry>, bool) {
    let mut entries = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for (path, md) in listed_items(&folder) {
            if md.is_dir() {
                pending.extend(flat_view_descends_into(&path).then_some(path));
                continue;
            }
            if entries.len() == cap {
                return (entries, true);
            }
            entries.push(flat_entry(dir, &path, &md));
        }
    }
    sort_default(&mut entries);
    (entries, false)
}

/// The listed children of `folder` with their metadata; unreadable ones are skipped.
fn listed_items(folder: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|item| listed_name(&item.file_name()))
        .filter_map(|item| {
            let path = item.path();
            fs::metadata(&path).ok().map(|md| (path, md))
        })
}

/// Packages (apps, .rtfd, …) are files to the user, so flat view doesn't list
/// their insides.
fn flat_view_descends_into(folder: &Path) -> bool {
    !is_package(folder)
}

/// A flat-view row for `path`, named by its path below `root`.
fn flat_entry(root: &Path, path: &Path, md: &fs::Metadata) -> Entry {
    Entry {
        name: path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned(),
        is_dir: false,
        size: md.len(),
        modified: md.modified().ok(),
        created: md.created().ok(),
        loaded: true,
        package: false,
    }
}

fn read_entries(dir: &Path) -> Vec<Entry> {
    let names: Vec<OsString> = match fs::read_dir(dir) {
        Ok(rd) => rd.flatten().map(|e| e.file_name()).filter(|n| listed_name(n)).take(LISTING_CAP).collect(),
        Err(_) => Vec::new(),
    };
    let mut entries: Vec<Entry> = names
        .par_iter()
        .with_min_len(64)
        .map(|n| {
            // One stat, following symlinks: gives is_dir, size, and mtime.
            let md = fs::metadata(dir.join(n)).ok();
            let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
            let package = is_dir && is_package(&dir.join(n));
            Entry {
                name: n.to_string_lossy().into_owned(),
                is_dir: is_dir && !package,
                package,
                size: md.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: md.as_ref().and_then(|m| m.modified().ok()),
                created: md.as_ref().and_then(|m| m.created().ok()),
                loaded: true,
            }
        })
        .collect();
    sort_default(&mut entries);
    entries
}

/// Read a directory's entries cheaply — names + folder/file from the readdir
/// `d_type`, with **no** per-file `stat` (only symlinks are resolved). This is
/// near-instant even for very large folders; size/dates fill in later.
fn read_entries_fast(dir: &Path) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    if let Ok(read_dir) = fs::read_dir(dir) {
        for entry in read_dir.flatten().filter(|e| listed_name(&e.file_name())).take(LISTING_CAP) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_dir() => true,
                // Resolving a symlink needs a stat, but symlinks are rare.
                Ok(t) if t.is_symlink() => entry.path().is_dir(),
                _ => false,
            };
            let package = is_dir && is_package(&entry.path());
            entries.push(Entry {
                name,
                is_dir: is_dir && !package,
                size: 0,
                modified: None,
                created: None,
                loaded: false,
                package,
            });
        }
    }
    sort_default(&mut entries);
    entries
}

/// Finder-style "natural" comparison of two already case-folded names: runs of
/// digits compare by numeric value ("file2" < "file10"); leading zeros only
/// break a tie when the names are otherwise equal ("a01" < "a1", yet
/// "a1b" < "a01c"); everything else compares bytewise (i.e. by code point,
/// since the input is UTF-8 — accents aren't folded, so "é" sorts after "z").
fn natural_compare(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut i, mut j) = (0, 0);
    let mut zeros_tie = Ordering::Equal;
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (na, ea) = take_number(a, i);
            let (nb, eb) = take_number(b, j);
            // Fewer significant digits = smaller number; equal lengths compare
            // digit by digit.
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            if zeros_tie == Ordering::Equal {
                zeros_tie = a[i..ea].cmp(&b[j..eb]);
            }
            i = ea;
            j = eb;
        } else {
            if a[i] != b[j] {
                return a[i].cmp(&b[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then(zeros_tie)
}

/// The digit run starting at `start`: (its significant digits — leading zeros
/// stripped — and the index just past the run).
fn take_number(bytes: &[u8], start: usize) -> (&[u8], usize) {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let mut sig = start;
    while sig < end && bytes[sig] == b'0' {
        sig += 1;
    }
    (&bytes[sig..end], end)
}

/// Precomputed name sort key: case-folded once (so a sort doesn't re-lowercase
/// on every comparison), ordered naturally, then by the raw name so names that
/// fold the same ("Readme" / "README") still get one deterministic order.
#[derive(PartialEq, Eq)]
struct NatKey {
    folded: String,
    raw: String,
}

impl NatKey {
    fn new(name: &str) -> Self {
        let folded = if name.is_ascii() { name.to_ascii_lowercase() } else { name.to_lowercase() };
        NatKey { folded, raw: name.to_string() }
    }
}

impl Ord for NatKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        natural_compare(self.folded.as_bytes(), other.folded.as_bytes()).then_with(|| self.raw.cmp(&other.raw))
    }
}

impl PartialOrd for NatKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The default ordering (folders first, then natural name). Uses
/// `sort_by_cached_key` so each key is built once, not on every compare.
fn sort_default(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, NatKey::new(&e.name)));
}

thread_local! {
    /// Cache of directory listings for Column view, so it isn't re-read from
    /// disk on every frame: dir → (listing, stale). A stale listing is still
    /// shown while a background read refreshes it (no empty-column flash).
    static COL_ENTRIES: RefCell<HashMap<PathBuf, (Vec<Entry>, bool)>> = RefCell::new(HashMap::new());
    /// Folders with a background column read in flight (one read per folder).
    static COL_PENDING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    /// In-flight folders that changed again mid-read: their result is stored
    /// still-stale so the next frame reads once more.
    static COL_REDIRTY: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
}

/// How many folder listings Column view keeps cached.
const COL_CACHE_CAP: usize = 64;

/// Directory listing for a column (cached; default sort). Never touches the
/// disk on the calling (UI) thread: a miss, or a listing marked stale by a
/// refresh or the watcher, kicks off one background read for that folder and
/// repaints when it lands. Meanwhile the old listing (or an empty column) shows.
fn column_entries(dir: &Path, cx: &Context<Shuffle>) -> Vec<Entry> {
    let (hit, stale) = COL_ENTRIES.with(|c| match c.borrow().get(dir) {
        Some((v, stale)) => (Some(v.clone()), *stale),
        None => (None, true),
    });
    if stale && COL_PENDING.with(|p| p.borrow_mut().insert(dir.to_path_buf())) {
        let dir = dir.to_path_buf();
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            // Columns only show name + icon, so the cheap (no-stat) read is enough.
            let v = cx.background_spawn(async move { read_entries_fast(&d) }).await;
            COL_PENDING.with(|p| p.borrow_mut().remove(&dir));
            let opened = dir.clone();
            let stale = COL_REDIRTY.with(|r| r.borrow_mut().remove(&dir));
            store_column_listing(dir, v, stale);
            let _ = this.update(cx, |this, cx| {
                this.note_folder_opened(&opened, cx);
                cx.notify();
            });
        })
        .detach();
    }
    hit.unwrap_or_default()
}

fn store_column_listing(dir: PathBuf, v: Vec<Entry>, stale: bool) {
    COL_ENTRIES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= COL_CACHE_CAP && !c.contains_key(&dir) {
            // Shed stale listings first; if that's not enough, start over.
            c.retain(|_, (_, s)| !*s);
            if c.len() >= COL_CACHE_CAP {
                c.clear();
            }
        }
        c.insert(dir, (v, stale));
    });
}

/// Mark every cached column listing stale: each is re-read in the background
/// the next time it's shown, and keeps showing until then.
fn clear_column_cache() {
    COL_ENTRIES.with(|c| {
        for (_, s) in c.borrow_mut().values_mut() {
            *s = true;
        }
    });
    COL_PENDING.with(|p| COL_REDIRTY.with(|r| r.borrow_mut().extend(p.borrow().iter().cloned())));
}

/// Mark one folder's cached column listing stale so the next frame re-reads it.
fn forget_column_listing(dir: &Path) {
    COL_ENTRIES.with(|c| {
        if let Some((_, s)) = c.borrow_mut().get_mut(dir) {
            *s = true;
        }
    });
    if COL_PENDING.with(|p| p.borrow().contains(dir)) {
        COL_REDIRTY.with(|r| r.borrow_mut().insert(dir.to_path_buf()));
    }
}

/// What the folder watcher compares to spot outside changes. The folder's
/// mtime covers local disks (any create/delete/rename bumps it); cloud stores
/// (Dropbox, OneDrive, iCloud…) add files without touching it, so for those a
/// hash of the entry names is folded in too. `None` if the folder can't be
/// stat'd (gone, or no permission).
#[derive(Clone, Copy, PartialEq)]
struct DirSig {
    mtime: Option<SystemTime>,
    names: u64,
}

fn dir_sig(dir: &Path) -> Option<DirSig> {
    use std::hash::{Hash, Hasher};
    let mtime = fs::metadata(dir).ok()?.modified().ok();
    let mut names = 0u64;
    if cloud_kind(dir).is_some() {
        if let Ok(rd) = fs::read_dir(dir) {
            // Order-independent: sum of per-name hashes, plus the count.
            for e in rd.flatten() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                e.file_name().hash(&mut h);
                names = names.wrapping_add(h.finish()).wrapping_add(1);
            }
        }
    }
    Some(DirSig { mtime, names })
}

/// How long the folder watcher gathers FSEvents before handing them over as
/// one batch: a big copy or an unzip produces thousands of events, but the UI
/// should re-list each affected folder once.
const WATCH_COALESCE: Duration = Duration::from_millis(100);

/// One coalesced batch of filesystem changes for the UI.
#[derive(Default, Debug)]
struct FsBatch {
    /// Watched folders (as the panes name them) whose contents changed.
    dirs: HashSet<PathBuf>,
    /// The changed paths themselves, for cache invalidation.
    paths: Vec<PathBuf>,
}

enum WatchMsg {
    /// Replace the watched set with these folders.
    Set(Vec<PathBuf>),
    Event(notify::Result<notify::Event>),
}

/// Live folder watching through FSEvents (the `notify` crate), so a new
/// download, an in-place write that grows a file, or a delete from another app
/// shows up within ~100 ms. Each shown folder is watched non-recursively; a
/// dedicated thread owns the watcher (re-targeting restarts the FSEvents
/// stream — kept off the UI thread), coalesces events, and sends batches over
/// a channel that an async task on the main thread drains.
///
/// Network mounts aren't watched (FSEvents only sees changes made from this
/// Mac); they, cloud folders, and anything that failed to watch stay on the
/// 1 s signature poller. `covered` is the set the poller can skip.
struct FolderWatcher {
    tx: std::sync::mpsc::Sender<WatchMsg>,
    covered: Arc<Mutex<HashSet<PathBuf>>>,
}

impl FolderWatcher {
    fn spawn(out: futures::channel::mpsc::UnboundedSender<FsBatch>) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let events = tx.clone();
        let watcher = notify::recommended_watcher(move |res| {
            let _ = events.send(WatchMsg::Event(res));
        })
        .ok()?;
        let covered: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        let cov = covered.clone();
        std::thread::Builder::new()
            .name("folder-watch".into())
            .spawn(move || watch_loop(watcher, rx, out, cov))
            .ok()?;
        Some(FolderWatcher { tx, covered })
    }

    fn set(&self, dirs: Vec<PathBuf>) {
        let _ = self.tx.send(WatchMsg::Set(dirs));
    }
}

/// The watcher thread: apply re-targets, fold events into batches, and flush
/// each batch [`WATCH_COALESCE`] after its first event.
fn watch_loop(
    mut watcher: notify::RecommendedWatcher,
    rx: std::sync::mpsc::Receiver<WatchMsg>,
    out: futures::channel::mpsc::UnboundedSender<FsBatch>,
    covered: Arc<Mutex<HashSet<PathBuf>>>,
) {
    use std::sync::mpsc::RecvTimeoutError;
    // Shown folder → the canonical path it's watched under. FSEvents reports
    // real paths (`/tmp/x` arrives as `/private/tmp/x`), so events are matched
    // against the canonical side.
    let mut watched: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut batch: Option<(Instant, FsBatch)> = None;
    loop {
        // Flush first, so a constant event stream can't starve the deadline.
        if batch.as_ref().is_some_and(|(t0, _)| t0.elapsed() >= WATCH_COALESCE) {
            let (_, b) = batch.take().unwrap();
            if out.unbounded_send(b).is_err() {
                return; // UI is gone
            }
        }
        let msg = match &batch {
            Some((t0, _)) => match rx.recv_timeout(WATCH_COALESCE.saturating_sub(t0.elapsed())) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
        };
        match msg {
            WatchMsg::Set(dirs) => retarget_watches(&mut watcher, &mut watched, dirs, &covered),
            WatchMsg::Event(Ok(ev)) => {
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    continue;
                }
                for p in ev.paths {
                    // Finder's view-settings droppings aren't worth a re-list.
                    if p.file_name().is_some_and(|n| n == ".DS_Store") {
                        continue;
                    }
                    let parent = p.parent();
                    let hits: Vec<PathBuf> = watched
                        .iter()
                        .filter(|(_, canon)| Some(canon.as_path()) == parent || **canon == p)
                        .map(|(shown, _)| shown.clone())
                        .collect();
                    if hits.is_empty() {
                        continue;
                    }
                    let (_, b) = batch.get_or_insert_with(|| (Instant::now(), FsBatch::default()));
                    b.dirs.extend(hits);
                    b.paths.push(p);
                }
            }
            WatchMsg::Event(Err(_)) => {}
        }
    }
}

/// Point the watcher at exactly `dirs` (one FSEvents stream restart, and only
/// if something changed).
fn retarget_watches(
    watcher: &mut notify::RecommendedWatcher,
    watched: &mut HashMap<PathBuf, PathBuf>,
    dirs: Vec<PathBuf>,
    covered: &Mutex<HashSet<PathBuf>>,
) {
    use notify::Watcher;
    let want: HashSet<PathBuf> = dirs.into_iter().collect();
    let gone: Vec<PathBuf> = watched.keys().filter(|d| !want.contains(*d)).cloned().collect();
    let new: Vec<PathBuf> = want.iter().filter(|d| !watched.contains_key(*d)).cloned().collect();
    if gone.is_empty() && new.is_empty() {
        return;
    }
    let mut cov = covered.lock().unwrap();
    let mut paths = watcher.paths_mut();
    for d in gone {
        cov.remove(&d);
        if let Some(canon) = watched.remove(&d) {
            // Two panes can show one folder under different spellings.
            if !watched.values().any(|c| *c == canon) {
                let _ = paths.remove(&canon);
            }
        }
    }
    for d in new {
        if is_network_path(&d) {
            continue;
        }
        let Ok(canon) = d.canonicalize() else { continue };
        let already = watched.values().any(|c| *c == canon);
        if already || paths.add(&canon, notify::RecursiveMode::NonRecursive).is_ok() {
            // Cloud folders also keep polling: providers can add files
            // without any event we'd see.
            if cloud_kind(&d).is_none() {
                cov.insert(d.clone());
            }
            watched.insert(d, canon);
        }
    }
    // Errors only when nothing is left to watch.
    let _ = paths.commit();
}

/// Whether `dir` lives on a network mount (SMB/AFP/NFS/WebDAV…). Only
/// `/Volumes`, `/Network` and `/net` can hold one, so other paths skip the
/// `statfs`; a mount we can't `statfs` is treated as network (i.e. polled).
fn is_network_path(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if !["/Volumes/", "/Network/", "/net/"].iter().any(|r| dir.starts_with(r)) {
        return false;
    }
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return true;
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return true;
    }
    st.f_flags & libc::MNT_LOCAL as u32 == 0
}

/// Sort a directory listing in place by the given criterion/direction. Keys
/// are built once per item (`sort_by_cached_key`), which matters for large
/// folders. Every criterion tie-breaks on the natural name — always A→Z, even
/// when the primary order is descending — so items with equal dates/sizes/kinds
/// keep one stable order across reloads instead of following readdir order.
fn sort_entries(entries: &mut [Entry], key: SortKey, asc: bool) {
    use std::cmp::Reverse;
    fn by<K: Ord>(entries: &mut [Entry], asc: bool, primary: impl Fn(&Entry) -> K) {
        if asc {
            entries.sort_by_cached_key(|e| (primary(e), NatKey::new(&e.name)));
        } else {
            entries.sort_by_cached_key(|e| (Reverse(primary(e)), NatKey::new(&e.name)));
        }
    }
    match key {
        SortKey::None => sort_default(entries),
        SortKey::Name if asc => entries.sort_by_cached_key(|e| NatKey::new(&e.name)),
        SortKey::Name => entries.sort_by_cached_key(|e| Reverse(NatKey::new(&e.name))),
        SortKey::Kind => by(entries, asc, |e| kind_label(&e.name, e.is_dir).to_lowercase()),
        SortKey::Modified => by(entries, asc, |e| e.modified),
        SortKey::Created => by(entries, asc, |e| e.created),
        SortKey::Size => by(entries, asc, |e| e.size),
        SortKey::Folder => by(entries, asc, |e| NatKey::new(entry_folder(&e.name))),
    }
}

/// List entries for search hits, each named by its path below `/`, with size
/// and dates read now. Hits that no longer exist (a stale index) are dropped.
fn search_result_entries(hits: &[(PathBuf, bool)]) -> Vec<Entry> {
    hits.iter()
        .filter_map(|(path, is_dir)| {
            let name = path.strip_prefix("/").ok()?.to_string_lossy().into_owned();
            let md = fs::metadata(path).ok()?;
            Some(Entry {
                name,
                is_dir: *is_dir,
                size: md.len(),
                modified: md.modified().ok(),
                created: md.created().ok(),
                loaded: true,
                package: *is_dir && is_package(path),
            })
        })
        .collect()
}

/// The folder part of an entry name that is a relative path ("a/b/c.txt" →
/// "a/b"; "" for a plain name).
fn entry_folder(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The file-name part of an entry name that is a relative path.
fn entry_file_name(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(_, file)| file)
}

/// Sort entries whose names are relative paths by their file name (then path).
fn sort_by_file_name(entries: &mut [Entry], asc: bool) {
    use std::cmp::Reverse;
    if asc {
        entries.sort_by_cached_key(|e| (NatKey::new(entry_file_name(&e.name)), NatKey::new(&e.name)));
    } else {
        entries.sort_by_cached_key(|e| Reverse((NatKey::new(entry_file_name(&e.name)), NatKey::new(&e.name))));
    }
}

/// Where a tab's selection anchor should land after its folder is re-listed.
#[derive(Debug, PartialEq)]
enum AnchorFallback {
    /// Still there (or not something we can place): leave it alone.
    Keep,
    /// It vanished: move to this index of the *previous* listing.
    Move(usize),
    /// It vanished and nothing near it survived.
    Clear,
}

/// Pick the anchor's fate after a reload (pure, so it's testable). `old` is the
/// previous listing in display order and `exists` says whether a name is in the
/// new one. A vanished anchor falls back to the nearest surviving row *before*
/// it — so deleting with the keyboard walks up the list — else the nearest one
/// after it.
fn fallback_anchor(old: &[String], anchor: &str, exists: impl Fn(&str) -> bool) -> AnchorFallback {
    if exists(anchor) {
        return AnchorFallback::Keep;
    }
    let Some(at) = old.iter().position(|n| n == anchor) else {
        return AnchorFallback::Keep;
    };
    let before = (0..at).rev().find(|&i| exists(&old[i]));
    match before.or_else(|| (at + 1..old.len()).find(|&i| exists(&old[i]))) {
        Some(i) => AnchorFallback::Move(i),
        None => AnchorFallback::Clear,
    }
}

/// Palette row text with matched characters (byte `ranges`) drawn bold in the
/// accent color. Plain text when nothing matched.
fn highlighted_text(text: &str, ranges: &[std::ops::Range<usize>], accent: u32) -> AnyElement {
    let valid = |r: &&std::ops::Range<usize>| {
        r.start < r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)
    };
    if !ranges.iter().any(|r| valid(&r)) {
        return text.to_string().into_any_element();
    }
    let style = gpui::HighlightStyle {
        color: Some(rgb(accent).into()),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    gpui::StyledText::new(text.to_string())
        .with_highlights(ranges.iter().filter(valid).map(|r| (r.clone(), style)))
        .into_any_element()
}

/// A short, human label for a path (last component; "/" → "Macintosh HD").
fn path_label(p: &Path) -> String {
    if p == Path::new("/") {
        return "Macintosh HD".to_string();
    }
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Run a helper command to its end; false if it couldn't start or failed.
fn ran_ok(cmd: &mut Command) -> bool {
    cmd.status().is_ok_and(|s| s.success())
}

/// The notice when `verb` (plus `rest`) didn't work on `paths`: "Couldn't move
/// “a.txt” to the Trash".
fn failed_notice(verb: &str, paths: &[PathBuf], rest: &str) -> String {
    let what = match paths {
        [one] => format!("\u{201c}{}\u{201d}", path_label(one)),
        many => items_label(many.len()),
    };
    format!("Couldn\u{2019}t {verb} {what}{rest}")
}

/// The notice when a new folder or file (`what`) can't be created in `dir`.
fn create_failed_notice(what: &str, dir: &Path, err: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let reason = match err.kind() {
        ErrorKind::ReadOnlyFilesystem if dir == Path::new("/") => {
            "macOS keeps the top level of the system disk read-only.".to_string()
        }
        ErrorKind::ReadOnlyFilesystem => "the disk is read-only.".to_string(),
        ErrorKind::PermissionDenied => "you don\u{2019}t have permission to write there.".to_string(),
        _ => format!("{err}."),
    };
    format!("Couldn\u{2019}t create a {what} in \u{201c}{}\u{201d}: {reason}", path_label(dir))
}

// ----- persisted state -------------------------------------------------------

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library/Application Support/Shuffle"))
}

fn config_file(name: &str) -> Option<PathBuf> {
    Some(config_dir()?.join(name))
}

/// The directory to open on launch: the last-visited one if still valid,
/// otherwise the home directory.
fn load_last_dir() -> PathBuf {
    if let Some(path) = config_file("last_dir.txt") {
        if let Ok(saved) = fs::read_to_string(&path) {
            let dir = PathBuf::from(saved.trim());
            if dir.is_dir() {
                return dir;
            }
        }
    }
    home_dir()
}

fn save_last_dir(dir: &Path) {
    if let Some(path) = config_file("last_dir.txt") {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, dir.to_string_lossy().as_bytes());
    }
}

/// Read a newline-separated list of paths, keeping only ones that still exist.
fn read_path_list(name: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(file) = config_file(name) {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let path = PathBuf::from(line);
                // Keep files too (bookmarks can be files); drop only stale paths.
                if path.exists() {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Read a newline-separated list of arbitrary strings (e.g. server URLs).
fn read_string_list(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(file) = config_file(name) {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if !line.is_empty() {
                    out.push(line.to_string());
                }
            }
        }
    }
    out
}

fn write_string_list(name: &str, items: &[String]) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, items.join("\n"));
    }
}

/// Read a single-line config value (trimmed), or `None` if absent/empty.
fn config_string(name: &str) -> Option<String> {
    let file = config_file(name)?;
    let s = fs::read_to_string(&file).ok()?;
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Write a single-line config value.
fn write_config_string(name: &str, value: &str) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, value.as_bytes());
    }
}

/// Load sidebar groups from `groups.txt`. A `[name]` line starts a group; the
/// lines after it are member paths, until the next `[name]`.
fn load_groups() -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    if let Some(file) = config_file("groups.txt") {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    groups.push(Group { name: name.to_string(), paths: Vec::new() });
                } else if let Some(g) = groups.last_mut() {
                    g.paths.push(PathBuf::from(line));
                }
            }
        }
    }
    groups
}

/// Persist sidebar groups to `groups.txt`.
fn save_groups(groups: &[Group]) {
    if let Some(file) = config_file("groups.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut body = String::new();
        for g in groups {
            body.push('[');
            body.push_str(&g.name);
            body.push_str("]\n");
            for p in &g.paths {
                body.push_str(&p.to_string_lossy());
                body.push('\n');
            }
        }
        let _ = fs::write(&file, body);
    }
}

fn load_saved_searches() -> Vec<SavedSearch> {
    config_file("saved_searches.txt")
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|s| parse_saved_searches(&s))
        .unwrap_or_default()
}

fn save_saved_searches(searches: &[SavedSearch]) {
    if let Some(file) = config_file("saved_searches.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, format_saved_searches(searches));
    }
}

/// A saved search ("smart folder"): a folder and a filter query.
#[derive(Clone, PartialEq, Debug)]
struct SavedSearch {
    dir: PathBuf,
    query: String,
}

impl SavedSearch {
    fn label(&self) -> String {
        format!("\u{201c}{}\u{201d} in {}", self.query, path_label(&self.dir))
    }
}

/// saved_searches.txt: one search per line, "folder<TAB>query" (the query
/// comes last so it may contain anything).
fn format_saved_searches(searches: &[SavedSearch]) -> String {
    searches.iter().map(|s| format!("{}\t{}\n", s.dir.to_string_lossy(), s.query)).collect()
}

fn parse_saved_searches(text: &str) -> Vec<SavedSearch> {
    text.lines()
        .filter_map(|line| {
            let (dir, query) = line.split_once('\t')?;
            (!query.is_empty()).then(|| SavedSearch { dir: PathBuf::from(dir), query: query.to_string() })
        })
        .collect()
}

fn write_path_list(name: &str, paths: &[PathBuf]) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let _ = fs::write(&file, body.join("\n"));
    }
}

/// Persist the menu style.
fn save_menu_style(m: &MenuStyle) {
    if let Some(file) = config_file("menu.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "bg={:06x}\ntext={:06x}\nopacity={}\nfont_px={}\ncustom={}\n",
            m.bg, m.text, m.opacity, m.font_px, m.custom
        );
        let _ = fs::write(&file, body);
    }
}

/// Load the saved menu style, falling back to defaults for missing fields.
fn load_menu_style() -> MenuStyle {
    let mut m = MenuStyle::default();
    if let Some(file) = config_file("menu.txt") {
        if let Ok(s) = fs::read_to_string(&file) {
            for line in s.lines() {
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "bg" => {
                        if let Ok(c) = u32::from_str_radix(v, 16) {
                            m.bg = c;
                        }
                    }
                    "text" => {
                        if let Ok(c) = u32::from_str_radix(v, 16) {
                            m.text = c;
                        }
                    }
                    "opacity" => {
                        if let Ok(n) = v.parse::<u8>() {
                            m.opacity = n.min(100);
                        }
                    }
                    "font_px" => {
                        if let Ok(n) = v.parse::<f32>() {
                            m.font_px = n.clamp(9.0, 24.0);
                        }
                    }
                    "custom" => m.custom = v == "true",
                    _ => {}
                }
            }
        }
    }
    m
}

/// Persist feature prefs as `key=bool` lines.
fn save_prefs(p: &Prefs) {
    if let Some(file) = config_file("prefs.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "terminal={}\nterm_history={}\npreview={}\npreview_pages={}\ninfo={}\nshow_parent={}\nsidebar_collapsed={}\nrecent_limit={}\npalette_history={}\ngroups_enabled={}\nshow_filter_button={}\nshow_fps={}\nscript_actions={}\nssh_use_system={}\nssh_configured={}\nssh_config_hosts={}\nssh_native={}\nwaterfall={}\npalette_opacity={}\nshow_hidden={}\nsettings_in_tab={}\ndouble_click_folders={}\nenter_opens={}\ngroup_by_kind={}\nexplorer_tree={}\nwindow_remember={}\nwindow_w={}\nwindow_h={}\nui_scale={}\n",
            p.terminal, p.term_history, p.preview, p.preview_pages, p.info, p.show_parent, p.sidebar_collapsed, p.recent_limit, p.palette_history, p.groups_enabled, p.show_filter_button, p.show_fps, p.script_actions, p.ssh_use_system, p.ssh_configured, p.ssh_config_hosts, p.ssh_native, p.waterfall, p.palette_opacity, p.show_hidden, p.settings_in_tab, p.double_click_folders, p.enter_opens, p.group_by_kind, p.explorer_tree, p.window_remember, p.window_w, p.window_h, p.ui_scale
        );
        let _ = fs::write(&file, body);
    }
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

/// Persist the active icon-pack folder (empty = none).
fn save_icon_pack(p: &Option<PathBuf>) {
    if let Some(file) = config_file("icon_pack.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = p.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let _ = fs::write(&file, body);
    }
}

/// Persist the app-icon background choice.
fn save_icon_bg(bg: &IconBg) {
    if let Some(file) = config_file("app_icon.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = match bg {
            IconBg::Default => String::new(),
            IconBg::Color(c) => format!("color={c:06x}"),
            IconBg::Image(p) => format!("image={}", p.to_string_lossy()),
        };
        let _ = fs::write(&file, body);
    }
}

/// Load the saved app-icon background choice.
fn load_icon_bg() -> IconBg {
    let Some(file) = config_file("app_icon.txt") else {
        return IconBg::Default;
    };
    let Ok(s) = fs::read_to_string(&file) else {
        return IconBg::Default;
    };
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("color=") {
        if let Ok(c) = u32::from_str_radix(hex.trim(), 16) {
            return IconBg::Color(c);
        }
    } else if let Some(path) = s.strip_prefix("image=") {
        let p = PathBuf::from(path.trim());
        if p.is_file() {
            return IconBg::Image(p);
        }
    }
    IconBg::Default
}

/// Copy an uploaded background image into the config dir so it persists, and
/// return the stored path.
fn store_icon_bg_image(src: &Path) -> Option<PathBuf> {
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let dest = config_file(&format!("app_icon_bg.{ext}"))?;
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::copy(src, &dest).ok()?;
    Some(dest)
}

/// Load the saved icon-pack folder, if it still exists.
fn load_icon_pack() -> Option<PathBuf> {
    let file = config_file("icon_pack.txt")?;
    let s = fs::read_to_string(&file).ok()?;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let p = PathBuf::from(s);
    p.is_dir().then_some(p)
}

/// Load the keymap, starting from defaults and applying saved overrides.
/// First line of keymap.txt since v2. Files without it come from before
/// most actions had defaults: there an empty value just meant "unbound by
/// default", so it's ignored rather than unbinding the new default.
const KEYMAP_VERSION_LINE: &str = "#v2";

fn load_keymap() -> Keymap {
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

/// Load feature prefs, defaulting everything to off.
fn load_prefs() -> Prefs {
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
                    "term_history" => p.term_history = on,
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

fn main() {
    // Hidden benchmark mode: `shuffle --index-bench <query>` builds the ~/ index
    // and runs a search, printing timings and the top hits, then exits.
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--index-bench" {
        let t0 = std::time::Instant::now();
        let index = FileIndex::build(home_dir(), folder_access());
        eprintln!(
            "index: {} entries built in {} ms",
            index.entries.len(),
            t0.elapsed().as_millis()
        );
        let t1 = std::time::Instant::now();
        let hits = index.search(&args[2], 10, &VisitLog::load().frecency(&home_dir()));
        eprintln!(
            "search {:?}: {} hits in {} µs{}",
            args[2],
            hits.len(),
            t1.elapsed().as_micros(),
            if index.partial { " (partial index)" } else { "" }
        );
        for hit in hits {
            eprintln!(
                "  {} {:<28} {}",
                if hit.is_dir { "DIR " } else { "file" },
                hit.name,
                hit.path.display()
            );
        }
        return;
    }
    // Hidden check: `shuffle --pdf-bench <file> [page]` renders one PDF page
    // through the inspector-pager pipeline and prints the result, then exits.
    if args.len() >= 3 && args[1] == "--pdf-bench" {
        let path = PathBuf::from(&args[2]);
        let page: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
        let t0 = std::time::Instant::now();
        match render_pdf_page(&path, page) {
            Some((_, count)) => eprintln!(
                "ok: rendered page {} of {} in {} ms",
                page + 1,
                count,
                t0.elapsed().as_millis()
            ),
            None => eprintln!("failed to render {}", path.display()),
        }
        return;
    }

    // Scaffold + discover script actions, and test matching/execution.
    // Parse a canned sftp `ls -l` block (arg 2 = file), or live-list a server.
    if args.len() >= 2 && args[1] == "--sftp-parse-test" {
        let sample = "drwxr-xr-x    5 1000     1000         4096 Jul 30 10:00 my folder\n\
                      -rw-r--r--    1 1000     1000       123456 Jul 29 09:00 report.pdf\n\
                      lrwxrwxrwx    1 1000     1000           11 Jan  1  2025 link -> target.txt\n\
                      drwxr-xr-x    2 1000     1000         4096 Jul 30 10:00 .\n\
                      drwxr-xr-x    9 1000     1000         4096 Jul 30 10:00 ..\n\
                      sftp> ls -la /home/user";
        for e in parse_sftp_ls(sample, Local::now()).0 {
            eprintln!("  {:<14} dir={} size={}", e.name, e.is_dir, e.size);
        }
        return;
    }
    if args.len() >= 3 && args[1] == "--sftp-list" {
        // --sftp-list <[user@]host[:port]> [path] [password]
        let raw = args[2].clone();
        let (user, hostport) = raw.split_once('@').map_or(("", raw.as_str()), |(u, h)| (u, h));
        let (host, port) = hostport
            .rsplit_once(':')
            .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
            .map(|(h, p)| (h.to_string(), p.parse().unwrap_or(0)))
            .unwrap_or((hostport.to_string(), 0));
        let password = args.get(4).cloned();
        // SHUFFLE_SFTP_KEY=<private key> connects with that key only.
        let key = std::env::var("SHUFFLE_SFTP_KEY").unwrap_or_default();
        let use_system = key.is_empty();
        let srv = SftpServer {
            name: host.clone(),
            host,
            user: user.to_string(),
            port,
            key,
            use_password: password.is_some(),
            auto_reopen: false,
        };
        if let Some(pw) = &password {
            keychain_set_password(&srv, pw);
            eprintln!("(password mode: stored in Keychain, using expect+ControlMaster)");
        }
        let path = args.get(3).cloned().unwrap_or_else(|| ".".into());
        match sftp_home(&srv, use_system) {
            Ok(h) => eprintln!("home: {h}"),
            Err(e) => eprintln!("home error: {e}"),
        }
        match sftp_list(&srv, &path, use_system) {
            Ok(es) => {
                eprintln!("{} entries:", es.len());
                for e in es.iter().take(20) {
                    eprintln!("  {:<30} dir={} size={} modified={:?}", e.name, e.is_dir, e.size, e.modified.map(|m| DateTime::<Local>::from(m).format("%Y-%m-%d %H:%M").to_string()));
                }
            }
            Err(e) => eprintln!("list error: {e}"),
        }
        return;
    }

    if args.len() >= 4 && args[1] == "--sftp-preview-test" {
        // --sftp-preview-test <[user@]host[:port]> <remote_path> [password]
        // Exercises the remote-preview pipeline headlessly: fetch → QuickLook.
        let raw = args[2].clone();
        let (user, hostport) = raw.split_once('@').map_or(("", raw.as_str()), |(u, h)| (u, h));
        let (host, port) = hostport
            .rsplit_once(':')
            .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
            .map(|(h, p)| (h.to_string(), p.parse().unwrap_or(0)))
            .unwrap_or((hostport.to_string(), 0));
        let password = args.get(4).cloned();
        let srv = SftpServer {
            name: host.clone(),
            host,
            user: user.to_string(),
            port,
            key: String::new(),
            use_password: password.is_some(),
            auto_reopen: false,
        };
        if let Some(pw) = &password {
            keychain_set_password(&srv, pw);
        }
        let remote = PathBuf::from(&args[3]);
        let local = remote_preview_temp(&remote);
        if let Some(parent) = local.parent() {
            let _ = fs::create_dir_all(parent);
        }
        eprintln!("fetching {} -> {}", remote.display(), local.display());
        match sftp_get(&srv, &remote.to_string_lossy(), &local, true) {
            Ok(_) => {
                let bytes = fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
                eprintln!("downloaded {bytes} bytes");
                match build_preview(&local) {
                    Some(img) => {
                        let sz = img.size(0);
                        eprintln!("build_preview OK: {}x{}", sz.width.0, sz.height.0);
                    }
                    None => eprintln!("build_preview FAILED"),
                }
                if is_pdf(&remote) {
                    match render_pdf_page(&local, 0) {
                        Some((img, count)) => {
                            let sz = img.size(0);
                            eprintln!("render_pdf_page OK: {}x{}, {count} page(s)", sz.width.0, sz.height.0);
                        }
                        None => eprintln!("render_pdf_page FAILED"),
                    }
                }
            }
            Err(e) => eprintln!("download error: {e}"),
        }
        return;
    }

    if args.len() >= 3 && args[1] == "--cloud-test" {
        use std::os::macos::fs::MetadataExt;
        let p = PathBuf::from(&args[2]);
        match fs::metadata(&p) {
            Ok(m) => {
                let flags = m.st_flags();
                eprintln!("st_flags = 0x{flags:08X}");
                eprintln!("SF_DATALESS set = {}", flags & SF_DATALESS != 0);
                eprintln!("is_dataless() = {}", is_dataless(&p));
                eprintln!("cloud_kind = {:?}", cloud_kind(&p).map(|k| match k {
                    CloudKind::ICloud => "iCloud",
                    CloudKind::Provider => "Provider",
                }));
            }
            Err(e) => eprintln!("stat error: {e}"),
        }
        return;
    }

    if args.len() >= 2 && args[1] == "--script-test" {
        let dir = ensure_scripts_dir();
        eprintln!("scripts dir: {:?}", dir);
        let acts = discover_script_actions();
        eprintln!("discovered {} action(s):", acts.len());
        for a in &acts {
            eprintln!(
                "  {:<20} types={:?}  applies(png={}, folder={})",
                a.name,
                a.types,
                script_action_applies(a, "photo.png", false),
                script_action_applies(a, "MyFolder", true),
            );
        }
        // Execute "Copy Path" (if present) on a sample path to confirm it runs.
        if let Some(cp) = acts.iter().find(|a| a.name == "Copy Path") {
            let out = Command::new(&cp.path)
                .arg("/tmp/shuffle-script-test.txt")
                .output();
            eprintln!("ran Copy Path -> exit {:?}", out.map(|o| o.status.code()));
        }
        return;
    }

    // Parse a filter query and print the operators + a few match checks.
    if args.len() >= 3 && args[1] == "--filter-test" {
        let fq = FilterQuery::parse(&args[2]);
        eprintln!("text={:?}", fq.text);
        eprintln!("kinds={}", fq.kinds.len());
        eprintln!("exts={:?}", fq.exts);
        eprintln!("size={}", fq.size.is_some());
        eprintln!("after={} before={}", fq.after.is_some(), fq.before.is_some());
        eprintln!("content={:?}", fq.content);
        // Match a few synthetic entries (name, is_dir, size, mtime=now).
        let now = Some(SystemTime::now());
        let cases: &[(&str, bool, u64)] = &[
            ("report.pdf", false, 2_000_000),
            ("photo.png", false, 500_000),
            ("notes.txt", false, 1_000),
            ("Projects", true, 0),
            ("archive.zip", false, 50_000_000),
        ];
        for (n, d, s) in cases {
            eprintln!("  {:>16}  match={}", n, fq.matches_entry(n, *d, *s, now));
        }
        return;
    }

    // Synthetic, disk-free validation of typo ranking.
    if args.len() >= 2 && args[1] == "--typo-test" {
        let root = PathBuf::from("/Users/guzma");
        let mk = |p: &str, is_dir: bool| IndexEntry::new(&root, PathBuf::from(p), is_dir);
        let index = FileIndex {
            root: root.clone(),
            partial: false,
            entries: vec![
                mk("/Users/guzma/Documents", true),
                mk("/Users/guzma/Downloads", true),
                mk("/Users/guzma/Music", true),
                mk("/Users/guzma/go/pkg/mod/x/spec-example-documents", true),
                mk("/Users/guzma/Documents/foo/DocumentSummaryInformation", false),
                mk("/Users/guzma/Documents/report.docx", false),
            ],
        };
        for q in ["documents", "dcouments", "documnets", "dwnloads", "musc"] {
            let hits = index.search(q, 3, &Frecency::default());
            eprintln!(
                "{:?} -> {:?}",
                q,
                hits.iter().map(|h| h.name.clone()).collect::<Vec<_>>()
            );
        }
        return;
    }

    // Hidden timing bench: `shuffle --dir-bench <path>` reports how long each
    // load phase takes for a real folder.
    if args.len() >= 3 && args[1] == "--dir-bench" {
        let p = PathBuf::from(&args[2]);

        let t = std::time::Instant::now();
        let fast = read_entries_fast(&p);
        eprintln!(
            "read_entries_fast: {} entries in {} ms",
            fast.len(),
            t.elapsed().as_millis()
        );

        let t = std::time::Instant::now();
        let full = read_entries(&p);
        eprintln!(
            "read_entries (stat each): {} entries in {} ms",
            full.len(),
            t.elapsed().as_millis()
        );

        // Distinct file types (what prewarm actually builds).
        let mut types: HashSet<String> = HashSet::new();
        for e in &fast {
            if let Some(k) = icon_key(&p.join(&e.name)) {
                types.insert(k);
            }
        }
        eprintln!("distinct file types: {}", types.len());

        ensure_base_icons();
        // Separate iconForFile from TIFFRepresentation to see which is slow.
        for e in fast.iter().filter(|e| !e.is_dir).take(3) {
            let path = p.join(&e.name);
            let ps = path.to_str().unwrap();
            let ws = NSWorkspace::sharedWorkspace();
            let ns = NSString::from_str(ps);
            let t1 = std::time::Instant::now();
            let img = ws.iconForFile(&ns);
            let icon_ms = t1.elapsed().as_millis();
            let t2 = std::time::Instant::now();
            let _ = img.TIFFRepresentation();
            let tiff_ms = t2.elapsed().as_millis();
            eprintln!("{}: iconForFile {icon_ms} ms, TIFFRepresentation {tiff_ms} ms", e.name);
        }

        let t = std::time::Instant::now();
        let mut total_tiff = 0u128;
        let mut seen: HashSet<String> = HashSet::new();
        for e in &fast {
            if e.is_dir {
                continue;
            }
            let path = p.join(&e.name);
            if let Some(k) = icon_key(&path) {
                if !seen.insert(k) {
                    continue;
                }
                let t1 = std::time::Instant::now();
                let _ = icon_tiff(&path);
                total_tiff += t1.elapsed().as_millis();
            }
        }
        eprintln!(
            "all distinct icon TIFF fetches: {} types in {} ms (total wall {} ms)",
            seen.len(),
            total_tiff,
            t.elapsed().as_millis()
        );
        return;
    }

    let app = Application::new();
    // Folders handed to us by macOS (\`open .\` once Shuffle is the default
    // folder app, Open With, drops on the Dock icon). They can arrive before
    // the window exists, so they're queued and handled once the app runs.
    let (url_tx, url_rx) = futures::channel::mpsc::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.unbounded_send(urls);
    });
    // Re-open the window when the Dock icon is clicked after the last window was
    // closed (otherwise the app stays running with no way to show it).
    app.on_reopen(|cx: &mut App| {
        if cx.windows().is_empty() {
            open_main_window(cx);
            cx.activate(true);
        }
    });
    app.run(|cx: &mut App| {
        // Load the saved theme into both the render-side copy and the global.
        let saved_theme = load_theme();
        set_active_theme(saved_theme);
        cx.set_global(ThemeGlobal(saved_theme));

        // Load feature prefs (terminal / preview / info), all off by default.
        let saved_prefs = load_prefs();
        SHOW_HIDDEN.store(saved_prefs.show_hidden, Ordering::Relaxed);
        set_active_prefs(saved_prefs);
        cx.set_global(PrefsGlobal(saved_prefs));

        init_folder_access();

        // Load key bindings.
        let saved_keymap = load_keymap();
        set_active_keymap(saved_keymap.clone());
        cx.set_global(KeymapGlobal(saved_keymap));

        // Shared update-check state (Settings drives it, the main window
        // installs from it).
        cx.set_global(UpdateCheckGlobal::default());

        // Load the icon pack (if any).
        let saved_pack = load_icon_pack();
        set_active_icon_pack(saved_pack.clone());
        cx.set_global(IconPackGlobal(saved_pack));

        // Load the menu style; unless the user chose menu colors, derive them
        // from the active theme so menus match (incl. light themes).
        let mut saved_menu = load_menu_style();
        saved_menu.follow_theme(&saved_theme);
        set_active_menu(saved_menu);
        cx.set_global(MenuStyleGlobal(saved_menu));

        // Load saved SFTP servers.
        let saved_servers = load_sftp_servers();
        set_active_sftp_servers(saved_servers.clone());
        cx.set_global(SftpServersGlobal(saved_servers));

        // Load the app-icon background and apply it to the Dock icon.
        let saved_icon_bg = load_icon_bg();
        set_active_icon_bg(saved_icon_bg.clone());
        refresh_dock_icon(&saved_icon_bg);

        // Menu bar: app menu with Settings + Quit, plus their shortcuts.
        cx.bind_keys([
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        cx.set_menus(vec![
            Menu {
                name: "Shuffle".into(),
                items: vec![
                    MenuItem::action("About Shuffle", About),
                    MenuItem::separator(),
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("Quit Shuffle", Quit),
                ],
            },
            Menu {
                name: "File".into(),
                items: vec![
                    MenuItem::action("New Tab", NewTab),
                    MenuItem::action("New Folder", NewFolder),
                    MenuItem::separator(),
                    MenuItem::action("Close Tab", CloseTab),
                    MenuItem::action("Move to Trash", MoveToTrash),
                ],
            },
            Menu {
                name: "View".into(),
                items: vec![
                    MenuItem::action("as List", ViewList),
                    MenuItem::action("as Icons", ViewIcons),
                    MenuItem::action("as Columns", ViewColumns),
                    MenuItem::action("as Gallery", ViewGallery),
                    MenuItem::separator(),
                    MenuItem::action("Hide/Show Sidebar", ToggleSidebar),
                    MenuItem::action("Search…", FocusSearch),
                ],
            },
            Menu {
                name: "Go".into(),
                items: vec![
                    MenuItem::action("Back", GoBack),
                    MenuItem::action("Forward", GoForward),
                    MenuItem::separator(),
                    MenuItem::action("Home", GoHome),
                    MenuItem::action("Applications", GoApplications),
                    MenuItem::action("Computer", GoComputer),
                ],
            },
        ]);
        cx.on_action(|_: &Quit, cx: &mut App| cx.quit());
        cx.on_action(|_: &About, _: &mut App| show_about_panel());
        cx.on_action(|_: &OpenSettings, cx: &mut App| open_settings(cx));

        open_main_window(cx);
        cx.activate(true);

        cx.spawn(async move |cx| {
            use futures::StreamExt;
            let mut rx = url_rx;
            while let Some(urls) = rx.next().await {
                let paths: Vec<PathBuf> = urls.iter().filter_map(|u| file_url_path(u)).collect();
                if !paths.is_empty() && cx.update(|cx| open_external_paths(paths, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    });
}

/// A `file://` URL → its filesystem path (percent-decoded via NSURL).
fn file_url_path(url: &str) -> Option<PathBuf> {
    use objc2_foundation::{NSString, NSURL};
    let u = NSURL::URLWithString(&NSString::from_str(url))?;
    if !u.isFileURL() {
        return None;
    }
    Some(PathBuf::from(u.path()?.to_string()))
}

/// Show folders macOS asked us to open: each in a new tab of the main window
/// (a file opens its folder with it selected). Reopens the window if closed.
fn open_external_paths(paths: Vec<PathBuf>, cx: &mut App) {
    let live = || MAIN_VIEW.with(|v| v.borrow().as_ref().and_then(|w| w.upgrade()));
    if cx.windows().is_empty() || live().is_none() {
        open_main_window(cx);
    }
    if let Some(view) = live() {
        view.update(cx, |this, cx| {
            for p in paths {
                this.open_external(p, cx);
            }
        });
    }
    cx.activate(true);
}

/// Cached [`is_default_folder_app`] for the Settings toggle (asking Launch
/// Services on every repaint would be wasteful). Read once, then updated
/// whenever the toggle changes it.
static DEFAULT_FOLDER_APP: AtomicBool = AtomicBool::new(false);
static DEFAULT_FOLDER_APP_INIT: std::sync::Once = std::sync::Once::new();

fn default_folder_app_cached() -> bool {
    DEFAULT_FOLDER_APP_INIT.call_once(|| DEFAULT_FOLDER_APP.store(is_default_folder_app(), Ordering::Relaxed));
    DEFAULT_FOLDER_APP.load(Ordering::Relaxed)
}

/// The content type macOS uses for folders, and the bundle ids that can own it.
const FOLDER_UTI: &str = "public.folder";
const SHUFFLE_BUNDLE_ID: &str = "com.shuffle.app";

/// The build stamp (git short SHA) that release builds bake in at compile time,
/// so "which build am I actually running?" is answerable; "dev" without it.
fn build_id() -> &'static str {
    option_env!("SHUFFLE_BUILD_SHA").unwrap_or("dev")
}

/// Shuffle › About Shuffle: the standard macOS About panel, showing the
/// version and the build ID.
fn show_about_panel() {
    use objc2_app_kit::{NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionVersion, NSApplication};
    use objc2_foundation::{MainThreadMarker, NSDictionary};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let version = NSString::from_str(env!("CARGO_PKG_VERSION"));
    let build = NSString::from_str(build_id());
    // SAFETY: AppKit's key constants; both values are strings, as the keys expect.
    unsafe {
        let options = NSDictionary::<NSString, objc2::runtime::AnyObject>::from_slices(
            &[NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionVersion],
            &[version.as_ref(), build.as_ref()],
        );
        NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options);
    }
}
const FINDER_BUNDLE_ID: &str = "com.apple.finder";
const LS_ROLES_ALL: u32 = 0xFFFF_FFFF;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    // CFStringRef arguments; NSString is toll-free bridged.
    fn LSSetDefaultRoleHandlerForContentType(content_type: *const std::ffi::c_void, role: u32, bundle_id: *const std::ffi::c_void) -> i32;
    fn LSCopyDefaultRoleHandlerForContentType(content_type: *const std::ffi::c_void, role: u32) -> *mut std::ffi::c_void;
}

/// Whether Shuffle is the system's default app for folders (`open .`).
fn is_default_folder_app() -> bool {
    use objc2_foundation::NSString;
    let ct = NSString::from_str(FOLDER_UTI);
    // SAFETY: CoreServices call with a valid CFString; the result follows the
    // Copy rule (+1), which Retained takes ownership of.
    let id = unsafe {
        let raw = LSCopyDefaultRoleHandlerForContentType(&*ct as *const NSString as *const std::ffi::c_void, LS_ROLES_ALL);
        if raw.is_null() {
            return false;
        }
        objc2::rc::Retained::<NSString>::from_raw(raw as *mut NSString)
    };
    id.is_some_and(|s| s.to_string().eq_ignore_ascii_case(SHUFFLE_BUNDLE_ID))
}

/// Make Shuffle (`on`) or Finder the default app for folders. Finder's own
/// windows are unaffected either way; this changes who answers `open <dir>`.
fn set_default_folder_app(on: bool) -> Result<(), String> {
    use objc2_foundation::NSString;
    let ct = NSString::from_str(FOLDER_UTI);
    let id = NSString::from_str(if on { SHUFFLE_BUNDLE_ID } else { FINDER_BUNDLE_ID });
    // SAFETY: both arguments are valid CFStrings for the duration of the call.
    let status = unsafe {
        LSSetDefaultRoleHandlerForContentType(
            &*ct as *const NSString as *const std::ffi::c_void,
            LS_ROLES_ALL,
            &*id as *const NSString as *const std::ffi::c_void,
        )
    };
    if status == 0 { Ok(()) } else { Err(folder_app_refusal(status)) }
}

/// LaunchServices' paramErr: macOS 26 answers every request to change the
/// folder handler with it, even one naming Finder.
const LS_PARAM_ERR: i32 = -50;

/// Why setting the folder app failed, in words for the Settings row.
fn folder_app_refusal(status: i32) -> String {
    if status == LS_PARAM_ERR {
        "this version of macOS doesn\u{2019}t let apps replace Finder for folders. Open With and dropping folders on Shuffle\u{2019}s Dock icon still work.".to_string()
    } else {
        format!("macOS refused the change (error {status})")
    }
}

thread_local! {
    /// The main window's size at its last render (for Settings › Window).
    static MAIN_WINDOW_SIZE: Cell<(f32, f32)> = const { Cell::new((0.0, 0.0)) };
}

/// The window size saved in session.txt at the last quit, if any.
fn saved_window_size() -> Option<(f32, f32)> {
    let text = fs::read_to_string(config_file("session.txt")?).ok()?;
    parse_saved_window_size(&text)
}

fn parse_saved_window_size(session: &str) -> Option<(f32, f32)> {
    session.lines().find_map(|line| {
        let mut f = line.split('\t');
        (f.next() == Some("window")).then_some(())?;
        let w: f32 = f.next()?.parse().ok()?;
        let h: f32 = f.next()?.parse().ok()?;
        (w.is_finite() && h.is_finite()).then_some((w, h))
    })
}

/// The size to open the main window at: the last run's size when "Remember
/// window size" is on (and one was saved), else the size set in Settings.
/// Never smaller than the minimum or larger than the display.
fn launch_window_size(p: &Prefs, saved: Option<(f32, f32)>, display: Option<(f32, f32)>) -> (f32, f32) {
    let (w, h) = match saved.filter(|_| p.window_remember) {
        Some(size) => size,
        None => (f32::from(p.window_w), f32::from(p.window_h)),
    };
    let (max_w, max_h) = display.unwrap_or((f32::from(WINDOW_W_MAX), f32::from(WINDOW_H_MAX)));
    (
        w.clamp(f32::from(WINDOW_W_MIN), max_w.max(f32::from(WINDOW_W_MIN))),
        h.clamp(f32::from(WINDOW_H_MIN), max_h.max(f32::from(WINDOW_H_MIN))),
    )
}

/// Open the main explorer window.
fn open_main_window(cx: &mut App) {
    let display = cx.primary_display().map(|d| {
        let s = d.bounds().size;
        (f32::from(s.width), f32::from(s.height))
    });
    let (w, h) = launch_window_size(&prefs(), saved_window_size(), display);
    let bounds = Bounds::centered(None, size(real_px(w), real_px(h)), cx);
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                // No title text; transparent so our own colored bar shows.
                title: None,
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(|cx| {
                let mut finder = Shuffle::new(load_last_dir(), cx);
                finder.prewarm_icons(cx);
                finder.build_index(cx);
                // Quietly check GitHub for a newer release (shows a banner if so).
                finder.check_for_update(cx);
                // Reopen last run's tabs + split (else the last folder), then
                // fill each pane's metadata in the background.
                finder.restore_session();
                for pane in 0..finder.panes.len() {
                    finder.reload_pane(pane, cx);
                }
                // Reconnect any SFTP servers marked "reconnect on launch".
                for server in sftp_servers().into_iter().filter(|s| s.auto_reopen) {
                    finder.connect_sftp(server, cx);
                }
                finder
            });
            // Focus the root so it receives keystrokes (Cmd+P) immediately.
            window.focus(&view.read(cx).focus);
            MAIN_VIEW.with(|v| *v.borrow_mut() = Some(view.downgrade()));
            follow_appearance(appearance_is_dark(window.appearance()), cx);
            window
                .observe_window_appearance(|window, cx| follow_appearance(appearance_is_dark(window.appearance()), cx))
                .detach();
            view
        },
    );
}

#[cfg(test)]
mod tests;
