use microlift::arch::x86_64::context::RegisterContext;

use crate::abi::aggregate::Shape;
use crate::abi::{ArgType as T, Callbacks, GuestMemory, Result};
use crate::shims::bind;
use crate::thunk::ThunkSignature;

fn callback_signature() -> ThunkSignature {
    ThunkSignature::new(
        vec![
            Shape::Scalar(T::UnsignedWord),
            Shape::Scalar(T::Pointer),
            Shape::Scalar(T::Pointer),
        ],
        Some(Shape::Scalar(T::SignedWord)),
    )
    .expect("SecKeychainCallback has a scalar ABI")
}

fn keychain_callback(
    symbol: &str,
    ctx: &mut RegisterContext,
    _mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    // Add and remove need the same typed thunk to preserve function identity.
    let callback = callbacks.substitute_typed(symbol, ctx.rdi, callback_signature())?;
    let host = super::host::builtin_or_host(symbol)?;
    let status = unsafe {
        if symbol == "SecKeychainAddCallback" {
            let add: unsafe extern "C" fn(u64, u32, u64) -> i32 = std::mem::transmute(host);
            add(callback, ctx.rsi as u32, ctx.rdx)
        } else {
            let remove: unsafe extern "C" fn(u64) -> i32 = std::mem::transmute(host);
            remove(callback)
        }
    };
    super::set_int_return(ctx, status);
    Ok(())
}

pub fn shim_for(name: &str) -> Option<super::CallbackShim> {
    match name {
        "SecKeychainAddCallback" => {
            Some(bind!(callback "SecKeychainAddCallback" => keychain_callback))
        }
        "SecKeychainRemoveCallback" => {
            Some(bind!(callback "SecKeychainRemoveCallback" => keychain_callback))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{AbiError, NoCallbacks};
    use std::sync::Mutex;

    struct Typed {
        seen: Mutex<Vec<ThunkSignature>>,
        host: u64,
    }

    struct UnusedMemory;

    impl GuestMemory for UnusedMemory {
        fn read(&self, _va: u64, _out: &mut [u8]) -> core::result::Result<(), machish::Error> {
            panic!("callback registration has no memory arguments")
        }

        fn write(&mut self, _va: u64, _data: &[u8]) -> core::result::Result<(), machish::Error> {
            panic!("callback registration has no memory arguments")
        }
    }

    unsafe extern "C" fn callback(_event: u32, _info: u64, _context: u64) -> i32 {
        0
    }

    impl Callbacks for Typed {
        fn substitute(&self, _symbol: &str, _va: u64) -> Result<u64> {
            panic!("SecKeychainCallback must use its declared prototype")
        }

        fn substitute_typed(
            &self,
            _symbol: &str,
            va: u64,
            signature: ThunkSignature,
        ) -> Result<u64> {
            assert_eq!(va, 0x1234);
            self.seen.lock().unwrap().push(signature);
            Ok(self.host)
        }
    }

    #[test]
    fn add_and_remove_substitute_the_same_typed_callback() {
        let bridge = Typed {
            seen: Mutex::new(Vec::new()),
            host: std::hint::black_box(callback as *const () as u64),
        };
        let mut memory = UnusedMemory;
        let mut ctx = RegisterContext {
            rdi: 0x1234,
            rsi: 0,
            rdx: 0xfeed,
            ..Default::default()
        };
        keychain_callback("SecKeychainAddCallback", &mut ctx, &mut memory, &bridge).unwrap();
        assert_eq!(ctx.rax as u32 as i32, 0);
        ctx.rdi = 0x1234;
        keychain_callback("SecKeychainRemoveCallback", &mut ctx, &mut memory, &bridge).unwrap();
        assert_eq!(ctx.rax as u32 as i32, 0);
        let signatures = bridge.seen.lock().unwrap();
        assert_eq!(signatures.len(), 2);
        assert!(signatures[0] == signatures[1]);
        assert!(signatures[0] == callback_signature());
    }

    #[test]
    fn a_caller_without_typed_thunks_refuses_a_guest_callback() {
        assert!(matches!(
            NoCallbacks.substitute_typed("SecKeychainAddCallback", 0x1234, callback_signature()),
            Err(AbiError::Refused { .. })
        ));
    }
}
