use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

use corefoundation::api::{CFEqual, CFHash, CFRelease};
use corefoundation::base::{self, CFTypeRef};
use objc::class::Class;
use objc::object::Id;
use objc::sel::{self, Sel};

#[repr(C)]
struct FontObject {
    isa: *const Class,
    attributes: CFTypeRef,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Font,
    Descriptor,
}

impl Kind {
    pub(super) fn class(self) -> &'static Class {
        static FONT: OnceLock<&'static Class> = OnceLock::new();
        static DESCRIPTOR: OnceLock<&'static Class> = OnceLock::new();
        match self {
            Self::Font => FONT.get_or_init(|| register(c"NSFont")),
            Self::Descriptor => DESCRIPTOR.get_or_init(|| register(c"NSFontDescriptor")),
        }
    }
}

fn register(name: &CStr) -> &'static Class {
    let class = base::register(name, None, size_of::<FontObject>(), true);
    class.replace_method(sel::get("dealloc"), dealloc as _, c"v16@0:8");
    class.replace_method(sel::get("isEqual:"), equal as _, c"c24@0:8@16");
    class.replace_method(sel::get("hash"), hash as _, c"Q16@0:8");
    class.replace_method(sel::get("copyWithZone:"), copy as _, c"@24@0:8^v16");
    class
}

/// Take ownership of the immutable attribute dictionary.
pub(super) fn create(kind: Kind, attributes: CFTypeRef) -> CFTypeRef {
    // SAFETY: Kind registers the matching layout; the dictionary is +1.
    unsafe {
        let object = base::allocate::<FontObject>(kind.class());
        (*object).attributes = attributes;
        object.cast()
    }
}

fn kind_of(object: CFTypeRef) -> Option<Kind> {
    // SAFETY: null or a live framework object.
    let class = unsafe { base::class_of(object) }?;
    let ty = base::type_id_of(class);
    match ty {
        id if id == base::type_id(Kind::Font.class()) => Some(Kind::Font),
        id if id == base::type_id(Kind::Descriptor.class()) => Some(Kind::Descriptor),
        _ => None,
    }
}

pub(super) fn attributes(object: CFTypeRef) -> CFTypeRef {
    match kind_of(object) {
        // SAFETY: both classes have FontObject's layout.
        Some(_) => unsafe { (*object.cast::<FontObject>()).attributes },
        None => object,
    }
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: the registered instance owns this dictionary.
    let attributes = unsafe { (*receiver.cast::<FontObject>()).attributes };
    if !attributes.is_null() {
        unsafe { CFRelease(attributes) };
    }
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn equal(receiver: Id, _sel: Sel, other: Id) -> u8 {
    if receiver == other {
        return 1;
    }
    let (Some(left), Some(right)) = (kind_of(receiver.cast()), kind_of(other.cast())) else {
        return 0;
    };
    if !std::ptr::eq(left.class(), right.class()) {
        return 0;
    }
    unsafe { CFEqual(attributes(receiver.cast()), attributes(other.cast())) }
}

unsafe extern "C" fn hash(receiver: Id, _sel: Sel) -> usize {
    unsafe { CFHash(attributes(receiver.cast())) }
}

unsafe extern "C" fn copy(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    objc::arc::retain(receiver)
}
