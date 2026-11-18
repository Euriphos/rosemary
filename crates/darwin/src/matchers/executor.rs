use std::ffi::c_int;

use super::Context;

const ENTRY_HEADER: usize = 10;
const INLINE_BYTES: usize = 256;
const MAX_CAPTURES: u32 = 255;
const GROW_LIMIT: usize = 0x3fff_ffff;

struct List {
    data: *mut u8,
    count: usize,
}

struct Executor {
    context: *mut Context,
    code: *const u8,
    extra: *const u8,
    code_length: u16,
    capture_count: u32,
    capture_bytes: usize,
    capacity: usize,
    lists: [List; 2],
    begin: usize,
    end: usize,
}

enum Start {
    Accept(u16, *const u8),
    Queued(usize),
    Miss,
}

impl Executor {
    fn stride(&self) -> usize {
        ENTRY_HEADER + self.capture_bytes
    }

    unsafe fn grow(&mut self) -> bool {
        let capacity = self.code_length as usize;
        let stride = self.stride();
        if capacity == 0 || stride > GROW_LIMIT / capacity {
            return false;
        }
        // Native keeps previous buffers alive: queued sources can still point there.
        let data = unsafe { super::allocate(self.context, 2 * capacity * stride) }.cast::<u8>();
        if data.is_null() {
            return false;
        }
        unsafe {
            std::ptr::copy(self.lists[0].data, data, stride * self.lists[0].count);
            self.lists[0].data = data;
            let second = data.add(capacity * stride);
            std::ptr::copy(self.lists[1].data, second, stride * self.lists[1].count);
            self.lists[1].data = second;
        }
        self.capacity = capacity;
        true
    }

    unsafe fn add(&mut self, list: usize, source: *const u8, pc: u16, progress: u32) -> bool {
        unsafe {
            let stride = self.stride();
            for index in 0..self.lists[list].count {
                let entry = self.lists[list].data.add(index * stride);
                if entry.cast::<u16>().read_unaligned() == pc
                    && entry.add(2).cast::<u32>().read_unaligned() == progress
                {
                    return true;
                }
            }
            let index = self.lists[list].count;
            if index >= self.capacity {
                // FIXME (ACCURACY): Native can overrun a repeatedly full fixed-size buffer.
                if index >= self.code_length as usize || !self.grow() {
                    return false;
                }
            }
            let entry = self.lists[list].data.add(index * stride);
            self.lists[list].count += 1;
            entry.cast::<u16>().write_unaligned(pc);
            entry.add(2).cast::<u32>().write_unaligned(progress);
            entry
                .add(6)
                .cast::<u32>()
                .write_unaligned(source.add(6).cast::<u32>().read_unaligned());
            std::ptr::copy(
                source.add(ENTRY_HEADER),
                entry.add(ENTRY_HEADER),
                self.capture_bytes,
            );
        }
        true
    }

    unsafe fn byte(&self, pc: usize) -> Result<u8, c_int> {
        // FIXME (ACCURACY): Reject corrupt private contexts instead of native out-of-bounds reads.
        if pc >= self.code_length as usize {
            return Err(-3);
        }
        Ok(unsafe { self.code.add(pc).read() })
    }

    unsafe fn word(&self, pc: usize) -> Result<u16, c_int> {
        if pc + 1 >= self.code_length as usize {
            return Err(-3);
        }
        Ok(u16::from_le(unsafe {
            self.code.add(pc).cast::<u16>().read_unaligned()
        }))
    }

    unsafe fn ranges(&self, pc: u16, opcode: u8, position: usize) -> Result<bool, c_int> {
        if position == self.end {
            return Ok(false);
        }
        unsafe {
            let value = (position as *const u8).read();
            for range in 0..(opcode >> 4) as usize {
                let start = self.byte(pc as usize + 1 + 2 * range)?;
                let end = self.byte(pc as usize + 2 + 2 * range)?;
                if value.wrapping_sub(start) <= end.wrapping_sub(start) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    unsafe fn capture(&self, entry: *mut u8, pc: u16, position: usize) -> Result<(), c_int> {
        unsafe {
            let opcode = self.word(pc as usize)?;
            let group = (opcode >> 4) as u32;
            if group >= self.capture_count {
                return Ok(());
            }
            let captures = entry.add(ENTRY_HEADER);
            let offset = position.wrapping_sub(self.begin);
            if opcode & 15 == 6 {
                captures
                    .add(16 * group as usize + 8)
                    .cast::<usize>()
                    .write_unaligned(offset);
            } else {
                captures
                    .add(16 * group as usize)
                    .cast::<usize>()
                    .write_unaligned(offset);
                let count = entry.add(6).cast::<u32>().read_unaligned();
                if group > count {
                    std::ptr::write_bytes(
                        captures.add(16 * count as usize),
                        255,
                        16 * (group - count) as usize,
                    );
                }
                entry
                    .add(6)
                    .cast::<u32>()
                    .write_unaligned(count.max(group + 1));
            }
        }
        Ok(())
    }

    unsafe fn switch(
        &self,
        pc: u16,
        opcode: u8,
        position: usize,
        last: bool,
    ) -> Result<Option<u16>, c_int> {
        if position == self.end {
            return Ok(None);
        }
        let mut found = None;
        unsafe {
            let value = (position as *const u8).read();
            for index in 0..(opcode >> 4) as usize {
                if self.byte(pc as usize + 3 + 3 * index)? == value {
                    found = Some(self.word(pc as usize + 1 + 3 * index)?);
                    if !last {
                        break;
                    }
                }
            }
        }
        Ok(found)
    }

    unsafe fn scan(&self, start: usize, pc: u16) -> Result<Option<(usize, u16)>, c_int> {
        unsafe {
            let opcode = self.byte(pc as usize)?;
            let kind = opcode & 15;
            let mut position = start;
            match kind {
                0 | 4 | 8 | 12 => {
                    let length = (opcode >> 2) as usize;
                    // FIXME (ACCURACY): Native's zero-length scan reads unspecified extra data.
                    if length == 0 {
                        return Err(-3);
                    }
                    let text = self.extra.add(self.word(pc as usize + 1)? as usize);
                    let Some(end) = self.end.checked_sub(length) else {
                        return Ok(None);
                    };
                    while position <= end {
                        if (0..length).all(|index| {
                            text.add(index).read() == (position as *const u8).add(index).read()
                        }) {
                            return Ok((pc as usize + 3 <= u16::MAX as usize)
                                .then_some((position, pc.wrapping_add(3))));
                        }
                        position += 1;
                    }
                }
                2 => {
                    let value = self.byte(pc as usize + 1)?;
                    while position < self.end {
                        if (position as *const u8).read() == value {
                            return Ok(
                                (pc <= u16::MAX - 2).then_some((position, pc.wrapping_add(2)))
                            );
                        }
                        position += 1;
                    }
                }
                3 => {
                    while position < self.end {
                        if let Some(target) = self.switch(pc, opcode, position, true)? {
                            return Ok(Some((position, target)));
                        }
                        position += 1;
                    }
                }
                11 => {
                    let count = (opcode >> 4) as usize;
                    if count == 0 {
                        return Ok(None);
                    }
                    let start = self.byte(pc as usize + 1)?;
                    let end = self.byte(pc as usize + 2 * count)?;
                    while position < self.end {
                        if (position as *const u8).read().wrapping_sub(start)
                            <= end.wrapping_sub(start)
                            && self.ranges(pc, opcode, position)?
                        {
                            let next = pc as usize + 2 * count + 1;
                            return Ok(
                                (next <= u16::MAX as usize).then_some((position, next as u16))
                            );
                        }
                        position += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    unsafe fn fork(
        &mut self,
        list: usize,
        source: *const u8,
        pc: u16,
        opcode: u8,
    ) -> Result<bool, c_int> {
        let count = (opcode >> 4) as usize;
        let Some(next) = count
            .checked_mul(2)
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| (pc as usize).checked_add(n))
            .filter(|&n| n <= u16::MAX as usize)
        else {
            return Ok(true);
        };
        unsafe {
            if !self.add(list, source, next as u16, 0) {
                return Ok(false);
            }
            for index in 1..count {
                let target = self.word(pc as usize + 2 * index - 1)?;
                if !self.add(list, source, target, 0) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    unsafe fn start(&mut self) -> Result<Start, c_int> {
        unsafe {
            let seed = self.lists[0].data;
            seed.add(6).cast::<u32>().write_unaligned(0);
            let mut position = self.begin;
            let mut pc = 0u16;
            let mut search = None;
            while position <= self.end {
                let opcode = self.byte(pc as usize)?;
                match opcode & 15 {
                    0 | 4 | 8 | 12 => {
                        let length = (opcode >> 2) as usize;
                        let next = pc as usize + 3;
                        if next <= u16::MAX as usize && self.end - position >= length {
                            let text = self.extra.add(self.word(pc as usize + 1)? as usize);
                            if (0..length).all(|index| {
                                text.add(index).read() == (position as *const u8).add(index).read()
                            }) {
                                position += length;
                                pc = next as u16;
                                continue;
                            }
                        }
                    }
                    2 => {
                        if position != self.end
                            && (position as *const u8).read() == self.byte(pc as usize + 1)?
                        {
                            pc = pc.wrapping_add(2);
                            position += 1;
                            continue;
                        }
                    }
                    3 => {
                        if let Some(target) = self.switch(pc, opcode, position, false)? {
                            pc = target;
                            position += 1;
                            continue;
                        }
                    }
                    5 => return Ok(Start::Accept(self.word(pc as usize)? >> 4, seed)),
                    6 | 7 => {
                        self.capture(seed, pc, position)?;
                        pc = pc.wrapping_add(2);
                        continue;
                    }
                    9 => match (opcode >> 4) & 7 {
                        0 if position != self.end => {
                            pc = pc.wrapping_add(1);
                            position += 1;
                            continue;
                        }
                        1 if position == self.begin => {
                            pc = pc.wrapping_add(1);
                            continue;
                        }
                        2 if position == self.end => {
                            pc = pc.wrapping_add(1);
                            continue;
                        }
                        3 => {
                            pc = pc.wrapping_add(1);
                            if pc != 0 {
                                if let Some((found, next)) = self.scan(position, pc)? {
                                    search = Some((position, pc));
                                    position = found + 1;
                                    pc = next;
                                    continue;
                                }
                                return Ok(Start::Miss);
                            }
                        }
                        _ => {}
                    },
                    10 => {
                        pc = self.word(pc as usize + 1)?;
                        continue;
                    }
                    11 => {
                        if self.ranges(pc, opcode, position)? {
                            pc = pc.wrapping_add(((opcode >> 3) | 1) as u16);
                            position += 1;
                            continue;
                        }
                    }
                    13 => {
                        if self.ranges(pc, opcode, position)? {
                            position += 1;
                        } else {
                            pc = pc.wrapping_add(((opcode >> 3) | 1) as u16);
                        }
                        continue;
                    }
                    15 => {
                        if !self.fork(0, seed, pc, opcode)? {
                            return Err(-4);
                        }
                        return Ok(Start::Queued(position));
                    }
                    _ => return Err(-3),
                }
                let Some((origin, from)) = search else {
                    return Ok(Start::Miss);
                };
                let start = origin + 1;
                let Some((found, next)) = self.scan(start, from)? else {
                    return Ok(Start::Miss);
                };
                search = Some((start, from));
                position = found + 1;
                pc = next;
            }
        }
        Ok(Start::Miss)
    }

    unsafe fn run(&mut self, mut position: usize) -> Result<Option<(u16, *const u8)>, c_int> {
        unsafe {
            let mut current = 0;
            let mut next = 1;
            while position <= self.end {
                self.lists[next].count = 0;
                if self.lists[current].count == 0 {
                    break;
                }
                let mut index = 0;
                while index < self.lists[current].count {
                    let entry = self.lists[current].data.add(index * self.stride());
                    let mut pc = entry.cast::<u16>().read_unaligned();
                    let progress = entry.add(2).cast::<u32>().read_unaligned();
                    loop {
                        let opcode = self.byte(pc as usize)?;
                        match opcode & 15 {
                            0 | 4 | 8 | 12 => {
                                // FIXME (ACCURACY): Native reads past empty or exhausted literals.
                                if progress >= (opcode >> 2) as u32 {
                                    return Err(-3);
                                }
                                let after = pc as usize + 3;
                                if position != self.end && after <= u16::MAX as usize {
                                    let text = self.extra.add(
                                        self.word(pc as usize + 1)? as usize + progress as usize,
                                    );
                                    if text.read() == (position as *const u8).read() {
                                        if progress.wrapping_add(1) == (opcode >> 2) as u32 {
                                            self.add(next, entry, after as u16, 0);
                                        } else {
                                            self.add(next, entry, pc, progress.wrapping_add(1));
                                        }
                                    }
                                }
                            }
                            2 => {
                                if position != self.end
                                    && (position as *const u8).read()
                                        == self.byte(pc as usize + 1)?
                                {
                                    self.add(next, entry, pc.wrapping_add(2), 0);
                                }
                            }
                            3 => {
                                if let Some(target) = self.switch(pc, opcode, position, false)? {
                                    self.add(next, entry, target, 0);
                                }
                            }
                            5 => return Ok(Some((self.word(pc as usize)? >> 4, entry))),
                            6 | 7 => {
                                self.capture(entry, pc, position)?;
                                pc = pc.wrapping_add(2);
                                continue;
                            }
                            9 => match (opcode >> 4) & 7 {
                                0 if position != self.end => {
                                    self.add(next, entry, pc.wrapping_add(1), 0);
                                }
                                1 if position == self.begin => {
                                    pc = pc.wrapping_add(1);
                                    continue;
                                }
                                2 if position == self.end => {
                                    pc = pc.wrapping_add(1);
                                    continue;
                                }
                                3 if pc != u16::MAX => {
                                    self.add(next, entry, pc, 0);
                                    self.add(current, entry, pc + 1, 0);
                                }
                                _ => {}
                            },
                            10 => {
                                pc = self.word(pc as usize + 1)?;
                                continue;
                            }
                            11 => {
                                if self.ranges(pc, opcode, position)? {
                                    self.add(
                                        next,
                                        entry,
                                        pc.wrapping_add(((opcode >> 3) | 1) as u16),
                                        0,
                                    );
                                }
                            }
                            13 => {
                                if self.ranges(pc, opcode, position)? {
                                    self.add(next, entry, pc, progress);
                                } else {
                                    pc = pc.wrapping_add(((opcode >> 3) | 1) as u16);
                                    continue;
                                }
                            }
                            15 => {
                                if !self.fork(current, entry, pc, opcode)? {
                                    return Err(-4);
                                }
                            }
                            _ => return Err(-3),
                        }
                        break;
                    }
                    index += 1;
                }
                position += 1;
                std::mem::swap(&mut current, &mut next);
            }
        }
        Ok(None)
    }
}

pub unsafe extern "C" fn execute(
    context: *mut Context,
    spans: *mut [usize; 2],
    count: *mut u32,
    tag: *mut c_int,
) -> c_int {
    unsafe {
        let requested = if count.is_null() { 0 } else { count.read() };
        if !count.is_null() && !(1..=MAX_CAPTURES).contains(&requested) {
            return -3;
        }
        if (*context).working.is_null() {
            let result = super::packer::pack(context, std::ptr::null_mut(), std::ptr::null_mut());
            if result != 0 {
                return result;
            }
        }
        let program = (*context).working;
        let mut first = [0u8; INLINE_BYTES];
        let mut second = [0u8; 2 * INLINE_BYTES];
        let capture_bytes = 16 * requested as usize;
        let mut state = Executor {
            context,
            code: (*program).code,
            extra: (*program).extra,
            code_length: (*program).length,
            capture_count: requested,
            capture_bytes,
            capacity: INLINE_BYTES / (capture_bytes | ENTRY_HEADER),
            lists: [
                List {
                    data: first.as_mut_ptr(),
                    count: 0,
                },
                List {
                    data: second.as_mut_ptr(),
                    count: 0,
                },
            ],
            begin: 0,
            end: 0,
        };
        if state.capacity == 0 && !state.grow() {
            return -4;
        }
        let [begin, end] = spans.read();
        state.begin = begin;
        state.end = end;
        spans.write([0, end.wrapping_sub(begin)]);
        if requested >= 2 {
            std::ptr::write_bytes(spans.add(1), 255, requested as usize - 1);
        }
        let result = match state.start() {
            Ok(Start::Accept(tag, source)) => Some((tag, source)),
            Ok(Start::Queued(position)) => match state.run(position) {
                Ok(result) => result,
                Err(error) => {
                    tag.write(0);
                    return error;
                }
            },
            Ok(Start::Miss) => None,
            Err(error) => return error,
        };
        let mut actual = requested;
        let matched = if let Some((matched, source)) = result {
            std::ptr::copy(source.add(ENTRY_HEADER), spans.cast(), capture_bytes);
            actual = source.add(6).cast::<u32>().read_unaligned();
            matched
        } else {
            0
        };
        tag.write(matched as c_int);
        if !count.is_null() {
            count.write(actual)
        }
        let length = end.wrapping_sub(begin);
        for index in 0..actual as usize {
            let span = spans.add(index);
            let [start, stop] = span.read();
            span.write(if start <= stop && stop <= length {
                [begin.wrapping_add(start), begin.wrapping_add(stop)]
            } else {
                [0, 0]
            });
        }
        if state.lists[0].data != first.as_mut_ptr() {
            super::release(context, state.lists[0].data.cast());
        }
        0
    }
}
