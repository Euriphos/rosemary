use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::OnceLock;

use objc::object::Id;
use objc::sel::Sel;

struct GuestFunctions {
    allocate: unsafe extern "C" fn(usize) -> *mut Id,
    begin_catch: unsafe extern "C" fn(*mut c_void) -> *const Id,
    throw: u64,
}

static GUEST: OnceLock<GuestFunctions> = OnceLock::new();

pub(super) fn bind(at: &impl Fn(&str) -> Option<u64>) -> Option<u64> {
    if !darwin::cpu::runs_host_instructions() {
        return None;
    }
    let allocate = at("___cxa_allocate_exception")?;
    let cxx_begin_catch = at("___cxa_begin_catch")?;
    let throw = at("___cxa_throw")?;
    // SAFETY: these are the mapped native libc++abi entry points.
    GUEST.get_or_init(|| unsafe {
        GuestFunctions {
            allocate: std::mem::transmute::<usize, unsafe extern "C" fn(usize) -> *mut Id>(
                allocate as usize,
            ),
            begin_catch: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void) -> *const Id>(
                cxx_begin_catch as usize,
            ),
            throw,
        }
    });
    Some(begin_catch as *const () as u64)
}

unsafe extern "C" fn begin_catch_impl(exception: *mut c_void) -> Id {
    let guest = GUEST.get().expect("native libc++abi was bound");
    // SAFETY: the guest landing pad supplied the active exception. The C++
    // exception buffer holds the Objective-C object as its first word.
    let buffer = darwin::call_as_darwin!(unsafe { (guest.begin_catch)(exception) });
    if buffer.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { buffer.read() }
    }
}

#[cfg(target_arch = "x86_64")]
use begin_catch_impl as begin_catch;

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn begin_catch(_exception: *mut c_void) -> Id {
    core::arch::naked_asm!(
        "stp x18, x30, [sp, #-16]!",
        "bl {catch}",
        "ldp x18, x30, [sp], #16",
        "ret",
        catch = sym begin_catch_impl,
    );
}

pub(crate) fn install_nib_boundary() {
    let Some(method) = objc::class::lookup(c"NSNib")
        .and_then(|class| class.own_method(objc::sel::get("initWithNibNamed:bundle:")))
    else {
        return;
    };
    if method.implementation() == appkit::nib::named_initializer_imp() {
        method.set_implementation(nib_entry as objc::class::Imp);
    }
}

#[repr(C)]
struct Throw {
    buffer: *mut Id,
    type_info: u64,
    entry: u64,
    destructor: u64,
}

unsafe extern "C" fn nib_call(
    receiver: Id,
    selector: Sel,
    name: Id,
    bundle: Id,
    out: *mut Throw,
    return_address: u64,
) -> Id {
    // SAFETY: this thunk replaces the initializer with the same ABI.
    let init: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
        unsafe { std::mem::transmute(appkit::nib::named_initializer_imp()) };
    let call = || unsafe { init(receiver, selector, name, bundle) };
    // Only unwind to a guest caller. A nested Cocoa call from Rust has a host
    // frame between this initializer and the guest.
    let binding = GUEST
        .get()
        .filter(|_| darwin::images::image_path(return_address).is_some())
        .and_then(|guest| {
            let class = objc::class::lookup(c"NSException")?;
            Some((guest, super::record_for(class)?))
        });
    let (result, pending) = if binding.is_some() {
        foundation::exception::capture_raise(receiver, call)
    } else {
        (call(), None)
    };
    // SAFETY: the entry thunk reserved a complete Throw on its stack.
    unsafe {
        out.write(Throw {
            buffer: std::ptr::null_mut(),
            type_info: 0,
            entry: 0,
            destructor: 0,
        })
    };
    if let (Some(pending), Some((guest, type_info))) = (pending, binding) {
        let object = objc::arc::retain(pending.into_object());
        // SAFETY: libc++abi reserves enough aligned storage for the object
        // pointer. The naked entry takes over only after the helper returns.
        unsafe {
            let buffer = darwin::call_as_darwin!((guest.allocate)(size_of::<Id>()));
            buffer.write(object);
            out.write(Throw {
                buffer,
                type_info,
                entry: guest.throw,
                destructor: super::destructor(),
            });
        }
    }
    result
}

/// Leave the sender's return address in place for `__cxa_throw`. All Rust
/// frames are gone before the guest unwinder runs.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn nib_entry(_receiver: Id, _selector: Sel, _name: Id, _bundle: Id) -> Id {
    core::arch::naked_asm!(
        "mov r9, [rsp]",
        "sub rsp, {frame}",
        "mov r8, rsp",
        "call {call}",
        "mov r11, [rsp + {entry}]",
        "test r11, r11",
        "jz 2f",
        "mov rdi, [rsp + {buffer}]",
        "mov rsi, [rsp + {type_info}]",
        "mov rdx, [rsp + {destructor}]",
        "add rsp, {frame}",
        "jmp r11",
        "2:",
        "add rsp, {frame}",
        "ret",
        call = sym nib_call,
        entry = const offset_of!(Throw, entry),
        buffer = const offset_of!(Throw, buffer),
        type_info = const offset_of!(Throw, type_info),
        destructor = const offset_of!(Throw, destructor),
        frame = const size_of::<Throw>() + 8,
    );
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn nib_entry(_receiver: Id, _selector: Sel, _name: Id, _bundle: Id) -> Id {
    core::arch::naked_asm!(
        "sub sp, sp, #48",
        "stp x18, x30, [sp, #32]",
        "mov x5, x30",
        "mov x4, sp",
        "bl {call}",
        "ldp x18, x30, [sp, #32]",
        "ldr x16, [sp, #{entry}]",
        "cbz x16, 2f",
        "ldr x0, [sp, #{buffer}]",
        "ldr x1, [sp, #{type_info}]",
        "ldr x2, [sp, #{destructor}]",
        "add sp, sp, #48",
        "br x16",
        "2:",
        "add sp, sp, #48",
        "ret",
        call = sym nib_call,
        entry = const offset_of!(Throw, entry),
        buffer = const offset_of!(Throw, buffer),
        type_info = const offset_of!(Throw, type_info),
        destructor = const offset_of!(Throw, destructor),
    );
}
