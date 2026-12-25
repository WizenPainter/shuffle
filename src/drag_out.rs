//! Dragging files out of the window into Finder and other apps, and the macOS
//! share picker.

use crate::*;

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

        /// Without this, macOS refuses a ⌘-drop of a copy-only drag, even
        /// back in this window, where ⌘ means move.
        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys(&self, _session: &NSDraggingSession) -> bool {
            true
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

/// Whether the drag going on started in this app.
pub(crate) fn own_drag_active() -> bool {
    DRAG_VIEW.with(|v| v.borrow().is_some())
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
pub(crate) fn ns_view_ptr(window: &Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr()),
        _ => None,
    }
}

thread_local! {
    /// Each pane's width as of the last paint (0 = not yet measured).
    pub(crate) static PANE_W: RefCell<[f32; 2]> = const { RefCell::new([0.0; 2]) };
}

pub(crate) fn pane_width(pane: usize) -> f32 {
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
pub(crate) fn show_share_picker(view_ptr: *mut std::ffi::c_void, at: (f32, f32), paths: &[PathBuf]) {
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
pub(crate) fn start_os_file_drag(view_ptr: *mut std::ffi::c_void, paths: &[PathBuf]) {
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
