use super::{Countdown, CountdownSnapshot};
use crate::{
    notifications::{self, PetNotificationTone},
    platform::now_ms,
    settings::PreferencesState,
};
use std::{sync::Mutex, thread, time::Duration};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Default)]
pub(crate) struct CountdownDesktop {
    countdown: Mutex<Countdown>,
}

pub(crate) enum Change {
    Lifecycle,
    Tick,
}

type OnChange = fn(&AppHandle, &CountdownSnapshot, Change) -> Result<(), String>;

pub(crate) fn start(
    app: &AppHandle,
    minutes: u64,
    on_change: OnChange,
) -> Result<CountdownSnapshot, String> {
    let state = app.state::<CountdownDesktop>();
    let (countdown_id, snapshot) = {
        let mut countdown = state
            .countdown
            .lock()
            .map_err(|_| "countdown lock poisoned")?;
        let countdown_id = countdown.start(minutes, now_ms());
        (countdown_id, countdown.snapshot(now_ms()))
    };
    if let Some(countdown_id) = countdown_id {
        publish_countdown_change(app, &snapshot, on_change)?;
        spawn_countdown_worker(app.clone(), countdown_id, on_change);
    }
    Ok(snapshot)
}

pub(crate) fn cancel(app: &AppHandle, on_change: OnChange) -> Result<CountdownSnapshot, String> {
    let state = app.state::<CountdownDesktop>();
    let (changed, snapshot) = {
        let mut countdown = state
            .countdown
            .lock()
            .map_err(|_| "countdown lock poisoned")?;
        let changed = countdown.cancel();
        (changed, countdown.snapshot(now_ms()))
    };
    if changed {
        publish_countdown_change(app, &snapshot, on_change)?;
    }
    Ok(snapshot)
}

fn publish_countdown_change(
    app: &AppHandle,
    snapshot: &CountdownSnapshot,
    on_change: OnChange,
) -> Result<(), String> {
    on_change(app, snapshot, Change::Lifecycle)?;
    app.emit("deskmon-countdown-changed", snapshot)
        .map_err(|err| err.to_string())
}

fn spawn_countdown_worker(app: AppHandle, countdown_id: u64, on_change: OnChange) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        let Some(state) = app.try_state::<CountdownDesktop>() else {
            break;
        };
        let snapshot = {
            let countdown = match state.countdown.lock() {
                Ok(countdown) => countdown,
                Err(_) => break,
            };
            if countdown.active_id() != Some(countdown_id) {
                break;
            }
            countdown.snapshot(now_ms())
        };

        if snapshot.remaining_seconds > 0 {
            let _ = on_change(&app, &snapshot, Change::Tick);
            let _ = app.emit("deskmon-countdown-changed", &snapshot);
            continue;
        }

        let (completed_minutes, completed_snapshot) = {
            let mut countdown = match state.countdown.lock() {
                Ok(countdown) => countdown,
                Err(_) => break,
            };
            let minutes = countdown.complete(countdown_id);
            (minutes, countdown.snapshot(now_ms()))
        };
        if let Some(minutes) = completed_minutes {
            let _ = publish_countdown_change(&app, &completed_snapshot, on_change);
            let _ = notifications::dispatch(
                &app,
                Some("Deskmon".into()),
                format!("{minutes} 分钟倒计时结束啦"),
                PetNotificationTone::Normal,
            );
        }
        break;
    });
}

pub(crate) fn configured_minutes(app: &AppHandle) -> Result<u64, String> {
    app.state::<PreferencesState>()
        .read(|settings| settings.countdown.minutes)
}

pub(crate) fn snapshot(app: &AppHandle) -> CountdownSnapshot {
    let state = app.state::<CountdownDesktop>();
    state
        .countdown
        .lock()
        .map(|countdown| countdown.snapshot(now_ms()))
        .unwrap_or_else(|_| Countdown::default().snapshot(now_ms()))
}
