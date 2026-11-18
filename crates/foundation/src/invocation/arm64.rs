//! The native AArch64 procedure call standard for Objective-C invocation.

use std::ffi::{CString, c_void};

use super::{ForwardFrame, RawCall, read_le_qword, signature, write_le_qword};

#[derive(Clone, Copy)]
enum Value {
    Void,
    General { size: usize, align: usize },
    Simd { width: usize, members: usize },
    Indirect { size: usize },
}

impl Value {
    fn classify(ty: &[u8]) -> Self {
        let ty = signature::strip_qualifiers(ty);
        let (size, align) = signature::type_size_and_align(ty).unwrap_or((8, 8));
        if size == 0 {
            return Self::Void;
        }
        if matches!(ty.first(), Some(b'f' | b'd' | b'D')) {
            return Self::Simd {
                width: size,
                members: 1,
            };
        }
        if matches!(ty.first(), Some(b'{' | b'[')) {
            let mut leaves = Vec::new();
            if signature::flatten_leaves(ty, 0, &mut leaves).is_some()
                && let Some(&(_, kind, width)) = leaves.first()
                && matches!(kind, b'f' | b'd' | b'D')
                && leaves.len() <= 4
                && size == width * leaves.len()
                && leaves
                    .iter()
                    .enumerate()
                    .all(|(i, &leaf)| leaf == (i * width, kind, width))
            {
                return Self::Simd {
                    width,
                    members: leaves.len(),
                };
            }
        }
        if size <= 16 {
            Self::General { size, align }
        } else {
            Self::Indirect { size }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Location {
    Void,
    General(usize),
    Simd { register: usize, width: usize },
    Stack { offset: usize, size: usize },
}

#[derive(Default)]
struct Arguments {
    general: usize,
    simd: usize,
    stack_bytes: usize,
    compact_stack: bool,
}

impl Arguments {
    fn new(compact_stack: bool) -> Self {
        Self {
            compact_stack,
            ..Self::default()
        }
    }

    fn next(&mut self, value: Value) -> Location {
        match value {
            Value::Void => Location::Void,
            Value::General { size, align } => self.general(size, align),
            Value::Indirect { .. } => self.general(8, 8),
            Value::Simd { width, members } => {
                let register = self.simd;
                if register + members <= 8 {
                    self.simd += members;
                    Location::Simd { register, width }
                } else {
                    self.simd = 8;
                    self.stack(width * members, width)
                }
            }
        }
    }

    fn general(&mut self, size: usize, align: usize) -> Location {
        if !self.compact_stack && align == 16 {
            self.general = self.general.next_multiple_of(2);
        }
        let register = self.general;
        let words = size.div_ceil(8);
        if register + words <= 8 {
            self.general += words;
            Location::General(register)
        } else {
            self.general = 8;
            self.stack(size, align)
        }
    }

    fn stack(&mut self, size: usize, align: usize) -> Location {
        let alignment = if self.compact_stack {
            align
        } else {
            align.max(8)
        };
        let offset = self.stack_bytes.next_multiple_of(alignment);
        let advance = if self.compact_stack {
            size
        } else {
            size.next_multiple_of(8)
        };
        self.stack_bytes = offset + advance;
        Location::Stack { offset, size }
    }
}

fn write_registers(location: Location, value: &[u8], general: &mut [u64], simd: &mut [u128]) {
    match location {
        Location::General(register) => {
            for (i, dst) in general[register..]
                .iter_mut()
                .take(value.len().div_ceil(8))
                .enumerate()
            {
                *dst = read_le_qword(value, i * 8);
            }
        }
        Location::Simd { register, width } => {
            for (dst, bytes) in simd[register..].iter_mut().zip(value.chunks_exact(width)) {
                let mut lane = [0; 16];
                lane[..width].copy_from_slice(bytes);
                *dst = u128::from_le_bytes(lane);
            }
        }
        _ => {}
    }
}

fn extend_signed_integer(ty: &[u8], location: Location, general: &mut [u64]) {
    let Location::General(register) = location else {
        return;
    };
    // Darwin requires the caller to extend narrow integer arguments to 32
    // bits. The same representation is valid under the generic AAPCS.
    let value = general[register];
    general[register] = match signature::strip_qualifiers(ty).first() {
        Some(b'c') => u64::from(value as i8 as i32 as u32),
        Some(b's') => u64::from(value as i16 as i32 as u32),
        _ => value,
    };
}

fn read_registers(location: Location, value: &mut [u8], general: &[u64], simd: &[u128]) {
    match location {
        Location::General(register) => {
            for (i, src) in general[register..]
                .iter()
                .take(value.len().div_ceil(8))
                .enumerate()
            {
                write_le_qword(value, i * 8, *src);
            }
        }
        Location::Simd { register, width } => {
            for (dst, lane) in value.chunks_exact_mut(width).zip(&simd[register..]) {
                dst.copy_from_slice(&lane.to_le_bytes()[..width]);
            }
        }
        _ => {}
    }
}

fn store_argument(location: Location, value: &[u8], raw: &mut RawCall, stack: &mut Vec<u64>) {
    if let Location::Stack { offset, size } = location {
        stack.resize((offset + size).div_ceil(8), 0);
        // SAFETY: byte access to the stack vector's initialized contents.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(stack.as_mut_ptr().cast::<u8>(), stack.len() * 8)
        };
        bytes[offset..offset + size].copy_from_slice(&value[..size]);
    } else {
        write_registers(location, value, &mut raw.int_regs, &mut raw.float_regs);
    }
}

fn load_argument(location: Location, value: &mut [u8], frame: &ForwardFrame) -> bool {
    if let Location::Stack { offset, size } = location {
        if frame.stack_args.is_null() {
            return false;
        }
        // SAFETY: this is the caller's stack and the signature specifies its span.
        unsafe {
            std::ptr::copy_nonoverlapping(
                frame.stack_args.cast::<u8>().add(offset),
                value.as_mut_ptr(),
                size,
            );
        }
    } else {
        read_registers(location, value, &frame.int_regs, &frame.float_regs);
    }
    true
}

fn return_registers(result: Value) -> Location {
    match result {
        Value::Void | Value::Indirect { .. } => Location::Void,
        Value::General { .. } => Location::General(0),
        Value::Simd { width, .. } => Location::Simd { register: 0, width },
    }
}

/// The trampoline always operates on separate caller-owned indirect storage.
fn aligned_storage(data: &[u8]) -> Vec<u128> {
    let mut storage = vec![0u128; data.len().div_ceil(16)];
    // SAFETY: the aligned allocation holds at least data.len() writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), storage.as_mut_ptr().cast(), data.len())
    };
    storage
}

pub(super) fn invoke(
    types: &[CString],
    values: &[Vec<u8>],
    ret_ty: &[u8],
    ret: &mut [u8],
    imp: *const c_void,
    call: unsafe extern "C" fn(*const c_void, *mut RawCall),
    compact_stack: bool,
) {
    let result = Value::classify(ret_ty);
    let mut raw = RawCall::new();
    let mut result_storage = match result {
        Value::Indirect { size } => vec![0u128; size.div_ceil(16)],
        _ => Vec::new(),
    };
    if !result_storage.is_empty() {
        raw.indirect_return = result_storage.as_mut_ptr() as u64;
    }
    let mut stack = Vec::new();
    let mut indirect = Vec::new();
    let mut arguments = Arguments::new(compact_stack);
    for (ty, value) in types.iter().zip(values) {
        let abi = Value::classify(ty.as_bytes());
        let location = arguments.next(abi);
        if let Value::Indirect { .. } = abi {
            let storage = aligned_storage(value);
            let pointer = storage.as_ptr() as u64;
            indirect.push(storage);
            store_argument(location, &pointer.to_le_bytes(), &mut raw, &mut stack);
        } else {
            store_argument(location, value, &mut raw, &mut stack);
            extend_signed_integer(ty.as_bytes(), location, &mut raw.int_regs);
        }
    }
    raw.stack_ptr = stack.as_ptr();
    raw.stack_len = stack.len();
    // SAFETY: the IMP matches the signature used to construct the frame.
    unsafe { call(imp, &raw mut raw) };
    if !result_storage.is_empty() {
        // SAFETY: the callee wrote its result into the aligned return storage.
        unsafe {
            std::ptr::copy_nonoverlapping(
                result_storage.as_ptr().cast::<u8>(),
                ret.as_mut_ptr(),
                ret.len(),
            );
        }
    } else {
        read_registers(
            return_registers(result),
            ret,
            &raw.int_regs,
            &raw.float_regs,
        );
    }
}

pub(super) fn unpack(
    types: &[CString],
    values: &mut [Vec<u8>],
    frame: &ForwardFrame,
    compact_stack: bool,
) -> bool {
    let mut arguments = Arguments::new(compact_stack);
    for (ty, value) in types.iter().zip(values) {
        let abi = Value::classify(ty.as_bytes());
        let location = arguments.next(abi);
        if let Value::Indirect { size } = abi {
            let mut address = [0; 8];
            if !load_argument(location, &mut address, frame) {
                return false;
            }
            let address = u64::from_le_bytes(address) as *const u8;
            if address.is_null() {
                return false;
            }
            // SAFETY: the ABI passes a live caller-created copy of this aggregate.
            unsafe { std::ptr::copy_nonoverlapping(address, value.as_mut_ptr(), size) };
        } else if !load_argument(location, value, frame) {
            return false;
        }
    }
    true
}

pub(super) fn return_value(ty: &[u8], value: &[u8], frame: &mut ForwardFrame) {
    let result = Value::classify(ty);
    frame.int_regs[..2].fill(0);
    frame.float_regs[..4].fill(0);
    if let Value::Indirect { size } = result {
        let dst = frame.indirect_return as *mut u8;
        if !dst.is_null() {
            // SAFETY: the caller supplies its writable return slot in x8.
            unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), dst, size) };
        }
    } else {
        let location = return_registers(result);
        write_registers(location, value, &mut frame.int_regs, &mut frame.float_regs);
        extend_signed_integer(ty, location, &mut frame.int_regs);
    }
}
