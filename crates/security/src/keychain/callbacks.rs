#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use corefoundation::api as cf;
use corefoundation::base::CFTypeRef;
use corefoundation::runloop::{self, RetainedRunLoop, RunLoop};
use darwin::dispatch::queue;

use super::{OSStatus, PARAM, SUCCESS};

const DUPLICATE_CALLBACK: OSStatus = -25297;
const INVALID_CALLBACK: OSStatus = -25298;
const ALLOCATE: OSStatus = -108;

#[repr(C)]
pub struct CallbackInfo {
    pub version: u32,
    pub item: CFTypeRef,
    pub keychain: CFTypeRef,
    pub pid: i32,
}

pub type Callback = unsafe extern "C" fn(u32, *mut CallbackInfo, *mut c_void) -> OSStatus;

struct Registration {
    callback: Callback,
    mask: u32,
    context: usize,
    run_loop: RetainedRunLoop,
    active: bool,
}

static CALLBACKS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn notification_queue() -> u64 {
    static QUEUE: OnceLock<u64> = OnceLock::new();
    *QUEUE.get_or_init(|| queue::create_serial("com.apple.security.keychain-notification-queue"))
}

/// Register on the calling thread's run loop. The callback address must stay
/// callable until notifications already queued for it have finished.
pub unsafe extern "C" fn SecKeychainAddCallback(
    callback: Option<Callback>,
    mask: u32,
    context: *mut c_void,
) -> OSStatus {
    let Some(callback) = callback else {
        return PARAM;
    };
    let run_loop = runloop::current();
    {
        let mut registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
        if registrations
            .iter()
            .any(|entry| std::ptr::fn_addr_eq(entry.callback, callback))
        {
            return DUPLICATE_CALLBACK;
        }
        if registrations.try_reserve(1).is_err() {
            return ALLOCATE;
        }
        registrations.push(Registration {
            callback,
            mask,
            context: context as usize,
            run_loop: RetainedRunLoop::new(Arc::clone(&run_loop)),
            active: false,
        });
    }

    // The registration owns the run loop. The timer refers to it weakly so
    // removing an unused registration from a departed thread frees the loop.
    let timer = runloop::new_timer_with_context(
        Duration::ZERO,
        None,
        activate,
        Arc::new(Arc::downgrade(&run_loop)),
    );
    run_loop.add_timer(&timer, runloop::DEFAULT_MODE);
    SUCCESS
}

pub unsafe extern "C" fn SecKeychainRemoveCallback(callback: Option<Callback>) -> OSStatus {
    let Some(callback) = callback else {
        return PARAM;
    };
    let removed = {
        let mut registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
        registrations
            .iter()
            .position(|entry| std::ptr::fn_addr_eq(entry.callback, callback))
            .map(|index| registrations.remove(index))
    };
    // A run loop's teardown can release callbacks, so drop it outside the lock.
    match removed {
        Some(_) => SUCCESS,
        None => INVALID_CALLBACK,
    }
}

fn remove_fired_timer(run_loop: &Arc<RunLoop>, timer: CFTypeRef) {
    // SAFETY: the loop and the timer that is executing its callback are live.
    unsafe { cf::CFRunLoopRemoveTimer(Arc::as_ptr(run_loop).cast(), timer, std::ptr::null()) };
}

unsafe extern "C" fn activate(timer: CFTypeRef, info: *mut c_void) {
    // SAFETY: the timer keeps this weak reference alive through the callback.
    let weak = unsafe { &*info.cast::<Weak<RunLoop>>() };
    if let Some(run_loop) = weak.upgrade() {
        remove_fired_timer(&run_loop, timer);
        let context = Arc::into_raw(run_loop) as u64;
        // SAFETY: mark_active takes ownership of that run-loop reference.
        unsafe {
            queue::async_f(
                notification_queue(),
                context,
                mark_active as *const () as u64,
            )
        };
    }
}

unsafe extern "C" fn mark_active(info: *mut c_void) {
    // SAFETY: activate transferred one strong reference to this callback.
    let run_loop = unsafe { Arc::from_raw(info.cast::<RunLoop>()) };
    let mut registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
    for entry in &mut *registrations {
        if Arc::ptr_eq(entry.run_loop.as_arc(), &run_loop) {
            entry.active = true;
        }
    }
}

struct Event {
    kind: u32,
    pid: i32,
    item: usize,
    keychain: usize,
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: these are the two references retained when publishing the event.
        unsafe {
            cf::CFRelease(self.item as CFTypeRef);
            cf::CFRelease(self.keychain as CFTypeRef);
        }
    }
}

/// Publish an event from a Security provider. This runtime's private item
/// database supplies no legacy keychain objects. Providers that surface such
/// objects can enqueue their own events here.
///
/// # Safety
///
/// `item` and `keychain` are null or live, owned elsewhere by the caller for
/// the duration of this call. The event takes its own references.
pub unsafe fn post_event(kind: u32, pid: i32, item: CFTypeRef, keychain: CFTypeRef) {
    // SAFETY: both optional references are borrowed until they are retained.
    let event = Arc::new(Event {
        kind,
        pid,
        item: unsafe { cf::CFRetain(item) } as usize,
        keychain: unsafe { cf::CFRetain(keychain) } as usize,
    });
    // SAFETY: consume takes ownership of this event on the serial queue.
    unsafe {
        queue::async_f(
            notification_queue(),
            Arc::into_raw(event) as u64,
            consume as *const () as u64,
        );
    }
}

unsafe extern "C" fn consume(info: *mut c_void) {
    // SAFETY: post_event transferred one strong reference to this callback.
    let event = unsafe { Arc::from_raw(info.cast::<Event>()) };
    let Some(mask) = 1u32.checked_shl(event.kind) else {
        return;
    };
    let registrations: Vec<_> = CALLBACKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|entry| entry.active && entry.mask & mask != 0)
        .map(|entry| {
            (
                entry.callback,
                entry.context,
                Arc::clone(entry.run_loop.as_arc()),
            )
        })
        .collect();
    for (callback, context, run_loop) in registrations {
        let pending = Arc::new(Pending {
            run_loop: Arc::downgrade(&run_loop),
            event: Arc::clone(&event),
            callback,
            context,
        });
        let timer = runloop::new_timer_with_context(Duration::ZERO, None, tell_client, pending);
        // Timing matches the native snapshot: removal prevents later
        // queueing while a delivery already on its run loop still fires.
        run_loop.add_timer(&timer, runloop::DEFAULT_MODE);
    }
}

struct Pending {
    run_loop: Weak<RunLoop>,
    event: Arc<Event>,
    callback: Callback,
    context: usize,
}

unsafe extern "C" fn tell_client(timer: CFTypeRef, info: *mut c_void) {
    // SAFETY: the timer owns its pending delivery until this call returns.
    let pending = unsafe { &*info.cast::<Pending>() };
    if let Some(run_loop) = pending.run_loop.upgrade() {
        remove_fired_timer(&run_loop, timer);
    }
    let mut info = CallbackInfo {
        version: 0,
        item: pending.event.item as CFTypeRef,
        keychain: pending.event.keychain as CFTypeRef,
        pid: pending.event.pid,
    };
    // The retained references live in Event and are independent of any writes
    // a guest makes to the callback's info structure.
    unsafe {
        darwin::call_as_darwin!((pending.callback)(
            pending.event.kind,
            &mut info,
            pending.context as *mut c_void,
        ));
    }
}

#[cfg(test)]
mod tests;
