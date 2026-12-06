use super::*;
use std::ffi::c_void;

const MACH_PORT_LIMITS_INFO: i32 = 1;
const MACH_PORT_LIMITS_INFO_COUNT: u32 = 1;

/// # Safety
/// For LIMITS_INFO, info points to at least count readable 32-bit words.
pub unsafe extern "C" fn mach_port_set_attributes(
    task: Name,
    name: Name,
    flavor: i32,
    info: *const c_void,
    count: u32,
) -> i32 {
    let remote = match other_task(task) {
        Ok(remote) => remote,
        Err(code) => return code,
    };
    if flavor != MACH_PORT_LIMITS_INFO {
        return KERN_INVALID_ARGUMENT;
    }
    if count < MACH_PORT_LIMITS_INFO_COUNT {
        return KERN_FAILURE;
    }
    if info.is_null() {
        return KERN_INVALID_ADDRESS;
    }
    // SAFETY: the caller supplies at least one readable natural_t.
    let limit = unsafe { info.cast::<u32>().read_unaligned() };
    if limit > MACH_PORT_QLIMIT_MAX {
        return KERN_INVALID_VALUE;
    }
    if let Some((pid, image)) = remote {
        let mut info = [0; super::super::control::MAX_INFO];
        info[0] = limit;
        let op = super::super::control::Op::SetAttributes {
            name,
            flavor,
            info,
            count: MACH_PORT_LIMITS_INFO_COUNT,
        };
        return super::super::control::request(task, pid, image, op)
            .map_or_else(|code| code, |answer| answer.result);
    }
    let port = match translate_receive(task, name) {
        Ok(port) => port,
        Err(code) => return code,
    };
    match port.set_queue_limit(limit) {
        Ok(()) => KERN_SUCCESS,
        Err(_) => KERN_NOT_SUPPORTED,
    }
}
