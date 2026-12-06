//! Keeping this runtime's own state usable in the child of a guest's `fork`.
//!
//! The child has only the thread that forked. A lock any other thread held at that
//! moment stays held in the child for ever, and Darwin's libdispatch, which parks a
//! contended Rust lock, traps outright when one is waited on there. So before the
//! fork the forking thread takes every lock this runtime's background work and code
//! cache take, waiting for whatever holds them to finish, and lets them go on both
//! sides afterwards.
//!
//! The child also stays on its one thread as far as this runtime is concerned: any
//! contended lock there would trap in libdispatch for the same reason, so it starts
//! no workers of its own.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set in the child of a fork.
static IN_CHILD: AtomicBool = AtomicBool::new(false);

/// Whether this process is the child of a fork, where this runtime starts no thread.
pub fn in_child() -> bool {
    IN_CHILD.load(Ordering::Relaxed)
}

/// What the forking thread holds from just before the fork to just after it.
struct Held {
    loader: crate::dyld::ForkHold,
    prelift: crate::prelift::ForkHold,
    cache: Option<crate::cache::ForkHold>,
    fault: crate::fault::ForkHold,
    mapping: std::sync::RwLockWriteGuard<'static, ()>,
    profile: crate::aot::profile::ForkHold,
}

thread_local! {
    static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

extern "C" fn before_fork() {
    // A loader callback can enter the VM, so wait for it before holding
    // worker or cache locks. The initiating thread can reenter its own gate.
    let loader = crate::dyld::hold_for_fork();
    // A job the workers finish may need the cache's locks.
    let prelift = crate::prelift::hold_for_fork();
    let cache = crate::thunk::published().map(|vm| vm.hold_cache_for_fork());
    let fault = crate::fault::hold_for_fork();
    let mapping = crate::aot::hold_for_fork();
    let profile = crate::aot::profile::hold_for_fork();
    HELD.with(|held| {
        *held.borrow_mut() = Some(Held {
            loader,
            prelift,
            cache,
            fault,
            mapping,
            profile,
        })
    });
}

fn release(in_child: bool) {
    let Some(held) = HELD.with(|held| held.borrow_mut().take()) else {
        return;
    };
    drop(held.profile);
    drop(held.mapping);
    drop(held.fault);
    if let Some(cache) = held.cache {
        cache.release(in_child);
    }
    held.prelift.release(in_child);
    drop(held.loader);
}

extern "C" fn after_fork_in_parent() {
    release(false);
}

extern "C" fn after_fork_in_child() {
    IN_CHILD.store(true, Ordering::Relaxed);
    release(true);
}

/// Registers the fork handlers, once.
pub fn guard() {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: three functions that live as long as the process.
        unsafe {
            libc::pthread_atfork(
                Some(before_fork),
                Some(after_fork_in_parent),
                Some(after_fork_in_child),
            )
        };
    });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::process::Command;
    use std::sync::mpsc::sync_channel;
    use std::time::{Duration, Instant};

    #[test]
    fn loader_gate_is_usable_after_fork_from_either_thread() {
        const CHILD_TEST: &str = "ROSEMARY_TEST_FORK_LOADER";
        if std::env::var_os(CHILD_TEST).is_none() {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "fork::tests::loader_gate_is_usable_after_fork_from_either_thread",
                    "--nocapture",
                ])
                .env(CHILD_TEST, "1")
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(status.success(), "loader fork probe exited with {status}");
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("loader fork probe timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return;
        }

        super::guard();
        // The forking thread may have to wait for an unrelated constructor.
        let (entered, wait) = sync_channel(0);
        let worker = std::thread::spawn(move || {
            let _api = crate::dyld::lock_api();
            entered.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });
        wait.recv().unwrap();
        // SAFETY: the test process runs only this probe. The child exits
        // through a bounded probe and never returns to the test harness.
        let foreign = unsafe { libc::fork() };
        if foreign == 0 {
            probe_child(None);
        }
        worker.join().unwrap();
        check_child(foreign);

        // A constructor can itself fork while already holding the API gate.
        let api = crate::dyld::lock_api();
        // SAFETY: as for the first fork above.
        let recursive = unsafe { libc::fork() };
        if recursive == 0 {
            probe_child(Some(api));
        }
        drop(api);
        check_child(recursive);
    }

    fn probe_child(outer: Option<crate::dyld::ApiGuard>) -> ! {
        // SAFETY: the process is the test's fork child. A stuck gate must not
        // leave this process behind when the outer probe times out.
        unsafe { libc::alarm(2) };
        let reentered = crate::dyld::lock_api();
        drop(reentered);
        drop(outer);
        let _again = crate::dyld::lock_api();
        // SAFETY: exit the fork child without running inherited test cleanup.
        unsafe { libc::_exit(if super::in_child() { 0 } else { 1 }) }
    }

    fn check_child(pid: libc::pid_t) {
        assert!(pid > 0, "fork failed");
        let mut status = 0;
        // SAFETY: pid is the child this test just forked, and status is writable.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(
            libc::WIFEXITED(status),
            "fork child wait status {status:#x}"
        );
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }
}
