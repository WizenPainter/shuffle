//! Video and audio in the preview pane: a native AVPlayerView laid over it.

use crate::*;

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
pub(crate) fn media_kind(path: &Path) -> Option<bool> {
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
pub(crate) fn build_media_preview(path: &Path, video: bool) -> PreviewContent {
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
    push(tr("Title"), vals.get("kMDItemTitle").cloned());
    push(tr("Artist"), vals.get("kMDItemAuthors").cloned());
    push(tr("Album"), vals.get("kMDItemAlbum").cloned());
    push(
        tr("Duration"),
        vals.get("kMDItemDurationSeconds").and_then(|s| s.parse::<f64>().ok()).map(format_duration),
    );
    if let (Some(w), Some(h)) = (vals.get("kMDItemPixelWidth"), vals.get("kMDItemPixelHeight")) {
        push(tr("Dimensions"), Some(format!("{w} × {h}")));
    }
    push(tr("Codecs"), vals.get("kMDItemCodecs").cloned());
    push(
        tr("Bit rate"),
        vals.get("kMDItemTotalBitRate").and_then(|s| s.parse::<f64>().ok()).map(|b| format!("{:.0} kbps", b / 1000.0)),
    );
    push(
        tr("Sample rate"),
        vals.get("kMDItemAudioSampleRate").and_then(|s| s.parse::<f64>().ok()).map(|r| format!("{:.1} kHz", r / 1000.0)),
    );
    push(
        tr("Channels"),
        vals.get("kMDItemAudioChannelCount").map(|c| match c.as_str() {
            "1" => tr("Mono").to_string(),
            "2" => tr("Stereo").to_string(),
            n => trf!("{count} channels", count = n),
        }),
    );
    out
}

/// 3725.4 → "1:02:05", 65 → "1:05".
pub(crate) fn format_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The live native player: the file it's showing and the AppKit objects.
pub(crate) struct MediaView {
    pub(crate) path: Option<PathBuf>,
    pub(crate) view: objc2::rc::Retained<objc2_av_kit::AVPlayerView>,
}

thread_local! {
    pub(crate) static MEDIA: RefCell<Option<MediaView>> = const { RefCell::new(None) };
}

/// Show the native player for `path` over `rect` (window coords, top-left
/// origin), creating it or switching files as needed. Video starts playing
/// muted (unmute from the controls); audio waits for a click.
pub(crate) fn media_show(view_ptr: *mut std::ffi::c_void, path: &Path, video: bool, rect: (f32, f32, f32, f32)) {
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
pub(crate) fn media_hide() {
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
