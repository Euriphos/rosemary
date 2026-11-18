use std::collections::HashMap;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::{Condvar, Mutex};

use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[repr(C)]
pub(super) struct CatalogColor {
    isa: *const c_void,
    catalog: Id,
    name: Id,
    generic: Id,
}

pub(super) const INSTANCE_SIZE: usize = size_of::<CatalogColor>();
pub(super) const DYNAMIC_INSTANCE_SIZE: usize = INSTANCE_SIZE + size_of::<Id>() + 1;
pub(super) const CORE_UI_INSTANCE_SIZE: usize = 72;
const TINT_OFFSET: usize = INSTANCE_SIZE;
const HARDWARE_OFFSET: usize = TINT_OFFSET + size_of::<Id>();
const NS_COLOR_TYPE_CATALOG: isize = 2;

struct LockState {
    owner: Option<std::thread::ThreadId>,
    depth: usize,
}
static LOCK: Mutex<LockState> = Mutex::new(LockState {
    owner: None,
    depth: 0,
});
static WAKE: Condvar = Condvar::new();
struct Guard(PhantomData<Rc<()>>);

fn asset_roots() -> &'static Mutex<HashMap<usize, PathBuf>> {
    static TABLE: std::sync::OnceLock<Mutex<HashMap<usize, PathBuf>>> = std::sync::OnceLock::new();
    TABLE.get_or_init(Default::default)
}

fn guard() -> Guard {
    let me = std::thread::current().id();
    let mut state = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    while state.owner.is_some_and(|owner| owner != me) {
        state = WAKE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    state.owner = Some(me);
    state.depth += 1;
    Guard(PhantomData)
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            WAKE.notify_all();
        }
    }
}

unsafe fn send0(receiver: Id, selector: &str) -> Id {
    let call: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(call(receiver, objc::sel::get(selector))) }
}

unsafe fn send1(receiver: Id, selector: &str, argument: Id) -> Id {
    let call: unsafe extern "C" fn(Id, Sel, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(call(receiver, objc::sel::get(selector), argument)) }
}

unsafe fn send2(receiver: Id, selector: &str, first: Id, second: Id) -> Id {
    let call: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(call(receiver, objc::sel::get(selector), first, second)) }
}

unsafe fn copied(receiver: Id, object: Id) -> Id {
    let zone = unsafe { send0(receiver, "zone") };
    unsafe { send1(object, "copyWithZone:", zone) }
}

pub(super) fn is_catalog(class: &'static objc::class::Class) -> bool {
    objc::class::lookup(c"NSCatalogColor")
        .is_some_and(|base| class.chain().any(|c| ptr::eq(c, base)))
}

unsafe fn generic_snapshot(receiver: Id) -> Id {
    let _guard = guard();
    objc::arc::retain(unsafe { (*receiver.cast::<CatalogColor>()).generic })
}

unsafe extern "C" fn init_catalog(
    receiver: Id,
    _sel: Sel,
    catalog: Id,
    name: Id,
    generic: Id,
) -> Id {
    let catalog = unsafe { copied(receiver, catalog) };
    let name = unsafe { copied(receiver, name) };
    let generic = unsafe { copied(receiver, generic) };
    let color = unsafe { &mut *receiver.cast::<CatalogColor>() };
    color.catalog = catalog;
    color.name = name;
    color.generic = generic;
    receiver
}

unsafe extern "C" fn catalog_name(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<CatalogColor>()).catalog }
}
unsafe extern "C" fn color_name(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<CatalogColor>()).name }
}
unsafe extern "C" fn color_type(_receiver: Id, _sel: Sel) -> isize {
    NS_COLOR_TYPE_CATALOG
}
unsafe extern "C" fn space_name(_receiver: Id, _sel: Sel) -> Id {
    foundation::notification::name_object("NSNamedColorSpace") as Id
}

unsafe extern "C" fn catalog_using_space(receiver: Id, _sel: Sel, space: Id) -> Id {
    let generic = unsafe { generic_snapshot(receiver) };
    let result = unsafe { send1(generic, "colorUsingColorSpace:", space) };
    // The retained generic keeps a returned self alive if a notification recaches it.
    let result = objc::arc::retain(result);
    objc::arc::release(generic);
    objc::arc::autorelease(result)
}

unsafe extern "C" fn catalog_using_name(receiver: Id, _sel: Sel, name: Id) -> Id {
    let generic = unsafe { generic_snapshot(receiver) };
    let result = objc::arc::retain(unsafe { send1(generic, "colorUsingColorSpaceName:", name) });
    objc::arc::release(generic);
    objc::arc::autorelease(result)
}

unsafe extern "C" fn catalog_using_name_device(
    receiver: Id,
    _sel: Sel,
    name: Id,
    device: Id,
) -> Id {
    let generic = unsafe { generic_snapshot(receiver) };
    let result = objc::arc::retain(unsafe {
        send2(generic, "colorUsingColorSpaceName:device:", name, device)
    });
    objc::arc::release(generic);
    objc::arc::autorelease(result)
}

unsafe extern "C" fn catalog_cg_color(receiver: Id, _sel: Sel) -> Id {
    let generic = unsafe { generic_snapshot(receiver) };
    let result = objc::arc::retain(unsafe { send0(generic, "CGColor") });
    objc::arc::release(generic);
    objc::arc::autorelease(result)
}

unsafe extern "C" fn catalog_dealloc(receiver: Id, _sel: Sel) {
    let color = unsafe { &*receiver.cast::<CatalogColor>() };
    for value in [color.catalog, color.name, color.generic] {
        objc::arc::release(value);
    }
    objc::arc::finalize(receiver);
}

/// The `NSCoreUICatalogColor` returned by `+colorNamed:bundle:`. Its generic
/// colour is the native fallback; the bundle root is kept out of line because
/// the guest-visible object still uses AppKit's recovered 72-byte layout.
pub(super) unsafe fn asset_color(name: Id, layout: &foundation::bundle::Layout) -> Id {
    let bytes = unsafe { foundation::string::bytes(name) };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return ptr::null_mut();
    };
    let Some(catalog) = crate::catalog::of_bundle(&layout.root) else {
        return ptr::null_mut();
    };
    let Some([red, green, blue, alpha]) = catalog.color(text, crate::appearance::is_dark()) else {
        return ptr::null_mut();
    };
    let suffix = match foundation::bundle::main().is_some_and(|main| main.root == layout.root) {
        true => "mainBundleID",
        false => layout.identifier().unwrap_or("(null)"),
    };
    let catalog_name = foundation::string::from_str(&format!("#$assets-{suffix}"));
    let generic = super::space::srgb([red, green, blue, alpha]);
    let class = objc::class::lookup(c"NSCoreUICatalogColor").expect("registered CoreUI color");
    let receiver = objc::object::create_instance(class, 0);
    let receiver = unsafe {
        init_catalog(
            receiver,
            objc::sel::get("initWithCatalogName:colorName:genericColor:"),
            catalog_name,
            name,
            generic,
        )
    };
    objc::arc::release(catalog_name);
    if receiver.is_null() {
        return receiver;
    }
    asset_roots()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(receiver as usize, layout.root.clone());
    objc::arc::autorelease(receiver)
}

unsafe extern "C" fn asset_resolved_color(receiver: Id, _sel: Sel) -> Id {
    let root = asset_roots()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(receiver as usize))
        .cloned();
    let name = unsafe { foundation::string::bytes((*receiver.cast::<CatalogColor>()).name) };
    let resolved = root
        .as_deref()
        .and_then(crate::catalog::of_bundle)
        .and_then(|catalog| {
            let name = std::str::from_utf8(&name).ok()?;
            catalog.color(name, crate::appearance::is_dark())
        });
    match resolved {
        Some(rgba) => super::space::srgb(rgba),
        None => objc::arc::autorelease(unsafe { generic_snapshot(receiver) }),
    }
}

unsafe extern "C" fn asset_cg_color(receiver: Id, sel: Sel) -> Id {
    let color = unsafe { asset_resolved_color(receiver, sel) };
    unsafe { send0(color, "CGColor") }
}

unsafe extern "C" fn asset_dealloc(receiver: Id, sel: Sel) {
    asset_roots()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(receiver as usize));
    unsafe { catalog_dealloc(receiver, sel) };
}

unsafe extern "C" fn init_selector(receiver: Id, sel: Sel, selector: Sel) -> Id {
    unsafe { init_selector_tint(receiver, sel, selector, ptr::null_mut()) }
}

unsafe extern "C" fn init_selector_tint(receiver: Id, sel: Sel, selector: Sel, tint: Id) -> Id {
    let name = unsafe { std::ffi::CStr::from_ptr(selector) }.to_string_lossy();
    let name = foundation::string::from_str(&name);
    unsafe {
        init_catalog(
            receiver,
            sel,
            foundation::notification::name_object("System") as Id,
            name,
            ptr::null_mut(),
        )
    };
    objc::arc::release(name);
    let tint = unsafe { send0(tint, "copy") };
    // The native class ends with one byte at40; no 48-byte Rust reference is formed.
    unsafe {
        receiver
            .cast::<u8>()
            .add(TINT_OFFSET)
            .cast::<Id>()
            .write(tint)
    };
    let hardware = unsafe { foundation::string::bytes(color_name(receiver, sel)) }
        == b"controlAccentHardwareColor";
    unsafe {
        receiver
            .cast::<u8>()
            .add(HARDWARE_OFFSET)
            .write(u8::from(hardware))
    };
    unsafe { recache(receiver, sel) };
    objc::arc::make_immortal(receiver);
    let center = objc::class::lookup(c"NSNotificationCenter").expect("registered center");
    let center = unsafe { send0(objc::class::ptr(center) as Id, "defaultCenter") };
    let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(add(
            center,
            objc::sel::get("addObserver:selector:name:object:"),
            receiver,
            objc::sel::get("recacheColor"),
            foundation::notification::name_object("NSSystemColorsWillChangeNotification") as Id,
            ptr::null_mut()
        ))
    };
    receiver
}

unsafe extern "C" fn recache(receiver: Id, _sel: Sel) {
    let name = unsafe { foundation::string::bytes((*receiver.cast::<CatalogColor>()).name) };
    let Ok(name) = std::str::from_utf8(&name) else {
        return;
    };
    // FIXME (ACCURACY): the three NSUserDefaults color overrides need _NSColorFromDefault.
    let class = objc::class::lookup(c"NSDynamicSystemColor").expect("registered dynamic class");
    let fresh = crate::appearance::with_current(crate::appearance::aqua(), || unsafe {
        send0(objc::class::ptr(class) as Id, name)
    });
    let fresh = objc::arc::retain(fresh);
    let old = {
        let _guard = guard();
        unsafe { ptr::replace(&raw mut (*receiver.cast::<CatalogColor>()).generic, fresh) }
    };
    objc::arc::release(old);
}

unsafe fn appearance_arguments(receiver: Id) -> (Id, Id, Id) {
    let class = objc::class::lookup(c"NSAppearance").expect("registered appearance");
    let appearance = unsafe { send0(objc::class::ptr(class) as Id, "currentAppearance") };
    let name = unsafe { (*receiver.cast::<CatalogColor>()).name };
    // FIXME (ACCURACY): hardware-accent name selection needs the platform preference API.
    let tint = unsafe { receiver.cast::<u8>().add(TINT_OFFSET).cast::<Id>().read() };
    (appearance, name, tint)
}

unsafe extern "C" fn resolved_color(receiver: Id, _sel: Sel) -> Id {
    let (appearance, name, tint) = unsafe { appearance_arguments(receiver) };
    unsafe { send2(appearance, "_customColor:withTint:", name, tint) }
}

unsafe extern "C" fn dynamic_using_space(receiver: Id, sel: Sel, space: Id) -> Id {
    let resolved = unsafe { send0(receiver, "resolvedColor") };
    if !resolved.is_null() && resolved != receiver {
        return unsafe { send1(resolved, "colorUsingColorSpace:", space) };
    }
    unsafe { catalog_using_space(receiver, sel, space) }
}

unsafe extern "C" fn dynamic_using_name(receiver: Id, sel: Sel, name: Id) -> Id {
    let resolved = unsafe { send0(receiver, "resolvedColor") };
    if !resolved.is_null() && resolved != receiver {
        return unsafe { send1(resolved, "colorUsingColorSpaceName:", name) };
    }
    unsafe { catalog_using_name(receiver, sel, name) }
}

unsafe extern "C" fn dynamic_using_name_device(receiver: Id, sel: Sel, name: Id, device: Id) -> Id {
    let resolved = unsafe { send0(receiver, "resolvedColor") };
    if !resolved.is_null() && resolved != receiver {
        return unsafe { send2(resolved, "colorUsingColorSpaceName:device:", name, device) };
    }
    unsafe { catalog_using_name_device(receiver, sel, name, device) }
}

unsafe extern "C" fn dynamic_cg_color(receiver: Id, sel: Sel) -> Id {
    let (appearance, name, tint) = unsafe { appearance_arguments(receiver) };
    let color = unsafe { send2(appearance, "_copyCustomCGColor:withTint:", name, tint) };
    if color.is_null() {
        unsafe { catalog_cg_color(receiver, sel) }
    } else {
        objc::arc::autorelease(color)
    }
}

const SYSTEM_FACTORIES: &[&str] = &[
    "controlAccentBlueColor",
    "windowFrameColor",
    "controlDarkShadowColor",
    "controlLightHighlightColor",
    "controlShadowColor",
];

unsafe extern "C" fn generic_color(_class: Id, selector: Sel) -> Id {
    let name = unsafe { std::ffi::CStr::from_ptr(selector) }.to_bytes();
    if name == b"controlAccentBlueColor" {
        return super::space::srgb([0.0, 122.0 / 255.0, 1.0, 1.0]);
    }
    let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("registered color")) as Id;
    if name == b"windowFrameColor" {
        return unsafe { send0(class, "lightGrayDeviceColor") };
    }
    let base = unsafe { send0(class, "_gray221Color") };
    let (selector, level) = match name {
        b"controlDarkShadowColor" => ("shadowWithLevel:", 1.0),
        b"controlLightHighlightColor" => ("highlightWithLevel:", 1.0),
        b"controlShadowColor" => ("shadowWithLevel:", 1.0 / 3.0),
        _ => return ptr::null_mut(),
    };
    let shade: unsafe extern "C" fn(Id, Sel, f64) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(shade(base, objc::sel::get(selector), level)) }
}

unsafe extern "C" fn system_color(_class: Id, selector: Sel) -> Id {
    static CACHE: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);
    if let Some(value) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&(selector as usize)))
    {
        return *value as Id;
    }
    let class = objc::class::lookup(c"NSDynamicSystemColor").expect("registered dynamic class");
    let candidate = objc::object::create_instance(class, 0);
    if candidate.is_null() {
        return candidate;
    }
    unsafe { init_selector(candidate, objc::sel::get("initWithSelector:"), selector) };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_default();
    if let Some(winner) = cache.get(&(selector as usize)) {
        objc::arc::release(candidate);
        *winner as Id
    } else {
        cache.insert(selector as usize, candidate as usize);
        candidate
    }
}

unsafe extern "C" fn with_catalog(_class: Id, _sel: Sel, catalog: Id, name: Id) -> Id {
    let catalog_bytes = unsafe { foundation::string::bytes(catalog) };
    let name_bytes = unsafe { foundation::string::bytes(name) };
    if catalog_bytes == b"System" && !name.is_null() && !name_bytes.contains(&b':') {
        let bytes = name_bytes.split(|b| *b == 0).next().unwrap_or_default();
        if let Ok(text) = std::str::from_utf8(bytes) {
            let selector = objc::sel::get(text);
            let class = objc::class::lookup(c"NSColor").expect("registered color");
            let class = objc::class::ptr(class) as Id;
            let responds: unsafe extern "C" fn(Id, Sel, Sel) -> u8 =
                unsafe { std::mem::transmute(objc::msg::entry()) };
            if unsafe {
                darwin::call_as_darwin!(responds(
                    class,
                    objc::sel::get("respondsToSelector:"),
                    selector
                ))
            } != 0
            {
                let perform: unsafe extern "C" fn(Id, Sel, Sel) -> Id =
                    unsafe { std::mem::transmute(objc::msg::entry()) };
                let color = unsafe {
                    darwin::call_as_darwin!(perform(
                        class,
                        objc::sel::get("performSelector:"),
                        selector
                    ))
                };
                if !color.is_null() {
                    return color;
                }
            }
        }
    }
    // FIXME (ACCURACY): color lists and #$assets- bundle catalogs need their native loaders.
    eprintln!(
        "rosemary: NSColor catalog lookup could not resolve {:?}/{:?}",
        String::from_utf8_lossy(&catalog_bytes),
        String::from_utf8_lossy(&name_bytes)
    );
    ptr::null_mut()
}

unsafe extern "C" fn retained(receiver: Id, _sel: Sel) -> Id {
    receiver
}
unsafe extern "C" fn released(_receiver: Id, _sel: Sel) {}
unsafe extern "C" fn retain_count(_receiver: Id, _sel: Sel) -> usize {
    usize::MAX
}
unsafe extern "C" fn allows_weak(_receiver: Id, _sel: Sel) -> u8 {
    1
}

pub(super) fn install() {
    let color = objc::class::lookup(c"NSColor").expect("registered color");
    class_methods!(color, {
        "colorWithCatalogName:colorName:" => with_catalog, c"@32@0:8@16@24";
    });
    for name in SYSTEM_FACTORIES {
        color.metaclass().replace_method(
            objc::sel::get(name),
            system_color as *const c_void,
            c"@16@0:8",
        );
    }
    let catalog = objc::class::lookup(c"NSCatalogColor").expect("registered catalog");
    methods!(catalog, {
        "initWithCatalogName:colorName:genericColor:" => init_catalog, c"@40@0:8@16@24@32";
        "catalogNameComponent" => catalog_name, c"@16@0:8";
        "colorNameComponent" => color_name, c"@16@0:8";
        "colorSpaceName" => space_name, c"@16@0:8";
        "type" => color_type, c"q16@0:8";
        "colorUsingColorSpace:" => catalog_using_space, c"@24@0:8@16";
        "colorUsingColorSpaceName:" => catalog_using_name, c"@24@0:8@16";
        "colorUsingColorSpaceName:device:" => catalog_using_name_device, c"@32@0:8@16@24";
        "CGColor" => catalog_cg_color, c"^{CGColor=}16@0:8";
        "dealloc" => catalog_dealloc, c"v16@0:8";
    });
    let named =
        objc::class::lookup(c"NSDynamicNamedColor").expect("registered dynamic named class");
    methods!(named, {
        "colorUsingColorSpace:" => dynamic_using_space, c"@24@0:8@16";
        "colorUsingColorSpaceName:" => dynamic_using_name, c"@24@0:8@16";
        "colorUsingColorSpaceName:device:" => dynamic_using_name_device, c"@32@0:8@16@24";
    });
    let asset =
        objc::class::lookup(c"NSCoreUICatalogColor").expect("registered CoreUI catalog class");
    methods!(asset, {
        "resolvedColor" => asset_resolved_color, c"@16@0:8";
        "CGColor" => asset_cg_color, c"^{CGColor=}16@0:8";
        "dealloc" => asset_dealloc, c"v16@0:8";
    });
    let dynamic = objc::class::lookup(c"NSDynamicSystemColor").expect("registered dynamic class");
    for name in SYSTEM_FACTORIES {
        dynamic.metaclass().replace_method(
            objc::sel::get(name),
            generic_color as *const c_void,
            c"@16@0:8",
        );
    }
    methods!(dynamic, {
        "initWithSelector:" => init_selector, c"@24@0:8:16";
        "initWithSelector:tintedWithColor:" => init_selector_tint, c"@32@0:8:16@24";
        "recacheColor" => recache, c"v16@0:8";
        "resolvedColor" => resolved_color, c"@16@0:8";
        "CGColor" => dynamic_cg_color, c"^{CGColor=}16@0:8";
        "retain" => retained, c"@16@0:8";
        "release" => released, c"v16@0:8";
        "autorelease" => retained, c"@16@0:8";
        "retainCount" => retain_count, c"Q16@0:8";
        "allowsWeakReference" => allows_weak, c"B16@0:8";
        "retainWeakReference" => allows_weak, c"B16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pool(*mut c_void);
    impl Pool {
        fn new() -> Self {
            Self(objc::arc::pool_push())
        }
    }
    impl Drop for Pool {
        fn drop(&mut self) {
            objc::arc::pool_pop(self.0);
        }
    }

    fn color_class() -> Id {
        objc::class::ptr(objc::class::lookup(c"NSColor").unwrap()) as Id
    }

    #[test]
    fn palette_shadow_and_frame_factories_use_native_generic_construction() {
        crate::bootstrap();
        let _pool = Pool::new();
        for (name, gray) in [
            ("controlDarkShadowColor", 0.0),
            ("controlLightHighlightColor", 1.0),
            (
                "controlShadowColor",
                f64::from_bits(0x3feb_bbbb_bbbb_bbbc) * (1.0 - 1.0 / 3.0),
            ),
            ("windowFrameColor", f64::from_bits(0x3fe5_5555_5555_5555)),
        ] {
            let color = unsafe { send0(color_class(), name) };
            assert!(!color.is_null());
            assert_eq!(
                unsafe { super::super::components(color) },
                (gray, gray, gray, 1.0),
                "{name}"
            );
        }
    }

    #[test]
    fn concrete_color_layouts_match_recovered_class_metadata() {
        crate::bootstrap();
        for (name, size) in [
            (c"NSColor", 8),
            (c"NSCalibratedRGBColor", 48),
            (c"NSDeviceRGBColor", 48),
            (c"NSCalibratedWhiteColor", 32),
            (c"NSDeviceWhiteColor", 32),
            (c"NSCachedWhiteColor", 32),
            (c"NSColorSpaceColor", 32),
            (c"NSCatalogColor", 32),
            (c"NSDynamicNamedColor", 32),
            (c"NSCoreUICatalogColor", 72),
            (c"NSDynamicSystemColor", 41),
        ] {
            assert_eq!(objc::class::lookup(name).unwrap().instance_size(), size);
        }
        assert_eq!(std::mem::offset_of!(CatalogColor, catalog), 8);
        assert_eq!(std::mem::offset_of!(CatalogColor, name), 16);
        assert_eq!(std::mem::offset_of!(CatalogColor, generic), 24);
        assert_eq!(std::mem::offset_of!(super::super::Color, cached), 40);
        assert_eq!(std::mem::offset_of!(super::super::WhiteColor, white), 8);
        assert_eq!(std::mem::offset_of!(super::super::WhiteColor, alpha), 16);
        assert_eq!(std::mem::offset_of!(super::super::WhiteColor, cached), 24);
    }

    #[test]
    fn system_catalog_keeps_dynamic_identity_and_native_generic_components() {
        crate::bootstrap();
        let first = {
            let _pool = Pool::new();
            let catalog = foundation::string::from_str("System");
            let name = foundation::string::from_str("controlAccentBlueColor");
            let color = unsafe {
                send2(
                    color_class(),
                    "colorWithCatalogName:colorName:",
                    catalog,
                    name,
                )
            };
            assert_eq!(color, unsafe {
                send0(color_class(), "controlAccentBlueColor")
            });
            assert_eq!(
                unsafe { objc::object::class_of(color) }.unwrap().name_str(),
                "NSDynamicSystemColor"
            );
            assert_eq!(
                unsafe { foundation::string::bytes(send0(color, "catalogNameComponent")) },
                b"System"
            );
            assert_eq!(
                unsafe { foundation::string::bytes(send0(color, "colorNameComponent")) },
                b"controlAccentBlueColor"
            );
            assert_eq!(
                unsafe { super::super::components(color) },
                (0.0, 122.0 / 255.0, 1.0, 1.0)
            );
            color
        };
        let _pool = Pool::new();
        assert_eq!(first, unsafe {
            send0(color_class(), "controlAccentBlueColor")
        });
        assert_eq!(
            unsafe { super::super::components(first) },
            (0.0, 122.0 / 255.0, 1.0, 1.0)
        );
        let count: unsafe extern "C" fn(Id, Sel) -> usize =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        assert_eq!(
            unsafe { count(first, objc::sel::get("retainCount")) },
            usize::MAX
        );
    }

    #[test]
    fn asset_color_resolves_again_for_the_current_appearance() {
        crate::bootstrap();
        let _pool = Pool::new();
        let root = std::env::temp_dir().join(format!(
            "rosemary-dynamic-color-{}-{:?}.app",
            std::process::id(),
            std::thread::current().id()
        ));
        let resources = root.join("Contents/Resources");
        std::fs::create_dir_all(&resources).expect("temporary bundle resources");
        std::fs::write(
            root.join("Contents/Info.plist"),
            br#"<?xml version="1.0" encoding="UTF-8"?>
                <plist version="1.0"><dict>
                <key>CFBundleIdentifier</key><string>com.example.dynamic-color</string>
                </dict></plist>"#,
        )
        .expect("temporary bundle plist");
        std::fs::write(
            resources.join("Assets.car"),
            crate::catalog::tests::store_with_dark(&[0.1, 0.2, 0.3, 1.0], &[0.7, 0.8, 0.9, 1.0]),
        )
        .expect("temporary asset catalog");
        let layout = foundation::bundle::Layout::at(&root).expect("temporary bundle layout");
        let name = foundation::string::from_str("Tint");
        let color = unsafe { asset_color(name, &layout) };
        assert!(!color.is_null());
        assert_eq!(
            unsafe { objc::object::class_of(color) }
                .expect("color class")
                .name_str(),
            "NSCoreUICatalogColor"
        );
        assert_eq!(
            unsafe { foundation::string::bytes(send0(color, "catalogNameComponent")) },
            b"#$assets-com.example.dynamic-color"
        );
        let light = crate::appearance::with_current(crate::appearance::aqua(), || unsafe {
            super::super::components(color)
        });
        let class = objc::class::lookup(c"NSAppearance").expect("appearance class");
        let dark_name = foundation::notification::name_object(crate::appearance::DARK_AQUA) as Id;
        let dark = unsafe { send1(objc::class::ptr(class) as Id, "appearanceNamed:", dark_name) };
        let dark =
            crate::appearance::with_current(dark, || unsafe { super::super::components(color) });
        assert_eq!(light, (0.1, 0.2, 0.3, 1.0));
        assert_eq!(dark, (0.7, 0.8, 0.9, 1.0));
        objc::arc::release(name);
        std::fs::remove_dir_all(root).expect("remove temporary bundle");
    }

    #[test]
    fn catalog_initialization_copies_mutable_names_and_retains_its_fallback() {
        crate::bootstrap();
        let _pool = Pool::new();
        let list = unsafe { send0(foundation::string::from_str("List"), "mutableCopy") };
        let name = unsafe { send0(foundation::string::from_str("Color"), "mutableCopy") };
        let generic = super::super::space::srgb([0.2, 0.4, 0.6, 1.0]);
        let object =
            objc::object::create_instance(objc::class::lookup(c"NSCatalogColor").unwrap(), 0);
        unsafe {
            init_catalog(
                object,
                objc::sel::get("initWithCatalogName:colorName:genericColor:"),
                list,
                name,
                generic,
            )
        };
        let suffix = foundation::string::from_str("changed");
        unsafe {
            send1(list, "appendString:", suffix);
            send1(name, "appendString:", suffix);
        }
        assert_eq!(
            unsafe { foundation::string::bytes(send0(object, "catalogNameComponent")) },
            b"List"
        );
        assert_eq!(
            unsafe { foundation::string::bytes(send0(object, "colorNameComponent")) },
            b"Color"
        );
        assert_eq!(
            unsafe { super::super::components(object) },
            (0.2, 0.4, 0.6, 1.0)
        );
        objc::arc::release(list);
        objc::arc::release(name);
        objc::arc::release(object);
    }

    #[test]
    fn system_lookup_uses_class_dispatch_and_never_calls_colon_selectors() {
        crate::bootstrap();
        let _pool = Pool::new();
        let list = foundation::string::from_str("System");
        let name = foundation::string::from_str("class");
        assert_eq!(
            unsafe { send2(color_class(), "colorWithCatalogName:colorName:", list, name) },
            color_class()
        );
        let name = foundation::string::from_str("colorWithWhite:alpha:");
        assert!(
            unsafe { send2(color_class(), "colorWithCatalogName:colorName:", list, name) }
                .is_null()
        );
    }

    #[test]
    fn concurrent_system_factories_return_the_same_cached_color() {
        crate::bootstrap();
        let mut threads = Vec::new();
        for _ in 0..8 {
            threads.push(std::thread::spawn(|| {
                let _pool = Pool::new();
                (unsafe { send0(color_class(), "controlAccentBlueColor") }) as usize
            }));
        }
        let objects: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(objects.iter().all(|&object| object == objects[0]));
    }

    #[repr(C)]
    struct SmallColor {
        isa: *const c_void,
        value: f64,
    }
    unsafe extern "C" fn small_rgb(
        receiver: Id,
        _sel: Sel,
        r: *mut f64,
        g: *mut f64,
        b: *mut f64,
        a: *mut f64,
    ) {
        let value = unsafe { (*receiver.cast::<SmallColor>()).value };
        for (out, value) in [(r, value), (g, value + 0.1), (b, value + 0.2), (a, 1.0)] {
            if !out.is_null() {
                unsafe { out.write(value) };
            }
        }
    }

    #[test]
    fn component_extraction_dispatches_to_a_smaller_guest_subclass() {
        crate::bootstrap();
        let base = objc::class::lookup(c"NSColor").unwrap();
        let class =
            objc::class::allocate_pair(Some(base), c"__NSColorSmallDispatchTest", size_of::<f64>())
                .unwrap();
        class.replace_method(
            objc::sel::get("getRed:green:blue:alpha:"),
            small_rgb as *const c_void,
            c"v48@0:8^d16^d24^d32^d40",
        );
        objc::class::register_pair(class);
        assert_eq!(class.instance_size(), 16);
        let object = objc::object::create_instance(class, 0);
        unsafe {
            (*object.cast::<SmallColor>()).value = 0.2;
        }
        assert_eq!(
            unsafe { super::super::components(object) },
            (0.2, 0.2 + 0.1, 0.2 + 0.2, 1.0)
        );
        objc::arc::release(object);
    }

    #[test]
    fn concrete_cgcolor_cache_survives_until_the_color_or_retained_cgcolor_is_released() {
        crate::bootstrap();
        let pool = Pool::new();
        let object = objc::arc::retain(super::super::rgba(0.2, 0.4, 0.6, 1.0));
        let first = unsafe { send0(object, "CGColor") };
        assert_eq!(first, unsafe { send0(object, "CGColor") });
        let kept = unsafe { crate::cgcontext::CGColorRetain(first) };
        drop(pool);
        objc::arc::release(object);
        let values = unsafe { crate::cgcontext::CGColorGetComponents(kept) };
        assert_eq!(
            unsafe { std::slice::from_raw_parts(values, 4) },
            &[0.2, 0.4, 0.6, 1.0]
        );
        unsafe { crate::cgcontext::CGColorRelease(kept) };
    }
}
