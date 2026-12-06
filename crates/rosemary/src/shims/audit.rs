use microlift::arch::x86_64::context::RegisterContext;

use crate::abi::{GuestMemory, Result};
use crate::shims::bind;
use darwin::audit::AuditToken;

fn token_to_pid(symbol: &str, ctx: &mut RegisterContext, mem: &mut dyn GuestMemory) -> Result<()> {
    // SysV passes this 32-byte aggregate in the pre-call stack argument area.
    let bytes = mem.read_bytes(ctx.rsp, size_of::<AuditToken>(), symbol)?;
    let token = AuditToken {
        values: std::array::from_fn(|index| {
            u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
        }),
    };
    let host = super::host::builtin_or_host(symbol)?;
    let get: extern "C" fn(AuditToken) -> i32 = unsafe { std::mem::transmute(host) };
    super::set_int_return(ctx, get(token));
    Ok(())
}

pub fn shim_for(name: &str) -> Option<super::Shim> {
    match name {
        "audit_token_to_pid" => Some(bind!("audit_token_to_pid" => token_to_pid)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Stack([u8; 32]);
    impl GuestMemory for Stack {
        fn read(&self, address: u64, out: &mut [u8]) -> core::result::Result<(), machish::Error> {
            assert_eq!((address, out.len()), (0x2000, 32));
            out.copy_from_slice(&self.0);
            Ok(())
        }
        fn write(
            &mut self,
            _address: u64,
            _bytes: &[u8],
        ) -> core::result::Result<(), machish::Error> {
            panic!("an audit getter must not write caller memory")
        }
    }

    #[test]
    fn pid_comes_from_the_stack_aggregate_and_preserves_signed_32_bit_values() {
        let mut stack = Stack([0x5a; 32]);
        stack.0[20..24].copy_from_slice(&0x8000_4321u32.to_le_bytes());
        let mut ctx = RegisterContext {
            rsp: 0x2000,
            rdi: 0xdead_beef,
            ..Default::default()
        };
        token_to_pid("audit_token_to_pid", &mut ctx, &mut stack).unwrap();
        assert_eq!(ctx.rax as u32 as i32, 0x8000_4321u32 as i32);
        assert!(shim_for("audit_token_to_pid").is_some());
    }
}
