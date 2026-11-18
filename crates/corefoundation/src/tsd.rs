use std::ffi::c_void;
use std::sync::LazyLock;

use darwin::tls::key::{Destructor, Key};

const FRAMEWORK_KEY: u32 = 55;
const SLOT_COUNT: usize = 70;
const FINALIZATION_PASSES: u32 = 3;
const FINISHED: usize = 0x1000;

#[repr(C)]
struct State {
    passes: u32,
    padding: u32,
    values: [usize; SLOT_COUNT],
    destructors: [Option<Destructor>; SLOT_COUNT],
    // Keep retired opaque references alive until the pass's autorelease pool drains.
    retired: Vec<crate::base::CFTypeRef>,
}

static KEY: LazyLock<Key> = LazyLock::new(|| {
    Key::for_framework(FRAMEWORK_KEY, finalize).expect("CF cannot run without thread state")
});

fn state(create: bool) -> *mut State {
    let value = KEY.get() as usize;
    if value == FINISHED {
        return std::ptr::null_mut();
    }
    if value != 0 {
        return value as *mut State;
    }
    if !create {
        return std::ptr::null_mut();
    }
    let state = Box::into_raw(Box::new(State {
        passes: 0,
        padding: 0,
        values: [0; SLOT_COUNT],
        destructors: [None; SLOT_COUNT],
        retired: Vec::new(),
    }));
    assert_eq!(KEY.set(state.cast()), 0);
    state
}

pub(crate) fn get(index: usize) -> usize {
    assert!(index < SLOT_COUNT);
    let state = state(false);
    if state.is_null() {
        0
    } else {
        unsafe { (*state).values[index] }
    }
}

pub(crate) fn set(index: usize, value: usize, destructor: Option<Destructor>) -> usize {
    assert!(index < SLOT_COUNT);
    let state = state(true);
    if state.is_null() {
        return 0;
    }
    unsafe {
        (*state).destructors[index] = destructor;
        std::mem::replace(&mut (*state).values[index], value)
    }
}

pub(crate) fn retire(reference: crate::base::CFTypeRef) {
    let state = state(false);
    assert!(!state.is_null());
    unsafe { (*state).retired.push(reference) };
}

unsafe extern "C" fn finalize(pointer: *mut c_void) {
    assert_eq!(KEY.set(pointer), 0);
    if pointer as usize == FINISHED {
        return;
    }
    let state = pointer.cast::<State>();
    unsafe { (*state).passes += 1 };
    let pool = objc::arc::pool_push();
    for index in 0..SLOT_COUNT {
        let (value, destructor) = unsafe { ((*state).values[index], (*state).destructors[index]) };
        if value != 0
            && let Some(destructor) = destructor
        {
            unsafe {
                (*state).values[index] = 0;
                darwin::call_as_darwin!(destructor(value as *mut c_void));
            }
        }
    }
    objc::arc::pool_pop(pool);
    // Release after the pool so teardown callouts can still query their loop.
    for reference in unsafe { std::mem::take(&mut (*state).retired) } {
        unsafe { crate::api::CFRelease(reference) };
    }
    if unsafe { (*state).passes } == FINALIZATION_PASSES {
        unsafe { drop(Box::from_raw(state)) };
        assert_eq!(KEY.set(FINISHED as *mut c_void), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn autoreleased_objects_are_drained_during_framework_teardown() {
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        struct Value;
        impl Drop for Value {
            fn drop(&mut self) {
                DROPPED.fetch_add(1, Ordering::SeqCst);
            }
        }
        unsafe extern "C" fn autorelease(object: *mut c_void) {
            unsafe { crate::api::CFAutorelease(object.cast()) };
        }
        crate::bootstrap();
        let class = crate::boxed::register::<Value>(c"CFTSDTeardownValue", None, false) as *const _
            as usize;
        DROPPED.store(0, Ordering::SeqCst);
        std::thread::spawn(move || {
            let pool = objc::arc::pool_push();
            objc::arc::pool_pop(pool);
            let object =
                crate::boxed::make(unsafe { &*(class as *const objc::class::Class) }, Value);
            set(69, object as usize, Some(autorelease));
        })
        .join()
        .unwrap();
        assert_eq!(DROPPED.load(Ordering::SeqCst), 1);
    }
}
