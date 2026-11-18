use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
enum CocoaSpaceKind {
    Srgb,
    DeviceRgb,
    GenericRgb,
    GenericCmyk,
    DeviceCmyk,
    GenericGray,
    GenericGamma22Gray,
    ExtendedGenericGamma22Gray,
    DeviceGray,
    InvertedGenericGray,
    InvertedDeviceGray,
    Profile,
}

impl CocoaSpaceKind {
    fn components(self) -> isize {
        match self {
            Self::Srgb | Self::DeviceRgb | Self::GenericRgb => 3,
            Self::GenericCmyk | Self::DeviceCmyk => 4,
            Self::GenericGray
            | Self::GenericGamma22Gray
            | Self::ExtendedGenericGamma22Gray
            | Self::DeviceGray
            | Self::InvertedGenericGray
            | Self::InvertedDeviceGray => 1,
            Self::Profile => 0,
        }
    }

    fn is_gray(self) -> bool {
        matches!(
            self,
            Self::GenericGray
                | Self::GenericGamma22Gray
                | Self::ExtendedGenericGamma22Gray
                | Self::DeviceGray
                | Self::InvertedGenericGray
                | Self::InvertedDeviceGray
        )
    }

    fn model(self) -> isize {
        match self {
            Self::GenericCmyk | Self::DeviceCmyk => 2,
            kind if kind.is_gray() => 0,
            Self::Profile => -1,
            _ => 1,
        }
    }

    fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::GenericRgb => "NSCalibratedRGBColorSpace",
            Self::DeviceRgb => "NSDeviceRGBColorSpace",
            Self::GenericGray => "NSCalibratedWhiteColorSpace",
            Self::DeviceGray => "NSDeviceWhiteColorSpace",
            Self::DeviceCmyk => "NSDeviceCMYKColorSpace",
            Self::InvertedGenericGray => "NSCalibratedBlackColorSpace",
            Self::InvertedDeviceGray => "NSDeviceBlackColorSpace",
            Self::Srgb
            | Self::GenericCmyk
            | Self::GenericGamma22Gray
            | Self::ExtendedGenericGamma22Gray
            | Self::Profile => return None,
        })
    }
}

#[repr(C)]
struct CocoaColorSpace {
    isa: *const c_void,
    kind: CocoaSpaceKind,
    components: isize,
    model: isize,
    cached: AtomicPtr<c_void>,
    profile: *mut Vec<u8>,
}

pub(super) const COCOA_INSTANCE_SIZE: usize = size_of::<CocoaColorSpace>();

fn cocoa_space(kind: CocoaSpaceKind) -> Id {
    static SPACES: Mutex<Vec<(CocoaSpaceKind, usize)>> = Mutex::new(Vec::new());
    let mut spaces = SPACES.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((_, object)) = spaces.iter().find(|(candidate, _)| *candidate == kind) {
        return *object as Id;
    }
    let class = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    let object = objc::object::create_instance(class, 0);
    let space = unsafe { &mut *object.cast::<CocoaColorSpace>() };
    space.kind = kind;
    space.components = kind.components();
    space.model = kind.model();
    objc::arc::make_immortal(object);
    spaces.push((kind, object as usize));
    object
}

fn cocoa_space_of<'a>(space: Id) -> Option<&'a CocoaColorSpace> {
    let class = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    let is_space = unsafe { objc::object::class_of(space) }
        .is_some_and(|actual| actual.chain().any(|candidate| ptr::eq(candidate, class)));
    is_space.then(|| unsafe { &*space.cast::<CocoaColorSpace>() })
}

fn cocoa_kind(space: Id) -> Option<CocoaSpaceKind> {
    cocoa_space_of(space).map(|space| space.kind)
}

unsafe extern "C" fn shared_rgb_space(_receiver: Id, sel: Sel) -> Id {
    let name = if sel.is_null() {
        b"sRGBColorSpace".as_slice()
    } else {
        unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes()
    };
    let kind = match name {
        b"deviceRGBColorSpace" => CocoaSpaceKind::DeviceRgb,
        b"genericRGBColorSpace" => CocoaSpaceKind::GenericRgb,
        _ => CocoaSpaceKind::Srgb,
    };
    cocoa_space(kind)
}

unsafe extern "C" fn generic_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::GenericGray)
}

unsafe extern "C" fn generic_gamma22_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::GenericGamma22Gray)
}

unsafe extern "C" fn extended_generic_gamma22_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::ExtendedGenericGamma22Gray)
}

unsafe extern "C" fn device_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::DeviceGray)
}

unsafe extern "C" fn generic_cmyk_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::GenericCmyk)
}

unsafe extern "C" fn device_cmyk_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::DeviceCmyk)
}

unsafe extern "C" fn inverted_generic_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::InvertedGenericGray)
}

unsafe extern "C" fn inverted_device_gray_space(_receiver: Id, _sel: Sel) -> Id {
    cocoa_space(CocoaSpaceKind::InvertedDeviceGray)
}

unsafe extern "C" fn color_space_for_name(_receiver: Id, _sel: Sel, name: Id) -> Id {
    bitmap_space(name)
        .and_then(|(_, space, _)| (!space.is_null()).then_some(space))
        .unwrap_or(ptr::null_mut())
}

unsafe extern "C" fn cocoa_component_count(receiver: Id, _sel: Sel) -> isize {
    cocoa_space_of(receiver).map_or(0, |space| space.components)
}

unsafe extern "C" fn cocoa_model(receiver: Id, _sel: Sel) -> isize {
    cocoa_space_of(receiver).map_or(-1, |space| space.model)
}

unsafe extern "C" fn cocoa_space_name(receiver: Id, _sel: Sel) -> Id {
    cocoa_kind(receiver)
        .and_then(CocoaSpaceKind::name)
        .map_or(ptr::null_mut(), |name| {
            foundation::notification::name_object(name) as Id
        })
}

/// Native bitmap name number, concrete space when one exists, and component count.
pub(super) fn bitmap_space(name: Id) -> Option<(isize, Id, Option<usize>)> {
    let bytes = unsafe { foundation::string::bytes(name) };
    let (number, kind) = match bytes.as_slice() {
        b"NSCalibratedRGBColorSpace" => (2, Some(CocoaSpaceKind::GenericRgb)),
        b"NSDeviceRGBColorSpace" => (6, Some(CocoaSpaceKind::DeviceRgb)),
        b"NSCalibratedWhiteColorSpace" => (1, Some(CocoaSpaceKind::GenericGray)),
        b"NSDeviceWhiteColorSpace" => (1, Some(CocoaSpaceKind::DeviceGray)),
        b"NSCalibratedBlackColorSpace" => (0, Some(CocoaSpaceKind::InvertedGenericGray)),
        b"NSDeviceBlackColorSpace" => (0, Some(CocoaSpaceKind::InvertedDeviceGray)),
        b"NSDeviceCMYKColorSpace" => (5, Some(CocoaSpaceKind::DeviceCmyk)),
        b"NSCustomColorSpace" => (-1, None),
        _ => return None,
    };
    let space = kind.map_or(ptr::null_mut(), cocoa_space);
    let components = kind.map(|kind| kind.components() as usize);
    Some((number, space, components))
}

fn named_cg_space(name: &'static str) -> *const c_void {
    let name = foundation::notification::name_object(name) as corefoundation::base::CFTypeRef;
    unsafe { crate::graphics::CGColorSpaceCreateWithName(name) }
}

unsafe extern "C" fn cocoa_cg_space(receiver: Id, _sel: Sel) -> *const c_void {
    let space = unsafe { &*receiver.cast::<CocoaColorSpace>() };
    let existing = space.cached.load(Ordering::Acquire);
    if !existing.is_null() {
        return existing;
    }
    let candidate = match space.kind {
        CocoaSpaceKind::Srgb => unsafe { crate::graphics::CGColorSpaceCreateSRGB() },
        CocoaSpaceKind::DeviceRgb => unsafe { crate::graphics::CGColorSpaceCreateDeviceRGB() },
        CocoaSpaceKind::GenericRgb => named_cg_space("kCGColorSpaceGenericRGB"),
        CocoaSpaceKind::GenericCmyk => named_cg_space("kCGColorSpaceGenericCMYK"),
        CocoaSpaceKind::DeviceCmyk => named_cg_space("kCGColorSpaceDeviceCMYK"),
        CocoaSpaceKind::GenericGray | CocoaSpaceKind::InvertedGenericGray => {
            named_cg_space("kCGColorSpaceGenericGray")
        }
        CocoaSpaceKind::GenericGamma22Gray => named_cg_space("kCGColorSpaceGenericGrayGamma2_2"),
        CocoaSpaceKind::ExtendedGenericGamma22Gray => named_cg_space("kCGColorSpaceExtendedGray"),
        CocoaSpaceKind::DeviceGray | CocoaSpaceKind::InvertedDeviceGray => unsafe {
            crate::graphics::CGColorSpaceCreateDeviceGray()
        },
        CocoaSpaceKind::Profile => {
            let profile = unsafe { &*space.profile };
            crate::graphics::create_with_icc_bytes(profile)
        }
    }
    .cast_mut();
    if candidate.is_null() {
        return candidate;
    }
    match space.cached.compare_exchange(
        ptr::null_mut(),
        candidate,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => candidate,
        Err(winner) => {
            unsafe { corefoundation::api::CFRelease(candidate) };
            winner
        }
    }
}

unsafe extern "C" fn cocoa_icc_data(receiver: Id, _sel: Sel) -> Id {
    let profile = match cocoa_kind(receiver) {
        Some(CocoaSpaceKind::Srgb | CocoaSpaceKind::GenericRgb) => Some(crate::icc::srgb_profile()),
        Some(CocoaSpaceKind::Profile) => {
            let space = unsafe { &*receiver.cast::<CocoaColorSpace>() };
            Some(unsafe { &*space.profile }.clone())
        }
        _ => None,
    };
    profile.map_or(ptr::null_mut(), |profile| unsafe {
        corefoundation::api::CFAutorelease(corefoundation::collections::new_data(profile)) as Id
    })
}

fn generic_space(model: crate::icc::Model) -> Option<Id> {
    Some(cocoa_space(match model {
        crate::icc::Model::Gray => CocoaSpaceKind::GenericGray,
        crate::icc::Model::Rgb => CocoaSpaceKind::GenericRgb,
        crate::icc::Model::Cmyk => CocoaSpaceKind::GenericCmyk,
        _ => return None,
    }))
}

fn profile_cache() -> &'static Mutex<HashMap<[u8; 16], Box<usize>>> {
    static CACHE: OnceLock<Mutex<HashMap<[u8; 16], Box<usize>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn configure_profile(receiver: Id, profile: &[u8], model: crate::icc::Model) {
    let space = unsafe { &mut *receiver.cast::<CocoaColorSpace>() };
    space.kind = CocoaSpaceKind::Profile;
    space.components = model.components() as isize;
    space.model = model.color_space_model();
    space.profile = Box::into_raw(Box::new(profile.to_vec()));
}

fn init_profile(receiver: Id, profile: &[u8]) -> Id {
    let Some(model) = crate::icc::model(profile) else {
        objc::arc::release(receiver);
        return ptr::null_mut();
    };
    if let Some(model) = crate::icc::generic_model(profile)
        && let Some(shared) = generic_space(model)
    {
        objc::arc::release(receiver);
        return objc::arc::retain(shared);
    }

    let class = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    let base =
        unsafe { objc::object::class_of(receiver) }.is_some_and(|actual| ptr::eq(actual, class));
    if !base {
        configure_profile(receiver, profile, model);
        return receiver;
    }

    let digest = crate::icc::digest(profile);
    let mut cache = profile_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let slot = cache.entry(digest).or_insert_with(|| Box::new(0));
    let weak = (&mut **slot as *mut usize).cast::<Id>();
    let existing = objc::arc::load_weak_retained(weak);
    if !existing.is_null() {
        objc::arc::release(receiver);
        return existing;
    }
    configure_profile(receiver, profile, model);
    objc::arc::store_weak(weak, receiver);
    receiver
}

pub(super) fn profile_space(profile: &[u8]) -> Option<Id> {
    let class = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    let object = objc::object::create_instance(class, 0);
    let result = init_profile(object, profile);
    (!result.is_null()).then_some(result)
}

unsafe extern "C" fn init_with_icc_profile(receiver: Id, _sel: Sel, data: Id) -> Id {
    let Some(profile) = (unsafe { corefoundation::collections::data_bytes(data.cast()) }) else {
        objc::arc::release(receiver);
        return ptr::null_mut();
    };
    init_profile(receiver, profile)
}

unsafe extern "C" fn cocoa_dealloc(receiver: Id, _sel: Sel) {
    let space = unsafe { &mut *receiver.cast::<CocoaColorSpace>() };
    let cached = space.cached.swap(ptr::null_mut(), Ordering::AcqRel);
    if !cached.is_null() {
        unsafe { corefoundation::api::CFRelease(cached) };
    }
    if !space.profile.is_null() {
        unsafe { drop(Box::from_raw(space.profile)) };
        space.profile = ptr::null_mut();
    }
    objc::arc::finalize(receiver);
}

#[repr(C)]
struct SpaceColor {
    isa: *const c_void,
    space: Id,
    cached: AtomicPtr<c_void>,
    count: isize,
    // Components occupy indexed storage immediately after this header.
}

pub(super) const INSTANCE_SIZE: usize = size_of::<SpaceColor>();
static PROTOTYPE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

pub(super) fn srgb(rgba: [f64; 4]) -> Id {
    let space = cocoa_space(CocoaSpaceKind::Srgb);
    let class = objc::class::lookup(c"NSColor").expect("registered color");
    unsafe {
        color_with_space(
            objc::class::ptr(class) as Id,
            objc::sel::get("colorWithColorSpace:components:count:"),
            space,
            rgba.as_ptr(),
            4,
        )
    }
}

pub(super) fn gray(white: f64, alpha: f64, extended: bool) -> Id {
    let kind = match extended {
        true => CocoaSpaceKind::ExtendedGenericGamma22Gray,
        false => CocoaSpaceKind::GenericGamma22Gray,
    };
    unsafe {
        color_with_space(
            ptr::null_mut(),
            ptr::null(),
            cocoa_space(kind),
            [white, alpha].as_ptr(),
            2,
        )
    }
}

pub(super) fn cached_gray(white: f64, alpha: f64) -> Id {
    let class = objc::class::lookup(c"NSCachedColorSpaceColor").expect("registered cached color");
    let values = [white, alpha];
    let value = unsafe {
        new_with_space(
            objc::class::ptr(class) as Id,
            ptr::null(),
            cocoa_space(CocoaSpaceKind::GenericGamma22Gray),
            values.as_ptr(),
            2,
        )
    };
    objc::arc::autorelease(value)
}

pub(super) fn with_components(space: Id, values: &[f64]) -> Id {
    unsafe {
        color_with_space(
            ptr::null_mut(),
            ptr::null(),
            space,
            values.as_ptr(),
            values.len() as isize,
        )
    }
}

pub(super) unsafe extern "C" fn default_rgb_space(receiver: Id, sel: Sel) -> Id {
    unsafe { shared_rgb_space(receiver, sel) }
}

unsafe extern "C" fn color_with_space(
    _class: Id,
    _sel: Sel,
    space: Id,
    values: *const f64,
    count: isize,
) -> Id {
    let class = objc::class::lookup(c"NSColorSpaceColor").expect("registered component class");
    let value = unsafe {
        let create: unsafe extern "C" fn(Id, Sel, Id, *const f64, isize) -> Id =
            std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(create(
            objc::class::ptr(class) as Id,
            objc::sel::get("newWithColorSpace:components:count:"),
            space,
            values,
            count
        ))
    };
    objc::arc::autorelease(value)
}

unsafe extern "C" fn new_with_space(
    receiver: Id,
    _sel: Sel,
    space: Id,
    values: *const f64,
    count: isize,
) -> Id {
    let class = unsafe { objc::class::from_ptr(receiver.cast()) }.expect("class receiver");
    let root = objc::class::lookup(c"NSColorSpaceColor").expect("registered component class");
    let object = if ptr::eq(class, root) {
        let existing = PROTOTYPE.load(Ordering::Acquire);
        if !existing.is_null() {
            existing
        } else {
            let candidate = objc::object::create_instance(root, 0);
            match PROTOTYPE.compare_exchange(
                ptr::null_mut(),
                candidate,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => candidate,
                Err(winner) => {
                    objc::arc::release(candidate);
                    winner
                }
            }
        }
    } else {
        objc::object::create_instance(class, 0)
    };
    // SAFETY: init replaces this fixed header with a count-sized instance.
    unsafe {
        let init: unsafe extern "C" fn(Id, Sel, Id, *const f64, isize) -> Id =
            std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(init(
            object,
            objc::sel::get("initWithColorSpace:components:count:"),
            space,
            values,
            count
        ))
    }
}

unsafe extern "C" fn init_with_space(
    receiver: Id,
    _sel: Sel,
    space: Id,
    values: *const f64,
    count: isize,
) -> Id {
    let class = unsafe { objc::object::class_of(receiver) }.expect("component color");
    if space.is_null() {
        // FIXME (ACCURACY): native raises a catchable NSInvalidArgumentException.
        objc::fail!("NSColorSpaceColor: nil color space");
    }
    let expected = unsafe {
        let get: unsafe extern "C" fn(Id, Sel) -> isize = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(get(space, objc::sel::get("numberOfColorComponents")))
    };
    if expected.checked_add(1) != Some(count) || count < 0 {
        // FIXME (ACCURACY): native raises a catchable NSInvalidArgumentException.
        objc::fail!("NSColorSpaceColor: invalid component count");
    }
    let extra = (count as usize)
        .checked_mul(size_of::<f64>())
        .expect("component allocation size");
    if receiver != PROTOTYPE.load(Ordering::Acquire) {
        objc::arc::release(receiver);
    }
    let object = objc::object::create_instance(class, extra);
    if object.is_null() {
        return object;
    }
    let color = unsafe { &mut *object.cast::<SpaceColor>() };
    color.space = objc::arc::retain(space);
    color.count = count;
    // SAFETY: the input contains count doubles; the indexed tail was allocated above.
    unsafe {
        ptr::copy_nonoverlapping(
            values,
            object.cast::<u8>().add(INSTANCE_SIZE).cast(),
            count as usize,
        )
    };
    object
}

unsafe extern "C" fn component_count(receiver: Id, _sel: Sel) -> isize {
    unsafe { (*receiver.cast::<SpaceColor>()).count }
}

unsafe extern "C" fn color_space(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<SpaceColor>()).space }
}

unsafe extern "C" fn color_space_name(_receiver: Id, _sel: Sel) -> Id {
    foundation::notification::name_object("NSCustomColorSpace") as Id
}

unsafe extern "C" fn get_components(receiver: Id, _sel: Sel, out: *mut f64) {
    let count = unsafe { (*receiver.cast::<SpaceColor>()).count };
    // SAFETY: a caller-sized output and the count-sized inline component tail.
    unsafe {
        ptr::copy(
            receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(),
            out,
            count as usize,
        )
    };
}

unsafe extern "C" fn get_rgba(
    receiver: Id,
    _sel: Sel,
    r: *mut f64,
    g: *mut f64,
    b: *mut f64,
    a: *mut f64,
) {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    if model(color.space) != Some(1) {
        objc::fail!("NSColorSpaceColor: RGB extraction needs a converted RGB color space");
    }
    let values = unsafe {
        std::slice::from_raw_parts(receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(), 4)
    };
    for (out, value) in [r, g, b, a].into_iter().zip(values) {
        if !out.is_null() {
            unsafe { out.write(*value) };
        }
    }
}

unsafe extern "C" fn get_cmyka(
    receiver: Id,
    _sel: Sel,
    cyan: *mut f64,
    magenta: *mut f64,
    yellow: *mut f64,
    black: *mut f64,
    alpha: *mut f64,
) {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    if model(color.space) != Some(2) {
        objc::fail!("NSColorSpaceColor: CMYK extraction needs a converted CMYK color space");
    }
    let values = unsafe {
        std::slice::from_raw_parts(receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(), 5)
    };
    for (out, value) in [cyan, magenta, yellow, black, alpha]
        .into_iter()
        .zip(values)
    {
        if !out.is_null() {
            unsafe { out.write(*value) };
        }
    }
}

unsafe extern "C" fn cmyk_component(receiver: Id, sel: Sel) -> f64 {
    let mut components = [0.0; 5];
    unsafe {
        get_cmyka(
            receiver,
            sel,
            &mut components[0],
            &mut components[1],
            &mut components[2],
            &mut components[3],
            &mut components[4],
        )
    };
    match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"cyanComponent" => components[0],
        b"magentaComponent" => components[1],
        b"yellowComponent" => components[2],
        _ => components[3],
    }
}

pub(super) unsafe fn rgba_components(receiver: Id) -> Option<(f64, f64, f64, f64)> {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    let values = unsafe {
        std::slice::from_raw_parts(
            receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(),
            color.count as usize,
        )
    };
    match (model(color.space), values) {
        (Some(0), [white, alpha]) => Some((*white, *white, *white, *alpha)),
        (Some(1), [red, green, blue, alpha]) => Some((*red, *green, *blue, *alpha)),
        _ => None,
    }
}

pub(super) unsafe fn gray_components(receiver: Id) -> Option<(f64, f64)> {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    let values = unsafe {
        std::slice::from_raw_parts(
            receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(),
            color.count as usize,
        )
    };
    match (model(color.space), values) {
        (Some(0), [white, alpha]) => Some((*white, *alpha)),
        _ => None,
    }
}

pub(super) fn model(space: Id) -> Option<isize> {
    cocoa_space_of(space).map(|space| space.model)
}

unsafe extern "C" fn white_component(receiver: Id, sel: Sel) -> f64 {
    let mut white = 0.0;
    unsafe { get_white(receiver, sel, &mut white, ptr::null_mut()) };
    white
}

unsafe extern "C" fn get_white(receiver: Id, sel: Sel, white: *mut f64, alpha: *mut f64) {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    if model(color.space) == Some(0) && color.count == 2 {
        let values = unsafe {
            std::slice::from_raw_parts(receiver.cast::<u8>().add(INSTANCE_SIZE).cast::<f64>(), 2)
        };
        if !white.is_null() {
            unsafe { white.write(values[0]) };
        }
        if !alpha.is_null() {
            unsafe { alpha.write(values[1]) };
        }
        return;
    }
    unsafe { super::get_white(receiver, sel, white, alpha) };
}

unsafe extern "C" fn alpha(receiver: Id, _sel: Sel) -> f64 {
    let count = unsafe { (*receiver.cast::<SpaceColor>()).count } as usize;
    unsafe {
        receiver
            .cast::<u8>()
            .add(INSTANCE_SIZE)
            .cast::<f64>()
            .add(count - 1)
            .read()
    }
}

unsafe extern "C" fn cg_color(receiver: Id, _sel: Sel) -> *const c_void {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    super::cached_cg_color(&color.cached, || unsafe {
        let get: unsafe extern "C" fn(Id, Sel) -> *const c_void =
            std::mem::transmute(objc::msg::entry());
        let space = darwin::call_as_darwin!(get(color.space, objc::sel::get("CGColorSpace")));
        crate::cgcontext::CGColorCreate(space, receiver.cast::<u8>().add(INSTANCE_SIZE).cast())
    })
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    let color = unsafe { &*receiver.cast::<SpaceColor>() };
    unsafe { crate::cgcontext::CGColorRelease(color.cached.load(Ordering::Acquire)) };
    objc::arc::release(color.space);
    objc::arc::finalize(receiver);
}

pub(super) fn install() {
    let cocoa = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    class_methods!(cocoa, {
        "sRGBColorSpace" => shared_rgb_space, c"@16@0:8";
        "deviceRGBColorSpace" => shared_rgb_space, c"@16@0:8";
        "genericRGBColorSpace" => shared_rgb_space, c"@16@0:8";
        "genericGrayColorSpace" => generic_gray_space, c"@16@0:8";
        "genericGamma22GrayColorSpace" => generic_gamma22_gray_space, c"@16@0:8";
        "extendedGenericGamma22GrayColorSpace" => extended_generic_gamma22_gray_space, c"@16@0:8";
        "deviceGrayColorSpace" => device_gray_space, c"@16@0:8";
        "genericCMYKColorSpace" => generic_cmyk_space, c"@16@0:8";
        "deviceCMYKColorSpace" => device_cmyk_space, c"@16@0:8";
        "_invertedGenericGrayColorSpace" => inverted_generic_gray_space, c"@16@0:8";
        "_invertedDeviceGrayColorSpace" => inverted_device_gray_space, c"@16@0:8";
        "colorSpaceForColorSpaceName:" => color_space_for_name, c"@24@0:8@16";
    });
    methods!(cocoa, {
        "initWithICCProfileData:" => init_with_icc_profile, c"@24@0:8@16";
        "CGColorSpace" => cocoa_cg_space, c"^v16@0:8";
        "ICCProfileData" => cocoa_icc_data, c"@16@0:8";
        "numberOfColorComponents" => cocoa_component_count, c"q16@0:8";
        "colorSpaceModel" => cocoa_model, c"q16@0:8";
        "colorSpaceName" => cocoa_space_name, c"@16@0:8";
        "dealloc" => cocoa_dealloc, c"v16@0:8";
    });
    let color = objc::class::lookup(c"NSColor").expect("registered color");
    class_methods!(color, { "colorWithColorSpace:components:count:" => color_with_space, c"@40@0:8@16^d24q32"; });
    let class = objc::class::lookup(c"NSColorSpaceColor").expect("registered component class");
    class_methods!(class, { "newWithColorSpace:components:count:" => new_with_space, c"@40@0:8@16^d24q32"; });
    methods!(class, {
        "initWithColorSpace:components:count:" => init_with_space, c"@40@0:8@16^d24q32";
        "colorSpace" => color_space, c"@16@0:8";
        "colorSpaceName" => color_space_name, c"@16@0:8";
        "numberOfComponents" => component_count, c"q16@0:8";
        "getComponents:" => get_components, c"v24@0:8^d16";
        "getRed:green:blue:alpha:" => get_rgba, c"v48@0:8^d16^d24^d32^d40";
        "getCyan:magenta:yellow:black:alpha:" => get_cmyka, c"v56@0:8^d16^d24^d32^d40^d48";
        "cyanComponent" => cmyk_component, c"d16@0:8";
        "magentaComponent" => cmyk_component, c"d16@0:8";
        "yellowComponent" => cmyk_component, c"d16@0:8";
        "blackComponent" => cmyk_component, c"d16@0:8";
        "whiteComponent" => white_component, c"d16@0:8";
        "getWhite:alpha:" => get_white, c"v32@0:8^d16^d24";
        "alphaComponent" => alpha, c"d16@0:8";
        "CGColor" => cg_color, c"^{CGColor=}16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cocoa_gray_rgb_and_cmyk_spaces_are_distinct_singletons_with_native_models() {
        crate::bootstrap();
        let srgb = cocoa_space(CocoaSpaceKind::Srgb);
        let device_rgb = cocoa_space(CocoaSpaceKind::DeviceRgb);
        let generic_rgb = cocoa_space(CocoaSpaceKind::GenericRgb);
        let generic_gray = cocoa_space(CocoaSpaceKind::GenericGray);
        let gamma_gray = cocoa_space(CocoaSpaceKind::GenericGamma22Gray);
        let extended_gray = cocoa_space(CocoaSpaceKind::ExtendedGenericGamma22Gray);
        let device_gray = cocoa_space(CocoaSpaceKind::DeviceGray);
        let generic_cmyk = cocoa_space(CocoaSpaceKind::GenericCmyk);
        let device_cmyk = cocoa_space(CocoaSpaceKind::DeviceCmyk);
        let inverted_gray = cocoa_space(CocoaSpaceKind::InvertedGenericGray);
        let inverted_device = cocoa_space(CocoaSpaceKind::InvertedDeviceGray);
        let identities = [
            srgb,
            device_rgb,
            generic_rgb,
            generic_gray,
            gamma_gray,
            extended_gray,
            device_gray,
            generic_cmyk,
            device_cmyk,
            inverted_gray,
            inverted_device,
        ];
        for (index, left) in identities.iter().enumerate() {
            assert_eq!(
                *left,
                cocoa_space(unsafe { (*left.cast::<CocoaColorSpace>()).kind })
            );
            assert!(identities[index + 1..].iter().all(|right| left != right));
        }
        for rgb in [srgb, device_rgb, generic_rgb] {
            assert_eq!(unsafe { cocoa_component_count(rgb, ptr::null()) }, 3);
            assert_eq!(unsafe { cocoa_model(rgb, ptr::null()) }, 1);
            let cg = unsafe { cocoa_cg_space(rgb, ptr::null()) };
            assert_eq!(
                unsafe { crate::graphics::CGColorSpaceGetNumberOfComponents(cg) },
                3
            );
        }
        for gray in [
            generic_gray,
            gamma_gray,
            extended_gray,
            device_gray,
            inverted_gray,
            inverted_device,
        ] {
            assert_eq!(unsafe { cocoa_component_count(gray, ptr::null()) }, 1);
            assert_eq!(unsafe { cocoa_model(gray, ptr::null()) }, 0);
            let cg = unsafe { cocoa_cg_space(gray, ptr::null()) };
            assert_eq!(
                unsafe { crate::graphics::CGColorSpaceGetNumberOfComponents(cg) },
                1
            );
        }
        for cmyk in [generic_cmyk, device_cmyk] {
            assert_eq!(unsafe { cocoa_component_count(cmyk, ptr::null()) }, 4);
            assert_eq!(unsafe { cocoa_model(cmyk, ptr::null()) }, 2);
            let cg = unsafe { cocoa_cg_space(cmyk, ptr::null()) };
            assert_eq!(
                unsafe { crate::graphics::CGColorSpaceGetNumberOfComponents(cg) },
                4
            );
        }
        for (name, number, expected) in [
            ("NSCalibratedRGBColorSpace", 2, generic_rgb),
            ("NSDeviceRGBColorSpace", 6, device_rgb),
            ("NSCalibratedWhiteColorSpace", 1, generic_gray),
            ("NSDeviceWhiteColorSpace", 1, device_gray),
            ("NSCalibratedBlackColorSpace", 0, inverted_gray),
            ("NSDeviceBlackColorSpace", 0, inverted_device),
            ("NSDeviceCMYKColorSpace", 5, device_cmyk),
        ] {
            let name = foundation::notification::name_object(name) as Id;
            let (got_number, got, components) = bitmap_space(name).expect("known bitmap space");
            assert_eq!((got_number, got), (number, expected));
            assert_eq!(
                components,
                Some(unsafe { cocoa_component_count(expected, ptr::null()) } as usize)
            );
            assert_eq!(
                unsafe { color_space_for_name(ptr::null_mut(), ptr::null(), name) },
                expected
            );
        }
        let custom = foundation::notification::name_object("NSCustomColorSpace") as Id;
        assert_eq!(bitmap_space(custom), Some((-1, ptr::null_mut(), None)));
        let unknown = foundation::string::from_str("UnknownColorSpace");
        assert!(bitmap_space(unknown).is_none());
        assert!(!unsafe { cocoa_icc_data(srgb, ptr::null()) }.is_null());
        assert!(unsafe { cocoa_icc_data(device_gray, ptr::null()) }.is_null());
    }

    #[test]
    fn component_extractors_follow_the_color_space_model() {
        crate::bootstrap();
        let rgb = with_components(
            cocoa_space(CocoaSpaceKind::DeviceRgb),
            &[0.1, 0.2, 0.3, 0.4],
        );
        let cmyk = with_components(
            cocoa_space(CocoaSpaceKind::DeviceCmyk),
            &[0.1, 0.2, 0.3, 0.4, 0.5],
        );
        let mut rgba = [0.0; 4];
        let mut cmyka = [0.0; 5];
        // SAFETY: component colours this test made and writable outputs.
        unsafe {
            get_rgba(
                rgb,
                ptr::null(),
                &mut rgba[0],
                &mut rgba[1],
                &mut rgba[2],
                &mut rgba[3],
            );
            get_cmyka(
                cmyk,
                ptr::null(),
                &mut cmyka[0],
                &mut cmyka[1],
                &mut cmyka[2],
                &mut cmyka[3],
                &mut cmyka[4],
            );
        }
        assert_eq!(rgba, [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(cmyka, [0.1, 0.2, 0.3, 0.4, 0.5]);
        // SAFETY: the CMYK colour and the registered component selectors.
        unsafe {
            assert_eq!(cmyk_component(cmyk, objc::sel::get("cyanComponent")), 0.1);
            assert_eq!(
                cmyk_component(cmyk, objc::sel::get("magentaComponent")),
                0.2
            );
            assert_eq!(cmyk_component(cmyk, objc::sel::get("yellowComponent")), 0.3);
            assert_eq!(cmyk_component(cmyk, objc::sel::get("blackComponent")), 0.4);
        }
        objc::arc::release(rgb);
        objc::arc::release(cmyk);
    }

    #[test]
    fn icc_profiles_are_validated_cached_and_owned_by_their_color_spaces() {
        crate::bootstrap();
        let profile = crate::icc::srgb_profile();
        let first = profile_space(&profile).expect("valid ICC profile");
        let second = profile_space(&profile).expect("cached ICC profile");
        assert_eq!(first, second);
        assert_eq!(unsafe { cocoa_component_count(first, ptr::null()) }, 3);
        assert_eq!(unsafe { cocoa_model(first, ptr::null()) }, 1);
        assert!(unsafe { cocoa_space_name(first, ptr::null()) }.is_null());

        let data = unsafe { cocoa_icc_data(first, ptr::null()) };
        assert!(!data.is_null());
        let data = objc::arc::retain(data);
        let cg = unsafe { cocoa_cg_space(first, ptr::null()) };
        assert!(!cg.is_null());
        assert_eq!(unsafe { crate::cgcontext::CGColorSpaceGetModel(cg) }, 1);
        let cg_data = unsafe { crate::graphics::CGColorSpaceCopyICCData(cg) };
        assert_eq!(
            unsafe { corefoundation::collections::data_bytes(cg_data) },
            Some(profile.as_slice())
        );
        unsafe { corefoundation::api::CFRelease(cg_data) };

        objc::arc::release(first);
        objc::arc::release(second);
        assert_eq!(
            unsafe { corefoundation::collections::data_bytes(data.cast()) },
            Some(profile.as_slice())
        );
        objc::arc::release(data);

        let mut invalid = profile;
        invalid[36..40].copy_from_slice(b"nope");
        assert!(profile_space(&invalid).is_none());
    }
}
