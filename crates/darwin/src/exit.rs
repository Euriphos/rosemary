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
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn claim_process_exit() {
    // SAFETY: both calls identify this process and thread without arguments.
    let process = unsafe { libc::getpid() } as u64;
    let caller = (process << 32) | unsafe { libc::gettid() } as u32 as u64;
    loop {
        let owner = EXIT_OWNER.load(Ordering::Acquire);
        if owner == caller {
            return; // A guest handler can call exit again on its own thread.
        }
        if owner >> 32 == process {
            // A competing caller cannot finalize libraries the owner uses.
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
    #[cfg(target_os = "linux")]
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
    use std::sync::atomic::{AtomicU64, Ordering};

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
}
