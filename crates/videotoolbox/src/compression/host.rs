//! The optional Apple encoder used by the macOS mixed framework mode.

use std::ffi::c_void;
use std::sync::OnceLock;

use corefoundation::api::CFAllocatorRef;
use corefoundation::base::{self, CFTypeRef};
use corefoundation::collections::CFDictionaryRef;
use corefoundation::foreign;

use super::{CompressionOutput, OSStatus, VTSessionRef};

type Create = unsafe extern "C" fn(
    CFAllocatorRef,
    i32,
    i32,
    u32,
    CFDictionaryRef,
    CFDictionaryRef,
    CFAllocatorRef,
    Option<CompressionOutput>,
    *mut c_void,
    *mut VTSessionRef,
) -> OSStatus;

/// The host framework cannot parse a builtin CFDictionary or allocator.
///
/// # Safety
/// The non-null objects' headers are readable.
pub(super) unsafe fn encoder_for(arguments: [CFTypeRef; 4]) -> Option<Create> {
    if !foreign::forwarding()
        || arguments.into_iter().any(|object| {
            !object.is_null() && (base::is_opaque(object) || !unsafe { foreign::is(object) })
        })
    {
        return None;
    }
    static CREATE: OnceLock<Option<Create>> = OnceLock::new();
    *CREATE.get_or_init(|| {
        // Keep the host framework available to later session calls, just as
        // the loader did before the builtin constructor owned this import.
        let handle = unsafe {
            libc::dlopen(
                c"/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_GLOBAL,
            )
        };
        if handle.is_null() {
            return None;
        }
        let address = unsafe { libc::dlsym(handle, c"VTCompressionSessionCreate".as_ptr()) };
        // SAFETY: this is VideoToolbox's public C signature, not a guest symbol.
        (!address.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Create>(address) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "ROSEMARY_VT_TEST_NO_FOREIGN_CHILD";
    const AVC1: u32 = u32::from_be_bytes(*b"avc1");

    fn builtin_create(specification: CFDictionaryRef) -> (OSStatus, VTSessionRef) {
        let null = std::ptr::null();
        let mut out = std::ptr::null_mut();
        // SAFETY: null optional objects; an owned dictionary or null, and a live out pointer.
        let status = unsafe {
            super::super::VTCompressionSessionCreate(
                null,
                640,
                480,
                AVC1,
                specification,
                null,
                null,
                None,
                std::ptr::null_mut(),
                &mut out,
            )
        };
        (status, out)
    }

    fn invalidate(session: VTSessionRef) {
        if !session.is_null() {
            let entry =
                foreign::entry(c"VTCompressionSessionInvalidate").expect("Apple encoder teardown");
            // SAFETY: the public C signature and a session that Apple created.
            let invalidate: unsafe extern "C" fn(VTSessionRef) =
                unsafe { std::mem::transmute(entry) };
            unsafe {
                invalidate(session);
                corefoundation::api::CFRelease(session);
            }
        }
    }

    #[test]
    fn mixed_mode_uses_an_apple_encoder_for_host_only_arguments() {
        let null = std::ptr::null();
        if !foreign::forwarding() {
            assert!(unsafe { encoder_for([null; 4]) }.is_none());
            return;
        }
        // A missing hardware encoder is not a failure of this test. A nil
        // specification allows Apple's software encoder; compare Apple's live
        // creation result, including the absence of a session on failure.
        let create = unsafe { encoder_for([null; 4]) }.expect("macOS VideoToolbox export");
        let mut host = std::ptr::null_mut();
        let expected = unsafe {
            create(
                null,
                640,
                480,
                AVC1,
                null,
                null,
                null,
                None,
                std::ptr::null_mut(),
                &mut host,
            )
        };
        invalidate(host);
        let (actual, mixed) = builtin_create(null);
        invalidate(mixed);
        assert_eq!((actual, mixed.is_null()), (expected, host.is_null()));

        let policy = corefoundation::callbacks::Policy::from_type_callbacks();
        let builtin = corefoundation::collections::new_dictionary(&[], policy, policy, false);
        assert!(unsafe { encoder_for([null, builtin, null, null]) }.is_none());
        let (status, session) = builtin_create(builtin);
        assert_eq!(status, super::super::kVTCouldNotFindVideoEncoderErr);
        assert!(session.is_null());
        unsafe { corefoundation::api::CFRelease(builtin) };
    }

    #[test]
    fn no_foreign_mode_never_uses_an_apple_encoder() {
        if std::env::var_os(CHILD).is_some() {
            assert!(!foreign::forwarding());
            assert!(unsafe { encoder_for([std::ptr::null(); 4]) }.is_none());
            let (status, session) = builtin_create(std::ptr::null());
            assert_eq!(status, super::super::kVTCouldNotFindVideoEncoderErr);
            assert!(session.is_null());
            return;
        }
        // The forwarding switch is process-wide. Set it before child startup
        // rather than changing the environment below other concurrent tests.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "compression::host::tests::no_foreign_mode_never_uses_an_apple_encoder",
            ])
            .env(CHILD, "1")
            .env("ROSEMARY_NO_FOREIGN", "1")
            .output()
            .expect("run a process with foreign frameworks disabled");
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    }
}
