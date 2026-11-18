#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use corefoundation::api as cf;
use corefoundation::base::CFTypeRef;
use darwin::dispatch::queue;

use super::{OSStatus, PARAM, SUCCESS};

#[cfg(test)]
mod tests;

const DUPLICATE_CALLBACK: OSStatus = -25297;
const INVALID_CALLBACK: OSStatus = -25298;
const ALLOCATE: OSStatus = -108;

#[repr(C)]
pub struct CallbackInfo {
    pub version: u32,
    reserved: u32,
    pub item: CFTypeRef,
    pub keychain: CFTypeRef,
    pub pid: i32,
    tail: u32,
}

pub type Callback = unsafe extern "C" fn(u32, *mut CallbackInfo, *mut c_void) -> OSStatus;

struct OwnedRef(usize);

impl OwnedRef {
    unsafe fn new(value: CFTypeRef) -> Self {
        Self(unsafe { cf::CFRetain(value) } as usize)
    }
}

impl Clone for OwnedRef {
    fn clone(&self) -> Self {
        unsafe { Self::new(self.0 as CFTypeRef) }
    }
}

impl Drop for OwnedRef {
    fn drop(&mut self) {
        unsafe { cf::CFRelease(self.0 as CFTypeRef) };
    }
}

#[derive(Clone)]
struct Registration {
    callback: Callback,
    mask: u32,
    context: usize,
    run_loop: OwnedRef,
    active: bool,
}

static CALLBACKS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn notification_queue() -> u64 {
    static QUEUE: OnceLock<u64> = OnceLock::new();
    *QUEUE.get_or_init(|| queue::create_serial("com.apple.security.keychain-notification-queue"))
}

unsafe fn schedule(
    run_loop: CFTypeRef,
    callback: corefoundation::runloop::TimerCallback,
    info: *mut c_void,
) {
    let mut context = cf::CFRunLoopTimerContext {
        version: 0,
        info,
        retain: std::ptr::null(),
        release: std::ptr::null(),
        copy_description: std::ptr::null(),
    };
    let timer = unsafe {
        cf::CFRunLoopTimerCreate(
            std::ptr::null(),
            cf::CFAbsoluteTimeGetCurrent(),
            0.0,
            0,
            0,
            Some(callback),
            &mut context,
        )
    };
    let mode = corefoundation::base::interned_name(corefoundation::runloop::DEFAULT_MODE);
    unsafe { cf::CFRunLoopAddTimer(run_loop, timer, mode as CFTypeRef) };
    // The callback releases the creation reference, as well as its payload.
}

unsafe extern "C" fn activate(_timer: CFTypeRef, run_loop: *mut c_void) {
    unsafe {
        queue::async_f(
            notification_queue(),
            run_loop as u64,
            mark_active as *const () as u64,
        );
        cf::CFRelease(_timer);
    }
}

unsafe extern "C" fn mark_active(run_loop: *mut c_void) {
    let mut registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
    for registration in &mut *registrations {
        if registration.run_loop.0 == run_loop as usize {
            registration.active = true;
        }
    }
}

/// `callback` must remain callable until all queued notifications have run.
pub unsafe extern "C" fn SecKeychainAddCallback(
    callback: Option<Callback>,
    mask: u32,
    context: *mut c_void,
) -> OSStatus {
    let Some(callback) = callback else {
        return PARAM;
    };
    let run_loop = unsafe { cf::CFRunLoopGetCurrent() };
    let registration = Registration {
        callback,
        mask,
        context: context as usize,
        run_loop: unsafe { OwnedRef::new(run_loop) },
        active: false,
    };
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
        registrations.push(registration);
    }
    unsafe { schedule(run_loop, activate, run_loop.cast_mut()) };
    SUCCESS
}

pub unsafe extern "C" fn SecKeychainRemoveCallback(callback: Option<Callback>) -> OSStatus {
    let Some(callback) = callback else {
        return PARAM;
    };
    let removed: Vec<_> = {
        let mut registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
        registrations
            .extract_if(.., |entry| std::ptr::fn_addr_eq(entry.callback, callback))
            .collect()
    };
    if removed.is_empty() {
        return INVALID_CALLBACK;
    }
    // Releasing a loop can run teardown; do it outside the registry lock.
    drop(removed);
    SUCCESS
}

struct Event {
    kind: u32,
    pid: i32,
    item: OwnedRef,
    keychain: OwnedRef,
}

/// Enqueue a provider notification; objects are borrowed for this call.
///
/// FIXME (ACCURACY): securityd transport and legacy keychain/item providers are
/// unported. Producers must supply real framework objects, not placeholder refs.
pub unsafe fn post_event(kind: u32, pid: i32, item: CFTypeRef, keychain: CFTypeRef) {
    let event = Box::new(Event {
        kind,
        pid,
        item: unsafe { OwnedRef::new(item) },
        keychain: unsafe { OwnedRef::new(keychain) },
    });
    unsafe {
        queue::async_f(
            notification_queue(),
            Box::into_raw(event) as u64,
            consume as *const () as u64,
        );
    }
}

unsafe extern "C" fn consume(info: *mut c_void) {
    let event = unsafe { Box::from_raw(info as *mut Event) };
    let registrations = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mask = 1u32.wrapping_shl(event.kind);
    for entry in registrations {
        if !entry.active || entry.mask & mask == 0 {
            continue;
        }
        let pending = Box::new(Pending {
            event: event.kind,
            reserved: 0,
            info: CallbackInfo {
                version: 0,
                reserved: 0,
                item: unsafe { cf::CFRetain(event.item.0 as CFTypeRef) },
                keychain: unsafe { cf::CFRetain(event.keychain.0 as CFTypeRef) },
                pid: event.pid,
                tail: 0,
            },
            callback: entry.callback,
            context: entry.context,
        });
        unsafe {
            schedule(
                entry.run_loop.0 as CFTypeRef,
                tell_client,
                Box::into_raw(pending).cast(),
            );
        }
    }
}

#[repr(C)]
struct Pending {
    event: u32,
    reserved: u32,
    info: CallbackInfo,
    callback: Callback,
    context: usize,
}

impl Drop for Pending {
    fn drop(&mut self) {
        unsafe {
            cf::CFRelease(self.info.item);
            cf::CFRelease(self.info.keychain);
        }
    }
}

unsafe extern "C" fn tell_client(timer: CFTypeRef, info: *mut c_void) {
    let mut pending = unsafe { Box::from_raw(info as *mut Pending) };
    unsafe {
        darwin::call_as_darwin!((pending.callback)(
            pending.event,
            &mut pending.info,
            pending.context as *mut c_void,
        ));
    }
    drop(pending);
    unsafe { cf::CFRelease(timer) };
}
