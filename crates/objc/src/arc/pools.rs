use std::cell::RefCell;

use super::Pool;

#[cfg(unix)]
mod backend {
    use super::*;
    use std::ffi::c_void;
    use std::sync::LazyLock;

    static KEY: LazyLock<libc::pthread_key_t> = LazyLock::new(|| {
        let mut key = 0;
        assert_eq!(
            unsafe { libc::pthread_key_create(&mut key, Some(destroy)) },
            0
        );
        key
    });

    pub(super) fn with<R>(call: impl FnOnce(&RefCell<Vec<Pool>>) -> R) -> Result<R, ()> {
        let mut stack = unsafe { libc::pthread_getspecific(*KEY) }.cast::<RefCell<Vec<Pool>>>();
        if stack.is_null() {
            stack = Box::into_raw(Box::new(RefCell::new(Vec::new())));
            assert_eq!(unsafe { libc::pthread_setspecific(*KEY, stack.cast()) }, 0);
        }
        Ok(call(unsafe { &*stack }))
    }

    unsafe extern "C" fn destroy(pointer: *mut c_void) {
        // Reentrant deallocators must see the stack being drained, not a new one.
        assert_eq!(unsafe { libc::pthread_setspecific(*KEY, pointer) }, 0);
        let stack = unsafe { &*pointer.cast::<RefCell<Vec<Pool>>>() };
        loop {
            let token = stack.borrow().first().map(|pool| pool.token);
            let Some(token) = token else {
                break;
            };
            super::super::pool_pop(token);
        }
        assert_eq!(
            unsafe { libc::pthread_setspecific(*KEY, std::ptr::null()) },
            0
        );
        unsafe { drop(Box::from_raw(pointer.cast::<RefCell<Vec<Pool>>>())) };
    }
}

#[cfg(not(unix))]
mod backend {
    use super::*;
    thread_local! {
        static STACK: RefCell<Vec<Pool>> = const { RefCell::new(Vec::new()) };
    }
    pub(super) fn with<R>(call: impl FnOnce(&RefCell<Vec<Pool>>) -> R) -> Result<R, ()> {
        STACK.try_with(call).map_err(|_| ())
    }
}

pub(super) fn with<R>(call: impl FnOnce(&RefCell<Vec<Pool>>) -> R) -> Result<R, ()> {
    backend::with(call)
}
