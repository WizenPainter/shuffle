//! Core Graphics rendering of PDF pages for the preview pane, with its cache.

use crate::*;

// ----- PDF continuous view: Core Graphics page rendering + bounded cache ---

/// A PDF's page count and its first page's size in points (pages are laid out
/// at that aspect; nearly every PDF is uniform).
#[derive(Clone, Copy)]
pub(crate) struct PdfMeta {
    pub(crate) count: usize,
    pub(crate) w: f64,
    pub(crate) h: f64,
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
pub(crate) struct CgRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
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

pub(crate) fn pdf_meta(path: &Path) -> Option<PdfMeta> {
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
pub(crate) fn render_pdf_page_cg(path: &Path, page: usize, px_w: u32) -> Option<Arc<RenderImage>> {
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

pub(crate) fn pdf_width_bucket(display_w: f32) -> u32 {
    let need = (display_w * 2.0) as u32;
    PDF_WIDTHS.iter().copied().find(|w| *w >= need).unwrap_or(PDF_WIDTHS[PDF_WIDTHS.len() - 1])
}

thread_local! {
    pub(crate) static PDF_META: RefCell<HashMap<PathBuf, (Option<SystemTime>, Option<PdfMeta>)>> = RefCell::new(HashMap::new());
    /// Rendered pages, most recent last: ((path, page, width), image).
    static PDF_PAGES: RefCell<Vec<((PathBuf, usize, u32), Arc<RenderImage>)>> = const { RefCell::new(Vec::new()) };
    /// Pages being rendered right now (so each is requested once).
    pub(crate) static PDF_INFLIGHT: RefCell<HashSet<(PathBuf, usize, u32)>> = RefCell::new(HashSet::new());
}

/// Rendered pages stay under this many bytes in total.
const PDF_CACHE_BYTES: usize = 220 * 1024 * 1024;

pub(crate) fn cached_pdf_meta(path: &Path) -> Option<Option<PdfMeta>> {
    let mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    PDF_META.with(|m| m.borrow().get(path).filter(|(t, _)| *t == mtime).map(|(_, v)| *v))
}

/// A rendered page at `width`, or the nearest other width already rendered
/// (shown while the sharp one renders, so zooming never flashes blank).
pub(crate) fn cached_pdf_page(path: &Path, page: usize, width: u32) -> (Option<Arc<RenderImage>>, bool) {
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

pub(crate) fn cache_pdf_page(key: (PathBuf, usize, u32), img: Arc<RenderImage>) {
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
    pub(crate) static PDF_VIEW_W: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}
