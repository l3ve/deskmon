use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

// Revocation and final tool commits share an order so revocation cannot return
// before a concurrent commit finishes.
static COMMIT_LOCK: Mutex<()> = Mutex::new(());
pub(super) fn cancel(cancel: &CancellationToken) {
    let _guard = COMMIT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cancel.cancel();
}
pub(super) fn with_commit<T>(
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
    commit: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let _guard = COMMIT_LOCK.lock().map_err(|_| "工具提交暂不可用")?;
    if cancel.is_cancelled() || permission_cancel.is_cancelled() {
        return Err("工具执行已取消");
    }
    commit()
}
