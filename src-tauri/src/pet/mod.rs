pub(crate) mod geometry;

use crate::{
    countdown::{self, CountdownSnapshot},
    platform::now_ms,
    settings::PreferencesState,
};
use geometry::{
    clamp_to_visible_work_area, collect_monitors, default_activity_area, initial_pet_position,
    minimum_activity_area_dimensions, normalize_activity_area, pet_physical_dimensions,
    point_visible, Dimensions, MonitorPayload, Point, Rect,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, Position, Size, WebviewUrl,
    WebviewWindowBuilder,
};

pub(crate) const WINDOW: &str = "pet";
const POSITION_SAVE_INTERVAL_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PetSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl PetSize {
    pub(crate) fn logical_dimensions(self) -> Dimensions {
        match self {
            PetSize::Small => Dimensions {
                width: 76.0,
                height: 76.0,
            },
            PetSize::Medium => Dimensions {
                width: 104.0,
                height: 104.0,
            },
            PetSize::Large => Dimensions {
                width: 136.0,
                height: 136.0,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ActivityLevel {
    Quiet,
    #[default]
    Standard,
    Lively,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PetPreferences {
    pub(crate) pet_size: PetSize,
    pub(crate) activity_level: ActivityLevel,
    pub(crate) always_on_top: bool,
    pub(crate) pet_visible: bool,
    pub(crate) movement_paused: bool,
    pub(crate) custom_activity_area: Option<Rect>,
    pub(crate) last_position: Option<Point>,
}

impl Default for PetPreferences {
    fn default() -> Self {
        Self {
            pet_size: PetSize::default(),
            activity_level: ActivityLevel::default(),
            always_on_top: true,
            pet_visible: true,
            movement_paused: false,
            custom_activity_area: None,
            last_position: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct PetDesktop {
    last_position_saved_at_ms: Mutex<u64>,
    conversation_hit_testing: Mutex<Option<bool>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopLayout {
    monitors: Vec<MonitorPayload>,
    activity_area: Rect,
    default_activity_area: Rect,
    pet_dimensions: Dimensions,
    pub(crate) pet_window_dimensions: Dimensions,
    pub(crate) activity_area_minimum_dimensions: Dimensions,
    pet_position: Point,
    #[serde(skip)]
    custom_activity_area: Option<Rect>,
}

impl PetPreferences {
    pub(crate) fn layout(&self, monitors: Vec<MonitorPayload>) -> DesktopLayout {
        let default_activity_area = default_activity_area(&monitors);
        let pet_dimensions = self.pet_size.logical_dimensions();
        let pet_window_dimensions =
            pet_physical_dimensions(pet_dimensions, &monitors, self.last_position);
        let custom_activity_area = self.custom_activity_area.and_then(|area| {
            normalize_activity_area(area, default_activity_area, pet_window_dimensions)
        });
        let activity_area = custom_activity_area.unwrap_or(default_activity_area);
        let pet_position = self
            .last_position
            .filter(|point| point_visible(*point, pet_window_dimensions, &monitors))
            .unwrap_or_else(|| initial_pet_position(activity_area, pet_window_dimensions));
        DesktopLayout {
            monitors,
            activity_area,
            default_activity_area,
            pet_dimensions,
            pet_window_dimensions,
            activity_area_minimum_dimensions: minimum_activity_area_dimensions(
                pet_window_dimensions,
            ),
            pet_position,
            custom_activity_area,
        }
    }

    pub(crate) fn apply_layout(&mut self, layout: &DesktopLayout) {
        self.custom_activity_area = layout.custom_activity_area;
        self.last_position = Some(layout.pet_position);
    }
}

pub(crate) fn layout(
    app: &AppHandle,
    preferences: &PetPreferences,
) -> Result<DesktopLayout, String> {
    Ok(preferences.layout(collect_monitors(app)?))
}

pub(crate) fn apply_preferences(
    app: &AppHandle,
    preferences: &PetPreferences,
    layout: &DesktopLayout,
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        window
            .set_always_on_top(preferences.always_on_top)
            .map_err(|error| error.to_string())?;
        resize_and_place_pet_window(app, layout.pet_position, layout.pet_dimensions)?;
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PetBootstrapPayload {
    settings: PetWindowPreferences,
    #[serde(flatten)]
    layout: DesktopLayout,
    countdown: CountdownSnapshot,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PetWindowPreferences {
    activity_level: ActivityLevel,
    always_on_top: bool,
    pet_visible: bool,
    movement_paused: bool,
}

#[tauri::command]
pub(crate) fn get_bootstrap(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<PetBootstrapPayload, String> {
    let settings = state.read_pet(Clone::clone)?;
    Ok(PetBootstrapPayload {
        layout: layout(&app, &settings)?,
        countdown: countdown::desktop::snapshot(&app),
        settings: PetWindowPreferences {
            activity_level: settings.activity_level,
            always_on_top: settings.always_on_top,
            pet_visible: settings.pet_visible,
            movement_paused: settings.movement_paused,
        },
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowFramePayload {
    position: Point,
    size: Dimensions,
    cursor: Point,
    window_focused: bool,
    other_application_active: bool,
}

#[tauri::command]
pub(crate) fn get_pet_window_frame(
    app: AppHandle,
    hit_regions: Option<Vec<Rect>>,
) -> Result<WindowFramePayload, String> {
    let window = app
        .get_webview_window(WINDOW)
        .ok_or("pet window is not available")?;
    let position = window.outer_position().map_err(|err| err.to_string())?;
    let size = window.inner_size().map_err(|err| err.to_string())?;
    let cursor = app.cursor_position().map_err(|err| err.to_string())?;
    let mut window_focused = false;
    let mut other_application_active = false;
    if let Some(regions) = hit_regions {
        let desktop = app.state::<PetDesktop>();
        let mut hit_testing = desktop
            .conversation_hit_testing
            .lock()
            .map_err(|_| "pet hit testing lock poisoned")?;
        if let Some(ignored) = hit_testing.as_mut() {
            let scale = window.scale_factor().map_err(|err| err.to_string())?;
            let x = (cursor.x - f64::from(position.x)) / scale;
            let y = (cursor.y - f64::from(position.y)) / scale;
            let ignore = !regions.iter().any(|region| {
                x >= region.x
                    && x < region.x + region.width
                    && y >= region.y
                    && y < region.y + region.height
            });
            if ignore != *ignored {
                window
                    .set_ignore_cursor_events(ignore)
                    .map_err(|err| err.to_string())?;
                *ignored = ignore;
            }
        }
        window_focused = window.is_focused().map_err(|err| err.to_string())?;
        other_application_active = !window_focused && other_app_frontmost();
    }
    Ok(WindowFramePayload {
        position: Point {
            x: position.x as f64,
            y: position.y as f64,
        },
        size: Dimensions {
            width: size.width as f64,
            height: size.height as f64,
        },
        cursor: Point {
            x: cursor.x,
            y: cursor.y,
        },
        window_focused,
        other_application_active,
    })
}

#[cfg(target_os = "macos")]
fn other_app_frontmost() -> bool {
    use objc2_app_kit::NSWorkspace;
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .is_some_and(|app| i64::from(app.processIdentifier()) != i64::from(std::process::id()))
}

#[cfg(not(target_os = "macos"))]
fn other_app_frontmost() -> bool {
    true
}

#[tauri::command]
pub(crate) fn move_pet_window(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
    x: f64,
    y: f64,
) -> Result<Point, String> {
    let monitors = collect_monitors(&app)?;
    let logical_dimensions = state.read_pet(|settings| settings.pet_size.logical_dimensions())?;
    let pet_window_dimensions =
        pet_physical_dimensions(logical_dimensions, &monitors, Some(Point { x, y }));
    let next = clamp_to_visible_work_area(Point { x, y }, pet_window_dimensions, &monitors);
    move_pet_window_to(&app, next)?;
    state.track_pet_position(next)?;

    let desktop = app.state::<PetDesktop>();
    let mut saved_at = desktop
        .last_position_saved_at_ms
        .lock()
        .map_err(|_| "position save lock poisoned")?;
    let now = now_ms();
    if now.saturating_sub(*saved_at) >= POSITION_SAVE_INTERVAL_MS {
        *saved_at = now;
        state.persist_tracked_position(&app)?;
    }
    Ok(next)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_pet_temporary_presentation(
    app: AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    always_on_top: bool,
    visible: bool,
    ignore_cursor_events: Option<bool>,
    focusable: Option<bool>,
    focus: Option<bool>,
    anchor: Option<Point>,
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        let relinquish_focus =
            focusable == Some(false) && window.is_focused().map_err(|err| err.to_string())?;
        window
            .set_size(Size::Logical(LogicalSize::new(width, height)))
            .map_err(|err| err.to_string())?;
        window
            .set_position(Position::Physical(PhysicalPosition::new(
                x.round() as i32,
                y.round() as i32,
            )))
            .map_err(|err| err.to_string())?;
        window
            .set_always_on_top(always_on_top)
            .map_err(|err| err.to_string())?;
        if let Some(ignore_cursor_events) = ignore_cursor_events {
            window
                .set_ignore_cursor_events(ignore_cursor_events)
                .map_err(|err| err.to_string())?;
        }
        if let Some(focusable) = focusable {
            let desktop = app.state::<PetDesktop>();
            let mut hit_testing = desktop
                .conversation_hit_testing
                .lock()
                .map_err(|_| "pet hit testing lock poisoned")?;
            if focusable != hit_testing.is_some() {
                window
                    .set_focusable(focusable)
                    .map_err(|err| err.to_string())?;
                *hit_testing = focusable.then_some(false);
            }
        }
        if relinquish_focus {
            window.hide().map_err(|err| err.to_string())?;
        }
        if visible {
            if !window.is_visible().map_err(|err| err.to_string())? {
                window.show().map_err(|err| err.to_string())?;
            }
            if focus == Some(true) {
                window.set_focus().map_err(|err| err.to_string())?;
            }
        } else {
            window.hide().map_err(|err| err.to_string())?;
        }
    }
    if let Some(anchor) = anchor {
        app.state::<PreferencesState>().track_pet_position(anchor)?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn persist_pet_position(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<(), String> {
    let desktop = app.state::<PetDesktop>();
    let mut saved_at = desktop
        .last_position_saved_at_ms
        .lock()
        .map_err(|_| "position save lock poisoned")?;
    state.persist_tracked_position(&app)?;
    *saved_at = now_ms();
    Ok(())
}

pub(crate) fn presentation_state(app: &AppHandle) -> Result<(bool, bool), String> {
    app.state::<PreferencesState>()
        .read_pet(|settings| (settings.pet_visible, settings.movement_paused))
}

pub(crate) fn is_visible(app: &AppHandle) -> Result<bool, String> {
    app.state::<PreferencesState>()
        .read_pet(|settings| settings.pet_visible)
}

pub(crate) fn toggle_visible(app: &AppHandle) -> Result<(), String> {
    set_visible(app, !is_visible(app)?)
}

pub(crate) fn set_visible(app: &AppHandle, visible: bool) -> Result<(), String> {
    let state = app.state::<PreferencesState>();
    let preferences = state.read_pet(Clone::clone)?;
    let layout = layout(app, &preferences)?;
    let position = clamp_to_visible_work_area(
        layout.pet_position,
        layout.pet_window_dimensions,
        &layout.monitors,
    );
    state.update_pet(app, |settings| {
        settings.pet_visible = visible;
        Ok(())
    })?;
    resize_and_place_pet_window(app, position, layout.pet_dimensions)?;
    if let Some(window) = app.get_webview_window(WINDOW) {
        window
            .set_always_on_top(preferences.always_on_top)
            .map_err(|err| err.to_string())?;
        if visible {
            window.show().map_err(|err| err.to_string())?;
        } else {
            window.hide().map_err(|err| err.to_string())?;
        }
    }
    publish_visibility(app, visible)
}

fn publish_visibility(app: &AppHandle, visible: bool) -> Result<(), String> {
    app.emit("deskmon-visibility-changed", visible)
        .map_err(|error| error.to_string())
}

pub(crate) fn toggle_movement_paused(app: &AppHandle) -> Result<(), String> {
    let paused = app
        .state::<PreferencesState>()
        .update_pet(app, |settings| {
            settings.movement_paused = !settings.movement_paused;
            Ok(settings.movement_paused)
        })?;
    app.emit("deskmon-pause-changed", paused)
        .map_err(|error| error.to_string())
}

pub(crate) fn relocate(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<PreferencesState>();
    let preferences = state.read_pet(Clone::clone)?;
    let layout = layout(app, &preferences)?;
    let position = clamp_to_visible_work_area(
        initial_pet_position(layout.activity_area, layout.pet_window_dimensions),
        layout.pet_window_dimensions,
        &layout.monitors,
    );
    state.update_pet(app, |settings| {
        settings.custom_activity_area = layout.custom_activity_area;
        settings.pet_visible = true;
        settings.last_position = Some(position);
        Ok(())
    })?;
    resize_and_place_pet_window(app, position, layout.pet_dimensions)?;
    if let Some(window) = app.get_webview_window(WINDOW) {
        window.show().map_err(|err| err.to_string())?;
    }
    publish_visibility(app, true)?;
    app.emit("deskmon-settings-changed", ())
        .map_err(|error| error.to_string())
}

pub(crate) fn create_window(app: &tauri::App) -> Result<(), String> {
    let state = app.state::<PreferencesState>();
    let settings = state.read_pet(Clone::clone)?;
    let layout = layout(app.handle(), &settings)?;
    let pet_dimensions = layout.pet_dimensions;
    let position = layout.pet_position;

    WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html#pet".into()))
        .title("Deskmon")
        .inner_size(pet_dimensions.width, pet_dimensions.height)
        .position(position.x, position.y)
        .transparent(true)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(settings.always_on_top)
        .visible(settings.pet_visible)
        .visible_on_all_workspaces(true)
        .shadow(false)
        .focused(false)
        .focusable(false)
        .accept_first_mouse(true)
        .build()
        .map_err(|err| err.to_string())?;

    move_pet_window_to(app.handle(), position)?;
    if let Err(error) = state.update_pet(app.handle(), |settings| {
        settings.apply_layout(&layout);
        Ok(())
    }) {
        eprintln!("could not persist initial pet layout: {error}");
    }
    Ok(())
}

fn resize_and_place_pet_window(
    app: &AppHandle,
    position: Point,
    pet_dimensions: Dimensions,
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        window
            .set_size(Size::Logical(LogicalSize::new(
                pet_dimensions.width,
                pet_dimensions.height,
            )))
            .map_err(|err| err.to_string())?;
        move_pet_window_to(app, position)?;
    }
    Ok(())
}

fn move_pet_window_to(app: &AppHandle, position: Point) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        window
            .set_position(Position::Physical(PhysicalPosition::new(
                position.x.round() as i32,
                position.y.round() as i32,
            )))
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}
