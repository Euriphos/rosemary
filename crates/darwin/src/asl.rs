use std::ffi::{CStr, CString, VaList, c_char, c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

const TYPE_MSG: u32 = 0;
const TYPE_QUERY: u32 = 1;
const TYPE_LIST: u32 = 2;
const TYPE_CLIENT: u32 = 5;
const TYPE_COUNT: u32 = 7;

const OPT_STDERR: u32 = 1;
const PUBLIC_OPTION_MASK: u32 = 0xff;

#[repr(C)]
struct Object {
    kind: u32,
    references: AtomicI32,
    state: Mutex<State>,
}

enum State {
    Message(Message),
    List(Vec<Message>),
    Client(Client),
}

#[derive(Clone, Default)]
struct Message {
    values: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

#[derive(Clone)]
struct Client {
    sender: Vec<u8>,
    facility: Vec<u8>,
    options: u32,
}

fn object(kind: u32, state: State) -> *mut c_void {
    Box::into_raw(Box::new(Object {
        kind,
        references: AtomicI32::new(1),
        state: Mutex::new(state),
    }))
    .cast()
}

unsafe fn object_of<'a>(value: *mut c_void) -> Option<&'a Object> {
    if value.is_null() {
        return None;
    }
    let object = unsafe { &*value.cast::<Object>() };
    (object.kind < TYPE_COUNT).then_some(object)
}

fn copied(value: *const c_char) -> Option<Vec<u8>> {
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) }.to_bytes().to_vec())
}

fn current_program_name() -> Vec<u8> {
    unsafe { CStr::from_ptr(crate::progname::getprogname()) }
        .to_bytes()
        .to_vec()
}

fn default_facility() -> Vec<u8> {
    match unsafe { libc::geteuid() } {
        0 => b"daemon".to_vec(),
        _ => b"user".to_vec(),
    }
}

unsafe extern "C" fn asl_open(
    identifier: *const c_char,
    facility: *const c_char,
    options: u32,
) -> *mut c_void {
    object(
        TYPE_CLIENT,
        State::Client(Client {
            sender: copied(identifier).unwrap_or_else(current_program_name),
            facility: copied(facility).unwrap_or_else(default_facility),
            options: options & PUBLIC_OPTION_MASK,
        }),
    )
}

unsafe extern "C" fn asl_new(kind: u32) -> *mut c_void {
    match kind {
        TYPE_MSG | TYPE_QUERY => object(kind, State::Message(Message::default())),
        TYPE_LIST => object(kind, State::List(Vec::new())),
        _ => std::ptr::null_mut(),
    }
}

fn normalized_level(value: Option<&[u8]>) -> Vec<u8> {
    let Some(value) = value else {
        return b"7".to_vec();
    };
    if value.len() == 1 && matches!(value[0], b'0'..=b'7') {
        return value.to_vec();
    }
    for (level, name) in [
        b"Emergency".as_slice(),
        b"Alert",
        b"Critical",
        b"Error",
        b"Warning",
        b"Notice",
        b"Info",
        b"Debug",
    ]
    .into_iter()
    .enumerate()
    {
        if value.eq_ignore_ascii_case(name) {
            return vec![b'0' + level as u8];
        }
    }
    b"7".to_vec()
}

fn normalized_value(key: &[u8], value: Option<Vec<u8>>) -> Option<Vec<u8>> {
    if key == b"Level" {
        return Some(normalized_level(value.as_deref()));
    }
    if key != b"Message" {
        return value;
    }
    let mut value = value?;
    while value.last() == Some(&b'\n') {
        value.pop();
    }
    (!value.is_empty()).then_some(value)
}

fn set_value(message: &mut Message, key: Vec<u8>, value: Option<Vec<u8>>) -> c_int {
    if let Some((_, existing)) = message
        .values
        .iter_mut()
        .find(|(candidate, _)| *candidate == key)
    {
        *existing = value;
        return 0;
    }
    if message.values.try_reserve(1).is_err() {
        return -1;
    }
    message.values.push((key, value));
    0
}

unsafe extern "C" fn asl_set(value: *mut c_void, key: *const c_char, item: *const c_char) -> c_int {
    let Some(object) = (unsafe { object_of(value) }) else {
        return -1;
    };
    if key.is_null() || !matches!(object.kind, TYPE_MSG | TYPE_QUERY) {
        return -1;
    }
    let key = unsafe { CStr::from_ptr(key) }.to_bytes().to_vec();
    let item = normalized_value(&key, copied(item));
    let mut state = object
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let State::Message(message) = &mut *state else {
        return -1;
    };
    set_value(message, key, item)
}

fn value<'a>(message: &'a Message, key: &[u8]) -> Option<&'a [u8]> {
    message
        .values
        .iter()
        .find(|(candidate, _)| candidate.as_slice() == key)
        .and_then(|(_, value)| value.as_deref())
}

fn level(message: &Message) -> usize {
    value(message, b"Level")
        .and_then(|value| value.first().copied())
        .filter(|value| matches!(value, b'0'..=b'7'))
        .map_or(7, |value| usize::from(value - b'0'))
}

fn level_name(level: usize) -> &'static [u8] {
    [
        b"Emergency".as_slice(),
        b"Alert",
        b"Critical",
        b"Error",
        b"Warning",
        b"Notice",
        b"Info",
        b"Debug",
    ]
    .get(level)
    .copied()
    .unwrap_or(b"unknown")
}

fn local_timestamp() -> Vec<u8> {
    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::localtime_r(&now, time.as_mut_ptr()) }.is_null() {
        return b"0".to_vec();
    }
    let mut output = [0u8; 32];
    let length = unsafe {
        libc::strftime(
            output.as_mut_ptr().cast(),
            output.len(),
            c"%b %e %H:%M:%S".as_ptr(),
            time.as_ptr(),
        )
    };
    match length {
        0 => b"0".to_vec(),
        length => output[..length].to_vec(),
    }
}

fn host_name() -> Vec<u8> {
    let mut name = [0u8; 256];
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return b"unknown".to_vec();
    }
    let length = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    name[..length].to_vec()
}

fn standard_line(
    client: &Client,
    message: &Message,
    timestamp: &[u8],
    host: &[u8],
    pid: libc::pid_t,
) -> Vec<u8> {
    let level = level(message);
    let mut output = Vec::new();
    output.extend_from_slice(timestamp);
    output.push(b' ');
    output.extend_from_slice(host);
    output.push(b' ');
    output.extend_from_slice(value(message, b"Sender").unwrap_or(&client.sender));
    output.push(b'[');
    output.extend_from_slice(pid.to_string().as_bytes());
    output.extend_from_slice(b"] <");
    output.extend_from_slice(level_name(level));
    output.extend_from_slice(b">: ");
    if let Some(message) = value(message, b"Message") {
        output.extend_from_slice(message);
    }
    output.push(b'\n');
    output
}

fn send_message(client: &Client, message: &Message) {
    let mut message = message.clone();
    if value(&message, b"Sender").is_none() {
        let _ = set_value(
            &mut message,
            b"Sender".to_vec(),
            Some(client.sender.clone()),
        );
    }
    if value(&message, b"Facility").is_none() {
        let _ = set_value(
            &mut message,
            b"Facility".to_vec(),
            Some(client.facility.clone()),
        );
    }
    let priority = level(&message).min(libc::LOG_DEBUG as usize) as c_int;
    if client.options & OPT_STDERR != 0 {
        let output = standard_line(client, &message, &local_timestamp(), &host_name(), unsafe {
            libc::getpid()
        });
        unsafe {
            libc::write(libc::STDERR_FILENO, output.as_ptr().cast(), output.len());
        }
    }
    if priority <= libc::LOG_NOTICE
        && let Some(message) = value(&message, b"Message")
        && let Ok(message) = CString::new(message)
    {
        unsafe { libc::syslog(priority, c"%s".as_ptr(), message.as_ptr()) };
    }
}

fn default_client() -> Client {
    Client {
        sender: current_program_name(),
        facility: default_facility(),
        options: 0,
    }
}

unsafe extern "C" fn asl_send(receiver: *mut c_void, message: *mut c_void) -> c_int {
    let Some(message_object) = (unsafe { object_of(message) }) else {
        return 0;
    };
    let messages = {
        let state = message_object
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match &*state {
            State::Message(message) => vec![message.clone()],
            State::List(messages) => messages.clone(),
            State::Client(_) => return 0,
        }
    };
    let Some(receiver_object) = (unsafe { object_of(receiver) }) else {
        let client = default_client();
        for message in &messages {
            send_message(&client, message);
        }
        return 0;
    };
    if std::ptr::eq(receiver_object, message_object) {
        return 0;
    }
    let mut state = receiver_object
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match &mut *state {
        State::Client(client) => {
            let client = client.clone();
            drop(state);
            for message in &messages {
                send_message(&client, message);
            }
        }
        State::Message(receiver) => {
            for message in messages {
                for (key, value) in message.values {
                    let _ = set_value(receiver, key, value);
                }
            }
        }
        State::List(receiver) => receiver.extend(messages),
    }
    0
}

unsafe fn release(value: *mut c_void) {
    let Some(object) = (unsafe { object_of(value) }) else {
        return;
    };
    if object.references.fetch_sub(1, Ordering::AcqRel) != 1 {
        return;
    }
    unsafe { drop(Box::from_raw(value.cast::<Object>())) };
}

unsafe extern "C" fn asl_free(value: *mut c_void) {
    unsafe { release(value) };
}

unsafe extern "C" fn asl_close(value: *mut c_void) {
    unsafe { release(value) };
}

unsafe extern "C" {
    fn vasprintf(out: *mut *mut c_char, format: *const c_char, ap: VaList) -> c_int;
}

/// `int asl_vlog(aslclient, aslmsg, int level, const char *format, va_list)`, sent to
/// the host's logger as `syslog` would be: ASL's levels are syslog's priorities.
///
/// # Safety
///
/// `format` is NUL-terminated and the arguments match it. The client and message are
/// not read.
unsafe extern "C" fn asl_vlog(
    _client: *mut c_void,
    _message: *mut c_void,
    level: c_int,
    format: *const c_char,
    args: VaList,
) -> c_int {
    let mut text: *mut c_char = std::ptr::null_mut();
    // SAFETY: a live `char *` slot, and the caller's format and arguments.
    if unsafe { vasprintf(&raw mut text, format, args) } < 0 || text.is_null() {
        return -1;
    }
    let priority = level.clamp(libc::LOG_EMERG, libc::LOG_DEBUG);
    // SAFETY: a constant format consuming the one NUL-terminated string, which this
    // host's `malloc` allocated.
    unsafe {
        libc::syslog(priority, c"%s".as_ptr(), text);
        libc::free(text.cast());
    }
    0
}

crate::variadic! {
    /// `int asl_log(aslclient, aslmsg, int level, const char *format, ...)`
    fn asl_log(client: *mut c_void, message: *mut c_void, level: c_int, format: *const c_char)
        -> c_int => asl_vlog;
}

crate::va_list! {
    darwin_asl_vlog = asl_vlog, 4;
}

exports::exports! {
    functions {
        "asl_open" => asl_open,
        "asl_new" => asl_new,
        "asl_set" => asl_set,
        "asl_send" => asl_send,
        "asl_free" => asl_free,
        "asl_close" => asl_close,
        "asl_log" => asl_log,
        "asl_vlog" => darwin_asl_vlog,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message_of(value: *mut c_void) -> Message {
        let object = unsafe { object_of(value) }.expect("ASL object");
        let state = object
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let State::Message(message) = &*state else {
            panic!("message object")
        };
        message.clone()
    }

    #[test]
    fn messages_copy_replace_and_normalize_the_native_special_keys() {
        unsafe {
            assert!(asl_new(TYPE_COUNT).is_null());
            assert_eq!(
                asl_set(std::ptr::null_mut(), c"Level".as_ptr(), c"Info".as_ptr()),
                -1
            );
            let message = asl_new(TYPE_MSG);
            assert!(!message.is_null());
            assert_eq!(asl_set(message, c"Level".as_ptr(), c"Info".as_ptr()), 0);
            assert_eq!(
                asl_set(message, c"Message".as_ptr(), c"hello\n\n".as_ptr()),
                0
            );
            assert_eq!(asl_set(message, c"ReadUID".as_ptr(), c"1000".as_ptr()), 0);
            assert_eq!(asl_set(message, c"ReadUID".as_ptr(), c"1001".as_ptr()), 0);
            let stored = message_of(message);
            assert_eq!(value(&stored, b"Level"), Some(b"6".as_slice()));
            assert_eq!(value(&stored, b"Message"), Some(b"hello".as_slice()));
            assert_eq!(value(&stored, b"ReadUID"), Some(b"1001".as_slice()));
            asl_free(message);
        }
    }

    #[test]
    fn send_merges_messages_and_keeps_both_lifetimes_independent() {
        unsafe {
            let target = asl_new(TYPE_MSG);
            let source = asl_new(TYPE_MSG);
            assert_eq!(asl_set(target, c"A".as_ptr(), c"old".as_ptr()), 0);
            assert_eq!(asl_set(source, c"A".as_ptr(), c"new".as_ptr()), 0);
            assert_eq!(asl_set(source, c"B".as_ptr(), c"value".as_ptr()), 0);
            assert_eq!(asl_send(target, source), 0);
            asl_free(source);
            let merged = message_of(target);
            assert_eq!(value(&merged, b"A"), Some(b"new".as_slice()));
            assert_eq!(value(&merged, b"B"), Some(b"value".as_slice()));
            asl_free(target);
            asl_free(std::ptr::null_mut());
            asl_close(std::ptr::null_mut());
        }
    }

    #[test]
    fn standard_stderr_format_matches_apples_source_contract() {
        let client = Client {
            sender: b"helper".to_vec(),
            facility: b"com.apple.console".to_vec(),
            options: OPT_STDERR,
        };
        let message = Message {
            values: vec![
                (b"Level".to_vec(), Some(b"6".to_vec())),
                (b"Message".to_vec(), Some(b"ready".to_vec())),
            ],
        };
        assert_eq!(
            standard_line(&client, &message, b"Jan  2 03:04:05", b"host", 42),
            b"Jan  2 03:04:05 host helper[42] <Info>: ready\n"
        );
    }

    #[test]
    fn helper_client_and_message_options_follow_the_recovered_call_site() {
        let original = unsafe { CStr::from_ptr(crate::progname::getprogname()) }.to_owned();
        crate::progname::set(c"/Applications/BasemarkGPU Helper (GPU)");
        unsafe {
            let client = asl_open(std::ptr::null(), c"com.apple.console".as_ptr(), 3);
            let message = asl_new(TYPE_MSG);
            assert!(!client.is_null() && !message.is_null());
            let client_object = object_of(client).expect("client");
            let state = client_object
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let State::Client(client_state) = &*state else {
                panic!("client state")
            };
            assert_eq!(client_state.sender, b"BasemarkGPU Helper (GPU)");
            assert_eq!(client_state.facility, b"com.apple.console");
            assert_eq!(client_state.options, 3);
            drop(state);
            asl_free(message);
            asl_close(client);
        }
        crate::progname::set(&original);
    }
}
