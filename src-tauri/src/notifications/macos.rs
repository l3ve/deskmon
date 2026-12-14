use super::{
    requests::{RequestNotificationActivation, REQUEST_NOTIFICATION_PREFIX},
    OpenNotificationRequest, RequestNotificationTarget,
};
use block2::{DynBlock, RcBlock};
use dispatch2::DispatchQueue;
use objc2::{
    define_class, msg_send, rc::Retained, runtime::ProtocolObject, AnyThread, DefinedClass,
    MainThreadMarker,
};
use objc2_foundation::{
    ns_string, NSBundle, NSError, NSObject, NSObjectProtocol, NSOperatingSystemVersion,
    NSProcessInfo, NSString,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use std::{cell::OnceCell, sync::mpsc, time::Duration};
use tauri::AppHandle;

const COUNTDOWN_NOTIFICATION_PREFIX: &str = "deskmon.countdown:";

thread_local! {
    // UNUserNotificationCenter holds its delegate weakly.
    static DELEGATE: OnceCell<Retained<RequestNotificationDelegate>> = const { OnceCell::new() };
}

struct DelegateState {
    app: AppHandle,
    launch: u128,
    open_request: OpenNotificationRequest,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "DeskmonRequestNotificationDelegate"]
    // objc2 cannot register inline ivars with the u128 launch token's 16-byte alignment.
    #[ivars = Box<DelegateState>]
    struct RequestNotificationDelegate;

    unsafe impl NSObjectProtocol for RequestNotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for RequestNotificationDelegate {
        #[allow(non_snake_case)]
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn userNotificationCenter_willPresentNotification_withCompletionHandler(
            &self,
            _center: &UNUserNotificationCenter,
            notification: &UNNotification,
            complete: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let identifier = notification.request().identifier().to_string();
            let options = if identifier.starts_with(REQUEST_NOTIFICATION_PREFIX)
                || identifier.starts_with(COUNTDOWN_NOTIFICATION_PREFIX)
            {
                foreground_alert_options()
            } else {
                UNNotificationPresentationOptions::empty()
            };
            complete.call((options,));
        }

        #[allow(non_snake_case)]
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            complete: &DynBlock<dyn Fn()>,
        ) {
            let identifier = response.notification().request().identifier();
            let clicked = response.actionIdentifier().isEqualToString(
                // SAFETY: UserNotifications exports this immutable NSString constant.
                unsafe { UNNotificationDefaultActionIdentifier },
            );
            let state = self.ivars();
            let activation = RequestNotificationActivation::from_response(
                &identifier.to_string(),
                state.launch,
                clicked,
            );
            if let Some(activation) = activation {
                let target = match activation {
                    RequestNotificationActivation::Open(target) => Some(target),
                    RequestNotificationActivation::Expired => None,
                };
                let app = state.app.clone();
                let open_request = state.open_request;
                // Dispatch asynchronously even when AppKit invokes this on the
                // main thread during launch. Tauri must finish initializing first.
                DispatchQueue::main().exec_async(move || {
                    if let Err(error) = open_request(app, target) {
                        eprintln!("无法打开通知关联的 AI 对话: {error}");
                    }
                });
            }
            complete.call(());
        }
    }
);

pub(super) fn register(
    app: &AppHandle,
    open_request: OpenNotificationRequest,
) -> Result<(), String> {
    let _main_thread = MainThreadMarker::new().ok_or("系统通知需要在主线程初始化")?;
    // UserNotifications requires a real application bundle. CLI and tauri dev
    // binaries have no Notification Center app registration.
    if !has_notification_bundle() {
        return Ok(());
    }

    DELEGATE.with(|slot| {
        let delegate = slot.get_or_init(|| {
            let delegate =
                RequestNotificationDelegate::alloc().set_ivars(Box::new(DelegateState {
                    app: app.clone(),
                    launch: rand::random(),
                    open_request,
                }));
            // SAFETY: Initialize the NSObject subclass after setting its Rust ivars.
            unsafe { msg_send![super(delegate), init] }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
    });
    Ok(())
}

fn has_notification_bundle() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundlePath().to_string().ends_with(".app") && bundle.bundleIdentifier().is_some()
}

pub(super) fn post_countdown(id: u64, title: &str, text: &str) -> Result<(), String> {
    if !has_notification_bundle() {
        return Err("当前运行方式无法发送 macOS 系统通知".into());
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(text));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&format!("{COUNTDOWN_NOTIFICATION_PREFIX}{id}")),
        &content,
        None,
    );
    let (sender, receiver) = mpsc::sync_channel(1);
    let complete = RcBlock::new(move |error: *mut NSError| {
        let _ = sender.try_send(error.is_null());
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(&request, Some(&complete));
    match receiver.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => Ok(()),
        Ok(false) => Err("macOS 未接受倒计时系统通知".into()),
        Err(_) => Err("等待 macOS 系统通知响应超时".into()),
    }
}

pub(super) fn post(target: RequestNotificationTarget) {
    let Some(launch) = DELEGATE.with(|slot| slot.get().map(|delegate| delegate.ivars().launch))
    else {
        return;
    };
    let identifier = target.notification_identifier(launch);
    // The OS remembers its authorization decision. Ask at delivery time so
    // application launch needs no permission prompt.
    let authorization = RcBlock::new(move |granted: objc2::runtime::Bool, _error: *mut NSError| {
        if granted.as_bool() {
            post_authorized(&identifier);
        }
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &authorization,
        );
}

fn post_authorized(identifier: &str) {
    let content = UNMutableNotificationContent::new();
    content.setBody(ns_string!("Deskmon 有操作需要确认"));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(identifier),
        &content,
        None,
    );
    let complete = RcBlock::new(|error: *mut NSError| {
        if !error.is_null() {
            eprintln!("macOS 未能显示待处理请求的系统通知");
        }
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(&request, Some(&complete));
}

fn foreground_alert_options() -> UNNotificationPresentationOptions {
    let banner_options_available =
        NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
            majorVersion: 11,
            minorVersion: 0,
            patchVersion: 0,
        });
    if banner_options_available {
        UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List
    } else {
        #[allow(deprecated)]
        UNNotificationPresentationOptions::Alert
    }
}

#[cfg(test)]
mod tests {
    use super::RequestNotificationDelegate;
    use objc2::ClassType;

    #[test]
    fn registers_request_notification_delegate_class() {
        let class = RequestNotificationDelegate::class();
        assert_eq!(class.name(), c"DeskmonRequestNotificationDelegate");
    }
}
