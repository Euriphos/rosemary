use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

mod catalog;
mod space;

use foundation::geometry::{CGFloat, NSPoint, NSRect, NSSize};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[repr(C)]
pub struct Color {
    isa: *const c_void,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
    cached: AtomicPtr<c_void>,
}

#[repr(C)]
struct WhiteColor {
    isa: *const c_void,
    white: CGFloat,
    alpha: CGFloat,
    cached: AtomicPtr<c_void>,
}

pub const INSTANCE_SIZE: usize = size_of::<usize>();
pub(crate) const RGB_INSTANCE_SIZE: usize = size_of::<Color>();
pub(crate) const WHITE_INSTANCE_SIZE: usize = size_of::<WhiteColor>();
pub(crate) const COLOR_SPACE_INSTANCE_SIZE: usize = space::COCOA_INSTANCE_SIZE;
pub(crate) const SPACE_INSTANCE_SIZE: usize = space::INSTANCE_SIZE;
pub(crate) const CATALOG_INSTANCE_SIZE: usize = catalog::INSTANCE_SIZE;
pub(crate) const DYNAMIC_INSTANCE_SIZE: usize = catalog::DYNAMIC_INSTANCE_SIZE;
pub(crate) const CORE_UI_INSTANCE_SIZE: usize = catalog::CORE_UI_INSTANCE_SIZE;

/// The components of `color`, or opaque black for anything that is not one.
///
/// # Safety
///
/// `color` must be null or an object this runtime allocated.
pub unsafe fn components(color: Id) -> (f64, f64, f64, f64) {
    let actual = unsafe { objc::object::class_of(color) };
    let is_color = actual.is_some_and(|c| {
        objc::class::lookup(c"NSColor").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    });
    if !is_color {
        return (0.0, 0.0, 0.0, 1.0);
    }
    if actual.is_some_and(|class| {
        objc::class::lookup(c"NSCalibratedWhiteColor").is_some_and(|white| {
            class
                .chain()
                .any(|candidate| std::ptr::eq(candidate, white))
        })
    }) {
        let color = unsafe { &*color.cast::<WhiteColor>() };
        return (color.white, color.white, color.white, color.alpha);
    }
    if actual.is_some_and(|class| {
        objc::class::lookup(c"NSColorSpaceColor").is_some_and(|space| {
            class
                .chain()
                .any(|candidate| std::ptr::eq(candidate, space))
        })
    }) && let Some(components) = unsafe { space::rgba_components(color) }
    {
        return components;
    }
    let color = if actual.is_some_and(catalog::is_catalog) {
        // Catalogs must resolve before public RGB extraction.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let convert: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let class = objc::class::lookup(c"NSColorSpace").expect("registered space");
            let space = darwin::call_as_darwin!(get(
                objc::class::ptr(class) as Id,
                objc::sel::get("sRGBColorSpace")
            ));
            let converted = darwin::call_as_darwin!(convert(
                color,
                objc::sel::get("colorUsingColorSpace:"),
                space
            ));
            if converted.is_null() {
                return (0.0, 0.0, 0.0, 1.0);
            }
            if converted != color {
                return components(converted);
            }
            converted
        }
    } else {
        color
    };
    // NSColor is abstract; a subclass may own catalog names or a component tail.
    let mut rgba = [0.0, 0.0, 0.0, 1.0];
    // SAFETY: this is the public RGB extraction message, including guest overrides.
    unsafe {
        let get: unsafe extern "C" fn(Id, Sel, *mut f64, *mut f64, *mut f64, *mut f64) =
            std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(get(
            color,
            objc::sel::get("getRed:green:blue:alpha:"),
            &mut rgba[0],
            &mut rgba[1],
            &mut rgba[2],
            &mut rgba[3]
        ));
    }
    (rgba[0], rgba[1], rgba[2], rgba[3])
}

/// A colour object holding these components, owned by nobody: the caller gets it
/// back autoreleased, as every `+colorWith...` constructor's result is.
fn make(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    objc::arc::autorelease(allocate(red, green, blue, alpha))
}

/// A colour object with a reference this function keeps.
fn allocate(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    let class = objc::class::lookup(c"NSCalibratedRGBColor").expect("declared before its methods");
    // SAFETY: `Color` is the layout the class was registered with.
    let color = unsafe { corefoundation::base::allocate::<Color>(class) };
    // SAFETY: freshly allocated; every field is written before it is read.
    unsafe {
        (*color).red = red;
        (*color).green = green;
        (*color).blue = blue;
        (*color).alpha = alpha;
    }
    color as Id
}

/// Keep legacy component-color singletons alive across autorelease pools.
fn singleton(name: &str, red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    static COLORS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
    let mut colors = COLORS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, object)) = colors.iter().find(|(n, _)| n == name) {
        return *object as Id;
    }
    let color = allocate(red, green, blue, alpha);
    // Retained forever: a named colour a guest can release is one it can make
    // dangle, and these are handed out unowned.
    objc::arc::make_immortal(color);
    colors.push((name.to_string(), color as usize));
    color
}

fn white_singleton(name: &str, white: f64, alpha: f64) -> Id {
    static COLORS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
    let mut colors = COLORS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((_, object)) = colors.iter().find(|(candidate, _)| candidate == name) {
        return *object as Id;
    }
    let color = space::cached_gray(white, alpha);
    objc::arc::make_immortal(color);
    colors.push((name.to_owned(), color as usize));
    color
}

fn basic_white(name: &str) -> Option<(f64, f64)> {
    match name {
        "clearColor" => Some((0.0, 0.0)),
        "blackColor" => Some((0.0, 1.0)),
        "whiteColor" => Some((1.0, 1.0)),
        "grayColor" => Some((0.5, 1.0)),
        "lightGrayColor" => Some((2.0 / 3.0, 1.0)),
        "darkGrayColor" => Some((1.0 / 3.0, 1.0)),
        _ => None,
    }
}

macro_rules! color8 {
    ($name:literal, $red:expr, $green:expr, $blue:expr, $alpha:expr) => {
        (
            $name,
            ($red as f64) / 255.0,
            ($green as f64) / 255.0,
            ($blue as f64) / 255.0,
            ($alpha as f64) / 255.0,
        )
    };
}

/// Legacy component palette, separate from the catalog/dynamic color classes.
///
/// Physical entries preserve the exact BGRA bytes in macOS 15's Aqua catalog.
/// Selection entries absent from that table are the default blue-accent
/// fallbacks used when CoreUI's computed tint effects are unavailable.
static NAMED: &[(&str, f64, f64, f64, f64)] = &[
    color8!("textColor", 0, 0, 0, 255),
    color8!("labelColor", 0, 0, 0, 216),
    color8!("windowBackgroundColor", 236, 236, 236, 255),
    color8!("controlColor", 255, 255, 255, 255),
    color8!("controlTextColor", 0, 0, 0, 216),
    color8!("controlBackgroundColor", 255, 255, 255, 255),
    color8!("textBackgroundColor", 255, 255, 255, 255),
    color8!("selectedTextColor", 0, 0, 0, 255),
    color8!("windowFrameTextColor", 0, 0, 0, 216),
    color8!("disabledControlTextColor", 0, 0, 0, 63),
    // The selection and header colours a widget toolkit builds a palette out of.
    // Qt asks for all of these while its Cocoa plugin is still loading, and one
    // it cannot get is not a wrong shade - it is an unrecognised selector and a
    // program that stops. The accent-dependent ones are the blue accent's, which
    // is the default and the only one this runtime has: there is no
    // `NSColorAppearance` here to read another from.
    color8!("headerTextColor", 0, 0, 0, 216),
    color8!("headerColor", 170, 170, 170, 255),
    color8!("selectedControlColor", 179, 215, 255, 255),
    color8!("selectedControlTextColor", 0, 0, 0, 216),
    color8!("selectedTextBackgroundColor", 179, 215, 255, 255),
    color8!("alternateSelectedControlColor", 0, 100, 224, 255),
    color8!("alternateSelectedControlTextColor", 255, 255, 255, 255),
    color8!("selectedContentBackgroundColor", 0, 100, 224, 255),
    color8!("selectedMenuItemTextColor", 255, 255, 255, 255),
    // "Unemphasized" is the selection in a view that is not the first responder:
    // grey rather than accented, with the ordinary text colour on top.
    color8!(
        "unemphasizedSelectedContentBackgroundColor",
        220,
        220,
        220,
        255
    ),
    color8!(
        "unemphasizedSelectedTextBackgroundColor",
        220,
        220,
        220,
        255
    ),
    color8!("unemphasizedSelectedTextColor", 0, 0, 0, 255),
    // The focus ring is drawn over what it surrounds, so its alpha is part of
    // the colour rather than something the caller applies.
    color8!("keyboardFocusIndicatorColor", 59, 153, 252, 255),
    color8!("linkColor", 0, 104, 218, 255),
    color8!("shadowColor", 0, 0, 0, 255),
    color8!("highlightColor", 255, 255, 255, 255),
    color8!("gridColor", 204, 204, 204, 255),
    color8!("controlHighlightColor", 255, 255, 255, 255),
    color8!("secondarySelectedControlColor", 220, 220, 220, 255),
    color8!("scrollBarColor", 170, 170, 170, 255),
    // The label tiers and the separator differ from `labelColor` only in alpha,
    // which is how AppKit defines them.
    color8!("secondaryLabelColor", 0, 0, 0, 127),
    color8!("tertiaryLabelColor", 0, 0, 0, 63),
    color8!("quaternaryLabelColor", 0, 0, 0, 25),
    color8!("placeholderTextColor", 0, 0, 0, 63),
    color8!("separatorColor", 0, 0, 0, 25),
    color8!("underPageBackgroundColor", 150, 150, 150, 229),
    color8!("alternatingContentBackgroundColor", 245, 245, 245, 255),
    // The `systemX` palette, whose values are Apple's published sRGB ones. A
    // program picks one to draw with rather than asking the appearance about it.
    color8!("systemRedColor", 255, 59, 48, 255),
    color8!("systemGreenColor", 40, 205, 65, 255),
    color8!("systemBlueColor", 0, 122, 255, 255),
    color8!("systemOrangeColor", 255, 149, 0, 255),
    color8!("systemYellowColor", 255, 204, 0, 255),
    color8!("systemPinkColor", 255, 45, 85, 255),
    color8!("systemPurpleColor", 175, 82, 222, 255),
    color8!("systemTealColor", 90, 200, 250, 255),
    color8!("systemIndigoColor", 88, 86, 214, 255),
    color8!("systemBrownColor", 162, 132, 94, 255),
    color8!("systemGrayColor", 142, 142, 147, 255),
    color8!("controlAccentColor", 0, 122, 255, 255),
    color8!("blackColor", 0, 0, 0, 255),
    color8!("whiteColor", 255, 255, 255, 255),
    color8!("clearColor", 0, 0, 0, 0),
    color8!("redColor", 255, 0, 0, 255),
    color8!("greenColor", 0, 255, 0, 255),
    color8!("blueColor", 0, 0, 255, 255),
    color8!("yellowColor", 255, 255, 0, 255),
    color8!("cyanColor", 0, 255, 255, 255),
    color8!("magentaColor", 255, 0, 255, 255),
    ("grayColor", 0.5, 0.5, 0.5, 1.0),
    color8!("lightGrayColor", 170, 170, 170, 255),
    color8!("darkGrayColor", 85, 85, 85, 255),
];

/// One `+namedColor`, resolved by the selector it was sent.
///
/// A single implementation for the whole table rather than twelve: the selector
/// is an argument of every method, so the name it was reached by is the lookup
/// key, and twelve near-identical functions would be twelve places to get a
/// component wrong.
unsafe extern "C" fn named(_class: Id, sel: Sel) -> Id {
    // SAFETY: a registered selector is a NUL-terminated interned name.
    let name = unsafe { std::ffi::CStr::from_ptr(sel) };
    let name = name.to_string_lossy();
    if let Some((white, alpha)) = basic_white(&name) {
        return white_singleton(&name, white, alpha);
    }
    let dark = dark_variant(&name).is_some() && crate::appearance::is_dark();
    let key = match dark {
        true => format!("{name}:dark"),
        false => name.to_string(),
    };
    match components_in(&name, dark) {
        Some((r, g, b, a)) => singleton(&key, r, g, b, a),
        // Unreachable through dispatch - the selector was installed from this
        // very table - and named rather than silent in case it stops being.
        None => objc::fail!("+[NSColor {name}]: not one of this runtime's named colours"),
    }
}

/// Exact Dark Aqua physical records plus the computed aliases that have no
/// standalone record in the catalog.
static DARK: &[(&str, f64, f64, f64, f64)] = &[
    color8!("textColor", 255, 255, 255, 255),
    color8!("labelColor", 255, 255, 255, 216),
    color8!("windowBackgroundColor", 50, 50, 50, 255),
    color8!("controlColor", 255, 255, 255, 63),
    color8!("controlTextColor", 255, 255, 255, 216),
    color8!("controlBackgroundColor", 30, 30, 30, 255),
    color8!("textBackgroundColor", 30, 30, 30, 255),
    color8!("selectedTextColor", 255, 255, 255, 255),
    color8!("windowFrameTextColor", 255, 255, 255, 216),
    color8!("disabledControlTextColor", 255, 255, 255, 63),
    color8!("headerTextColor", 255, 255, 255, 255),
    color8!("headerColor", 255, 255, 255, 255),
    color8!("selectedControlTextColor", 255, 255, 255, 216),
    color8!("unemphasizedSelectedTextColor", 255, 255, 255, 255),
    color8!(
        "unemphasizedSelectedContentBackgroundColor",
        70,
        70,
        70,
        255
    ),
    color8!("unemphasizedSelectedTextBackgroundColor", 70, 70, 70, 255),
    color8!("keyboardFocusIndicatorColor", 37, 173, 255, 127),
    color8!("linkColor", 65, 156, 255, 255),
    color8!("highlightColor", 180, 180, 180, 255),
    color8!("gridColor", 26, 26, 26, 255),
    color8!("controlHighlightColor", 255, 255, 255, 25),
    color8!("secondarySelectedControlColor", 70, 70, 70, 255),
    color8!("secondaryLabelColor", 255, 255, 255, 140),
    color8!("tertiaryLabelColor", 255, 255, 255, 63),
    color8!("quaternaryLabelColor", 255, 255, 255, 25),
    color8!("placeholderTextColor", 255, 255, 255, 63),
    color8!("separatorColor", 255, 255, 255, 25),
    color8!("underPageBackgroundColor", 40, 40, 40, 255),
    color8!("alternatingContentBackgroundColor", 41, 41, 41, 255),
    color8!("systemRedColor", 255, 69, 58, 255),
    color8!("systemGreenColor", 50, 215, 75, 255),
    color8!("systemBlueColor", 10, 132, 255, 255),
    color8!("systemOrangeColor", 255, 159, 10, 255),
    color8!("systemYellowColor", 255, 214, 10, 255),
    color8!("systemPinkColor", 255, 55, 95, 255),
    color8!("systemPurpleColor", 191, 90, 242, 255),
    color8!("systemTealColor", 106, 196, 220, 255),
    color8!("systemIndigoColor", 94, 92, 230, 255),
    color8!("systemBrownColor", 172, 142, 104, 255),
    color8!("systemGrayColor", 152, 152, 157, 255),
];

fn dark_variant(name: &str) -> Option<(f64, f64, f64, f64)> {
    DARK.iter()
        .find(|(candidate, ..)| *candidate == name)
        .map(|(_, red, green, blue, alpha)| (*red, *green, *blue, *alpha))
}

/// The straight RGBA of the named system colour `name` in the current
/// appearance, without making a colour object.
pub(crate) fn named_components(name: &str) -> Option<(f64, f64, f64, f64)> {
    components_in(name, crate::appearance::is_dark())
}

fn components_in(name: &str, dark: bool) -> Option<(f64, f64, f64, f64)> {
    if let Some(components) = dark_variant(name).filter(|_| dark) {
        return Some(components);
    }
    NAMED
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(_, r, g, b, a)| (*r, *g, *b, *a))
}

/// An autoreleased colour of these components, for a decoder.
pub(crate) fn rgba(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    make(red, green, blue, alpha)
}

/// The named system colour `name`, such as `labelColor`, or `None` for one this
/// runtime does not define.
pub(crate) fn named_color(name: &str) -> Option<Id> {
    NAMED
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|_| unsafe { named(std::ptr::null_mut(), objc::sel::get(name)) })
}

/// `+colorNamed:bundle:`: the colour asset of that name in the bundle's asset
/// catalog, the main bundle's for nil, or nil for a name it does not have.
///
/// Resolved for the current appearance when drawn, as AppKit's dynamic
/// `NSCoreUICatalogColor` is.
unsafe extern "C" fn color_named_bundle(_class: Id, _sel: Sel, name: Id, bundle: Id) -> Id {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: nil or the `NSBundle` the selector takes.
    let Some(layout) = (unsafe { foundation::bundle::layout_of(bundle) }) else {
        return std::ptr::null_mut();
    };
    unsafe { catalog::asset_color(name, layout) }
}

unsafe extern "C" fn color_named(class: Id, sel: Sel, name: Id) -> Id {
    // SAFETY: the same receiver and name, and nil for the main bundle.
    unsafe { color_named_bundle(class, sel, name, std::ptr::null_mut()) }
}

/// `+currentControlTint`: `NSBlueControlTint`, the default appearance's, which
/// the selection and accent colours above are.
unsafe extern "C" fn current_control_tint(_class: Id, _sel: Sel) -> usize {
    1
}

unsafe extern "C" fn alternating_row_colors(_class: Id, _sel: Sel) -> Id {
    static COLORS: std::sync::Mutex<[usize; 2]> = std::sync::Mutex::new([0; 2]);
    let dark = crate::appearance::is_dark() as usize;
    let mut colors = COLORS.lock().unwrap_or_else(|e| e.into_inner());
    let kept = &mut colors[dark];
    if *kept != 0 {
        return *kept as Id;
    }
    let even = named_color("controlBackgroundColor").expect("a named color");
    let odd = named_color("alternatingContentBackgroundColor").expect("a named color");
    let array = corefoundation::collections::new_array(
        &[
            even as corefoundation::base::CFTypeRef,
            odd as corefoundation::base::CFTypeRef,
        ],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    *kept = array as usize;
    array as Id
}

/// Blend in calibrated RGB, converting both operands before testing the fraction.
unsafe extern "C" fn blended(receiver: Id, _sel: Sel, fraction: f64, other: Id) -> Id {
    if receiver == other {
        return receiver;
    }
    let space = foundation::notification::name_object("NSCalibratedRGBColorSpace") as Id;
    let convert: unsafe extern "C" fn(Id, Sel, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let left = unsafe {
        darwin::call_as_darwin!(convert(
            receiver,
            objc::sel::get("colorUsingColorSpaceName:"),
            space
        ))
    };
    if left.is_null() {
        return left;
    }
    let right = unsafe {
        darwin::call_as_darwin!(convert(
            other,
            objc::sel::get("colorUsingColorSpaceName:"),
            space
        ))
    };
    if right.is_null() {
        return right;
    }
    if fraction >= 1.0 {
        return right;
    }
    if fraction <= 0.0 {
        return left;
    }
    // Unordered SSE comparisons take the arithmetic path, preserving NaN propagation.
    let (lr, lg, lb, la) = unsafe { components(left) };
    let (rr, rg, rb, ra) = unsafe { components(right) };
    let remaining = 1.0 - fraction;
    let class = objc::class::lookup(c"NSColor").expect("registered color");
    unsafe {
        color_with_rgba(
            objc::class::ptr(class) as Id,
            objc::sel::get("colorWithCalibratedRed:green:blue:alpha:"),
            rr * fraction + lr * remaining,
            rg * fraction + lg * remaining,
            rb * fraction + lb * remaining,
            fraction * ra + remaining * la,
        )
    }
}

unsafe fn shade(receiver: Id, level: f64, selector: &str) -> Id {
    let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("registered color")) as Id;
    let get: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let target = unsafe { darwin::call_as_darwin!(get(class, objc::sel::get(selector))) };
    let blend: unsafe extern "C" fn(Id, Sel, f64, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(blend(
            receiver,
            objc::sel::get("blendedColorWithFraction:ofColor:"),
            level,
            target
        ))
    }
}

unsafe extern "C" fn highlight_with_level(receiver: Id, _sel: Sel, level: f64) -> Id {
    unsafe { shade(receiver, level, "highlightColor") }
}

unsafe extern "C" fn shadow_with_level(receiver: Id, _sel: Sel, level: f64) -> Id {
    unsafe { shade(receiver, level, "shadowColor") }
}

unsafe extern "C" fn cached_device_white(_class: Id, sel: Sel) -> Id {
    static CACHE: std::sync::Mutex<[usize; 2]> = std::sync::Mutex::new([0; 2]);
    let gray221 = unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() == b"_gray221Color";
    let index = usize::from(gray221);
    let existing = CACHE.lock().unwrap_or_else(|e| e.into_inner())[index];
    if existing != 0 {
        return existing as Id;
    }
    let gray = if gray221 {
        f64::from_bits(0x3feb_bbbb_bbbb_bbbc)
    } else {
        f64::from_bits(0x3fe5_5555_5555_5555)
    };
    let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("registered color")) as Id;
    let create: unsafe extern "C" fn(Id, Sel, f64, f64) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let candidate = objc::arc::retain(unsafe {
        darwin::call_as_darwin!(create(
            class,
            objc::sel::get("colorWithDeviceWhite:alpha:"),
            gray,
            1.0
        ))
    });
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache[index] == 0 {
        cache[index] = candidate as usize;
        candidate
    } else {
        let winner = cache[index] as Id;
        drop(cache);
        objc::arc::release(candidate);
        winner
    }
}

/// `-colorWithAlphaComponent:`: the receiver's colour with its alpha replaced,
/// clamped to 0...1 as AppKit clamps it.
unsafe extern "C" fn color_with_alpha_component(receiver: Id, _sel: Sel, alpha: CGFloat) -> Id {
    // SAFETY: a colour of this crate's.
    let (r, g, b, _) = unsafe { components(receiver) };
    make(r, g, b, alpha.clamp(0.0, 1.0))
}

/// `+colorWithCGColor:`: the same components, as RGBA.
unsafe extern "C" fn color_with_cg_color(_class: Id, _sel: Sel, color: *const c_void) -> Id {
    if color.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a `CGColorRef`; this runtime's colours are RGBA, four components.
    let components = unsafe { crate::cgcontext::CGColorGetComponents(color as _) };
    if components.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: four components, as above.
    let [red, green, blue, alpha] = unsafe { *(components as *const [f64; 4]) };
    space::srgb([red, green, blue, alpha])
}

unsafe extern "C" fn color_with_rgba(
    _class: Id,
    sel: Sel,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
) -> Id {
    let name = unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes();
    if name == b"colorWithSRGBRed:green:blue:alpha:" {
        return space::srgb([red, green, blue, alpha]);
    }
    let class = if name == b"colorWithDeviceRed:green:blue:alpha:" {
        objc::class::lookup(c"NSDeviceRGBColor")
    } else {
        objc::class::lookup(c"NSCalibratedRGBColor")
    }
    .expect("registered RGB class");
    let color = unsafe { corefoundation::base::allocate::<Color>(class) };
    let color = unsafe {
        init_rgb(
            color.cast(),
            objc::sel::get("initWithRed:green:blue:alpha:"),
            red,
            green,
            blue,
            alpha,
        )
    };
    objc::arc::autorelease(color)
}

unsafe extern "C" fn init_rgb(receiver: Id, _sel: Sel, r: f64, g: f64, b: f64, a: f64) -> Id {
    if receiver.is_null() {
        return receiver;
    }
    let color = unsafe { &mut *receiver.cast::<Color>() };
    color.red = r.clamp(0.0, 1.0);
    color.green = g.clamp(0.0, 1.0);
    color.blue = b.clamp(0.0, 1.0);
    color.alpha = a.clamp(0.0, 1.0);
    receiver
}

fn native_unit(value: f64) -> f64 {
    if value < 0.0 { 0.0 } else { value.min(1.0) }
}

unsafe extern "C" fn init_white(receiver: Id, _sel: Sel, white: f64, alpha: f64) -> Id {
    if receiver.is_null() {
        return receiver;
    }
    let color = unsafe { &mut *receiver.cast::<WhiteColor>() };
    color.white = native_unit(white);
    color.alpha = native_unit(alpha);
    receiver
}

unsafe extern "C" fn color_with_white(_class: Id, sel: Sel, white: CGFloat, alpha: CGFloat) -> Id {
    let name = unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes();
    if name == b"colorWithWhite:alpha:" {
        return space::gray(white, alpha, !(0.0..=1.0).contains(&white));
    }
    let class = match name {
        b"colorWithDeviceWhite:alpha:" => objc::class::lookup(c"NSDeviceWhiteColor"),
        _ => objc::class::lookup(c"NSCalibratedWhiteColor"),
    }
    .expect("registered white color");
    let color = unsafe { corefoundation::base::allocate::<WhiteColor>(class) };
    let color = unsafe { init_white(color.cast(), sel, white, alpha) };
    objc::arc::autorelease(color)
}

unsafe extern "C" fn white_component_value(receiver: Id, _sel: Sel) -> f64 {
    unsafe { (*receiver.cast::<WhiteColor>()).white }
}

unsafe extern "C" fn white_alpha(receiver: Id, _sel: Sel) -> f64 {
    unsafe { (*receiver.cast::<WhiteColor>()).alpha }
}

unsafe extern "C" fn white_get(receiver: Id, _sel: Sel, white: *mut f64, alpha: *mut f64) {
    let color = unsafe { &*receiver.cast::<WhiteColor>() };
    if !white.is_null() {
        unsafe { white.write(color.white) };
    }
    if !alpha.is_null() {
        unsafe { alpha.write(color.alpha) };
    }
}

unsafe extern "C" fn white_component_count(_receiver: Id, _sel: Sel) -> isize {
    2
}

unsafe extern "C" fn white_get_components(receiver: Id, _sel: Sel, out: *mut f64) {
    if out.is_null() {
        return;
    }
    let color = unsafe { &*receiver.cast::<WhiteColor>() };
    unsafe { std::ptr::copy_nonoverlapping([color.white, color.alpha].as_ptr(), out, 2) };
}

unsafe extern "C" fn calibrated_white_space_name(_receiver: Id, _sel: Sel) -> Id {
    foundation::notification::name_object("NSCalibratedWhiteColorSpace") as Id
}

unsafe extern "C" fn device_white_space_name(_receiver: Id, _sel: Sel) -> Id {
    foundation::notification::name_object("NSDeviceWhiteColorSpace") as Id
}

unsafe fn named_space(selector: &'static str) -> Id {
    let class = objc::class::lookup(c"NSColorSpace").expect("registered color space");
    let get: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(get(objc::class::ptr(class) as Id, objc::sel::get(selector))) }
}

pub(crate) fn bitmap_color_space(name: Id) -> Option<(isize, Id, Option<usize>)> {
    space::bitmap_space(name)
}

pub(crate) fn profile_space(profile: &[u8]) -> Option<Id> {
    space::profile_space(profile)
}

unsafe extern "C" fn calibrated_white_space(_receiver: Id, _sel: Sel) -> Id {
    unsafe { named_space("genericGrayColorSpace") }
}

unsafe extern "C" fn device_white_space(_receiver: Id, _sel: Sel) -> Id {
    unsafe { named_space("deviceGrayColorSpace") }
}

unsafe extern "C" fn calibrated_rgb_space(_receiver: Id, _sel: Sel) -> Id {
    unsafe { named_space("genericRGBColorSpace") }
}

unsafe extern "C" fn device_rgb_space(_receiver: Id, _sel: Sel) -> Id {
    unsafe { named_space("deviceRGBColorSpace") }
}

unsafe extern "C" fn white_cg_color(receiver: Id, _sel: Sel) -> *const c_void {
    let color = unsafe { &*receiver.cast::<WhiteColor>() };
    cached_cg_color(&color.cached, || unsafe {
        let device = objc::object::class_of(receiver).is_some_and(|class| {
            objc::class::lookup(c"NSDeviceWhiteColor")
                .is_some_and(|candidate| class.chain().any(|class| std::ptr::eq(class, candidate)))
        });
        let space = named_space(if device {
            "deviceGrayColorSpace"
        } else {
            "genericGrayColorSpace"
        });
        let get: unsafe extern "C" fn(Id, Sel) -> *const c_void =
            std::mem::transmute(objc::msg::entry());
        let cg_space = darwin::call_as_darwin!(get(space, objc::sel::get("CGColorSpace")));
        crate::cgcontext::CGColorCreate(cg_space.cast(), [color.white, color.alpha].as_ptr())
    })
}

unsafe extern "C" fn white_with_alpha(receiver: Id, _sel: Sel, alpha: f64) -> Id {
    let color = unsafe { &*receiver.cast::<WhiteColor>() };
    let alpha = native_unit(alpha);
    if alpha == color.alpha {
        return receiver;
    }
    let device = unsafe { objc::object::class_of(receiver) }.is_some_and(|class| {
        objc::class::lookup(c"NSDeviceWhiteColor")
            .is_some_and(|candidate| class.chain().any(|class| std::ptr::eq(class, candidate)))
    });
    let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("registered color")) as Id;
    unsafe {
        color_with_white(
            class,
            objc::sel::get(if device {
                "colorWithDeviceWhite:alpha:"
            } else {
                "colorWithCalibratedWhite:alpha:"
            }),
            color.white,
            alpha,
        )
    }
}

unsafe extern "C" fn white_dealloc(receiver: Id, _sel: Sel) {
    let color = unsafe { &*receiver.cast::<WhiteColor>() };
    unsafe { crate::cgcontext::CGColorRelease(color.cached.load(Ordering::Acquire)) };
    objc::arc::finalize(receiver);
}

pub(crate) unsafe extern "C" fn shared_rgb_space(receiver: Id, sel: Sel) -> Id {
    unsafe { space::default_rgb_space(receiver, sel) }
}

unsafe extern "C" fn component(receiver: Id, sel: Sel) -> CGFloat {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"redComponent" => red,
        b"greenComponent" => green,
        b"blueComponent" => blue,
        _ => alpha,
    }
}

/// `NSColorTypeComponentBased`.
const NS_COLOR_TYPE_COMPONENT_BASED: isize = 0;

/// Component colors are type0; catalog subclasses override this.
unsafe extern "C" fn color_type(_receiver: Id, _sel: Sel) -> isize {
    NS_COLOR_TYPE_COMPONENT_BASED
}

/// The calibrated RGB concrete class uses this deprecated space name.
unsafe extern "C" fn color_space_name(_receiver: Id, _sel: Sel) -> Id {
    // The same interned object the `_NSCalibratedRGBColorSpace` global holds, so a
    // caller comparing the two with `==` - which is what a space-name check is
    // written as - finds them identical as well as equal.
    foundation::notification::name_object("NSCalibratedRGBColorSpace") as Id
}

/// Accept the RGB profile aliases currently provided by the color-space owner.
// FIXME (ACCURACY): real RGB profile conversion and non-RGB conversions remain unsupported.
unsafe extern "C" fn color_using_color_space_name(receiver: Id, _sel: Sel, name: Id) -> Id {
    let name = unsafe { foundation::string::bytes(name) };
    // A null or empty name means "the most appropriate space", which is this one.
    if name.is_empty() {
        return receiver;
    }
    const RGB: [&str; 4] = [
        "NSCalibratedRGBColorSpace",
        "NSDeviceRGBColorSpace",
        "NSCustomColorSpace",
        "kCGColorSpaceSRGB",
    ];
    match RGB.iter().any(|space| space.as_bytes() == name.as_slice()) {
        true => receiver,
        false => std::ptr::null_mut(),
    }
}

/// Preserve native same-space identity and reject conversions this runtime
/// cannot perform without silently relabeling components.
unsafe extern "C" fn color_using_color_space(receiver: Id, _sel: Sel, space: Id) -> Id {
    if space.is_null() {
        return std::ptr::null_mut();
    }
    let get: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let current = unsafe { darwin::call_as_darwin!(get(receiver, objc::sel::get("colorSpace"))) };
    if current == space {
        return receiver;
    }
    let actual = unsafe { objc::object::class_of(receiver) };
    let white = if actual.is_some_and(|class| {
        objc::class::lookup(c"NSCalibratedWhiteColor")
            .is_some_and(|base| class.chain().any(|candidate| std::ptr::eq(candidate, base)))
    }) {
        let color = unsafe { &*receiver.cast::<WhiteColor>() };
        Some((color.white, color.alpha))
    } else if actual.is_some_and(|class| {
        objc::class::lookup(c"NSColorSpaceColor")
            .is_some_and(|base| class.chain().any(|candidate| std::ptr::eq(candidate, base)))
    }) {
        unsafe { space::gray_components(receiver) }
    } else if actual.is_some_and(|class| {
        objc::class::lookup(c"NSCalibratedRGBColor")
            .is_some_and(|base| class.chain().any(|candidate| std::ptr::eq(candidate, base)))
    }) {
        let color = unsafe { &*receiver.cast::<Color>() };
        (color.red == color.green && color.green == color.blue).then_some((color.red, color.alpha))
    } else {
        None
    };
    let Some((white, alpha)) =
        white.filter(|(white, alpha)| (0.0..=1.0).contains(white) && (0.0..=1.0).contains(alpha))
    else {
        return std::ptr::null_mut();
    };
    match space::model(space) {
        Some(0) => space::with_components(space, &[white, alpha]),
        Some(1) => space::with_components(space, &[white, white, white, alpha]),
        _ => std::ptr::null_mut(),
    }
}

/// Component colors have no catalog name; catalog subclasses own these properties.
unsafe extern "C" fn name_component(_receiver: Id, _sel: Sel) -> Id {
    std::ptr::null_mut()
}

/// `-numberOfComponents`, which is four: red, green, blue and alpha.
unsafe extern "C" fn number_of_components(_receiver: Id, _sel: Sel) -> isize {
    4
}

/// `-getComponents:`: as many values as [`number_of_components`] says, in the
/// order of the receiver's space - red, green, blue, alpha.
///
/// # Safety
///
/// `out` is null or has room for four `CGFloat`s.
unsafe extern "C" fn get_component_array(receiver: Id, _sel: Sel, out: *mut CGFloat) {
    if out.is_null() {
        return;
    }
    let (r, g, b, a) = unsafe { components(receiver) };
    unsafe { std::ptr::copy_nonoverlapping([r, g, b, a].as_ptr(), out, 4) };
}

/// `-whiteComponent`, the brightness of a grey colour.
///
/// The Rec. 601 luma of the three components, which is what AppKit answers for a
/// colour that is not already grey - and for one that is, the three are equal and
/// any weighting gives the same number back.
unsafe extern "C" fn white_component(receiver: Id, _sel: Sel) -> CGFloat {
    let (r, g, b, _) = unsafe { components(receiver) };
    0.299 * r + 0.587 * g + 0.114 * b
}

/// `-getWhite:alpha:`
///
/// # Safety
///
/// Each out-parameter is null or writable for one `CGFloat`.
unsafe extern "C" fn get_white(receiver: Id, sel: Sel, white: *mut CGFloat, alpha: *mut CGFloat) {
    let (_, _, _, a) = unsafe { components(receiver) };
    unsafe {
        if !white.is_null() {
            *white = white_component(receiver, sel);
        }
        if !alpha.is_null() {
            *alpha = a;
        }
    }
}

unsafe extern "C" fn get_components(
    receiver: Id,
    _sel: Sel,
    red: *mut CGFloat,
    green: *mut CGFloat,
    blue: *mut CGFloat,
    alpha: *mut CGFloat,
) {
    // SAFETY: a colour of this crate's.
    let c = unsafe { &*(receiver as *const Color) };
    // SAFETY: four out-parameters, each null or writable, as the method's
    // contract says.
    unsafe {
        for (slot, value) in [
            (red, c.red),
            (green, c.green),
            (blue, c.blue),
            (alpha, c.alpha),
        ] {
            if !slot.is_null() {
                *slot = value;
            }
        }
    }
}

/// `-CGColor`: the same components as a `CGColorRef`, autoreleased, which is
/// as long as a caller that does not retain it may keep it.
unsafe extern "C" fn cg_color(receiver: Id, _sel: Sel) -> *const c_void {
    let color = unsafe { &*(receiver as *const Color) };
    cached_cg_color(&color.cached, || unsafe {
        crate::cgcontext::CGColorCreateGenericRGB(color.red, color.green, color.blue, color.alpha)
    })
}

pub(super) fn cached_cg_color(
    cache: &AtomicPtr<c_void>,
    create: impl FnOnce() -> *const c_void,
) -> *const c_void {
    let existing = cache.load(Ordering::Acquire);
    if !existing.is_null() {
        return existing;
    }
    let color = create();
    if color.is_null() {
        return color;
    }
    match cache.compare_exchange(
        std::ptr::null_mut(),
        color.cast_mut(),
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => color,
        Err(winner) => {
            unsafe { crate::cgcontext::CGColorRelease(color) };
            winner
        }
    }
}

unsafe extern "C" fn rgb_dealloc(receiver: Id, _sel: Sel) {
    let color = unsafe { &*(receiver as *const Color) };
    unsafe {
        crate::cgcontext::CGColorRelease(color.cached.load(Ordering::Acquire));
    }
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn copy_color(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    objc::arc::retain(receiver)
}

unsafe extern "C" fn device_space_name(_receiver: Id, _sel: Sel) -> Id {
    foundation::notification::name_object("NSDeviceRGBColorSpace") as Id
}

thread_local! {
    static FILL: Cell<[f64; 4]> = const { Cell::new([0.0, 0.0, 0.0, 1.0]) };
    static STROKE: Cell<[f64; 4]> = const { Cell::new([0.0, 0.0, 0.0, 1.0]) };
}

/// The current fill and stroke colours, as straight RGBA.
pub(crate) fn current() -> ([f64; 4], [f64; 4]) {
    (FILL.with(Cell::get), STROKE.with(Cell::get))
}

/// Put back colours [`current`] answered, as restoring a graphics state does.
pub(crate) fn restore(fill: [f64; 4], stroke: [f64; 4]) {
    FILL.with(|cell| cell.set(fill));
    STROKE.with(|cell| cell.set(stroke));
}

unsafe extern "C" fn set_fill(receiver: Id, _sel: Sel) {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    FILL.with(|fill| fill.set([red, green, blue, alpha]));
    if let Some((context, _)) = crate::backing::current_port() {
        unsafe {
            crate::cgcontext::CGContextSetRGBFillColor(context, red, green, blue, alpha);
        }
    }
}

unsafe extern "C" fn set_stroke(receiver: Id, _sel: Sel) {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    STROKE.with(|stroke| stroke.set([red, green, blue, alpha]));
    if let Some((context, _)) = crate::backing::current_port() {
        unsafe {
            crate::cgcontext::CGContextSetRGBStrokeColor(context, red, green, blue, alpha);
        }
    }
}

unsafe extern "C" fn set_both(receiver: Id, sel: Sel) {
    unsafe {
        set_fill(receiver, sel);
        set_stroke(receiver, sel);
    }
}

#[allow(non_snake_case)]
pub extern "C" fn NSRectFill(rect: NSRect) {
    if crate::bezier::fill_rect_through_state(rect, FILL.with(Cell::get)) {
        return;
    }
    let [red, green, blue, alpha] = FILL.with(Cell::get);
    let channel = |value: f64| (value.clamp(0.0, 1.0) * alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let pixel = [
        channel(blue),
        channel(green),
        channel(red),
        (alpha.clamp(0.0, 1.0) * 255.0) as u8,
    ];
    crate::backing::draw_image(
        &pixel,
        1,
        1,
        NSSize {
            width: 1.0,
            height: 1.0,
        },
        rect,
        NSRect {
            origin: NSPoint { x: 0.0, y: 0.0 },
            size: NSSize {
                width: 1.0,
                height: 1.0,
            },
        },
        1,
        1.0,
        true,
    );
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSColor").expect("declared before its methods");
    let meta = class.metaclass();
    for (name, ..) in NAMED {
        meta.replace_method(objc::sel::get(name), named as *const c_void, c"@16@0:8");
    }
    class_methods!(class, {
        "currentControlTint" => current_control_tint, c"Q16@0:8";
        "lightGrayDeviceColor" => cached_device_white, c"@16@0:8";
        "_gray221Color" => cached_device_white, c"@16@0:8";
        "colorNamed:" => color_named, c"@24@0:8@16";
        "colorNamed:bundle:" => color_named_bundle, c"@32@0:8@16@24";
        "controlAlternatingRowBackgroundColors" => alternating_row_colors, c"@16@0:8";
        "alternatingContentBackgroundColors" => alternating_row_colors, c"@16@0:8";
        "colorWithCalibratedRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithDeviceRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithSRGBRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithCGColor:" => color_with_cg_color, c"@24@0:8^{CGColor=}16";
        "colorWithCalibratedWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
        "colorWithDeviceWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
        "colorWithWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
    });
    methods!(class, {
        "highlightWithLevel:" => highlight_with_level, c"@24@0:8d16";
        "shadowWithLevel:" => shadow_with_level, c"@24@0:8d16";
        "blendedColorWithFraction:ofColor:" => blended, c"@32@0:8d16@24";
        "colorWithAlphaComponent:" => color_with_alpha_component, c"@24@0:8d16";
        "setFill" => set_fill, c"v16@0:8";
        "setStroke" => set_stroke, c"v16@0:8";
        "set" => set_both, c"v16@0:8";
        "redComponent" => component, c"d16@0:8";
        "greenComponent" => component, c"d16@0:8";
        "blueComponent" => component, c"d16@0:8";
        "alphaComponent" => component, c"d16@0:8";
        "whiteComponent" => white_component, c"d16@0:8";
        "getWhite:alpha:" => get_white, c"v32@0:8^d16^d24";
        "numberOfComponents" => number_of_components, c"q16@0:8";
        "getComponents:" => get_component_array, c"v24@0:8^d16";
        "colorSpaceName" => color_space_name, c"@16@0:8";
        "type" => color_type, c"q16@0:8";
        "colorUsingColorSpaceName:" => color_using_color_space_name, c"@24@0:8@16";
        "colorUsingColorSpaceName:device:" => color_using_color_space_name, c"@32@0:8@16@24";
        "colorUsingColorSpace:" => color_using_color_space, c"@24@0:8@16";
        "catalogNameComponent" => name_component, c"@16@0:8";
        "colorNameComponent" => name_component, c"@16@0:8";
        "localizedCatalogNameComponent" => name_component, c"@16@0:8";
        "localizedColorNameComponent" => name_component, c"@16@0:8";
        "copyWithZone:" => copy_color, c"@24@0:8^v16";
    });
    let rgb = objc::class::lookup(c"NSCalibratedRGBColor").expect("registered RGB class");
    methods!(rgb, {
        "initWithRed:green:blue:alpha:" => init_rgb, c"@48@0:8d16d24d32d40";
        "getRed:green:blue:alpha:" => get_components, c"v48@0:8^d16^d24^d32^d40";
        "CGColor" => cg_color, c"^{CGColor=}16@0:8";
        "dealloc" => rgb_dealloc, c"v16@0:8";
        "colorSpace" => calibrated_rgb_space, c"@16@0:8";
    });
    let device = objc::class::lookup(c"NSDeviceRGBColor").expect("registered device class");
    methods!(device, {
        "colorSpaceName" => device_space_name, c"@16@0:8";
        "colorSpace" => device_rgb_space, c"@16@0:8";
    });
    let white = objc::class::lookup(c"NSCalibratedWhiteColor").expect("registered white class");
    methods!(white, {
        "initWithWhite:alpha:" => init_white, c"@32@0:8d16d24";
        "whiteComponent" => white_component_value, c"d16@0:8";
        "alphaComponent" => white_alpha, c"d16@0:8";
        "getWhite:alpha:" => white_get, c"v32@0:8^d16^d24";
        "numberOfComponents" => white_component_count, c"q16@0:8";
        "getComponents:" => white_get_components, c"v24@0:8^d16";
        "colorSpaceName" => calibrated_white_space_name, c"@16@0:8";
        "colorSpace" => calibrated_white_space, c"@16@0:8";
        "CGColor" => white_cg_color, c"^{CGColor=}16@0:8";
        "colorWithAlphaComponent:" => white_with_alpha, c"@24@0:8d16";
        "dealloc" => white_dealloc, c"v16@0:8";
    });
    let device_white =
        objc::class::lookup(c"NSDeviceWhiteColor").expect("registered device white class");
    methods!(device_white, {
        "colorSpaceName" => device_white_space_name, c"@16@0:8";
        "colorSpace" => device_white_space, c"@16@0:8";
        "colorWithAlphaComponent:" => white_with_alpha, c"@24@0:8d16";
    });
    space::install();
    catalog::install();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blending_preserves_identity_and_uses_the_unordered_arithmetic_path() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let left = make(0.2, 0.4, 0.6, 0.5);
        let right = make(1.0, 1.0, 1.0, 1.0);
        let selector = objc::sel::get("blendedColorWithFraction:ofColor:");
        assert_eq!(unsafe { blended(left, selector, f64::NAN, left) }, left);
        assert_eq!(unsafe { blended(left, selector, 0.0, right) }, left);
        assert_eq!(unsafe { blended(left, selector, 1.0, right) }, right);
        let result = unsafe { blended(left, selector, f64::NAN, right) };
        let (r, g, b, a) = unsafe { components(result) };
        assert!([r, g, b, a].into_iter().all(f64::is_nan));
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn calibrated_initializer_preserves_native_nan_payloads_and_signed_zero() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").unwrap()) as Id;
        let selector = objc::sel::get("colorWithCalibratedRed:green:blue:alpha:");
        let cases = [
            (0x8000_0000_0000_0000u64, 0x8000_0000_0000_0000u64),
            (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
            (0xfff8_0000_0000_4321, 0xfff8_0000_0000_4321),
            (0x7ff0_0000_0000_0001, 0x7ff0_0000_0000_0001),
            (0x7ff0_0000_0000_0000, 0x3ff0_0000_0000_0000),
            (0xfff0_0000_0000_0000, 0),
            (0xbff0_0000_0000_0000, 0),
            (1, 1),
        ];
        for (input, expected) in cases {
            let value = f64::from_bits(input);
            let object = unsafe { color_with_rgba(class, selector, value, value, value, value) };
            let (r, g, b, a) = unsafe { components(object) };
            for component in [r, g, b, a] {
                assert_eq!(component.to_bits(), expected);
            }
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn white_factories_keep_native_classes_spaces_components_and_clamping() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").unwrap()) as Id;
        let send0: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let integer: unsafe extern "C" fn(Id, Sel) -> isize =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let string: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };

        for (selector, expected_class, expected_space, model) in [
            (
                "colorWithCalibratedWhite:alpha:",
                "NSCalibratedWhiteColor",
                "NSCalibratedWhiteColorSpace",
                0,
            ),
            (
                "colorWithDeviceWhite:alpha:",
                "NSDeviceWhiteColor",
                "NSDeviceWhiteColorSpace",
                0,
            ),
            (
                "colorWithWhite:alpha:",
                "NSColorSpaceColor",
                "NSCustomColorSpace",
                0,
            ),
        ] {
            let color = unsafe { color_with_white(class, objc::sel::get(selector), 0.25, 0.75) };
            assert_eq!(
                unsafe { objc::object::class_of(color) }.unwrap().name_str(),
                expected_class
            );
            assert_eq!(unsafe { components(color) }, (0.25, 0.25, 0.25, 0.75));
            assert_eq!(
                unsafe { integer(color, objc::sel::get("numberOfComponents")) },
                2
            );
            let name = unsafe { string(color, objc::sel::get("colorSpaceName")) };
            assert_eq!(
                unsafe { foundation::string::bytes(name) },
                expected_space.as_bytes()
            );
            let space = unsafe { send0(color, objc::sel::get("colorSpace")) };
            assert_eq!(
                unsafe { integer(space, objc::sel::get("numberOfColorComponents")) },
                1
            );
            assert_eq!(
                unsafe { integer(space, objc::sel::get("colorSpaceModel")) },
                model
            );
        }

        for (input, expected) in [
            (-1.0f64, 0.0f64.to_bits()),
            (2.0, 1.0f64.to_bits()),
            (f64::NAN, 1.0f64.to_bits()),
            (-0.0, (-0.0f64).to_bits()),
        ] {
            let color = unsafe {
                color_with_white(
                    class,
                    objc::sel::get("colorWithCalibratedWhite:alpha:"),
                    input,
                    input,
                )
            };
            let white = unsafe { &*color.cast::<WhiteColor>() };
            assert_eq!(white.white.to_bits(), expected);
            assert_eq!(white.alpha.to_bits(), expected);
        }

        let extended =
            unsafe { color_with_white(class, objc::sel::get("colorWithWhite:alpha:"), 1.25, -0.5) };
        assert_eq!(unsafe { components(extended) }, (1.25, 1.25, 1.25, -0.5));
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn white_alpha_replacement_and_cgcolor_preserve_gray_storage() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").unwrap()) as Id;
        for selector in [
            "colorWithCalibratedWhite:alpha:",
            "colorWithDeviceWhite:alpha:",
        ] {
            let color = unsafe { color_with_white(class, objc::sel::get(selector), 0.4, 0.6) };
            assert_eq!(
                unsafe { white_with_alpha(color, std::ptr::null(), 0.6) },
                color
            );
            let replaced = unsafe { white_with_alpha(color, std::ptr::null(), 0.2) };
            assert_eq!(
                unsafe { objc::object::class_of(replaced) }
                    .unwrap()
                    .name_str(),
                unsafe { objc::object::class_of(color) }.unwrap().name_str()
            );
            assert_eq!(unsafe { components(replaced) }, (0.4, 0.4, 0.4, 0.2));
            let first = unsafe { white_cg_color(color, std::ptr::null()) };
            let second = unsafe { white_cg_color(color, std::ptr::null()) };
            assert_eq!(first, second);
            let values = unsafe { crate::cgcontext::CGColorGetComponents(first as _) };
            assert_eq!(
                unsafe { *(values as *const [f64; 4]) },
                [0.4, 0.4, 0.4, 0.6]
            );
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn basic_achromatic_singletons_are_cached_gray_space_colors() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        for (name, expected) in [
            ("clearColor", (0.0, 0.0, 0.0, 0.0)),
            ("blackColor", (0.0, 0.0, 0.0, 1.0)),
            ("whiteColor", (1.0, 1.0, 1.0, 1.0)),
            ("grayColor", (0.5, 0.5, 0.5, 1.0)),
        ] {
            let first = unsafe { named(std::ptr::null_mut(), objc::sel::get(name)) };
            let second = unsafe { named(std::ptr::null_mut(), objc::sel::get(name)) };
            assert_eq!(first, second);
            assert_eq!(
                unsafe { objc::object::class_of(first) }.unwrap().name_str(),
                "NSCachedColorSpaceColor"
            );
            assert_eq!(unsafe { components(first) }, expected);
        }
    }

    #[test]
    fn color_space_conversion_preserves_exact_identity_and_rejects_other_spaces() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").unwrap()) as Id;
        let calibrated = unsafe {
            color_with_rgba(
                class,
                objc::sel::get("colorWithCalibratedRed:green:blue:alpha:"),
                0.2,
                0.3,
                0.4,
                0.5,
            )
        };
        let device = unsafe {
            color_with_rgba(
                class,
                objc::sel::get("colorWithDeviceRed:green:blue:alpha:"),
                0.2,
                0.3,
                0.4,
                0.5,
            )
        };
        let device_white = unsafe {
            color_with_white(
                class,
                objc::sel::get("colorWithDeviceWhite:alpha:"),
                0.4,
                0.5,
            )
        };
        let gray = space::gray(0.4, 0.5, false);
        let get: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let convert: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let spaces = [calibrated, device, gray].map(|color| unsafe {
            darwin::call_as_darwin!(get(color, objc::sel::get("colorSpace")))
        });
        assert!(spaces[0] != spaces[1] && spaces[1] != spaces[2] && spaces[0] != spaces[2]);
        for (color, own) in [calibrated, device, gray].into_iter().zip(spaces) {
            assert_eq!(
                unsafe {
                    darwin::call_as_darwin!(convert(
                        color,
                        objc::sel::get("colorUsingColorSpace:"),
                        own
                    ))
                },
                color
            );
            assert!(
                unsafe {
                    darwin::call_as_darwin!(convert(
                        color,
                        objc::sel::get("colorUsingColorSpace:"),
                        std::ptr::null_mut()
                    ))
                }
                .is_null()
            );
        }
        assert!(
            unsafe {
                darwin::call_as_darwin!(convert(
                    calibrated,
                    objc::sel::get("colorUsingColorSpace:"),
                    spaces[1]
                ))
            }
            .is_null()
        );
        for gray_color in [device_white, gray] {
            let converted = unsafe {
                darwin::call_as_darwin!(convert(
                    gray_color,
                    objc::sel::get("colorUsingColorSpace:"),
                    spaces[0]
                ))
            };
            assert!(!converted.is_null());
            assert_eq!(unsafe { components(converted) }, unsafe {
                components(gray_color)
            });
        }
        objc::arc::pool_pop(pool);
    }

    /// Every named colour answers, and answers with its own components - which
    /// is the claim one shared implementation has to earn.
    #[test]
    fn each_named_colour_is_its_own() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        for (name, r, g, b, a) in NAMED {
            // SAFETY: `+namedColor` is `id (Class, SEL)`.
            let color = unsafe { named(class, objc::sel::get(name)) };
            assert!(!color.is_null(), "{name}");
            // SAFETY: a colour this crate just made.
            assert_eq!(unsafe { components(color) }, (*r, *g, *b, *a), "{name}");
        }
    }

    /// A named colour is the *same object* every time and is not autoreleased.
    ///
    /// The case this protects: a caller that puts one in a `static` during a module
    /// initializer and reads it back after the pool has drained. An autoreleased
    /// colour there is freed, and the read is a message to freed memory.
    #[test]
    fn a_named_colour_is_one_kept_object() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        let sel = objc::sel::get("controlTextColor");
        // SAFETY: `+namedColor` is `id (Class, SEL)`.
        let (first, second) = unsafe { (named(class, sel), named(class, sel)) };
        assert_eq!(first, second, "a named colour is a singleton");
        // Drain a pool around a read: an autoreleased colour would not survive it.
        let pool = objc::arc::pool_push();
        // SAFETY: the colour just obtained.
        let before = unsafe { components(first) };
        objc::arc::pool_pop(pool);
        // SAFETY: still live, because nothing autoreleased it.
        assert_eq!(unsafe { components(first) }, before);
        assert_eq!(before, (0.0, 0.0, 0.0, 216.0 / 255.0));
    }

    #[test]
    fn color_with_alpha_component_replaces_only_alpha() {
        crate::bootstrap();
        let color = make(0.25, 0.5, 0.75, 1.0);
        // SAFETY: `-colorWithAlphaComponent:` is `id (id, SEL, CGFloat)`.
        let (half, over) = unsafe {
            let sel = objc::sel::get("colorWithAlphaComponent:");
            (
                color_with_alpha_component(color, sel, 0.5),
                color_with_alpha_component(color, sel, 2.0),
            )
        };
        // SAFETY: colours this crate just made.
        unsafe {
            assert_eq!(components(half), (0.25, 0.5, 0.75, 0.5));
            assert_eq!(components(over), (0.25, 0.5, 0.75, 1.0));
            assert_eq!(components(color), (0.25, 0.5, 0.75, 1.0));
        }
    }

    /// `+alternatingContentBackgroundColors` is the same kept pair as the older
    /// `+controlAlternatingRowBackgroundColors`, so a caller using either gets
    /// matching row shades.
    #[test]
    fn alternating_content_colours_match_the_row_colours() {
        crate::bootstrap();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        // SAFETY: both are `id (Class, SEL)` messages to a class this crate
        // installed.
        let (old, new) = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            (
                f(
                    class,
                    objc::sel::get("controlAlternatingRowBackgroundColors"),
                ),
                f(class, objc::sel::get("alternatingContentBackgroundColors")),
            )
        };
        assert!(!new.is_null());
        assert_eq!(old, new);
    }

    /// A highlight blends all four components toward the system highlight color.
    #[test]
    fn highlight_with_level_blends_toward_white() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let color = make(0.2, 0.4, 0.0, 0.5);
        // SAFETY: `-highlightWithLevel:` is `id (id, SEL, double)`.
        let f: unsafe extern "C" fn(Id, Sel, f64) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let sel = objc::sel::get("highlightWithLevel:");
        // SAFETY: colours this crate just made.
        let (r, g, b, a) = unsafe { components(f(color, sel, 0.5)) };
        assert!((r - 0.6).abs() < 1e-9 && (g - 0.7).abs() < 1e-9 && (b - 0.5).abs() < 1e-9);
        assert_eq!(a, 0.75);
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 7.0)) },
            (1.0, 1.0, 1.0, 1.0)
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 0.0)) },
            (0.2, 0.4, 0.0, 0.5)
        );
    }

    #[test]
    fn recovered_physical_palette_bytes_are_exact_in_both_appearances() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        for (name, expected) in [
            ("controlColor", (1.0, 1.0, 1.0, 1.0)),
            ("disabledControlTextColor", (0.0, 0.0, 0.0, 63.0 / 255.0)),
            (
                "keyboardFocusIndicatorColor",
                (59.0 / 255.0, 153.0 / 255.0, 252.0 / 255.0, 1.0),
            ),
            (
                "underPageBackgroundColor",
                (150.0 / 255.0, 150.0 / 255.0, 150.0 / 255.0, 229.0 / 255.0),
            ),
            (
                "systemGrayColor",
                (142.0 / 255.0, 142.0 / 255.0, 147.0 / 255.0, 1.0),
            ),
        ] {
            assert_eq!(named_components(name), Some(expected), "{name}");
        }

        let class = objc::class::lookup(c"NSAppearance").expect("appearance");
        let named: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let dark_name = foundation::notification::name_object(crate::appearance::DARK_AQUA) as Id;
        let dark = unsafe {
            named(
                objc::class::ptr(class) as Id,
                objc::sel::get("appearanceNamed:"),
                dark_name,
            )
        };
        crate::appearance::with_current(dark, || {
            for (name, expected) in [
                ("controlColor", (1.0, 1.0, 1.0, 63.0 / 255.0)),
                ("headerColor", (1.0, 1.0, 1.0, 1.0)),
                ("gridColor", (26.0 / 255.0, 26.0 / 255.0, 26.0 / 255.0, 1.0)),
                (
                    "keyboardFocusIndicatorColor",
                    (37.0 / 255.0, 173.0 / 255.0, 1.0, 127.0 / 255.0),
                ),
                ("systemBlueColor", (10.0 / 255.0, 132.0 / 255.0, 1.0, 1.0)),
            ] {
                assert_eq!(named_components(name), Some(expected), "{name}");
            }
        });
    }

    /// And something that is not a colour reads as opaque black rather than as
    /// whatever its second word happens to be.
    #[test]
    fn a_non_colour_reads_as_black() {
        crate::bootstrap();
        let string = foundation::string::from_str("not a colour");
        // SAFETY: a live object.
        assert_eq!(unsafe { components(string) }, (0.0, 0.0, 0.0, 1.0));
        // SAFETY: null is allowed.
        assert_eq!(
            unsafe { components(std::ptr::null_mut()) },
            (0.0, 0.0, 0.0, 1.0)
        );
    }

    fn pixel_after_rect_operation(
        destination: [u8; 4],
        source: [f64; 4],
        operation: usize,
    ) -> [u8; 4] {
        crate::bootstrap();
        let mut pixel = destination;
        // SAFETY: one writable premultiplied RGBA pixel for a 1x1 context.
        unsafe {
            let context = crate::cgcontext::CGBitmapContextCreate(
                pixel.as_mut_ptr().cast(),
                1,
                1,
                8,
                4,
                std::ptr::null(),
                1,
            );
            FILL.with(|fill| fill.set(source));
            fill_rect_in_context(
                context,
                NSRect {
                    origin: NSPoint::default(),
                    size: NSSize {
                        width: 1.0,
                        height: 1.0,
                    },
                },
                operation,
            );
            crate::cgcontext::CGContextRelease(context);
        }
        pixel
    }

    #[test]
    fn rect_fill_operation_uses_porter_duff_and_modern_blends() {
        assert_eq!(
            pixel_after_rect_operation([0, 0, 255, 255], [1.0, 0.0, 0.0, 0.5], 1),
            [128, 0, 0, 128]
        );
        assert_eq!(
            pixel_after_rect_operation([0, 0, 255, 255], [1.0, 0.0, 0.0, 0.5], 2),
            [128, 0, 127, 255]
        );
        assert_eq!(
            pixel_after_rect_operation([0, 255, 255, 255], [1.0, 1.0, 0.0, 1.0], 14),
            [0, 255, 0, 255]
        );
    }

    #[test]
    fn rect_fill_operation_restores_the_previous_composite_state() {
        crate::bootstrap();
        let mut pixel = [255u8; 4];
        let rect = NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: 1.0,
                height: 1.0,
            },
        };
        // SAFETY: one writable premultiplied RGBA pixel for a 1x1 context.
        unsafe {
            let context = crate::cgcontext::CGBitmapContextCreate(
                pixel.as_mut_ptr().cast(),
                1,
                1,
                8,
                4,
                std::ptr::null(),
                1,
            );
            crate::cgcontext::CGContextSetBlendMode(context, 16);
            FILL.with(|fill| fill.set([1.0, 0.0, 0.0, 1.0]));
            fill_rect_in_context(context, rect, 1);
            crate::cgcontext::CGContextFillRect(context, rect);
            crate::cgcontext::CGContextRelease(context);
        }
        assert_eq!(pixel, [0; 4]);
    }

    #[test]
    fn set_fill_updates_the_current_graphics_port() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let mut pixel = [0u8; 4];
        // SAFETY: one writable premultiplied RGBA pixel and registered
        // NSGraphicsContext class methods with the signatures below.
        unsafe {
            let context = crate::cgcontext::CGBitmapContextCreate(
                pixel.as_mut_ptr().cast(),
                1,
                1,
                8,
                4,
                std::ptr::null(),
                1,
            );
            let class = objc::class::lookup(c"NSGraphicsContext").expect("NSGraphicsContext");
            let class = objc::class::ptr(class).cast();
            let wrap: unsafe extern "C" fn(Id, Sel, *const c_void, u8) -> Id =
                std::mem::transmute(objc::msg::entry());
            let graphics = wrap(
                class,
                objc::sel::get("graphicsContextWithGraphicsPort:flipped:"),
                context,
                0,
            );
            let set_current: unsafe extern "C" fn(Id, Sel, Id) =
                std::mem::transmute(objc::msg::entry());
            set_current(class, objc::sel::get("setCurrentContext:"), graphics);

            let red = make(1.0, 0.0, 0.0, 1.0);
            set_fill(red, objc::sel::get("setFill"));
            crate::cgcontext::CGContextFillRect(
                context,
                NSRect {
                    origin: NSPoint::default(),
                    size: NSSize {
                        width: 1.0,
                        height: 1.0,
                    },
                },
            );
            set_current(
                class,
                objc::sel::get("setCurrentContext:"),
                std::ptr::null_mut(),
            );
            crate::cgcontext::CGContextRelease(context);
        }
        objc::arc::pool_pop(pool);
        assert_eq!(pixel, [255, 0, 0, 255]);
    }
}

/// `void NSFrameRect(NSRect)`: a one-point border inside `rect`, in the fill
/// colour.
#[allow(non_snake_case)]
pub extern "C" fn NSFrameRect(rect: NSRect) {
    NSFrameRectWithWidth(rect, 1.0);
}

/// `void NSFrameRectWithWidth(NSRect, CGFloat)`.
#[allow(non_snake_case)]
pub extern "C" fn NSFrameRectWithWidth(rect: NSRect, width: f64) {
    let (x, y) = (rect.origin.x, rect.origin.y);
    let (w, h) = (rect.size.width, rect.size.height);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let edge = |x, y, width, height| NSRect {
        origin: NSPoint { x, y },
        size: NSSize { width, height },
    };
    let inner = (h - 2.0 * width).max(0.0);
    NSRectFill(edge(x, y, w, width.min(h)));
    NSRectFill(edge(x, y + h - width.min(h), w, width.min(h)));
    NSRectFill(edge(x, y + width, width.min(w), inner));
    NSRectFill(edge(x + w - width.min(w), y + width, width.min(w), inner));
}

/// `void NSEraseRect(NSRect)`: white, whatever the fill colour is.
#[allow(non_snake_case)]
pub extern "C" fn NSEraseRect(rect: NSRect) {
    let saved = FILL.with(Cell::get);
    FILL.with(|fill| fill.set([1.0, 1.0, 1.0, 1.0]));
    NSRectFill(rect);
    FILL.with(|fill| fill.set(saved));
}

/// `void NSRectClip(NSRect)`.
#[allow(non_snake_case)]
pub extern "C" fn NSRectClip(rect: NSRect) {
    crate::bezier::clip_rect(rect);
}

fn fill_rect_in_context(context: corefoundation::base::CFTypeRef, rect: NSRect, operation: usize) {
    let [red, green, blue, alpha] = FILL.with(Cell::get);
    // AppKit's colour is kept beside the Quartz state here, so carry both the
    // colour and operation across while leaving the caller's state unchanged.
    unsafe {
        crate::cgcontext::CGContextSaveGState(context);
        crate::cgcontext::CGContextSetCompositeOperation(context, operation as i32);
        crate::cgcontext::CGContextSetRGBFillColor(context, red, green, blue, alpha);
        crate::cgcontext::CGContextFillRect(context, rect);
        crate::cgcontext::CGContextRestoreGState(context);
    }
}

/// `void NSRectFillUsingOperation(NSRect, NSCompositingOperation)`.
#[allow(non_snake_case)]
pub extern "C" fn NSRectFillUsingOperation(rect: NSRect, operation: usize) {
    if rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        return;
    }
    if operation >= 29 {
        objc::fail!("{operation} is not a valid NSCompositingOperation");
    }
    let Some((context, _)) = crate::backing::current_port() else {
        return NSRectFill(rect);
    };
    fill_rect_in_context(context, rect, operation);
}
