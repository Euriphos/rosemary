use std::ffi::c_int;

use super::lexer::*;
use super::{Context, Nfa, Node};

const FINISH_STACK: u8 = 33;
const SLOTS: usize = 32;
const MAX_LENGTH: usize = 0x0155_3555;

#[derive(Clone, Copy, Default)]
struct Fragment {
    start: u16,
    end: u16,
    depth: u32,
}

struct Parser {
    fragments: [Fragment; SLOTS],
    fragment_count: usize,
    operators: [u8; SLOTS],
    marks: [u32; SLOTS],
    operator_count: usize,
    depth: u32,
    capture_depth: u32,
    capture_next: u32,
    expecting: bool,
    anchored: bool,
    context: *mut Context,
    nfa: *mut Nfa,
    nodes: *mut Node,
    last: u32,
    lexer: Lexer,
}

impl Parser {
    unsafe fn node(&mut self, kind: u8, descriptor: u8) -> Result<u32, c_int> {
        unsafe {
            let index = (*self.nfa).count;
            // FIXME (ACCURACY): Native stack exhaustion can overrun its arena.
            // Reject that overflow instead of writing outside the allocation.
            if index > (*self.nfa).capacity {
                return Err(-1);
            }
            (*self.nfa).count = index + 1;
            let node = self.nodes.add(index as usize).cast::<u8>();
            node.write(kind);
            node.add(1).write(descriptor);
            node.add(4).cast::<u64>().write_unaligned(u64::MAX);
            Ok(index)
        }
    }

    unsafe fn next(&mut self, index: u32, next: u32) {
        unsafe {
            (*self.nodes.add(index as usize)).next = next;
        }
    }
    unsafe fn value(&mut self, index: u32, value: u32) {
        unsafe {
            self.nodes
                .add(index as usize)
                .cast::<u8>()
                .add(8)
                .cast::<u32>()
                .write(value);
        }
    }

    fn push(&mut self, start: u32, end: u32) -> Result<(), c_int> {
        if self.fragment_count < SLOTS {
            if start > u16::MAX as u32 || end > u16::MAX as u32 {
                return Err(-1);
            }
            self.fragments[self.fragment_count] = Fragment {
                start: start as u16,
                end: end as u16,
                depth: self.depth,
            };
            self.fragment_count += 1;
        }
        Ok(())
    }

    fn pop(&mut self) -> Result<Fragment, c_int> {
        self.fragment_count = self.fragment_count.checked_sub(1).ok_or(-1)?;
        Ok(self.fragments[self.fragment_count])
    }

    unsafe fn ensure(&mut self, count: usize) -> Result<(), c_int> {
        let missing = (0..count)
            .filter(|&index| {
                index >= self.fragment_count
                    || self.fragments[self.fragment_count - index - 1].depth < self.depth
            })
            .count();
        for _ in 0..missing {
            let index = unsafe { self.node(EMPTY, b'e') }?;
            self.push(index, index)?;
        }
        Ok(())
    }

    fn push_operator(&mut self, token: u8) {
        if self.operator_count < SLOTS {
            self.operators[self.operator_count] = token;
            self.marks[self.operator_count] = self.capture_next;
            self.operator_count += 1;
        }
    }

    unsafe fn operator(&mut self, token: u8) -> Result<(), c_int> {
        unsafe {
            match token {
                CLOSE => {
                    if self.depth != 0 {
                        self.evaluate(CLOSE)?;
                        self.expecting = false;
                    }
                }
                CAPTURE | GROUP => {
                    if token == CAPTURE && self.capture_next > 16 {
                        return Ok(());
                    }
                    if !self.expecting {
                        self.evaluate(CONCAT)?;
                        self.push_operator(CONCAT);
                        self.expecting = true;
                    }
                    self.push_operator(token);
                    if token == CAPTURE {
                        self.capture_depth += 1;
                        self.capture_next += 1;
                    }
                    self.depth += 1;
                    self.expecting = true;
                }
                _ => {
                    self.evaluate(token)?;
                    self.push_operator(token);
                    self.expecting = !(STAR..=OPTIONAL_LAZY).contains(&token);
                }
            }
        }
        Ok(())
    }

    unsafe fn token(&mut self, token: u8) -> Result<(), c_int> {
        unsafe {
            if token & 0x30 == 0x20 {
                return self.operator(token);
            }
            if !self.expecting {
                self.operator(CONCAT)?;
            }
            let index = self.node(token, b'_')?;
            match token {
                LITERAL => self
                    .nodes
                    .add(index as usize)
                    .cast::<u8>()
                    .add(8)
                    .write(self.lexer.character),
                CLASS => {
                    let length = self.lexer.range_bytes;
                    let payload = super::allocate(self.context, length + 8).cast::<u32>();
                    if payload.is_null() {
                        return Err(-4);
                    }
                    payload.write(1);
                    payload.add(1).write(length as u32);
                    std::ptr::copy_nonoverlapping(
                        self.lexer.ranges.as_ptr(),
                        payload.add(2).cast::<u8>(),
                        length,
                    );
                    (*self.nodes.add(index as usize)).payload = payload as usize;
                }
                _ => {}
            }
            self.push(index, index)?;
            self.expecting = false;
        }
        Ok(())
    }

    unsafe fn accept(&mut self) -> Result<(), c_int> {
        unsafe {
            self.ensure(1)?;
            let fragment = self.pop()?;
            let index = self.node(END, b'E')?;
            self.last = index;
            self.next(fragment.end as u32, index);
            self.push(fragment.start as u32, index)
        }
    }

    unsafe fn evaluate(&mut self, incoming: u8) -> Result<(), c_int> {
        unsafe {
            loop {
                if self.operator_count == 0 {
                    if incoming == CLOSE {
                        self.accept()?;
                        continue;
                    }
                    return Ok(());
                }
                if incoming != CLOSE && self.operators[self.operator_count - 1] < incoming {
                    return Ok(());
                }
                self.operator_count -= 1;
                let token = self.operators[self.operator_count];
                match token {
                    FINISH_STACK => {
                        self.ensure(1)?;
                        (*self.nfa).root = self.pop()?.start as u32;
                    }
                    END => self.accept()?,
                    CAPTURE => {
                        self.ensure(1)?;
                        let fragment = self.pop()?;
                        let end = self.node(CLOSE, b')')?;
                        let start = self.node(CAPTURE, b'(')?;
                        self.next(start, fragment.start as u32);
                        self.next(fragment.end as u32, end);
                        let mark = self.marks[self.operator_count];
                        self.value(start, mark);
                        self.value(end, mark);
                        self.depth = self.depth.wrapping_sub(1);
                        self.capture_depth = self.capture_depth.wrapping_sub(1);
                        self.push(start, end)?;
                        return Ok(());
                    }
                    GROUP => {
                        self.ensure(1)?;
                        self.depth = self.depth.wrapping_sub(1);
                        return Ok(());
                    }
                    CONCAT => {
                        self.ensure(2)?;
                        let right = self.pop()?;
                        let left = self.pop()?;
                        self.next(left.end as u32, right.start as u32);
                        self.push(left.start as u32, right.end as u32)?;
                    }
                    ALTERNATE => {
                        self.ensure(2)?;
                        let mut right = self.pop()?;
                        let left = self.pop()?;
                        if self.depth == 1
                            && self.anchored
                            && (*self.nodes.add(right.start as usize)).kind != START
                        {
                            let any = self.node(ANY, b'.')?;
                            let split = self.node(ALTERNATE, b'*')?;
                            self.next(split, right.start as u32);
                            self.value(split, any);
                            self.next(any, split);
                            right.start = u16::try_from(split).map_err(|_| -1)?;
                        }
                        let end = self.node(EMPTY, b's')?;
                        let split = self.node(ALTERNATE, b'|')?;
                        self.next(split, left.start as u32);
                        self.value(split, right.start as u32);
                        self.next(left.end as u32, end);
                        self.next(right.end as u32, end);
                        self.push(split, end)?;
                    }
                    STAR | PLUS | OPTIONAL | OPTIONAL_LAZY => {
                        self.ensure(1)?;
                        let fragment = self.pop()?;
                        let end = self.node(EMPTY, b's')?;
                        let descriptor = match token {
                            STAR => b'*',
                            PLUS => b'+',
                            _ => b'?',
                        };
                        let split = self.node(ALTERNATE, descriptor)?;
                        if token == OPTIONAL_LAZY {
                            self.next(split, end);
                            self.value(split, fragment.start as u32);
                        } else {
                            self.next(split, fragment.start as u32);
                            self.value(split, end);
                        }
                        self.next(
                            fragment.end as u32,
                            if token == STAR || token == PLUS {
                                split
                            } else {
                                end
                            },
                        );
                        self.push(
                            if token == PLUS {
                                fragment.start as u32
                            } else {
                                split
                            },
                            end,
                        )?;
                    }
                    STAR_LAZY | PLUS_LAZY => {
                        self.ensure(1)?;
                        let fragment = self.pop()?;
                        let split =
                            self.node(ALTERNATE, if token == STAR_LAZY { b'*' } else { b'+' })?;
                        self.value(split, fragment.start as u32);
                        self.next(fragment.end as u32, split);
                        self.push(
                            if token == STAR_LAZY {
                                split
                            } else {
                                fragment.start as u32
                            },
                            split,
                        )?;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub unsafe extern "C" fn compile(
    context: *mut Context,
    bytes: *const u8,
    length: usize,
    tag: c_int,
) -> c_int {
    let option = unsafe { (*context).flags & 1 != 0 };
    if length > MAX_LENGTH {
        return -1;
    }
    let nfa = unsafe { super::allocate(context, 96 * length + 152) }.cast::<Nfa>();
    if nfa.is_null() {
        return -4;
    }
    unsafe {
        (*nfa).context = context;
        (*nfa).count = 0;
        (*nfa).auxiliary = [0; 2];
        (*nfa).reserved = 0;
        (*nfa).capacity = (6 * length + 6) as u32;
    }
    let mut parser = Parser {
        fragments: [Fragment::default(); SLOTS],
        fragment_count: 0,
        operators: [0; SLOTS],
        marks: [0; SLOTS],
        operator_count: 1,
        depth: 0,
        capture_depth: 0,
        capture_next: 0,
        expecting: true,
        anchored: false,
        context,
        nfa,
        nodes: unsafe { nfa.add(1).cast() },
        last: 0,
        lexer: Lexer::new(bytes, length, option),
    };
    parser.operators[0] = FINISH_STACK;
    let result = (|| unsafe {
        let mut token = parser.lexer.next();
        parser.anchored = token == START;
        if !parser.anchored {
            parser.token(ANY)?;
            parser.operator(STAR_LAZY)?;
        }
        parser.operator(if option { GROUP } else { CAPTURE })?;
        loop {
            parser.token(token)?;
            token = parser.lexer.next();
            if token == END {
                break;
            }
        }
        if parser.depth != 0 {
            parser.evaluate(CLOSE)?;
            parser.expecting = false;
            if parser.depth != 0 {
                return Err(-5);
            }
        }
        parser.operator(END)?;
        parser.evaluate(FINISH_STACK)?;
        parser.value(parser.last, tag as u32);
        (*context).nfa = nfa;
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            // Native compile errors release the arena without walking its nodes.
            unsafe { super::release(context, nfa.cast()) };
            error
        }
    }
}
