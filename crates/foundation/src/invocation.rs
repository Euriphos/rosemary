//! `NSInvocation` and Objective-C message forwarding (`___forwarding___`).
//!
//! Verified against macOS 15.8.3 `CoreFoundation.framework`
//! (`CoreFoundation15-NSInvocation144.json`).

use std::ffi::{CStr, CString, c_void};

use objc::class::Imp;
use objc::msg::ForwardFrame;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::signature;

#[cfg(target_arch = "aarch64")]
mod arm64;

#[repr(C)]
struct Invocation {
    isa: *const c_void,
    state: *mut State,
}

struct State {
    signature: Id,
    args: Vec<Vec<u8>>,
    ret: Vec<u8>,
    /// The return slot followed by the argument slots.
    revisions: Vec<u64>,
    retained: RetainedValues,
    arguments_retained: bool,
}

impl State {
    fn slot(&mut self, position: usize) -> &mut Vec<u8> {
        if position == 0 {
            &mut self.ret
        } else {
            &mut self.args[position - 1]
        }
    }

    fn position(&self, index: isize, method: &str) -> usize {
        if index == -1 {
            return 0;
        }
        if let Ok(index) = usize::try_from(index)
            && index < self.args.len()
        {
            return index + 1;
        }
        objc::fail!(
            "-[NSInvocation {method}]: index ({index}) out of bounds [-1, {}]",
            self.args.len().saturating_sub(1)
        );
    }
}

impl Drop for State {
    fn drop(&mut self) {
        objc::arc::release(self.signature);
    }
}

#[derive(Default)]
struct RetainedValues {
    objects: Vec<Id>,
    strings: Vec<CString>,
}

impl Drop for RetainedValues {
    fn drop(&mut self) {
        for object in self.objects.drain(..) {
            objc::arc::release(object);
        }
    }
}

fn invocation_class() -> &'static objc::class::Class {
    corefoundation::base::register(
        c"NSInvocation",
        None,
        std::mem::size_of::<Invocation>(),
        false,
    )
}

fn is_invocation(object: Id) -> bool {
    if object.is_null() {
        return false;
    }
    // SAFETY: non-null object pointer handed to Foundation.
    unsafe { objc::object::class_of(object) }.is_some_and(|c| std::ptr::eq(c, invocation_class()))
}

fn state_mut(receiver: Id) -> &'static mut State {
    // SAFETY: these methods are installed on NSInvocation. The box belongs to
    // this receiver until deallocation.
    let state = unsafe { (*(receiver as *mut Invocation)).state.as_mut() };
    state.unwrap_or_else(|| objc::fail!("NSInvocation used before initialization"))
}

fn new_invocation(class: &'static objc::class::Class, sig: Id) -> Id {
    if !signature::is_signature(sig) {
        objc::fail!("+[NSInvocation invocationWithMethodSignature:]: signature cannot be nil");
    }
    let ret_len = signature::type_size_and_align(signature::return_type_bytes(sig))
        .map_or(0, |(size, _)| size);
    let types = signature::argument_types(sig);
    let args = types
        .iter()
        .map(|ty| {
            let len = signature::type_size_and_align(ty.as_bytes())
                .map_or(8, |(size, _)| size)
                .max(1);
            vec![0u8; len]
        })
        .collect();
    let boxed = Box::new(State {
        signature: objc::arc::retain(sig),
        args,
        ret: vec![0u8; ret_len],
        revisions: vec![0; types.len() + 1],
        retained: RetainedValues::default(),
        arguments_retained: false,
    });
    // SAFETY: `Invocation` begins with `isa` and matches the registered size.
    let raw = unsafe { corefoundation::base::allocate::<Invocation>(class) };
    // SAFETY: fresh instance whose payload belongs to this initializer.
    unsafe { (*raw).state = Box::into_raw(boxed) };
    raw as Id
}

fn allocate_invocation(sig: Id) -> Id {
    objc::arc::autorelease(new_invocation(invocation_class(), sig))
}

fn retain_value(slot: &mut [u8], ty: &[u8]) -> RetainedValues {
    let mut retained = RetainedValues::default();
    let mut fields = Vec::new();
    if signature::flatten_leaves(ty, 0, &mut fields).is_none() {
        return retained;
    }
    for (offset, kind, size) in fields {
        if !matches!(kind, b'@' | b'*') || size != size_of::<Id>() {
            continue;
        }
        let address = read_le_qword(slot, offset);
        if address == 0 {
            continue;
        }
        let owned = if kind == b'@' {
            // ARC returns the copied heap pointer when the argument is a stack block.
            let value = objc::arc::retain(address as Id);
            retained.objects.push(value);
            value as u64
        } else {
            // SAFETY: the encoding and caller supply a NUL-terminated C string.
            let value = unsafe { CStr::from_ptr(address as *const _) }.to_owned();
            let pointer = value.as_ptr();
            retained.strings.push(value);
            pointer as u64
        };
        write_le_qword(slot, offset, owned);
    }
    retained
}

/// Copy blocks using detached bytes so a guest copy helper can reenter the
/// invocation. A write from that helper takes precedence over this one.
fn store_retained(receiver: Id, position: usize, revision: u64, mut bytes: Vec<u8>) {
    let sig = state_mut(receiver).signature;
    let ty = match position {
        0 => signature::return_type_bytes(sig),
        _ => signature::argument_types(sig)[position - 1].as_bytes(),
    };
    let mut retained = retain_value(&mut bytes, ty);
    {
        let state = state_mut(receiver);
        if state.revisions[position] == revision {
            *state.slot(position) = bytes;
            state.retained.objects.append(&mut retained.objects);
            state.retained.strings.append(&mut retained.strings);
        }
    }
}

fn store(receiver: Id, position: usize, bytes: Vec<u8>) {
    let revision = {
        let state = state_mut(receiver);
        state.revisions[position] = state.revisions[position].wrapping_add(1);
        if !state.arguments_retained {
            *state.slot(position) = bytes;
            return;
        }
        state.revisions[position]
    };
    let keep = objc::arc::retain(receiver);
    store_retained(receiver, position, revision, bytes);
    objc::arc::release(keep);
}

unsafe extern "C" fn invocation_with_signature(_class: Id, _sel: Sel, sig: Id) -> Id {
    allocate_invocation(sig)
}

unsafe extern "C" fn invocation_with_signature_and_frame(
    _class: Id,
    _sel: Sel,
    sig: Id,
    frame: *mut c_void,
) -> Id {
    let invocation = allocate_invocation(sig);
    if frame.is_null() || signature::argument_types(sig).is_empty() {
        return invocation;
    }
    let frame = frame.cast::<u8>();
    if darwin::sysctl::guest_arch() == darwin::sysctl::GuestArch::X86_64 {
        let mut integers = [0; 8];
        for (index, word) in integers[..6].iter_mut().enumerate() {
            // SAFETY: frame contains at least frameLength readable bytes.
            *word = unsafe { frame.add(index * 8).cast::<u64>().read_unaligned() };
        }
        let vectors = std::array::from_fn(|index| {
            // SAFETY: the Intel frame contains all eight XMM slots.
            unsafe {
                frame
                    .add(SYSV_FRAME_VECTORS + index * 16)
                    .cast::<u128>()
                    .read_unaligned()
            }
        });
        unpack_sysv(
            invocation,
            &integers,
            &vectors,
            SysvArguments::private_frame(signature::return_type_bytes(sig)),
            |index| {
                // SAFETY: frameLength includes the stack slots of the signature.
                Some(unsafe {
                    frame
                        .add(SYSV_FRAME_STACK + index * 8)
                        .cast::<u64>()
                        .read_unaligned()
                })
            },
        );
    } else {
        let state = state_mut(invocation);
        let len = signature::encoded_frame_length(sig);
        for (&offset, slot) in signature::argument_offsets(sig).iter().zip(&mut state.args) {
            if offset <= len && slot.len() <= len - offset {
                // SAFETY: the slot is within the caller's encoded frame length.
                unsafe {
                    std::ptr::copy_nonoverlapping(frame.add(offset), slot.as_mut_ptr(), slot.len())
                };
            }
        }
    }
    invocation
}

/// `-[NSInvocation init]` releases `self` and returns `nil` on macOS
/// (`0x18f819` in `CoreFoundation`).
unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    objc::arc::release(receiver);
    std::ptr::null_mut()
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: a generic +alloc zeroes the ivar. A factory-created invocation
    // owns the box, while -init may release an object with an empty ivar.
    let state = unsafe {
        std::mem::replace(
            &mut (*(receiver as *mut Invocation)).state,
            std::ptr::null_mut(),
        )
    };
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state)) };
    }
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn copy_with_zone(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    // Native copies the signature and the retention mode into a fresh frame.
    let src = state_mut(receiver);
    // SAFETY: installed on a live NSInvocation or a subclass.
    let class = unsafe { objc::object::class_of(receiver) }.expect("NSInvocation class");
    let copy = new_invocation(class, src.signature);
    if src.arguments_retained {
        state_mut(copy).arguments_retained = true;
    }
    copy
}

unsafe extern "C" fn method_signature(receiver: Id, _sel: Sel) -> Id {
    state_mut(receiver).signature
}

unsafe extern "C" fn get_argument(receiver: Id, _sel: Sel, dst: *mut c_void, index: isize) {
    if dst.is_null() {
        objc::fail!("-[NSInvocation getArgument:atIndex:]: NULL address argument");
    }
    let state = state_mut(receiver);
    let position = state.position(index, "getArgument:atIndex:");
    let src = state.slot(position);
    if !src.is_empty() {
        // SAFETY: caller supplies a buffer large enough for the encoded type.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), src.len()) };
    }
}

unsafe extern "C" fn set_argument(receiver: Id, _sel: Sel, src: *const c_void, index: isize) {
    if src.is_null() {
        objc::fail!("-[NSInvocation setArgument:atIndex:]: NULL address argument");
    }
    let (position, size) = {
        let state = state_mut(receiver);
        let position = state.position(index, "setArgument:atIndex:");
        (position, state.slot(position).len())
    };
    // SAFETY: caller supplies a buffer holding the encoded argument value.
    let bytes = unsafe { std::slice::from_raw_parts(src.cast::<u8>(), size) }.to_vec();
    store(receiver, position, bytes);
}

unsafe extern "C" fn target(receiver: Id, sel: Sel) -> Id {
    let mut out: Id = std::ptr::null_mut();
    unsafe { get_argument(receiver, sel, (&raw mut out).cast(), 0) };
    out
}

unsafe extern "C" fn set_target(receiver: Id, sel: Sel, value: Id) {
    unsafe { set_argument(receiver, sel, (&raw const value).cast(), 0) };
}

unsafe extern "C" fn selector(receiver: Id, sel: Sel) -> Sel {
    let mut out: Sel = std::ptr::null();
    unsafe { get_argument(receiver, sel, (&raw mut out).cast(), 1) };
    out
}

unsafe extern "C" fn set_selector(receiver: Id, sel: Sel, value: Sel) {
    unsafe { set_argument(receiver, sel, (&raw const value).cast(), 1) };
}

unsafe extern "C" fn get_return_value(receiver: Id, sel: Sel, dst: *mut c_void) {
    unsafe { get_argument(receiver, sel, dst, -1) };
}

unsafe extern "C" fn set_return_value(receiver: Id, sel: Sel, src: *const c_void) {
    unsafe { set_argument(receiver, sel, src, -1) };
}

unsafe extern "C" fn retain_arguments(receiver: Id, _sel: Sel) {
    let revisions = {
        let state = state_mut(receiver);
        if std::mem::replace(&mut state.arguments_retained, true) {
            return;
        }
        state.revisions.clone()
    };
    let keep = objc::arc::retain(receiver);
    for (position, revision) in revisions.into_iter().enumerate() {
        let state = state_mut(receiver);
        if state.revisions[position] == revision {
            let bytes = state.slot(position).clone();
            store_retained(receiver, position, revision, bytes);
        }
    }
    objc::arc::release(keep);
}

unsafe extern "C" fn arguments_retained(receiver: Id, _sel: Sel) -> bool {
    state_mut(receiver).arguments_retained
}

unsafe extern "C" fn invoke(receiver: Id, _sel: Sel) {
    invoke_impl(receiver, None);
}

unsafe extern "C" fn invoke_with_target(receiver: Id, sel: Sel, new_target: Id) {
    unsafe { set_target(receiver, sel, new_target) };
    invoke_impl(receiver, None);
}

unsafe extern "C" fn invoke_using_imp(receiver: Id, _sel: Sel, imp: *const c_void) {
    if !imp.is_null() {
        invoke_impl(receiver, Some(imp));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eightbyte {
    Int,
    Float,
}

enum ValueClass {
    Void,
    Registers {
        size: usize,
        chunks: [Option<Eightbyte>; 2],
    },
    Memory {
        size: usize,
    },
}

fn classify_sysv(encoding: &[u8]) -> ValueClass {
    let stripped = signature::strip_qualifiers(encoding);
    let Some(&head) = stripped.first() else {
        return ValueClass::Void;
    };
    if head == b'v' {
        return ValueClass::Void;
    }
    let Some((size, _align)) = signature::type_size_and_align(stripped) else {
        return ValueClass::Registers {
            size: 8,
            chunks: [Some(Eightbyte::Int), None],
        };
    };
    if size == 0 {
        return ValueClass::Void;
    }
    if !matches!(head, b'{' | b'[') {
        let kind = match head {
            b'f' | b'd' => Eightbyte::Float,
            b'D' => return ValueClass::Memory { size },
            _ => Eightbyte::Int,
        };
        return ValueClass::Registers {
            size,
            chunks: [Some(kind), None],
        };
    }
    if size > 16 {
        return ValueClass::Memory { size };
    }
    let mut leaves = Vec::new();
    if signature::flatten_leaves(stripped, 0, &mut leaves).is_none() || leaves.is_empty() {
        return ValueClass::Memory { size };
    }
    for &(off, _, fsize) in &leaves {
        if fsize == 0 || !off.is_multiple_of(fsize.min(8)) {
            return ValueClass::Memory { size };
        }
    }
    let mut chunks = [None, None];
    for (idx, slot) in chunks.iter_mut().enumerate().take(size.div_ceil(8)) {
        let lo = idx * 8;
        let hi = lo + 8;
        let mut any = false;
        let mut has_int = false;
        for &(off, code, fsize) in &leaves {
            if off < hi && off + fsize > lo {
                any = true;
                if !matches!(code, b'f' | b'd') {
                    has_int = true;
                }
            }
        }
        if any {
            *slot = Some(if has_int {
                Eightbyte::Int
            } else {
                Eightbyte::Float
            });
        }
    }
    ValueClass::Registers { size, chunks }
}

#[repr(C, align(16))]
struct RawCall {
    float_regs: [u128; 8],
    int_regs: [u64; 8],
    indirect_return: u64,
    stack_ptr: *const u64,
    stack_len: usize,
    sse_count: u64,
}

impl RawCall {
    fn new() -> Self {
        Self {
            float_regs: [0; 8],
            int_regs: [0; 8],
            indirect_return: 0,
            stack_ptr: std::ptr::null(),
            stack_len: 0,
            sse_count: 0,
        }
    }
}

const _: () = {
    assert!(std::mem::offset_of!(RawCall, float_regs) == 0);
    assert!(std::mem::offset_of!(RawCall, int_regs) == 128);
    assert!(std::mem::offset_of!(RawCall, indirect_return) == 192);
    assert!(std::mem::offset_of!(RawCall, stack_ptr) == 200);
    assert!(std::mem::offset_of!(RawCall, stack_len) == 208);
    assert!(std::mem::offset_of!(RawCall, sse_count) == 216);
};

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn call_raw(_imp: *const c_void, _raw: *mut RawCall) {
    core::arch::naked_asm!(
        "push    rbp",
        "mov     rbp, rsp",
        "push    r12",
        "push    r13",
        "mov     r12, rdi",
        "mov     r13, rsi",
        "mov     rcx, [r13 + 208]",
        "mov     rax, rcx",
        "add     rax, 1",
        "and     rax, -2",
        "shl     rax, 3",
        "sub     rsp, rax",
        "test    rcx, rcx",
        "jz      2f",
        "mov     rsi, [r13 + 200]",
        "mov     rdi, rsp",
        "rep     movsq",
        "2:",
        "movaps  xmm0, [r13 + 0]",
        "movaps  xmm1, [r13 + 16]",
        "movaps  xmm2, [r13 + 32]",
        "movaps  xmm3, [r13 + 48]",
        "movaps  xmm4, [r13 + 64]",
        "movaps  xmm5, [r13 + 80]",
        "movaps  xmm6, [r13 + 96]",
        "movaps  xmm7, [r13 + 112]",
        "mov     rdi, [r13 + 128]",
        "mov     rsi, [r13 + 136]",
        "mov     rdx, [r13 + 144]",
        "mov     rcx, [r13 + 152]",
        "mov     r8,  [r13 + 160]",
        "mov     r9,  [r13 + 168]",
        "mov     rax, [r13 + 216]",
        "call    r12",
        "mov     [r13 + 128], rax",
        "mov     [r13 + 136], rdx",
        "movaps  [r13 + 0], xmm0",
        "movaps  [r13 + 16], xmm1",
        "lea     rsp, [rbp - 16]",
        "pop     r13",
        "pop     r12",
        "pop     rbp",
        "ret",
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn call_raw(_imp: *const c_void, _raw: *mut RawCall) {
    core::arch::naked_asm!(
        "stp     x29, x30, [sp, #-16]!",
        "mov     x29, sp",
        "stp     x19, x20, [sp, #-16]!",
        "mov     x19, x0",
        "mov     x20, x1",
        "ldr     x9, [x20, #208]",
        "add     x10, x9, #1",
        "bic     x10, x10, #1",
        "lsl     x10, x10, #3",
        "sub     sp, sp, x10",
        "cbz     x9, 2f",
        "ldr     x11, [x20, #200]",
        "mov     x12, sp",
        "1:",
        "ldr     x13, [x11], #8",
        "str     x13, [x12], #8",
        "subs    x9, x9, #1",
        "b.ne    1b",
        "2:",
        "ldp     q0, q1, [x20, #0]",
        "ldp     q2, q3, [x20, #32]",
        "ldp     q4, q5, [x20, #64]",
        "ldp     q6, q7, [x20, #96]",
        "ldp     x0, x1, [x20, #128]",
        "ldp     x2, x3, [x20, #144]",
        "ldp     x4, x5, [x20, #160]",
        "ldp     x6, x7, [x20, #176]",
        "ldr     x8,     [x20, #192]",
        "blr     x19",
        "stp     x0, x1, [x20, #128]",
        "stp     q0, q1, [x20, #0]",
        "stp     q2, q3, [x20, #32]",
        "sub     sp, x29, #16",
        "ldp     x19, x20, [sp], #16",
        "ldp     x29, x30, [sp], #16",
        "ret",
    )
}

fn read_le_qword(bytes: &[u8], offset: usize) -> u64 {
    let mut word = [0u8; 8];
    let avail = bytes.len().saturating_sub(offset).min(8);
    if avail > 0 {
        word[..avail].copy_from_slice(&bytes[offset..offset + avail]);
    }
    u64::from_le_bytes(word)
}

fn write_le_qword(bytes: &mut [u8], offset: usize, value: u64) {
    let word = value.to_le_bytes();
    let avail = bytes.len().saturating_sub(offset).min(8);
    if avail > 0 {
        bytes[offset..offset + avail].copy_from_slice(&word[..avail]);
    }
}

enum SysvLocation {
    Void,
    Registers([Option<(Eightbyte, usize)>; 2]),
    Stack { start: usize, words: usize },
}

struct SysvArguments {
    int: usize,
    float: usize,
    stack_words: usize,
    private_frame: bool,
}

impl SysvArguments {
    fn new(stret: bool) -> Self {
        Self {
            int: usize::from(stret),
            float: 0,
            stack_words: 0,
            private_frame: false,
        }
    }

    fn private_frame(return_type: &[u8]) -> Self {
        let stret = signature::strip_qualifiers(return_type).first() != Some(&b'D')
            && sysv_uses_stret(return_type);
        Self {
            private_frame: true,
            ..Self::new(stret)
        }
    }

    fn next(&mut self, ty: &[u8]) -> SysvLocation {
        let size = match classify_sysv(ty) {
            ValueClass::Void => return SysvLocation::Void,
            ValueClass::Memory { size } => size,
            ValueClass::Registers { size, chunks } => {
                let integers = chunks
                    .iter()
                    .filter(|c| **c == Some(Eightbyte::Int))
                    .count();
                let floats = chunks
                    .iter()
                    .filter(|c| **c == Some(Eightbyte::Float))
                    .count();
                if self.int + integers <= 6 && self.float + floats <= 8 {
                    return SysvLocation::Registers(chunks.map(|piece| {
                        let bank = piece?;
                        let next = match bank {
                            Eightbyte::Int => &mut self.int,
                            Eightbyte::Float => &mut self.float,
                        };
                        let register = *next;
                        *next += 1;
                        Some((bank, register))
                    }));
                }
                size
            }
        };
        let align = if self.private_frame {
            // The private frame packs overflow slots by words even for x87
            // arguments. The machine call stack has its own alignment rules.
            1
        } else {
            signature::type_size_and_align(ty).map_or(1, |(_, align)| align.div_ceil(8))
        };
        let start = self.stack_words.next_multiple_of(align);
        let words = size.div_ceil(8);
        self.stack_words = start + words;
        SysvLocation::Stack { start, words }
    }
}

/// CoreFoundation's Intel invocation frame holds six integer registers, eight
/// XMM registers, reserved storage, then any stack arguments.
const SYSV_FRAME_VECTORS: usize = 48;
const SYSV_FRAME_STACK: usize = 224;

fn sysv_uses_stret(ty: &[u8]) -> bool {
    matches!(classify_sysv(ty), ValueClass::Memory { .. })
}

pub(crate) fn frame_length(sig: Id) -> usize {
    if darwin::sysctl::guest_arch() == darwin::sysctl::GuestArch::X86_64 {
        let types = signature::argument_types(sig);
        if types.is_empty() {
            return 0;
        }
        let mut arguments = SysvArguments::private_frame(signature::return_type_bytes(sig));
        for ty in types {
            arguments.next(ty.as_bytes());
        }
        SYSV_FRAME_STACK + arguments.stack_words * 8
    } else {
        signature::encoded_frame_length(sig)
    }
}

fn invoke_impl(receiver: Id, explicit_imp: Option<*const c_void>) {
    let (sig, arguments, mut ret) = {
        let state = state_mut(receiver);
        (
            state.signature,
            state.args.clone(),
            vec![0; state.ret.len()],
        )
    };
    if let Some(target) = arguments.first()
        && read_le_qword(target, 0) != 0
    {
        // An action can reenter NSInvocation. Its call frame is independent
        // of the object's mutable argument/return slots.
        let keep = objc::arc::retain(receiver);
        let types = signature::argument_types(sig);
        let ret_ty = signature::return_type_bytes(sig);
        #[cfg(target_arch = "x86_64")]
        invoke_sysv(types, &arguments, ret_ty, &mut ret, explicit_imp);
        #[cfg(target_arch = "aarch64")]
        invoke_arm64(types, arguments, ret_ty, &mut ret, explicit_imp);

        store(receiver, 0, ret);
        objc::arc::release(keep);
    } else {
        store(receiver, 0, ret);
    }
}

#[cfg(target_arch = "aarch64")]
fn darwin_stack(address: u64) -> bool {
    cfg!(target_vendor = "apple") || darwin::images::image_path(address).is_some()
}

#[cfg(target_arch = "aarch64")]
fn invoke_arm64(
    types: &[CString],
    mut arguments: Vec<Vec<u8>>,
    ret_ty: &[u8],
    ret: &mut [u8],
    explicit_imp: Option<*const c_void>,
) {
    let imp = explicit_imp.unwrap_or_else(|| {
        let receiver = read_le_qword(&arguments[0], 0) as Id;
        let selector = arguments
            .get(1)
            .map_or(std::ptr::null(), |slot| read_le_qword(slot, 0) as Sel);
        // SAFETY: these are the invocation's Objective-C receiver and selector.
        let (target, imp) = unsafe { objc::msg::invocation_target(receiver, selector) };
        write_le_qword(&mut arguments[0], 0, target as u64);
        imp
    });
    arm64::invoke(
        types,
        &arguments,
        ret_ty,
        ret,
        imp,
        call_raw,
        darwin_stack(imp as u64),
    );
}

#[cfg(target_arch = "x86_64")]
fn invoke_sysv(
    types: &[CString],
    values: &[Vec<u8>],
    ret_ty: &[u8],
    ret: &mut [u8],
    explicit_imp: Option<*const c_void>,
) {
    let stret = sysv_uses_stret(ret_ty);
    let mut raw = RawCall::new();
    let mut result_storage = Vec::<u128>::new();
    if stret {
        result_storage.resize(ret.len().div_ceil(16), 0);
        raw.int_regs[0] = result_storage.as_mut_ptr() as u64;
    }
    let mut arguments = SysvArguments::new(stret);
    let mut stack = Vec::new();
    for (ty, slot) in types.iter().zip(values) {
        match arguments.next(ty.as_bytes()) {
            SysvLocation::Void => {}
            SysvLocation::Registers(pieces) => {
                for (chunk, piece) in pieces.into_iter().enumerate() {
                    let Some((bank, register)) = piece else {
                        continue;
                    };
                    let value = read_le_qword(slot, chunk * 8);
                    match bank {
                        Eightbyte::Int => raw.int_regs[register] = value,
                        Eightbyte::Float => raw.float_regs[register] = u128::from(value),
                    }
                }
            }
            SysvLocation::Stack { start, words } => {
                stack.resize(start, 0);
                stack.extend((0..words).map(|chunk| read_le_qword(slot, chunk * 8)));
            }
        }
    }
    raw.stack_ptr = stack.as_ptr();
    raw.stack_len = stack.len();
    raw.sse_count = arguments.float as u64;
    let imp = explicit_imp.unwrap_or_else(|| {
        if stret {
            objc::msg::entry_stret()
        } else {
            objc::msg::entry()
        }
    });
    // SAFETY: slot allocation matches the method signature and calling convention.
    unsafe { call_raw(imp, &raw mut raw) };
    if stret {
        // SAFETY: the callee wrote ret.len() bytes into the aligned result area.
        unsafe {
            std::ptr::copy_nonoverlapping(
                result_storage.as_ptr().cast::<u8>(),
                ret.as_mut_ptr(),
                ret.len(),
            )
        };
    }
    if let ValueClass::Registers { chunks, .. } = classify_sysv(ret_ty) {
        let mut int = raw.int_regs.iter();
        let mut float = raw.float_regs.iter();
        for (chunk, bank) in chunks.into_iter().enumerate() {
            let value = match bank {
                Some(Eightbyte::Int) => *int.next().unwrap(),
                Some(Eightbyte::Float) => *float.next().unwrap() as u64,
                None => continue,
            };
            write_le_qword(ret, chunk * 8, value);
        }
    }
}

fn unpack_sysv(
    invocation: Id,
    int_regs: &[u64; 8],
    float_regs: &[u128; 8],
    mut arguments: SysvArguments,
    mut read_stack: impl FnMut(usize) -> Option<u64>,
) -> bool {
    let state = state_mut(invocation);
    for (ty, slot) in signature::argument_types(state.signature)
        .iter()
        .zip(&mut state.args)
    {
        match arguments.next(ty.as_bytes()) {
            SysvLocation::Void => {}
            SysvLocation::Registers(pieces) => {
                for (chunk, piece) in pieces.into_iter().enumerate() {
                    let Some((bank, register)) = piece else {
                        continue;
                    };
                    let value = match bank {
                        Eightbyte::Int => int_regs[register],
                        Eightbyte::Float => float_regs[register] as u64,
                    };
                    write_le_qword(slot, chunk * 8, value);
                }
            }
            SysvLocation::Stack { start, words } => {
                for chunk in 0..words {
                    let Some(value) = read_stack(start + chunk) else {
                        return false;
                    };
                    write_le_qword(slot, chunk * 8, value);
                }
            }
        }
    }
    true
}

fn pack_sysv_return(invocation: Id, int: &mut [u64; 2], float: &mut [u128; 2]) -> Option<Vec<u8>> {
    let state = state_mut(invocation);
    *int = [0; 2];
    *float = [0; 2];
    match classify_sysv(signature::return_type_bytes(state.signature)) {
        ValueClass::Void => None,
        ValueClass::Memory { .. } => Some(state.ret.clone()),
        ValueClass::Registers { chunks, .. } => {
            let mut ints = int.iter_mut();
            let mut floats = float.iter_mut();
            for (chunk, bank) in chunks.into_iter().enumerate() {
                let value = read_le_qword(&state.ret, chunk * 8);
                match bank {
                    Some(Eightbyte::Int) => *ints.next().unwrap() = value,
                    Some(Eightbyte::Float) => *floats.next().unwrap() = u128::from(value),
                    None => {}
                }
            }
            None
        }
    }
}

unsafe extern "C" fn nsobject_forward_invocation(receiver: Id, _sel: Sel, invocation: Id) {
    let missed = if is_invocation(invocation) {
        unsafe { selector(invocation, objc::sel::get("selector")) }
    } else {
        std::ptr::null()
    };
    let dne = objc::sel::get("doesNotRecognizeSelector:");
    // SAFETY: `doesNotRecognizeSelector:` is `void (id, SEL, SEL)`.
    unsafe {
        let send: unsafe extern "C" fn(Id, Sel, Sel) = std::mem::transmute(objc::msg::entry());
        send(receiver, dne, missed);
    }
}

unsafe extern "C" fn nsproxy_forward_invocation(_receiver: Id, _sel: Sel, _invocation: Id) {
    objc::fail!("*** -[NSProxy forwardInvocation:] called!");
}

unsafe extern "C" fn nsproxy_method_signature(_receiver: Id, _sel: Sel, _selector: Sel) -> Id {
    objc::fail!("*** -[NSProxy methodSignatureForSelector:] called!");
}

fn lookup_forwarding_signature(receiver: Id, sel: Sel) -> Option<Id> {
    // SAFETY: `receiver` is a non-null live object or class.
    let class = unsafe { objc::object::class_of(receiver) }?;
    objc::class::ensure_initialized(class);
    let sig_sel = objc::sel::get("methodSignatureForSelector:");
    let sig_method = class.method(sig_sel)?;
    if sig_method.implementation() == nsproxy_method_signature as *const c_void {
        return None;
    }
    let fwd_sel = objc::sel::get("forwardInvocation:");
    let fwd_method = class.method(fwd_sel)?;
    if fwd_method.implementation() == nsobject_forward_invocation as *const c_void
        || fwd_method.implementation() == nsproxy_forward_invocation as *const c_void
    {
        return None;
    }
    // SAFETY: `methodSignatureForSelector:` is `id (id, SEL, SEL)`.
    let sig = unsafe {
        let send: unsafe extern "C" fn(Id, Sel, Sel) -> Id =
            std::mem::transmute(objc::msg::entry());
        send(receiver, sig_sel, sel)
    };
    signature::is_signature(sig).then_some(sig)
}

unsafe extern "C" fn forward_from_runtime(frame_ptr: *mut ForwardFrame) -> bool {
    let frame = unsafe { &mut *frame_ptr };
    let stret_shifts_rdi = frame.stret && cfg!(target_arch = "x86_64");
    let (receiver, sel) = match stret_shifts_rdi {
        true => (frame.int_regs[1] as Id, frame.int_regs[2] as Sel),
        false => (frame.int_regs[0] as Id, frame.int_regs[1] as Sel),
    };
    if receiver.is_null() {
        return false;
    }
    let Some(sig) = lookup_forwarding_signature(receiver, sel) else {
        return false;
    };
    let invocation = allocate_invocation(sig);
    #[cfg(target_arch = "x86_64")]
    let ok = unpack_sysv(
        invocation,
        &frame.int_regs,
        &frame.float_regs,
        SysvArguments::new(stret_shifts_rdi),
        |idx| (!frame.stack_args.is_null()).then(|| unsafe { *frame.stack_args.add(idx) }),
    );
    #[cfg(target_arch = "aarch64")]
    let ok = arm64::unpack(
        signature::argument_types(sig),
        &mut state_mut(invocation).args,
        frame,
        darwin_stack(frame.return_address),
    );
    if !ok {
        return false;
    }
    let fwd_sel = objc::sel::get("forwardInvocation:");
    // SAFETY: `forwardInvocation:` is `void (id, SEL, NSInvocation *)`.
    unsafe {
        let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
        send(receiver, fwd_sel, invocation);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut int_out = [0u64; 2];
        let mut float_out = [0u128; 2];
        if let Some(mem_bytes) = pack_sysv_return(invocation, &mut int_out, &mut float_out) {
            let dst = frame.indirect_return as *mut u8;
            if !dst.is_null() && !mem_bytes.is_empty() {
                // SAFETY: the caller supplied the signature's struct-return buffer.
                unsafe { std::ptr::copy_nonoverlapping(mem_bytes.as_ptr(), dst, mem_bytes.len()) };
            }
            if stret_shifts_rdi {
                frame.int_regs[0] = frame.indirect_return;
            }
        } else {
            frame.int_regs[..2].copy_from_slice(&int_out);
            frame.float_regs[..2].copy_from_slice(&float_out);
        }
    }
    #[cfg(target_arch = "aarch64")]
    arm64::return_value(
        signature::return_type_bytes(sig),
        &state_mut(invocation).ret,
        frame,
    );
    true
}

/// Forward an unimplemented guest `objc_msgSend` / `objc_msgSend_stret` through
/// `-methodSignatureForSelector:` and `-forwardInvocation:` when the receiver's
/// class overrides `-forwardInvocation:`.
///
/// Returns `Ok(None)` when the receiver does not forward `sel`, `Err(idx)` when
/// reading stack word `idx` failed, and `Ok(Some((int_ret, float_ret, stret_bytes)))`
/// when `-forwardInvocation:` handled the message.
/// # Safety
///
/// `receiver` must be null or a valid Objective-C object pointer, and `sel`
/// must be null or a registered selector.
pub unsafe fn forward_guest_send(
    receiver: Id,
    sel: Sel,
    int_regs: &[u64; 6],
    xmm_regs: &[[u64; 2]; 8],
    stret: bool,
    mut read_stack: impl FnMut(usize) -> Result<u64, usize>,
) -> Result<Option<([u64; 2], [u64; 2], Option<Vec<u8>>)>, usize> {
    if receiver.is_null() {
        return Ok(None);
    }
    let Some(sig) = lookup_forwarding_signature(receiver, sel) else {
        return Ok(None);
    };
    let mut ints = [0u64; 8];
    ints[..6].copy_from_slice(int_regs);
    let mut floats = [0u128; 8];
    for (dst, src) in floats.iter_mut().zip(xmm_regs.iter()) {
        *dst = u128::from(src[0]) | (u128::from(src[1]) << 64);
    }
    let invocation = allocate_invocation(sig);
    let mut stack_err = None;
    let ok = unpack_sysv(
        invocation,
        &ints,
        &floats,
        SysvArguments::new(stret),
        |idx| match read_stack(idx) {
            Ok(w) => Some(w),
            Err(e) => {
                stack_err = Some(e);
                None
            }
        },
    );
    if let Some(err) = stack_err {
        return Err(err);
    }
    if !ok {
        return Ok(None);
    }
    let fwd_sel = objc::sel::get("forwardInvocation:");
    // SAFETY: `forwardInvocation:` is `void (id, SEL, NSInvocation *)`.
    unsafe {
        let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
        send(receiver, fwd_sel, invocation);
    }
    let mut int_out = [0u64; 2];
    let mut float_out = [0u128; 2];
    let mem_bytes = pack_sysv_return(invocation, &mut int_out, &mut float_out);
    Ok(Some((
        int_out,
        [float_out[0] as u64, float_out[1] as u64],
        mem_bytes,
    )))
}

pub(crate) fn install() {
    let class = invocation_class();
    class_methods!(class, {
        "invocationWithMethodSignature:" => invocation_with_signature, c"@24@0:8@16";
        "_invocationWithMethodSignature:frame:" => invocation_with_signature_and_frame,
            c"@32@0:8@16^v24";
    });
    methods!(class, {
        "init" => init, c"@16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
        "copyWithZone:" => copy_with_zone, c"@24@0:8^{_NSZone=}16";
        "methodSignature" => method_signature, c"@16@0:8";
        "getArgument:atIndex:" => get_argument, c"v32@0:8^v16q24";
        "setArgument:atIndex:" => set_argument, c"v32@0:8^v16q24";
        "target" => target, c"@16@0:8";
        "setTarget:" => set_target, c"v24@0:8@16";
        "selector" => selector, c":16@0:8";
        "setSelector:" => set_selector, c"v24@0:8:16";
        "getReturnValue:" => get_return_value, c"v24@0:8^v16";
        "setReturnValue:" => set_return_value, c"v24@0:8^v16";
        "retainArguments" => retain_arguments, c"v16@0:8";
        "argumentsRetained" => arguments_retained, c"B16@0:8";
        "invoke" => invoke, c"v16@0:8";
        "invokeWithTarget:" => invoke_with_target, c"v24@0:8@16";
        "invokeUsingIMP:" => invoke_using_imp, c"v24@0:8^?16";
    });

    let nsobject = objc::class::lookup(c"NSObject").expect("NSObject");
    methods!(nsobject, {
        "forwardInvocation:" => nsobject_forward_invocation, c"v24@0:8@16";
    });
    class_methods!(nsobject, {
        "forwardInvocation:" => nsobject_forward_invocation, c"v24@0:8@16";
    });

    if let Some(nsproxy) = objc::class::lookup(c"NSProxy") {
        nsproxy.add_method(
            objc::sel::get("forwardInvocation:"),
            nsproxy_forward_invocation as Imp,
            c"v24@0:8@16",
        );
        nsproxy.add_method(
            objc::sel::get("methodSignatureForSelector:"),
            nsproxy_method_signature as Imp,
            c"@24@0:8:16",
        );
    }

    objc::msg::set_forward_handler(forward_from_runtime);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_signature(types: &CStr) -> Id {
        let class = objc::class::lookup(c"NSMethodSignature").unwrap();
        // SAFETY: signatureWithObjCTypes: accepts this NUL-terminated encoding.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel, *const std::ffi::c_char) -> Id =
                std::mem::transmute(objc::msg::entry());
            send(
                objc::class::ptr(class) as Id,
                objc::sel::get("signatureWithObjCTypes:"),
                types.as_ptr(),
            )
        }
    }

    #[test]
    fn generic_invocation_init_releases_empty_storage_and_returns_nil() {
        crate::bootstrap();
        let class = objc::class::ptr(invocation_class()) as Id;
        // SAFETY: both selectors take only self and _cmd.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let object = send(class, objc::sel::get("alloc"));
            assert!(!object.is_null());
            assert!(send(object, objc::sel::get("init")).is_null());
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn private_factory_imports_intel_register_and_spilled_arguments() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let sig = make_signature(c"v64@0:8q16d24q32q40q48q56");
        let mut frame = vec![0; frame_length(sig)];
        assert_eq!(frame.len(), SYSV_FRAME_STACK + 8);
        write_le_qword(&mut frame, 16, 17);
        write_le_qword(&mut frame, SYSV_FRAME_VECTORS, 3.75f64.to_bits());
        write_le_qword(&mut frame, SYSV_FRAME_STACK, 81);
        // SAFETY: the buffer has the frame length negotiated by this signature.
        let invocation = unsafe {
            invocation_with_signature_and_frame(
                std::ptr::null_mut(),
                objc::sel::get("_invocationWithMethodSignature:frame:"),
                sig,
                frame.as_mut_ptr().cast(),
            )
        };
        let values = &state_mut(invocation).args;
        assert_eq!(read_le_qword(&values[2], 0), 17);
        assert_eq!(f64::from_bits(read_le_qword(&values[3], 0)), 3.75);
        assert_eq!(read_le_qword(&values[7], 0), 81);
        objc::arc::pool_pop(pool);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn intel_private_frame_keeps_long_double_separate_from_its_machine_call_layout() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let sig = make_signature(c"D72@0:8q16q24q32q40q48D56");
        let mut frame = vec![0; frame_length(sig)];
        assert_eq!(frame.len(), SYSV_FRAME_STACK + 24);
        write_le_qword(&mut frame, 0, 47);
        write_le_qword(&mut frame, SYSV_FRAME_STACK, 61);
        write_le_qword(&mut frame, SYSV_FRAME_STACK + 8, 71);
        // SAFETY: the source is a frame of the length returned for this signature.
        let invocation = unsafe {
            invocation_with_signature_and_frame(
                std::ptr::null_mut(),
                std::ptr::null(),
                sig,
                frame.as_mut_ptr().cast(),
            )
        };
        let values = &state_mut(invocation).args;
        assert_eq!(read_le_qword(&values[0], 0), 47);
        assert_eq!(read_le_qword(&values[6], 0), 61);
        assert_eq!(read_le_qword(&values[7], 0), 71);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn retaining_pointer_arguments_writes_owned_values_into_the_frame() {
        #[repr(C)]
        struct Block {
            isa: *const objc::class::Class,
            flags: i32,
            reserved: i32,
            invoke: *const c_void,
            descriptor: *const [usize; 2],
        }
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let sig = make_signature(c"v32@0:8@?16*24");
        let invocation = allocate_invocation(sig);
        let descriptor = [0, size_of::<Block>()];
        let mut literal = Block {
            isa: objc::class::ptr(objc::class::lookup(c"__NSStackBlock__").unwrap()),
            flags: 0,
            reserved: 0,
            invoke: std::ptr::null(),
            descriptor: &raw const descriptor,
        };
        let block = (&raw mut literal).cast::<c_void>();
        let mut original = *b"hello\0";
        let text = original.as_ptr();
        let set = objc::sel::get("setArgument:atIndex:");
        // SAFETY: each pointer slot and the stack block have the encoded layout.
        unsafe {
            set_argument(invocation, set, (&raw const block).cast(), 2);
            set_argument(invocation, set, (&raw const text).cast(), 3);
            retain_arguments(invocation, objc::sel::get("retainArguments"));
        }
        original[0] = b'X';
        let values = &state_mut(invocation).args;
        let copied_block = read_le_qword(&values[2], 0) as Id;
        let copied_text = read_le_qword(&values[3], 0) as *const std::ffi::c_char;
        assert!(!copied_block.is_null());
        assert_ne!(copied_block as usize, block as usize);
        assert_ne!(copied_text as usize, text as usize);
        assert_eq!(original, *b"Xello\0");
        // SAFETY: the invocation retained the copied NUL-terminated argument.
        assert_eq!(unsafe { CStr::from_ptr(copied_text) }, c"hello");

        let copy = unsafe {
            copy_with_zone(
                invocation,
                objc::sel::get("copyWithZone:"),
                std::ptr::null_mut(),
            )
        };
        assert!(state_mut(copy).arguments_retained);
        assert_eq!(read_le_qword(&state_mut(copy).args[2], 0), 0);
        assert_eq!(read_le_qword(&state_mut(copy).args[3], 0), 0);
        objc::arc::release(copy);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn a_block_copy_helper_can_replace_its_own_invocation_argument() {
        #[repr(C)]
        struct Descriptor {
            reserved: usize,
            size: usize,
            copy: unsafe extern "C" fn(*mut c_void, *const c_void),
            dispose: Option<unsafe extern "C" fn(*mut c_void)>,
        }
        #[repr(C)]
        struct Block {
            isa: *const objc::class::Class,
            flags: i32,
            reserved: i32,
            invoke: *const c_void,
            descriptor: *const Descriptor,
            invocation: Id,
        }
        unsafe extern "C" fn clear_argument(_: *mut c_void, source: *const c_void) {
            let nil: Id = std::ptr::null_mut();
            // SAFETY: this helper is installed only on the live test block.
            unsafe {
                set_argument(
                    (*source.cast::<Block>()).invocation,
                    objc::sel::get("setArgument:atIndex:"),
                    (&raw const nil).cast(),
                    2,
                );
            }
        }

        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let invocation = allocate_invocation(make_signature(c"v24@0:8@?16"));
        let descriptor = Descriptor {
            reserved: 0,
            size: size_of::<Block>(),
            copy: clear_argument,
            dispose: None,
        };
        let mut literal = Block {
            isa: objc::class::ptr(objc::class::lookup(c"__NSStackBlock__").unwrap()),
            flags: 1 << 25,
            reserved: 0,
            invoke: std::ptr::null(),
            descriptor: &raw const descriptor,
            invocation,
        };
        let block = (&raw mut literal).cast::<c_void>();
        // SAFETY: this is the valid stack block described above.
        unsafe {
            set_argument(invocation, std::ptr::null(), (&raw const block).cast(), 2);
            retain_arguments(invocation, std::ptr::null());
        }
        assert_eq!(read_le_qword(&state_mut(invocation).args[2], 0), 0);
        objc::arc::pool_pop(pool);
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Pair {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Quad {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
    }

    #[repr(C)]
    struct ProxyObj {
        isa: *const c_void,
        target: Id,
    }

    unsafe extern "C" fn add_mixed(
        _self: Id,
        _sel: Sel,
        a: i64,
        b: f64,
        c: i64,
        d: i64,
        e: i64,
        f: i64,
        g: i64,
    ) -> f64 {
        (a + c + d + e + f + g) as f64 + b
    }

    unsafe extern "C" fn scale_pair(_self: Id, _sel: Sel, pair: Pair, factor: f64) -> Pair {
        Pair {
            x: pair.x * factor,
            y: pair.y * factor,
        }
    }

    unsafe extern "C" fn shift_quad(_self: Id, _sel: Sel, quad: Quad, delta: f64) -> Quad {
        Quad {
            a: quad.a + delta,
            b: quad.b + delta,
            c: quad.c + delta,
            d: quad.d + delta,
        }
    }

    unsafe extern "C" fn proxy_method_signature(receiver: Id, _sel: Sel, selector: Sel) -> Id {
        let target = unsafe { (*(receiver as *const ProxyObj)).target };
        let sig_sel = objc::sel::get("methodSignatureForSelector:");
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Sel) -> Id =
                std::mem::transmute(objc::msg::entry());
            send(target, sig_sel, selector)
        }
    }

    unsafe extern "C" fn proxy_forward_invocation(receiver: Id, _sel: Sel, invocation: Id) {
        let target = unsafe { (*(receiver as *const ProxyObj)).target };
        let inv_sel = objc::sel::get("invokeWithTarget:");
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            send(invocation, inv_sel, target);
        }
    }

    #[test]
    fn forwards_scalar_stack_and_struct_messages_via_nsinvocation() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();

        let nsobject = objc::class::lookup(c"NSObject").expect("NSObject");
        let target_cls =
            objc::class::allocate_pair(Some(nsobject), c"RosemaryInvocationTarget", 0).unwrap();
        let sel_mixed = objc::sel::get("addMixed:double:c:d:e:f:g:");
        let sel_pair = objc::sel::get("scalePair:by:");
        let sel_quad = objc::sel::get("shiftQuad:by:");
        target_cls.add_method(sel_mixed, add_mixed as Imp, c"d72@0:8q16d24q32q40q48q56q64");
        target_cls.add_method(
            sel_pair,
            scale_pair as Imp,
            c"{CGPoint=dd}40@0:8{CGPoint=dd}16d32",
        );
        target_cls.add_method(
            sel_quad,
            shift_quad as Imp,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}56@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16d48",
        );
        objc::class::register_pair(target_cls);

        let nsproxy = objc::class::lookup(c"NSProxy").expect("NSProxy");
        let proxy_cls = objc::class::allocate_pair(
            Some(nsproxy),
            c"RosemaryInvocationProxy",
            std::mem::size_of::<Id>(),
        )
        .unwrap();
        proxy_cls.add_method(
            objc::sel::get("methodSignatureForSelector:"),
            proxy_method_signature as Imp,
            c"@24@0:8:16",
        );
        proxy_cls.add_method(
            objc::sel::get("forwardInvocation:"),
            proxy_forward_invocation as Imp,
            c"v24@0:8@16",
        );
        objc::class::register_pair(proxy_cls);

        let target = objc::object::create_instance(target_cls, 0);
        let proxy = objc::object::create_instance(proxy_cls, 0);
        unsafe { (*(proxy as *mut ProxyObj)).target = target };

        // 1. Mixed integer + double + stack spill argument forwarded via proxy
        let send_mixed: unsafe extern "C" fn(Id, Sel, i64, f64, i64, i64, i64, i64, i64) -> f64 =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let sum = unsafe { send_mixed(proxy, sel_mixed, 1, 0.5, 2, 3, 4, 5, 6) };
        assert_eq!(sum, 21.5);

        // 2. Register-returned 16-byte struct (`CGPoint`)
        let send_pair: unsafe extern "C" fn(Id, Sel, Pair, f64) -> Pair =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let scaled = unsafe { send_pair(proxy, sel_pair, Pair { x: 3.0, y: -4.0 }, 2.5) };
        assert_eq!(scaled, Pair { x: 7.5, y: -10.0 });

        // 3. Memory-returned 32-byte struct (`CGRect`, `_stret` on x86_64)
        let send_quad: unsafe extern "C" fn(Id, Sel, Quad, f64) -> Quad =
            unsafe { std::mem::transmute(objc::msg::entry_stret()) };
        let shifted = unsafe {
            send_quad(
                proxy,
                sel_quad,
                Quad {
                    a: 1.0,
                    b: 2.0,
                    c: 3.0,
                    d: 4.0,
                },
                10.0,
            )
        };
        assert_eq!(
            shifted,
            Quad {
                a: 11.0,
                b: 12.0,
                c: 13.0,
                d: 14.0,
            }
        );

        objc::arc::pool_pop(pool);
        objc::arc::release(proxy);
        objc::arc::release(target);
    }

    #[test]
    fn retain_arguments_keeps_target_and_object_arguments_alive() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let nsobject = objc::class::lookup(c"NSObject").expect("NSObject");
        let obj = objc::object::create_instance(nsobject, 0);
        let other = objc::object::create_instance(nsobject, 0);

        let sig_sel = objc::sel::get("methodSignatureForSelector:");
        let eq_sel = objc::sel::get("isEqual:");
        let sig = unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Sel) -> Id =
                std::mem::transmute(objc::msg::entry());
            send(obj, sig_sel, eq_sel)
        };
        assert!(!sig.is_null());

        let inv = objc::arc::retain(allocate_invocation(sig));
        unsafe {
            set_target(inv, objc::sel::get("setTarget:"), obj);
            set_selector(inv, objc::sel::get("setSelector:"), eq_sel);
            set_argument(
                inv,
                objc::sel::get("setArgument:atIndex:"),
                (&raw const other).cast(),
                2,
            );
            assert!(!arguments_retained(
                inv,
                objc::sel::get("argumentsRetained")
            ));
            retain_arguments(inv, objc::sel::get("retainArguments"));
            assert!(arguments_retained(inv, objc::sel::get("argumentsRetained")));
        }

        assert_eq!(objc::arc::retain_count(obj), 2);
        assert_eq!(objc::arc::retain_count(other), 2);

        unsafe { invoke(inv, objc::sel::get("invoke")) };
        let mut equal = true;
        unsafe {
            get_return_value(
                inv,
                objc::sel::get("getReturnValue:"),
                (&raw mut equal).cast(),
            )
        };
        assert!(!equal);

        objc::arc::release(inv);
        objc::arc::pool_pop(pool);
        assert_eq!(objc::arc::retain_count(obj), 1);
        assert_eq!(objc::arc::retain_count(other), 1);
        objc::arc::release(obj);
        objc::arc::release(other);
    }
}
