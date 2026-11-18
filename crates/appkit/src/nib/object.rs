use std::path::PathBuf;

use corefoundation::base::CFTypeRef;
use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;

#[repr(C)]
struct Body {
    isa: *const Class,
    contents: *mut Contents,
}

pub(crate) const INSTANCE_SIZE: usize = size_of::<Body>();

struct Contents {
    bytes: Vec<u8>,
    bundle: Id,
    path: Option<PathBuf>,
}

impl Drop for Contents {
    fn drop(&mut self) {
        objc::arc::release(self.bundle);
    }
}

unsafe fn initialize(receiver: Id, bytes: Vec<u8>, bundle: Id, path: Option<PathBuf>) -> Id {
    // SAFETY: the receiver is a newly allocated NSNib with this layout.
    unsafe {
        (*receiver.cast::<Body>()).contents = Box::into_raw(Box::new(Contents {
            bytes,
            bundle: objc::arc::retain(bundle),
            path,
        }));
    }
    receiver
}

pub(super) unsafe extern "C" fn init_named(
    receiver: Id,
    _sel: Sel,
    name: Id,
    mut bundle: Id,
) -> Id {
    let extension = corefoundation::base::interned_name("nib") as usize as Id;
    // SAFETY: the selectors have their Foundation NSString/NSBundle prototypes.
    let (name, path) = unsafe {
        let send0: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        let equals: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
            std::mem::transmute(objc::msg::entry());
        let resource: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
            std::mem::transmute(objc::msg::entry());
        let suffix = darwin::call_as_darwin!(send0(name, objc::sel::get("pathExtension")));
        let name = if darwin::call_as_darwin!(equals(
            suffix,
            objc::sel::get("isEqualToString:"),
            extension
        )) != 0
        {
            darwin::call_as_darwin!(send0(name, objc::sel::get("stringByDeletingPathExtension")))
        } else {
            name
        };
        let mut path = darwin::call_as_darwin!(resource(
            bundle,
            objc::sel::get("pathForResource:ofType:"),
            name,
            extension
        ));
        if path.is_null() {
            let class = objc::class::lookup(c"NSBundle").unwrap();
            bundle = darwin::call_as_darwin!(send0(
                objc::class::ptr(class) as Id,
                objc::sel::get("mainBundle")
            ));
            path = darwin::call_as_darwin!(resource(
                bundle,
                objc::sel::get("pathForResource:ofType:"),
                name,
                extension
            ));
        }
        (name, path)
    };
    if path.is_null() {
        let name =
            String::from_utf8_lossy(&unsafe { foundation::string::bytes(name) }).into_owned();
        // _CFExecutableLinkedOnOrAfter(10) maps to the macOS 10.10 SDK.
        const MACOS_10_10_SDK: u32 = 0x000a_0a00;
        if darwin::images::program_sdk().is_some_and(|sdk| sdk >= MACOS_10_10_SDK) {
            let class = unsafe { objc::object::class_of(receiver) }
                .map_or("NSNib", |class| class.name_str());
            objc::arc::release(receiver);
            let requested = foundation::exception::defer_raise(
                receiver,
                "NSInternalInconsistencyException",
                || {
                    // SAFETY: the bundle is live for the call and -description
                    // returns an NSString.
                    let bundle_description = unsafe {
                        let send: unsafe extern "C" fn(Id, Sel) -> Id =
                            std::mem::transmute(objc::msg::entry());
                        let description =
                            darwin::call_as_darwin!(send(bundle, objc::sel::get("description")));
                        if description.is_null() {
                            "(null)".to_owned()
                        } else {
                            String::from_utf8_lossy(&foundation::string::bytes(description))
                                .into_owned()
                        }
                    };
                    format!(
                        "-[{class} _initWithNibNamed:bundle:options:] could not load the nib '{name}' in bundle {bundle_description}."
                    )
                },
            );
            if !requested {
                // The caller has no guest exception boundary.
                eprintln!(
                    "rosemary: NSNib could not load the nib '{name}' (NSInternalInconsistencyException)"
                );
            }
        } else {
            eprintln!("rosemary: unable to find nib named '{name}'");
            objc::arc::release(receiver);
        }
        return std::ptr::null_mut();
    }
    // SAFETY: the native path initializer dispatches -init on the nib receiver.
    let receiver = unsafe {
        let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(send(receiver, objc::sel::get("init")))
    };
    if receiver.is_null() {
        return receiver;
    }
    // SAFETY: the bundle returned an NSString path, valid for this call.
    let bytes = unsafe { foundation::string::bytes(path) };
    let Ok(path) = std::str::from_utf8(&bytes) else {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    };
    let path = prefix::ns::host_path(path);
    match super::read(&path) {
        Ok(bytes) => unsafe { initialize(receiver, bytes, bundle, Some(path)) },
        Err(why) => {
            eprintln!("rosemary: NSNib: {why}");
            objc::arc::release(receiver);
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn init_data(receiver: Id, _sel: Sel, data: Id, bundle: Id) -> Id {
    if data.is_null() {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    }
    // SAFETY: NSData's copy is retained and its bytes remain readable until released.
    let copy = unsafe {
        let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(send(data, objc::sel::get("copy")))
    };
    if copy.is_null() {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    }
    // SAFETY: CFData and NSData are toll-free bridged.
    let bytes = unsafe {
        let len = corefoundation::api::CFDataGetLength(copy as CFTypeRef) as usize;
        let pointer = corefoundation::api::CFDataGetBytePtr(copy as CFTypeRef);
        if len == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(pointer, len).to_vec()
        }
    };
    objc::arc::release(copy);
    unsafe { initialize(receiver, bytes, bundle, None) }
}

pub(crate) fn new_nib(bytes: &[u8]) -> Option<Id> {
    let class = objc::class::lookup(c"NSNib")?;
    let receiver = objc::object::create_instance(class, 0);
    Some(unsafe { initialize(receiver, bytes.to_vec(), std::ptr::null_mut(), None) })
}

pub(crate) fn instantiate_nib(nib: Id, owner: Id) -> Option<super::Loaded> {
    // SAFETY: NSNib methods are sent to a live instance with this layout.
    let contents = unsafe { (*nib.cast::<Body>()).contents.as_ref() };
    let Some(contents) = contents else {
        return None;
    };
    let loaded = match super::instantiate(&contents.bytes, owner) {
        Ok(loaded) => loaded,
        Err(why) => {
            eprintln!("rosemary: NSNib: {why}");
            return None;
        }
    };
    loaded.report(
        contents
            .path
            .as_deref()
            .unwrap_or(std::path::Path::new("<NSNib data>")),
    );
    Some(loaded)
}

unsafe extern "C" fn instantiate_owner(
    receiver: Id,
    _sel: Sel,
    owner: Id,
    top_level: *mut Id,
) -> u8 {
    let Some(loaded) = instantiate_nib(receiver, owner) else {
        return 0;
    };
    let roots: Vec<_> = loaded
        .top_level
        .iter()
        .map(|object| *object as CFTypeRef)
        .collect();
    let array = corefoundation::collections::new_array(
        &roots,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        true,
    );
    let array = objc::arc::autorelease(array as Id);
    if !top_level.is_null() {
        // SAFETY: the caller supplied a writable NSArray output slot.
        unsafe { top_level.write_unaligned(array) };
    }
    1
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: the last reference owns this Body and its optional contents.
    unsafe {
        let contents = (*receiver.cast::<Body>()).contents;
        if !contents.is_null() {
            drop(Box::from_raw(contents));
        }
    }
    objc::arc::finalize(receiver);
}

pub(super) fn install() {
    let class = objc::class::lookup(c"NSNib").expect("AppKit registered NSNib storage");
    methods!(class, {
        "initWithNibNamed:bundle:" => init_named, c"@32@0:8@16@24";
        "initWithNibData:bundle:" => init_data, c"@32@0:8@16@24";
        "instantiateWithOwner:topLevelObjects:" => instantiate_owner, c"c32@0:8@16^@24";
        "instantiateNibWithOwner:topLevelObjects:" => instantiate_owner, c"c32@0:8@16^@24";
        "dealloc" => dealloc, c"v16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn a_missing_nib_releases_the_failed_initializer_and_returns_nil() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSNib").unwrap();
        let nib = objc::object::create_instance(class, 0);
        let mut weak = ptr::null_mut();
        let name = foundation::string::from_str("Rosemary-Test-Nib-Does-Not-Exist");
        unsafe {
            objc::arc::store_weak(&raw mut weak, nib);
            assert!(init_named(nib, Sel::default(), name, ptr::null_mut()).is_null());
            assert!(objc::arc::load_weak_retained(&raw mut weak).is_null());
        }
        objc::arc::release(name);
    }
}
