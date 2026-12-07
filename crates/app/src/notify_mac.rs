//! Desktop notifications on macOS, posted as DataBrain (UserNotifications).
//!
//! `osascript`'s `display notification` posts as Script Editor, so a click
//! on it opened Script Editor. Posted from the app's bundle (the app, or the
//! background runner beside it in `Contents/MacOS`), a notification is
//! DataBrain's: a click starts or brings up the app, whose delegate
//! ([`install_click_handler`]) is told which job run it was about.
//!
//! macOS takes a process for its app only when it runs the bundle's own
//! executable: the background runner does (`databrain-jobs` starts
//! `Contents/MacOS/databrain jobs tick`); another binary in the bundle is
//! refused ("Notifications are not allowed for this application"), as is an
//! app run from outside the usual places (a copy in /tmp). Those fall back
//! to `osascript` too.
//!
//! Outside an app bundle (`cargo run`, `npm run tauri dev`) there is no
//! notification center for the process (asking for it raises an exception):
//! [`post`] says [`Posted::Unavailable`] and the caller uses `osascript`.

// Calls into Objective-C (UserNotifications): each unsafe block says why it holds.
#![allow(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, define_class, msg_send};
use objc2_foundation::{NSBundle, NSDictionary, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
    UNNotificationResponse, UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use crate::background::JobRunRef;

/// How long the notification center may take to answer (settings, posting).
const CENTER_WAIT: Duration = Duration::from_secs(5);

const JOB_KEY: &str = "job_id";
const RUN_KEY: &str = "run_id";

/// What [`post`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Posted {
    Shown,
    /// The user turned DataBrain's notifications off (or said no when asked).
    Refused,
    /// No notification center here (not in an app bundle), or it failed:
    /// the caller falls back to `osascript`.
    Unavailable,
}

/// Running from inside `DataBrain.app` (the app or a binary beside it).
fn in_app_bundle() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
}

/// The user's choice for DataBrain's notifications; `None` when the center
/// didn't answer in time.
fn authorization(center: &UNUserNotificationCenter) -> Option<UNAuthorizationStatus> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |s: std::ptr::NonNull<UNNotificationSettings>| {
        // SAFETY: the center hands a valid settings object for the call.
        let _ = tx.send(unsafe { s.as_ref() }.authorizationStatus());
    });
    center.getNotificationSettingsWithCompletionHandler(&done);
    rx.recv_timeout(CENTER_WAIT).ok()
}

/// The answer to [`ask`].
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Allowed,
    /// "Don't Allow".
    Refused,
    /// No answer in time (the prompt stays until the user answers it).
    Unanswered,
    /// macOS doesn't let this process ask ("Notifications are not allowed
    /// for this application": a binary that isn't the bundle's executable,
    /// or an app outside the usual places, such as a copy in /tmp).
    CantAsk(String),
}

/// Ask once (macOS shows "DataBrain would like to send notifications").
/// `wait`: how long to wait for the answer.
fn ask(center: &UNUserNotificationCenter, wait: Duration) -> Answer {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |granted: Bool, e: *mut NSError| {
        // SAFETY: a non-null error is a valid NSError for the call.
        let error = unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(match (granted.as_bool(), error) {
            (true, _) => Answer::Allowed,
            (false, None) => Answer::Refused,
            (false, Some(e)) => Answer::CantAsk(e),
        });
    });
    center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &done);
    rx.recv_timeout(wait).unwrap_or(Answer::Unanswered)
}

/// This process asked already: while the prompt is unanswered, later
/// notifications don't wait for it again.
static ASKED: AtomicBool = AtomicBool::new(false);

/// The job run a notification is about, as `userInfo`.
fn user_info(run: &JobRunRef) -> Retained<NSDictionary> {
    let keys = [NSString::from_str(JOB_KEY), NSString::from_str(RUN_KEY)];
    let values = [NSString::from_str(&run.job_id), NSString::from_str(&run.run_id.to_string())];
    let d = NSDictionary::<NSString, NSString>::from_slices(&[&*keys[0], &*keys[1]], &[&*values[0], &*values[1]]);
    // SAFETY: an NSDictionary of strings is an NSDictionary of objects.
    unsafe { Retained::cast_unchecked(d) }
}

/// The job run in a notification's `userInfo` ([`user_info`]).
fn run_of(info: &NSDictionary) -> Option<JobRunRef> {
    let get = |k: &str| -> Option<String> {
        let key = NSString::from_str(k);
        // The dictionary's keys are objects; an NSString is one.
        let key: &AnyObject = &key;
        let v = info.objectForKey(key)?;
        v.downcast::<NSString>().ok().map(|s| s.to_string())
    };
    Some(JobRunRef { job_id: get(JOB_KEY)?, run_id: get(RUN_KEY)?.parse().ok()? })
}

/// Post a notification as DataBrain; `run`: the job run a click opens.
/// `ask_wait`: how long to wait for the user's answer when DataBrain hasn't
/// asked to send notifications yet.
pub fn post(title: &str, body: &str, run: Option<&JobRunRef>, ask_wait: Duration) -> Posted {
    if !in_app_bundle() {
        return Posted::Unavailable;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    match authorization(&center) {
        None => return Posted::Unavailable,
        Some(UNAuthorizationStatus::Denied) => return Posted::Refused,
        // Asked already and not answered yet: as before, Script Editor's.
        Some(UNAuthorizationStatus::NotDetermined) if ASKED.load(Ordering::Relaxed) => return Posted::Unavailable,
        Some(UNAuthorizationStatus::NotDetermined) => {
            ASKED.store(true, Ordering::Relaxed);
            match ask(&center, ask_wait) {
                Answer::Allowed => {}
                Answer::Refused => {
                    tracing::info!("notifications: the user didn't allow them");
                    return Posted::Refused;
                }
                // Not lost meanwhile: Script Editor's, as before.
                Answer::Unanswered => {
                    tracing::info!("notifications: no answer to the prompt yet");
                    return Posted::Unavailable;
                }
                Answer::CantAsk(e) => {
                    tracing::warn!("notifications can't be asked for: {e}");
                    return Posted::Unavailable;
                }
            }
        }
        Some(_) => {}
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    if let Some(run) = run {
        // SAFETY: userInfo holds property-list values (strings here).
        unsafe { content.setUserInfo(&user_info(run)) };
        // One group per job in Notification Center.
        content.setThreadIdentifier(&NSString::from_str(&run.job_id));
    }
    let id = NSString::from_str(&format!("databrain-{}", uuid::Uuid::new_v4()));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |e: *mut NSError| {
        // SAFETY: a non-null error is a valid NSError for the call.
        let _ = tx.send(unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string()));
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
    match rx.recv_timeout(CENTER_WAIT) {
        Ok(None) => Posted::Shown,
        Ok(Some(e)) => {
            tracing::warn!("notification not posted: {e}");
            Posted::Unavailable
        }
        // Posted, the answer late: don't show it twice.
        Err(_) => Posted::Shown,
    }
}

/// Ask now whether DataBrain may send notifications, when it hasn't yet
/// (turning on the background runner: its failures are told while the user
/// may be away, too late to answer). Doesn't wait for the answer.
pub fn ask_ahead() {
    if !in_app_bundle() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    if authorization(&center) == Some(UNAuthorizationStatus::NotDetermined) && !ASKED.swap(true, Ordering::Relaxed) {
        let _ = ask(&center, Duration::ZERO);
    }
}

/// What a click on a notification calls, with the job run it was about.
static ON_CLICK: OnceLock<Box<dyn Fn(JobRunRef) + Send + Sync>> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Drop isn't implemented.
    #[unsafe(super(NSObject))]
    #[name = "DataBrainNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// Shown also while DataBrain is the active app (a run that ended
        /// while its window was behind another of the app's).
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(&self, _center: &UNUserNotificationCenter, _n: &UNNotification, done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
            done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
            let info = response.notification().request().content().userInfo();
            if let (Some(run), Some(f)) = (run_of(&info), ON_CLICK.get()) {
                f(run);
            }
            done.call(());
        }
    }
);

/// In the app, before it has finished launching (so a click that starts it
/// is delivered): a click on a DataBrain notification calls `on_click` with
/// its job run. Nothing outside an app bundle.
pub fn install_click_handler(on_click: impl Fn(JobRunRef) + Send + Sync + 'static) {
    if !in_app_bundle() || ON_CLICK.set(Box::new(on_click)).is_err() {
        return;
    }
    // SAFETY: plain `init` of an NSObject subclass without ivars.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The center keeps a weak reference: the delegate lives as long as the app.
    std::mem::forget(delegate);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notification's job run survives the trip through `userInfo`;
    /// a notification without one (or with a broken run id) opens nothing.
    #[test]
    fn job_run_round_trips_through_user_info() {
        let run = JobRunRef { job_id: "job-1".into(), run_id: 42 };
        assert_eq!(run_of(&user_info(&run)), Some(run));
        let bad = NSDictionary::<NSString, NSString>::from_slices(
            &[&*NSString::from_str(JOB_KEY), &*NSString::from_str(RUN_KEY)],
            &[&*NSString::from_str("j"), &*NSString::from_str("x")],
        );
        // SAFETY: an NSDictionary of strings is an NSDictionary of objects.
        assert_eq!(run_of(&*unsafe { Retained::cast_unchecked::<NSDictionary>(bad) }), None);
        assert_eq!(run_of(&NSDictionary::new()), None);
    }

    /// The test binary isn't in an app bundle: no notification center is
    /// asked for (it would raise), and the caller falls back.
    #[test]
    fn outside_an_app_bundle_falls_back() {
        assert!(!in_app_bundle());
        assert_eq!(post("t", "b", None, Duration::ZERO), Posted::Unavailable);
    }
}
