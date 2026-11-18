#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use corefoundation::base::CFTypeRef;

mod named;

#[repr(C)]
struct ColorSpace {
    isa: *const c_void,
    /// The `kCGColorSpace...` name it was made with, retained, or null for one
    /// made without a name.
    name: CFTypeRef,
    /// Colour components: 3 for RGB, 1 for gray, 0 for a pattern space.
    components: usize,
    model: i32,
    profile: Option<Box<[u8]>>,
}

pub(super) fn install() {
    let space =
        corefoundation::base::register(c"__CGColorSpace", None, size_of::<ColorSpace>(), true);
    space.replace_method(
        objc::sel::get("dealloc"),
        color_space_dealloc as *const c_void,
        c"v16@0:8",
    );
}

unsafe extern "C" fn color_space_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGColorSpace`, whose body is `ColorSpace`.
    unsafe {
        let space = &mut *(receiver as *mut ColorSpace);
        let name = std::mem::replace(&mut space.name, std::ptr::null());
        drop(space.profile.take());
        if !name.is_null() {
            corefoundation::api::CFRelease(name);
        }
        objc::arc::finalize(receiver);
    }
}

pub unsafe extern "C" fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef {
    if name.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a string, as the parameter is declared.
    let text = unsafe { foundation::string::bytes(name as _) };
    let Some(name) = std::str::from_utf8(&text).ok().and_then(named::canonical) else {
        return std::ptr::null();
    };
    match name {
        "kCGColorSpaceSRGB" => unsafe { CGColorSpaceCreateSRGB() },
        "kCGColorSpaceDisplayP3" => {
            static SPACE: OnceLock<usize> = OnceLock::new();
            named_rgb_profile(&SPACE, name, crate::icc::DISPLAY_P3)
        }
        "kCGColorSpaceDeviceRGB" => unsafe { CGColorSpaceCreateDeviceRGB() },
        "kCGColorSpaceDeviceGray" => unsafe { CGColorSpaceCreateDeviceGray() },
        _ => {
            // FIXME (ACCURACY): remaining named profiles and calibrated state are missing.
            let (components, model) = if name.contains("Gray") {
                (1, 0)
            } else if name.contains("CMYK") {
                (4, 2)
            } else {
                (3, 1)
            };
            let name = foundation::notification::name_object(name) as CFTypeRef;
            make_space(name, components, model, None)
        }
    }
}

pub unsafe extern "C" fn CGColorSpaceCreateSRGB() -> CFTypeRef {
    // FIXME (ACCURACY): the native derivative properties are not represented yet.
    static SPACE: OnceLock<usize> = OnceLock::new();
    named_rgb_profile(&SPACE, "kCGColorSpaceSRGB", crate::icc::SRGB)
}

fn named_rgb_profile(cache: &OnceLock<usize>, name: &'static str, profile: &[u8]) -> CFTypeRef {
    let space = *cache.get_or_init(|| {
        let name = foundation::notification::name_object(name) as CFTypeRef;
        make_space(name, 3, 1, Some(profile.into())) as usize
    }) as CFTypeRef;
    // SAFETY: the cache owns the original reference; each Create adds one.
    unsafe { corefoundation::api::CFRetain(space) }
}

fn make_space(
    name: CFTypeRef,
    components: usize,
    model: i32,
    profile: Option<Box<[u8]>>,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGColorSpace").expect("installed during bootstrap");
    // SAFETY: `ColorSpace` is the registered class layout.
    let space = unsafe { corefoundation::base::allocate::<ColorSpace>(class) };
    // SAFETY: a fresh allocation, and null or the caller's string.
    unsafe {
        (*space).name = match name.is_null() {
            true => name,
            false => corefoundation::api::CFRetain(name),
        };
        (*space).components = components;
        (*space).model = model;
        (*space).profile = profile;
    }
    space as CFTypeRef
}

pub unsafe extern "C" fn CGColorSpaceCreateDeviceGray() -> CFTypeRef {
    make_space(std::ptr::null(), 1, 0, None)
}

/// `CGColorSpaceCreateWithPlatformColorSpace(const void *profile)`: a
/// ColorSync profile, which is RGB for every display.
pub unsafe extern "C" fn CGColorSpaceCreateWithPlatformColorSpace(
    _profile: *const c_void,
) -> CFTypeRef {
    // FIXME (ACCURACY): ColorSync profile-backed state is not implemented.
    make_space(std::ptr::null(), 3, 1, None)
}

/// `CGColorSpaceCreatePattern(CGColorSpaceRef base)`: a space whose colours
/// are patterns. The base, for an uncoloured pattern, is not kept: every
/// colour here is RGB.
pub unsafe extern "C" fn CGColorSpaceCreatePattern(_base: CFTypeRef) -> CFTypeRef {
    make_space(std::ptr::null(), 0, 6, None)
}

pub unsafe extern "C" fn CGColorSpaceGetNumberOfComponents(space: CFTypeRef) -> usize {
    color_space_of(space).map_or(0, |space| space.components)
}

/// The components of a space, or `None` for something that is not one.
pub(crate) fn space_components(space: CFTypeRef) -> Option<usize> {
    color_space_of(space).map(|space| space.components)
}

pub(crate) fn space_model(space: CFTypeRef) -> Option<i32> {
    color_space_of(space).map(|space| space.model)
}

pub(crate) fn profile_bytes(space: CFTypeRef) -> Option<&'static [u8]> {
    color_space_of(space)?.profile.as_deref()
}

fn color_space_of<'a>(space: CFTypeRef) -> Option<&'a ColorSpace> {
    let class = objc::class::lookup(c"__CGColorSpace").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    let is_space = !space.is_null() && unsafe { corefoundation::base::is_kind_of(space, class) };
    // SAFETY: checked to be a `__CGColorSpace`, whose body is `ColorSpace`.
    is_space.then(|| unsafe { &*(space as *const ColorSpace) })
}

/// `CFStringRef CGColorSpaceGetName(CGColorSpaceRef)`, not retained.
pub unsafe extern "C" fn CGColorSpaceGetName(space: CFTypeRef) -> CFTypeRef {
    color_space_of(space).map_or(std::ptr::null(), |space| space.name)
}

/// `CFStringRef CGColorSpaceCopyName(CGColorSpaceRef)`, retained.
pub unsafe extern "C" fn CGColorSpaceCopyName(space: CFTypeRef) -> CFTypeRef {
    // SAFETY: as `CGColorSpaceGetName`.
    let name = unsafe { CGColorSpaceGetName(space) };
    match name.is_null() {
        true => name,
        // SAFETY: a live string the space holds.
        false => unsafe { corefoundation::api::CFRetain(name) },
    }
}

/// `CFPropertyListRef CGColorSpaceCopyPropertyList(CGColorSpaceRef)`: a named
/// space is represented by its name. One made without a name - the device
/// space - has no representation to give, and gets NULL.
pub unsafe extern "C" fn CGColorSpaceCopyPropertyList(space: CFTypeRef) -> CFTypeRef {
    // SAFETY: as `CGColorSpaceCopyName`.
    unsafe { CGColorSpaceCopyName(space) }
}

pub unsafe extern "C" fn CGColorSpaceCreateDeviceRGB() -> CFTypeRef {
    make_space(std::ptr::null(), 3, 1, None)
}

pub(crate) fn create_with_icc_bytes(profile: &[u8]) -> CFTypeRef {
    let Some(model) = crate::icc::model(profile) else {
        return std::ptr::null();
    };
    make_space(
        std::ptr::null(),
        model.components(),
        model.cg_model(),
        Some(profile.into()),
    )
}

pub unsafe extern "C" fn CGColorSpaceCreateWithICCData(data: CFTypeRef) -> CFTypeRef {
    let Some(profile) = (unsafe { corefoundation::collections::data_bytes(data) }) else {
        return std::ptr::null();
    };
    create_with_icc_bytes(profile)
}

pub unsafe extern "C" fn CGColorSpaceCreateWithICCProfile(data: CFTypeRef) -> CFTypeRef {
    unsafe { CGColorSpaceCreateWithICCData(data) }
}

pub unsafe extern "C" fn CGColorSpaceCopyICCData(space: CFTypeRef) -> CFTypeRef {
    // FIXME (ACCURACY): calibrated and unmaterialized named profiles are missing.
    profile_bytes(space).map_or(std::ptr::null(), |profile| {
        corefoundation::collections::new_data(profile.to_vec())
    })
}

#[cfg(test)]
mod tests;

pub unsafe extern "C" fn CGColorSpaceCopyICCProfile(space: CFTypeRef) -> CFTypeRef {
    unsafe { CGColorSpaceCopyICCData(space) }
}

pub unsafe extern "C" fn CGColorSpaceRelease(space: CFTypeRef) {
    if !space.is_null() {
        unsafe { corefoundation::api::CFRelease(space) };
    }
}
