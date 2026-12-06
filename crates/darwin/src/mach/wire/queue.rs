use std::ffi::c_int;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use super::{Address, Deadline};

pub const DEFAULT_LIMIT: u32 = 5;
pub const MAX_LIMIT: u32 = 1024;
const KERNEL_LIMIT: usize = 65534;
const WORDS: usize = KERNEL_LIMIT.div_ceil(u64::BITS as usize);
// Header v4 adds a receive-owner generation; older mappings must not be
// reinterpreted because their following fields are at different offsets.
const MAGIC: u64 = 0x3451_4d48_4352_5352;
const OWNER: i64 = 0;
const MUTEX: i64 = 1;
const SLOTS: i64 = 8;
const DEATH_RECHECK: Duration = Duration::from_millis(50);

#[repr(C)]
struct Header {
    magic: AtomicU64,
    owner_generation: AtomicU64,
    limit: AtomicU32,
    sequence: AtomicU32,
    next_ticket: AtomicU64,
    occupied: [AtomicU64; WORDS],
    waiting: [AtomicU64; WORDS],
    tickets: [AtomicU64; KERNEL_LIMIT],
    received_sequence: AtomicU32,
    context: AtomicU64,
}

struct State {
    file: File,
    header: NonNull<Header>,
}

// SAFETY: the mapping outlives its users; fields are atomic and changes use an OFD lock.
unsafe impl Send for State {}
// SAFETY: each mutex acquisition opens a distinct file description, including within a process.
unsafe impl Sync for State {}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: the mapping created by map, with its original length.
        unsafe { libc::munmap(self.header.as_ptr().cast(), size_of::<Header>()) };
    }
}

fn path(address: Address) -> io::Result<PathBuf> {
    Ok(server::location::private_runtime_directory("mach")?.join(format!("{address:016x}.queue")))
}

fn reopen(fd: c_int) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    const PREFIX: &[u8] = b"/proc/self/fd/";
    let mut path_buf = [0u8; 32];
    path_buf[..PREFIX.len()].copy_from_slice(PREFIX);
    let mut digits = [0u8; 12];
    let mut n = fd as u32;
    let mut d_len = 0usize;
    loop {
        digits[d_len] = b'0' + (n % 10) as u8;
        d_len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for i in 0..d_len {
        path_buf[PREFIX.len() + i] = digits[d_len - 1 - i];
    }
    path_buf[PREFIX.len() + d_len] = 0;
    loop {
        // SAFETY: `path_buf` is a NUL-terminated stack string.
        let opened =
            unsafe { libc::open(path_buf.as_ptr().cast(), libc::O_RDWR | libc::O_CLOEXEC) };
        if opened >= 0 {
            // SAFETY: `open` just returned a fresh owned descriptor.
            return Ok(unsafe { File::from_raw_fd(opened) });
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

fn range_lock(fd: c_int, offset: i64, kind: libc::c_short, wait: bool) -> io::Result<()> {
    let lock = libc::flock {
        l_type: kind,
        l_whence: libc::SEEK_SET as _,
        l_start: offset,
        l_len: 1,
        l_pid: 0,
    };
    loop {
        // SAFETY: a live descriptor and a fully initialized flock.
        if unsafe {
            libc::fcntl(
                fd,
                if wait {
                    libc::F_OFD_SETLKW
                } else {
                    libc::F_OFD_SETLK
                },
                &lock,
            )
        } == 0
        {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

fn locked(fd: c_int, offset: i64) -> io::Result<bool> {
    let mut lock = libc::flock {
        l_type: libc::F_WRLCK as _,
        l_whence: libc::SEEK_SET as _,
        l_start: offset,
        l_len: 1,
        l_pid: 0,
    };
    // SAFETY: GETLK only writes the initialized flock supplied here.
    if unsafe { libc::fcntl(fd, libc::F_OFD_GETLK, &mut lock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock.l_type != libc::F_UNLCK as _)
}

struct Guard<'a> {
    state: &'a State,
    mutex: File,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let _ = range_lock(self.mutex.as_raw_fd(), MUTEX, libc::F_UNLCK as _, false);
    }
}

impl State {
    fn map(file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        // SAFETY: getuid has no preconditions.
        if meta.uid() != unsafe { libc::getuid() }
            || meta.mode() & 0o077 != 0
            || meta.len() != size_of::<Header>() as u64
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        // SAFETY: the file has the full mapping length and remains owned by State.
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<Header>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            file,
            header: NonNull::new(memory.cast()).expect("mmap returned null"),
        })
    }

    fn open(address: Address) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path(address)?)?;
        let state = Self::map(file)?;
        if state.header().magic.load(Ordering::Acquire) != MAGIC {
            return Err(io::Error::from_raw_os_error(libc::ECONNREFUSED));
        }
        Ok(state)
    }

    fn header(&self) -> &Header {
        // SAFETY: map checks the file length; all fields use shared atomics.
        unsafe { self.header.as_ref() }
    }

    fn lock(&self) -> io::Result<Guard<'_>> {
        // dup would share OFD locks and would not exclude threads in this process.
        let mutex = reopen(self.file.as_raw_fd())?;
        range_lock(mutex.as_raw_fd(), MUTEX, libc::F_WRLCK as _, true)?;
        Ok(Guard { state: self, mutex })
    }

    fn alive(&self) -> io::Result<bool> {
        if self.header().owner_generation.load(Ordering::Acquire) == 0 {
            return Ok(false);
        }
        locked(self.file.as_raw_fd(), OWNER)
    }

    fn wake(&self) {
        let sequence = &self.header().sequence;
        sequence.fetch_add(1, Ordering::Release);
        // SAFETY: this aligned shared atomic stays mapped during the syscall.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                sequence.as_ptr(),
                libc::FUTEX_WAKE,
                c_int::MAX,
            );
        }
    }

    fn wait(&self, sequence: u32, deadline: &Deadline) {
        let duration = deadline
            .remaining()
            .map_or(DEATH_RECHECK, |d| d.min(DEATH_RECHECK));
        let timeout = libc::timespec {
            tv_sec: duration.as_secs() as _,
            tv_nsec: duration.subsec_nanos() as _,
        };
        // OFD release on process death does not increment the futex sequence.
        // SAFETY: the shared atomic and timespec stay live for this bounded wait.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.header().sequence.as_ptr(),
                libc::FUTEX_WAIT,
                sequence,
                &timeout,
            );
        }
    }
}

impl Guard<'_> {
    fn snapshot(&self) -> io::Result<(usize, Option<usize>, usize)> {
        let mut count = 0;
        let mut vacant = None;
        let mut released = 0;
        for word in 0..WORDS {
            let occupied = &self.state.header().occupied[word];
            let waiting = &self.state.header().waiting[word];
            let original = occupied.load(Ordering::Relaxed);
            let original_waiting = waiting.load(Ordering::Relaxed);
            let mut live = original | original_waiting;
            let mut scan = live;
            while scan != 0 {
                let bit = scan.trailing_zeros() as usize;
                let slot = word * u64::BITS as usize + bit;
                if !locked(self.state.file.as_raw_fd(), SLOTS + slot as i64)? {
                    live &= !(1u64 << bit);
                }
                scan &= scan - 1;
            }
            let current = original & live;
            let current_waiting = original_waiting & live;
            if current != original || current_waiting != original_waiting {
                occupied.store(current, Ordering::Relaxed);
                waiting.store(current_waiting, Ordering::Relaxed);
                released += (original & !current).count_ones() as usize;
                self.state.wake();
            }
            count += current.count_ones() as usize;
            if vacant.is_none() && live != u64::MAX {
                let slot = word * u64::BITS as usize + (!live).trailing_zeros() as usize;
                if slot < KERNEL_LIMIT {
                    vacant = Some(slot);
                }
            }
        }
        Ok((count, vacant, released))
    }

    fn live(&self) -> io::Result<(usize, Option<usize>)> {
        let (count, vacant, released) = self.snapshot()?;
        let available =
            (self.state.header().limit.load(Ordering::Relaxed) as usize).saturating_sub(count);
        if self.grant_waiters(available.min(released)) == 0 {
            return Ok((count, vacant));
        }
        let (count, vacant, _) = self.snapshot()?;
        Ok((count, vacant))
    }

    fn grant_waiters(&self, maximum: usize) -> usize {
        let mut granted = 0;
        for _ in 0..maximum {
            let mut oldest = None;
            for (word, waiting) in self.state.header().waiting.iter().enumerate() {
                let mut scan = waiting.load(Ordering::Relaxed);
                while scan != 0 {
                    let bit = scan.trailing_zeros() as usize;
                    let slot = word * u64::BITS as usize + bit;
                    let ticket = self.state.header().tickets[slot].load(Ordering::Relaxed);
                    if oldest.is_none_or(|(_, previous)| ticket < previous) {
                        oldest = Some((slot, ticket));
                    }
                    scan &= scan - 1;
                }
            }
            let Some((slot, _)) = oldest else { break };
            let bit = 1u64 << (slot % u64::BITS as usize);
            let word = slot / u64::BITS as usize;
            self.state.header().waiting[word].fetch_and(!bit, Ordering::Relaxed);
            self.state.header().occupied[word].fetch_or(bit, Ordering::Relaxed);
            granted += 1;
        }
        if granted != 0 {
            self.state.wake();
        }
        granted
    }

    fn reserve(&self, slot: usize) -> io::Result<File> {
        self.lease(slot, false)
    }

    fn lease(&self, slot: usize, waiting: bool) -> io::Result<File> {
        let lease = reopen(self.state.file.as_raw_fd())?;
        range_lock(
            lease.as_raw_fd(),
            SLOTS + slot as i64,
            libc::F_WRLCK as _,
            false,
        )?;
        let header = self.state.header();
        let bits = if waiting {
            &header.waiting
        } else {
            &header.occupied
        };
        if waiting {
            let ticket = header.next_ticket.fetch_add(1, Ordering::Relaxed);
            header.tickets[slot].store(ticket, Ordering::Relaxed);
        }
        bits[slot / u64::BITS as usize]
            .fetch_or(1u64 << (slot % u64::BITS as usize), Ordering::Relaxed);
        Ok(lease)
    }

    fn granted(&self, slot: usize) -> bool {
        self.state.header().occupied[slot / u64::BITS as usize].load(Ordering::Relaxed)
            & (1u64 << (slot % u64::BITS as usize))
            != 0
    }
}

#[path = "queue/admission_tests.rs"]
mod admission_tests;
