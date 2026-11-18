use std::ffi::c_void;

use corefoundation::{api, bag, base, callbacks, collections};
use objc::object::Id;
use objc::sel::Sel;

use crate::collections::FastEnumerationState;
use crate::define::methods;

#[repr(C)]
struct CountedSet {
    isa: *const c_void,
    table: base::CFTypeRef,
}

unsafe fn table(receiver: Id) -> base::CFTypeRef {
    unsafe { (*receiver.cast::<CountedSet>()).table }
}

unsafe extern "C" fn init_capacity(receiver: Id, _sel: Sel, capacity: usize) -> Id {
    if capacity > isize::MAX as usize {
        // FIXME (ACCURACY): native raises a catchable size exception.
        objc::fail!("NSCountedSet: capacity exceeds NSIntegerMax");
    }
    let storage =
        unsafe { bag::CFBagCreateMutable(std::ptr::null(), 0, &callbacks::TYPE_KEY_CALLBACKS) };
    unsafe { (*receiver.cast::<CountedSet>()).table = storage };
    receiver
}

unsafe extern "C" fn init(receiver: Id, sel: Sel) -> Id {
    unsafe { init_capacity(receiver, sel, 0) }
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    let storage = unsafe {
        std::ptr::replace(
            &mut (*receiver.cast::<CountedSet>()).table,
            std::ptr::null(),
        )
    };
    unsafe { api::CFRelease(storage) };
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn count(receiver: Id, _sel: Sel) -> usize {
    unsafe { bag::contents(table(receiver)) }.map_or(0, |bag| bag.unique_count())
}

unsafe extern "C" fn count_for(receiver: Id, _sel: Sel, value: Id) -> usize {
    if value.is_null() {
        return 0;
    }
    unsafe { bag::CFBagGetCountOfValue(table(receiver), value.cast()) as usize }
}

unsafe extern "C" fn member(receiver: Id, _sel: Sel, value: Id) -> Id {
    if value.is_null() {
        return value;
    }
    unsafe { bag::CFBagGetValue(table(receiver), value.cast()) }.cast_mut()
}

unsafe extern "C" fn contains(receiver: Id, sel: Sel, value: Id) -> u8 {
    u8::from(!unsafe { member(receiver, sel, value) }.is_null())
}

unsafe extern "C" fn add(receiver: Id, _sel: Sel, value: Id) {
    if value.is_null() {
        // FIXME (ACCURACY): native raises a catchable NSInvalidArgumentException.
        objc::fail!("NSCountedSet: attempt to insert nil");
    }
    unsafe { bag::CFBagAddValue(table(receiver), value.cast()) };
}

unsafe extern "C" fn remove(receiver: Id, _sel: Sel, value: Id) {
    if value.is_null() {
        // FIXME (ACCURACY): native raises a catchable NSInvalidArgumentException.
        objc::fail!("NSCountedSet: attempt to remove nil");
    }
    unsafe { bag::CFBagRemoveValue(table(receiver), value.cast()) };
}

unsafe extern "C" fn remove_all(receiver: Id, _sel: Sel) {
    unsafe { bag::CFBagRemoveAllValues(table(receiver)) };
}

unsafe extern "C" fn all_objects(receiver: Id, _sel: Sel) -> Id {
    let values = unsafe { bag::contents(table(receiver)) }
        .map(|bag| bag.values().collect::<Vec<_>>())
        .unwrap_or_default();
    let array = collections::new_array(&values, callbacks::Policy::from_type_callbacks(), false);
    unsafe { api::CFAutorelease(array) }.cast_mut()
}

unsafe extern "C" fn enumerate(
    receiver: Id,
    _sel: Sel,
    state: *mut FastEnumerationState,
    buffer: *mut Id,
    capacity: usize,
) -> usize {
    let Some(bag) = (unsafe { bag::contents(table(receiver)) }) else {
        return 0;
    };
    if state.is_null() || buffer.is_null() || capacity == 0 {
        return 0;
    }
    let state = unsafe { &mut *state };
    let values: Vec<_> = bag.values().skip(state.state).take(capacity).collect();
    for (at, value) in values.iter().enumerate() {
        unsafe { buffer.add(at).write(value.cast_mut()) };
    }
    state.items = buffer;
    state.mutations = &mut bag.mutations;
    state.state += values.len();
    values.len()
}

pub(crate) fn install() {
    let class = base::register(
        c"NSCountedSet",
        Some(objc::class::lookup(c"NSMutableSet").expect("registered mutable set")),
        size_of::<CountedSet>(),
        false,
    );
    methods!(class, {
        "init" => init, c"@16@0:8";
        "initWithCapacity:" => init_capacity, c"@24@0:8Q16";
        "dealloc" => dealloc, c"v16@0:8";
        "count" => count, c"Q16@0:8";
        "countForObject:" => count_for, c"Q24@0:8@16";
        "member:" => member, c"@24@0:8@16";
        "containsObject:" => contains, c"c24@0:8@16";
        "addObject:" => add, c"v24@0:8@16";
        "removeObject:" => remove, c"v24@0:8@16";
        "removeAllObjects" => remove_all, c"v16@0:8";
        "allObjects" => all_objects, c"@16@0:8";
        "countByEnumeratingWithState:objects:count:" => enumerate, c"Q40@0:8^{NSFastEnumerationState}16^@24Q32";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_counted_set_counts_unique_values_and_preserves_multiplicity() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSCountedSet").unwrap();
        let send: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let object = unsafe {
            darwin::call_as_darwin!(send(objc::class::ptr(class).cast(), objc::sel::get("new")))
        };
        assert!(std::ptr::eq(
            unsafe { objc::object::class_of(object) }.unwrap(),
            class
        ));
        assert_eq!(size_of::<CountedSet>(), 16);
        let a = crate::string::from_str("equal");
        let equal = crate::string::from_str("equal");
        unsafe {
            add(object, std::ptr::null(), a);
            add(object, std::ptr::null(), equal);
            assert_eq!(count(object, std::ptr::null()), 1);
            assert_eq!(count_for(object, std::ptr::null(), equal), 2);
            assert_eq!(member(object, std::ptr::null(), equal), a);
            remove(object, std::ptr::null(), equal);
            assert_eq!(count_for(object, std::ptr::null(), a), 1);
            remove(object, std::ptr::null(), a);
            assert_eq!(count(object, std::ptr::null()), 0);
        }
        for value in [object, a, equal] {
            objc::arc::release(value);
        }
    }
}
