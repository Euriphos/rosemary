//! Ownership primitives for the sandbox policy compiler.

use std::ffi::{c_char, c_int, c_void};

mod enforce;
mod policy;
pub mod public;
pub(crate) mod sbpl;
mod state;

pub use enforce::{permit, permit_fd, permit_path, permit_path_at};
pub use policy::{
    CompileError, CompiledPolicy, Decision, Endpoint, PolicyQuery, Protocol, VnodeType, operation,
};
pub use state::{ApplyError, apply, decide, is_applied};

/// Compile the verified SBPL source surface into an immutable decision policy.
///
/// This does not apply the policy to the process. The public sandbox initializer
/// is registered only once every operation class in that policy has an
/// enforcement owner.
pub fn compile_source(
    source: &str,
    parameters: &[(&str, &str)],
) -> Result<CompiledPolicy, CompileError> {
    policy::compile(source, parameters)
}

#[cfg(test)]
mod tests;

pub const LIBRARY_NAMES: &[&str] = &["/usr/lib/libsandbox.1.dylib"];

const PARAMETER_TYPE: u64 = 0x0108_0040_468f_112e;
const ARRAY_TYPE: u64 = 0x0001_0040_b8f8_6a93;
const GROW_TYPE: u64 = 0x0001_0040_4369_13f5;
const INITIAL_CAPACITY: usize = 2;

#[repr(C)]
pub struct Parameters {
    data: *mut *const c_char,
    count: usize,
    capacity: usize,
}

#[repr(C)]
pub struct Profile {
    name: *mut c_char,
    data: *mut u8,
    length: usize,
}

const _: () = {
    assert!(size_of::<Parameters>() == 24);
    assert!(size_of::<Profile>() == 24);
};

struct Heap {
    allocate: unsafe extern "C" fn(usize, u64) -> *mut c_void,
    reallocate: unsafe extern "C" fn(*mut c_void, usize, u64) -> *mut c_void,
    release: unsafe extern "C" fn(*mut c_void),
}

const HEAP: Heap = Heap {
    allocate: crate::malloc::malloc_type_malloc,
    reallocate: crate::malloc::malloc_type_realloc,
    release: crate::malloc::free,
};

unsafe fn create_with(heap: &Heap) -> *mut Parameters {
    unsafe {
        let parameters =
            (heap.allocate)(size_of::<Parameters>(), PARAMETER_TYPE).cast::<Parameters>();
        if parameters.is_null() {
            return std::ptr::null_mut();
        }
        let data = (heap.allocate)(INITIAL_CAPACITY * size_of::<*const c_char>(), ARRAY_TYPE);
        (*parameters).data = data.cast();
        if data.is_null() {
            (heap.release)(parameters.cast());
            return std::ptr::null_mut();
        }
        (*parameters).count = 0;
        (*parameters).capacity = INITIAL_CAPACITY;
        parameters
    }
}

unsafe fn set_with(
    heap: &Heap,
    parameters: *mut Parameters,
    key: *const c_char,
    value: *const c_char,
) -> c_int {
    if key.is_null() || value.is_null() {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    // Keys and values are borrowed; callers keep their strings alive.
    unsafe {
        let mut count = (*parameters).count;
        let data = (*parameters).data;
        let mut index = 0;
        while index < count {
            if libc::strcmp(data.add(index).read(), key) == 0 {
                data.add(index + 1).write(value);
                return 0;
            }
            index += 2;
        }
        if count == (*parameters).capacity {
            let capacity = count.wrapping_mul(2);
            if count as isize <= 0 || capacity >> 61 != 0 {
                crate::errno::set(libc::ENOMEM);
                return -1;
            }
            let replacement = (heap.reallocate)((*parameters).data.cast(), 16 * count, GROW_TYPE);
            if replacement.is_null() {
                return -1;
            }
            (*parameters).data = replacement.cast();
            (*parameters).capacity = capacity;
            count = (*parameters).count;
        }
        (*parameters).data.add(count).write(key);
        (*parameters).count = count + 2;
        (*parameters).data.add(count + 1).write(value);
    }
    0
}

unsafe fn free_parameters_with(heap: &Heap, parameters: *mut Parameters) {
    if !parameters.is_null() {
        unsafe {
            (heap.release)((*parameters).data.cast());
            (heap.release)(parameters.cast());
        }
    }
}

unsafe fn free_profile_with(heap: &Heap, profile: *mut Profile) {
    if !profile.is_null() {
        unsafe {
            (heap.release)((*profile).name.cast());
            (heap.release)((*profile).data.cast());
            (heap.release)(profile.cast());
        }
    }
}

pub unsafe extern "C" fn create_parameters() -> *mut Parameters {
    unsafe { create_with(&HEAP) }
}

pub unsafe extern "C" fn set_parameter(
    parameters: *mut Parameters,
    key: *const c_char,
    value: *const c_char,
) -> c_int {
    unsafe { set_with(&HEAP, parameters, key, value) }
}

pub unsafe extern "C" fn free_parameters(parameters: *mut Parameters) {
    unsafe { free_parameters_with(&HEAP, parameters) };
}

pub unsafe extern "C" fn free_profile(profile: *mut Profile) {
    unsafe { free_profile_with(&HEAP, profile) };
}

pub fn enabled() -> bool {
    crate::libc_backend::using_builtin()
}

pub fn provider() -> machish::resolve::SyntheticDylib {
    let mut library = machish::resolve::SyntheticDylib::new("<Sandbox>");
    if enabled() {
        for name in LIBRARY_NAMES {
            library.alias(name);
        }
        provide(&mut exports::NonNull(&mut library));
    }
    library
}

exports::exports! {
    functions {
        "sandbox_create_params" => create_parameters,
        "sandbox_set_param" => set_parameter,
        "sandbox_free_params" => free_parameters,
        "sandbox_free_profile" => free_profile,
    }
}
