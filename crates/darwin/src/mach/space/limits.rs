use std::ffi::c_void;

use super::super::control::{self, Op};
use super::*;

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
        let mut info = [0; control::MAX_INFO];
        info[0] = limit;
        let op = Op::SetAttributes {
            name,
            flavor,
            info,
            count: MACH_PORT_LIMITS_INFO_COUNT,
        };
        return control::request(task, pid, image, op)
            .map_or_else(|code| code, |answer| answer.result);
    }
    let port = match translate_receive(TASK_SELF, name) {
        Ok(port) => port,
        Err(code) => return code,
    };
    match port.set_queue_limit(limit) {
        Ok(()) => KERN_SUCCESS,
        Err(_) => KERN_NOT_SUPPORTED,
    }
}

/// # Safety
/// count is writable; info has room for the count of 32-bit words it supplies.
pub unsafe extern "C" fn mach_port_get_attributes(
    task: Name,
    name: Name,
    flavor: i32,
    info: *mut c_void,
    count: *mut u32,
) -> i32 {
    let remote = match other_task(task) {
        Ok(remote) => remote,
        Err(code) => return code,
    };
    if flavor != MACH_PORT_LIMITS_INFO {
        return KERN_INVALID_ARGUMENT;
    }
    if count.is_null() {
        return KERN_INVALID_ADDRESS;
    }
    // SAFETY: count is the readable/writable scalar required by the ABI.
    let requested = unsafe { count.read_unaligned() };
    if requested < MACH_PORT_LIMITS_INFO_COUNT {
        return KERN_FAILURE;
    }
    let (limit, returned) = if let Some((pid, image)) = remote {
        let op = Op::GetAttributes {
            name,
            flavor,
            count: requested,
        };
        let answer = match control::request(task, pid, image, op) {
            Ok(answer) if answer.result == KERN_SUCCESS => answer,
            Ok(answer) => return answer.result,
            Err(error) => return error,
        };
        let Some(value) = answer.value else {
            return KERN_FAILURE;
        };
        let returned = (value >> 32) as u32;
        if returned > MACH_PORT_LIMITS_INFO_COUNT {
            return KERN_FAILURE;
        }
        (value as u32, returned)
    } else if matches!(name, MACH_PORT_NULL | MACH_PORT_DEAD) {
        // XNU accepts these names without translating a receive right.
        (0, 0)
    } else {
        let port = match translate_receive(TASK_SELF, name) {
            Ok(port) => port,
            Err(code) => return code,
        };
        match port.queue_limit() {
            Ok(limit) => (limit, MACH_PORT_LIMITS_INFO_COUNT),
            Err(_) => return KERN_NOT_SUPPORTED,
        }
    };
    if returned != 0 {
        if info.is_null() {
            return KERN_INVALID_ADDRESS;
        }
        // SAFETY: the caller's output holds one natural_t.
        unsafe { info.cast::<u32>().write_unaligned(limit) };
    }
    // SAFETY: the caller's count is writable.
    unsafe { count.write_unaligned(returned) };
    KERN_SUCCESS
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::construction::{PortOptions, mach_port_construct};
    use super::*;

    #[test]
    fn construction_and_attribute_queries_report_the_actual_queue_limit() {
        let options = PortOptions {
            flags: 0x12,
            qlimit: 1024,
            ..PortOptions::default()
        };
        let mut name = 0;
        assert_eq!(
            unsafe { mach_port_construct(TASK_SELF, &options, 0, &mut name) },
            KERN_SUCCESS
        );
        let mut limit = 0;
        let mut count = 1;
        assert_eq!(
            unsafe {
                mach_port_get_attributes(
                    TASK_SELF,
                    name,
                    MACH_PORT_LIMITS_INFO,
                    (&raw mut limit).cast(),
                    &mut count,
                )
            },
            KERN_SUCCESS
        );
        assert_eq!((limit, count), (1024u32, 1));
        let new_limit = 0u32;
        assert_eq!(
            unsafe {
                mach_port_set_attributes(
                    TASK_SELF,
                    name,
                    MACH_PORT_LIMITS_INFO,
                    (&raw const new_limit).cast(),
                    1,
                )
            },
            KERN_SUCCESS
        );
        assert_eq!(receiver(name).unwrap().queue_limit().unwrap(), 0);
        destroy(name);
    }

    #[test]
    fn attribute_validation_preserves_outputs_and_native_error_precedence() {
        let mut count = 0;
        let mut output = 77u32;
        assert_eq!(
            unsafe {
                mach_port_get_attributes(
                    TASK_SELF,
                    MACH_PORT_NULL,
                    1,
                    (&raw mut output).cast(),
                    &mut count,
                )
            },
            KERN_FAILURE
        );
        assert_eq!(output, 77);
        count = 1;
        assert_eq!(
            unsafe {
                mach_port_get_attributes(
                    TASK_SELF,
                    MACH_PORT_NULL,
                    1,
                    (&raw mut output).cast(),
                    &mut count,
                )
            },
            KERN_SUCCESS
        );
        assert_eq!((count, output), (0, 77));
        let invalid_limit = 1025u32;
        assert_eq!(
            unsafe {
                mach_port_set_attributes(
                    TASK_SELF,
                    MACH_PORT_NULL,
                    1,
                    (&raw const invalid_limit).cast(),
                    1,
                )
            },
            KERN_INVALID_VALUE
        );
        assert_eq!(
            unsafe {
                mach_port_set_attributes(
                    TASK_SELF,
                    MACH_PORT_NULL,
                    1,
                    (&raw const invalid_limit).cast(),
                    0,
                )
            },
            KERN_FAILURE
        );
    }
}
