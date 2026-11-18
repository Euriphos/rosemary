use std::ffi::c_int;

use super::{Allocate, Context, Nfa, Node, Packed, Release};

unsafe fn free_nodes(
    nodes: *mut Node,
    count: usize,
    release: Release,
    opaque: *mut std::ffi::c_void,
) {
    unsafe {
        for index in 0..count {
            let node = nodes.add(index);
            if super::SHARED_PAYLOAD_TYPES.contains(&(*node).kind) {
                let refs = (*node).payload as *mut u32;
                let next = refs.read().wrapping_sub(1);
                refs.write(next);
                if next == 0 {
                    crate::call_as_darwin!(release(refs.cast(), opaque));
                }
            }
        }
    }
}

unsafe fn copy_nodes(
    destination: *mut Nfa,
    root: *mut u32,
    source: *const Nfa,
    allocate: Allocate,
    release: Release,
    opaque: *mut std::ffi::c_void,
) -> c_int {
    unsafe {
        if (*source).capacity == 0 {
            return -4;
        }
        let base = (*destination).count as usize;
        let count = (*source).count as usize;
        if base
            .checked_add(count)
            .is_none_or(|n| n > (*destination).capacity as usize + 1)
        {
            return -1;
        }
        let from = source.add(1).cast::<Node>();
        let to = destination.add(1).cast::<Node>().add(base);
        for index in 0..count {
            let node = from.add(index);
            let target = to.add(index);
            std::ptr::copy_nonoverlapping(node, target, 1);
            let payload = (*node).payload as *const u8;
            let bytes = match (*node).kind {
                17 | 52 => Some(payload.add(4).cast::<u32>().read() as usize),
                18 => Some(8 * payload.add(6).read() as usize),
                39 => Some(4 * payload.add(4).cast::<u32>().read() as usize),
                // FIXME (ACCURACY): Native shallow-copies this owned payload without a retain.
                54 => {
                    free_nodes(to, index, release, opaque);
                    return -3;
                }
                _ => None,
            };
            if let Some(bytes) = bytes {
                let copied = crate::call_as_darwin!(allocate(bytes + 8, opaque)).cast::<u8>();
                if copied.is_null() {
                    free_nodes(to, index, release, opaque);
                    return -4;
                }
                (*target).payload = copied as usize;
                std::ptr::copy_nonoverlapping(payload, copied, bytes + 8);
                copied.cast::<u32>().write(1);
            }
        }
        (*destination).count = (*destination).count.wrapping_add(count as u32);
        if base != 0 {
            for index in 0..count {
                let node = to.add(index);
                if (*node).next != u32::MAX {
                    (*node).next = (*node).next.wrapping_add(base as u32);
                }
                if (*node).kind == 38 {
                    let branch = node.cast::<u8>().add(8).cast::<u32>();
                    let value = branch.read();
                    if value != u32::MAX {
                        branch.write(value.wrapping_add(base as u32));
                    }
                }
            }
        }
        root.write((*source).root.wrapping_add(base as u32));
    }
    0
}

unsafe fn copy_nfa(
    output: *mut *mut Nfa,
    source: *const Nfa,
    allocate: Allocate,
    release: Release,
    opaque: *mut std::ffi::c_void,
    extra: u32,
) -> c_int {
    unsafe {
        let Some(capacity) = (*source).capacity.checked_add(extra) else {
            return -3;
        };
        let bytes = 16 * capacity as usize + 56;
        let copied = crate::call_as_darwin!(allocate(bytes, opaque)).cast::<Nfa>();
        if copied.is_null() {
            return -4;
        }
        (*copied).context = (*source).context;
        (*copied).count = 0;
        (*copied).capacity = capacity;
        (*copied).auxiliary = [0; 2];
        (*copied).reserved = 0;
        let mut root = 0;
        let status = copy_nodes(copied, &raw mut root, source, allocate, release, opaque);
        if status != 0 {
            crate::call_as_darwin!(release(copied.cast(), opaque));
            return status;
        }
        (*copied).root = root;
        (*copied).context = std::ptr::null_mut();
        output.write(copied);
    }
    0
}

pub unsafe extern "C" fn copy(destination: *mut Context, source: *const Context) -> c_int {
    unsafe {
        (*destination).flags = (*source).flags;
        (*destination).allocate = (*source).allocate;
        (*destination).release = (*source).release;
        (*destination).opaque = (*source).opaque;
        if !(*destination).data.is_null()
            || !(*destination).nfa.is_null()
            || !(*destination).working.is_null()
        {
            return -3;
        }
        if !(*source).data.is_null() {
            let data = super::allocate(destination, (*source).length).cast::<u8>();
            (*destination).data = data;
            if data.is_null() {
                return -4;
            }
            (*destination).length = (*source).length;
            (*destination).data_release = Some((*destination).release);
            std::ptr::copy_nonoverlapping((*source).data, data, (*source).length);
            if !(*source).working.is_null() {
                let working = super::allocate(destination, size_of::<Packed>()).cast::<Packed>();
                (*destination).working = working;
                if working.is_null() {
                    super::release(destination, data.cast());
                    // FIXME (ACCURACY): Native leaves the freed data installed here.
                    (*destination).data = std::ptr::null();
                    (*destination).data_release = None;
                    return -4;
                }
                let old = (*source).working;
                (*working).code = data.add((*old).code.offset_from((*source).data) as usize);
                (*working).extra = data.add((*old).extra.offset_from((*source).data) as usize);
                // Native copies the length and its adjacent reserved word together.
                let value = old.cast::<u8>().add(16).cast::<u32>().read();
                working.cast::<u8>().add(16).cast::<u32>().write(value);
            }
            if (*source).nfa.is_null() {
                return 0;
            }
        } else if (*source).nfa.is_null() {
            return -3;
        }
        let status = copy_nfa(
            std::ptr::addr_of_mut!((*destination).nfa),
            (*source).nfa,
            (*destination).allocate,
            (*destination).release,
            (*destination).opaque,
            0,
        );
        if status == 0 {
            (*(*destination).nfa).context = destination;
        }
        status
    }
}

unsafe fn append(destination: *mut Context, source: *const Context) -> c_int {
    unsafe {
        let old = (*destination).nfa;
        if old.is_null() {
            return copy(destination, source);
        }
        let from = (*source).nfa;
        if from.is_null() {
            return -3;
        }
        let Some(extra) = (*from).count.checked_add(1) else {
            return -3;
        };
        let mut new = std::ptr::null_mut();
        let status = copy_nfa(
            &raw mut new,
            old,
            (*destination).allocate,
            (*destination).release,
            (*destination).opaque,
            extra,
        );
        if status != 0 {
            return status;
        }
        (*new).context = destination;
        let split_index = (*new).count;
        (*new).count += 1;
        let split = new.add(1).cast::<Node>().add(split_index as usize);
        (*split).kind = 38;
        (*split).descriptor = b'|';
        (*split).next = (*new).root;
        let status = copy_nodes(
            new,
            split.cast::<u8>().add(8).cast::<u32>(),
            from,
            (*destination).allocate,
            (*destination).release,
            (*destination).opaque,
        );
        if status != 0 {
            super::free_nfa(destination, new);
            return status;
        }
        (*new).root = split_index;
        super::free_nfa(destination, old);
        (*destination).nfa = new;
    }
    0
}

pub unsafe extern "C" fn combine(
    destination: *mut Context,
    left: *const Context,
    right: *const Context,
) -> c_int {
    if destination.is_null() {
        return -1;
    }
    unsafe {
        if !left.is_null() {
            let status = append(destination, left);
            if status != 0 {
                return status;
            }
        }
        if !right.is_null() {
            return append(destination, right);
        }
    }
    0
}
