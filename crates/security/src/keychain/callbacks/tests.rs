use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

unsafe extern "C" fn barrier(_context: *mut c_void) {}

fn flush() {
    unsafe { queue::sync_f(notification_queue(), 0, barrier as *const () as u64) };
}

fn pump(mode: &str) {
    corefoundation::runloop::current().run_in_mode(mode, 0.0, false);
}

unsafe extern "C" fn unused(_event: u32, _info: *mut CallbackInfo, _ctx: *mut c_void) -> i32 {
    panic!("a zero-mask registration must not run")
}

#[test]
fn errors_and_removal_preserve_the_registration_run_loop_reference() {
    foundation::bootstrap();
    unsafe {
        let loop_ = cf::CFRunLoopGetCurrent();
        let before = cf::CFGetRetainCount(loop_);
        assert_eq!(SecKeychainAddCallback(None, 0, std::ptr::null_mut()), PARAM);
        assert_eq!(SecKeychainRemoveCallback(None), PARAM);
        assert_eq!(SecKeychainRemoveCallback(Some(unused)), INVALID_CALLBACK);
        assert_eq!(
            SecKeychainAddCallback(Some(unused), 0, std::ptr::null_mut()),
            SUCCESS
        );
        assert_eq!(cf::CFGetRetainCount(loop_), before + 1);
        assert_eq!(
            SecKeychainAddCallback(Some(unused), u32::MAX, std::ptr::dangling_mut()),
            DUPLICATE_CALLBACK
        );
        assert_eq!(cf::CFGetRetainCount(loop_), before + 1);
        assert_eq!(SecKeychainRemoveCallback(Some(unused)), SUCCESS);
        assert_eq!(cf::CFGetRetainCount(loop_), before);
        assert_eq!(SecKeychainRemoveCallback(Some(unused)), INVALID_CALLBACK);
    }
    pump(corefoundation::runloop::DEFAULT_MODE);
    flush();
}

static SEEN: Mutex<Vec<(u32, i32, usize, usize, usize)>> = Mutex::new(Vec::new());

unsafe extern "C" fn record(event: u32, info: *mut CallbackInfo, context: *mut c_void) -> i32 {
    let info = unsafe { &mut *info };
    assert_eq!(info.version, 0);
    SEEN.lock().unwrap().push((
        event,
        info.pid,
        context as usize,
        info.item as usize,
        info.keychain as usize,
    ));
    // A client may edit its info without changing which objects the timer owns.
    info.item = std::ptr::null();
    info.keychain = std::ptr::null();
    -123456789
}

#[test]
fn activation_and_delivery_use_default_mode_and_queued_calls_survive_removal() {
    foundation::bootstrap();
    SEEN.lock().unwrap().clear();
    let item = corefoundation::collections::new_data(vec![1, 2]);
    let keychain = corefoundation::collections::new_data(vec![3, 4]);
    unsafe {
        assert_eq!(
            SecKeychainAddCallback(Some(record), 1 << 11, 0x1234usize as *mut c_void),
            SUCCESS
        );
        post_event(11, 9, item, keychain);
    }
    flush();
    pump("CallbackOtherMode");
    flush();
    assert!(
        !CALLBACKS
            .lock()
            .unwrap()
            .iter()
            .find(|r| std::ptr::fn_addr_eq(r.callback, record as Callback))
            .unwrap()
            .active
    );
    pump(corefoundation::runloop::DEFAULT_MODE);
    flush();
    assert!(SEEN.lock().unwrap().is_empty());
    // Use a kind no other test registers, as callbacks share a process registry.
    unsafe { post_event(13, 11, item, keychain) };
    flush();
    pump(corefoundation::runloop::DEFAULT_MODE);
    assert!(SEEN.lock().unwrap().is_empty());
    unsafe { post_event(11, -42, item, keychain) };
    flush();
    unsafe {
        assert_eq!(cf::CFGetRetainCount(item), 2);
        assert_eq!(cf::CFGetRetainCount(keychain), 2);
        assert_eq!(SecKeychainRemoveCallback(Some(record)), SUCCESS);
        post_event(11, 99, item, keychain);
    }
    flush();
    pump("CallbackOtherMode");
    assert!(SEEN.lock().unwrap().is_empty());
    pump(corefoundation::runloop::DEFAULT_MODE);
    assert_eq!(
        *SEEN.lock().unwrap(),
        [(11, -42, 0x1234, item as usize, keychain as usize)]
    );
    unsafe {
        assert_eq!(cf::CFGetRetainCount(item), 1);
        assert_eq!(cf::CFGetRetainCount(keychain), 1);
        cf::CFRelease(item);
        cf::CFRelease(keychain);
    }
}

struct ThreadContext {
    thread: std::thread::ThreadId,
    calls: AtomicUsize,
    removals: Mutex<Vec<i32>>,
}

unsafe extern "C" fn remove_self(
    _event: u32,
    _info: *mut CallbackInfo,
    context: *mut c_void,
) -> i32 {
    let context = unsafe { &*(context as *const ThreadContext) };
    assert_eq!(std::thread::current().id(), context.thread);
    context.calls.fetch_add(1, Ordering::Relaxed);
    context
        .removals
        .lock()
        .unwrap()
        .push(unsafe { SecKeychainRemoveCallback(Some(remove_self)) });
    1
}

#[test]
fn callbacks_run_on_the_registration_thread_and_can_remove_themselves() {
    foundation::bootstrap();
    let (ready, receiver) = std::sync::mpsc::channel();
    let (go, commands) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let context = Arc::new(ThreadContext {
            thread: std::thread::current().id(),
            calls: AtomicUsize::new(0),
            removals: Mutex::new(Vec::new()),
        });
        unsafe {
            assert_eq!(
                SecKeychainAddCallback(
                    Some(remove_self),
                    1 << 12,
                    Arc::as_ptr(&context).cast_mut().cast()
                ),
                SUCCESS
            )
        };
        pump(corefoundation::runloop::DEFAULT_MODE);
        flush();
        ready.send(Arc::clone(&context)).unwrap();
        commands.recv().unwrap();
        pump("CallbackOtherMode");
        assert_eq!(context.calls.load(Ordering::Relaxed), 0);
        pump(corefoundation::runloop::DEFAULT_MODE);
        assert_eq!(context.calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            *context.removals.lock().unwrap(),
            [SUCCESS, INVALID_CALLBACK]
        );
    });
    let context = receiver.recv().unwrap();
    unsafe {
        post_event(12, 1, std::ptr::null(), std::ptr::null());
        post_event(12, 2, std::ptr::null(), std::ptr::null());
    }
    flush();
    assert_eq!(context.calls.load(Ordering::Relaxed), 0);
    go.send(()).unwrap();
    worker.join().unwrap();
}

unsafe extern "C" fn abandoned(
    _event: u32,
    _info: *mut CallbackInfo,
    _context: *mut c_void,
) -> i32 {
    0
}

#[test]
fn registration_keeps_a_finished_threads_run_loop_until_removed() {
    foundation::bootstrap();
    let callback = std::hint::black_box(abandoned as Callback);
    let weak = std::thread::spawn(move || {
        let loop_ = corefoundation::runloop::current();
        unsafe {
            assert_eq!(
                SecKeychainAddCallback(Some(callback), 0, std::ptr::null_mut()),
                SUCCESS
            )
        };
        Arc::downgrade(&loop_)
    })
    .join()
    .unwrap();
    assert!(weak.upgrade().is_some());
    unsafe { assert_eq!(SecKeychainRemoveCallback(Some(callback)), SUCCESS) };
    assert!(weak.upgrade().is_none());
}
