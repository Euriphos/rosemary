//! Quartz event-source values and ownership, separate from delivered events.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use corefoundation::base::{self, CFTypeID, CFTypeRef};
use objc::class::Class;

const PRIVATE_STATE: i32 = -1;
const COMBINED_STATE: i32 = 0;
const HID_STATE: i32 = 1;
const DEFAULT_INTERVAL: f64 = 0.25;
const DEFAULT_PIXELS_PER_LINE: f64 = 10.0;
// SkyLight's fallback when no device dictionary supplies a keyboard ID.
const DEFAULT_KEYBOARD_ID: u32 = 198;

static PRIVATE_STATES: Mutex<BTreeMap<i32, u32>> = Mutex::new(BTreeMap::new());

#[repr(C)]
struct Source {
    isa: *const Class,
    state: i32,
    interval: AtomicU64,
    pixels_per_line: AtomicU64,
    user_data: AtomicI64,
    keyboard_type: AtomicU32,
    filters: [AtomicU8; 2],
}

fn class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(base::register(
            c"__NSCFType_CGEventSource",
            None,
            size_of::<Source>(),
            true,
        )) as usize
    });
    // SAFETY: the registered class lives for the process.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("event source class") }
}

unsafe fn body<'a>(source: CFTypeRef) -> Option<&'a Source> {
    // SAFETY: the caller supplies null or a live CoreFoundation object.
    unsafe { base::is_kind_of(source, class()) }.then(|| {
        // SAFETY: instances of this class have the declared Source layout.
        unsafe { &*source.cast::<Source>() }
    })
}

/// `CFTypeID CGEventSourceGetTypeID(void)`.
#[allow(non_snake_case)]
pub extern "C" fn CGEventSourceGetTypeID() -> CFTypeID {
    base::type_id(class())
}

/// `CGEventSourceRef CGEventSourceCreate(CGEventSourceStateID)`.
#[allow(non_snake_case)]
pub extern "C" fn CGEventSourceCreate(state: i32) -> CFTypeRef {
    let pid = std::process::id();
    let state = match state {
        COMBINED_STATE | HID_STATE => state,
        PRIVATE_STATE => {
            let mut states = PRIVATE_STATES.lock().unwrap_or_else(|e| e.into_inner());
            let Some(id) = states
                .last_key_value()
                .map_or(Some(HID_STATE + 1), |(&id, _)| id.checked_add(1))
            else {
                return std::ptr::null();
            };
            // FIXME (ACCURACY): private input state has no WindowServer backend.
            states.insert(id, pid);
            id
        }
        id => {
            if PRIVATE_STATES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                != Some(&pid)
            {
                return std::ptr::null();
            }
            id
        }
    };
    // SAFETY: class() registers Source's layout; allocate initializes isa.
    let source: *mut Source = unsafe { base::allocate(class()) };
    if source.is_null() {
        return std::ptr::null();
    }
    // SAFETY: the remaining fields are uninitialized, privately owned storage.
    unsafe {
        std::ptr::addr_of_mut!((*source).state).write(state);
        std::ptr::addr_of_mut!((*source).interval)
            .write(AtomicU64::new(DEFAULT_INTERVAL.to_bits()));
        std::ptr::addr_of_mut!((*source).pixels_per_line)
            .write(AtomicU64::new(DEFAULT_PIXELS_PER_LINE.to_bits()));
        std::ptr::addr_of_mut!((*source).user_data).write(AtomicI64::new(0));
        std::ptr::addr_of_mut!((*source).keyboard_type).write(AtomicU32::new(DEFAULT_KEYBOARD_ID));
        std::ptr::addr_of_mut!((*source).filters).write([AtomicU8::new(0), AtomicU8::new(0)]);
    }
    source.cast()
}

/// `CGEventSourceStateID CGEventSourceGetSourceStateID(CGEventSourceRef)`.
#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetSourceStateID(source: CFTypeRef) -> i32 {
    unsafe { body(source) }.map_or(COMBINED_STATE, |s| s.state)
}

/// `void CGEventSourceSetLocalEventsSuppressionInterval(CGEventSourceRef, double)`.
#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceSetLocalEventsSuppressionInterval(
    source: CFTypeRef,
    interval: f64,
) {
    let source = unsafe { body(source) };
    if source.is_none_or(|s| s.state == COMBINED_STATE) {
        // SAFETY: the legacy API takes only a time interval.
        unsafe { crate::screen::CGSetLocalEventsSuppressionInterval(interval) };
    }
    if let Some(source) = source {
        // SkyLight's MAXSD preserves the input's NaN and signed zero.
        let interval = if interval < 0.0 { 0.0 } else { interval };
        source.interval.store(interval.to_bits(), Ordering::Relaxed);
    }
}

/// `double CGEventSourceGetLocalEventsSuppressionInterval(CGEventSourceRef)`.
#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetLocalEventsSuppressionInterval(source: CFTypeRef) -> f64 {
    unsafe { body(source) }.map_or(DEFAULT_INTERVAL, |s| {
        f64::from_bits(s.interval.load(Ordering::Relaxed))
    })
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetKeyboardType(source: CFTypeRef) -> u32 {
    // FIXME (ACCURACY): no WindowServer scoreboard updates the device ID.
    unsafe { body(source) }.map_or(DEFAULT_KEYBOARD_ID, |s| {
        s.keyboard_type.load(Ordering::Relaxed)
    })
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceSetKeyboardType(source: CFTypeRef, keyboard: u32) {
    if let Some(source) = unsafe { body(source) } {
        source.keyboard_type.store(keyboard, Ordering::Relaxed);
    }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetPixelsPerLine(source: CFTypeRef) -> f64 {
    unsafe { body(source) }.map_or(DEFAULT_PIXELS_PER_LINE, |s| {
        f64::from_bits(s.pixels_per_line.load(Ordering::Relaxed))
    })
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceSetPixelsPerLine(source: CFTypeRef, pixels: f64) {
    if let Some(source) = unsafe { body(source) } {
        source
            .pixels_per_line
            .store(pixels.to_bits(), Ordering::Relaxed);
    }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetUserData(source: CFTypeRef) -> i64 {
    unsafe { body(source) }.map_or(0, |s| s.user_data.load(Ordering::Relaxed))
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceSetUserData(source: CFTypeRef, value: i64) {
    if let Some(source) = unsafe { body(source) } {
        source.user_data.store(value, Ordering::Relaxed);
    }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceGetLocalEventsFilterDuringSuppressionState(
    source: CFTypeRef,
    state: u32,
) -> u32 {
    unsafe { body(source) }
        .and_then(|s| s.filters.get(state as usize))
        .map_or(0, |filter| u32::from(filter.load(Ordering::Relaxed)))
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
    source: CFTypeRef,
    filter: u32,
    state: u32,
) {
    if let Some(value) = unsafe { body(source) }.and_then(|s| s.filters.get(state as usize)) {
        value.store(filter as u8, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corefoundation::api::{CFGetTypeID, CFRelease, CFRetain};

    #[test]
    fn sources_are_owned_values_with_native_defaults() {
        let first = CGEventSourceCreate(HID_STATE);
        let other = CGEventSourceCreate(HID_STATE);
        assert!(!first.is_null());
        assert_ne!(first, other);
        // SAFETY: objects owned by this test.
        unsafe {
            assert_eq!(CFGetTypeID(first), CGEventSourceGetTypeID());
            assert_eq!(CGEventSourceGetSourceStateID(first), HID_STATE);
            assert_eq!(CGEventSourceGetLocalEventsSuppressionInterval(first), 0.25);
            assert_eq!(CGEventSourceGetPixelsPerLine(first), 10.0);
            assert_eq!(CGEventSourceGetUserData(first), 0);
            assert_eq!(
                CGEventSourceGetLocalEventsFilterDuringSuppressionState(first, 0),
                0
            );
            CGEventSourceSetUserData(first, i64::MIN);
            CGEventSourceSetPixelsPerLine(first, -3.5);
            CGEventSourceSetKeyboardType(first, 40);
            CGEventSourceSetLocalEventsFilterDuringSuppressionState(first, 0x1ff, 1);
            assert_eq!(CGEventSourceGetUserData(first), i64::MIN);
            assert_eq!(CGEventSourceGetPixelsPerLine(first), -3.5);
            assert_eq!(CGEventSourceGetKeyboardType(first), 40);
            assert_eq!(
                CGEventSourceGetLocalEventsFilterDuringSuppressionState(first, 1),
                0xff
            );
            assert_eq!(
                CGEventSourceGetLocalEventsFilterDuringSuppressionState(first, 2),
                0
            );
            assert_eq!(CGEventSourceGetUserData(other), 0);
            CFRetain(first);
            CFRelease(first);
            assert_eq!(CGEventSourceGetUserData(first), i64::MIN);
            CFRelease(first);
            CFRelease(other);
        }
    }

    #[test]
    fn suppression_matches_native_clamping_and_null_defaults() {
        let source = CGEventSourceCreate(HID_STATE);
        // SAFETY: the source is owned; null is also accepted by these APIs.
        unsafe {
            for value in [
                -1.0,
                f64::NEG_INFINITY,
                f64::from_bits(0x7ff8_0000_0000_1234),
                -0.0,
                0.0,
                0.75,
                300.0,
                f64::INFINITY,
            ] {
                CGEventSourceSetLocalEventsSuppressionInterval(source, value);
                let expected = if value < 0.0 { 0.0 } else { value };
                assert_eq!(
                    CGEventSourceGetLocalEventsSuppressionInterval(source).to_bits(),
                    expected.to_bits()
                );
            }
            assert_eq!(
                CGEventSourceGetLocalEventsSuppressionInterval(std::ptr::null()),
                0.25
            );
            CGEventSourceSetLocalEventsSuppressionInterval(std::ptr::null(), 0.0);
            assert_eq!(
                CGEventSourceGetLocalEventsSuppressionInterval(std::ptr::null()),
                0.25
            );
            CFRelease(source);
        }
        // SAFETY: the legacy setter takes only scalar values.
        unsafe {
            assert_eq!(
                crate::screen::CGSetLocalEventsSuppressionInterval(-1.0),
                1007
            );
            assert_eq!(
                crate::screen::CGSetLocalEventsSuppressionInterval(f64::NAN),
                1007
            );
            assert_eq!(crate::screen::CGSetLocalEventsSuppressionInterval(10.0), 0);
            assert_eq!(
                crate::screen::CGSetLocalEventsSuppressionInterval(10.1),
                1007
            );
        }
    }

    #[test]
    fn private_sources_have_distinct_reusable_state_ids() {
        assert!(CGEventSourceCreate(-2).is_null());
        assert!(CGEventSourceCreate(i32::MAX).is_null());
        let first = CGEventSourceCreate(PRIVATE_STATE);
        let second = CGEventSourceCreate(PRIVATE_STATE);
        // SAFETY: both sources are owned by this test.
        unsafe {
            let first_id = CGEventSourceGetSourceStateID(first);
            let second_id = CGEventSourceGetSourceStateID(second);
            assert!(first_id >= 2 && second_id >= 2);
            assert_ne!(first_id, second_id);
            let same_state = CGEventSourceCreate(first_id);
            assert!(!same_state.is_null());
            assert_eq!(CGEventSourceGetSourceStateID(same_state), first_id);
            CFRelease(same_state);
            CFRelease(first);
            CFRelease(second);
        }
    }
}
