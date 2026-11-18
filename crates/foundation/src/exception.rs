use std::cell::Cell;
use std::ffi::c_void;

use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

/// An exception requested by the host method. Materialized once that method
/// has returned, so the guest unwinder never encounters a Rust frame.
pub struct PendingRaise {
    name: &'static str,
    reason: String,
}

struct Capture {
    receiver: Id,
    raised: Option<PendingRaise>,
}

thread_local! {
    static CAPTURE: Cell<Option<Capture>> = const { Cell::new(None) };
}

struct CaptureGuard(Option<Capture>);

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURE.set(self.0.take());
    }
}

/// Capture a raise during one host IMP call, restoring any outer capture when
/// the call returns or unwinds.
pub fn capture_raise<T>(receiver: Id, call: impl FnOnce() -> T) -> (T, Option<PendingRaise>) {
    let _guard = CaptureGuard(CAPTURE.replace(Some(Capture {
        receiver,
        raised: None,
    })));
    let result = call();
    (result, CAPTURE.take().and_then(|capture| capture.raised))
}

/// Ask the message boundary to throw after the host IMP returns.
/// Returns false when the receiver has no active guest exception boundary.
pub fn defer_raise(receiver: Id, name: &'static str, reason: impl FnOnce() -> String) -> bool {
    let Some(mut capture) = CAPTURE.take() else {
        return false;
    };
    let matches = capture.receiver == receiver;
    if matches {
        capture.raised.get_or_insert_with(|| PendingRaise {
            name,
            reason: reason(),
        });
    }
    CAPTURE.set(Some(capture));
    matches
}

impl PendingRaise {
    /// Make the object with the same lifetime as +exceptionWithName:reason:userInfo:.
    pub fn into_object(self) -> Id {
        let class = objc::class::lookup(c"NSException").expect("Foundation registered NSException");
        let name = corefoundation::base::interned_name(self.name) as Id;
        let reason = crate::string::from_str(&self.reason);
        // SAFETY: this is NSException's class and the two arguments are NSStrings.
        let object = unsafe {
            exception_with(
                objc::class::ptr(class) as Id,
                objc::sel::get("exceptionWithName:reason:userInfo:"),
                name,
                reason,
                std::ptr::null_mut(),
            )
        };
        objc::arc::release(reason);
        object
    }
}

#[repr(C)]
struct Exception {
    isa: *const c_void,
    name: Id,
    reason: Id,
    user_info: Id,
}

pub const INSTANCE_SIZE: usize = size_of::<Exception>();

/// # Safety
///
/// `receiver` must be an `NSException` this module made.
unsafe fn exception_of<'a>(receiver: Id) -> Option<&'a Exception> {
    let is_exception = unsafe { objc::object::class_of(receiver) }.is_some_and(|c| {
        objc::class::lookup(c"NSException").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    });
    // SAFETY: the check above says the storage is this module's.
    is_exception.then(|| unsafe { &*(receiver as *const Exception) })
}

unsafe extern "C" fn name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the caller sends to a live object.
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.name)
}

unsafe extern "C" fn reason(receiver: Id, _sel: Sel) -> Id {
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.reason)
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.user_info)
}

/// `+exceptionWithName:reason:userInfo:`, and the `-initWith...` it wraps.
unsafe extern "C" fn init(receiver: Id, _sel: Sel, name: Id, reason: Id, user_info: Id) -> Id {
    for object in [name, reason, user_info] {
        objc::arc::retain(object);
    }
    // SAFETY: `Exception` is the layout the class was registered with, and the
    // receiver is an instance of it.
    unsafe {
        let e = receiver as *mut Exception;
        (*e).name = name;
        (*e).reason = reason;
        (*e).user_info = user_info;
    }
    receiver
}

unsafe extern "C" fn exception_with(
    class: Id,
    _sel: Sel,
    name: Id,
    reason: Id,
    user_info: Id,
) -> Id {
    // SAFETY: `class` is `NSException`, which this module registered.
    let exception = unsafe {
        corefoundation::base::allocate::<Exception>(
            objc::class::from_ptr(class as *const objc::class::Class).expect("a class"),
        )
    } as Id;
    // SAFETY: a fresh instance, and the prototype above.
    unsafe {
        init(
            exception,
            objc::sel::get("initWithName:reason:userInfo:"),
            name,
            reason,
            user_info,
        )
    };
    objc::arc::autorelease(exception)
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: the last reference owns this NSException and its stored references.
    if let Some(exception) = unsafe { exception_of(receiver) } {
        for object in [exception.name, exception.reason, exception.user_info] {
            objc::arc::release(object);
        }
    }
    objc::arc::finalize(receiver);
}

pub(crate) fn install() {
    let class = corefoundation::base::register(c"NSException", None, INSTANCE_SIZE, false);
    class_methods!(class, {
        "exceptionWithName:reason:userInfo:" => exception_with, c"@40@0:8@16@24@32";
    });
    methods!(class, {
        "initWithName:reason:userInfo:" => init, c"@40@0:8@16@24@32";
        "name" => name, c"@16@0:8";
        "reason" => reason, c"@16@0:8";
        "userInfo" => user_info, c"@16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_raise_capture_is_limited_to_one_host_call() {
        let outer = std::ptr::dangling_mut();
        let inner = std::ptr::dangling_mut::<u16>().cast();
        let unrelated = std::ptr::dangling_mut::<u64>().cast();
        assert!(!defer_raise(outer, "E", || panic!("no capture")));
        let ((), outer_raise) = capture_raise(outer, || {
            assert!(!defer_raise(unrelated, "E", || panic!("wrong receiver")));
            assert!(defer_raise(outer, "Outer", || "first".into()));
            let ((), inner_raise) = capture_raise(inner, || {
                assert!(defer_raise(inner, "Inner", || "second".into()));
            });
            assert_eq!(inner_raise.unwrap().name, "Inner");
        });
        assert_eq!(outer_raise.unwrap().name, "Outer");
        assert!(!defer_raise(outer, "E", || panic!("capture restored")));

        let _ = std::panic::catch_unwind(|| capture_raise(outer, || panic!("failed call")));
        assert!(!defer_raise(outer, "E", || panic!(
            "capture restored on unwind"
        )));
    }

    #[test]
    fn an_exception_reports_the_three_it_was_made_with() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSException").expect("NSException");
        let text = crate::string::from_str("NSRangeException");
        let why = crate::string::from_str("out of bounds");
        // SAFETY: the prototypes the selectors declare.
        unsafe {
            let e = exception_with(
                objc::class::ptr(class) as Id,
                objc::sel::get("exceptionWithName:reason:userInfo:"),
                text,
                why,
                std::ptr::null_mut(),
            );
            assert_eq!(name(e, objc::sel::get("name")), text);
            assert_eq!(reason(e, objc::sel::get("reason")), why);
            assert!(user_info(e, objc::sel::get("userInfo")).is_null());
        }
    }
}
