#![allow(non_snake_case)]

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::collections;

/// `CFTypeRef IOPSCopyPowerSourcesInfo(void)` - a `Copy`, so the caller
/// releases it.
pub unsafe extern "C" fn IOPSCopyPowerSourcesInfo() -> CFTypeRef {
    collections::new_dictionary(
        &[],
        Policy::from_key_callbacks(),
        Policy::from_type_callbacks(),
        false,
    )
}

/// `CFArrayRef IOPSCopyPowerSourcesList(CFTypeRef blob)`.
///
/// Empty, and owned by the caller. The blob is not consulted: this
/// implementation puts nothing in it.
pub unsafe extern "C" fn IOPSCopyPowerSourcesList(_blob: CFTypeRef) -> CFTypeRef {
    collections::new_array(&[], Policy::from_type_callbacks(), false)
}

/// `CFDictionaryRef IOPSGetPowerSourceDescription(CFTypeRef blob, CFTypeRef ps)`.
///
/// Null, which is the answer for a source that is not in the list - and the
/// list is empty, so no caller can hold one that is. A `Get`, so nothing is
/// owned either way.
pub unsafe extern "C" fn IOPSGetPowerSourceDescription(
    _blob: CFTypeRef,
    _source: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null_mut()
}

/// `CFDictionaryRef IOPSCopyExternalPowerAdapterDetails(void)`.
///
/// Null, which is what a Mac with no adapter attached answers: wattage and
/// identity are an SMC's to report, and the host exposes none, so naming an
/// adapter would be inventing one. A `Copy`, so nothing is owned either way.
pub unsafe extern "C" fn IOPSCopyExternalPowerAdapterDetails() -> CFTypeRef {
    std::ptr::null_mut()
}

/// `CFRunLoopSourceRef IOPSNotificationCreateRunLoopSource(callback, context)`.
///
/// Null: nothing here changes power state, so a source would be one that never
/// fires. The callback is deliberately not retained - a program that gets null
/// knows it is not registered, where one holding a source that never fires
/// waits for a notification that cannot arrive.
pub unsafe extern "C" fn IOPSNotificationCreateRunLoopSource(
    _callback: *const std::ffi::c_void,
    _context: *mut std::ffi::c_void,
) -> CFTypeRef {
    std::ptr::null_mut()
}

/// `kIOReturnBadArgument` (`0xe000_02c2`).
const BAD_ARGUMENT: i32 = -536_870_206;
/// `kIOReturnUnsupported` (`0xe000_02c7`).
const UNSUPPORTED: i32 = -536_870_201;

fn request_assertion(assertion: *mut u32) -> i32 {
    // SAFETY: the caller supplied this output and validation rejected null.
    unsafe { assertion.write(0) };
    // FIXME (ACCURACY): the builtin power service cannot enforce host assertions.
    UNSUPPORTED
}

/// `IOReturn IOPMAssertionCreateWithName(CFStringRef AssertionType,
/// IOPMAssertionLevel AssertionLevel, CFStringRef AssertionName,
/// IOPMAssertionID *AssertionID)`.
pub unsafe extern "C" fn IOPMAssertionCreateWithName(
    assertion_type: CFTypeRef,
    _level: u32,
    assertion_name: CFTypeRef,
    assertion: *mut u32,
) -> i32 {
    if assertion_type.is_null() || assertion_name.is_null() || assertion.is_null() {
        return BAD_ARGUMENT;
    }
    request_assertion(assertion)
}

/// `IOReturn IOPMAssertionCreate(CFStringRef AssertionType,
/// IOPMAssertionLevel AssertionLevel, IOPMAssertionID *AssertionID)`.
pub unsafe extern "C" fn IOPMAssertionCreate(
    assertion_type: CFTypeRef,
    _level: u32,
    assertion: *mut u32,
) -> i32 {
    if assertion_type.is_null() || assertion.is_null() {
        return BAD_ARGUMENT;
    }
    request_assertion(assertion)
}

/// `IOReturn IOPMAssertionCreateWithDescription(type, name, details, reason,
/// bundle, timeout, timeoutAction, IOPMAssertionID *)`.
pub unsafe extern "C" fn IOPMAssertionCreateWithDescription(
    kind: CFTypeRef,
    name: CFTypeRef,
    _details: CFTypeRef,
    _reason: CFTypeRef,
    _bundle: CFTypeRef,
    _timeout: f64,
    _timeout_action: CFTypeRef,
    assertion: *mut u32,
) -> i32 {
    if kind.is_null() || name.is_null() || assertion.is_null() {
        return BAD_ARGUMENT;
    }
    request_assertion(assertion)
}

/// `IOReturn IOPMAssertionRelease(IOPMAssertionID)`.
pub unsafe extern "C" fn IOPMAssertionRelease(assertion: u32) -> i32 {
    if assertion == 0 {
        BAD_ARGUMENT
    } else {
        UNSUPPORTED
    }
}

exports::exports! {
    functions {
        "IOPMAssertionCreate" => IOPMAssertionCreate,
        "IOPMAssertionCreateWithName" => IOPMAssertionCreateWithName,
        "IOPMAssertionCreateWithDescription" => IOPMAssertionCreateWithDescription,
        "IOPMAssertionRelease" => IOPMAssertionRelease,
        "IOPSCopyPowerSourcesInfo" => IOPSCopyPowerSourcesInfo,
        "IOPSCopyPowerSourcesList" => IOPSCopyPowerSourcesList,
        "IOPSGetPowerSourceDescription" => IOPSGetPowerSourceDescription,
        "IOPSCopyExternalPowerAdapterDetails" => IOPSCopyExternalPowerAdapterDetails,
        "IOPSNotificationCreateRunLoopSource" => IOPSNotificationCreateRunLoopSource,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_assertions_do_not_issue_ids() {
        corefoundation::bootstrap();
        let kind =
            corefoundation::base::interned_name("NoDisplaySleepAssertion") as usize as CFTypeRef;
        let name = corefoundation::base::interned_name("Playing video") as usize as CFTypeRef;
        let mut assertion = u32::MAX;

        assert_eq!(
            unsafe { IOPMAssertionCreateWithName(std::ptr::null(), 0xff, name, &mut assertion) },
            BAD_ARGUMENT
        );
        assert_eq!(
            unsafe { IOPMAssertionCreateWithName(kind, 0xff, std::ptr::null(), &mut assertion) },
            BAD_ARGUMENT
        );
        assert_eq!(
            unsafe { IOPMAssertionCreateWithName(kind, 0xff, name, std::ptr::null_mut()) },
            BAD_ARGUMENT
        );
        assert_eq!(
            unsafe { IOPMAssertionCreateWithName(kind, 0xff, name, &mut assertion) },
            UNSUPPORTED
        );
        assert_eq!(assertion, 0);
        assert_eq!(
            unsafe { IOPMAssertionCreate(kind, 0xff, &mut assertion) },
            UNSUPPORTED
        );
        assert_eq!(unsafe { IOPMAssertionRelease(assertion) }, BAD_ARGUMENT);
    }
}
