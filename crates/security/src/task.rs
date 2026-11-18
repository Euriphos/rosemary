//! Task signing and entitlement queries, following Security's SecTask.c.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

use corefoundation::api::{CFAllocatorRef, CFRelease, CFRetain};
use corefoundation::base::{CFTypeID, CFTypeRef};
use corefoundation::callbacks::Policy;
use corefoundation::collections::{self, Number};
use darwin::audit::AuditToken;
use machish::codesign::entitlements::{self, Value};
use objc::class::Class;
use objc::object::Id;

const CS_OPS_STATUS: u32 = 0;
const CS_OPS_IDENTITY: u32 = 11;
const CS_OPS_TEAMID: u32 = 14;
const CS_OPS_DER_ENTITLEMENTS_BLOB: u32 = 16;
const CS_PLATFORM_BINARY: u32 = 0x0400_0000;
const MAX_BLOB_SIZE: usize = 1024 * 1024;
const BLOB_HEADER_SIZE: usize = 8;
const TASK_AUDIT_TOKEN: i32 = 15;

enum QueryError {
    Probe(i32),
    Read(i32),
}

impl QueryError {
    fn code(&self) -> i32 {
        match *self {
            Self::Probe(error) | Self::Read(error) => error,
        }
    }
}

#[repr(C)]
struct Body {
    isa: *const Class,
    state: *mut State,
}

struct Dictionary(usize);

impl Drop for Dictionary {
    fn drop(&mut self) {
        // SAFETY: this cache owns the dictionary's retained reference, or null.
        unsafe { CFRelease(self.0 as CFTypeRef) };
    }
}

struct State {
    token: AuditToken,
    entitlements: Mutex<Option<Dictionary>>,
    last_failure: AtomicI32,
}

fn class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let pointer = *CLASS.get_or_init(|| {
        let class = corefoundation::base::register(c"__SecTask", None, size_of::<Body>(), true);
        class.replace_method(
            objc::sel::get("dealloc"),
            dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: the class lives for the process.
    unsafe { objc::class::from_ptr(pointer as *const Class).unwrap() }
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: objc::sel::Sel) {
    // SAFETY: the last reference owns this Body and its boxed state.
    unsafe {
        let body = receiver.cast::<Body>();
        drop(Box::from_raw((*body).state));
        objc::arc::finalize(receiver);
    }
}

fn new(token: AuditToken) -> CFTypeRef {
    // SAFETY: Body is the registered layout.
    let body: *mut Body = unsafe { corefoundation::base::allocate(class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: this call owns the fresh object.
    unsafe {
        (*body).state = Box::into_raw(Box::new(State {
            token,
            entitlements: Mutex::new(None),
            last_failure: AtomicI32::new(0),
        }))
    };
    body.cast()
}

unsafe fn state<'a>(task: CFTypeRef) -> Option<&'a State> {
    // SAFETY: task is null or a live CF object supplied by the caller.
    if unsafe { corefoundation::api::CFGetTypeID(task) } != SecTaskGetTypeID() {
        return None;
    }
    // SAFETY: the type check established the Body layout; state is immutable.
    unsafe { Some(&*(*task.cast::<Body>()).state) }
}

impl State {
    unsafe fn csops(&self, op: u32, output: *mut c_void, size: usize) -> Result<(), i32> {
        // SAFETY: internal callers supply the operation's writable buffer.
        let rc = unsafe {
            darwin::bsd::codesign::csops_audittoken(
                self.token.values[5] as i32,
                op,
                output,
                size,
                &self.token,
            )
        };
        let error = if rc == -1 { darwin::errno::get() } else { 0 };
        self.last_failure.store(error, Ordering::Relaxed);
        if rc == -1 { Err(error) } else { Ok(()) }
    }

    fn blob(&self, op: u32, invalid_size: i32) -> Result<Option<Vec<u8>>, QueryError> {
        let mut header = [0u8; BLOB_HEADER_SIZE];
        // SAFETY: the fixed probe header is writable.
        match unsafe { self.csops(op, header.as_mut_ptr().cast(), header.len()) } {
            Ok(()) => return Ok(None),
            Err(error) if error == libc::ERANGE => {}
            Err(error) => return Err(QueryError::Probe(error)),
        }
        let size = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
        if !(BLOB_HEADER_SIZE..=MAX_BLOB_SIZE).contains(&size) {
            return Err(QueryError::Read(invalid_size));
        }
        let mut bytes = vec![0; size];
        // SAFETY: the allocated buffer covers the advertised blob length.
        unsafe { self.csops(op, bytes.as_mut_ptr().cast(), bytes.len()) }
            .map_err(QueryError::Read)?;
        Ok(Some(bytes))
    }

    fn identifier_bytes(&self, op: u32) -> Result<Option<Vec<u8>>, QueryError> {
        let Some(bytes) = self.blob(op, libc::EINVAL)? else {
            return Ok(None);
        };
        let bytes = &bytes[BLOB_HEADER_SIZE..];
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        Ok(Some(bytes[..end].to_vec()))
    }

    fn load(&self) -> Result<std::sync::MutexGuard<'_, Option<Dictionary>>, i32> {
        let mut cache = self
            .entitlements
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if cache.is_none() {
            let mut flags = 0u32;
            // SAFETY: status writes one word. Its failure does not prevent loading.
            let _ = unsafe { self.csops(CS_OPS_STATUS, (&raw mut flags).cast(), size_of::<u32>()) };
            let dictionary = match self.blob(CS_OPS_DER_ENTITLEMENTS_BLOB, libc::E2BIG) {
                Err(QueryError::Probe(libc::EINVAL)) => std::ptr::null(),
                Err(error) => return Err(error.code()),
                Ok(None) => std::ptr::null(),
                Ok(Some(bytes)) => {
                    let mut value =
                        entitlements::parse(&bytes[BLOB_HEADER_SIZE..]).map_err(|_| libc::EDOM)?;
                    update_catalyst_entitlements(&mut value, cfg!(target_arch = "aarch64"));
                    let signing_identifier = self
                        .identifier_bytes(CS_OPS_IDENTITY)
                        .ok()
                        .flatten()
                        .and_then(|bytes| String::from_utf8(bytes).ok());
                    update_osinstaller_entitlements(
                        &mut value,
                        flags & CS_PLATFORM_BINARY != 0,
                        signing_identifier.as_deref(),
                    );
                    object(&value)?
                }
            };
            *cache = Some(Dictionary(dictionary as usize));
        }
        Ok(cache)
    }
}

fn dictionary<'borrow, 'data>(
    value: &'borrow mut Value<'data>,
) -> Option<&'borrow mut Vec<(&'data [u8], Value<'data>)>> {
    let Value::Dictionary(values) = value else {
        return None;
    };
    Some(values)
}

fn transfer_entitlement(
    value: &mut Value<'_>,
    original: &'static [u8],
    target: &'static [u8],
) -> bool {
    let Some(values) = dictionary(value) else {
        return false;
    };
    if values.iter().any(|(key, _)| *key == target) {
        return false;
    }
    let Some(original) = values
        .iter()
        .rev()
        .find_map(|(key, value)| (*key == original).then(|| value.clone()))
    else {
        return false;
    };
    values.push((target, original));
    true
}

fn update_catalyst_entitlements(value: &mut Value<'_>, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    let application = transfer_entitlement(
        value,
        b"application-identifier",
        b"com.apple.application-identifier",
    );
    let push = transfer_entitlement(
        value,
        b"aps-environment",
        b"com.apple.developer.aps-environment",
    );
    application || push
}

fn update_osinstaller_entitlements(
    value: &mut Value<'_>,
    platform: bool,
    identifier: Option<&str>,
) -> bool {
    if !platform || identifier != Some("com.apple.installer.osinstallersetupd") {
        return false;
    }
    let Some(values) = dictionary(value) else {
        return false;
    };
    let Some(Value::Array(allowed)) = values
        .iter_mut()
        .rev()
        .find_map(|(key, value)| (*key == b"com.apple.private.tcc.allow").then_some(value))
    else {
        return false;
    };
    let Some(index) = allowed.iter().position(
        |value| matches!(value, Value::String(name) if *name == b"kTCCServiceSystemPolicyAllFiles"),
    ) else {
        return false;
    };
    allowed.remove(index);
    true
}

fn object(value: &Value<'_>) -> Result<CFTypeRef, i32> {
    match value {
        Value::Bool(value) => {
            // SAFETY: the process-lifetime boolean singleton.
            Ok(unsafe { CFRetain(collections::boolean(*value)) })
        }
        Value::Integer(value) => Ok(collections::new_number(Number::Integer(*value))),
        Value::String(bytes) => {
            // FIXME (ACCURACY): native NSString insertion raises for invalid UTF-8.
            std::str::from_utf8(bytes).map_err(|_| libc::EDOM)?;
            Ok(corefoundation::string::from_bytes(bytes, false))
        }
        Value::Array(values) => {
            let mut elements = Vec::new();
            for value in values {
                match object(value) {
                    Ok(element) => elements.push(element),
                    Err(error) => {
                        release_each(&elements);
                        return Err(error);
                    }
                }
            }
            let result = collections::new_array(&elements, Policy::from_type_callbacks(), true);
            release_each(&elements);
            Ok(result)
        }
        Value::Dictionary(values) => {
            let dictionary = collections::new_dictionary(
                &[],
                Policy::from_key_callbacks(),
                Policy::from_type_callbacks(),
                true,
            );
            for (key, value) in values {
                let pair = object(&Value::String(key)).and_then(|key| match object(value) {
                    Ok(value) => Ok((key, value)),
                    Err(error) => {
                        release_each(&[key]);
                        Err(error)
                    }
                });
                let (key, value) = match pair {
                    Ok(pair) => pair,
                    Err(error) => {
                        release_each(&[dictionary]);
                        return Err(error);
                    }
                };
                // SAFETY: these are live CF objects, and the dictionary is mutable.
                unsafe { corefoundation::api::CFDictionarySetValue(dictionary, key, value) };
                release_each(&[key, value]);
            }
            Ok(dictionary)
        }
    }
}

fn release_each(objects: &[CFTypeRef]) {
    for &object in objects {
        // SAFETY: each entry is a reference this function's caller owns.
        unsafe { CFRelease(object) };
    }
}

unsafe fn set_error(output: *mut CFTypeRef, error: i32, preserve: bool) {
    // SAFETY: the caller supplies a writable error slot when non-null.
    if output.is_null() || (preserve && !unsafe { output.read_unaligned() }.is_null()) {
        return;
    }
    foundation::bootstrap();
    let domain = corefoundation::string::from_bytes(b"NSPOSIXErrorDomain", false);
    let class = objc::class::lookup(c"NSError").unwrap();
    let receiver = objc::object::create_instance(class, 0);
    let sel = objc::sel::get("initWithDomain:code:userInfo:");
    // SAFETY: NSError's declared initializer, with a null userInfo dictionary.
    let result = unsafe {
        let send: unsafe extern "C" fn(Id, objc::sel::Sel, CFTypeRef, isize, CFTypeRef) -> Id =
            std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(send(
            receiver,
            sel,
            domain,
            darwin::errno::from_host(error) as isize,
            std::ptr::null()
        ))
    };
    release_each(&[domain]);
    // SAFETY: output is writable and takes ownership of the created error.
    unsafe { output.write_unaligned(result.cast()) };
}

pub extern "C" fn SecTaskGetTypeID() -> CFTypeID {
    corefoundation::base::type_id(class())
}

pub extern "C" fn SecTaskCreateFromSelf(_allocator: CFAllocatorRef) -> CFTypeRef {
    let mut token = AuditToken::default();
    let mut count = (size_of::<AuditToken>() / size_of::<u32>()) as u32;
    // SAFETY: the native eight-word token and count are writable.
    let rc = unsafe {
        darwin::mach::info::task_info(
            darwin::mach::space::TASK_SELF,
            TASK_AUDIT_TOKEN,
            (&raw mut token).cast(),
            &mut count,
        )
    };
    if rc == 0 {
        new(token)
    } else {
        std::ptr::null()
    }
}

/// # Safety
/// `task` is a live SecTask object.
pub unsafe extern "C" fn SecTaskGetCodeSignStatus(task: CFTypeRef) -> u32 {
    let Some(state) = (unsafe { state(task) }) else {
        return 0;
    };
    let mut flags = 0u32;
    // SAFETY: status writes the four-byte flags word.
    if unsafe { state.csops(CS_OPS_STATUS, (&raw mut flags).cast(), size_of::<u32>()) }.is_err() {
        0
    } else {
        flags
    }
}

/// # Safety
/// Objects are live CF objects, and `error` is null or a writable CFError slot.
pub unsafe extern "C" fn SecTaskCopyValueForEntitlement(
    task: CFTypeRef,
    entitlement: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    let Some(state) = (unsafe { state(task) }) else {
        return std::ptr::null();
    };
    let cache = match state.load() {
        Ok(cache) => cache,
        Err(code) => {
            unsafe { set_error(error, code, true) };
            return std::ptr::null();
        }
    };
    let dictionary = cache.as_ref().unwrap().0 as CFTypeRef;
    // SAFETY: the cache owns a live dictionary or null; the key is caller-owned.
    let value = unsafe { corefoundation::api::CFDictionaryGetValue(dictionary, entitlement) };
    unsafe { CFRetain(value) }
}

/// # Safety
/// Objects are live CF objects, and `error` is null or a writable CFError slot.
pub unsafe extern "C" fn SecTaskCopyValuesForEntitlements(
    task: CFTypeRef,
    entitlements: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    let Some(state) = (unsafe { state(task) }) else {
        return std::ptr::null();
    };
    let cache = match state.load() {
        Ok(cache) => cache,
        Err(code) => {
            unsafe { set_error(error, code, true) };
            return std::ptr::null();
        }
    };
    let result = collections::new_dictionary(
        &[],
        Policy::from_key_callbacks(),
        Policy::from_type_callbacks(),
        true,
    );
    let dictionary = cache.as_ref().unwrap().0 as CFTypeRef;
    // SAFETY: the arguments are a retained dictionary (or null) and the caller's array.
    unsafe {
        let count = corefoundation::api::CFArrayGetCount(entitlements);
        for index in 0..count {
            let key = corefoundation::api::CFArrayGetValueAtIndex(entitlements, index);
            let value = corefoundation::api::CFDictionaryGetValue(dictionary, key);
            if !value.is_null() {
                corefoundation::api::CFDictionarySetValue(result, key, value);
            }
        }
    }
    result
}

unsafe fn identifier(task: CFTypeRef, op: u32, error: *mut CFTypeRef) -> CFTypeRef {
    let Some(state) = (unsafe { state(task) }) else {
        return std::ptr::null();
    };
    let bytes = match state.identifier_bytes(op) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return std::ptr::null(),
        // The native helper returns probe failures without constructing an error.
        Err(QueryError::Probe(_)) => return std::ptr::null(),
        Err(QueryError::Read(code)) => {
            unsafe { set_error(error, code, false) };
            return std::ptr::null();
        }
    };
    if std::str::from_utf8(&bytes).is_err() {
        return std::ptr::null();
    }
    corefoundation::string::from_bytes(&bytes, false)
}

/// # Safety
/// `task` is live and `error` is null or writable.
pub unsafe extern "C" fn SecTaskCopySigningIdentifier(
    task: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    unsafe { identifier(task, CS_OPS_IDENTITY, error) }
}

/// # Safety
/// `task` is live and `error` is null or writable.
pub unsafe extern "C" fn SecTaskCopyTeamIdentifier(
    task: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    unsafe { identifier(task, CS_OPS_TEAMID, error) }
}

exports::exports! {
    functions {
        "SecTaskGetTypeID" => SecTaskGetTypeID,
        "SecTaskCreateFromSelf" => SecTaskCreateFromSelf,
        "SecTaskGetCodeSignStatus" => SecTaskGetCodeSignStatus,
        "SecTaskCopyValueForEntitlement" => SecTaskCopyValueForEntitlement,
        "SecTaskCopyValuesForEntitlements" => SecTaskCopyValuesForEntitlements,
        "SecTaskCopySigningIdentifier" => SecTaskCopySigningIdentifier,
        "SecTaskCopyTeamIdentifier" => SecTaskCopyTeamIdentifier,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalyst_fixup_moves_only_missing_names_on_the_enabled_platform() {
        let source = Value::Dictionary(vec![
            (b"application-identifier", Value::String(b"first")),
            (b"application-identifier", Value::String(b"last")),
            (
                b"com.apple.developer.aps-environment",
                Value::String(b"existing"),
            ),
            (b"aps-environment", Value::String(b"ignored")),
        ]);
        let mut disabled = source.clone();
        assert!(!update_catalyst_entitlements(&mut disabled, false));
        assert_eq!(disabled, source);

        let mut enabled = source;
        assert!(update_catalyst_entitlements(&mut enabled, true));
        let Value::Dictionary(values) = enabled else {
            panic!("dictionary");
        };
        let application = values
            .iter()
            .filter(|(key, _)| *key == b"com.apple.application-identifier")
            .collect::<Vec<_>>();
        assert_eq!(application.len(), 1);
        assert_eq!(application[0].1, Value::String(b"last"));
        assert_eq!(
            values
                .iter()
                .filter(|(key, _)| *key == b"com.apple.developer.aps-environment")
                .count(),
            1
        );
    }

    #[test]
    fn osinstaller_fixup_removes_the_first_all_files_tcc_entry_only_when_gated() {
        let source = Value::Dictionary(vec![(
            b"com.apple.private.tcc.allow",
            Value::Array(vec![
                Value::String(b"kTCCServiceCamera"),
                Value::String(b"kTCCServiceSystemPolicyAllFiles"),
                Value::String(b"kTCCServiceSystemPolicyAllFiles"),
            ]),
        )]);
        for (platform, identifier) in [
            (false, Some("com.apple.installer.osinstallersetupd")),
            (true, Some("other")),
            (true, None),
        ] {
            let mut unchanged = source.clone();
            assert!(!update_osinstaller_entitlements(
                &mut unchanged,
                platform,
                identifier
            ));
            assert_eq!(unchanged, source);
        }
        let mut fixed = source;
        assert!(update_osinstaller_entitlements(
            &mut fixed,
            true,
            Some("com.apple.installer.osinstallersetupd")
        ));
        assert_eq!(
            fixed,
            Value::Dictionary(vec![(
                b"com.apple.private.tcc.allow",
                Value::Array(vec![
                    Value::String(b"kTCCServiceCamera"),
                    Value::String(b"kTCCServiceSystemPolicyAllFiles"),
                ]),
            )])
        );
    }

    #[test]
    fn copied_entitlement_outlives_the_task_and_multiple_queries_filter_keys() {
        foundation::bootstrap();
        let task = new(darwin::audit::current_token().unwrap());
        let dictionary = object(&Value::Dictionary(vec![
            (
                b"present",
                Value::Array(vec![Value::Integer(-5), Value::Bool(true)]),
            ),
            (b"duplicate", Value::Integer(1)),
            (b"duplicate", Value::Integer(2)),
        ]))
        .unwrap();
        // SAFETY: the task and keys below are owned CF objects.
        unsafe {
            *state(task).unwrap().entitlements.lock().unwrap() =
                Some(Dictionary(dictionary as usize));
            let present = corefoundation::string::from_bytes(b"present", false);
            let duplicate = corefoundation::string::from_bytes(b"duplicate", false);
            let absent = corefoundation::string::from_bytes(b"absent", false);
            let mut error = std::ptr::null();
            let value = SecTaskCopyValueForEntitlement(task, present, &mut error);
            assert!(!value.is_null());
            assert!(error.is_null());
            let keys =
                collections::new_array(&[duplicate, absent], Policy::from_type_callbacks(), false);
            let selected = SecTaskCopyValuesForEntitlements(task, keys, &mut error);
            assert_eq!(corefoundation::api::CFDictionaryGetCount(selected), 1);
            let number = corefoundation::api::CFDictionaryGetValue(selected, duplicate);
            assert!(matches!(
                collections::number_value(number),
                Some((Number::Integer(2), _))
            ));
            assert!(SecTaskCopyValueForEntitlement(task, absent, &mut error).is_null());
            CFRelease(task);
            assert_eq!(corefoundation::api::CFArrayGetCount(value), 2);
            release_each(&[value, selected, keys, present, duplicate, absent]);
        }
    }

    #[test]
    fn stale_process_identity_reports_posix_error_without_loading_the_cache() {
        foundation::bootstrap();
        let mut token = darwin::audit::current_token().unwrap();
        token.values[7] = token.values[7].wrapping_add(1);
        let task = new(token);
        let key = corefoundation::string::from_bytes(b"anything", false);
        let mut error = std::ptr::null();
        // SAFETY: the references and output slot belong to this test.
        unsafe {
            assert!(SecTaskCopyValueForEntitlement(task, key, &mut error).is_null());
            assert!(!error.is_null());
            let first = error;
            assert!(state(task).unwrap().entitlements.lock().unwrap().is_none());
            assert_eq!(SecTaskGetCodeSignStatus(task), 0);
            assert!(SecTaskCopyValueForEntitlement(task, key, &mut error).is_null());
            assert_eq!(error, first);
            assert_eq!(
                state(task).unwrap().last_failure.load(Ordering::Relaxed),
                libc::ESRCH
            );
            release_each(&[error, task, key]);
        }
    }

    #[test]
    fn unsigned_self_is_a_real_cf_task_with_empty_cached_entitlements() {
        foundation::bootstrap();
        let task = SecTaskCreateFromSelf(std::ptr::null());
        let key = corefoundation::string::from_bytes(b"absent", false);
        let mut error = std::ptr::null();
        // SAFETY: the handles are owned and the error slot is writable.
        unsafe {
            assert!(!task.is_null());
            assert_eq!(corefoundation::api::CFGetTypeID(task), SecTaskGetTypeID());
            assert_eq!(SecTaskGetCodeSignStatus(task), 0);
            assert!(SecTaskCopyValueForEntitlement(task, key, &mut error).is_null());
            assert!(error.is_null());
            assert_eq!(
                state(task)
                    .unwrap()
                    .entitlements
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .0,
                0
            );
            let keys = collections::new_array(&[key], Policy::from_type_callbacks(), false);
            let values = SecTaskCopyValuesForEntitlements(task, keys, &mut error);
            assert!(!values.is_null());
            assert_eq!(corefoundation::api::CFDictionaryGetCount(values), 0);
            assert!(SecTaskCopyValueForEntitlement(key, key, &mut error).is_null());
            release_each(&[values, keys, key, task]);
        }
    }
}
