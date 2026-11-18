use std::ffi::c_int;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::{Context, Nfa, Node, Packed};

const UNSEEN: u16 = u16::MAX;
const HEADER: usize = 6;
const MAX_EXTRA: usize = 0x10000;

enum LayoutError {
    Invalid,
    Early,
}

struct Layout {
    count: usize,
    nodes: *const Node,
    jumps: *mut u16,
    offsets: *mut u16,
    pending: *mut u32,
    pending_count: usize,
    code: usize,
    extra: usize,
}

impl Layout {
    unsafe fn offset(&self, index: u32) -> Result<u16, LayoutError> {
        if index as usize >= self.count {
            return Err(LayoutError::Invalid);
        }
        Ok(unsafe { self.offsets.add(index as usize).read() })
    }

    unsafe fn schedule(&mut self, index: u32) -> Result<(), LayoutError> {
        if unsafe { self.offset(index) }? == UNSEEN {
            if self.pending_count >= self.count {
                return Err(LayoutError::Invalid);
            }
            unsafe { self.pending.add(self.pending_count).write(index) };
            self.pending_count += 1;
        }
        Ok(())
    }

    fn advance(&mut self, size: usize) -> Result<(), LayoutError> {
        // FIXME (ACCURACY): Native truncates oversized code and can overrun its blob.
        self.code = self
            .code
            .checked_add(size)
            .filter(|&n| n <= u16::MAX as usize)
            .ok_or(LayoutError::Invalid)?;
        Ok(())
    }

    unsafe fn walk(&mut self, root: u32) -> Result<(), LayoutError> {
        unsafe {
            self.pending.write(root);
            self.pending_count = 1;
            while self.pending_count != 0 {
                self.pending_count -= 1;
                let mut index = self.pending.add(self.pending_count).read();
                if index > u16::MAX as u32 {
                    return Err(LayoutError::Early);
                }
                if self.offset(index)? != UNSEEN {
                    continue;
                }
                loop {
                    let node = self.nodes.add(index as usize);
                    let kind = (*node).kind;
                    let payload = (*node).payload as *const u8;
                    let size = match kind {
                        16 => 2,
                        17 => {
                            self.extra += payload.add(4).cast::<u32>().read() as usize;
                            3
                        }
                        18 => 3 * payload.add(6).read() as usize + 1,
                        34..=36 => 2,
                        38 => 3,
                        39 => {
                            let count = payload.add(4).cast::<u32>().read() as usize;
                            if count == 0 {
                                return Err(LayoutError::Invalid);
                            }
                            2 * count - 1
                        }
                        48 | 50 | 51 | 56 => 1,
                        49 | 255 => 0,
                        52 | 54 => payload.add(4).cast::<u32>().read() as usize + 1,
                        _ => return Err(LayoutError::Invalid),
                    };
                    self.offsets.add(index as usize).write(self.code as u16);
                    self.advance(size)?;
                    if kind == 18 {
                        for branch in 0..payload.add(6).read() as usize {
                            let target = payload.add(12 + 8 * branch).cast::<u32>().read();
                            self.schedule(target)?;
                        }
                        break;
                    }
                    if kind == 34 || kind == 255 {
                        break;
                    }
                    let next = if kind == 39 {
                        let count = payload.add(4).cast::<u32>().read() as usize;
                        for branch in 1..count {
                            self.schedule(payload.add(8 + 4 * branch).cast::<u32>().read())?;
                        }
                        payload.add(8).cast::<u32>().read()
                    } else {
                        if kind == 38 {
                            self.schedule((*node).payload as u32)?;
                        }
                        (*node).next
                    };
                    if next > u16::MAX as u32 {
                        return Err(LayoutError::Early);
                    }
                    let existing = self.offset(next)?;
                    if existing != UNSEEN {
                        self.jumps.add(index as usize).write(existing);
                        self.advance(3)?;
                        break;
                    }
                    index = next;
                }
            }
        }
        Ok(())
    }

    unsafe fn emit(&self, blob: *mut u8, pool: *mut u8) -> Result<usize, c_int> {
        unsafe {
            let code = blob.add(HEADER);
            let mut used = 0usize;
            for index in 0..self.count {
                let node = self.nodes.add(index);
                let offset = self.offsets.add(index).read();
                if offset == UNSEEN {
                    continue;
                }
                let out = code.add(offset as usize);
                let kind = (*node).kind;
                let payload = (*node).payload as *const u8;
                let instruction = match kind {
                    16 => {
                        out.write(2);
                        out.add(1).write((*node).payload as u8);
                        2
                    }
                    17 => {
                        let length = payload.add(4).cast::<u32>().read() as usize;
                        let bytes = payload.add(8);
                        let found = if length == 0 {
                            Some(0)
                        } else {
                            (0..=used.saturating_sub(length)).find(|&at| {
                                at + length <= used
                                    && (0..length)
                                        .all(|i| pool.add(at + i).read() == bytes.add(i).read())
                            })
                        };
                        let start = match found {
                            Some(start) => start,
                            None => {
                                if used + length > self.extra {
                                    return Err(-1);
                                }
                                std::ptr::copy_nonoverlapping(bytes, pool.add(used), length);
                                let start = used;
                                used += length;
                                start
                            }
                        };
                        out.write((4 * length) as u8);
                        out.add(1)
                            .cast::<u16>()
                            .write_unaligned((start as u16).to_le());
                        3
                    }
                    18 => {
                        let count = payload.add(6).read() as usize;
                        let opcode = 3 | (16 * count) as u8;
                        out.write(opcode);
                        for branch in 0..count {
                            let entry = payload.add(8 + 8 * branch);
                            let target = self
                                .offset(entry.add(4).cast::<u32>().read())
                                .map_err(|_| -1)?;
                            out.add(1 + 3 * branch)
                                .cast::<u16>()
                                .write_unaligned(target.to_le());
                            out.add(3 + 3 * branch).write(entry.read());
                        }
                        3 * (opcode >> 4) as usize + 1
                    }
                    34..=36 => {
                        let opcode = match kind {
                            34 => 5,
                            35 => 6,
                            _ => 7,
                        };
                        out.cast::<u16>().write_unaligned(
                            (opcode | ((*node).payload as u16).wrapping_shl(4)).to_le(),
                        );
                        2
                    }
                    38 => {
                        out.write(0x2f);
                        let target = self.offset((*node).payload as u32).map_err(|_| -1)?;
                        out.add(1).cast::<u16>().write_unaligned(target.to_le());
                        3
                    }
                    39 => {
                        let count = payload.add(4).cast::<u32>().read() as usize;
                        let opcode = 15 | (16 * count) as u8;
                        out.write(opcode);
                        for branch in 1..count {
                            let target = self
                                .offset(payload.add(8 + 4 * branch).cast::<u32>().read())
                                .map_err(|_| -1)?;
                            out.add(2 * branch - 1)
                                .cast::<u16>()
                                .write_unaligned(target.to_le());
                        }
                        (2 * (opcode >> 4) as usize).wrapping_sub(1)
                    }
                    48 | 50 | 51 | 56 => {
                        out.write(match kind {
                            48 => 9,
                            50 => 25,
                            51 => 41,
                            _ => 57,
                        });
                        1
                    }
                    49 | 255 => 0,
                    52 | 54 => {
                        let length = payload.add(4).cast::<u32>().read() as usize;
                        if length > 511 {
                            return Err(-1);
                        }
                        let opcode = if kind == 52 { 11 } else { 13 } | (16 * (length >> 1)) as u8;
                        out.write(opcode);
                        std::ptr::copy_nonoverlapping(
                            payload.add(8),
                            out.add(1),
                            2 * (length >> 1),
                        );
                        (opcode as usize >> 3) | 1
                    }
                    _ => return Err(-1),
                };
                let jump = self.jumps.add(index).read();
                if jump != UNSEEN {
                    if (offset as usize)
                        .checked_add(instruction)
                        .and_then(|n| n.checked_add(3))
                        .is_none_or(|n| n > self.code)
                    {
                        return Err(-1);
                    }
                    out.add(instruction).write(10);
                    out.add(instruction + 1)
                        .cast::<u16>()
                        .write_unaligned(jump.to_le());
                }
            }
            Ok(used)
        }
    }
}

unsafe fn outputs(context: *mut Context, data: *mut *const u8, length: *mut usize) -> c_int {
    unsafe {
        if !data.is_null() {
            data.write((*context).data);
        }
        if !length.is_null() {
            length.write((*context).length);
        }
    }
    0
}

unsafe fn cleanup(
    context: *mut Context,
    code: c_int,
    working: *mut Packed,
    temp: *mut u8,
    pool: *mut u8,
    blob: *mut u8,
) -> c_int {
    unsafe {
        super::release(context, working.cast());
        super::release(context, temp.cast());
        super::release(context, pool.cast());
        super::release(context, blob.cast());
    }
    code
}

pub unsafe extern "C" fn pack(
    context: *mut Context,
    data: *mut *const u8,
    length: *mut usize,
) -> c_int {
    unsafe {
        if !AtomicPtr::from_ptr(std::ptr::addr_of_mut!((*context).working))
            .load(Ordering::Acquire)
            .is_null()
        {
            return outputs(context, data, length);
        }
        let nfa: *mut Nfa = (*context).nfa;
        if nfa.is_null() {
            return -3;
        }
        let count = (*nfa).count as usize;
        if count == 0 || count >= 0x10000 {
            return -1;
        }
        let temp = super::allocate(context, count * 8).cast::<u8>();
        if temp.is_null() {
            return -4;
        }
        std::ptr::write_bytes(temp, 255, count * 4);
        let mut layout = Layout {
            count,
            nodes: nfa.add(1).cast(),
            jumps: temp.cast(),
            offsets: temp.add(count * 2).cast(),
            pending: temp.add(count * 4).cast(),
            pending_count: 0,
            code: 0,
            extra: 0,
        };
        match layout.walk((*nfa).root) {
            Ok(()) => {}
            Err(LayoutError::Early) => return -1,
            Err(LayoutError::Invalid) => {
                return cleanup(
                    context,
                    -1,
                    std::ptr::null_mut(),
                    temp,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
        }
        let total = HEADER + layout.code + layout.extra;
        let blob = super::allocate(context, total).cast::<u8>();
        if blob.is_null() || layout.extra > MAX_EXTRA {
            return cleanup(
                context,
                -4,
                std::ptr::null_mut(),
                temp,
                std::ptr::null_mut(),
                blob,
            );
        }
        let pool = super::allocate(context, layout.extra).cast::<u8>();
        // FIXME (ACCURACY): Native does not check this nonempty-pool allocation.
        if pool.is_null() && layout.extra != 0 {
            return cleanup(context, -4, std::ptr::null_mut(), temp, pool, blob);
        }
        blob.cast::<u32>().write_unaligned(3u32.to_be());
        blob.add(4)
            .cast::<u16>()
            .write_unaligned((layout.code as u16).to_le());
        let used = match layout.emit(blob, pool) {
            Ok(used) => used,
            Err(code) => return cleanup(context, code, std::ptr::null_mut(), temp, pool, blob),
        };
        let working = super::allocate(context, size_of::<Packed>()).cast::<Packed>();
        if working.is_null() {
            return cleanup(context, -4, working, temp, pool, blob);
        }
        (*working).code = blob.add(HEADER);
        (*working).extra = blob.add(HEADER + layout.code);
        (*working).length = layout.code as u16;
        if used != 0 {
            std::ptr::copy_nonoverlapping(pool, blob.add(HEADER + layout.code), used);
        }
        let published = AtomicPtr::from_ptr(std::ptr::addr_of_mut!((*context).working))
            .compare_exchange(
                std::ptr::null_mut(),
                working,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok();
        if published {
            (*context).data = blob;
            (*context).length = total;
            (*context).data_release = Some((*context).release);
            super::release(context, temp.cast());
            super::release(context, pool.cast());
        } else {
            cleanup(context, 0, working, temp, pool, blob);
        }
        outputs(context, data, length)
    }
}
