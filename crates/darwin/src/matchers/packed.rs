use std::ffi::c_int;

use super::{Context, Packed, Release};

const HEADER_SIZE: usize = 6;
const VERSION: u32 = 3;

fn node_size(opcode: u8) -> Option<u32> {
    let count = (opcode >> 4) as u32;
    Some(match opcode & 15 {
        0 | 4 | 8 | 10 | 12 => 3,
        2 | 5 | 6 | 7 => 2,
        3 => 3 * count + 1,
        9 => 1,
        11 | 13 => (opcode as u32 >> 3) | 1,
        15 => (2 * count).wrapping_sub(1),
        _ => return None,
    })
}

unsafe fn validate(code: *const u8, length: u16, extra: usize, markers: *mut u8) -> bool {
    // SAFETY: header checks bound code, and markers has length bytes.
    unsafe {
        let mut offset = 0u16;
        loop {
            markers.add(offset as usize).write(1);
            let Some(size) = node_size(code.add(offset as usize).read()) else {
                return false;
            };
            offset = offset.wrapping_add(size as u16);
            if offset >= length {
                break;
            }
        }
        if offset != length {
            return false;
        }
        let target = |at: *const u8| {
            let destination = u16::from_le(at.cast::<u16>().read_unaligned());
            destination < length && markers.add(destination as usize).read() != 0
        };
        offset = 0;
        loop {
            let node = code.add(offset as usize);
            let opcode = node.read();
            let size = node_size(opcode).expect("the first pass accepted this opcode");
            let remaining = (length - offset) as u32;
            if size > remaining {
                return false;
            }
            let fallthrough = match opcode & 15 {
                0 | 4 | 8 | 12 => {
                    let start = u16::from_le(node.add(1).cast::<u16>().read_unaligned());
                    if start as usize + (opcode as usize >> 2) > extra {
                        return false;
                    }
                    true
                }
                2 | 6 | 7 => true,
                3 => {
                    if opcode < 32 {
                        return false;
                    }
                    for index in 0..(opcode >> 4) as usize {
                        if !target(node.add(1 + 3 * index)) {
                            return false;
                        }
                    }
                    false
                }
                5 => false,
                9 => match (opcode >> 4) & 7 {
                    0..=3 => true,
                    4 => false,
                    _ => return false,
                },
                10 => {
                    if !target(node.add(1)) {
                        return false;
                    }
                    false
                }
                11 | 13 => {
                    if opcode < 16 {
                        return false;
                    }
                    true
                }
                15 => {
                    for index in 1..(opcode >> 4) as usize {
                        if !target(node.add(1 + 2 * (index - 1))) {
                            return false;
                        }
                    }
                    true
                }
                _ => return false,
            };
            if fallthrough && size == remaining {
                return false;
            }
            offset += size as u16;
            if offset >= length {
                return true;
            }
        }
    }
}

pub unsafe extern "C" fn unpack(
    data: *const u8,
    length: usize,
    context: *mut Context,
    data_release: Option<Release>,
) -> c_int {
    // SAFETY: the caller owns context and keeps the input alive while borrowed.
    unsafe {
        if !(*context).data.is_null() {
            if !(*context).working.is_null() {
                super::release(context, (*context).working.cast());
                (*context).working = std::ptr::null_mut();
            }
            if let Some(release) = (*context).data_release {
                let old = (*context).data.cast_mut().cast();
                let opaque = (*context).opaque;
                crate::call_as_darwin!(release(old, opaque));
            }
            (*context).data = std::ptr::null();
            (*context).data_release = None;
        }
        if length < HEADER_SIZE || u32::from_be(data.cast::<u32>().read_unaligned()) != VERSION {
            return -1;
        }
        let code_length = u16::from_le(data.add(4).cast::<u16>().read_unaligned());
        let prefix = HEADER_SIZE + code_length as usize;
        if code_length == 0 || prefix > length || length - prefix > u32::MAX as usize {
            return -1;
        }
        let markers = super::allocate(context, code_length as usize).cast::<u8>();
        if markers.is_null() {
            return -4;
        }
        std::ptr::write_bytes(markers, 0, code_length as usize);
        let code = data.add(HEADER_SIZE);
        let valid = validate(code, code_length, length - prefix, markers);
        super::release(context, markers.cast());
        if !valid {
            return -1;
        }
        let working = super::allocate(context, size_of::<Packed>()).cast::<Packed>();
        if working.is_null() {
            return -4;
        }
        (*working).code = code;
        (*working).extra = data.add(prefix);
        (*working).length = code_length;
        (*context).working = working;
        (*context).data = data;
        (*context).length = length;
        (*context).data_release = data_release;
    }
    0
}
