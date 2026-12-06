//! The guest's exit handlers: `atexit`, `atexit_b` and `__cxa_atexit` in one list
//! this crate owns. Normal guest exit drains it before entering host libc.
//!
//! Owned rather than handed to the host's `__cxa_atexit` for two reasons. One list
//! keeps Darwin's order across all three registration calls, with stdio's flush
//! after every one of them. And `dlclose` has to run exactly the handlers of the
//! image it unloads - Darwin's `__cxa_finalize_ranges` - which the host's list,
//! keyed by ELF objects, cannot be asked to do for a Mach-O image.

use std::ffi::{c_int, c_void};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

/// What a handler is called as. A zero-argument `atexit` handler ignores the
/// register its argument arrives in.
pub type Handler = unsafe extern "C" fn(*mut c_void);

struct Entry {
    func: Handler,
    arg: usize,
    /// The `__dso_handle` it was registered against, or 0 for `atexit`.
    dso: u64,
    /// The guest code it will run, which is what an image's ranges are matched
    /// against: `func` itself, except where `func` is this crate's own wrapper.
    owner: u64,
}

/// Last registered last; run from the end.
static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static GUEST_THREAD_CLEANUP: OnceLock<fn()> = OnceLock::new();
static EXIT_OWNER: AtomicU64 = AtomicU64::new(0);

enum HostCleanup {
    Complete,
    Pending(fn() -> bool),
    FinalizersUnsafe,
}

static PROCESS_CLEANUP: Mutex<HostCleanup> = Mutex::new(HostCleanup::Complete);

fn entries() -> MutexGuard<'static, Vec<Entry>> {
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Add a handler, as `__cxa_atexit(func, arg, dso)` does. Returns 0.
///
/// `owner` is the address `dlclose` decides ownership by; see [`Entry::owner`].
pub fn register(func: Handler, arg: *mut c_void, dso: u64, owner: u64) -> c_int {
    // Both before the hook: the host runs its handlers last-registered first,
    // and stdio's flush has to come after every guest handler.
    crate::stdio::register_cleanup();
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        extern "C" fn at_exit() {
            run(|_| true);
        }
        // SAFETY: a plain `extern "C"` function with no captures.
        unsafe { libc::atexit(at_exit) };
    });
    entries().push(Entry {
        func,
        arg: arg as usize,
        dso,
        owner,
    });
    0
}

/// Run and remove every handler `wanted` accepts, last registered first.
///
/// One at a time with the lock released, because a handler may register another
/// or call `exit`, and Darwin runs a handler registered during finalization too.
fn run(wanted: impl Fn(&Entry) -> bool) {
    loop {
        let next = {
            let mut list = entries();
            match list.iter().rposition(&wanted) {
                Some(i) => list.remove(i),
                None => return,
            }
        };
        // SAFETY: the registrant's promise that `func` accepts `arg`, and the
        // image holding `func` is still mapped: an unload finalizes before it
        // unmaps.
        unsafe { (next.func)(next.arg as *mut c_void) };
    }
}

/// `__cxa_finalize(dso)`: the handlers registered against `dso`, or every
/// handler for a null one.
pub fn finalize(dso: u64) {
    run(|e| dso == 0 || e.dso == dso);
}

/// Install dyld's caller-specific guest TLS termination step.
pub fn set_guest_thread_cleanup(cleanup: fn()) {
    GUEST_THREAD_CLEANUP.get_or_init(|| cleanup);
}

/// Install the runtime's host cleanup, after the guest's exit handlers and
/// before libc begins destroying this thread's host thread-local storage. The
/// cleanup returns false if host destructors cannot run safely.
pub fn set_process_cleanup(cleanup: fn() -> bool) {
    *PROCESS_CLEANUP.lock().unwrap_or_else(|e| e.into_inner()) = HostCleanup::Pending(cleanup);
}

fn cleanup_host() -> bool {
    let cleanup = {
        let mut state = PROCESS_CLEANUP.lock().unwrap_or_else(|e| e.into_inner());
        match *state {
            HostCleanup::Complete => return true,
            HostCleanup::FinalizersUnsafe => return false,
            HostCleanup::Pending(cleanup) => {
                *state = HostCleanup::FinalizersUnsafe;
                cleanup
            }
        }
    };
    if cleanup() {
        *PROCESS_CLEANUP.lock().unwrap_or_else(|e| e.into_inner()) = HostCleanup::Complete;
        return true;
    }
    false
}

fn claim_process_exit() {
    // SAFETY: getpid identifies this host process.
    let process = unsafe { libc::getpid() } as u64;
    // The host thread key is already 32 bits. Include the PID because a
    // forked child can inherit the same thread key in a different process.
    let caller = (process << 32) | u64::from(crate::pthread::id());
    loop {
        let owner = EXIT_OWNER.load(Ordering::Acquire);
        if owner == caller {
            return; // A guest handler can call exit again on its own thread.
        }
        if owner >> 32 == process {
            // A competing caller cannot finalize libraries the owner uses.
            #[cfg(test)]
            tests::COMPETITOR_PARKING.store(true, Ordering::Release);
            std::thread::park();
        } else if EXIT_OWNER
            .compare_exchange(owner, caller, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return; // No owner, or a parent process's owner inherited by fork.
        }
    }
}

/// Complete a normal guest exit.
pub fn exit_process(status: c_int) -> ! {
    claim_process_exit();
    if let Some(cleanup) = GUEST_THREAD_CLEANUP.get() {
        cleanup();
    }
    finalize(0);
    let safe_to_finalize_host = cleanup_host();
    finalize(0);
    if !safe_to_finalize_host {
        crate::stdio::flush_at_exit();
        // SAFETY: the guest's exit handlers and stdio cleanup have
        // completed. This exit cannot safely run library finalizers.
        unsafe { libc::_exit(status) }
    }
    // SAFETY: ends the process with its remaining host handlers.
    unsafe { libc::exit(status) }
}

/// `__cxa_finalize_ranges`: the handlers whose code or DSO handle lies in one of
/// `ranges`, which are an image's mapped extents. What `dlclose` calls before it
/// unmaps them.
pub fn finalize_ranges(ranges: &[Range<u64>]) {
    run(|e| {
        ranges
            .iter()
            .any(|r| r.contains(&e.owner) || r.contains(&e.dso))
    });
    // A macOS host's guest registers with the real libSystem, which keeps its own
    // list and has the real function for it.
    #[cfg(target_os = "macos")]
    host_finalize_ranges(ranges);
}

#[cfg(target_os = "macos")]
fn host_finalize_ranges(ranges: &[Range<u64>]) {
    #[repr(C)]
    struct CxaRange {
        addr: *const c_void,
        length: usize,
    }
    // SAFETY: a NUL-terminated name looked up in the global scope.
    let f = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"__cxa_finalize_ranges".as_ptr()) };
    if f.is_null() {
        return;
    }
    let list: Vec<CxaRange> = ranges
        .iter()
        .map(|r| CxaRange {
            addr: r.start as usize as *const c_void,
            length: (r.end - r.start) as usize,
        })
        .collect();
    // SAFETY: libSystem's `void __cxa_finalize_ranges(const __cxa_range_t *, unsigned)`.
    let f: unsafe extern "C" fn(*const CxaRange, u32) = unsafe { std::mem::transmute(f) };
    unsafe { f(list.as_ptr(), list.len() as u32) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Output, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::time::{Duration, Instant};

    static RAN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    unsafe extern "C" fn record(arg: *mut c_void) {
        RAN.lock().unwrap().push(arg as u64);
    }

    // Unique per test, so two tests running at once never claim each other's.
    static NEXT: AtomicU64 = AtomicU64::new(0x7000_0000_0000);

    fn range() -> Range<u64> {
        let base = NEXT.fetch_add(0x1_0000, Ordering::Relaxed);
        base..base + 0x1_0000
    }

    fn ran(within: &Range<u64>) -> Vec<u64> {
        RAN.lock()
            .unwrap()
            .iter()
            .copied()
            .filter(|a| within.contains(a))
            .collect()
    }

    #[test]
    fn finalizing_an_images_ranges_runs_only_its_handlers_in_reverse() {
        let (image, other) = (range(), range());
        register(record, image.start as _, 0, image.start + 1);
        register(record, other.start as _, 0, other.start + 1);
        register(record, (image.start + 2) as _, image.start, 0);

        finalize_ranges(std::slice::from_ref(&image));

        // The second matched by its DSO handle alone.
        assert_eq!(ran(&image), [image.start + 2, image.start]);
        assert!(ran(&other).is_empty());
        // Gone once run: a second unload of the same range finds nothing.
        finalize_ranges(std::slice::from_ref(&image));
        assert_eq!(ran(&image).len(), 2);
        finalize_ranges(std::slice::from_ref(&other));
        assert_eq!(ran(&other), [other.start]);
    }

    #[test]
    fn finalize_matches_by_dso_handle() {
        let image = range();
        register(record, image.start as _, image.start, 0);
        register(record, (image.start + 1) as _, image.start + 3, 0);
        finalize(image.start);
        assert_eq!(ran(&image), [image.start]);
        finalize(image.start + 3);
    }

    const EXIT_TEST_CHILD: &str = "ROSEMARY_PROCESS_EXIT_TEST_CHILD";
    static TEST_OWNER: AtomicU32 = AtomicU32::new(0);
    static OWNER_TLS_RAN: AtomicBool = AtomicBool::new(false);
    static START_COMPETITOR: AtomicBool = AtomicBool::new(false);
    pub(super) static COMPETITOR_PARKING: AtomicBool = AtomicBool::new(false);

    fn run_exit_test(test: &str) -> Output {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("exit::tests::{test}"), "--nocapture"])
            .env(EXIT_TEST_CHILD, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "{test} did not exit: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        child.wait_with_output().unwrap()
    }

    fn exit_test_line(line: &[u8]) {
        // SAFETY: the test process inherits stderr, and line remains readable.
        unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
    }

    fn test_guest_thread_cleanup() {
        if crate::pthread::id() != TEST_OWNER.load(Ordering::Acquire) {
            // SAFETY: report if the competitor ever reaches guest TLS.
            unsafe { libc::_exit(81) }
        }
        if !OWNER_TLS_RAN.swap(true, Ordering::AcqRel) {
            exit_test_line(b"owner TLS\n");
        }
    }

    unsafe extern "C" fn recursive_exit_handler(_arg: *mut c_void) {
        exit_test_line(b"owner handler\n");
        START_COMPETITOR.store(true, Ordering::Release);
        let end = Instant::now() + Duration::from_secs(2);
        while !COMPETITOR_PARKING.load(Ordering::Acquire) {
            if Instant::now() >= end {
                // SAFETY: this test process failed to reach the exit gate.
                unsafe { libc::_exit(82) }
            }
            std::thread::yield_now();
        }
        exit_process(23);
    }

    unsafe extern "C" fn older_exit_handler(_arg: *mut c_void) {
        exit_test_line(b"older handler\n");
    }

    #[test]
    fn process_exit_serializes_competitors_and_allows_owner_reentry() {
        if std::env::var_os(EXIT_TEST_CHILD).is_some() {
            TEST_OWNER.store(crate::pthread::id(), Ordering::Release);
            set_guest_thread_cleanup(test_guest_thread_cleanup);
            register(older_exit_handler, std::ptr::null_mut(), 0, 0);
            register(recursive_exit_handler, std::ptr::null_mut(), 0, 0);
            std::thread::spawn(|| {
                while !START_COMPETITOR.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                exit_process(22);
            });
            exit_process(21);
        }
        let output = run_exit_test("process_exit_serializes_competitors_and_allows_owner_reentry");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(23), "{stderr}");
        assert_eq!(stderr, "owner TLS\nowner handler\nolder handler\n");
    }

    #[test]
    fn process_exit_replaces_the_inherited_owner_in_a_fork_child() {
        if std::env::var_os(EXIT_TEST_CHILD).is_some() {
            claim_process_exit();
            let inherited = EXIT_OWNER.load(Ordering::Acquire);
            // The child tests only the lock-free claim and exits directly.
            // SAFETY: neither child path runs guest or host finalizers.
            let child = unsafe { libc::fork() };
            if child == 0 {
                claim_process_exit();
                let child_owner = EXIT_OWNER.load(Ordering::Acquire);
                // SAFETY: getpid identifies this child.
                let child_process = unsafe { libc::getpid() } as u64;
                let claimed = child_owner != inherited && child_owner >> 32 == child_process;
                // SAFETY: ends the fork child without any finalizers.
                unsafe { libc::_exit(if claimed { 24 } else { 83 }) }
            }
            assert!(child > 0, "fork: {}", std::io::Error::last_os_error());
            let mut status = 0;
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                // SAFETY: child is ours and status is writable.
                let waited = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) };
                if waited == child {
                    break;
                }
                if waited < 0 {
                    let err = std::io::Error::last_os_error();
                    assert_eq!(
                        err.kind(),
                        std::io::ErrorKind::Interrupted,
                        "waitpid: {err}"
                    );
                }
                if Instant::now() >= deadline {
                    // SAFETY: this test owns the child that has yet to exit.
                    unsafe {
                        libc::kill(child, libc::SIGKILL);
                        libc::waitpid(child, &mut status, 0);
                    }
                    panic!("fork child could not claim process exit");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(libc::WIFEXITED(status));
            assert_eq!(libc::WEXITSTATUS(status), 24);
            assert_eq!(EXIT_OWNER.load(Ordering::Acquire), inherited);
            // SAFETY: ends the subprocess running the fork control.
            unsafe { libc::_exit(24) }
        }
        let output = run_exit_test("process_exit_replaces_the_inherited_owner_in_a_fork_child");
        assert_eq!(
            output.status.code(),
            Some(24),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
