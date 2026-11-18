use microlift::arch::x86_64::context::RegisterContext;

use crate::abi::aggregate::Shape;
use crate::abi::{AbiError, ArgType as T, Callbacks, GuestMemory, Result};
use crate::shims::bind;
use crate::thunk::ThunkSignature;

fn allocate_signature() -> ThunkSignature {
    ThunkSignature::new(
        vec![
            Shape::Scalar(T::UnsignedDoubleword),
            Shape::Scalar(T::Pointer),
        ],
        Some(Shape::Scalar(T::Pointer)),
    )
    .expect("Match allocators have a scalar ABI")
}

fn release_signature() -> ThunkSignature {
    ThunkSignature::new(vec![Shape::Scalar(T::Pointer); 2], None)
        .expect("Match releases have a scalar ABI")
}

fn host(symbol: &str) -> Result<u64> {
    if darwin::matchers::enabled() {
        return darwin::matchers::symbol(darwin::c_name(symbol)).ok_or_else(|| AbiError::NoShim {
            symbol: symbol.to_string(),
        });
    }
    super::host::host_or_refuse(symbol)
}

fn init(
    symbol: &str,
    ctx: &mut RegisterContext,
    _mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let (mut allocate, mut release) = (ctx.rsi, ctx.rdx);
    // Match ignores both callbacks if either one is NULL.
    if allocate != 0 && release != 0 {
        allocate = callbacks.substitute_typed(
            symbol,
            callbacks.unsubstitute(allocate),
            allocate_signature(),
        )?;
        release = callbacks.substitute_typed(
            symbol,
            callbacks.unsubstitute(release),
            release_signature(),
        )?;
    }
    let host: unsafe extern "C" fn(u64, u64, u64, u64) -> i32 =
        unsafe { std::mem::transmute(host(symbol)?) };
    let status = unsafe { host(ctx.rdi, allocate, release, ctx.rcx) };
    super::set_int_return(ctx, status);
    Ok(())
}

fn unpack(
    symbol: &str,
    ctx: &mut RegisterContext,
    _mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let release =
        callbacks.substitute_typed(symbol, callbacks.unsubstitute(ctx.rcx), release_signature())?;
    let host: unsafe extern "C" fn(u64, u64, u64, u64) -> i32 =
        unsafe { std::mem::transmute(host(symbol)?) };
    let status = unsafe { host(ctx.rdi, ctx.rsi, ctx.rdx, release) };
    super::set_int_return(ctx, status);
    Ok(())
}

pub fn shim_for(name: &str) -> Option<super::CallbackShim> {
    match name {
        "matchInit" => Some(bind!(callback "matchInit" => init)),
        "matchUnpack" => Some(bind!(callback "matchUnpack" => unpack)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::NoCallbacks;
    use std::sync::Mutex;

    struct Memory;

    impl GuestMemory for Memory {
        fn read(&self, _va: u64, _out: &mut [u8]) -> core::result::Result<(), machish::Error> {
            panic!("Match callback arguments require no copied structures")
        }

        fn write(&mut self, _va: u64, _out: &[u8]) -> core::result::Result<(), machish::Error> {
            panic!("the Match owner writes its output directly")
        }
    }

    unsafe extern "C" fn allocate(
        size: usize,
        opaque: *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void {
        assert_eq!(size, 72);
        assert_eq!(opaque as usize, 0x4321);
        unsafe { libc::malloc(size) }
    }

    unsafe extern "C" fn release(data: *mut std::ffi::c_void, opaque: *mut std::ffi::c_void) {
        assert_eq!(opaque as usize, 0x4321);
        unsafe { libc::free(data) };
    }

    struct Typed(Mutex<Vec<(u64, ThunkSignature)>>);

    impl Callbacks for Typed {
        fn substitute(&self, _symbol: &str, _va: u64) -> Result<u64> {
            panic!("Match callbacks require their exact prototypes")
        }

        fn substitute_typed(
            &self,
            _symbol: &str,
            va: u64,
            signature: ThunkSignature,
        ) -> Result<u64> {
            let host = match va {
                0x1000 => {
                    assert!(signature == allocate_signature());
                    allocate as *const () as u64
                }
                0x2000 => {
                    assert!(signature == release_signature());
                    release as *const () as u64
                }
                _ => panic!("unexpected callback"),
            };
            self.0.lock().unwrap().push((va, signature));
            Ok(host)
        }
    }

    #[test]
    fn initialization_substitutes_both_typed_callbacks() {
        let mut output = 0u64;
        let mut registers = RegisterContext {
            rdi: (&raw mut output) as u64,
            rsi: 0x1000,
            rdx: 0x2000,
            rcx: 0x4321,
            ..Default::default()
        };
        let callbacks = Typed(Mutex::new(Vec::new()));
        init("matchInit", &mut registers, &mut Memory, &callbacks).unwrap();
        assert_eq!(registers.rax, 0);
        assert_ne!(output, 0);
        assert_eq!(callbacks.0.lock().unwrap().len(), 2);
        unsafe { darwin::matchers::free(output as *mut _) };
    }

    #[test]
    fn ignored_partial_callbacks_do_not_require_a_thunk() {
        for (allocate, release) in [
            (allocate as *const () as u64, 0),
            (0, release as *const () as u64),
        ] {
            let mut output = 0u64;
            let mut registers = RegisterContext {
                rdi: (&raw mut output) as u64,
                rsi: allocate,
                rdx: release,
                ..Default::default()
            };
            init("matchInit", &mut registers, &mut Memory, &NoCallbacks).unwrap();
            assert_eq!(registers.rax, 0);
            unsafe { darwin::matchers::free(output as *mut _) };
        }
    }

    #[test]
    fn all_match_exports_have_abi_metadata() {
        for name in darwin::matchers::names() {
            assert!(matches!(
                crate::abi::table::lookup(0, &format!("_{name}")),
                crate::abi::Lookup::Known(_)
            ));
        }
    }

    #[test]
    fn default_callback_metadata_does_not_add_library_exports() {
        for (name, _) in darwin::matchers::default_callbacks() {
            assert!(darwin::matchers::symbol(name).is_none());
            assert!(matches!(
                crate::abi::table::lookup(0, &format!("_{name}")),
                crate::abi::Lookup::Known(_)
            ));
        }
    }
}
