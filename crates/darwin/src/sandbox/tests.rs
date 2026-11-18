use std::cell::RefCell;

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Allocate(usize, u64, bool),
    Reallocate(usize, usize, u64, bool),
    Free(usize),
}

#[derive(Default)]
struct Trace {
    blocks: Vec<(*mut c_void, usize)>,
    events: Vec<Event>,
    calls: usize,
    fail_at: usize,
}

thread_local! {
    static TRACE: RefCell<Trace> = RefCell::new(Trace::default());
}

fn reset(fail_at: usize) {
    TRACE.with_borrow_mut(|trace| {
        assert!(trace.blocks.is_empty());
        *trace = Trace {
            fail_at,
            ..Default::default()
        };
    });
}

unsafe extern "C" fn allocate(size: usize, tag: u64) -> *mut c_void {
    TRACE.with_borrow_mut(|trace| {
        trace.calls += 1;
        let success = trace.calls != trace.fail_at;
        trace.events.push(Event::Allocate(size, tag, success));
        if !success {
            crate::errno::set(libc::ENOMEM);
            return std::ptr::null_mut();
        }
        let data = unsafe { libc::malloc(size) };
        assert!(!data.is_null());
        unsafe { std::ptr::write_bytes(data.cast::<u8>(), 0xcc, size) };
        trace.blocks.push((data, size));
        data
    })
}

unsafe extern "C" fn reallocate(data: *mut c_void, size: usize, tag: u64) -> *mut c_void {
    TRACE.with_borrow_mut(|trace| {
        let index = trace.blocks.iter().position(|&(p, _)| p == data).unwrap();
        let old_size = trace.blocks[index].1;
        trace.calls += 1;
        let success = trace.calls != trace.fail_at;
        trace
            .events
            .push(Event::Reallocate(old_size, size, tag, success));
        if !success {
            crate::errno::set(libc::ENOMEM);
            return std::ptr::null_mut();
        }
        let replacement = unsafe { libc::malloc(size) };
        assert!(!replacement.is_null());
        unsafe {
            std::ptr::write_bytes(replacement.cast::<u8>(), 0xcc, size);
            std::ptr::copy_nonoverlapping(
                data.cast::<u8>(),
                replacement.cast::<u8>(),
                old_size.min(size),
            );
            libc::free(data);
        }
        trace.blocks[index] = (replacement, size);
        replacement
    })
}

unsafe extern "C" fn release(data: *mut c_void) {
    TRACE.with_borrow_mut(|trace| {
        let size = if data.is_null() {
            0
        } else {
            let index = trace.blocks.iter().position(|&(p, _)| p == data).unwrap();
            trace.blocks.remove(index).1
        };
        trace.events.push(Event::Free(size));
        unsafe { libc::free(data) };
    });
}

const TEST_HEAP: Heap = Heap {
    allocate,
    reallocate,
    release,
};

#[test]
fn constructor_failure_releases_only_its_owned_storage() {
    for failure in [1, 2] {
        reset(failure);
        crate::errno::set(libc::EDOM);
        assert!(unsafe { create_with(&TEST_HEAP) }.is_null());
        assert_eq!(crate::errno::get(), libc::ENOMEM);
        TRACE.with_borrow(|trace| {
            assert!(trace.blocks.is_empty());
            let expected = if failure == 1 {
                vec![Event::Allocate(24, 0x0108_0040_468f_112e, false)]
            } else {
                vec![
                    Event::Allocate(24, 0x0108_0040_468f_112e, true),
                    Event::Allocate(16, 0x0001_0040_b8f8_6a93, false),
                    Event::Free(24),
                ]
            };
            assert_eq!(trace.events, expected);
        });
    }
}

#[test]
fn growth_failure_preserves_the_existing_array_and_can_be_retried() {
    reset(3);
    unsafe {
        let params = create_with(&TEST_HEAP);
        assert!(!params.is_null());
        assert_eq!(
            set_with(&TEST_HEAP, params, c"a".as_ptr(), c"first".as_ptr()),
            0
        );
        let old = (*params).data;
        assert_eq!(
            set_with(&TEST_HEAP, params, c"b".as_ptr(), c"second".as_ptr()),
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOMEM);
        assert_eq!(
            ((*params).count, (*params).capacity, (*params).data),
            (2, 2, old)
        );
        assert_eq!(old.read(), c"a".as_ptr());
        assert_eq!(old.add(1).read(), c"first".as_ptr());
        assert_eq!(
            set_with(&TEST_HEAP, params, c"b".as_ptr(), c"second".as_ptr()),
            0
        );
        assert_eq!(((*params).count, (*params).capacity), (4, 4));
        assert_eq!((*params).data.read(), c"a".as_ptr());
        assert_eq!((*params).data.add(3).read(), c"second".as_ptr());
        free_parameters_with(&TEST_HEAP, params);
    }
    TRACE.with_borrow(|trace| {
        assert!(trace.blocks.is_empty());
        assert_eq!(
            trace.events,
            vec![
                Event::Allocate(24, 0x0108_0040_468f_112e, true),
                Event::Allocate(16, 0x0001_0040_b8f8_6a93, true),
                Event::Reallocate(16, 32, 0x0001_0040_4369_13f5, false),
                Event::Reallocate(16, 32, 0x0001_0040_4369_13f5, true),
                Event::Free(32),
                Event::Free(24),
            ]
        );
    });
}

#[test]
fn replacing_a_value_retains_the_borrowed_key_and_observes_later_mutation() {
    reset(0);
    unsafe {
        let params = create_with(&TEST_HEAP);
        let mut key = [b'a', 0];
        assert_eq!(
            set_with(&TEST_HEAP, params, key.as_ptr().cast(), c"first".as_ptr()),
            0
        );
        assert_eq!(
            set_with(&TEST_HEAP, params, c"a".as_ptr(), c"second".as_ptr()),
            0
        );
        assert_eq!((*params).data.read(), key.as_ptr().cast());
        assert_eq!((*params).data.add(1).read(), c"second".as_ptr());
        assert_eq!(((*params).count, (*params).capacity), (2, 2));
        key[0] = b'b';
        assert_eq!(
            set_with(&TEST_HEAP, params, c"a".as_ptr(), c"first".as_ptr()),
            0
        );
        assert_eq!(((*params).count, (*params).capacity), (4, 4));
        assert_eq!((*params).data.read(), key.as_ptr().cast());
        free_parameters_with(&TEST_HEAP, params);
    }
    TRACE.with_borrow(|trace| assert!(trace.blocks.is_empty()));
}

#[test]
fn null_strings_fail_before_reading_the_container_and_null_frees_do_nothing() {
    reset(0);
    unsafe {
        for (key, value) in [
            (std::ptr::null(), c"value".as_ptr()),
            (c"key".as_ptr(), std::ptr::null()),
        ] {
            assert_eq!(set_with(&TEST_HEAP, std::ptr::null_mut(), key, value), -1);
            assert_eq!(crate::errno::get(), libc::EINVAL);
        }
        free_parameters_with(&TEST_HEAP, std::ptr::null_mut());
        free_profile_with(&TEST_HEAP, std::ptr::null_mut());
    }
    TRACE.with_borrow(|trace| assert!(trace.events.is_empty()));
}

#[test]
fn profile_cleanup_frees_name_data_and_container_in_order() {
    for with_name in [false, true] {
        for with_data in [false, true] {
            reset(0);
            unsafe {
                let profile = allocate(24, 0).cast::<Profile>();
                let name = if with_name {
                    allocate(8, 0)
                } else {
                    std::ptr::null_mut()
                };
                let data = if with_data {
                    allocate(16, 0)
                } else {
                    std::ptr::null_mut()
                };
                profile.write(Profile {
                    name: name.cast(),
                    data: data.cast(),
                    length: 123,
                });
                let before = TRACE.with_borrow(|trace| trace.events.len());
                free_profile_with(&TEST_HEAP, profile);
                TRACE.with_borrow(|trace| {
                    assert!(trace.blocks.is_empty());
                    assert_eq!(
                        trace.events[before..],
                        [
                            Event::Free(if with_name { 8 } else { 0 }),
                            Event::Free(if with_data { 16 } else { 0 }),
                            Event::Free(24)
                        ]
                    );
                });
            }
        }
    }
}
