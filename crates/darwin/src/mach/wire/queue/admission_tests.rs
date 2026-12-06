use super::*;

struct Queue {
    address: Address,
    owner: File,
    state: State,
}

impl Queue {
    fn new() -> Self {
        let address = crate::mach::wire::fresh_address();
        let owner = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path(address).unwrap())
            .unwrap();
        owner.set_len(size_of::<Header>() as u64).unwrap();
        range_lock(owner.as_raw_fd(), OWNER, libc::F_WRLCK as _, false).unwrap();
        let state = State::map(reopen(owner.as_raw_fd()).unwrap()).unwrap();
        state.header().limit.store(DEFAULT_LIMIT, Ordering::Relaxed);
        state.header().owner_generation.store(1, Ordering::Relaxed);
        state.header().magic.store(MAGIC, Ordering::Release);
        Self {
            address,
            owner,
            state,
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(path(self.address).unwrap());
    }
}

#[test]
fn a_new_owner_and_an_independent_mapping_observe_the_same_header() {
    let queue = Queue::new();
    let peer = State::open(queue.address).unwrap();
    assert!(peer.alive().unwrap());
    assert_eq!(peer.header().limit.load(Ordering::Acquire), DEFAULT_LIMIT);
    range_lock(queue.owner.as_raw_fd(), OWNER, libc::F_UNLCK as _, false).unwrap();
    assert!(!peer.alive().unwrap());
}

#[test]
fn slot_leases_remain_live_until_their_descriptors_close() {
    let queue = Queue::new();
    queue
        .state
        .header()
        .limit
        .store(MAX_LIMIT, Ordering::Relaxed);
    let mut leases = Vec::new();
    let guard = queue.state.lock().unwrap();
    for slot in 0..MAX_LIMIT as usize {
        leases.push(guard.reserve(slot).unwrap());
    }
    assert_eq!(
        guard.live().unwrap(),
        (MAX_LIMIT as usize, Some(MAX_LIMIT as usize))
    );
    leases.clear();
    assert_eq!(guard.live().unwrap(), (0, Some(0)));
}

#[test]
fn releasing_capacity_grants_the_oldest_live_waiter() {
    let queue = Queue::new();
    queue.state.header().limit.store(1, Ordering::Relaxed);
    let guard = queue.state.lock().unwrap();
    let in_use = guard.reserve(0).unwrap();
    let first = guard.lease(1, true).unwrap();
    let second = guard.lease(2, true).unwrap();
    assert!(!guard.granted(1) && !guard.granted(2));
    // Release the lease explicitly so an unrelated test spawning a child
    // cannot temporarily extend the life of this open file description.
    range_lock(in_use.as_raw_fd(), SLOTS, libc::F_UNLCK as _, false).unwrap();
    assert_eq!(guard.live().unwrap().0, 1);
    assert!(guard.granted(1) && !guard.granted(2));
    range_lock(first.as_raw_fd(), SLOTS + 1, libc::F_UNLCK as _, false).unwrap();
    assert_eq!(guard.live().unwrap().0, 1);
    assert!(guard.granted(2));
    range_lock(second.as_raw_fd(), SLOTS + 2, libc::F_UNLCK as _, false).unwrap();
    assert_eq!(guard.live().unwrap().0, 0);
}

#[test]
fn a_process_exit_releases_its_mutex_and_slot_lease() {
    const CHILD: &str = "ROSEMARY_TEST_QUEUE_ADMISSION_ADDRESS";
    if let Some(address) = std::env::var_os(CHILD) {
        let peer = State::open(address.to_str().unwrap().parse().unwrap()).unwrap();
        let guard = peer.lock().unwrap();
        let _lease = guard.reserve(0).unwrap();
        assert_eq!(guard.live().unwrap().0, 1);
        std::process::exit(0);
    }
    let queue = Queue::new();
    let ready = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mach::wire::queue::admission_tests::a_process_exit_releases_its_mutex_and_slot_lease",
        ])
        .env(CHILD, queue.address.to_string())
        .output()
        .unwrap();
    assert!(
        ready.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&ready.stdout),
        String::from_utf8_lossy(&ready.stderr)
    );
    let sequence = queue.state.header().sequence.load(Ordering::Acquire);
    queue.state.wait(sequence, &Deadline::after(0));
    let guard = queue.state.lock().unwrap();
    assert_eq!(guard.snapshot().unwrap(), (0, Some(0), 1));
}
