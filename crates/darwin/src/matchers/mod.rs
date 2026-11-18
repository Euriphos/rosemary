//! Match contexts and packed programs used by the sandbox compiler.

use std::ffi::{c_int, c_void};
use std::fmt;
use std::sync::Mutex;

mod compiler;
mod copy;
mod executor;
mod lexer;
mod packed;
mod packer;

#[cfg(test)]
mod tests;

pub const LIBRARY_NAMES: &[&str] = &["/usr/lib/libMatch.1.dylib"];

#[cfg(not(target_os = "macos"))]
const ALLOCATION_TYPE: u64 = 0x4d02_c655;
const SHARED_PAYLOAD_TYPES: &[u8] = &[17, 18, 39, 52, 54];

pub type Allocate = unsafe extern "C" fn(usize, *mut c_void) -> *mut c_void;
pub type Release = unsafe extern "C" fn(*mut c_void, *mut c_void);

#[repr(C)]
pub struct Context {
    flags: u32,
    reserved: u32,
    allocate: Allocate,
    release: Release,
    opaque: *mut c_void,
    data: *const u8,
    length: usize,
    data_release: Option<Release>,
    working: *mut Packed,
    nfa: *mut Nfa,
}

#[repr(C)]
struct Packed {
    code: *const u8,
    extra: *const u8,
    length: u16,
}

#[repr(C)]
struct Nfa {
    context: *mut Context,
    root: u32,
    count: u32,
    auxiliary: [usize; 2],
    reserved: u32,
    capacity: u32,
}

#[repr(C)]
struct Node {
    kind: u8,
    descriptor: u8,
    flags: u16,
    next: u32,
    payload: usize,
}

const _: () = {
    assert!(size_of::<Context>() == 72);
    assert!(size_of::<Packed>() == 24);
    assert!(size_of::<Nfa>() == 40);
    assert!(size_of::<Node>() == 16);
};

unsafe extern "C" fn default_allocate(size: usize, _opaque: *mut c_void) -> *mut c_void {
    #[cfg(not(target_os = "macos"))]
    return unsafe { crate::malloc::malloc_type_malloc(size, ALLOCATION_TYPE) };
    #[cfg(target_os = "macos")]
    // FIXME (ACCURACY): Builtin Match does not supply native allocation tags on macOS.
    return unsafe { libc::malloc(size) };
}

unsafe extern "C" fn default_release(data: *mut c_void, _opaque: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    unsafe {
        crate::malloc::free(data)
    };
    #[cfg(target_os = "macos")]
    unsafe {
        libc::free(data)
    };
}

struct OwnedContext(*mut Context);

// Access is serialized by `CompiledRegex`'s mutex. The context owns its
// allocator-backed graph and lazy packed program and is never exposed to a
// second owner.
unsafe impl Send for OwnedContext {}

/// A safe owner for the same Match compiler/executor the sandbox compiler uses.
pub(crate) struct CompiledRegex(Mutex<OwnedContext>);

impl CompiledRegex {
    pub(crate) fn new(pattern: &[u8]) -> Result<Self, c_int> {
        let mut context = std::ptr::null_mut();
        // SAFETY: the output is writable; default callbacks own the resulting
        // context and `pattern` remains borrowed only for this call.
        let initialized = unsafe { init(&raw mut context, None, None, std::ptr::null_mut()) };
        if initialized != 0 {
            return Err(initialized);
        }
        // A nonzero tag is the match result returned by `matchExec`.
        let compiled = unsafe { compiler::compile(context, pattern.as_ptr(), pattern.len(), 1) };
        if compiled != 0 {
            unsafe { free(context) };
            return Err(compiled);
        }
        Ok(Self(Mutex::new(OwnedContext(context))))
    }

    pub(crate) fn is_match(&self, input: &[u8]) -> bool {
        let context = self.0.lock().unwrap_or_else(|error| error.into_inner()).0;
        let begin = input.as_ptr() as usize;
        let mut span = [begin, begin + input.len()];
        let mut tag = 0;
        // SAFETY: the mutex serializes this live context; `span` and `tag` are
        // writable and the input range remains live for the call.
        unsafe {
            executor::execute(context, &raw mut span, std::ptr::null_mut(), &raw mut tag) == 0
                && tag != 0
        }
    }
}

impl fmt::Debug for CompiledRegex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CompiledRegex(..)")
    }
}

impl Drop for CompiledRegex {
    fn drop(&mut self) {
        let context = self
            .0
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .0;
        unsafe { free(context) };
    }
}

pub unsafe extern "C" fn init(
    output: *mut *mut Context,
    allocate: Option<Allocate>,
    release: Option<Release>,
    opaque: *mut c_void,
) -> c_int {
    let (allocate, release) = match (allocate, release) {
        (Some(allocate), Some(release)) => (allocate, release),
        _ => (default_allocate as Allocate, default_release as Release),
    };
    // SAFETY: the callbacks satisfy Match's allocator contract.
    let context =
        unsafe { crate::call_as_darwin!(allocate(size_of::<Context>(), opaque)) }.cast::<Context>();
    if context.is_null() {
        return -4;
    }
    // SAFETY: newly allocated, suitably aligned storage and the caller's output.
    unsafe {
        std::ptr::write_bytes(context.cast::<u8>(), 0, size_of::<Context>());
        (*context).flags = 1;
        (*context).allocate = allocate;
        (*context).release = release;
        (*context).opaque = opaque;
        output.write(context);
    }
    0
}

unsafe fn allocate(context: *mut Context, size: usize) -> *mut c_void {
    // Copy the callout fields without borrowing the context across guest code.
    let (allocate, opaque) = unsafe { ((*context).allocate, (*context).opaque) };
    unsafe { crate::call_as_darwin!(allocate(size, opaque)) }
}

unsafe fn release(context: *mut Context, data: *mut c_void) {
    let (release, opaque) = unsafe { ((*context).release, (*context).opaque) };
    unsafe { crate::call_as_darwin!(release(data, opaque)) };
}

unsafe fn free_nfa(context: *mut Context, nfa: *mut Nfa) {
    // SAFETY: a live native-layout NFA owned by this context.
    unsafe {
        let (release, opaque) = ((*context).release, (*context).opaque);
        if (*nfa).capacity != 0 {
            let nodes = nfa.add(1).cast::<Node>();
            let mut index = 0;
            while index < (*nfa).count as usize {
                let node = nodes.add(index);
                if SHARED_PAYLOAD_TYPES.contains(&(*node).kind) {
                    let refs = (*node).payload as *mut u32;
                    let before = refs.read();
                    refs.write(before.wrapping_sub(1));
                    if before == 1 {
                        crate::call_as_darwin!(release(refs.cast(), opaque));
                    }
                }
                index += 1;
            }
        }
        crate::call_as_darwin!(release(nfa.cast(), opaque));
    }
}

pub unsafe extern "C" fn free(context: *mut Context) {
    if context.is_null() {
        return;
    }
    // SAFETY: a live context. Callouts run without a Rust borrow of its storage.
    unsafe {
        if !(*context).nfa.is_null() {
            free_nfa(context, (*context).nfa);
        }
        if !(*context).working.is_null() {
            release(context, (*context).working.cast());
        }
        if !(*context).data.is_null()
            && let Some(release) = (*context).data_release
        {
            let data = (*context).data.cast_mut().cast();
            let opaque = (*context).opaque;
            crate::call_as_darwin!(release(data, opaque));
        }
        release(context, context.cast());
    }
}

pub fn enabled() -> bool {
    crate::libc_backend::using_builtin()
}

/// Context callbacks need ABI metadata when guest code calls them indirectly.
pub fn default_callbacks() -> [(&'static str, u64); 2] {
    [
        (
            "rosemary_match_default_allocate",
            default_allocate as *const () as u64,
        ),
        (
            "rosemary_match_default_release",
            default_release as *const () as u64,
        ),
    ]
}

pub fn provider() -> machish::resolve::SyntheticDylib {
    let mut library = machish::resolve::SyntheticDylib::new("<Match>");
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
        "matchInit" => init,
        "matchFree" => free,
        "matchUnpack" => packed::unpack,
        "matchCompile" => compiler::compile,
        "matchPack" => packer::pack,
        "matchCopy" => copy::copy,
        "matchCombine" => copy::combine,
        "matchExec" => executor::execute,
    }
}
