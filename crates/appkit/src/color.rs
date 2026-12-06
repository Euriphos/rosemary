use std::cell::Cell;
use std::ffi::c_void;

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
}

pub const INSTANCE_SIZE: usize = size_of::<Color>();

/// The components of `color`, or opaque black for anything that is not one.
///
/// # Safety
///
/// `color` must be null or an object this runtime allocated.
pub unsafe fn components(color: Id) -> (f64, f64, f64, f64) {
    let is_color = unsafe { objc::object::class_of(color) }.is_some_and(|c| {
        objc::class::lookup(c"NSColor").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    });
    if !is_color {
        return (0.0, 0.0, 0.0, 1.0);
    }
    // SAFETY: the check above says it is one of this crate's colours.
    unsafe { known_components(color) }
}

/// The color has this crate's Color layout, whether named or component-based.
unsafe fn known_components(color: Id) -> (f64, f64, f64, f64) {
    if let Some(definition) = unsafe { system_color_definition(color) } {
        return definition.components(crate::appearance::is_dark());
    }
    let c = unsafe { &*color.cast::<Color>() };
    (c.red, c.green, c.blue, c.alpha)
}

/// A colour object holding these components, owned by nobody: the caller gets it
/// back autoreleased, as every `+colorWith...` constructor's result is.
fn make(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    objc::arc::autorelease(allocate(red, green, blue, alpha))
}

/// A colour object with a reference this function keeps.
fn allocate(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    let class = objc::class::lookup(c"NSColor").expect("declared before its methods");
    allocate_with_class(class, (red, green, blue, alpha))
}

fn allocate_with_class(class: &'static objc::class::Class, rgba: (f64, f64, f64, f64)) -> Id {
    let (red, green, blue, alpha) = rgba;
    // SAFETY: both component and catalog color classes use the Color layout.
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

/// The object for one named colour, made once and kept for the process.
///
/// **Not autoreleased, and that is the whole point.** `+controlTextColor` on a Mac
/// answers the same object every time and that object lives for ever, so a caller
/// may put one straight into a `static` - which is exactly what a widget toolkit
/// does: Qt's Cocoa theme fills a file-scope table of role colours from these in a
/// module initializer and reads it back whenever it builds a palette. An
/// autoreleased colour there is freed when the pool drains and the table is left
/// holding dangling pointers, which surfaces much later as a message sent to freed
/// memory in code that has nothing to do with colours.
///
/// Interned by name rather than per call for the same reason identity matters
/// elsewhere in this tree: a caller comparing two `+textColor`s expects one object.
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

/// The component colours for AppKit's built-in chrome and non-catalog
/// factories. Keep this palette for the existing renderer's compositing:
/// verified public System catalog getters use `SYSTEM_COLORS` instead.
static NAMED: &[(&str, f64, f64, f64, f64)] = &[
    ("textColor", 0.0, 0.0, 0.0, 1.0),
    ("labelColor", 0.0, 0.0, 0.0, 1.0),
    ("windowBackgroundColor", 0.93, 0.93, 0.93, 1.0),
    ("controlColor", 0.93, 0.93, 0.93, 1.0),
    ("controlTextColor", 0.0, 0.0, 0.0, 1.0),
    ("controlBackgroundColor", 1.0, 1.0, 1.0, 1.0),
    ("textBackgroundColor", 1.0, 1.0, 1.0, 1.0),
    ("selectedTextColor", 0.0, 0.0, 0.0, 1.0),
    ("windowFrameTextColor", 0.0, 0.0, 0.0, 1.0),
    ("windowFrameColor", 0.667, 0.667, 0.667, 1.0),
    ("disabledControlTextColor", 0.53, 0.53, 0.53, 1.0),
    // The selection and header colours a widget toolkit builds a palette out of.
    // Qt asks for all of these while its Cocoa plugin is still loading, and one
    // it cannot get is not a wrong shade - it is an unrecognised selector and a
    // program that stops. The accent-dependent ones are the blue accent's, which
    // is the default and the only one this runtime has: there is no
    // `NSColorAppearance` here to read another from.
    ("headerTextColor", 0.0, 0.0, 0.0, 1.0),
    ("headerColor", 0.93, 0.93, 0.93, 1.0),
    ("selectedControlColor", 0.70, 0.84, 1.0, 1.0),
    ("selectedControlTextColor", 0.0, 0.0, 0.0, 1.0),
    ("selectedTextBackgroundColor", 0.70, 0.84, 1.0, 1.0),
    ("alternateSelectedControlColor", 0.0, 0.39, 0.88, 1.0),
    ("alternateSelectedControlTextColor", 1.0, 1.0, 1.0, 1.0),
    ("selectedContentBackgroundColor", 0.0, 0.39, 0.88, 1.0),
    ("selectedMenuItemTextColor", 1.0, 1.0, 1.0, 1.0),
    // "Unemphasized" is the selection in a view that is not the first responder:
    // grey rather than accented, with the ordinary text colour on top.
    (
        "unemphasizedSelectedContentBackgroundColor",
        0.86,
        0.86,
        0.86,
        1.0,
    ),
    (
        "unemphasizedSelectedTextBackgroundColor",
        0.86,
        0.86,
        0.86,
        1.0,
    ),
    ("unemphasizedSelectedTextColor", 0.0, 0.0, 0.0, 1.0),
    // The focus ring is drawn over what it surrounds, so its alpha is part of
    // the colour rather than something the caller applies.
    ("keyboardFocusIndicatorColor", 0.0, 0.37, 0.89, 0.25),
    ("linkColor", 0.0, 0.41, 0.85, 1.0),
    ("shadowColor", 0.0, 0.0, 0.0, 1.0),
    ("highlightColor", 1.0, 1.0, 1.0, 1.0),
    ("gridColor", 0.90, 0.90, 0.90, 1.0),
    ("controlHighlightColor", 0.84, 0.84, 0.84, 1.0),
    ("secondarySelectedControlColor", 0.83, 0.83, 0.83, 1.0),
    ("scrollBarColor", 0.67, 0.67, 0.67, 1.0),
    // The label tiers and the separator differ from `labelColor` only in alpha,
    // which is how AppKit defines them.
    ("secondaryLabelColor", 0.0, 0.0, 0.0, 0.5),
    ("tertiaryLabelColor", 0.0, 0.0, 0.0, 0.26),
    ("quaternaryLabelColor", 0.0, 0.0, 0.0, 0.1),
    ("placeholderTextColor", 0.0, 0.0, 0.0, 0.25),
    ("separatorColor", 0.0, 0.0, 0.0, 0.1),
    ("underPageBackgroundColor", 0.60, 0.60, 0.60, 1.0),
    ("alternatingContentBackgroundColor", 0.96, 0.96, 0.96, 1.0),
    // The `systemX` palette, whose values are Apple's published sRGB ones. A
    // program picks one to draw with rather than asking the appearance about it.
    ("systemRedColor", 1.0, 0.23, 0.19, 1.0),
    ("systemGreenColor", 0.16, 0.80, 0.25, 1.0),
    ("systemBlueColor", 0.0, 0.48, 1.0, 1.0),
    ("systemOrangeColor", 1.0, 0.58, 0.0, 1.0),
    ("systemYellowColor", 1.0, 0.80, 0.0, 1.0),
    ("systemPinkColor", 1.0, 0.18, 0.33, 1.0),
    ("systemPurpleColor", 0.69, 0.32, 0.87, 1.0),
    ("systemTealColor", 0.35, 0.78, 0.98, 1.0),
    ("systemIndigoColor", 0.35, 0.34, 0.84, 1.0),
    ("systemBrownColor", 0.64, 0.52, 0.37, 1.0),
    ("systemGrayColor", 0.56, 0.56, 0.58, 1.0),
    ("controlAccentColor", 0.0, 0.39, 0.88, 1.0),
    ("blackColor", 0.0, 0.0, 0.0, 1.0),
    ("whiteColor", 1.0, 1.0, 1.0, 1.0),
    ("clearColor", 0.0, 0.0, 0.0, 0.0),
    ("redColor", 1.0, 0.0, 0.0, 1.0),
    ("greenColor", 0.0, 1.0, 0.0, 1.0),
    ("blueColor", 0.0, 0.0, 1.0, 1.0),
    ("yellowColor", 1.0, 1.0, 0.0, 1.0),
    ("cyanColor", 0.0, 1.0, 1.0, 1.0),
    ("magentaColor", 1.0, 0.0, 1.0, 1.0),
    ("grayColor", 0.5, 0.5, 0.5, 1.0),
    ("lightGrayColor", 2.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 1.0),
    ("darkGrayColor", 1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 1.0),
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

/// The gray and alpha a semantic colour has in the dark appearance, or `None`
/// for one that looks the same in both.
fn dark_variant(name: &str) -> Option<(f64, f64)> {
    match name {
        "textColor"
        | "labelColor"
        | "controlTextColor"
        | "selectedTextColor"
        | "windowFrameTextColor"
        | "headerTextColor"
        | "selectedControlTextColor"
        | "unemphasizedSelectedTextColor" => Some((1.0, 1.0)),
        "secondaryLabelColor" => Some((1.0, 0.5)),
        "tertiaryLabelColor" => Some((1.0, 0.26)),
        "quaternaryLabelColor" => Some((1.0, 0.1)),
        "placeholderTextColor" => Some((1.0, 0.25)),
        "separatorColor" => Some((1.0, 0.1)),
        "windowBackgroundColor" | "controlColor" | "headerColor" => Some((0.18, 1.0)),
        "controlBackgroundColor" | "textBackgroundColor" => Some((0.12, 1.0)),
        "unemphasizedSelectedContentBackgroundColor"
        | "unemphasizedSelectedTextBackgroundColor" => Some((0.30, 1.0)),
        "gridColor" => Some((0.30, 1.0)),
        "underPageBackgroundColor" => Some((0.10, 1.0)),
        "alternatingContentBackgroundColor" => Some((0.16, 1.0)),
        _ => None,
    }
}

/// The built-in chrome palette's straight RGBA for `name` in the current
/// appearance, without making a colour object.
pub(crate) fn named_components(name: &str) -> Option<(f64, f64, f64, f64)> {
    components_in(name, crate::appearance::is_dark())
}

fn components_in(name: &str, dark: bool) -> Option<(f64, f64, f64, f64)> {
    if let Some((gray, alpha)) = dark_variant(name).filter(|_| dark) {
        return Some((gray, gray, gray, alpha));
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

/// A component color from the built-in chrome palette, or `None` for one
/// it does not define.
pub(crate) fn named_color(name: &str) -> Option<Id> {
    NAMED
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|_| unsafe { named(std::ptr::null_mut(), objc::sel::get(name)) })
}

const SYSTEM_CATALOG: &str = "System";
const NAMED_COLOR_SPACE: &str = "NSNamedColorSpace";

struct SystemColor {
    selector: &'static str,
    aqua: [u8; 4],
    dark_aqua: [u8; 4],
    object: std::sync::OnceLock<usize>,
    resolved: [std::sync::OnceLock<usize>; 2],
}

impl SystemColor {
    const fn new(selector: &'static str, aqua: [u8; 4], dark_aqua: [u8; 4]) -> Self {
        Self {
            selector,
            aqua,
            dark_aqua,
            object: std::sync::OnceLock::new(),
            resolved: [const { std::sync::OnceLock::new() }; 2],
        }
    }

    fn components(&self, dark: bool) -> (f64, f64, f64, f64) {
        let [r, g, b, a] = if dark { self.dark_aqua } else { self.aqua };
        let component = |value| f64::from(value) / 255.0;
        (component(r), component(g), component(b), component(a))
    }
}

// AppKit's sRGB output for the supported System roles, measured on the
// default blue accent under Aqua and DarkAqua. Other system
// accent preferences and high-contrast variants are not modeled here.
static SYSTEM_COLORS: [SystemColor; 28] = [
    SystemColor::new(
        "alternateSelectedControlColor",
        [0, 100, 225, 255],
        [0, 89, 209, 255],
    ),
    SystemColor::new(
        "alternatingContentBackgroundColor",
        [244, 245, 245, 255],
        [255, 255, 255, 12],
    ),
    SystemColor::new(
        "controlAccentBlueColor",
        [0, 122, 255, 255],
        [0, 122, 255, 255],
    ),
    SystemColor::new("controlAccentColor", [0, 122, 255, 255], [0, 122, 255, 255]),
    SystemColor::new(
        "controlAlternatingRowColor",
        [244, 245, 245, 255],
        [255, 255, 255, 12],
    ),
    SystemColor::new(
        "controlBackgroundColor",
        [255, 255, 255, 255],
        [30, 30, 30, 255],
    ),
    SystemColor::new("controlDarkShadowColor", [0, 0, 0, 255], [0, 0, 0, 255]),
    SystemColor::new(
        "controlHighlightColor",
        [255, 255, 255, 255],
        [255, 255, 255, 25],
    ),
    SystemColor::new(
        "controlLightHighlightColor",
        [255, 255, 255, 255],
        [255, 255, 255, 25],
    ),
    SystemColor::new("controlShadowColor", [0, 0, 0, 68], [0, 0, 0, 68]),
    SystemColor::new("controlTextColor", [0, 0, 0, 216], [255, 255, 255, 216]),
    SystemColor::new(
        "disabledControlTextColor",
        [0, 0, 0, 63],
        [255, 255, 255, 63],
    ),
    SystemColor::new("headerColor", [170, 170, 170, 255], [255, 255, 255, 255]),
    SystemColor::new("headerTextColor", [0, 0, 0, 216], [255, 255, 255, 255]),
    SystemColor::new("highlightColor", [255, 255, 255, 255], [180, 180, 180, 255]),
    SystemColor::new(
        "keyboardFocusIndicatorColor",
        [0, 103, 244, 127],
        [26, 169, 255, 127],
    ),
    SystemColor::new("labelColor", [0, 0, 0, 216], [255, 255, 255, 216]),
    SystemColor::new("scrollBarColor", [170, 170, 170, 255], [170, 170, 170, 255]),
    SystemColor::new(
        "secondarySelectedControlColor",
        [220, 220, 220, 255],
        [70, 70, 70, 255],
    ),
    SystemColor::new(
        "selectedMenuItemTextColor",
        [255, 255, 255, 255],
        [255, 255, 255, 255],
    ),
    SystemColor::new(
        "selectedTextBackgroundColor",
        [179, 215, 255, 255],
        [63, 99, 139, 255],
    ),
    SystemColor::new("selectedTextColor", [0, 0, 0, 255], [255, 255, 255, 255]),
    SystemColor::new("shadowColor", [0, 0, 0, 255], [0, 0, 0, 255]),
    SystemColor::new(
        "textBackgroundColor",
        [255, 255, 255, 255],
        [30, 30, 30, 255],
    ),
    SystemColor::new("textColor", [0, 0, 0, 255], [255, 255, 255, 255]),
    SystemColor::new(
        "windowBackgroundColor",
        [236, 236, 236, 255],
        [50, 50, 50, 255],
    ),
    SystemColor::new(
        "windowFrameColor",
        [170, 170, 170, 255],
        [170, 170, 170, 255],
    ),
    SystemColor::new("windowFrameTextColor", [0, 0, 0, 216], [255, 255, 255, 216]),
];

#[repr(C)]
struct SystemColorObject {
    color: Color,
    /// A one-based index. Zero, used by a directly allocated private class
    /// instance, does not identify a named system color.
    role: usize,
}

static SYSTEM_COLOR_CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// The receiver is a live NSColor with this crate's instance layout.
unsafe fn system_color_definition(receiver: Id) -> Option<&'static SystemColor> {
    let class = *SYSTEM_COLOR_CLASS.get()?;
    if unsafe { (*receiver.cast::<Color>()).isa } as usize != class {
        return None;
    }
    let role = unsafe { (*receiver.cast::<SystemColorObject>()).role };
    SYSTEM_COLORS.get(role.checked_sub(1)?)
}

fn system_color_entry(name: &str) -> Option<(usize, &'static SystemColor)> {
    SYSTEM_COLORS
        .iter()
        .enumerate()
        .find(|(_, d)| d.selector == name)
}

fn system_color(name: &str) -> Option<Id> {
    let (index, definition) = system_color_entry(name)?;
    let object = definition.object.get_or_init(|| {
        let class = objc::class::lookup(c"NSDynamicSystemColor").expect("registered system color");
        let color = allocate_with_class(class, definition.components(false));
        // SAFETY: this is a freshly allocated instance of the larger private class.
        unsafe { (*color.cast::<SystemColorObject>()).role = index + 1 };
        objc::arc::make_immortal(color);
        color as usize
    });
    Some(*object as Id)
}

unsafe extern "C" fn system_color_factory(_class: Id, sel: Sel) -> Id {
    // SAFETY: registered selectors are NUL-terminated.
    let name = unsafe { std::ffi::CStr::from_ptr(sel) };
    name.to_str()
        .ok()
        .and_then(system_color)
        .unwrap_or_default()
}

/// The System color factories that this runtime implements. Other color lists
/// and CoreUI bundle catalogs are not part of this lookup; an unknown name
/// must not dispatch an arbitrary selector or silently turn into another color.
unsafe extern "C" fn color_with_catalog(_class: Id, _sel: Sel, catalog: Id, name: Id) -> Id {
    // SAFETY: the two parameters are nullable NSString objects.
    let catalog = unsafe { foundation::string::bytes(catalog) };
    if catalog != SYSTEM_CATALOG.as_bytes() {
        return std::ptr::null_mut();
    }
    let name = unsafe { foundation::string::bytes(name) };
    std::str::from_utf8(&name)
        .ok()
        .and_then(|name| system_color(name).or_else(|| named_color(name)))
        .unwrap_or_default()
}

unsafe extern "C" fn system_catalog_type(_receiver: Id, _sel: Sel) -> isize {
    2 // NSColorTypeCatalog
}

unsafe extern "C" fn system_catalog_name(receiver: Id, sel: Sel) -> Id {
    // SAFETY: a registered selector is a NUL-terminated interned name.
    let name = match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"catalogNameComponent" => SYSTEM_CATALOG,
        // The built-in System list's display name, independent of the key
        // used to find it. Absent translated key labels, use the color key.
        b"localizedCatalogNameComponent" => "Developer",
        b"colorNameComponent" | b"localizedColorNameComponent" => {
            let Some(definition) = (unsafe { system_color_definition(receiver) }) else {
                return std::ptr::null_mut();
            };
            definition.selector
        }
        _ => NAMED_COLOR_SPACE,
    };
    foundation::notification::name_object(name) as Id
}

unsafe extern "C" fn system_catalog_resolved(receiver: Id, _sel: Sel) -> Id {
    let Some(definition) = (unsafe { system_color_definition(receiver) }) else {
        return std::ptr::null_mut();
    };
    let dark = crate::appearance::is_dark();
    *definition.resolved[dark as usize].get_or_init(|| {
        let (r, g, b, a) = definition.components(dark);
        let color = allocate(r, g, b, a);
        objc::arc::make_immortal(color);
        color as usize
    }) as Id
}

unsafe extern "C" fn system_catalog_using_space(receiver: Id, sel: Sel, space: Id) -> Id {
    // Darwin raises NSInvalidArgumentException for nil. This runtime cannot
    // unwind a guest NSException from AppKit, but nil is not a conversion.
    // The supported NSColorSpace factories all return the same RGB space.
    if space == unsafe { crate::backing::shared_color_space(receiver, sel) } {
        unsafe { system_catalog_resolved(receiver, sel) }
    } else {
        std::ptr::null_mut()
    }
}

unsafe extern "C" fn system_catalog_using_name(receiver: Id, sel: Sel, name: Id) -> Id {
    // SAFETY: the caller's space name is a nullable NSString. Converting to
    // the space it is already in must not resolve the named color.
    if unsafe { foundation::string::bytes(name) } == NAMED_COLOR_SPACE.as_bytes() {
        return receiver;
    }
    let resolved = unsafe { system_catalog_resolved(receiver, sel) };
    unsafe { color_using_color_space_name(resolved, sel, name) }
}

unsafe extern "C" fn system_catalog_using_name_device(
    receiver: Id,
    sel: Sel,
    name: Id,
    _device: Id,
) -> Id {
    unsafe { system_catalog_using_name(receiver, sel, name) }
}

/// `+colorNamed:bundle:`: the colour asset of that name in the bundle's asset
/// catalog, the main bundle's for nil, or nil for a name it does not have.
///
/// Resolved for the current appearance when asked, where Apple's answer is a
/// dynamic colour that resolves when drawn.
// FIXME (ACCURACY): a colour asset with a dark variant does not follow an
// appearance change made after it was looked up.
unsafe extern "C" fn color_named_bundle(_class: Id, _sel: Sel, name: Id, bundle: Id) -> Id {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an `NSString`.
    let name = String::from_utf8_lossy(&unsafe { foundation::string::bytes(name) }).into_owned();
    // SAFETY: nil or the `NSBundle` the selector takes.
    let Some(layout) = (unsafe { foundation::bundle::layout_of(bundle) }) else {
        return std::ptr::null_mut();
    };
    let Some(catalog) = crate::catalog::of_bundle(&layout.root) else {
        return std::ptr::null_mut();
    };
    match catalog.color(&name, crate::appearance::is_dark()) {
        Some([r, g, b, a]) => make(r, g, b, a),
        None => std::ptr::null_mut(),
    }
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

unsafe extern "C" fn alternating_row_colors(_class: Id, sel: Sel) -> Id {
    static LEGACY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static MODERN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: a registered selector is a NUL-terminated interned name.
    let (cache, odd) = match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"controlAlternatingRowBackgroundColors" => (&LEGACY, "controlAlternatingRowColor"),
        _ => (&MODERN, "alternatingContentBackgroundColor"),
    };
    // The pair is retained for the process. Its dynamic entries, rather than
    // the array, follow the current appearance.
    *cache.get_or_init(|| {
        let even = system_color("controlBackgroundColor").expect("a System color");
        let odd = system_color(odd).expect("a System color");
        corefoundation::collections::new_array(
            &[even.cast_const().cast(), odd.cast_const().cast()],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        ) as usize
    }) as Id
}

/// `-highlightWithLevel:`
unsafe extern "C" fn highlight_with_level(receiver: Id, _sel: Sel, level: CGFloat) -> Id {
    // SAFETY: a colour of this crate's.
    let (r, g, b, a) = unsafe { components(receiver) };
    let t = if level.is_nan() {
        0.0
    } else {
        level.clamp(0.0, 1.0)
    };
    let mix = |c: f64| c + (1.0 - c) * t;
    make(mix(r), mix(g), mix(b), a)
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
    make(red, green, blue, alpha)
}

unsafe extern "C" fn color_with_rgba(
    _class: Id,
    _sel: Sel,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
) -> Id {
    make(red, green, blue, alpha)
}

unsafe extern "C" fn color_with_white(_class: Id, _sel: Sel, white: CGFloat, alpha: CGFloat) -> Id {
    make(white, white, white, alpha)
}

unsafe extern "C" fn component(receiver: Id, sel: Sel) -> CGFloat {
    // SAFETY: a colour of this crate's.
    let (r, g, b, a) = unsafe { known_components(receiver) };
    // SAFETY: a registered selector is a NUL-terminated interned name.
    match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"redComponent" => r,
        b"greenComponent" => g,
        b"blueComponent" => b,
        _ => a,
    }
}

/// `NSColorTypeComponentBased`.
const NS_COLOR_TYPE_COMPONENT_BASED: isize = 0;

/// `-type`: component-based, the default for an ordinary NSColor - see
/// [`color_space_name`] and [`name_component`].
unsafe extern "C" fn color_type(_receiver: Id, _sel: Sel) -> isize {
    NS_COLOR_TYPE_COMPONENT_BASED
}

/// `-colorSpaceName`, the deprecated name of the space a colour is in.
///
/// Calibrated RGB, which is what every colour here is: four components in the
/// space the module note describes. A caller compares the result against
/// `NSDeviceCMYKColorSpace` before reaching for the CMYK accessors, and this sends
/// it down the RGB branch - which is the one that can be answered.
unsafe extern "C" fn color_space_name(_receiver: Id, _sel: Sel) -> Id {
    // The same interned object the `_NSCalibratedRGBColorSpace` global holds, so a
    // caller comparing the two with `==` - which is what a space-name check is
    // written as - finds them identical as well as equal.
    foundation::notification::name_object("NSCalibratedRGBColorSpace") as Id
}

/// `-colorUsingColorSpaceName:`
///
/// The receiver when the space asked for is an RGB one, and nil otherwise.
///
/// This is not the `self`-returning conversion the module note refuses. The note's
/// objection is to a conversion that silently did not happen; a colour here *is*
/// calibrated RGB, so answering it to a caller that asked for RGB is the
/// conversion, complete. A caller that asked for CMYK or grey gets nil, which is
/// the documented answer for a colour that cannot be converted and the branch it
/// already has - rather than four RGB components relabelled as something else.
///
/// # Safety
///
/// `name` is an `NSString` or nil.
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

/// `-colorUsingColorSpace:`
///
/// The receiver. There is one colour space in this runtime and every colour is
/// already in it - see the module note - and the `NSColorSpace` a caller would pass
/// to ask for another is a class this tree does not have, so the argument is
/// always the space the receiver is in or nil.
unsafe extern "C" fn color_using_color_space(receiver: Id, _sel: Sel, _space: Id) -> Id {
    receiver
}

/// `-catalogNameComponent` and `-colorNameComponent`.
///
/// Nil on the component color class. A named catalog reference overrides
/// these to return its catalog and entry names.
///
/// The distinction is one a caller acts on. Qt asks whether the catalog is
/// `System`, and renders a colour that says yes into a pattern image instead of
/// reading its components - so claiming a catalog would send it down a drawing
/// path to represent a colour that is already a plain one.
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
    // SAFETY: a colour of this crate's.
    let (r, g, b, a) = unsafe { known_components(receiver) };
    // SAFETY: the caller states there is room for every component.
    unsafe { std::ptr::copy_nonoverlapping([r, g, b, a].as_ptr(), out, 4) };
}

/// `-whiteComponent`, the brightness of a grey colour.
///
/// The Rec. 601 luma of the three components, which is what AppKit answers for a
/// colour that is not already grey - and for one that is, the three are equal and
/// any weighting gives the same number back.
unsafe extern "C" fn white_component(receiver: Id, _sel: Sel) -> CGFloat {
    // SAFETY: a colour of this crate's.
    let (r, g, b, _) = unsafe { known_components(receiver) };
    0.299 * r + 0.587 * g + 0.114 * b
}

/// `-getWhite:alpha:`
///
/// # Safety
///
/// Each out-parameter is null or writable for one `CGFloat`.
unsafe extern "C" fn get_white(receiver: Id, sel: Sel, white: *mut CGFloat, alpha: *mut CGFloat) {
    // SAFETY: a colour of this crate's.
    let (_, _, _, a) = unsafe { known_components(receiver) };
    // SAFETY: the caller states each is null or writable.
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
    let (r, g, b, a) = unsafe { known_components(receiver) };
    // SAFETY: four out-parameters, each null or writable, as the method's
    // contract says.
    unsafe {
        for (slot, value) in [(red, r), (green, g), (blue, b), (alpha, a)] {
            if !slot.is_null() {
                *slot = value;
            }
        }
    }
}

/// `-CGColor`: the same components as a `CGColorRef`, autoreleased, which is
/// as long as a caller that does not retain it may keep it.
unsafe extern "C" fn cg_color(receiver: Id, _sel: Sel) -> *const c_void {
    // SAFETY: a colour of this crate's.
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    // SAFETY: a fresh colour this call owns.
    unsafe {
        let color = crate::cgcontext::CGColorCreateGenericRGB(red, green, blue, alpha);
        corefoundation::api::CFAutorelease(color)
    }
}

// FIXME (ACCURACY): WRONG?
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
}

unsafe extern "C" fn set_stroke(receiver: Id, _sel: Sel) {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    STROKE.with(|stroke| stroke.set([red, green, blue, alpha]));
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
        if system_color_entry(name).is_none() {
            meta.replace_method(objc::sel::get(name), named as *const c_void, c"@16@0:8");
        }
    }
    class_methods!(class, {
        "currentControlTint" => current_control_tint, c"Q16@0:8";
        "colorNamed:" => color_named, c"@24@0:8@16";
        "colorNamed:bundle:" => color_named_bundle, c"@32@0:8@16@24";
        "colorWithCatalogName:colorName:" => color_with_catalog, c"@32@0:8@16@24";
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
        "colorWithAlphaComponent:" => color_with_alpha_component, c"@24@0:8d16";
        "setFill" => set_fill, c"v16@0:8";
        "setStroke" => set_stroke, c"v16@0:8";
        "set" => set_both, c"v16@0:8";
        "CGColor" => cg_color, c"^{CGColor=}16@0:8";
        "redComponent" => component, c"d16@0:8";
        "greenComponent" => component, c"d16@0:8";
        "blueComponent" => component, c"d16@0:8";
        "alphaComponent" => component, c"d16@0:8";
        "getRed:green:blue:alpha:" => get_components, c"v48@0:8^d16^d24^d32^d40";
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
    });

    // The catalog entry carries the same initialized components as NSColor
    // for drawing, but conversion returns a separate component-based color.
    let dynamic = corefoundation::base::register(
        c"NSDynamicSystemColor",
        Some(class),
        size_of::<SystemColorObject>(),
        false,
    );
    let _ = SYSTEM_COLOR_CLASS.set(objc::class::ptr(dynamic) as usize);
    for definition in &SYSTEM_COLORS {
        meta.replace_method(
            objc::sel::get(definition.selector),
            system_color_factory as *const c_void,
            c"@16@0:8",
        );
    }
    methods!(dynamic, {
        "type" => system_catalog_type, c"q16@0:8";
        "catalogNameComponent" => system_catalog_name, c"@16@0:8";
        "colorNameComponent" => system_catalog_name, c"@16@0:8";
        "localizedCatalogNameComponent" => system_catalog_name, c"@16@0:8";
        "localizedColorNameComponent" => system_catalog_name, c"@16@0:8";
        "colorSpaceName" => system_catalog_name, c"@16@0:8";
        "resolvedColor" => system_catalog_resolved, c"@16@0:8";
        "colorUsingColorSpace:" => system_catalog_using_space, c"@24@0:8@16";
        "colorUsingColorSpaceName:" => system_catalog_using_name, c"@24@0:8@16";
        "colorUsingColorSpaceName:device:" => system_catalog_using_name_device, c"@32@0:8@16@24";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_catalog_colors_keep_their_names_and_resolve_in_the_current_appearance() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = |name| objc::class::ptr(objc::class::lookup(name).unwrap()) as Id;
        let string = |text| foundation::notification::name_object(text) as Id;
        // SAFETY: the typed sends below match the installed methods.
        unsafe {
            let send0: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(objc::msg::entry());
            let send1: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let send2: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let kind: unsafe extern "C" fn(Id, Sel) -> isize =
                std::mem::transmute(objc::msg::entry());
            let colors = class(c"NSColor");
            let appearances = class(c"NSAppearance");
            let srgb = send0(class(c"NSColorSpace"), objc::sel::get("sRGBColorSpace"));
            let lookup = |catalog, name| {
                send2(
                    colors,
                    objc::sel::get("colorWithCatalogName:colorName:"),
                    catalog,
                    name,
                )
            };
            let system = string("System");
            let blue = lookup(system, string("controlAccentBlueColor"));
            let text = lookup(system, string("controlTextColor"));
            let label = lookup(system, string("labelColor"));
            let background = lookup(system, string("textBackgroundColor"));
            let header = lookup(system, string("headerTextColor"));
            assert_eq!(
                blue,
                send0(colors, objc::sel::get("controlAccentBlueColor"))
            );
            assert_eq!(text, lookup(system, string("controlTextColor")));
            for (color, name) in [
                (blue, "controlAccentBlueColor"),
                (text, "controlTextColor"),
                (label, "labelColor"),
                (background, "textBackgroundColor"),
                (header, "headerTextColor"),
            ] {
                assert_eq!(
                    objc::object::class_of(color).unwrap().name_str(),
                    "NSDynamicSystemColor"
                );
                assert_eq!(kind(color, objc::sel::get("type")), 2);
                assert_eq!(send0(color, objc::sel::get("catalogNameComponent")), system);
                assert_eq!(
                    send0(color, objc::sel::get("colorNameComponent")),
                    string(name)
                );
                assert_eq!(
                    send0(color, objc::sel::get("colorSpaceName")),
                    string(NAMED_COLOR_SPACE)
                );
                assert_eq!(
                    send0(color, objc::sel::get("localizedCatalogNameComponent")),
                    string("Developer")
                );
                assert_eq!(
                    send0(color, objc::sel::get("localizedColorNameComponent")),
                    string(name)
                );
                assert_eq!(
                    send1(
                        color,
                        objc::sel::get("colorUsingColorSpaceName:"),
                        string(NAMED_COLOR_SPACE),
                    ),
                    color
                );
            }
            let red = lookup(system, string("redColor"));
            assert_eq!(kind(red, objc::sel::get("type")), 0);
            assert_eq!(components(red), (1.0, 0.0, 0.0, 1.0));
            for (appearance, gray) in [
                (crate::appearance::AQUA, 0.0),
                (crate::appearance::DARK_AQUA, 1.0),
            ] {
                let dark = gray == 1.0;
                let background_gray = if dark { 30.0 / 255.0 } else { 1.0 };
                let appearance = send1(
                    appearances,
                    objc::sel::get("appearanceNamed:"),
                    string(appearance),
                );
                set(
                    appearances,
                    objc::sel::get("setCurrentAppearance:"),
                    appearance,
                );
                for (color, expected) in [
                    (blue, (0.0, 122.0 / 255.0, 1.0, 1.0)),
                    (text, (gray, gray, gray, 216.0 / 255.0)),
                    (label, (gray, gray, gray, 216.0 / 255.0)),
                    (
                        background,
                        (background_gray, background_gray, background_gray, 1.0),
                    ),
                    (
                        header,
                        (gray, gray, gray, if dark { 1.0 } else { 216.0 / 255.0 }),
                    ),
                ] {
                    let resolved = send1(color, objc::sel::get("colorUsingColorSpace:"), srgb);
                    assert!(!resolved.is_null());
                    assert_ne!(color, resolved);
                    assert_eq!(kind(resolved, objc::sel::get("type")), 0);
                    assert_eq!(components(resolved), expected);
                    assert_eq!(components(color), expected);
                }
            }
            assert!(lookup(system, string("RosemaryNoSuchColor")).is_null());
            assert!(
                lookup(
                    string("RosemaryNoSuchCatalog"),
                    string("controlAccentBlueColor")
                )
                .is_null()
            );
            assert!(lookup(system, string("alloc")).is_null());
            assert!(lookup(system, std::ptr::null_mut()).is_null());
            set(
                appearances,
                objc::sel::get("setCurrentAppearance:"),
                std::ptr::null_mut(),
            );
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn alternating_row_arrays_keep_distinct_dynamic_color_roles() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = |name| objc::class::ptr(objc::class::lookup(name).unwrap()) as Id;
        // SAFETY: the typed sends below match the installed methods, and both
        // arrays are retained and have two entries.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let send: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let colors = class(c"NSColor");
            let appearances = class(c"NSAppearance");
            let pair = |name| get(colors, objc::sel::get(name));
            let legacy = pair("controlAlternatingRowBackgroundColors");
            let modern = pair("alternatingContentBackgroundColors");
            assert_ne!(legacy, modern);
            let at = |array: Id, index| {
                corefoundation::api::CFArrayGetValueAtIndex(array.cast(), index) as Id
            };
            let shared = get(colors, objc::sel::get("controlBackgroundColor"));
            assert_eq!(at(legacy, 0), shared);
            assert_eq!(at(modern, 0), shared);
            let legacy_odd = at(legacy, 1);
            let modern_odd = at(modern, 1);
            assert_ne!(legacy_odd, modern_odd);
            for (odd, role) in [
                (legacy_odd, "controlAlternatingRowColor"),
                (modern_odd, "alternatingContentBackgroundColor"),
            ] {
                assert_eq!(
                    get(odd, objc::sel::get("colorNameComponent")),
                    foundation::notification::name_object(role) as Id
                );
            }
            let set_current = objc::sel::get("setCurrentAppearance:");
            for (name, expected) in [
                (
                    crate::appearance::AQUA,
                    (244.0 / 255.0, 245.0 / 255.0, 245.0 / 255.0, 1.0),
                ),
                (crate::appearance::DARK_AQUA, (1.0, 1.0, 1.0, 12.0 / 255.0)),
            ] {
                let appearance = send(
                    appearances,
                    objc::sel::get("appearanceNamed:"),
                    foundation::notification::name_object(name) as Id,
                );
                set(appearances, set_current, appearance);
                assert_eq!(pair("controlAlternatingRowBackgroundColors"), legacy);
                assert_eq!(pair("alternatingContentBackgroundColors"), modern);
                assert_eq!(components(legacy_odd), expected);
                assert_eq!(components(modern_odd), expected);
            }
            set(appearances, set_current, std::ptr::null_mut());
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn direct_system_palette_getters_and_catalog_share_appearance_aware_objects() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = |name| objc::class::ptr(objc::class::lookup(name).unwrap()) as Id;
        let string = |text| foundation::notification::name_object(text) as Id;
        // SAFETY: the typed sends below match the installed methods.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let send: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let catalog: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let class = class(c"NSColor");
            let appearance = objc::class::ptr(objc::class::lookup(c"NSAppearance").unwrap()) as Id;
            let catalog_sel = objc::sel::get("colorWithCatalogName:colorName:");
            let set_appearance = objc::sel::get("setCurrentAppearance:");
            let appearance_named = objc::sel::get("appearanceNamed:");
            let using = objc::sel::get("colorUsingColorSpaceName:");
            let srgb = string("kCGColorSpaceSRGB");
            let system = string("System");
            for definition in &SYSTEM_COLORS {
                let selector = objc::sel::get(definition.selector);
                let named = get(class, selector);
                assert_eq!(
                    catalog(class, catalog_sel, system, string(definition.selector)),
                    named
                );
                assert_eq!(
                    get(named, objc::sel::get("colorNameComponent")),
                    string(definition.selector)
                );
                for (dark, theme) in [
                    (false, crate::appearance::AQUA),
                    (true, crate::appearance::DARK_AQUA),
                ] {
                    set(
                        appearance,
                        set_appearance,
                        send(appearance, appearance_named, string(theme)),
                    );
                    let resolved = send(named, using, srgb);
                    assert!(!resolved.is_null());
                    assert_ne!(resolved, named);
                    assert_eq!(
                        components(resolved),
                        definition.components(dark),
                        "{} in {theme}",
                        definition.selector
                    );
                    assert_eq!(get(class, selector), named);
                }
            }
            set(appearance, set_appearance, std::ptr::null_mut());
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn chrome_and_public_catalog_window_background_keep_separate_contracts() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        assert_eq!(
            named_components("windowBackgroundColor"),
            Some((0.93, 0.93, 0.93, 1.0))
        );
        let public = system_color("windowBackgroundColor").unwrap();
        let channel = 236.0 / 255.0;
        assert_eq!(
            unsafe { components(public) },
            (channel, channel, channel, 1.0)
        );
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
        // SAFETY: `+controlTextColor` is `id (Class, SEL)`.
        let (first, second) = unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            (get(class, sel), get(class, sel))
        };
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

    /// A highlight moves each component toward white by the level and keeps alpha.
    #[test]
    fn highlight_with_level_blends_toward_white() {
        crate::bootstrap();
        let color = make(0.2, 0.4, 0.0, 0.5);
        // SAFETY: `-highlightWithLevel:` is `id (id, SEL, double)`.
        let f: unsafe extern "C" fn(Id, Sel, f64) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let sel = objc::sel::get("highlightWithLevel:");
        // SAFETY: colours this crate just made.
        let (r, g, b, a) = unsafe { components(f(color, sel, 0.5)) };
        assert!((r - 0.6).abs() < 1e-9 && (g - 0.7).abs() < 1e-9 && (b - 0.5).abs() < 1e-9);
        assert_eq!(a, 0.5);
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 7.0)) },
            (1.0, 1.0, 1.0, 0.5)
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 0.0)) },
            (0.2, 0.4, 0.0, 0.5)
        );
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

/// `void NSRectFillUsingOperation(NSRect, NSCompositingOperation)`.
///
/// FIXME (ACCURACY): every operation draws source-over, which is right for
/// `NSCompositingOperationSourceOver`, and for `Copy` with an opaque colour.
#[allow(non_snake_case)]
pub extern "C" fn NSRectFillUsingOperation(rect: NSRect, _operation: usize) {
    NSRectFill(rect);
}
