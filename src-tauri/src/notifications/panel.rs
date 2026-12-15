use super::{desktop_became_unavailable, NotificationPosition, WINDOW};
use block2::RcBlock;
use core_foundation::{
    base::{CFType, TCFType},
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_graphics::{display::CGDisplay, window as quartz};
use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSEventMask, NSFloatingWindowLevel, NSPanel, NSScreen,
    NSWindow, NSWindowCollectionBehavior, NSWindowOcclusionState, NSWindowStyleMask, NSWorkspace,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSOperationQueue, NSPoint, NSRect, NSSize, NSString};
use std::{
    cell::{Cell, RefCell},
    ptr::NonNull,
};
use tauri::{AppHandle, WebviewUrl, WebviewWindowBuilder};

thread_local! {
    static PANEL: RefCell<Option<Retained<NSPanel>>> = const { RefCell::new(None) };
    static DESKTOP_PAUSES: Cell<u8> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
pub(super) struct WorkArea(NSRect);

impl WorkArea {
    pub(super) fn limits(self) -> (f64, f64) {
        (
            (self.0.size.width - 32.0).clamp(1.0, 440.0),
            (self.0.size.height - 32.0).max(1.0),
        )
    }

    fn frame(self, position: NotificationPosition, width: f64, height: f64) -> NSRect {
        let area = self.0;
        let (max_width, max_height) = self.limits();
        let size = NSSize::new(width.min(max_width), height.min(max_height));
        let leading = area.origin.x + 16.0;
        let trailing = area.origin.x + area.size.width - size.width - 16.0;
        let x = match position {
            NotificationPosition::TopLeft | NotificationPosition::BottomLeft => leading,
            NotificationPosition::TopCenter => area.origin.x + (area.size.width - size.width) / 2.0,
            _ => trailing,
        };
        let y = if matches!(
            position,
            NotificationPosition::BottomLeft | NotificationPosition::BottomRight
        ) {
            area.origin.y + 16.0
        } else {
            area.origin.y + area.size.height - size.height - 16.0
        };
        NSRect::new(NSPoint::new(x, y), size)
    }
}

pub(super) fn create(app: &AppHandle) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("全局通知窗口须在主线程创建")?;
    let host = WebviewWindowBuilder::new(
        app,
        WINDOW,
        WebviewUrl::App("index.html#global-notification".into()),
    )
    .visible(false)
    .focused(false)
    .focusable(false)
    .decorations(false)
    .transparent(true)
    .accept_first_mouse(true)
    .skip_taskbar(true)
    .shadow(false)
    .inner_size(440.0, 160.0)
    .build()
    .map_err(|error| error.to_string())?;
    let result = (|| {
        let pointer = host.ns_window().map_err(|error| error.to_string())?;
        // Tauri owns the hidden webview host and continues dispatching its IPC.
        // AppKit owns activation and ordering through a nonactivating panel.
        let window = unsafe { &*pointer.cast::<NSWindow>() };
        let content = window.contentView().ok_or("全局通知视图不可用")?;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            window.frame(),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setFloatingPanel(true);
        panel.setHidesOnDeactivate(false);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setLevel(NSFloatingWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenNone
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setCanBecomeVisibleWithoutLogin(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setIgnoresMouseEvents(true);
        window.setContentView(None);
        panel.setContentView(Some(&content));
        PANEL.with_borrow_mut(|old| {
            if let Some(old) = old.replace(panel) {
                old.orderOut(None);
            }
        });
        Ok(())
    })();
    if result.is_err() {
        let _ = host.destroy();
    }
    result
}

pub(super) fn work_area() -> Option<WorkArea> {
    let mtm = MainThreadMarker::new()?;
    if DESKTOP_PAUSES.get() != 0
        || unsafe { core_graphics::display::CGDisplayIsAsleep(CGDisplay::main().id) } != 0
    {
        return None;
    }
    let screen = NSScreen::screens(mtm).firstObject()?;
    if obstructed_by_fullscreen() {
        return None;
    }
    Some(WorkArea(screen.visibleFrame()))
}

fn obstructed_by_fullscreen() -> bool {
    let frontmost = NSWorkspace::sharedWorkspace().frontmostApplication();
    if frontmost
        .as_ref()
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| {
            id == NSString::from_str("com.apple.loginwindow")
                || id == NSString::from_str("com.apple.ScreenSaver.Engine")
        })
    {
        return true;
    }
    let Some(list) = quartz::copy_window_info(
        quartz::kCGWindowListOptionOnScreenOnly | quartz::kCGWindowListExcludeDesktopElements,
        quartz::kCGNullWindowID,
    ) else {
        return true;
    };
    let list: core_foundation::array::CFArray<CFDictionary<CFString, CFType>> =
        unsafe { TCFType::wrap_under_get_rule(list.as_concrete_TypeRef()) };
    let layer_key = unsafe { CFString::wrap_under_get_rule(quartz::kCGWindowLayer) };
    let pid_key = unsafe { CFString::wrap_under_get_rule(quartz::kCGWindowOwnerPID) };
    let bounds_key = unsafe { CFString::wrap_under_get_rule(quartz::kCGWindowBounds) };
    let display = CGDisplay::main().bounds();
    let coordinates = ["X", "Y", "Width", "Height"].map(CFString::new);
    for window in list.iter() {
        if number(&window, &layer_key) != Some(0.0)
            || number(&window, &pid_key) == Some(std::process::id() as f64)
        {
            continue;
        }
        let Some(bounds) = window
            .find(&bounds_key)
            .and_then(|value| value.downcast::<CFDictionary>())
        else {
            continue;
        };
        let bounds: CFDictionary<CFString, CFType> =
            unsafe { TCFType::wrap_under_get_rule(bounds.as_concrete_TypeRef()) };
        let [Some(x), Some(y), Some(width), Some(height)] =
            coordinates.each_ref().map(|key| number(&bounds, key))
        else {
            continue;
        };
        // A native full-screen application covers the entire screen, including
        // the areas an ordinary zoomed window leaves to the menu bar and Dock.
        if (x - display.origin.x).abs() <= 1.0
            && (y - display.origin.y).abs() <= 1.0
            && (width - display.size.width).abs() <= 1.0
            && (height - display.size.height).abs() <= 1.0
        {
            return true;
        }
    }
    false
}

fn number(dictionary: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    dictionary.find(key)?.downcast::<CFNumber>()?.to_f64()
}

pub(super) fn present(
    area: WorkArea,
    position: NotificationPosition,
    width: f64,
    height: f64,
) -> (bool, bool) {
    PANEL.with_borrow(|panel| {
        let Some(panel) = panel.as_ref() else {
            return (false, false);
        };
        let frame = area.frame(position, width, height);
        if panel.frame() != frame {
            panel.setFrame_display(frame, true);
        }
        let hovered = refresh_pointer(panel);
        if !panel.isVisible() {
            panel.orderFrontRegardless();
            return (false, hovered);
        }
        (
            panel
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible),
            hovered,
        )
    })
}

fn refresh_pointer(panel: &NSPanel) -> bool {
    let frame = panel.frame();
    let pointer = NSEvent::mouseLocation();
    let x = pointer.x - frame.origin.x;
    let y = pointer.y - frame.origin.y;
    // The card's clipped corners are inset from the enclosing window. Keep
    // those transparent pixels, and the outside of the panel, click-through.
    let edge_x = x.min(frame.size.width - x);
    let edge_y = y.min(frame.size.height - y);
    let accepts_mouse = edge_x >= 0.0 && edge_y >= 0.0 && edge_x + edge_y >= 8.0;
    if panel.ignoresMouseEvents() == accepts_mouse {
        panel.setIgnoresMouseEvents(!accepts_mouse);
    }
    accepts_mouse
}

pub(super) fn hide() {
    PANEL.with_borrow(|panel| {
        if let Some(panel) = panel.as_ref().filter(|panel| panel.isVisible()) {
            panel.orderOut(None);
        }
    });
}

pub(super) fn hide_for_capture() -> Result<(), String> {
    MainThreadMarker::new().ok_or("全局通知须在主线程收起")?;
    hide();
    Ok(())
}

pub(super) fn discard() {
    hide();
    PANEL.with_borrow_mut(|panel| {
        if let Some(panel) = panel.take() {
            panel.setContentView(None);
        }
    });
}

pub(super) fn observe_desktop(app: &AppHandle) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    for (name, bit, paused) in [
        (unsafe { NSWorkspaceWillSleepNotification }, 1, true),
        (unsafe { NSWorkspaceDidWakeNotification }, 1, false),
        (unsafe { NSWorkspaceScreensDidSleepNotification }, 2, true),
        (unsafe { NSWorkspaceScreensDidWakeNotification }, 2, false),
        (
            unsafe { NSWorkspaceSessionDidResignActiveNotification },
            4,
            true,
        ),
        (
            unsafe { NSWorkspaceSessionDidBecomeActiveNotification },
            4,
            false,
        ),
    ] {
        let app = app.clone();
        let observer = RcBlock::new(move |_: NonNull<NSNotification>| {
            DESKTOP_PAUSES.set(if paused {
                DESKTOP_PAUSES.get() | bit
            } else {
                DESKTOP_PAUSES.get() & !bit
            });
            if paused {
                desktop_became_unavailable(&app);
            }
        });
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &observer,
            )
        };
    }
    let mouse_moved = RcBlock::new(|_: NonNull<NSEvent>| {
        PANEL.with_borrow(|panel| {
            if let Some(panel) = panel.as_ref().filter(|panel| panel.isVisible()) {
                refresh_pointer(panel);
            }
        });
    });
    let _ = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
        NSEventMask::MouseMoved,
        &mouse_moved,
    );
}
