use super::{compare, import, CompareError, Comparison};
use crate::platform::show_window_in_front;
use serde::Serialize;
use std::{path::PathBuf, sync::Mutex};
use tauri::{
    AppHandle, DragDropEvent, Emitter, Manager, State, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent,
};

const WINDOW: &str = "content-comparison";
const DROP_EVENT: &str = "deskmon-comparison-drop";

#[derive(Default)]
pub(crate) struct Drops(Mutex<DropState>);

#[derive(Default)]
struct DropState {
    next_id: u32,
    pending: Option<PendingDrop>,
}

struct PendingDrop {
    id: u32,
    path: Result<PathBuf, &'static str>,
}

#[derive(Clone, Serialize)]
struct DropEvent {
    id: u32,
    x: f64,
    y: f64,
}

pub(crate) fn open(app: &AppHandle) -> Result<(), String> {
    let window = match app.get_webview_window(WINDOW) {
        Some(window) => window,
        None => WebviewWindowBuilder::new(
            app,
            WINDOW,
            WebviewUrl::App(format!("index.html#{WINDOW}").into()),
        )
        .title("内容对比")
        .inner_size(1000.0, 640.0)
        .min_inner_size(620.0, 420.0)
        .center()
        .visible(false)
        .build()
        .map_err(|error| error.to_string())?,
    };
    show_window_in_front(&window)
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() != WINDOW {
        return;
    }
    let state = window.state::<Drops>();
    if matches!(event, WindowEvent::Destroyed) {
        if let Ok(mut state) = state.0.lock() {
            state.pending = None;
        }
        return;
    }
    let WindowEvent::DragDrop(DragDropEvent::Drop { paths, position }) = event else {
        return;
    };
    let id = {
        let Ok(mut state) = state.0.lock() else {
            return;
        };
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        let path = match paths.as_slice() {
            [path] => Ok(path.clone()),
            _ => Err("每次只能拖入一个文本文件"),
        };
        state.pending = Some(PendingDrop { id, path });
        id
    };
    let _ = window.emit_to(
        WINDOW,
        DROP_EVENT,
        DropEvent {
            id,
            x: position.x,
            y: position.y,
        },
    );
}

#[tauri::command]
pub(crate) async fn content_comparison_import(
    window: WebviewWindow,
    drops: State<'_, Drops>,
    id: u32,
) -> Result<String, String> {
    if window.label() != WINDOW {
        return Err("请在内容对比窗口拖入文件".into());
    }
    let path = {
        let mut state = drops.0.lock().map_err(|_| "无法接收文件")?;
        match state.pending.as_ref() {
            Some(pending) if pending.id == id => state.pending.take().map(|drop| drop.path),
            _ => None,
        }
    }
    .ok_or("此次拖放已失效，请重新拖入文件")??;
    tauri::async_runtime::spawn_blocking(move || import::read_text(&path).map_err(String::from))
        .await
        .map_err(|_| "无法读取文件".to_owned())?
}

#[tauri::command]
pub(crate) async fn content_comparison_compare(
    window: WebviewWindow,
    left: String,
    right: String,
) -> Result<Comparison, CompareError> {
    if window.label() != WINDOW {
        return Err(CompareError {
            side: None,
            message: "请在内容对比窗口操作",
        });
    }
    tauri::async_runtime::spawn_blocking(move || compare(&left, &right))
        .await
        .map_err(|_| CompareError {
            side: None,
            message: "无法对比文本，请重试",
        })?
}
