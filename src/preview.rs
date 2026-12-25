//! What the preview pane shows: text, Markdown, tables, folder and archive
//! listings, QuickLook thumbnails, and the cache of built previews.

use crate::*;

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
pub(crate) struct PreviewLine {
    pub(crate) text: SharedString,
    pub(crate) spans: Vec<(std::ops::Range<usize>, u32)>,
}

/// Inline styling inside a Markdown block.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct MdStyle {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) code: bool,
    pub(crate) link: bool,
}

/// A run of Markdown inline text with styled ranges.
#[derive(Default)]
pub(crate) struct MdText {
    pub(crate) text: String,
    pub(crate) spans: Vec<(std::ops::Range<usize>, MdStyle)>,
}

pub(crate) enum MdBlock {
    Heading(u8, MdText),
    Para(MdText),
    /// List item: nesting depth, ordered number (if any), text.
    Item(u8, Option<u64>, MdText),
    Quote(MdText),
    Code(String),
    Rule,
}

/// What the preview pane shows for one item.
pub(crate) enum PreviewContent {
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
    pub(crate) fn cost(&self) -> usize {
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
pub(crate) const PREVIEW_W_DEFAULT: f32 = 380.0;

/// Text is read up to this many bytes; past it the preview says "truncated".
const PREVIEW_TEXT_MAX: usize = 1024 * 1024;
const PREVIEW_TEXT_MAX_LINES: usize = 20_000;
/// Above these, text is shown plain (highlighting a huge file costs too much).
const PREVIEW_HIGHLIGHT_MAX: usize = 256 * 1024;
const PREVIEW_HIGHLIGHT_MAX_LINES: usize = 4_000;
/// Longest side of an image preview, in pixels.
pub(crate) const PREVIEW_IMAGE_PX: f64 = 1280.0;

/// Build the preview for `path` (blocking; call off the main thread). `dark`
/// picks the syntax-highlighting palette.
pub(crate) fn build_preview_content(path: &Path, dark: bool) -> PreviewContent {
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

/// Whether reading `path` returns at once: a regular file whose bytes are on
/// this Mac. Opening a FIFO waits for a writer that may never come, and reading
/// an online-only cloud file makes macOS download it.
fn readable_now(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.st_flags() & SF_DATALESS == 0)
}

/// Read up to `PREVIEW_TEXT_MAX` bytes as text, or `None` if the file looks
/// binary. Decodes UTF-8 (lossy) and UTF-16 with a byte-order mark. Returns
/// the text and whether it was truncated.
pub(crate) fn read_text_prefix(path: &Path) -> Option<(String, bool)> {
    use std::io::Read;
    if !readable_now(path) {
        return None;
    }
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

/// Entries of a zip / tar archive via the system `tar`, which reads both
/// (fast, no extraction; unlike `zipinfo` it takes the path literally, not as
/// a pattern). `None` when `name` isn't an archive we can list.
fn archive_listing(path: &Path, name: &str) -> Option<PreviewContent> {
    let known = [".zip", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tar.xz", ".txz"];
    if !known.iter().any(|s| name.ends_with(s)) || !readable_now(path) {
        return None;
    }
    // Without a UTF-8 locale (apps get none) tar prints accents as escapes.
    let out = Command::new("tar").env("LC_ALL", "en_US.UTF-8").arg("-tf").arg(path).output().ok()?;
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
pub(crate) fn ql_thumbnail(path: &Path, max_px: f64) -> Option<Arc<RenderImage>> {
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
pub(crate) fn preview_stamp(path: &Path) -> (Option<SystemTime>, u64) {
    fs::metadata(path).map(|m| (m.modified().ok(), m.len())).unwrap_or((None, 0))
}

/// A cached preview for `path`, if one exists and the file hasn't changed.
pub(crate) fn cached_preview(path: &Path) -> Option<Arc<PreviewContent>> {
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

pub(crate) fn cache_preview(path: PathBuf, stamp: (Option<SystemTime>, u64), content: Arc<PreviewContent>) {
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
