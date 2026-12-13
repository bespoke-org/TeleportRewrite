//! IOKit delivers power messages on the calling thread's run loop.
use core_foundation::{
    base::TCFType,
    runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopSource, CFRunLoopSourceRef},
};
use std::{cell::Cell, ffi::c_void, ptr};

/// Power transitions that require a fresh network sample. A request
/// for permission to sleep can be cancelled, so it produces no event.
pub(super) enum Event {
    Sleep,
    Wake,
}

// IOKit/IOMessage.h and IOKit/pwr_mgt/IOPMLib.h
const CAN_SYSTEM_SLEEP: u32 = 0xe000_0270;
const SYSTEM_WILL_SLEEP: u32 = 0xe000_0280;
const SYSTEM_HAS_POWERED_ON: u32 = 0xe000_0300;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IORegisterForSystemPower(
        context: *mut c_void,
        port: *mut *mut c_void,
        callback: unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void),
        notifier: *mut u32,
    ) -> u32;
    fn IOAllowPowerChange(connection: u32, id: isize) -> i32;
    fn IODeregisterForSystemPower(notifier: *mut u32) -> i32;
    fn IOServiceClose(connection: u32) -> i32;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> CFRunLoopSourceRef;
    fn IONotificationPortDestroy(port: *mut c_void);
}

/// Owns the IOKit handles, including any acquired before registration failed.
#[derive(Default)]
struct Registration {
    connection: u32,
    notifier: u32,
    port: *mut c_void,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: these are the handles returned by IORegisterForSystemPower.
        // Release the notifier before closing the connection and destroying the port.
        unsafe {
            if self.connection != 0 {
                IODeregisterForSystemPower(&mut self.notifier);
                IOServiceClose(self.connection);
            }
            if !self.port.is_null() {
                IONotificationPortDestroy(self.port);
            }
        }
    }
}

/// IOKit needs the callback context before it returns the connection handle.
/// The cell lets us fill in that handle without moving the context.
struct Context<'a> {
    connection: Cell<u32>,
    notify: &'a dyn Fn(Event),
}

/// Acknowledge sleep requests and forward only confirmed transitions.
///
/// # Safety
/// IOKit must invoke this on the registering thread with a live [`Context`]
/// and the message argument from the same registration.
unsafe extern "C" fn power_changed(
    context: *mut c_void,
    _: u32,
    message: u32,
    argument: *mut c_void,
) {
    // SAFETY: with_notifications keeps the context alive until deregistration.
    let context = unsafe { &*context.cast::<Context<'_>>() };
    match message {
        CAN_SYSTEM_SLEEP | SYSTEM_WILL_SLEEP => {
            // SAFETY: both messages supply an acknowledgment ID. Never delay sleep.
            unsafe { IOAllowPowerChange(context.connection.get(), argument as isize) };
            if message == SYSTEM_WILL_SLEEP {
                (context.notify)(Event::Sleep);
            }
        }
        SYSTEM_HAS_POWERED_ON => (context.notify)(Event::Wake),
        _ => {}
    }
}

/// Deliver events while `run` drives this thread's default run loop.
/// The subscription ends before this function returns, so `notify` can borrow local state.
pub(super) fn with_notifications(
    notify: impl Fn(Event),
    run: impl FnOnce(),
) -> Result<(), &'static str> {
    let context = Context {
        connection: Cell::new(0),
        notify: &notify,
    };
    // Declared last so registration drops before the callback context on every exit.
    let mut power = Registration::default();
    // SAFETY: callbacks run only on this thread, after the source is added below.
    // The context stays in place until the port is destroyed.
    power.connection = unsafe {
        IORegisterForSystemPower(
            ptr::from_ref(&context).cast_mut().cast(),
            &mut power.port,
            power_changed,
            &mut power.notifier,
        )
    };
    if power.connection == 0 || power.port.is_null() {
        return Err("could not register for IOKit power notifications");
    }
    context.connection.set(power.connection);
    // SAFETY: the port owns the source. Retain it for the duration of the loop.
    let raw = unsafe { IONotificationPortGetRunLoopSource(power.port) };
    if raw.is_null() {
        return Err("could not get the IOKit power event source");
    }
    let source = unsafe { CFRunLoopSource::wrap_under_get_rule(raw) };
    let run_loop = CFRunLoop::get_current();
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(&source, mode);
    run();
    run_loop.remove_source(&source, mode);
    Ok(())
}
