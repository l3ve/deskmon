use super::{
    geometry::{Dimensions, Point, Rect},
    PetDesktop, WINDOW,
};
use crate::platform::on_main_thread;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    frame: Rect,
    work_area: Rect,
    #[serde(skip)]
    scale_factor: f64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowReset {
    position: Point,
    monitors: Vec<Monitor>,
    visible: bool,
}

pub(super) fn publish_window_reset(app: &AppHandle, visible: bool) -> Result<(), String> {
    let Some(window) = app.get_webview_window(WINDOW) else {
        return Ok(());
    };
    // Read the actual content origin immediately after the native window moves.
    let sample = native::sample(&window, true, None)?;
    window
        .emit_to(
            WINDOW,
            "deskmon-pet-window-reset",
            WindowReset {
                position: sample.position,
                monitors: sample.monitors.unwrap_or_default(),
                visible,
            },
        )
        .map_err(|error| error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConversationFrame {
    position: Point,
    cursor: Point,
    monitors: Option<Vec<Monitor>>,
    window_focused: bool,
    other_application_active: bool,
    left_button_down: bool,
}

impl ConversationFrame {
    fn cursor_hits(&self, regions: &[Rect]) -> bool {
        let local = Point {
            x: self.cursor.x - self.position.x,
            y: self.cursor.y - self.position.y,
        };
        regions.iter().any(|region| contains(*region, local))
    }
}

fn contains(rect: Rect, point: Point) -> bool {
    point.x >= rect.x
        && point.x < rect.x + rect.width
        && point.y >= rect.y
        && point.y < rect.y + rect.height
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedPosition {
    pub(super) position: Point,
    scale_factor: f64,
}

#[tauri::command]
pub(crate) async fn get_pet_conversation_frame(
    app: AppHandle,
    include_monitors: Option<bool>,
    legacy_anchor: Option<Point>,
    hit_regions: Option<Vec<Rect>>,
) -> Result<ConversationFrame, String> {
    on_main_thread(app, move |app| {
        let window = app
            .get_webview_window(WINDOW)
            .ok_or("pet window is not available")?;
        let sample = native::sample(&window, include_monitors == Some(true), legacy_anchor)?;
        let mut frame = ConversationFrame {
            position: sample.position,
            cursor: sample.cursor,
            monitors: sample.monitors,
            window_focused: false,
            other_application_active: false,
            left_button_down: false,
        };
        if let Some(regions) = hit_regions {
            let desktop = app.state::<PetDesktop>();
            let mut hit_testing = desktop
                .conversation_hit_testing
                .lock()
                .map_err(|_| "pet hit testing lock poisoned")?;
            if let Some(ignored) = hit_testing.as_mut() {
                let ignore = !frame.cursor_hits(&regions);
                if ignore != *ignored {
                    window
                        .set_ignore_cursor_events(ignore)
                        .map_err(|err| err.to_string())?;
                    *ignored = ignore;
                }
                frame.window_focused = window.is_focused().map_err(|err| err.to_string())?;
                frame.other_application_active =
                    !frame.window_focused && native::other_app_frontmost();
                frame.left_button_down =
                    frame.other_application_active && native::left_button_down();
            }
        }
        Ok(frame)
    })
    .await?
}

pub(super) fn project_position(
    window: &WebviewWindow,
    position: Point,
    anchor: Option<Point>,
    pet: Dimensions,
) -> Result<Option<TrackedPosition>, String> {
    native::project_position(window, position, anchor, pet)
}

fn tracked_position(
    anchor: Point,
    pet: Dimensions,
    monitors: &[Monitor],
    scale: f64,
) -> TrackedPosition {
    let center = Point {
        x: anchor.x + pet.width / 2.0,
        y: anchor.y + pet.height / 2.0,
    };
    let scale = monitors
        .iter()
        .find(|monitor| contains(monitor.frame, center))
        .map_or(scale, |monitor| monitor.scale_factor);
    // Ordinary pet movement and preferences still use Tao's per-display physical positions.
    TrackedPosition {
        position: Point {
            x: (anchor.x * scale).round(),
            y: (anchor.y * scale).round(),
        },
        scale_factor: scale,
    }
}

struct DesktopSample {
    position: Point,
    cursor: Point,
    monitors: Option<Vec<Monitor>>,
}

#[cfg(target_os = "macos")]
mod native {
    use super::{
        tracked_position, DesktopSample, Dimensions, Monitor, Point, Rect, TrackedPosition,
    };
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSScreen, NSWindow, NSWorkspace};
    use objc2_foundation::{NSArray, NSPoint, NSRect};
    use tauri::WebviewWindow;

    fn ns_window(window: &WebviewWindow, _mtm: MainThreadMarker) -> Result<&NSWindow, String> {
        let pointer = window.ns_window().map_err(|err| err.to_string())?;
        // The live Tauri window owns this NSWindow and callers access it on the main thread.
        unsafe { pointer.cast::<NSWindow>().as_ref() }
            .ok_or_else(|| "pet window is not available".into())
    }

    fn primary_top(screens: &NSArray<NSScreen>) -> f64 {
        screens.firstObject().map_or(0.0, |screen| {
            let frame = screen.frame();
            frame.origin.y + frame.size.height
        })
    }

    fn desktop_rect(rect: NSRect, top: f64) -> Rect {
        Rect {
            x: rect.origin.x,
            y: top - (rect.origin.y + rect.size.height),
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    fn monitors(screens: &NSArray<NSScreen>, top: f64) -> Vec<Monitor> {
        screens
            .iter()
            .map(|screen| Monitor {
                frame: desktop_rect(screen.frame(), top),
                work_area: desktop_rect(screen.visibleFrame(), top),
                scale_factor: screen.backingScaleFactor(),
            })
            .collect()
    }

    pub(super) fn sample(
        window: &WebviewWindow,
        include_monitors: bool,
        legacy_anchor: Option<Point>,
    ) -> Result<DesktopSample, String> {
        let mtm = MainThreadMarker::new().ok_or("pet desktop requires the main thread")?;
        let window = ns_window(window, mtm)?;
        let screens = NSScreen::screens(mtm);
        let top = primary_top(&screens);
        let rect = desktop_rect(window.contentRectForFrameRect(window.frame()), top);
        let cursor = NSEvent::mouseLocation();
        let position = legacy_anchor.map_or(
            Point {
                x: rect.x,
                y: rect.y,
            },
            |anchor| {
                // An ordinary reminder may still occupy the window during handoff.
                let scale = window.backingScaleFactor();
                Point {
                    x: anchor.x / scale,
                    y: anchor.y / scale,
                }
            },
        );
        Ok(DesktopSample {
            position,
            cursor: Point {
                x: cursor.x,
                y: top - cursor.y,
            },
            monitors: include_monitors.then(|| monitors(&screens, top)),
        })
    }

    pub(super) fn project_position(
        window: &WebviewWindow,
        position: Point,
        anchor: Option<Point>,
        pet: Dimensions,
    ) -> Result<Option<TrackedPosition>, String> {
        let mtm = MainThreadMarker::new().ok_or("pet desktop requires the main thread")?;
        let window = ns_window(window, mtm)?;
        let screens = NSScreen::screens(mtm);
        let top = primary_top(&screens);
        window.setFrameTopLeftPoint(NSPoint::new(position.x, top - position.y));
        Ok(anchor.map(|anchor| {
            tracked_position(
                anchor,
                pet,
                &monitors(&screens, top),
                window.backingScaleFactor(),
            )
        }))
    }

    pub(super) fn other_app_frontmost() -> bool {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .is_some_and(|app| i64::from(app.processIdentifier()) != i64::from(std::process::id()))
    }

    pub(super) fn left_button_down() -> bool {
        NSEvent::pressedMouseButtons() & 1 != 0
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use super::{
        tracked_position, DesktopSample, Dimensions, Monitor, Point, Rect, TrackedPosition,
    };
    use tauri::{Manager, PhysicalPosition, WebviewWindow};

    pub(super) fn sample(
        window: &WebviewWindow,
        include_monitors: bool,
        legacy_anchor: Option<Point>,
    ) -> Result<DesktopSample, String> {
        let scale = window.scale_factor().map_err(|err| err.to_string())?;
        let position = window.inner_position().map_err(|err| err.to_string())?;
        let physical = legacy_anchor.unwrap_or(Point {
            x: f64::from(position.x),
            y: f64::from(position.y),
        });
        let cursor = window
            .app_handle()
            .cursor_position()
            .map_err(|err| err.to_string())?;
        let monitors = include_monitors
            .then(|| {
                window.available_monitors().map(|monitors| {
                    monitors
                        .into_iter()
                        .map(|monitor| {
                            let position = monitor.position().to_logical::<f64>(scale);
                            let size = monitor.size().to_logical::<f64>(scale);
                            let work = monitor.work_area();
                            let work_position = work.position.to_logical::<f64>(scale);
                            let work_size = work.size.to_logical::<f64>(scale);
                            Monitor {
                                frame: Rect {
                                    x: position.x,
                                    y: position.y,
                                    width: size.width,
                                    height: size.height,
                                },
                                work_area: Rect {
                                    x: work_position.x,
                                    y: work_position.y,
                                    width: work_size.width,
                                    height: work_size.height,
                                },
                                scale_factor: scale,
                            }
                        })
                        .collect()
                })
            })
            .transpose()
            .map_err(|err| err.to_string())?;
        Ok(DesktopSample {
            position: Point {
                x: physical.x / scale,
                y: physical.y / scale,
            },
            cursor: Point {
                x: cursor.x / scale,
                y: cursor.y / scale,
            },
            monitors,
        })
    }

    pub(super) fn project_position(
        window: &WebviewWindow,
        position: Point,
        anchor: Option<Point>,
        pet: Dimensions,
    ) -> Result<Option<TrackedPosition>, String> {
        let scale = window.scale_factor().map_err(|err| err.to_string())?;
        window
            .set_position(PhysicalPosition::new(
                (position.x * scale).round() as i32,
                (position.y * scale).round() as i32,
            ))
            .map_err(|err| err.to_string())?;
        Ok(anchor.map(|anchor| tracked_position(anchor, pet, &[], scale)))
    }

    pub(super) fn other_app_frontmost() -> bool {
        true
    }

    pub(super) fn left_button_down() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_uses_css_points_even_when_the_window_spans_two_displays() {
        let mut frame = ConversationFrame {
            position: Point { x: -72.0, y: 90.0 },
            cursor: Point { x: 110.0, y: 133.0 },
            monitors: None,
            window_focused: true,
            other_application_active: false,
            left_button_down: false,
        };
        let input = Rect {
            x: 150.0,
            y: 34.0,
            width: 360.0,
            height: 42.0,
        };
        assert!(frame.cursor_hits(&[input]));
        frame.cursor.x = 68.0;
        assert!(!frame.cursor_hits(&[input]));
    }

    #[test]
    fn persisted_pet_anchor_uses_the_pet_display_even_if_the_panel_is_on_another_screen() {
        let left = Rect {
            x: -700.0,
            y: 0.0,
            width: 700.0,
            height: 600.0,
        };
        let right = Rect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        let displays = [
            Monitor {
                frame: left,
                work_area: left,
                scale_factor: 1.0,
            },
            Monitor {
                frame: right,
                work_area: right,
                scale_factor: 2.0,
            },
        ];
        let anchor = tracked_position(
            Point { x: 14.0, y: 90.0 },
            Dimensions {
                width: 104.0,
                height: 104.0,
            },
            &displays,
            1.0,
        );
        assert_eq!((anchor.position.x, anchor.position.y), (28.0, 180.0));
    }
}
