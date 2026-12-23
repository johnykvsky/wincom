//! Drags out of the window through AppKit. winit reports the drops (also those of our own drags).
use super::*;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWorkspace,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

struct Ivars {
    shared: Arc<Shared>,
    running: Arc<Running>,
    released: Arc<AtomicBool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WincomDragSource"]
    #[ivars = Ivars]
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operations(&self, _s: &NSDraggingSession, _c: NSDraggingContext) -> NSDragOperation {
            // Finder chooses between them the usual way (same disk, Option / Command keys)
            NSDragOperation::Copy | NSDragOperation::Move
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _s: &NSDraggingSession, _at: NSPoint, _op: NSDragOperation) {
            let v = self.ivars();
            v.running.done.store(true, Relaxed);
            v.released.store(true, Relaxed);
            v.shared.ctx.request_repaint();
        }
    }
);

pub struct Native {
    view: Retained<NSView>,
    shared: Arc<Shared>,
    /// a drag ended, and egui does not know yet that the button is up
    released: Arc<AtomicBool>,
}

impl Native {
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>) -> Option<Native> {
        let RawWindowHandle::AppKit(h) = cc.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the handle holds a valid NSView, and this runs on the main thread
        let view = unsafe { Retained::retain(h.ns_view.as_ptr().cast::<NSView>()) }?;
        Some(Native {
            view,
            shared,
            released: Default::default(),
        })
    }

    pub fn start(&self, paths: &[PathBuf]) -> Option<Arc<Running>> {
        let mtm = MainThreadMarker::new()?;
        let window = self.view.window()?;
        let in_window = window.mouseLocationOutsideOfEventStream();
        let at = self.view.convertPoint_fromView(in_window, None);
        let frame = NSRect::new(
            NSPoint::new(at.x - 16.0, at.y - 16.0),
            NSSize::new(32.0, 32.0),
        );
        let ws = NSWorkspace::sharedWorkspace();
        let items: Vec<_> = paths
            .iter()
            .map(|p| {
                let path = NSString::from_str(&p.to_string_lossy());
                let url = NSURL::fileURLWithPath(&path);
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&*url),
                );
                let icon = ws.iconForFile(&path);
                // SAFETY: an NSImage is one of the allowed kinds of contents
                unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
                item
            })
            .collect();
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDragged,
            in_window,
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            0,
            1,
            1.0,
        )?;
        let running = Arc::new(Running::default());
        let source = Source::alloc(mtm).set_ivars(Ivars {
            shared: self.shared.clone(),
            running: running.clone(),
            released: self.released.clone(),
        });
        // SAFETY: NSObject's `init`
        let source: Retained<Source> = unsafe { msg_send![super(source), init] };
        self.view.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&items),
            &event,
            ProtocolObject::from_ref(&*source),
        );
        Some(running)
    }

    /// Where the pointer is in the window.
    pub fn pointer(&self) -> Option<Pos2> {
        let window = self.view.window()?;
        let p = window.mouseLocationOutsideOfEventStream();
        let p = self.view.convertPoint_fromView(p, None);
        let scale = window.backingScaleFactor();
        Some(egui::pos2((p.x * scale) as f32, (p.y * scale) as f32))
    }

    pub fn take_released(&self) -> bool {
        self.released.swap(false, Relaxed)
    }
}
