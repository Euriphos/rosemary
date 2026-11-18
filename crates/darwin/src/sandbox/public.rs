//! Public libsystem sandbox wrappers, separate from the private compiler dylib.

use std::ffi::{CStr, c_char, c_int, c_void};

static INTERNAL_ERROR: &[u8; 19] = b"compilation failed\0";
const SANDBOX_FILTER_NONE: c_int = 0;
const MAX_PARAMETERS: usize = 4_096;

unsafe fn allocate_error(message: &str) -> *mut c_char {
    let bytes = message.as_bytes();
    let length = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let Some(size) = length.checked_add(1) else {
        return INTERNAL_ERROR.as_ptr().cast_mut().cast();
    };
    let allocation = unsafe { crate::malloc::malloc(size) }.cast::<c_char>();
    if allocation.is_null() {
        return INTERNAL_ERROR.as_ptr().cast_mut().cast();
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), allocation, length);
        allocation.add(length).write(0);
    }
    allocation
}

unsafe fn report(error: *mut *mut c_char, message: &str) {
    let allocation = unsafe { allocate_error(message) };
    if error.is_null() {
        unsafe { free_error(allocation) };
    } else {
        unsafe { error.write(allocation) };
    }
}

unsafe fn parameters(parameters: *const *const c_char) -> Result<Vec<(String, String)>, c_int> {
    if parameters.is_null() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for index in 0..MAX_PARAMETERS {
        let key = unsafe { parameters.add(index * 2).read() };
        if key.is_null() {
            return Ok(result);
        }
        let value = unsafe { parameters.add(index * 2 + 1).read() };
        if value.is_null() {
            return Err(libc::EINVAL);
        }
        let key = unsafe { CStr::from_ptr(key) }
            .to_str()
            .map_err(|_| libc::EINVAL)?;
        let value = unsafe { CStr::from_ptr(value) }
            .to_str()
            .map_err(|_| libc::EINVAL)?;
        result.push((key.to_owned(), value.to_owned()));
    }
    Err(libc::E2BIG)
}

pub unsafe extern "C" fn init_with_parameters(
    profile: *const c_char,
    flags: u64,
    parameters_pointer: *const *const c_char,
    error: *mut *mut c_char,
) -> c_int {
    if !error.is_null() {
        unsafe { error.write(std::ptr::null_mut()) };
    }
    if flags != 0 {
        unsafe { report(error, "bad flags") };
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    if profile.is_null() {
        unsafe { report(error, "Invalid argument") };
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let source = match unsafe { CStr::from_ptr(profile) }.to_str() {
        Ok(source) => source,
        Err(_) => {
            unsafe { report(error, "Invalid argument") };
            crate::errno::set(libc::EINVAL);
            return -1;
        }
    };
    let parameters = match unsafe { parameters(parameters_pointer) } {
        Ok(parameters) => parameters,
        Err(errno) => {
            let message = if errno == libc::E2BIG {
                "Argument list too long"
            } else {
                "Invalid argument"
            };
            unsafe { report(error, message) };
            crate::errno::set(errno);
            return -1;
        }
    };
    let borrowed = parameters
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    let policy = match super::compile_source(source, &borrowed) {
        Ok(policy) => policy,
        Err(failure) => {
            unsafe { report(error, &failure.to_string()) };
            crate::errno::set(libc::EINVAL);
            return -1;
        }
    };
    if super::apply(policy).is_err() {
        unsafe { report(error, "Operation not permitted") };
        crate::errno::set(libc::EPERM);
        return -1;
    }
    0
}

pub unsafe extern "C" fn check(
    pid: libc::pid_t,
    operation: *const c_char,
    filter_type: c_int,
    _arguments: ...
) -> c_int {
    if filter_type != SANDBOX_FILTER_NONE {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    if !operation.is_null() || pid != crate::process::getpid() {
        crate::errno::set(libc::ENOTSUP);
        return -1;
    }
    c_int::from(super::is_applied())
}

unsafe fn free_error_with(error: *mut c_char, release: unsafe extern "C" fn(*mut c_void)) {
    if !std::ptr::eq(error.cast_const(), INTERNAL_ERROR.as_ptr().cast()) {
        unsafe { release(error.cast()) };
    }
}

pub unsafe extern "C" fn free_error(error: *mut c_char) {
    unsafe { free_error_with(error, crate::malloc::free) };
}

exports::exports! {
    functions {
        "sandbox_init_with_parameters" => init_with_parameters,
        "sandbox_check" => check,
        "sandbox_free_error" => free_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::Mutex;

    static RELEASED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "C" fn record(pointer: *mut c_void) {
        RELEASED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(pointer as usize);
    }

    #[test]
    fn frees_owned_and_null_errors_but_not_the_process_static_fallback() {
        RELEASED.lock().unwrap().clear();
        let owned = 0x1234usize as *mut c_char;
        unsafe {
            free_error_with(owned, record);
            free_error_with(std::ptr::null_mut(), record);
            free_error_with(INTERNAL_ERROR.as_ptr().cast_mut().cast(), record);
        }
        assert_eq!(
            *RELEASED.lock().unwrap(),
            [owned as usize, std::ptr::null_mut::<c_char>() as usize]
        );
    }

    #[test]
    fn rejects_unsupported_flags_filters_and_operation_queries() {
        let profile = c"(version 1) (allow default)";
        let mut error = std::ptr::null_mut();
        assert_eq!(
            unsafe { init_with_parameters(profile.as_ptr(), 1, std::ptr::null(), &raw mut error) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert_eq!(unsafe { CStr::from_ptr(error) }.to_bytes(), b"bad flags");
        unsafe { free_error(error) };

        assert_eq!(
            unsafe { check(crate::process::getpid(), std::ptr::null(), 1) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert_eq!(
            unsafe { check(crate::process::getpid(), c"file-read-data".as_ptr(), 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOTSUP);
    }

    #[test]
    fn reports_source_and_parameter_failures_without_applying() {
        let mut error = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                init_with_parameters(
                    c"(allow default)".as_ptr(),
                    0,
                    std::ptr::null(),
                    &raw mut error,
                )
            },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert!(unsafe { CStr::from_ptr(error) }.to_bytes().contains(&b'v'));
        unsafe { free_error(error) };

        let invalid = [c"ROOT".as_ptr(), std::ptr::null()];
        assert_eq!(
            unsafe {
                init_with_parameters(
                    c"(version 1) (allow default)".as_ptr(),
                    0,
                    invalid.as_ptr(),
                    &raw mut error,
                )
            },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert_eq!(
            unsafe { CStr::from_ptr(error) }.to_bytes(),
            b"Invalid argument"
        );
        unsafe { free_error(error) };
    }

    #[test]
    fn applies_once_and_reports_self_as_sandboxed_child() {
        if std::env::var_os("ROSEMARY_SANDBOX_PUBLIC_CHILD").is_none() {
            return;
        }
        assert_eq!(
            unsafe { check(crate::process::getpid(), std::ptr::null(), 0) },
            0
        );
        let key = CString::new("ROOT").unwrap();
        let value = CString::new("/allowed").unwrap();
        let parameters = [key.as_ptr(), value.as_ptr(), std::ptr::null()];
        let profile = c"(version 1) (deny default) (allow file-read* (subpath (param \"ROOT\")))";
        let mut error = std::ptr::dangling_mut::<c_char>();
        assert_eq!(
            unsafe {
                init_with_parameters(profile.as_ptr(), 0, parameters.as_ptr(), &raw mut error)
            },
            0
        );
        assert!(error.is_null());
        assert_eq!(
            unsafe { check(crate::process::getpid(), std::ptr::null(), 0) },
            1
        );
        assert_eq!(
            unsafe {
                init_with_parameters(profile.as_ptr(), 0, parameters.as_ptr(), &raw mut error)
            },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert_eq!(
            unsafe { CStr::from_ptr(error) }.to_bytes(),
            b"Operation not permitted"
        );
        unsafe { free_error(error) };
    }

    #[test]
    fn public_initializer_is_irreversible_in_an_isolated_process() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sandbox::public::tests::applies_once_and_reports_self_as_sandboxed_child",
            ])
            .env("ROSEMARY_SANDBOX_PUBLIC_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
