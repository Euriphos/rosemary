use std::ffi::c_void;

use super::*;

const PROGRAM: &[u8] = b"\0\0\0\x03\x04\0\x19\x29\x75\0";

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Allocate(usize),
    Free(usize, bool, bool),
    Data(bool, bool),
}

#[derive(Default)]
struct Trace {
    allocations: Vec<(*mut c_void, usize)>,
    events: Vec<Event>,
    calls: usize,
    fail_at: usize,
    context: *mut Context,
    reenter: bool,
}

unsafe extern "C" fn allocate(size: usize, opaque: *mut c_void) -> *mut c_void {
    unsafe {
        let trace = &mut *opaque.cast::<Trace>();
        trace.events.push(Event::Allocate(size));
        trace.calls += 1;
        if trace.calls == trace.fail_at {
            return std::ptr::null_mut();
        }
        let memory = libc::malloc(size);
        std::ptr::write_bytes(memory.cast::<u8>(), 0xcc, size);
        trace.allocations.push((memory, size));
        memory
    }
}

unsafe extern "C" fn release(memory: *mut c_void, opaque: *mut c_void) {
    unsafe {
        let trace = &mut *opaque.cast::<Trace>();
        let index = trace.allocations.iter().position(|&(p, _)| p == memory);
        let size = match index {
            Some(index) => trace.allocations.remove(index).1,
            None if memory.is_null() => 0,
            None => panic!("unknown Match allocation"),
        };
        let context = trace.context;
        let (packed, working) = if context.is_null() {
            (false, false)
        } else {
            (!(*context).data.is_null(), !(*context).working.is_null())
        };
        trace.events.push(Event::Free(size, packed, working));
        libc::free(memory);
    }
}

unsafe extern "C" fn release_data(_memory: *mut c_void, opaque: *mut c_void) {
    unsafe {
        let trace = &mut *opaque.cast::<Trace>();
        trace.events.push(Event::Data(
            !(*trace.context).data.is_null(),
            !(*trace.context).working.is_null(),
        ));
    }
}

unsafe fn context(trace: *mut Trace) -> *mut Context {
    unsafe {
        let mut context = std::ptr::null_mut();
        assert_eq!(
            init(
                &raw mut context,
                Some(allocate),
                Some(release),
                trace.cast()
            ),
            0
        );
        (*trace).context = context;
        context
    }
}

#[test]
fn initialization_failure_leaves_the_output_untouched() {
    let mut trace = Trace {
        fail_at: 1,
        ..Default::default()
    };
    let sentinel = std::ptr::dangling_mut::<Context>();
    let mut output = sentinel;
    assert_eq!(
        unsafe {
            init(
                &raw mut output,
                Some(allocate),
                Some(release),
                (&raw mut trace).cast(),
            )
        },
        -4
    );
    assert_eq!(output, sentinel);
    assert_eq!(trace.events, [Event::Allocate(72)]);
}

#[test]
fn a_partial_allocator_pair_is_ignored() {
    for (allocate, release) in [
        (Some(allocate as Allocate), None),
        (None, Some(release as Release)),
    ] {
        let mut trace = Trace::default();
        let mut output = std::ptr::null_mut();
        unsafe {
            assert_eq!(
                init(&raw mut output, allocate, release, (&raw mut trace).cast()),
                0
            );
            assert_eq!((*output).flags, 1);
            assert_eq!((*output).reserved, 0);
            assert!((*output).data.is_null());
            free(output);
        }
        assert!(trace.events.is_empty());
    }
}

#[test]
fn unpack_borrows_data_and_releases_only_its_own_storage() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(
            packed::unpack(PROGRAM.as_ptr(), PROGRAM.len(), context, None),
            0
        );
        assert_eq!((*context).data, PROGRAM.as_ptr());
        assert_eq!((*context).length, PROGRAM.len());
        assert_eq!((*(*context).working).code, PROGRAM.as_ptr().add(6));
        assert_eq!((*(*context).working).length, 4);
        free(context);
    }
    assert!(trace.allocations.is_empty());
    assert_eq!(
        trace.events,
        [
            Event::Allocate(72),
            Event::Allocate(4),
            Event::Free(4, false, false),
            Event::Allocate(24),
            Event::Free(24, true, true),
            Event::Free(72, true, true),
        ]
    );
}

#[test]
fn failed_replacement_releases_the_old_program_before_validating() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(
            packed::unpack(PROGRAM.as_ptr(), PROGRAM.len(), context, Some(release_data)),
            0
        );
        trace.events.clear();
        assert_eq!(
            packed::unpack(std::ptr::null(), 0, context, Some(release_data)),
            -1
        );
        assert!((*context).working.is_null());
        assert!((*context).data.is_null());
        assert!((*context).data_release.is_none());
        assert_eq!((*context).length, PROGRAM.len());
        free(context);
    }
    assert_eq!(
        trace.events,
        [
            Event::Free(24, true, true),
            Event::Data(true, false),
            Event::Free(72, false, false)
        ]
    );
    assert!(trace.allocations.is_empty());
}

#[test]
fn allocation_failures_preserve_the_native_cleanup_order() {
    for fail_at in [2, 3] {
        let mut trace = Trace {
            fail_at,
            ..Default::default()
        };
        unsafe {
            let context = context(&raw mut trace);
            assert_eq!(
                packed::unpack(PROGRAM.as_ptr(), PROGRAM.len(), context, Some(release_data)),
                -4
            );
            assert!((*context).data.is_null());
            assert!((*context).working.is_null());
            free(context);
        }
        assert!(trace.allocations.is_empty());
        let expected = if fail_at == 2 {
            vec![
                Event::Allocate(72),
                Event::Allocate(4),
                Event::Free(72, false, false),
            ]
        } else {
            vec![
                Event::Allocate(72),
                Event::Allocate(4),
                Event::Free(4, false, false),
                Event::Allocate(24),
                Event::Free(72, false, false),
            ]
        };
        assert_eq!(trace.events, expected);
    }
}

#[test]
fn native_layout_nfas_release_shared_payloads_once() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        let nfa = super::allocate(context, size_of::<Nfa>() + 2 * size_of::<Node>()).cast::<Nfa>();
        std::ptr::write_bytes(
            nfa.cast::<u8>(),
            0,
            size_of::<Nfa>() + 2 * size_of::<Node>(),
        );
        (*nfa).count = 2;
        (*nfa).capacity = 2;
        let payload = super::allocate(context, 8).cast::<u32>();
        payload.write(2);
        let nodes = nfa.add(1).cast::<Node>();
        (*nodes).kind = 17;
        (*nodes).payload = payload as usize;
        (*nodes.add(1)).kind = 52;
        (*nodes.add(1)).payload = payload as usize;
        (*context).nfa = nfa;
        trace.events.clear();
        free(context);
    }
    assert!(trace.allocations.is_empty());
    assert_eq!(
        trace.events,
        [
            Event::Free(8, false, false),
            Event::Free(72, false, false),
            Event::Free(72, false, false)
        ]
    );
}

#[test]
fn independent_contexts_can_validate_concurrently() {
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..100 {
                    let mut context = std::ptr::null_mut();
                    unsafe {
                        assert_eq!(init(&raw mut context, None, None, std::ptr::null_mut()), 0);
                        assert_eq!(
                            packed::unpack(PROGRAM.as_ptr(), PROGRAM.len(), context, None),
                            0
                        );
                        free(context);
                    }
                }
            });
        }
    });
}

#[test]
fn compiler_builds_native_literal_and_accept_nodes() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, b"a".as_ptr(), 1, 7), 0);
        let nfa = (*context).nfa;
        assert_eq!((*nfa).root, 1);
        assert_eq!((*nfa).count, 4);
        assert_eq!((*nfa).capacity, 12);
        let nodes = nfa.add(1).cast::<Node>();
        assert_eq!(
            (0..4).map(|i| (*nodes.add(i)).kind).collect::<Vec<_>>(),
            [48, 38, 16, 34]
        );
        assert_eq!((*nodes.add(2)).next, 3);
        assert_eq!((*nodes.add(2)).payload as u8, b'a');
        assert_eq!((*nodes.add(3)).payload as u32, 7);
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn empty_source_preserves_the_native_double_accept_order() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, std::ptr::null(), 0, 7), 0);
        let nfa = (*context).nfa;
        assert_eq!((*nfa).count, 5);
        let nodes = nfa.add(1).cast::<Node>();
        assert_eq!((*nodes.add(3)).kind, 34);
        assert_eq!((*nodes.add(3)).payload as u32, u32::MAX);
        assert_eq!((*nodes.add(3)).next, 4);
        assert_eq!((*nodes.add(4)).payload as u32, 7);
        free(context);
    }
}

#[test]
fn compiler_normalizes_reversed_class_ranges_in_owned_payloads() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, b"[z-a]".as_ptr(), 5, 1), 0);
        let nodes = (*context).nfa.add(1).cast::<Node>();
        let payload = (*nodes.add(2)).payload as *const u8;
        assert_eq!((*nodes.add(2)).kind, 52);
        assert_eq!(
            std::slice::from_raw_parts(payload, 10),
            &[1, 0, 0, 0, 2, 0, 0, 0, b'a', b'z']
        );
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn byte_patterns_include_nul_without_string_termination() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, b"a\0b".as_ptr(), 3, 1), 0);
        let nodes = (*context).nfa.add(1).cast::<Node>();
        assert_eq!((*nodes.add(3)).kind, 16);
        assert_eq!((*nodes.add(3)).payload as u8, 0);
        free(context);
    }
}

#[test]
fn failed_compile_keeps_the_existing_graph_and_packed_cache() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, b"old".as_ptr(), 3, 1), 0);
        assert_eq!(
            packed::unpack(PROGRAM.as_ptr(), PROGRAM.len(), context, None),
            0
        );
        let nfa = (*context).nfa;
        let working = (*context).working;
        assert_eq!(compiler::compile(context, b"(".as_ptr(), 1, 1), -5);
        assert_eq!((*context).nfa, nfa);
        assert_eq!((*context).working, working);
        assert_eq!((*context).data, PROGRAM.as_ptr());
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn exhausted_native_operator_stack_cannot_overrun_the_arena() {
    let mut trace = Trace::default();
    let mut bytes = vec![b'('; 40];
    bytes.push(b'a');
    bytes.extend([b')'; 40]);
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(
            compiler::compile(context, bytes.as_ptr(), bytes.len(), 1),
            -1
        );
        assert!((*context).nfa.is_null());
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn pack_emits_native_bytes_and_reuses_the_cached_program() {
    const EXPECTED: &[u8] = b"\0\0\0\x03\x0b\0\x2f\x07\0\x02a\x75\0\x09\x0a\0\0";
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(compiler::compile(context, b"a".as_ptr(), 1, 7), 0);
        let mut data = std::ptr::null();
        let mut length = 0;
        assert_eq!(packer::pack(context, &raw mut data, &raw mut length), 0);
        assert_eq!(std::slice::from_raw_parts(data, length), EXPECTED);
        let events = trace.events.len();
        assert_eq!(
            packer::pack(context, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        assert_eq!(trace.events.len(), events);
        assert_eq!((*context).data, data);
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn missing_graph_does_not_touch_pack_outputs() {
    unsafe {
        let mut context = std::ptr::null_mut();
        assert_eq!(init(&raw mut context, None, None, std::ptr::null_mut()), 0);
        let sentinel = std::ptr::dangling::<u8>();
        let mut data = sentinel;
        let mut length = 123;
        assert_eq!(packer::pack(context, &raw mut data, &raw mut length), -3);
        assert_eq!(data, sentinel);
        assert_eq!(length, 123);
        free(context);
    }
}

#[test]
fn pack_allocation_failures_preserve_outputs_and_allow_a_null_empty_pool() {
    for failed_pack_allocation in 1..=4 {
        let mut trace = Trace::default();
        unsafe {
            let context = context(&raw mut trace);
            assert_eq!(compiler::compile(context, b"a".as_ptr(), 1, 7), 0);
            trace.fail_at = trace.calls + failed_pack_allocation;
            let sentinel = std::ptr::dangling::<u8>();
            let mut data = sentinel;
            let mut length = 123;
            let status = packer::pack(context, &raw mut data, &raw mut length);
            if failed_pack_allocation == 3 {
                assert_eq!(status, 0);
                assert_eq!(length, 17);
            } else {
                assert_eq!(status, -4);
                assert_eq!(data, sentinel);
                assert_eq!(length, 123);
                assert!((*context).working.is_null());
            }
            free(context);
        }
        assert!(trace.allocations.is_empty());
    }
}

unsafe extern "C" fn reentrant_allocate(size: usize, opaque: *mut c_void) -> *mut c_void {
    let memory = unsafe { allocate(size, opaque) };
    let context = unsafe {
        let trace = &mut *opaque.cast::<Trace>();
        if trace.reenter && size == 24 {
            trace.reenter = false;
            trace.context
        } else {
            std::ptr::null_mut()
        }
    };
    if !context.is_null() {
        assert_eq!(
            unsafe { packer::pack(context, std::ptr::null_mut(), std::ptr::null_mut()) },
            0
        );
    }
    memory
}

#[test]
fn reentrant_pack_publishes_one_program_and_releases_the_loser() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        (*context).allocate = reentrant_allocate;
        assert_eq!(compiler::compile(context, b"a".as_ptr(), 1, 7), 0);
        trace.reenter = true;
        let mut data = std::ptr::null();
        let mut length = 0;
        assert_eq!(packer::pack(context, &raw mut data, &raw mut length), 0);
        assert!(!trace.reenter);
        assert_eq!(length, 17);
        assert_eq!(trace.allocations.len(), 4);
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn pack_and_unpack_share_the_same_borrowed_program_format() {
    unsafe {
        let mut source = std::ptr::null_mut();
        let mut destination = std::ptr::null_mut();
        assert_eq!(init(&raw mut source, None, None, std::ptr::null_mut()), 0);
        assert_eq!(
            init(&raw mut destination, None, None, std::ptr::null_mut()),
            0
        );
        assert_eq!(compiler::compile(source, b"(ab|c)+".as_ptr(), 7, 7), 0);
        let mut data = std::ptr::null();
        let mut length = 0;
        assert_eq!(packer::pack(source, &raw mut data, &raw mut length), 0);
        assert_eq!(packed::unpack(data, length, destination, None), 0);
        assert_eq!((*destination).data, data);
        free(destination);
        free(source);
    }
}

#[test]
fn copy_creates_independent_class_payloads() {
    let mut trace = Trace::default();
    unsafe {
        let source = context(&raw mut trace);
        assert_eq!(compiler::compile(source, b"[a-z]".as_ptr(), 5, 7), 0);
        let destination = context(&raw mut trace);
        assert_eq!(copy::copy(destination, source), 0);
        let a = (*source).nfa.add(1).cast::<Node>();
        let b = (*destination).nfa.add(1).cast::<Node>();
        assert_ne!((*source).nfa, (*destination).nfa);
        assert_ne!((*a.add(2)).payload, (*b.add(2)).payload);
        assert_eq!((*(*destination).nfa).context, destination);
        trace.context = source;
        free(source);
        trace.context = destination;
        assert_eq!(
            packer::pack(destination, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        free(destination);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn combine_appends_a_relocated_graph_under_a_split() {
    let mut trace = Trace::default();
    unsafe {
        let left = context(&raw mut trace);
        let right = context(&raw mut trace);
        let destination = context(&raw mut trace);
        assert_eq!(compiler::compile(left, b"a".as_ptr(), 1, 1), 0);
        assert_eq!(compiler::compile(right, b"b".as_ptr(), 1, 2), 0);
        assert_eq!(copy::combine(destination, left, right), 0);
        let nfa = (*destination).nfa;
        assert_eq!((*nfa).count, 9);
        assert_eq!((*nfa).root, 4);
        let nodes = nfa.add(1).cast::<Node>();
        assert_eq!((*nodes.add(4)).kind, 38);
        assert_eq!((*nodes.add(4)).next, 1);
        assert_eq!((*nodes.add(4)).payload as u32, 6);
        assert_eq!((*nodes.add(7)).next, 8);
        for context in [destination, left, right] {
            trace.context = context;
            free(context);
        }
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn combine_preserves_the_native_copied_packed_cache() {
    let mut trace = Trace::default();
    unsafe {
        let left = context(&raw mut trace);
        let right = context(&raw mut trace);
        let destination = context(&raw mut trace);
        assert_eq!(compiler::compile(left, b"a".as_ptr(), 1, 1), 0);
        assert_eq!(compiler::compile(right, b"b".as_ptr(), 1, 2), 0);
        assert_eq!(
            packer::pack(left, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        assert_eq!(copy::combine(destination, left, right), 0);
        assert_eq!((*(*destination).nfa).count, 9);
        assert_ne!((*destination).data, (*left).data);
        let before = trace.events.len();
        assert_eq!(
            packer::pack(destination, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        assert_eq!(trace.events.len(), before);
        assert_eq!(
            std::slice::from_raw_parts((*destination).data, (*destination).length),
            std::slice::from_raw_parts((*left).data, (*left).length)
        );
        for context in [destination, left, right] {
            trace.context = context;
            free(context);
        }
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn combine_accepts_self_aliasing_and_optional_sources() {
    let mut trace = Trace::default();
    unsafe {
        let context = context(&raw mut trace);
        assert_eq!(
            copy::combine(context, std::ptr::null(), std::ptr::null()),
            0
        );
        assert_eq!(copy::combine(std::ptr::null_mut(), context, context), -1);
        assert_eq!(compiler::compile(context, b"[a-z]".as_ptr(), 5, 1), 0);
        assert_eq!(copy::combine(context, context, std::ptr::null()), 0);
        assert_eq!((*(*context).nfa).count, 9);
        free(context);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn copy_failure_clears_the_native_dangling_packed_pointer() {
    let mut trace = Trace::default();
    unsafe {
        let source = context(&raw mut trace);
        let destination = context(&raw mut trace);
        assert_eq!(compiler::compile(source, b"a".as_ptr(), 1, 1), 0);
        assert_eq!(
            packer::pack(source, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        trace.fail_at = trace.calls + 2;
        assert_eq!(copy::copy(destination, source), -4);
        assert!((*destination).data.is_null());
        assert!((*destination).data_release.is_none());
        assert!((*destination).working.is_null());
        trace.context = destination;
        free(destination);
        trace.context = source;
        free(source);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn invalid_copy_destination_still_adopts_source_flags_first() {
    let mut trace = Trace::default();
    unsafe {
        let source = context(&raw mut trace);
        let destination = context(&raw mut trace);
        (*source).flags = 0;
        assert_eq!(compiler::compile(destination, b"x".as_ptr(), 1, 1), 0);
        let old = (*destination).nfa;
        assert_eq!(copy::copy(destination, source), -3);
        assert_eq!((*destination).flags, 0);
        assert_eq!((*destination).nfa, old);
        for context in [destination, source] {
            trace.context = context;
            free(context);
        }
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn execution_without_captures_returns_tag_and_numeric_input_extent() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        assert_eq!(compiler::compile(ctx, b"a".as_ptr(), 1, 7), 0);
        for (query, expected) in [(b"zza".as_slice(), 7), (b"zzz".as_slice(), 0)] {
            let mut span = [
                query.as_ptr() as usize,
                query.as_ptr() as usize + query.len(),
            ];
            let mut tag = -99;
            assert_eq!(
                executor::execute(ctx, &raw mut span, std::ptr::null_mut(), &raw mut tag),
                0
            );
            assert_eq!(tag, expected);
            assert_eq!(span, [0, query.len()]);
        }
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn execution_returns_only_the_captures_reached_by_the_winning_branch() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        (*ctx).flags = 0;
        assert_eq!(compiler::compile(ctx, b"(a)(b)".as_ptr(), 6, 7), 0);
        let query = b"abc";
        let begin = query.as_ptr() as usize;
        let mut spans = [[begin, begin + query.len()]; 4];
        let mut count = 4;
        let mut tag = -99;
        assert_eq!(
            executor::execute(ctx, spans.as_mut_ptr(), &raw mut count, &raw mut tag),
            0
        );
        assert_eq!((tag, count), (7, 3));
        assert_eq!(
            spans[..3],
            [
                [begin, begin + 2],
                [begin, begin + 1],
                [begin + 1, begin + 2]
            ]
        );
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn invalid_capture_count_returns_before_packing_or_writing_outputs() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        assert_eq!(compiler::compile(ctx, b"a".as_ptr(), 1, 7), 0);
        let calls = trace.calls;
        for mut count in [0, 256] {
            let mut span = [123, 456];
            let mut tag = -99;
            assert_eq!(
                executor::execute(ctx, &raw mut span, &raw mut count, &raw mut tag),
                -3
            );
            assert_eq!(span, [123, 456]);
            assert_eq!(tag, -99);
            assert_eq!(trace.calls, calls);
            assert!((*ctx).working.is_null());
        }
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn initial_execution_workspace_failure_preserves_the_input_and_tag() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        assert_eq!(compiler::compile(ctx, b"a".as_ptr(), 1, 7), 0);
        assert_eq!(
            packer::pack(ctx, std::ptr::null_mut(), std::ptr::null_mut()),
            0
        );
        trace.fail_at = trace.calls + 1;
        let mut spans = [[123, 456]; 16];
        let mut count = 16;
        let mut tag = -99;
        assert_eq!(
            executor::execute(ctx, spans.as_mut_ptr(), &raw mut count, &raw mut tag),
            -4
        );
        assert_eq!(spans, [[123, 456]; 16]);
        assert_eq!((count, tag), (16, -99));
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn packed_fork_checks_the_fallthrough_before_explicit_branches() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        let data = b"\0\0\0\x03\x07\0\x2f\x05\0\x75\0\x85\0";
        assert_eq!(packed::unpack(data.as_ptr(), data.len(), ctx, None), 0);
        let query = b"";
        let mut span = [query.as_ptr() as usize; 2];
        let mut tag = -99;
        assert_eq!(
            executor::execute(ctx, &raw mut span, std::ptr::null_mut(), &raw mut tag),
            0
        );
        assert_eq!(tag, 7);
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}

#[test]
fn optimized_range_repeats_then_continues_at_the_first_nonmember() {
    let mut trace = Trace::default();
    unsafe {
        let ctx = context(&raw mut trace);
        let data = b"\0\0\0\x03\x07\0\x1daz\x02!\x75\0";
        assert_eq!(packed::unpack(data.as_ptr(), data.len(), ctx, None), 0);
        for (query, expected) in [(b"abc!".as_slice(), 7), (b"A!".as_slice(), 0)] {
            let mut span = [
                query.as_ptr() as usize,
                query.as_ptr() as usize + query.len(),
            ];
            let mut tag = -99;
            assert_eq!(
                executor::execute(ctx, &raw mut span, std::ptr::null_mut(), &raw mut tag),
                0
            );
            assert_eq!(tag, expected);
        }
        free(ctx);
    }
    assert!(trace.allocations.is_empty());
}
