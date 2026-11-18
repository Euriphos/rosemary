pub(super) const END: u8 = 34;
pub(super) const CLOSE: u8 = 35;
pub(super) const CAPTURE: u8 = 36;
pub(super) const GROUP: u8 = 37;
pub(super) const ALTERNATE: u8 = 38;
pub(super) const CONCAT: u8 = 40;
pub(super) const STAR: u8 = 41;
pub(super) const STAR_LAZY: u8 = 42;
pub(super) const PLUS: u8 = 43;
pub(super) const PLUS_LAZY: u8 = 44;
pub(super) const OPTIONAL: u8 = 45;
pub(super) const OPTIONAL_LAZY: u8 = 46;
pub(super) const ANY: u8 = 48;
pub(super) const EMPTY: u8 = 49;
pub(super) const START: u8 = 50;
pub(super) const FINISH: u8 = 51;
pub(super) const CLASS: u8 = 52;
pub(super) const LITERAL: u8 = 16;

pub(super) struct Lexer {
    bytes: *const u8,
    length: usize,
    position: usize,
    option: bool,
    pub character: u8,
    pub ranges: [u8; 32],
    pub range_bytes: usize,
}

impl Lexer {
    pub(super) fn new(bytes: *const u8, length: usize, option: bool) -> Self {
        Self {
            bytes,
            length,
            position: 0,
            option,
            character: 0,
            ranges: [0; 32],
            range_bytes: 0,
        }
    }

    unsafe fn take(&mut self) -> Option<u8> {
        if self.position >= self.length {
            return None;
        }
        let byte = unsafe { self.bytes.add(self.position).read() };
        self.position += 1;
        Some(byte)
    }

    unsafe fn escaped(&mut self) -> Option<(u8, bool)> {
        match unsafe { self.take() }? {
            b'\\' => Some((unsafe { self.take() }?, true)),
            byte => Some((byte, false)),
        }
    }

    pub(super) unsafe fn next(&mut self) -> u8 {
        let Some((byte, escaped)) = (unsafe { self.escaped() }) else {
            return END;
        };
        if escaped {
            self.character = byte;
            return LITERAL;
        }
        let modifier =
            self.position < self.length && unsafe { self.bytes.add(self.position).read() } == b'?';
        match byte {
            b'$' => FINISH,
            b'^' => START,
            b'.' => ANY,
            b'|' => ALTERNATE,
            b')' => CLOSE,
            b'(' => {
                if modifier {
                    self.position += 1;
                }
                u8::from(self.option == modifier) ^ GROUP
            }
            b'*' | b'+' | b'?' => {
                if modifier {
                    self.position += 1;
                }
                let base = match byte {
                    b'*' => STAR,
                    b'+' => PLUS,
                    _ => OPTIONAL,
                };
                base + u8::from(modifier)
            }
            b'[' => unsafe { self.class() },
            _ => {
                self.character = byte;
                LITERAL
            }
        }
    }

    unsafe fn class(&mut self) -> u8 {
        let mut first = true;
        let mut previous = false;
        let mut pending = false;
        let mut negated = false;
        let mut count = 0;
        loop {
            self.ranges[count] = 0;
            let Some((byte, escaped)) = (unsafe { self.escaped() }) else {
                return END;
            };
            if !escaped {
                match byte {
                    b'-' if previous => {
                        pending = true;
                        first = false;
                        continue;
                    }
                    b'^' if first => {
                        negated = true;
                        continue;
                    }
                    b']' if !first => {
                        if pending {
                            self.ranges[count - 1] = b'-';
                        }
                        break;
                    }
                    _ => {}
                }
            }
            self.character = byte;
            if pending {
                self.ranges[count - 1] = byte;
                if byte < self.ranges[count - 2] {
                    self.ranges.swap(count - 1, count - 2);
                }
                pending = false;
                previous = false;
            } else {
                self.ranges[count] = byte;
                self.ranges[count + 1] = byte;
                count += 2;
                previous = true;
            }
            first = false;
            if count >= self.ranges.len() {
                break;
            }
        }
        if count > 2 {
            for current in (0..count - 2).step_by(2) {
                let mut smallest = current;
                for next in (current + 2..count).step_by(2) {
                    if self.ranges[next] < self.ranges[smallest] {
                        smallest = next;
                    }
                }
                self.ranges.swap(current, smallest);
                self.ranges.swap(current + 1, smallest + 1);
            }
            let mut last = 0;
            for next in (2..count).step_by(2) {
                if self.ranges[next] <= self.ranges[last + 1] {
                    self.ranges[last + 1] = self.ranges[last + 1].max(self.ranges[next + 1]);
                } else {
                    last += 2;
                    self.ranges[last] = self.ranges[next];
                    self.ranges[last + 1] = self.ranges[next + 1];
                }
            }
            count = last + 2;
        }
        if negated {
            let first = self.ranges[0];
            for at in (0..count - 2).step_by(2) {
                self.ranges[at] = self.ranges[at + 1].wrapping_add(1);
                self.ranges[at + 1] = self.ranges[at + 2].wrapping_sub(1);
            }
            self.ranges[count - 2] = self.ranges[count - 1].wrapping_add(1);
            self.ranges[count - 1] = first.wrapping_sub(1);
        }
        self.range_bytes = count;
        CLASS
    }
}
