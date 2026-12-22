//! Looks other than the color theme: icon packs, menu style, and the app icon's
//! background.

use crate::*;

// ----- icon packs ------------------------------------------------------------

/// The active icon pack: a folder of images named `folder.png`, `file.png`, and
/// per-extension (e.g. `pdf.png`, `png.png`) that override macOS icons.
#[derive(Clone)]
pub(crate) struct IconPackGlobal(pub(crate) Option<PathBuf>);
impl gpui::Global for IconPackGlobal {}

thread_local! {
    static ACTIVE_ICON_PACK: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn icon_pack() -> Option<PathBuf> {
    ACTIVE_ICON_PACK.with(|p| p.borrow().clone())
}

pub(crate) fn set_active_icon_pack(p: Option<PathBuf>) {
    ACTIVE_ICON_PACK.with(|c| *c.borrow_mut() = p);
}

/// Apply an icon pack (or `None` to revert to macOS icons): persist, rebuild
/// icons, and notify the explorer window.
pub(crate) fn apply_icon_pack(p: Option<PathBuf>, cx: &mut App) {
    set_active_icon_pack(p.clone());
    save_icon_pack(&p);
    cx.set_global(IconPackGlobal(p));
    cx.refresh_windows();
}

// ----- menu style (right-click / dropdown menu appearance) -------------------

/// Customizable look of pop-up menus (right-click menu, dropdowns).
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct MenuStyle {
    /// Menu background color.
    pub(crate) bg: u32,
    /// Menu text ("letter") color.
    pub(crate) text: u32,
    /// Background opacity, 0..=100 percent.
    pub(crate) opacity: u8,
    /// Menu font size in pixels.
    pub(crate) font_px: f32,
    /// True once the user picks explicit menu colors. While false, `bg`/`text`
    /// follow the active theme (so switching to a light theme lightens menus
    /// too); opacity and size are always user-controlled.
    pub(crate) custom: bool,
}

impl Default for MenuStyle {
    fn default() -> Self {
        let d = Theme::default();
        MenuStyle { bg: d.surface, text: d.text, opacity: 100, font_px: 14.0, custom: false }
    }
}

impl MenuStyle {
    /// Re-derive `bg`/`text` from the theme unless the user set explicit colors.
    pub(crate) fn follow_theme(&mut self, t: &Theme) {
        if !self.custom {
            self.bg = t.surface;
            self.text = t.text;
        }
    }
}

impl MenuStyle {
    /// The background as an rgba value with the configured opacity applied.
    pub(crate) fn bg_rgba(&self) -> Rgba {
        let a = (self.opacity.min(100) as u32 * 255) / 100;
        Theme::alpha(self.bg, a)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MenuStyleGlobal(pub(crate) MenuStyle);
impl gpui::Global for MenuStyleGlobal {}

thread_local! {
    static ACTIVE_MENU: RefCell<MenuStyle> = RefCell::new(MenuStyle::default());
}

pub(crate) fn menu_style() -> MenuStyle {
    ACTIVE_MENU.with(|m| *m.borrow())
}

pub(crate) fn set_active_menu(m: MenuStyle) {
    ACTIVE_MENU.with(|c| *c.borrow_mut() = m);
}

/// Apply a menu style everywhere: render copy, persist, global, repaint.
pub(crate) fn apply_menu_style(m: MenuStyle, cx: &mut App) {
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
pub(crate) enum IconBg {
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

pub(crate) fn icon_bg() -> IconBg {
    ACTIVE_ICON_BG.with(|b| b.borrow().clone())
}

pub(crate) fn set_active_icon_bg(b: IconBg) {
    ACTIVE_ICON_BG.with(|c| *c.borrow_mut() = b);
}

/// The decoded icon for the settings preview (recolored base, cached per config).
pub(crate) fn preview_icon_render() -> Option<Arc<RenderImage>> {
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
pub(crate) fn apply_icon_bg(bg: IconBg, cx: &mut App) {
    set_active_icon_bg(bg.clone());
    save_icon_bg(&bg);
    refresh_dock_icon(&bg);
    cx.refresh_windows();
}

/// Recolor the base icon per `bg` and hand it to the Dock. `Default` leaves the
/// bundle's own icon untouched.
pub(crate) fn refresh_dock_icon(bg: &IconBg) {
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
pub(crate) fn pack_icon_path(key: &str) -> Option<PathBuf> {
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
pub(crate) fn decode_image_file(path: &Path) -> Option<Arc<RenderImage>> {
    let bytes = fs::read(path).ok()?;
    decode_icon(&bytes)
}

pub(crate) fn clear_icon_cache() {
    ICON_CACHE.with(|c| c.borrow_mut().clear());
}

/// Persist the menu style.
pub(crate) fn save_menu_style(m: &MenuStyle) {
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
pub(crate) fn load_menu_style() -> MenuStyle {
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
pub(crate) fn load_icon_bg() -> IconBg {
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
pub(crate) fn store_icon_bg_image(src: &Path) -> Option<PathBuf> {
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let dest = config_file(&format!("app_icon_bg.{ext}"))?;
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::copy(src, &dest).ok()?;
    Some(dest)
}

/// Load the saved icon-pack folder, if it still exists.
pub(crate) fn load_icon_pack() -> Option<PathBuf> {
    let file = config_file("icon_pack.txt")?;
    let s = fs::read_to_string(&file).ok()?;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let p = PathBuf::from(s);
    p.is_dir().then_some(p)
}
