#![allow(non_snake_case)]

use std::sync::OnceLock;

use crate::api::CFAllocatorRef;
use crate::base::{CFIndex, CFTypeID, CFTypeRef};
use crate::callbacks::{KeyCallBacks, Policy};
use crate::collections::DictionaryContents;

pub struct Bag {
    entries: DictionaryContents,
    count: usize,
    pub mutations: usize,
}

impl Bag {
    pub fn values(&self) -> impl Iterator<Item = CFTypeRef> + '_ {
        self.entries.entries().iter().map(|(key, _)| *key)
    }

    pub fn unique_count(&self) -> usize {
        self.entries.len()
    }

    pub fn count_of(&self, value: CFTypeRef) -> usize {
        self.entries.get(value).map_or(0, |count| count as usize)
    }

    pub fn member(&self, value: CFTypeRef) -> CFTypeRef {
        self.entries
            .position(value)
            .map_or(std::ptr::null(), |at| self.entries.entries()[at].0)
    }

    fn add(&mut self, value: CFTypeRef) {
        let count = self
            .count_of(value)
            .checked_add(1)
            .expect("CFBag multiplicity overflow");
        self.entries.set(value, count as CFTypeRef);
        self.count = self.count.checked_add(1).expect("CFBag count overflow");
        self.mutations = self.mutations.wrapping_add(1);
    }

    fn remove(&mut self, value: CFTypeRef) {
        match self.count_of(value) {
            0 => return,
            1 => self.entries.discard(value),
            count => self.entries.set(value, (count - 1) as CFTypeRef),
        }
        self.count -= 1;
        self.mutations = self.mutations.wrapping_add(1);
    }

    fn clear(&mut self) {
        let values = self.entries.take_all();
        self.count = 0;
        self.mutations = self.mutations.wrapping_add(1);
        for (key, _) in values {
            self.entries.keys.release(key);
        }
    }
}

fn class() -> &'static objc::class::Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let class = *CLASS.get_or_init(|| {
        let class = crate::boxed::register::<Bag>(c"__CFBag", None, false);
        crate::base::note_type_class(class);
        objc::class::ptr(class) as usize
    });
    unsafe { &*(class as *const objc::class::Class) }
}

/// # Safety
/// `object` is null or a live CoreFoundation reference.
pub unsafe fn contents<'a>(object: CFTypeRef) -> Option<&'a mut Bag> {
    unsafe { crate::boxed::contents(object, class()) }
}

pub unsafe extern "C" fn CFBagGetTypeID() -> CFTypeID {
    crate::base::type_id_of(class())
}

pub unsafe extern "C" fn CFBagCreateMutable(
    _allocator: CFAllocatorRef,
    _capacity: CFIndex,
    callbacks: *const KeyCallBacks,
) -> CFTypeRef {
    let policy = unsafe { Policy::from_key(callbacks) };
    crate::boxed::make(
        class(),
        Bag {
            entries: DictionaryContents::new(policy, Policy::NONE, true),
            count: 0,
            mutations: 0,
        },
    )
}

pub unsafe extern "C" fn CFBagAddValue(bag: CFTypeRef, value: CFTypeRef) {
    if let Some(bag) = unsafe { contents(bag) } {
        bag.add(value);
    }
}

pub unsafe extern "C" fn CFBagRemoveValue(bag: CFTypeRef, value: CFTypeRef) {
    if let Some(bag) = unsafe { contents(bag) } {
        bag.remove(value);
    }
}

pub unsafe extern "C" fn CFBagRemoveAllValues(bag: CFTypeRef) {
    if let Some(bag) = unsafe { contents(bag) } {
        bag.clear();
    }
}

pub unsafe extern "C" fn CFBagGetCount(bag: CFTypeRef) -> CFIndex {
    unsafe { contents(bag) }.map_or(0, |bag| bag.count as CFIndex)
}

pub unsafe extern "C" fn CFBagGetCountOfValue(bag: CFTypeRef, value: CFTypeRef) -> CFIndex {
    unsafe { contents(bag) }.map_or(0, |bag| bag.count_of(value) as CFIndex)
}

pub unsafe extern "C" fn CFBagGetValue(bag: CFTypeRef, value: CFTypeRef) -> CFTypeRef {
    unsafe { contents(bag) }.map_or(std::ptr::null(), |bag| bag.member(value))
}

pub unsafe extern "C" fn CFBagGetValues(bag: CFTypeRef, output: *mut CFTypeRef) {
    if let Some(bag) = unsafe { contents(bag) } {
        let mut at = 0;
        for (key, count) in bag.entries.entries() {
            for _ in 0..*count as usize {
                // SAFETY: the caller provides CFBagGetCount writable entries.
                unsafe { output.add(at).write(*key) };
                at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{api, callbacks, string};

    #[test]
    fn multiplicities_keep_one_canonical_retained_member() {
        crate::bootstrap();
        let a = string::from_bytes(b"same", false);
        let equal = string::from_bytes(b"same", false);
        let b = string::from_bytes(b"other", false);
        unsafe {
            let bag = CFBagCreateMutable(std::ptr::null(), 0, &callbacks::TYPE_KEY_CALLBACKS);
            assert_eq!(api::CFGetTypeID(bag), CFBagGetTypeID());
            CFBagAddValue(bag, a);
            CFBagAddValue(bag, equal);
            CFBagAddValue(bag, b);
            assert_eq!(CFBagGetCount(bag), 3);
            assert_eq!(contents(bag).unwrap().unique_count(), 2);
            assert_eq!(CFBagGetValue(bag, equal), a);
            assert_eq!(api::CFGetRetainCount(a), 2);
            assert_eq!(api::CFGetRetainCount(equal), 1);
            let mut values = [std::ptr::null(); 3];
            CFBagGetValues(bag, values.as_mut_ptr());
            assert_eq!(values.iter().filter(|value| **value == a).count(), 2);
            CFBagRemoveValue(bag, equal);
            assert_eq!(CFBagGetCountOfValue(bag, a), 1);
            assert_eq!(api::CFGetRetainCount(a), 2);
            CFBagRemoveValue(bag, a);
            assert_eq!(api::CFGetRetainCount(a), 1);
            CFBagRemoveAllValues(bag);
            assert_eq!(CFBagGetCount(bag), 0);
            assert_eq!(api::CFGetRetainCount(b), 1);
            for value in [bag, a, equal, b] {
                api::CFRelease(value);
            }
        }
    }
}
