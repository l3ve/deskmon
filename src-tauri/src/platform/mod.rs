pub(crate) mod atomic_file;
#[cfg(target_os = "macos")]
pub(crate) mod bash;
pub(crate) mod clipboard;
pub(crate) mod dialogs;

use std::{
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, WebviewWindow};
use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

pub(crate) fn paste_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::SUPER), Code::KeyV)
}

// Carbon events can outlive unregister. Every native registration gets a unique
// ID so an old event can never resolve to a newly registered handler.
pub(crate) fn registration_shortcut(mut shortcut: Shortcut) -> Result<Shortcut, String> {
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    shortcut.id = NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| "全局快捷键注册次数已达上限，请重启 Deskmon")?;
    Ok(shortcut)
}

pub(crate) async fn on_main_thread<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(AppHandle) -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    let handle = app.clone();
    handle
        .run_on_main_thread(move || {
            let _ = tx.try_send(f(app));
        })
        .map_err(|e| e.to_string())?;
    rx.recv().await.ok_or_else(|| "主线程任务已取消".into())
}

pub(crate) fn show_window_in_front(window: &WebviewWindow) -> Result<(), String> {
    window.show().map_err(|err| err.to_string())?;
    let _ = window.unminimize();
    window.set_focus().map_err(|err| err.to_string())?;

    #[cfg(target_os = "macos")]
    {
        window
            .set_always_on_top(true)
            .map_err(|err| err.to_string())?;
        window.set_focus().map_err(|err| err.to_string())?;
        let window = window.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(240));
            let _ = window.set_always_on_top(false);
        });
    }

    Ok(())
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn continuous_time_ms() -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // Darwin's raw monotonic clock continues through system sleep.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut time) } == 0 {
            return time
                .tv_sec
                .checked_mul(1000)?
                .checked_add(time.tv_nsec / 1_000_000);
        }
    }
    None
}
