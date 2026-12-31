//! Opening the running app again on macOS, from Finder or Launchpad. The system does not start
//! a second process then, it sends an event to the first, which winit does not pass on.
#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_foundation::NSAppleEventManager;

/// `kCoreEventClass` and `kAEReopenApplication`.
const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
const REOPEN: u32 = u32::from_be_bytes(*b"rapp");

define_class!(
    // SAFETY: NSObject may be subclassed freely, and the class has no `Drop`.
    #[unsafe(super = NSObject)]
    #[ivars = Box<dyn Fn()>]
    struct Reopen;

    impl Reopen {
        // SAFETY: the signature of an Apple event handler.
        #[unsafe(method(reopen:withReply:))]
        fn reopen(&self, _event: &AnyObject, _reply: &AnyObject) {
            (self.ivars())();
        }
    }
);

/// Calls `show` whenever the app is opened again. Has to run in the event loop: the launch of
/// the application installs a handler of its own.
pub fn on_reopen(show: impl Fn() + 'static) {
    let handler = Reopen::alloc().set_ivars(Box::new(show));
    // SAFETY: the initializer of NSObject; then a handler with the selector it implements. The
    // manager does not retain it, so it is never released.
    unsafe {
        let handler: Retained<Reopen> = msg_send![super(handler), init];
        let handler = Retained::into_raw(handler);
        let _: () = msg_send![
            &NSAppleEventManager::sharedAppleEventManager(),
            setEventHandler: handler,
            andSelector: sel!(reopen:withReply:),
            forEventClass: CORE_EVENT,
            andEventID: REOPEN,
        ];
    }
}
