pub(crate) mod geometry;

use crate::{
    app_preferences::PreferencesState,
    platform::now_ms,
    settings::{save_settings, Settings},
};
use geometry::{
    clamp_to_visible_work_area, collect_monitors, default_activity_area, initial_pet_position,
    normalize_activity_area, pet_physical_dimensions, point_visible, Dimensions, MonitorPayload,
    Point, Rect,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{
    AppHandle, LogicalSize, Manager, PhysicalPosition, Position, Size, WebviewUrl,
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

#[derive(Default)]
pub(crate) struct PetDesktop {
    last_position_saved_at_ms: Mutex<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopLayout {
    monitors: Vec<MonitorPayload>,
    activity_area: Rect,
    default_activity_area: Rect,
    pet_dimensions: Dimensions,
    pet_window_dimensions: Dimensions,
    pet_position: Point,
}

pub(crate) fn normalize_layout(
    app: &AppHandle,
    settings: &mut Settings,
) -> Result<DesktopLayout, String> {
    let monitors = collect_monitors(app)?;
    let default_activity_area = default_activity_area(&monitors);
    let pet_dimensions = settings.pet_size.logical_dimensions();
    let pet_window_dimensions =
        pet_physical_dimensions(pet_dimensions, &monitors, settings.last_position);
    settings.custom_activity_area = settings.custom_activity_area.and_then(|area| {
        normalize_activity_area(area, default_activity_area, pet_window_dimensions)
    });
    let activity_area = settings
        .custom_activity_area
        .unwrap_or(default_activity_area);
    let position = settings
        .last_position
        .filter(|point| point_visible(*point, pet_window_dimensions, &monitors))
        .unwrap_or_else(|| initial_pet_position(activity_area, pet_window_dimensions));
    settings.last_position = Some(position);
    Ok(DesktopLayout {
        monitors,
        activity_area,
        default_activity_area,
        pet_dimensions,
        pet_window_dimensions,
        pet_position: position,
    })
}

pub(crate) fn project_layout(app: &AppHandle, layout: &DesktopLayout) -> Result<(), String> {
    resize_and_place_pet_window(app, layout.pet_position, layout.pet_dimensions)
}

pub(crate) fn apply_preferences(app: &AppHandle, preferences: &Settings) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        let dimensions = preferences.pet_size.logical_dimensions();
        window.set_always_on_top(preferences.always_on_top)?;
        window.set_size(Size::Logical(LogicalSize::new(
            dimensions.width,
            dimensions.height,
        )))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowFramePayload {
    position: Point,
    size: Dimensions,
    cursor: Point,
}

#[tauri::command]
pub(crate) fn get_pet_window_frame(app: AppHandle) -> Result<WindowFramePayload, String> {
    let window = app
        .get_webview_window(WINDOW)
        .ok_or("pet window is not available")?;
    let position = window.outer_position().map_err(|err| err.to_string())?;
    let size = window.inner_size().map_err(|err| err.to_string())?;
    let cursor = app.cursor_position().map_err(|err| err.to_string())?;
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
    })
}

#[tauri::command]
pub(crate) fn move_pet_window(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
    x: f64,
    y: f64,
) -> Result<Point, String> {
    let monitors = collect_monitors(&app)?;
    let logical_dimensions = {
        let settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        settings.pet_size.logical_dimensions()
    };
    let pet_window_dimensions =
        pet_physical_dimensions(logical_dimensions, &monitors, Some(Point { x, y }));
    let next = clamp_to_visible_work_area(Point { x, y }, pet_window_dimensions, &monitors);
    move_pet_window_to(&app, next)?;

    let mut settings_to_save = None;
    let now = now_ms();
    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        settings.last_position = Some(next);
        let desktop = app.state::<PetDesktop>();
        let mut saved_at = desktop
            .last_position_saved_at_ms
            .lock()
            .map_err(|_| "position save lock poisoned")?;
        if now.saturating_sub(*saved_at) >= POSITION_SAVE_INTERVAL_MS {
            *saved_at = now;
            settings_to_save = Some(settings.clone());
        }
    }
    if let Some(settings) = settings_to_save {
        save_settings(&app, &settings)?;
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
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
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
        if visible {
            window.show().map_err(|err| err.to_string())?;
        } else {
            window.hide().map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn persist_pet_position(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<(), String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    save_settings(&app, &settings)?;
    let desktop = app.state::<PetDesktop>();
    let mut saved_at = desktop
        .last_position_saved_at_ms
        .lock()
        .map_err(|_| "position save lock poisoned")?;
    *saved_at = now_ms();
    Ok(())
}

pub(crate) fn set_visible(
    app: &AppHandle,
    state: &PreferencesState,
    visible: bool,
) -> Result<(), String> {
    restore_pet_window_from_settings(app, state)?;
    if let Some(window) = app.get_webview_window(WINDOW) {
        if visible {
            window.show().map_err(|err| err.to_string())?;
        } else {
            window.hide().map_err(|err| err.to_string())?;
        }
    }
    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        settings.pet_visible = visible;
        save_settings(app, &settings)?;
    }
    Ok(())
}

fn restore_pet_window_from_settings(
    app: &AppHandle,
    state: &PreferencesState,
) -> Result<(), String> {
    let monitors = collect_monitors(app)?;
    let (pet_dimensions, last_position, custom_activity_area, always_on_top) = {
        let settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        (
            settings.pet_size.logical_dimensions(),
            settings.last_position,
            settings.custom_activity_area,
            settings.always_on_top,
        )
    };
    let pet_window_dimensions = pet_physical_dimensions(pet_dimensions, &monitors, last_position);
    let default_area = default_activity_area(&monitors);
    let activity_area = custom_activity_area
        .and_then(|area| normalize_activity_area(area, default_area, pet_window_dimensions))
        .unwrap_or(default_area);
    let position = last_position
        .filter(|point| point_visible(*point, pet_window_dimensions, &monitors))
        .unwrap_or_else(|| initial_pet_position(activity_area, pet_window_dimensions));
    let position = clamp_to_visible_work_area(position, pet_window_dimensions, &monitors);

    resize_and_place_pet_window(app, position, pet_dimensions)?;
    if let Some(window) = app.get_webview_window(WINDOW) {
        window
            .set_always_on_top(always_on_top)
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

pub(crate) fn relocate(app: &AppHandle, state: &PreferencesState) -> Result<(), String> {
    let monitors = collect_monitors(app)?;
    let (settings_snapshot, position, pet_dimensions) = {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        let pet_dimensions = settings.pet_size.logical_dimensions();
        let pet_window_dimensions =
            pet_physical_dimensions(pet_dimensions, &monitors, settings.last_position);
        let default_area = default_activity_area(&monitors);
        settings.custom_activity_area = settings
            .custom_activity_area
            .and_then(|area| normalize_activity_area(area, default_area, pet_window_dimensions));
        let activity_area = settings.custom_activity_area.unwrap_or(default_area);
        let position = clamp_to_visible_work_area(
            initial_pet_position(activity_area, pet_window_dimensions),
            pet_window_dimensions,
            &monitors,
        );
        settings.pet_visible = true;
        settings.last_position = Some(position);
        (settings.clone(), position, pet_dimensions)
    };

    resize_and_place_pet_window(app, position, pet_dimensions)?;
    if let Some(window) = app.get_webview_window(WINDOW) {
        window.show().map_err(|err| err.to_string())?;
    }
    save_settings(app, &settings_snapshot)
}

pub(crate) fn create_window(app: &tauri::App) -> Result<(), String> {
    let settings = app
        .state::<PreferencesState>()
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    let pet_dimensions = settings.pet_size.logical_dimensions();
    let monitors = collect_monitors(app.handle())?;
    let default_area = default_activity_area(&monitors);
    let pet_window_dimensions =
        pet_physical_dimensions(pet_dimensions, &monitors, settings.last_position);
    let activity_area = settings.custom_activity_area.unwrap_or(default_area);
    let position = settings
        .last_position
        .filter(|point| point_visible(*point, pet_window_dimensions, &monitors))
        .unwrap_or_else(|| initial_pet_position(activity_area, pet_window_dimensions));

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
        .accept_first_mouse(true)
        .build()
        .map_err(|err| err.to_string())?;

    move_pet_window_to(app.handle(), position)?;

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
