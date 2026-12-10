//! Quitting on macOS goes through the window's close, so the UI saves what
//! waits for a pause and asks about what quitting would lose (`quit.ts`).
//!
//! AppKit's own Quit (`terminate:`, the predefined menu item) ends the
//! process without telling the window, and tao has no
//! `applicationShouldTerminate:` to hold it. So the app menu's Quit is an
//! item of DataBrain's ([`QUIT_MENU_ID`]), and the quit Apple Event (the
//! Dock's Quit, logging out, `osascript -e 'quit app "DataBrain"'`) is
//! answered here ([`install`]): both ask the window to close.

// Calls into Objective-C (the Apple Event manager): each unsafe block says why it holds.
#![allow(unsafe_code)]

use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{AllocAnyThread, class, define_class, msg_send, sel};

/// The app menu's Quit item.
pub(crate) const QUIT_MENU_ID: &str = "databrain-quit";

/// `kCoreEventClass` and `kAEQuitApplication` ('aevt', 'quit').
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");

static ON_QUIT: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Drop isn't implemented.
    #[unsafe(super(NSObject))]
    #[name = "DataBrainQuitHandler"]
    struct QuitHandler;

    unsafe impl NSObjectProtocol for QuitHandler {}

    impl QuitHandler {
        /// The quit Apple Event: the window is asked to close instead of the
        /// process ending here. No error goes back: with nothing to ask the
        /// app quits after saving and a logout goes on; when the UI asks,
        /// macOS gives up waiting after a while and cancels the logout
        /// ("DataBrain failed to quit"), and answering doesn't resume it.
        #[unsafe(method(handleQuit:withReplyEvent:))]
        fn handle_quit(&self, _event: &AnyObject, _reply: &AnyObject) {
            if let Some(f) = ON_QUIT.get() {
                f();
            }
        }
    }
);

/// Answer the quit Apple Event with `on_quit`. Call once the app has
/// finished launching: AppKit installs its own handler while it launches,
/// which this one replaces.
pub(crate) fn install(on_quit: impl Fn() + Send + Sync + 'static) {
    if ON_QUIT.set(Box::new(on_quit)).is_err() {
        return;
    }
    // SAFETY: plain `init` of an NSObject subclass without ivars.
    let handler: Retained<QuitHandler> = unsafe { msg_send![QuitHandler::alloc(), init] };
    // SAFETY: `sharedAppleEventManager` returns the process's manager
    // (never nil); the handler answers the selector with the
    // (NSAppleEventDescriptor, NSAppleEventDescriptor) arguments it takes,
    // and the event class and ID are FourCharCodes (u32).
    unsafe {
        let manager: *mut AnyObject = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let _: () = msg_send![
            manager,
            setEventHandler: &*handler,
            andSelector: sel!(handleQuit:withReplyEvent:),
            forEventClass: CORE_EVENT_CLASS,
            andEventID: QUIT_APPLICATION
        ];
    }
    // The manager doesn't retain its handlers: this one lives as long as the app.
    std::mem::forget(handler);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quit_event_codes_are_apples() {
        // kCoreEventClass and kAEQuitApplication in AE/AppleEvents.h.
        assert_eq!(CORE_EVENT_CLASS, 0x6165_7674);
        assert_eq!(QUIT_APPLICATION, 0x7175_6974);
    }
}
