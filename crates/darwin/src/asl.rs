//! Legacy ASL clients and messages for the diagnostic path. The message's
//! options are not authorization decisions and do not install a sandbox.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, VaList, c_char, c_int, c_void};
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

const LEVELS: [&[u8]; 8] = [
    b"Emergency",
    b"Alert",
    b"Critical",
    b"Error",
    b"Warning",
    b"Notice",
    b"Info",
    b"Debug",
];

type Object = Mutex<State>;
type Message = BTreeMap<Vec<u8>, Option<CString>>;

enum State {
    Message(Message),
    List(Vec<Arc<Object>>),
    Client(Client),
}

#[derive(Clone)]
struct Client {
    sender: CString,
    facility: CString,
    stderr: bool,
}

fn object(state: State) -> *mut c_void {
    Arc::into_raw(Arc::new(Mutex::new(state))).cast_mut().cast()
}

fn lock(object: &Object) -> MutexGuard<'_, State> {
    object
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe fn string<'a>(s: *const c_char) -> Option<&'a CStr> {
    // SAFETY: null or a readable NUL-terminated string, as supplied by ASL callers.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) })
}

impl Client {
    fn new(identifier: Option<&CStr>, facility: Option<&CStr>, options: u32) -> Self {
        // With the builtin loader getprogname is initialized from guest argv[0].
        let sender =
            identifier.unwrap_or_else(|| unsafe { CStr::from_ptr(crate::progname::getprogname()) });
        let facility = facility.unwrap_or_else(|| {
            if unsafe { libc::getuid() } == 0 {
                c"daemon"
            } else {
                c"user"
            }
        });
        Self {
            sender: sender.to_owned(),
            facility: facility.to_owned(),
            stderr: options & 1 != 0
                && unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_GETFD) } >= 0,
        }
    }
}

unsafe extern "C" fn asl_open(
    identifier: *const c_char,
    facility: *const c_char,
    options: u32,
) -> *mut c_void {
    object(State::Client(Client::new(
        unsafe { string(identifier) },
        unsafe { string(facility) },
        options,
    )))
}

unsafe extern "C" fn asl_new(kind: u32) -> *mut c_void {
    match kind {
        // Messages and query messages have the same key/value representation
        // for asl_set/get. Query operators and search are not implemented here.
        0 | 1 => object(State::Message(Message::new())),
        2 => object(State::List(Vec::new())),
        _ => std::ptr::null_mut(),
    }
}

fn normalized(key: &[u8], value: Option<&CStr>) -> Option<CString> {
    if key == b"Level" {
        let bytes = value.map_or(b"".as_slice(), CStr::to_bytes);
        let digit = match bytes {
            [digit @ b'0'..=b'7'] => *digit,
            _ => {
                b'0' + LEVELS
                    .iter()
                    .position(|name| bytes.eq_ignore_ascii_case(name))
                    .unwrap_or(7) as u8
            }
        };
        return CString::new([digit]).ok();
    }
    let value = value?;
    if key != b"Message" {
        return Some(value.to_owned());
    }
    let bytes = value.to_bytes();
    let end = bytes.iter().rposition(|&b| b != b'\n')? + 1;
    CString::new(&bytes[..end]).ok()
}

unsafe extern "C" fn asl_set(
    message: *mut c_void,
    key: *const c_char,
    value: *const c_char,
) -> c_int {
    // SAFETY: live object and strings, or null.
    let (Some(message), Some(key)) = (unsafe { message.cast::<Object>().as_ref() }, unsafe {
        string(key)
    }) else {
        return -1;
    };
    let key = key.to_bytes().to_vec();
    let value = normalized(&key, unsafe { string(value) });
    let State::Message(message) = &mut *lock(message) else {
        return -1;
    };
    message.insert(key, value);
    0
}

unsafe extern "C" fn asl_get(message: *mut c_void, key: *const c_char) -> *const c_char {
    // SAFETY: live object and key, or null.
    let (Some(message), Some(key)) = (unsafe { message.cast::<Object>().as_ref() }, unsafe {
        string(key)
    }) else {
        return std::ptr::null();
    };
    let State::Message(message) = &*lock(message) else {
        return std::ptr::null();
    };
    // This borrows a NUL-terminated value until overwritten or the object
    // is freed. The caller must not race a borrowed value with its mutation.
    get(message, key.to_bytes()).map_or(std::ptr::null(), CStr::as_ptr)
}

fn get<'a>(message: &'a Message, key: &[u8]) -> Option<&'a CStr> {
    message.get(key).and_then(Option::as_deref)
}

fn local_time() -> Vec<u8> {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    let mut line = [0u8; 32];
    let length = unsafe {
        if libc::localtime_r(&now, time.as_mut_ptr()).is_null() {
            return b"0".to_vec();
        }
        libc::strftime(
            line.as_mut_ptr().cast(),
            line.len(),
            c"%b %e %H:%M:%S".as_ptr(),
            time.as_ptr(),
        )
    };
    line[..length].to_vec()
}

fn host_name() -> Vec<u8> {
    let mut name = [0; 256];
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return b"unknown".to_vec();
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    name[..end].to_vec()
}

fn append_log_text(out: &mut Vec<u8>, mut text: &[u8]) {
    while let Some((&byte, rest)) = text.split_first() {
        let separator = match text {
            [0xc2, 0x85, ..] => 2,
            [0xe2, 0x80, 0xa8 | 0xa9, ..] => 3,
            [b'\r' | b'\n', ..] => 1,
            _ => 0,
        };
        if separator != 0 {
            out.extend_from_slice(b"\n\t");
            text = &text[separator..];
        } else {
            if byte == 8 {
                out.extend_from_slice(b"^H");
            } else {
                out.push(byte);
            }
            text = rest;
        }
    }
}

fn standard_line(
    sender: &[u8],
    level: usize,
    text: &[u8],
    time: &[u8],
    host: &[u8],
    pid: i32,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(time);
    out.push(b' ');
    append_log_text(&mut out, host);
    out.push(b' ');
    append_log_text(&mut out, sender);
    out.extend_from_slice(format!("[{pid}] <").as_bytes());
    out.extend_from_slice(LEVELS[level]);
    out.extend_from_slice(b">: ");
    append_log_text(&mut out, text);
    out.push(b'\n');
    out
}

fn log_message(client: &Client, message: &Message) {
    let level = get(message, b"Level").map_or(7, |s| (s.to_bytes()[0] - b'0') as usize);
    let text = get(message, b"Message").unwrap_or(c"");
    if client.stderr {
        let sender = get(message, b"Sender").unwrap_or(&client.sender);
        let output = standard_line(
            sender.to_bytes(),
            level,
            text.to_bytes(),
            &local_time(),
            &host_name(),
            unsafe { libc::getpid() },
        );
        let _ = std::io::stderr().lock().write_all(&output);
    }
    if level <= libc::LOG_NOTICE as usize {
        let facility = match get(message, b"Facility")
            .unwrap_or(&client.facility)
            .to_bytes()
        {
            b"daemon" => libc::LOG_DAEMON,
            _ => libc::LOG_USER,
        };
        // SAFETY: the format is constant; it never interprets the message text.
        unsafe { libc::syslog(facility | level as c_int, c"%s".as_ptr(), text.as_ptr()) };
    }
}

unsafe extern "C" fn asl_send(receiver: *mut c_void, message: *mut c_void) -> c_int {
    // SAFETY: the caller holds its references through this call.
    let Some(source) = (unsafe { message.cast::<Object>().as_ref() }) else {
        return 0;
    };
    if receiver == message {
        return 0;
    }
    let (entries, single) = match &*lock(source) {
        State::Message(value) => {
            let raw = message.cast::<Object>();
            // SAFETY: asl_new/open create Arc-backed handles; take a separate
            // reference so an appended list can outlive the sender's handle.
            let entry = unsafe {
                Arc::increment_strong_count(raw);
                Arc::from_raw(raw)
            };
            (vec![entry], Some(value.clone()))
        }
        State::List(entries) => (entries.clone(), None),
        State::Client(_) => return 0,
    };
    let client = if let Some(receiver) = unsafe { receiver.cast::<Object>().as_ref() } {
        match &mut *lock(receiver) {
            State::Client(client) => client.clone(),
            State::List(list) => {
                list.extend(entries);
                return 0;
            }
            State::Message(target) => {
                if let Some(source) = single {
                    for (key, value) in source {
                        target.entry(key).or_insert(value);
                    }
                }
                return 0;
            }
        }
    } else {
        Client::new(None, None, 0)
    };
    if let Some(snapshot) = single {
        log_message(&client, &snapshot);
    } else {
        for entry in entries {
            let snapshot = match &*lock(&entry) {
                State::Message(message) => message.clone(),
                _ => continue,
            };
            log_message(&client, &snapshot);
        }
    }
    // ASL's send reports 0 irrespective of where the diagnostic was written.
    0
}

unsafe extern "C" fn asl_free(object: *mut c_void) {
    if !object.is_null() {
        // SAFETY: consume exactly the client or message reference the caller owns.
        unsafe { Arc::decrement_strong_count(object.cast::<Object>()) };
    }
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
    functions in crate::library::SYSTEM_ASL {
        "asl_open" => asl_open,
        "asl_new" => asl_new,
        "asl_get" => asl_get,
        "asl_set" => asl_set,
        "asl_send" => asl_send,
        "asl_free" | "asl_close" => asl_free,
        "asl_log" => asl_log,
        "asl_vlog" => darwin_asl_vlog,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(kind: u32) -> *mut c_void {
        let object = unsafe { asl_new(kind) };
        assert!(!object.is_null());
        object
    }

    /// Fetch while the message is live and no setter races the returned bytes.
    unsafe fn value(object: *mut c_void, key: &CStr) -> Option<CString> {
        unsafe { string(asl_get(object, key.as_ptr())) }.map(CStr::to_owned)
    }

    #[test]
    fn message_values_are_copied_and_special_keys_match_the_native_lifecycle() {
        unsafe {
            assert!(asl_new(7).is_null());
            assert_eq!(
                asl_set(std::ptr::null_mut(), c"K".as_ptr(), c"V".as_ptr()),
                -1
            );
            let client = asl_open(c"fixture".as_ptr(), c"com.apple.console".as_ptr(), 0);
            let message = new(0);
            let query = new(1);
            let list = new(2);
            let mut original = *b"ABC\0";
            assert_eq!(
                asl_set(message, c"Key".as_ptr(), original.as_ptr().cast()),
                0
            );
            original[0] = b'Z';
            assert_ne!(CStr::from_bytes_with_nul(&original).unwrap(), c"ABC");
            assert_eq!(value(message, c"Key").as_deref(), Some(c"ABC"));
            assert_eq!(asl_set(message, c"Key".as_ptr(), c"XYZ".as_ptr()), 0);
            assert_eq!(value(message, c"Key").as_deref(), Some(c"XYZ"));
            assert!(value(message, c"key").is_none());
            assert_eq!(asl_set(message, c"Level".as_ptr(), c"INFO".as_ptr()), 0);
            assert_eq!(value(message, c"Level").as_deref(), Some(c"6"));
            assert_eq!(
                asl_set(message, c"Message".as_ptr(), c"fixture line\n\n".as_ptr()),
                0
            );
            assert_eq!(value(message, c"Message").as_deref(), Some(c"fixture line"));
            assert_eq!(asl_set(message, c"Message".as_ptr(), c"\n".as_ptr()), 0);
            assert!(value(message, c"Message").is_none());
            assert_eq!(asl_set(query, c"Level".as_ptr(), std::ptr::null()), 0);
            assert_eq!(value(query, c"Level").as_deref(), Some(c"7"));
            assert_eq!(asl_set(list, c"Level".as_ptr(), c"0".as_ptr()), -1);
            assert!(value(client, c"Facility").is_none());
            assert_eq!(asl_send(client, message), 0);
            for object in [client, message, query, list, std::ptr::null_mut()] {
                asl_free(object);
            }
        }
    }

    #[test]
    fn sending_to_a_message_merges_without_replacing_and_list_owns_its_member() {
        unsafe {
            let target = new(0);
            let source = new(0);
            let list = new(2);
            asl_set(target, c"A".as_ptr(), c"old".as_ptr());
            asl_set(source, c"A".as_ptr(), c"new".as_ptr());
            asl_set(source, c"B".as_ptr(), c"added".as_ptr());
            asl_send(target, source);
            asl_send(list, source);
            {
                let guard = lock(&*list.cast::<Object>());
                let State::List(entries) = &*guard else {
                    panic!("list")
                };
                assert_eq!(Arc::strong_count(&entries[0]), 2);
                asl_free(source);
                assert_eq!(Arc::strong_count(&entries[0]), 1);
            }
            assert_eq!(value(target, c"A").as_deref(), Some(c"old"));
            assert_eq!(value(target, c"B").as_deref(), Some(c"added"));
            asl_free(target);
            asl_free(list);
        }
    }

    #[test]
    fn standard_line_keeps_text_and_indents_embedded_line_separators() {
        assert_eq!(
            standard_line(
                b"helper",
                6,
                b"ready\nnext\x08",
                b"Jan  2 03:04:05",
                b"host",
                42
            ),
            b"Jan  2 03:04:05 host helper[42] <Info>: ready\n\tnext^H\n",
        );
    }
}
