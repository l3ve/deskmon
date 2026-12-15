use super::{desktop_became_unavailable, Measurement, NotificationPosition, WINDOW};
use block2::RcBlock;
use core_graphics::display::CGDisplay;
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
    time::Instant,
};
use tauri::{AppHandle, WebviewUrl, WebviewWindowBuilder};

thread_local! {
    static PANEL: RefCell<Option<Retained<NSPanel>>> = const { RefCell::new(None) };
    static OUTLINE: RefCell<Vec<[f64; 2]>> = const { RefCell::new(Vec::new()) };
    static DESKTOP_PAUSES: Cell<u8> = const { Cell::new(0) };
    static MOTION: Cell<Motion> = const { Cell::new(Motion { card: 0, started: None }) };
}

#[derive(Clone, Copy)]
struct Motion {
    card: u64,
    started: Option<Instant>,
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
        // The retained Rust owner controls the panel's lifetime.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setIgnoresMouseEvents(true);
        window.setContentView(None);
        panel.setContentView(Some(&content));
        PANEL.with_borrow_mut(|old| {
            if let Some(old) = old.replace(panel) {
                old.orderOut(None);
                old.close();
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
    let frontmost = NSWorkspace::sharedWorkspace().frontmostApplication();
    if frontmost
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| {
            id == NSString::from_str("com.apple.loginwindow")
                || id == NSString::from_str("com.apple.ScreenSaver.Engine")
        })
    {
        return None;
    }
    // AppKit decides whether the panel can join the current Space. Window
    // dimensions alone cannot distinguish native full screen from a borderless
    // window on an ordinary desktop.
    let screen = NSScreen::screens(mtm).firstObject()?;
    Some(WorkArea(screen.visibleFrame()))
}

pub(super) fn present(
    area: WorkArea,
    position: NotificationPosition,
    measurement: &Measurement,
) -> Option<(bool, bool, bool)> {
    OUTLINE.with_borrow_mut(|outline| {
        if *outline != measurement.outline {
            outline.clone_from(&measurement.outline);
        }
    });
    PANEL.with_borrow(|panel| {
        let panel = panel.as_ref()?;
        let ordered = panel.isVisible();
        let visible = ordered
            && panel
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible);
        let (opacity, offset, moving) = MOTION.with(|state| {
            let mut motion = state.get();
            if motion.card != measurement.id {
                motion = Motion {
                    card: measurement.id,
                    started: None,
                };
            }
            if visible && motion.started.is_none() {
                motion.started = Some(Instant::now());
            }
            state.set(motion);
            let progress = motion.started.map_or(0.0, |start| {
                (start.elapsed().as_secs_f64() / 0.180).min(1.0)
            });
            let remaining = (1.0 - progress).powi(2);
            (
                1.0 - remaining * 0.82,
                remaining * 8.0,
                !ordered || (visible && progress < 1.0),
            )
        });

        let mut frame = area.frame(position, measurement.width, measurement.height);
        match position {
            NotificationPosition::TopLeft | NotificationPosition::BottomLeft => {
                frame.origin.x -= offset
            }
            NotificationPosition::TopRight | NotificationPosition::BottomRight => {
                frame.origin.x += offset
            }
            NotificationPosition::TopCenter => frame.origin.y += offset,
        }
        if panel.frame() != frame {
            panel.setFrame_display(frame, true);
        }
        if panel.alphaValue() != opacity {
            panel.setAlphaValue(opacity);
        }
        let hovered = refresh_pointer(panel);
        if !ordered {
            panel.orderFrontRegardless();
        }
        Some((visible, hovered, moving))
    })
}

fn refresh_pointer(panel: &NSPanel) -> bool {
    let frame = panel.frame();
    let pointer = NSEvent::mouseLocation();
    let x = pointer.x - frame.origin.x;
    let y = frame.origin.y + frame.size.height - pointer.y;
    let accepts_mouse = OUTLINE.with_borrow(|outline| {
        // Hit the same polygon emitted by the WebView, in top-left coordinates.
        let mut inside = false;
        for ([x1, y1], [x2, y2]) in outline.iter().zip(outline.iter().cycle().skip(1)) {
            if (y < *y1) != (y < *y2) && x < x1 + (x2 - x1) * (y - y1) / (y2 - y1) {
                inside = !inside;
            }
        }
        inside
    });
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

pub(super) fn exists() -> bool {
    PANEL.with_borrow(Option::is_some)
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
    let mouse_moved = RcBlock::new(|_: NonNull<NSEvent>| update_pointer());
    let _ = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
        NSEventMask::MouseMoved,
        &mouse_moved,
    );
    let local_mouse_moved = RcBlock::new(|event: NonNull<NSEvent>| {
        update_pointer();
        unsafe { Retained::retain(event.as_ptr()) }
            .map_or(std::ptr::null_mut(), Retained::autorelease_return)
    });
    // Global monitors only receive events sent to other apps.
    let _ = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::MouseMoved,
            &local_mouse_moved,
        )
    };
}

fn update_pointer() {
    PANEL.with_borrow(|panel| {
        if let Some(panel) = panel.as_ref().filter(|panel| panel.isVisible()) {
            refresh_pointer(panel);
        }
    });
}
