use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::collections::VecDeque;
use std::ffi::c_int;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
#[cfg(not(target_os = "linux"))]
use std::os::{fd::AsRawFd, unix::net::UnixDatagram};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[cfg(target_os = "linux")]
mod queue;

/// The rendezvous address of a port's transport.
pub type Address = u64;

/// Linux receives kernel credentials. Other hosts carry only a stated PID;
/// their zero UID/GID placeholders are not credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// A datagram as it crossed, with any rights that travelled with it still as
/// descriptors.
pub struct Datagram {
    pub bytes: Vec<u8>,
    pub fds: Vec<c_int>,
    pub peer: Option<PeerCredentials>,
    pub sequence: u32,
    /// Set only by the local receive right, never by decoding a remote claim.
    pub(super) local_notification: bool,
    // Receiver-owned state for any locally moved rights. Never deserialized.
    local_receive_rights: QueuedReceiveRights,
    local_fileports: LocalFileports,
}

impl Drop for Datagram {
    /// Any right that was received and never claimed is destroyed, which is what
    /// Mach does with the rights in a message a receiver discards.
    fn drop(&mut self) {
        for fd in self.fds.drain(..) {
            // SAFETY: a descriptor this process received and has not handed on.
            unsafe { libc::close(fd) };
        }
    }
}

impl Datagram {
    #[cfg(not(target_os = "linux"))]
    fn try_clone(&self) -> std::io::Result<Self> {
        let mut copy = Self {
            bytes: self.bytes.clone(),
            fds: Vec::new(),
            peer: self.peer,
            sequence: self.sequence,
            local_notification: self.local_notification,
            local_receive_rights: self.local_receive_rights.clone(),
            local_fileports: self.local_fileports.clone(),
        };
        for &fd in &self.fds {
            // SAFETY: F_DUPFD_CLOEXEC creates a new descriptor owned by copy.
            let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if new < 0 {
                return Err(std::io::Error::last_os_error());
            }
            copy.fds.push(new);
        }
        Ok(copy)
    }

    pub(super) fn take_local_receive_state(&mut self, index: usize) -> Option<Arc<InTransit>> {
        let at = self
            .local_receive_rights
            .iter()
            .position(|(fd, _)| *fd == index)?;
        Some(self.local_receive_rights.swap_remove(at).1)
    }

    pub(super) fn take_local_fileport(
        &mut self,
        index: usize,
    ) -> Option<Arc<super::fileport::Fileport>> {
        let at = self
            .local_fileports
            .iter()
            .position(|(fd, _)| *fd == index)?;
        Some(self.local_fileports.swap_remove(at).1)
    }

    /// Take the descriptor at `index`, leaving nothing behind for [`Drop`].
    pub fn take_fd(&mut self, index: usize) -> Option<c_int> {
        let slot = self.fds.get_mut(index)?;
        match *slot {
            -1 => None,
            fd => {
                *slot = -1;
                Some(fd)
            }
        }
    }
}

/// The largest message this transport carries.
///
/// A unix datagram's real limit is the socket buffer, which is tunable and not
/// worth guessing at; this is a ceiling of our own so that an absurd
/// `msgh_size` is refused by name rather than truncated by the kernel. Mach's
/// own inline limit is of the same order.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// A fresh, unused port address.
pub fn fresh_address() -> Address {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        // Never zero: zero is `MACH_PORT_NULL`'s address and a null send right
        // must not be indistinguishable from a real one.
        let id = u64::from_ne_bytes(bytes);
        if id != 0 {
            return id;
        }
    }
    // The kernel declining to answer is not a reason to hand out a colliding
    // name, so fall back to something still unique within this host and boot:
    // the process, the thread, and a counter.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let count = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = crate::process::host_self() as u64;
    (pid << 32) | count
}

/// The abstract socket name for `address`, and its length.
///
/// Abstract names have no permissions and are listed in `/proc/net/unix`, so
/// neither the uid nor the random address keeps another user out; the sender's
/// credentials are checked on every receive instead (see [`admit`]).
#[cfg(target_os = "linux")]
fn sockaddr(address: Address) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    named(address, "")
}

/// The listener a port's send rights hold a claim on, beside the port itself.
#[cfg(target_os = "linux")]
fn senders_sockaddr(address: Address) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    named(address, ".senders")
}

#[cfg(target_os = "linux")]
fn named(address: Address, suffix: &str) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let mut addr: libc::sockaddr_un = unsafe { core::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let uid = unsafe { libc::getuid() };
    let name = format!("rosemary.mach.{uid}.{address:016x}{suffix}");
    // The leading NUL is the abstract namespace; the name is what follows it and
    // is *not* NUL-terminated, so the length has to be exact.
    let bytes = name.as_bytes();
    for (slot, byte) in addr.sun_path[1..].iter_mut().zip(bytes) {
        *slot = *byte as _;
    }
    let len = core::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len();
    Ok((addr, len as libc::socklen_t))
}

/// BSD hosts bind a filesystem socket in Rosemary's private runtime directory.
#[cfg(not(target_os = "linux"))]
fn socket_path(address: Address) -> std::io::Result<std::path::PathBuf> {
    Ok(server::location::private_runtime_directory("mach")?.join(format!("{address:016x}")))
}

#[cfg(not(target_os = "linux"))]
fn senders_path(address: Address) -> std::io::Result<std::path::PathBuf> {
    Ok(
        server::location::private_runtime_directory("mach")?
            .join(format!("{address:016x}.senders")),
    )
}

#[cfg(not(target_os = "linux"))]
fn sockaddr(address: Address) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    at_path(socket_path(address)?)
}

#[cfg(not(target_os = "linux"))]
fn senders_sockaddr(address: Address) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    at_path(senders_path(address)?)
}

#[cfg(not(target_os = "linux"))]
fn at_path(path: std::path::PathBuf) -> std::io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    use std::os::unix::ffi::OsStrExt;
    let mut addr: libc::sockaddr_un = unsafe { core::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        return Err(std::io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    for (slot, byte) in addr.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as _;
    }
    let len = core::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    addr.sun_len = len as u8;
    Ok((addr, len as libc::socklen_t))
}

/// Whether anything still holds the receive right for `address`.
///
/// Asked by the name server, which has to tell a service that is running from
/// one whose process died without unregistering. A datagram `connect` is the
/// cheap way to find out: it fails with `ECONNREFUSED` when nothing is bound
/// and sends nothing when it succeeds, so a live holder never sees it.
#[cfg(target_os = "linux")]
pub fn is_bound(address: Address) -> bool {
    queue::is_bound(address)
}

#[cfg(not(target_os = "linux"))]
pub fn is_bound(address: Address) -> bool {
    let Ok((addr, len)) = sockaddr(address) else {
        return false;
    };
    let Ok(fd) = socket() else { return false };
    // SAFETY: a socket this call just opened, and an address whose length is
    // computed from the name written into it.
    let rc = unsafe { libc::connect(fd, (&raw const addr).cast(), len) };
    // SAFETY: the descriptor opened above, which nothing else holds.
    unsafe { libc::close(fd) };
    rc == 0
}

/// A receive right taken apart to be sent to another process.
pub struct Moved {
    pub fd: c_int,
    pub senders: c_int,
    pub claims: Vec<c_int>,
    pub complete: bool,
    pub queue: Vec<c_int>,
}

/// A persistent wakeup for every thread waiting through an old Mach owner or
/// port-set membership snapshot. This notification is never drained.
pub(crate) struct Cancellation {
    read: c_int,
    write: c_int,
}

impl Cancellation {
    pub(super) fn new() -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: constant eventfd flags; the returned descriptor is owned.
            let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            return Ok(Self {
                read: fd,
                write: fd,
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut pipe = [-1; 2];
            // SAFETY: a two-element output array.
            if unsafe { libc::pipe(pipe.as_mut_ptr()) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in pipe {
                // SAFETY: descriptors just returned by pipe.
                unsafe {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
            Ok(Self {
                read: pipe[0],
                write: pipe[1],
            })
        }
    }

    pub(super) fn signal(&self) {
        let value = 1u64;
        loop {
            // eventfd requires eight bytes; a pipe accepts the same payload.
            // SAFETY: the owned write descriptor and a live scalar.
            let written = unsafe {
                libc::write(
                    self.write,
                    (&raw const value).cast(),
                    core::mem::size_of_val(&value),
                )
            };
            if written >= 0 {
                return;
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                // A full counter/pipe is already persistently readable.
                Some(libc::EAGAIN) => return,
                _ => return,
            }
        }
    }

    pub(crate) fn fd(&self) -> c_int {
        self.read
    }
}

impl Drop for Cancellation {
    fn drop(&mut self) {
        // SAFETY: descriptors owned by this cancellation object.
        unsafe {
            libc::close(self.read);
            if self.write != self.read {
                libc::close(self.write);
            }
        }
    }
}

fn duplicate(fd: c_int) -> std::io::Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC creates an independently owned descriptor.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the successful fcntl result is newly owned.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

impl Moved {
    /// Let go of this process's copies once they have been sent.
    pub fn close(self) {
        // SAFETY: descriptors this value owns and nothing else refers to.
        unsafe {
            libc::close(self.fd);
            if self.senders >= 0 {
                libc::close(self.senders);
            }
            for claim in self.claims.into_iter().chain(self.queue) {
                libc::close(claim);
            }
        }
    }
}

/// Provenance is owned by a local receive right, not by a datagram. A receipt
/// refers to the complete packet (with an unpredictable correlation value).
/// For a genuine notification it attests kernel origin. For a carried receive
/// right it also keeps that right's local receipts alive while it is in flight.
/// For a carried fileport it retains the particular capability through delivery.
/// Receipts are never serialized; a remote recipient cannot adopt one.
pub(super) struct LocalProvenance {
    owner_pid: i32,
    pending: Mutex<HashMap<Vec<u8>, LocalReceipt>>,
    has_receipts: AtomicBool,
    retired: AtomicBool,
}

/// Each entry is identified by the carried receive right's descriptor index.
pub(super) type LocalReceiveRights = Vec<(usize, Arc<ReceiveTransferState>)>;
pub(super) type LocalFileports = Vec<(usize, Arc<super::fileport::Fileport>)>;

/// The pending sender and any local copyout receipt share this transfer.
pub(super) struct ReceiveTransferState {
    pub(super) address: Address,
    pub(super) generation: u64,
    pub(super) provenance: Arc<LocalProvenance>,
    outcome: AtomicU8,
}

const SENT: u8 = 1;
const DISCARDED: u8 = 2;

impl ReceiveTransferState {
    pub(super) fn new(address: Address, generation: u64, provenance: Arc<LocalProvenance>) -> Self {
        Self {
            address,
            generation,
            provenance,
            outcome: AtomicU8::new(0),
        }
    }

    pub(super) fn complete(&self, queued_locally: bool) {
        let flags = if queued_locally {
            SENT
        } else {
            SENT | DISCARDED
        };
        let previous = self.outcome.fetch_or(flags, Ordering::AcqRel);
        if (previous | flags) == SENT | DISCARDED {
            self.provenance.retire();
        }
    }

    // A discarded receipt may precede the sender's rollback or successful
    // enqueue. Retire only once both success and loss of local custody hold.
    fn discard(&self) -> bool {
        self.outcome.fetch_or(DISCARDED, Ordering::AcqRel) == SENT
    }
}
type QueuedReceiveRights = Vec<(usize, Arc<InTransit>)>;

/// The index has no ownership: the exact queued local receipt owns each
/// transit, and the transit owns its carried receive-side provenance. Follow
/// destinations under one lock to prevent cycles between queued receipts.
struct TransitIndex {
    pid: i32,
    rights: Mutex<HashMap<Address, Weak<InTransit>>>,
}

pub(super) struct InTransit {
    index: &'static TransitIndex,
    address: Address,
    destination: Address,
    transfer: Arc<ReceiveTransferState>,
    adopted: AtomicBool,
}

impl InTransit {
    pub(super) fn provenance(&self) -> &Arc<LocalProvenance> {
        &self.transfer.provenance
    }

    pub(super) fn adopt(&self) {
        self.adopted.store(true, Ordering::Release);
        self.unlink();
    }

    fn discard(&self) -> bool {
        self.unlink();
        !self.adopted.load(Ordering::Acquire) && self.transfer.discard()
    }

    fn unlink(&self) {
        if self.index.pid != crate::process::host_self() {
            return;
        }
        let mut rights = self.index.rights.lock().unwrap_or_else(|e| e.into_inner());
        if rights
            .get(&self.address)
            .is_some_and(|right| std::ptr::eq(right.as_ptr(), self))
        {
            rights.remove(&self.address);
        }
    }
}

impl Drop for InTransit {
    fn drop(&mut self) {
        if self.discard() {
            self.transfer.provenance.retire();
        }
    }
}

static TRANSIT_INDEX: AtomicPtr<TransitIndex> = AtomicPtr::new(core::ptr::null_mut());

fn transit_index(create: bool) -> Option<&'static TransitIndex> {
    let pid = crate::process::host_self();
    let mut current = TRANSIT_INDEX.load(Ordering::Acquire);
    loop {
        // SAFETY: published indexes are kept for the life of this process.
        if let Some(index) = unsafe { current.as_ref() }.filter(|index| index.pid == pid) {
            return Some(index);
        }
        if !create {
            return None;
        }
        // A fork can copy a held mutex; publish a fresh PID-owned index without
        // ever locking or mutating the inherited parent's index.
        let new = Box::into_raw(Box::new(TransitIndex {
            pid,
            rights: Mutex::default(),
        }));
        match TRANSIT_INDEX.compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire) {
            // SAFETY: this installed index is never freed.
            Ok(_) => return Some(unsafe { &*new }),
            Err(actual) => {
                // SAFETY: this candidate was not published.
                drop(unsafe { Box::from_raw(new) });
                current = actual;
            }
        }
    }
}

pub(super) fn in_transit_provenance(address: Address) -> Option<Arc<LocalProvenance>> {
    let weak = transit_index(false)?
        .rights
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&address)?
        .clone();
    let transit = weak.upgrade()?;
    transit
        .provenance()
        .is_local()
        .then(|| Arc::clone(transit.provenance()))
}

impl TransitIndex {
    fn queue(
        &'static self,
        destination: Address,
        rights: LocalReceiveRights,
    ) -> Option<QueuedReceiveRights> {
        let queued: QueuedReceiveRights = rights
            .into_iter()
            .map(|(fd, transfer)| {
                (
                    fd,
                    Arc::new(InTransit {
                        index: self,
                        address: transfer.address,
                        destination,
                        transfer,
                        adopted: AtomicBool::new(false),
                    }),
                )
            })
            .collect();

        // Never acquire a receipt's pending mutex under the index lock. A
        // discarded receipt may drop one of these guards and retire its edge.
        let mut index = self.rights.lock().unwrap_or_else(|e| e.into_inner());
        for (_, right) in &queued {
            if !right.provenance().is_local()
                || index
                    .get(&right.address)
                    .is_some_and(|entry| entry.strong_count() != 0)
            {
                return None;
            }
        }
        let mut next = Some(destination);
        // Keep upgraded guards until after the index lock is released; the
        // last Arc's destructor takes that lock.
        let mut ancestors = Vec::new();
        while let Some(address) = next {
            if queued.iter().any(|(_, right)| right.address == address) {
                drop(index);
                return None;
            }
            next = index.get(&address).and_then(Weak::upgrade).map(|right| {
                let destination = right.destination;
                ancestors.push(right);
                destination
            });
        }
        for (_, right) in &queued {
            index.insert(right.address, Arc::downgrade(right));
        }
        drop(index);
        Some(queued)
    }
}

enum LocalReceipt {
    Notification,
    Rights {
        receive: QueuedReceiveRights,
        fileports: LocalFileports,
    },
}

impl Default for LocalProvenance {
    fn default() -> Self {
        Self {
            owner_pid: crate::process::host_self(),
            pending: Mutex::default(),
            has_receipts: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        }
    }
}

const LOCAL_NOTIFICATION_MAGIC: &[u8; 8] = b"RSNOTF01";
const LOCAL_NOTIFICATION_TAIL: usize = 24;

impl LocalProvenance {
    fn belongs_to(&self, host_pid: i32) -> bool {
        self.owner_pid == host_pid
    }

    pub(super) fn is_local(&self) -> bool {
        self.belongs_to(crate::process::host_self()) && !self.retired.load(Ordering::Acquire)
    }

    pub(super) fn send_notification(
        &self,
        destination: Address,
        mut packet: Vec<u8>,
    ) -> std::io::Result<()> {
        let registered = self.register_notification(&mut packet);
        let result = send_with_options(destination, &packet, &[], Some(0), true);
        if registered && result.is_err() {
            self.cancel(&packet);
        }
        result
    }

    fn register_notification(&self, packet: &mut Vec<u8>) -> bool {
        let mut nonce = [0u8; 16];
        // Never use a predictable fallback for a provenance token.
        if getrandom::fill(&mut nonce).is_err() {
            return false;
        }
        packet.extend_from_slice(LOCAL_NOTIFICATION_MAGIC);
        packet.extend_from_slice(&nonce);
        let inserted = self.register(packet, LocalReceipt::Notification);
        if !inserted {
            packet.truncate(packet.len() - LOCAL_NOTIFICATION_TAIL);
        }
        inserted
    }

    fn register(&self, packet: &[u8], receipt: LocalReceipt) -> bool {
        // A fork copies Rust state but not its authority. Check before locking:
        // a vanished thread may have held an inherited mutex.
        if !self.belongs_to(crate::process::host_self()) {
            return false;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if self.retired.load(Ordering::Relaxed) {
            return false;
        }
        match pending.entry(packet.to_vec()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(receipt);
                self.has_receipts.store(true, Ordering::Release);
                true
            }
            std::collections::hash_map::Entry::Occupied(_) => false,
        }
    }

    pub(super) fn register_local_rights(
        &self,
        destination: Address,
        packet: &[u8],
        rights: LocalReceiveRights,
        fileports: LocalFileports,
    ) -> bool {
        if !self.belongs_to(crate::process::host_self()) {
            return false;
        }
        let receive = if rights.is_empty() {
            Vec::new()
        } else {
            let Some(queued) =
                transit_index(true).and_then(|index| index.queue(destination, rights))
            else {
                return false;
            };
            queued
        };
        self.register(packet, LocalReceipt::Rights { receive, fileports })
    }

    pub(super) fn cancel(&self, packet: &[u8]) {
        if self.belongs_to(crate::process::host_self()) {
            let removed = {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                let removed = pending.remove(packet);
                self.has_receipts
                    .store(!pending.is_empty(), Ordering::Release);
                removed
            };
            if let Some(LocalReceipt::Rights {
                receive: rights, ..
            }) = removed
            {
                for (_, right) in rights {
                    if right.discard() {
                        right.provenance().retire();
                    }
                }
            }
        }
    }

    fn receipt(&self, packet: &[u8], retain: bool) -> Option<LocalReceipt> {
        if !self.has_receipts.load(Ordering::Acquire)
            || !self.belongs_to(crate::process::host_self())
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if retain {
            // Readiness and Mach trailer peeks don't copy out any rights.
            matches!(pending.get(packet), Some(LocalReceipt::Notification))
                .then_some(LocalReceipt::Notification)
        } else {
            let receipt = pending.remove(packet);
            self.has_receipts
                .store(!pending.is_empty(), Ordering::Release);
            receipt
        }
    }

    fn retire(&self) {
        let mut carried = Vec::new();
        self.retire_receipts(&mut carried);
        while let Some(provenance) = carried.pop() {
            provenance.retire_receipts(&mut carried);
        }
    }

    fn retire_receipts(&self, carried: &mut Vec<Arc<Self>>) {
        if !self.belongs_to(crate::process::host_self()) {
            return;
        }
        let removed = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            self.retired.store(true, Ordering::Release);
            self.has_receipts.store(false, Ordering::Release);
            std::mem::take(&mut *pending)
        };
        for receipt in removed.into_values() {
            if let LocalReceipt::Rights {
                receive: rights, ..
            } = receipt
            {
                for (_, right) in rights {
                    if right.discard() {
                        carried.push(Arc::clone(right.provenance()));
                    }
                }
            }
        }
    }
}

/// The end of a port that messages arrive at: a receive right.
pub struct Receiver {
    fd: c_int,
    /// The listener send rights to this port hold a claim on, or `-1` when it
    /// could not be made - in which case no-senders is never reported.
    senders: c_int,
    address: Address,
    active: AtomicBool,
    cancellation: Cancellation,
    local_provenance: Arc<LocalProvenance>,
    #[cfg(target_os = "linux")]
    queue: Option<queue::Receiver>,
    #[cfg(not(target_os = "linux"))]
    held: Mutex<VecDeque<Datagram>>,
    #[cfg(not(target_os = "linux"))]
    sequence: std::sync::atomic::AtomicU32,
    #[cfg(not(target_os = "linux"))]
    context: std::sync::atomic::AtomicU64,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let active = self.active.load(Ordering::Acquire);
        // SAFETY: this type's own descriptor. A transfer duplicates it before
        // revoking this owner, so closing the old copy cannot close the new one.
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
        }
        if self.senders >= 0 {
            if active {
                // Before the close, so the registry never polls a reused number.
                for claim in super::senders::untrack(self.address)
                    .map(|taken| taken.claims)
                    .unwrap_or_default()
                {
                    // SAFETY: a claim the registry accepted and handed back.
                    unsafe { libc::close(claim) };
                }
            }
            // SAFETY: this owner's copy of the listener.
            unsafe { libc::close(self.senders) };
        }
        #[cfg(not(target_os = "linux"))]
        if active {
            let paths = [socket_path(self.address), senders_path(self.address)];
            for path in paths.into_iter().flatten() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

impl Receiver {
    /// Bind a new port. The address it answers on is fresh and unused.
    pub fn bind() -> std::io::Result<Self> {
        // Retried because two processes can draw the same address, however
        // unlikely - and the failure mode of not retrying is one run receiving
        // another's messages, which no caller could diagnose.
        for _ in 0..8 {
            if let Some(port) = Self::bind_address(fresh_address())? {
                return Ok(port);
            }
        }
        Err(std::io::Error::other("no free Mach port address"))
    }

    /// Bind a port at `address`, which only this process may own: one left
    /// behind by a process that is gone is replaced.
    pub fn bind_at(address: Address) -> std::io::Result<Self> {
        if let Some(port) = Self::bind_address(address)? {
            return Ok(port);
        }
        #[cfg(not(target_os = "linux"))]
        {
            for path in [socket_path(address), senders_path(address)]
                .into_iter()
                .flatten()
            {
                let _ = std::fs::remove_file(path);
            }
            if let Some(port) = Self::bind_address(address)? {
                return Ok(port);
            }
        }
        Err(std::io::Error::from_raw_os_error(libc::EADDRINUSE))
    }

    /// `None` when `address` is taken.
    fn bind_address(address: Address) -> std::io::Result<Option<Self>> {
        let (addr, len) = sockaddr(address)?;
        let fd = socket()?;
        #[cfg(target_os = "linux")]
        if let Err(error) = pass_credentials(fd) {
            // SAFETY: the descriptor opened above, which nothing else holds.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        // SAFETY: a socket this call just opened, and an address whose
        // length is computed from the name written into it.
        let rc = unsafe { libc::bind(fd, (&raw const addr).cast(), len) };
        if rc == 0 {
            #[cfg(target_os = "linux")]
            let queue = match queue::Receiver::bind(address) {
                Ok(queue) => queue,
                Err(error) => {
                    // SAFETY: the notification socket has not been shared.
                    unsafe { libc::close(fd) };
                    return Err(error);
                }
            };
            let senders = listen_for_senders(address);
            let cancellation = match Cancellation::new() {
                Ok(cancellation) => cancellation,
                Err(error) => {
                    // The queue owns its descriptors and removes its path.
                    #[cfg(target_os = "linux")]
                    drop(queue);
                    // SAFETY: neither socket has been shared or registered.
                    unsafe {
                        libc::close(fd);
                        if senders >= 0 {
                            libc::close(senders);
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    for path in [socket_path(address), senders_path(address)]
                        .into_iter()
                        .flatten()
                    {
                        let _ = std::fs::remove_file(path);
                    }
                    return Err(error);
                }
            };
            if senders >= 0 {
                super::senders::track(address, senders, true, Vec::new());
            }
            return Ok(Some(Receiver {
                fd,
                senders,
                address,
                active: AtomicBool::new(true),
                cancellation,
                local_provenance: Arc::default(),
                #[cfg(target_os = "linux")]
                queue: Some(queue),
                #[cfg(not(target_os = "linux"))]
                held: Mutex::default(),
                #[cfg(not(target_os = "linux"))]
                sequence: std::sync::atomic::AtomicU32::new(0),
                #[cfg(not(target_os = "linux"))]
                context: std::sync::atomic::AtomicU64::new(0),
            }));
        }
        let taken = std::io::Error::last_os_error();
        // SAFETY: the descriptor opened above, which nothing else holds.
        unsafe { libc::close(fd) };
        match taken.raw_os_error() == Some(libc::EADDRINUSE) {
            true => Ok(None),
            false => Err(taken),
        }
    }

    /// Adopt a receive right that arrived in a message: the descriptor is the
    /// same socket the sender had bound, so this end answers on the same
    /// address.
    ///
    /// `senders` is the listener that travelled with it, or `-1`, and `claims`
    /// the claims its old owner had accepted - the senders it already has.
    /// `complete` is false when some of those could not be carried.
    ///
    /// # Safety
    ///
    /// `fd` is an owned descriptor for the socket bound to `address`, and
    /// `senders` and `claims` are owned descriptors for its listener (or `-1`)
    /// and the claims on it.
    pub(super) unsafe fn adopt(
        fd: c_int,
        senders: c_int,
        claims: Vec<c_int>,
        complete: bool,
        address: Address,
        queue_parts: Vec<c_int>,
        local_provenance: Option<Arc<LocalProvenance>>,
    ) -> std::io::Result<Self> {
        // SAFETY: ownership of each transport descriptor transfers to restore.
        let receiver = unsafe {
            Self::restore(
                fd,
                senders,
                claims,
                complete,
                address,
                queue_parts,
                local_provenance,
            )
        }?;
        receiver.reset_receive_state();
        Ok(receiver)
    }

    /// Reconstruct an incoming transport and its receive-side state.
    ///
    /// # Safety
    /// The caller owns all the descriptors as in `adopt`.
    unsafe fn restore(
        fd: c_int,
        senders: c_int,
        claims: Vec<c_int>,
        complete: bool,
        address: Address,
        queue_parts: Vec<c_int>,
        local_provenance: Option<Arc<LocalProvenance>>,
    ) -> std::io::Result<Self> {
        let cancellation = match Cancellation::new() {
            Ok(cancellation) => cancellation,
            Err(error) => {
                // SAFETY: adoption owns every descriptor it was handed.
                for descriptor in [fd, senders].into_iter().chain(claims).chain(queue_parts) {
                    if descriptor >= 0 {
                        unsafe { libc::close(descriptor) };
                    }
                }
                return Err(error);
            }
        };
        #[cfg(target_os = "linux")]
        let queue = match unsafe { queue::Receiver::adopt(address, queue_parts.clone()) } {
            Ok(queue) => queue,
            Err(error) => {
                // SAFETY: these transferred descriptors have not been adopted.
                for descriptor in [fd, senders].into_iter().chain(claims).chain(queue_parts) {
                    if descriptor >= 0 {
                        unsafe { libc::close(descriptor) };
                    }
                }
                return Err(error);
            }
        };
        #[cfg(not(target_os = "linux"))]
        let (held, sequence, context) = match unpack_portable_queue(&queue_parts) {
            Ok(parts) => parts,
            Err(error) => {
                // SAFETY: none of the incoming descriptors were handed on.
                for descriptor in [fd, senders].into_iter().chain(claims).chain(queue_parts) {
                    if descriptor >= 0 {
                        unsafe { libc::close(descriptor) };
                    }
                }
                return Err(error);
            }
        };
        if senders >= 0 {
            super::senders::track(address, senders, complete, claims);
        } else {
            for claim in claims {
                // SAFETY: descriptors handed over to this call.
                unsafe { libc::close(claim) };
            }
        }
        Ok(Receiver {
            fd,
            senders,
            address,
            active: AtomicBool::new(true),
            cancellation,
            local_provenance: local_provenance
                .filter(|state| state.belongs_to(crate::process::host_self()))
                .unwrap_or_default(),
            #[cfg(target_os = "linux")]
            queue: Some(queue),
            #[cfg(not(target_os = "linux"))]
            held: Mutex::new(held),
            #[cfg(not(target_os = "linux"))]
            sequence: std::sync::atomic::AtomicU32::new(sequence),
            #[cfg(not(target_os = "linux"))]
            context: std::sync::atomic::AtomicU64::new(context),
        })
    }

    pub(super) fn local_provenance(&self) -> Option<Arc<LocalProvenance>> {
        (self.active.load(Ordering::Acquire) && self.local_provenance.is_local())
            .then(|| self.transfer_provenance())
    }

    pub(super) fn transfer_provenance(&self) -> Arc<LocalProvenance> {
        Arc::clone(&self.local_provenance)
    }

    fn attest_local_receipt(&self, packet: &mut Datagram, retain: bool) {
        if !self.local_provenance.has_receipts.load(Ordering::Acquire) {
            return;
        }
        // Linux also authenticates the originating process. Portable datagrams
        // have only a stated PID; the exact local receipt is the proof.
        #[cfg(target_os = "linux")]
        if !packet
            .peer
            .is_some_and(|peer| peer.pid == crate::process::host_self())
        {
            return;
        }
        match self.local_provenance.receipt(&packet.bytes, retain) {
            Some(LocalReceipt::Notification) => packet.local_notification = true,
            Some(LocalReceipt::Rights { receive, fileports }) => {
                packet.local_receive_rights = receive;
                packet.local_fileports = fileports;
            }
            None => {}
        }
    }

    pub fn address(&self) -> Address {
        self.address
    }

    pub fn fd(&self) -> c_int {
        self.fd
    }

    pub fn cancellation_fd(&self) -> c_int {
        self.cancellation.read
    }

    /// Reassign this transport to a new receive owner while revoking every
    /// outstanding waiter through the old owner.
    pub fn transfer(&self) -> std::io::Result<Self> {
        if !self.active.load(Ordering::Acquire) {
            return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
        }

        let fd = duplicate(self.fd)?;
        let senders = (self.senders >= 0)
            .then(|| duplicate(self.senders))
            .transpose()?;
        let cancellation = Cancellation::new()?;

        #[cfg(target_os = "linux")]
        let queue = self
            .queue
            .as_ref()
            .expect("live receive queue")
            .transfer()?;

        #[cfg(not(target_os = "linux"))]
        let (held, sequence, context) = {
            let mut old = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if !self.active.load(Ordering::Acquire) {
                return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
            }
            self.active.store(false, Ordering::Release);
            (
                Mutex::new(std::mem::take(&mut *old)),
                self.sequence.load(Ordering::Acquire),
                self.context.load(Ordering::Acquire),
            )
        };

        let taken = (self.senders >= 0)
            .then(|| super::senders::untrack(self.address))
            .flatten();
        #[cfg(target_os = "linux")]
        self.active.store(false, Ordering::Release);
        self.cancellation.signal();

        let senders_fd = senders.map_or(-1, IntoRawFd::into_raw_fd);
        if senders_fd >= 0 {
            super::senders::track(
                self.address,
                senders_fd,
                taken.as_ref().is_some_and(|taken| taken.complete),
                taken.map(|taken| taken.claims).unwrap_or_default(),
            );
        }

        Ok(Self {
            fd: fd.into_raw_fd(),
            senders: senders_fd,
            address: self.address,
            active: AtomicBool::new(true),
            cancellation,
            local_provenance: Arc::clone(&self.local_provenance),
            #[cfg(target_os = "linux")]
            queue: Some(queue),
            #[cfg(not(target_os = "linux"))]
            held,
            #[cfg(not(target_os = "linux"))]
            sequence: std::sync::atomic::AtomicU32::new(sequence),
            #[cfg(not(target_os = "linux"))]
            context: std::sync::atomic::AtomicU64::new(context),
        })
    }

    pub fn reset_receive_state(&self) {
        #[cfg(target_os = "linux")]
        if let Some(queue) = &self.queue {
            queue.reset_receive_state();
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.sequence.store(0, Ordering::Release);
            self.context.store(0, Ordering::Release);
        }
    }

    /// Destroy the receive right while consumers may still hold Arc references.
    pub fn revoke(&self) {
        if !self.active.swap(false, Ordering::AcqRel) {
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(queue) = &self.queue {
            queue.revoke();
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
            // SAFETY: the receive socket is kept alive by this receiver.
            unsafe { libc::shutdown(self.fd, libc::SHUT_RDWR) };
            for path in [socket_path(self.address), senders_path(self.address)]
                .into_iter()
                .flatten()
            {
                let _ = std::fs::remove_file(path);
            }
        }
        self.local_provenance.retire();
        if self.senders >= 0 {
            if let Some(taken) = super::senders::untrack(self.address) {
                for claim in taken.claims {
                    // SAFETY: untrack gave ownership of each of these descriptors to us.
                    unsafe { libc::close(claim) };
                }
            }
            // SAFETY: the listener is kept alive by this receiver.
            unsafe { libc::shutdown(self.senders, libc::SHUT_RDWR) };
        }
        self.cancellation.signal();
    }

    pub fn context(&self) -> u64 {
        #[cfg(target_os = "linux")]
        return self.queue.as_ref().expect("live receive queue").context();
        #[cfg(not(target_os = "linux"))]
        self.context.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn set_context(&self, context: u64) {
        #[cfg(target_os = "linux")]
        self.queue
            .as_ref()
            .expect("live receive queue")
            .set_context(context);
        #[cfg(not(target_os = "linux"))]
        self.context
            .store(context, std::sync::atomic::Ordering::Release);
    }

    /// Release the transport to the caller after packaging any peeked prefix.
    pub fn take_parts(&mut self) -> std::io::Result<Moved> {
        self.detach_parts(false)
    }

    /// Prepare a local message move without discarding the rollback state.
    pub(super) fn take_parts_for_rollback(&mut self) -> std::io::Result<Moved> {
        self.detach_parts(true)
    }

    fn detach_parts(&mut self, retain_rollback: bool) -> std::io::Result<Moved> {
        debug_assert!(self.active.load(Ordering::Acquire));
        #[cfg(target_os = "linux")]
        let queue = self
            .queue
            .as_mut()
            .expect("live receive queue")
            .take_parts(retain_rollback)?;
        #[cfg(not(target_os = "linux"))]
        let queue = self.pack_portable_queue(retain_rollback)?;
        let taken = match self.senders >= 0 {
            true => super::senders::untrack(self.address),
            false => None,
        };
        self.active.store(false, Ordering::Release);
        Ok(Moved {
            fd: std::mem::replace(&mut self.fd, -1),
            senders: std::mem::replace(&mut self.senders, -1),
            complete: taken.as_ref().is_some_and(|t| t.complete),
            claims: taken.map(|t| t.claims).unwrap_or_default(),
            queue,
        })
    }

    /// Restore a locally prepared move using its original private receiver.
    /// No cancellation, queue state or received descriptor needs recreating.
    pub(super) fn restore_local_parts(mut self, moved: Moved) -> Self {
        debug_assert!(!self.active.load(Ordering::Acquire));
        debug_assert_eq!(self.fd, -1);
        debug_assert_eq!(self.senders, -1);
        let Moved {
            fd,
            senders,
            claims,
            complete,
            queue,
        } = moved;
        #[cfg(target_os = "linux")]
        self.queue
            .as_mut()
            .expect("prepared receive queue")
            .restore_local_parts(queue);
        #[cfg(not(target_os = "linux"))]
        for descriptor in queue {
            // SAFETY: the original held prefix is still ours; only its
            // temporary unsent package needs to be released.
            unsafe { libc::close(descriptor) };
        }
        self.fd = fd;
        self.senders = senders;
        if senders >= 0 {
            super::senders::track(self.address, senders, complete, claims);
        } else {
            for claim in claims {
                // SAFETY: claims detached from the original receiver.
                unsafe { libc::close(claim) };
            }
        }
        self.active.store(true, Ordering::Release);
        self
    }

    #[cfg(not(target_os = "linux"))]
    fn pack_portable_queue(&mut self, retain_rollback: bool) -> std::io::Result<Vec<c_int>> {
        let held = self.held.get_mut().unwrap_or_else(|e| e.into_inner());
        let sequence = *self.sequence.get_mut();
        let context = *self.context.get_mut();
        if held.is_empty() && sequence == 0 && context == 0 {
            return Ok(Vec::new());
        }
        let (package, sender) = UnixDatagram::pair()?;
        let mut metadata = [0u8; 12];
        metadata[..4].copy_from_slice(&sequence.to_le_bytes());
        metadata[4..].copy_from_slice(&context.to_le_bytes());
        send_packet(sender.as_raw_fd(), None, &metadata, &[])?;
        for packet in &*held {
            let mut stored = Vec::with_capacity(STATED_PID + packet.bytes.len());
            stored.extend_from_slice(&packet.peer.map_or(0, |peer| peer.pid).to_ne_bytes());
            stored.extend_from_slice(&packet.bytes);
            send_packet(sender.as_raw_fd(), None, &stored, &packet.fds)?;
        }
        if !retain_rollback {
            held.clear();
        }
        Ok(vec![package.into_raw_fd()])
    }

    pub fn queue_limit(&self) -> std::io::Result<u32> {
        #[cfg(target_os = "linux")]
        return Ok(self.queue.as_ref().expect("live receive queue").limit());
        #[cfg(not(target_os = "linux"))]
        Err(std::io::Error::from_raw_os_error(libc::ENOTSUP))
    }

    pub fn set_queue_limit(&self, limit: u32) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        return self
            .queue
            .as_ref()
            .expect("live receive queue")
            .set_limit(limit);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = limit;
            Err(std::io::Error::from_raw_os_error(libc::ENOTSUP))
        }
    }

    /// Make room for subsequent arrival notifications without changing readiness.
    pub fn prepare_poll(&self) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        return self
            .queue
            .as_ref()
            .expect("live receive queue")
            .prepare_poll(self.fd);
        #[cfg(not(target_os = "linux"))]
        Ok(())
    }

    /// Whether a message is waiting, without removing it from the queue.
    pub fn ready(&self) -> bool {
        self.receive_filtered(0, &|_| true)
            .is_ok_and(|message| message.is_some())
    }

    pub fn receive(&self, timeout_ms: i32) -> std::io::Result<Option<Datagram>> {
        self.receive_filtered(timeout_ms, &|_| false)
    }

    /// Inspect an absolute receive sequence, counting zero as the head.
    pub fn peek(&self, sequence: u32) -> std::io::Result<Option<Datagram>> {
        #[cfg(target_os = "linux")]
        return self.queue.as_ref().expect("live receive queue").peek(
            self.fd,
            sequence,
            &|packet| self.attest_local_receipt(packet, true),
        );
        #[cfg(not(target_os = "linux"))]
        {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if !self.active.load(Ordering::Acquire) {
                return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
            }
            let first = self.sequence.load(Ordering::Relaxed);
            let sequence = if sequence == 0 { first } else { sequence };
            let Some(offset) = sequence.checked_sub(first).map(|offset| offset as usize) else {
                return Ok(None);
            };
            while held.len() <= offset {
                let Some(packet) = receive_from_with_flags(self.fd, libc::MSG_DONTWAIT)? else {
                    return Ok(None);
                };
                held.push_back(packet);
            }
            held[offset].try_clone().map(|mut packet| {
                packet.sequence = sequence;
                self.attest_local_receipt(&mut packet, true);
                Some(packet)
            })
        }
    }

    /// A retained packet stays in the kernel, including its carried rights.
    pub fn receive_filtered(
        &self,
        timeout_ms: i32,
        retain: &impl Fn(&[u8]) -> bool,
    ) -> std::io::Result<Option<Datagram>> {
        if !self.active.load(Ordering::Acquire) {
            return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
        }
        #[cfg(target_os = "linux")]
        return self.queue.as_ref().expect("live receive queue").receive(
            self.fd,
            self.cancellation.read,
            timeout_ms,
            retain,
            &|packet, retained| self.attest_local_receipt(packet, retained),
        );
        #[cfg(not(target_os = "linux"))]
        {
            let deadline = Deadline::after(timeout_ms);
            loop {
                if !self.active.load(Ordering::Acquire) {
                    return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
                }
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                if held.is_empty() {
                    drop(held);
                    match poll_any(&[self.fd, self.cancellation.read], deadline.remaining_ms()) {
                        Some(1) => {
                            return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
                        }
                        Some(0) => {}
                        Some(_) => unreachable!(),
                        None => return Ok(None),
                    }
                    held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                    if !self.active.load(Ordering::Acquire) {
                        return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
                    }
                    if held.is_empty()
                        && let Some(packet) = receive_from_with_flags(self.fd, libc::MSG_DONTWAIT)?
                    {
                        held.push_back(packet);
                    }
                }
                let Some(message) = held.front() else {
                    if deadline.remaining_ms() == 0 {
                        return Ok(None);
                    }
                    continue;
                };
                if retain(&message.bytes) {
                    return message.try_clone().map(|mut message| {
                        message.sequence = self.sequence.load(std::sync::atomic::Ordering::Relaxed);
                        self.attest_local_receipt(&mut message, true);
                        Some(message)
                    });
                }
                return Ok(held.pop_front().map(|mut message| {
                    message.sequence = self
                        .sequence
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.attest_local_receipt(&mut message, false);
                    message
                }));
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn unpack_portable_queue(parts: &[c_int]) -> std::io::Result<(VecDeque<Datagram>, u32, u64)> {
    let mut held = VecDeque::new();
    let invalid = || std::io::Error::from_raw_os_error(libc::EINVAL);
    let [package] = parts else {
        return if parts.is_empty() {
            Ok((held, 0, 0))
        } else {
            Err(invalid())
        };
    };
    let metadata = receive_from_with_flags(*package, libc::MSG_DONTWAIT)?.ok_or_else(invalid)?;
    if metadata.bytes.len() != 12 || !metadata.fds.is_empty() {
        return Err(invalid());
    }
    let sequence = u32::from_le_bytes(metadata.bytes[..4].try_into().unwrap());
    let context = u64::from_le_bytes(metadata.bytes[4..].try_into().unwrap());
    loop {
        let mut packet = match receive_from_with_flags(*package, libc::MSG_DONTWAIT) {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // XNU reports the packer's socket close after draining the queued datagrams.
            #[cfg(target_os = "macos")]
            Err(error) if error.raw_os_error() == Some(libc::ECONNRESET) => break,
            Err(error) => return Err(error),
        };
        let pid = packet.bytes.get(..STATED_PID).ok_or_else(invalid)?;
        let pid = i32::from_ne_bytes(pid.try_into().expect("PID width"));
        packet.bytes.drain(..STATED_PID);
        packet.peer = (pid != 0).then_some(PeerCredentials {
            pid,
            uid: 0,
            gid: 0,
        });
        held.push_back(packet);
    }
    // SAFETY: the caller passed ownership and all records are now unpacked.
    unsafe { libc::close(*package) };
    Ok((held, sequence, context))
}

pub fn receive_owner_changed(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ESTALE)
}

/// Have the kernel attach the sender's credentials to every datagram `fd`
/// receives. Set before `bind`, so nothing can arrive without them; the option
/// belongs to the socket and so travels with a moved receive right.
#[cfg(target_os = "linux")]
fn pass_credentials(fd: c_int) -> std::io::Result<()> {
    let on: c_int = 1;
    // SAFETY: an `int` option read from a live local of that size.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            (&raw const on).cast(),
            core::mem::size_of::<c_int>() as libc::socklen_t,
        )
    };
    match rc {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Whether a peer with `uid` may reach this process's ports. Only the same
/// user: on Linux the names are visible to, and reachable by, everyone.
#[cfg(target_os = "linux")]
pub(super) fn same_user(uid: libc::uid_t) -> bool {
    // SAFETY: `getuid` cannot fail.
    uid == unsafe { libc::getuid() }
}

/// When a wait of `timeout_ms` that may be resumed has to end.
pub struct Deadline(Option<std::time::Instant>);

impl Deadline {
    /// `timeout_ms` of `-1` never ends.
    pub fn after(timeout_ms: i32) -> Self {
        let duration =
            std::time::Duration::from_millis(u64::try_from(timeout_ms).ok().unwrap_or(0));
        Deadline((timeout_ms >= 0).then(|| std::time::Instant::now() + duration))
    }

    pub fn from_timeout(timeout: Option<u32>) -> Self {
        Self(
            timeout
                .map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms as u64)),
        )
    }

    pub fn remaining(&self) -> Option<std::time::Duration> {
        self.0
            .map(|at| at.saturating_duration_since(std::time::Instant::now()))
    }

    /// What is left, rounded up so poll does not expire a deadline early.
    pub fn remaining_ms(&self) -> i32 {
        self.remaining().map_or(-1, |duration| {
            duration
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32
        })
    }
}

/// Bind and listen on the sender-tracking socket for `address`, or `-1`.
fn listen_for_senders(address: Address) -> c_int {
    let Ok((addr, len)) = senders_sockaddr(address) else {
        return -1;
    };
    let Ok(fd) = stream_socket() else { return -1 };
    // SAFETY: a socket opened above, and an address whose length is computed
    // from the name written into it.
    let bound = unsafe { libc::bind(fd, (&raw const addr).cast(), len) } == 0
        && unsafe { libc::listen(fd, 1024) } == 0;
    if !bound {
        // SAFETY: the descriptor opened above, which nothing else holds.
        unsafe { libc::close(fd) };
        return -1;
    }
    fd
}

/// Take a claim on the port at `address`: it counts as a sender for as long as
/// the descriptor stays open, in this process or - once sent - another.
///
/// `None` when the port is gone or does not track senders, which is also when
/// there is nothing for the claim to keep alive.
pub fn claim(address: Address) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let (addr, len) = senders_sockaddr(address).ok()?;
    let fd = stream_socket().ok()?;
    // SAFETY: a socket opened above. Non-blocking, so that a full backlog is a
    // refusal here rather than a wait on a port that is not accepting.
    let rc = unsafe { libc::connect(fd, (&raw const addr).cast(), len) };
    if rc < 0 {
        // SAFETY: the descriptor opened above, which nothing else holds.
        unsafe { libc::close(fd) };
        return None;
    }
    // SAFETY: an open descriptor this call owns.
    Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// A non-blocking, close-on-exec stream socket.
fn stream_socket() -> std::io::Result<c_int> {
    #[cfg(not(target_os = "macos"))]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    #[cfg(target_os = "macos")]
    let kind = libc::SOCK_STREAM;
    // SAFETY: a plain socket call with constant arguments.
    let fd = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    // SAFETY: the descriptor opened above.
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    Ok(fd)
}

/// A socket suitable for a port: datagrams, close-on-exec.
///
/// `SOCK_CLOEXEC` because a port must not leak into a process that was never
/// given the right - a `posix_spawn` of an unrelated program would otherwise
/// inherit every port this process holds.
fn socket() -> std::io::Result<c_int> {
    // SAFETY: a plain socket call with constant arguments.
    #[cfg(not(target_os = "macos"))]
    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
    #[cfg(target_os = "macos")]
    let kind = libc::SOCK_DGRAM;
    let fd = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    #[cfg(target_os = "macos")]
    if fd >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    match fd < 0 {
        true => Err(std::io::Error::last_os_error()),
        false => Ok(fd),
    }
}

fn read_pollfd(fd: c_int) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Wait for `fd` to have a datagram. `timeout_ms` of `-1` waits forever.
fn poll_one(fd: c_int, timeout_ms: i32) -> bool {
    poll_readable(&mut [read_pollfd(fd)], timeout_ms).is_some()
}

/// Wait for any of `fds` and answer with the index of the first that is ready.
///
/// This is what a port *set* receives on: Mach's set has no queue of its own.
pub fn poll_any(fds: &[c_int], timeout_ms: i32) -> Option<usize> {
    let mut entries: Vec<_> = fds.iter().copied().map(read_pollfd).collect();
    poll_readable(&mut entries, timeout_ms)
}

fn poll_readable(entries: &mut [libc::pollfd], timeout_ms: i32) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let deadline = Deadline::after(timeout_ms);
    loop {
        // SAFETY: the live entries and count match.
        let rc = unsafe {
            libc::poll(
                entries.as_mut_ptr(),
                entries.len() as libc::nfds_t,
                deadline.remaining_ms(),
            )
        };
        match rc {
            1.. => {
                return entries
                    .iter()
                    .position(|entry| entry.revents & libc::POLLIN != 0);
            }
            0 => return None,
            _ if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                && deadline.remaining_ms() != 0 =>
            {
                continue;
            }
            _ => return None,
        }
    }
}

/// The largest number of rights one message can carry.
///
/// Mach has no such limit; `SCM_RIGHTS` does. Every right but a send-once one
/// travels with at least one descriptor, so no message carries more rights than
/// descriptors, and a fixed bound keeps the receive path from allocating on a
/// count the sender chose.
pub const MAX_RIGHTS: usize = MAX_FDS;

/// The most descriptors one message can carry, just under the kernel's limit of
/// 253 for one `SCM_RIGHTS`. A receive right is the port, its listener and the
/// claims on it; a send right is one claim.
pub const MAX_FDS: usize = 252;

fn control_len() -> usize {
    // SAFETY: `CMSG_SPACE` is arithmetic on its argument.
    unsafe { libc::CMSG_SPACE(((MAX_FDS + 1) * core::mem::size_of::<c_int>()) as u32) as usize }
}

/// Room for the rights and, on Linux, the sender's `SCM_CREDENTIALS`.
fn receive_control_len() -> usize {
    #[cfg(target_os = "linux")]
    // SAFETY: `CMSG_SPACE` is arithmetic on its argument.
    let credentials =
        unsafe { libc::CMSG_SPACE(core::mem::size_of::<libc::ucred>() as u32) as usize };
    #[cfg(not(target_os = "linux"))]
    let credentials = 0;
    control_len() + credentials
}

/// Bytes in front of every datagram for the sender's own host pid, on hosts
/// whose kernel attaches no credentials to a Unix datagram.
///
/// FIXME (ACCURACY): the pid is the sender's word rather than the kernel's,
/// so a trailer's audit token is only as true as the process that sent it.
#[cfg(target_os = "linux")]
const STATED_PID: usize = 0;
#[cfg(not(target_os = "linux"))]
const STATED_PID: usize = core::mem::size_of::<i32>();

fn stated_pid() -> [u8; STATED_PID] {
    #[cfg(target_os = "linux")]
    return [];
    #[cfg(not(target_os = "linux"))]
    // SAFETY: no arguments.
    unsafe { libc::getpid() }.to_ne_bytes()
}

/// Send `bytes` to `destination`, moving `fds` with it.
///
/// The descriptors are *not* closed here: a caller that moved a right closes its
/// own copy once the send has succeeded, and one that failed still holds the
/// right it was asked to move.
pub fn send(destination: Address, bytes: &[u8], fds: &[c_int]) -> std::io::Result<()> {
    send_with_options(destination, bytes, fds, None, false)
}

pub fn send_with_options(
    destination: Address,
    bytes: &[u8],
    fds: &[c_int],
    timeout: Option<u32>,
    bypass: bool,
) -> std::io::Result<()> {
    if fds.len() > MAX_FDS {
        return Err(std::io::Error::from_raw_os_error(libc::EMSGSIZE));
    }
    #[cfg(target_os = "linux")]
    return queue::send(destination, bytes, fds, timeout, bypass);
    #[cfg(not(target_os = "linux"))]
    {
        use std::{os::fd::AsRawFd, time::Duration};
        let destination = sockaddr(destination)?;
        // SAFETY: socket returned a new descriptor for this send.
        let sender = unsafe { OwnedFd::from_raw_fd(socket()?) };
        let deadline = Deadline::from_timeout(timeout);
        loop {
            match send_packet(sender.as_raw_fd(), Some(destination), bytes, fds) {
                Err(error)
                    if matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::ENOBUFS)) =>
                {
                    if deadline.remaining_ms() == 0 {
                        return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
                    }
                    if bypass {
                        return Err(error);
                    }
                    // A host datagram socket relies on byte capacity. Retry the
                    // first whole packet that fits without delaying other ports.
                    let retry = Duration::from_millis(1);
                    std::thread::sleep(deadline.remaining().map_or(retry, |left| left.min(retry)));
                }
                result => return result,
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn signal(address: Address) -> std::io::Result<()> {
    let destination = sockaddr(address)?;
    let sender = socket()?;
    let result = send_packet(sender, Some(destination), &[1], &[]);
    // SAFETY: this notification socket is not shared.
    unsafe { libc::close(sender) };
    match result {
        Err(error) if error.raw_os_error() == Some(libc::EAGAIN) => Ok(()),
        result => result,
    }
}

fn send_packet(
    sender: c_int,
    destination: Option<(libc::sockaddr_un, libc::socklen_t)>,
    bytes: &[u8],
    fds: &[c_int],
) -> std::io::Result<()> {
    let stated = stated_pid();
    let mut iov = [
        libc::iovec {
            iov_base: stated.as_ptr() as *mut _,
            iov_len: stated.len(),
        },
        libc::iovec {
            iov_base: bytes.as_ptr() as *mut _,
            iov_len: bytes.len(),
        },
    ];
    let mut control = vec![0u8; control_len()];
    // SAFETY: `msghdr` is a plain C structure; zeroing it is what the header's
    // own examples do before filling in the fields used below.
    let mut msg: libc::msghdr = unsafe { core::mem::zeroed() };
    if let Some((ref addr, len)) = destination {
        msg.msg_name = (addr as *const libc::sockaddr_un).cast_mut().cast();
        msg.msg_namelen = len;
    }
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = iov.len() as _;

    if !fds.is_empty() {
        let payload = fds.len() * core::mem::size_of::<c_int>();
        // SAFETY: `control` is `control_len()` bytes, which is `CMSG_SPACE` for
        // the largest payload allowed, and `fds.len()` is within that.
        unsafe {
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(payload as u32) as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload as u32) as _;
            core::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                payload,
            );
        }
    }

    loop {
        // SAFETY: `msg` describes `bytes` and the control block above, both
        // still live.
        let sent = unsafe { libc::sendmsg(sender, &msg, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
        if sent >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            // Not this datagram's: XNU connects the shared socket to each
            // destination for the length of a send, and one closing meanwhile
            // leaves its reset pending for whichever send comes next.
            Some(libc::ECONNRESET) => continue,
            _ => return Err(error),
        }
    }
}

/// Take one datagram from `fd`, with any descriptors that came with it.
///
/// `None` when nothing was waiting or the datagram was refused by [`admit`].
fn receive_from_with_flags(fd: c_int, extra_flags: c_int) -> std::io::Result<Option<Datagram>> {
    let mut bytes = vec![0u8; STATED_PID + MAX_MESSAGE + 512];
    let mut control = vec![0u8; receive_control_len()];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: as in [`send`].
    let mut msg: libc::msghdr = unsafe { core::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = control.len() as _;

    let received = loop {
        // SAFETY: `msg` describes `bytes` and `control`, both live and of the
        // lengths recorded in it.
        #[cfg(not(target_os = "macos"))]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(target_os = "macos")]
        let flags = 0;
        let rc = unsafe { libc::recvmsg(fd, &mut msg, flags | extra_flags) };
        if rc >= 0 {
            break rc as usize;
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return Ok(None),
            _ => return Err(error),
        }
    };

    // SAFETY: `msg` was just filled in by `recvmsg`.
    let Some((fds, peer)) = (unsafe { admit(&msg) }) else {
        return Ok(None);
    };
    // No message is ever empty, so this is a socket shut for reading - which
    // `poll` reports ready forever.
    if received == 0 && fds.is_empty() && at_end(fd) {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }

    #[cfg(target_os = "macos")]
    for &fd in &fds {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            let error = std::io::Error::last_os_error();
            for fd in fds {
                unsafe { libc::close(fd) };
            }
            return Err(error);
        }
    }
    if msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 {
        for fd in fds {
            unsafe { libc::close(fd) };
        }
        return Err(std::io::Error::from_raw_os_error(libc::EMSGSIZE));
    }
    bytes.truncate(received);
    #[cfg(not(target_os = "linux"))]
    let peer = {
        let Some(pid) = bytes.get(..STATED_PID) else {
            for fd in fds {
                // SAFETY: these received descriptors have not been returned.
                unsafe { libc::close(fd) };
            }
            return Ok(None);
        };
        let pid = i32::from_ne_bytes(pid.try_into().expect("PID width"));
        bytes.drain(..STATED_PID);
        peer.or(Some(PeerCredentials {
            pid,
            uid: 0,
            gid: 0,
        }))
    };
    Ok(Some(Datagram {
        bytes,
        fds,
        peer,
        sequence: 0,
        local_notification: false,
        local_receive_rights: Vec::new(),
        local_fileports: Vec::new(),
    }))
}

/// Whether `fd` reads as at its end: nothing queued, and no waiting either.
fn at_end(fd: c_int) -> bool {
    let mut byte = 0u8;
    // SAFETY: one byte into a live local, without waiting or consuming.
    let rc = unsafe {
        libc::recv(
            fd,
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    rc == 0
}

/// The descriptors in a received control block and the sender's credentials, or
/// `None` - with every descriptor closed - when the sender may not reach this
/// process's ports.
///
/// # Safety
///
/// `msg`'s control block is a well-formed sequence of `cmsghdr`, as `recvmsg`
/// leaves it, and any `SCM_RIGHTS` in it are descriptors this process owns.
unsafe fn admit(msg: &libc::msghdr) -> Option<(Vec<c_int>, Option<PeerCredentials>)> {
    let mut fds = Vec::new();
    #[cfg(target_os = "linux")]
    let mut sender = None;
    #[cfg(not(target_os = "linux"))]
    let sender = None;
    // SAFETY: the caller's control block.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(msg);
        while !cmsg.is_null() {
            let payload = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
            match ((*cmsg).cmsg_level, (*cmsg).cmsg_type) {
                (libc::SOL_SOCKET, libc::SCM_RIGHTS) => {
                    let count = payload / core::mem::size_of::<c_int>();
                    let data = libc::CMSG_DATA(cmsg).cast::<c_int>();
                    for i in 0..count {
                        fds.push(data.add(i).read_unaligned());
                    }
                }
                #[cfg(target_os = "linux")]
                (libc::SOL_SOCKET, libc::SCM_CREDENTIALS)
                    if payload >= core::mem::size_of::<libc::ucred>() =>
                {
                    let credentials = libc::CMSG_DATA(cmsg).cast::<libc::ucred>();
                    let credentials = credentials.read_unaligned();
                    sender = Some(PeerCredentials {
                        pid: credentials.pid,
                        uid: credentials.uid,
                        gid: credentials.gid,
                    });
                }
                _ => {}
            }
            cmsg = libc::CMSG_NXTHDR(msg, cmsg);
        }
    }
    // Missing credentials are refused too: `SO_PASSCRED` is set before the port
    // is bound, so only a truncated control block arrives without them.
    #[cfg(target_os = "linux")]
    if !sender.is_some_and(|peer| same_user(peer.uid)) {
        for fd in fds {
            // SAFETY: a descriptor that just arrived and was never handed on.
            unsafe { libc::close(fd) };
        }
        return None;
    }
    Some((fds, sender))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn portable_queue_preserves_records_after_sender_closes() {
        let (package, sender) = UnixDatagram::pair().unwrap();
        let sequence = 42u32;
        let context = 84u64;
        let mut metadata = sequence.to_le_bytes().to_vec();
        metadata.extend_from_slice(&context.to_le_bytes());
        send_packet(sender.as_raw_fd(), None, &metadata, &[]).unwrap();
        for (pid, bytes) in [(12i32, &b"first"[..]), (34, &b"second"[..])] {
            let mut stored = pid.to_ne_bytes().to_vec();
            stored.extend_from_slice(bytes);
            send_packet(sender.as_raw_fd(), None, &stored, &[]).unwrap();
        }
        drop(sender);

        let (mut held, restored_sequence, restored_context) =
            unpack_portable_queue(&[package.into_raw_fd()]).unwrap();
        assert_eq!((restored_sequence, restored_context), (sequence, context));
        for (pid, bytes) in [(12, &b"first"[..]), (34, &b"second"[..])] {
            let packet = held.pop_front().unwrap();
            assert_eq!(packet.bytes, bytes);
            assert_eq!(packet.peer.unwrap().pid, pid);
        }
        assert!(held.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn portable_queue_requires_metadata_before_accepting_a_closed_sender() {
        let (package, sender) = UnixDatagram::pair().unwrap();
        drop(sender);
        let fd = package.into_raw_fd();
        match unpack_portable_queue(&[fd]) {
            Ok(_) => panic!("a closed sender carried no metadata"),
            Err(_) => {
                // SAFETY: unpacking leaves the descriptor with its caller on error.
                unsafe { libc::close(fd) };
            }
        }

        let (package, sender) = UnixDatagram::pair().unwrap();
        let mut metadata = 42u32.to_le_bytes().to_vec();
        metadata.extend_from_slice(&84u64.to_le_bytes());
        send_packet(sender.as_raw_fd(), None, &metadata, &[]).unwrap();
        drop(sender);
        let (held, sequence, context) = unpack_portable_queue(&[package.into_raw_fd()]).unwrap();
        assert!(held.is_empty());
        assert_eq!((sequence, context), (42, 84));
    }

    #[test]
    fn local_notification_registration_lasts_through_peek_and_ends_on_consume_or_cancel() {
        let local = LocalProvenance::default();
        let other = LocalProvenance::default();
        // The registry is process-local even if fork copied its memory.
        assert!(local.belongs_to(crate::process::host_self()));
        assert!(!local.belongs_to(crate::process::host_self().wrapping_add(1)));
        let mut first = vec![1, 2, 3];
        let mut second = first.clone();
        assert!(local.register_notification(&mut first));
        assert!(local.register_notification(&mut second));
        assert_ne!(first, second);
        assert!(other.receipt(&first, true).is_none());
        assert!(matches!(
            local.receipt(&first, true),
            Some(LocalReceipt::Notification)
        ));
        assert!(matches!(
            local.receipt(&first, true),
            Some(LocalReceipt::Notification)
        ));
        assert!(matches!(
            local.receipt(&first, false),
            Some(LocalReceipt::Notification)
        ));
        assert!(local.receipt(&first, true).is_none());
        local.cancel(&second);
        assert!(local.receipt(&second, true).is_none());
        assert!(local.pending.lock().unwrap().is_empty());
        assert!(local.register_notification(&mut Vec::new()));
        local.retire();
        assert!(!local.register_notification(&mut Vec::new()));
        assert!(local.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn discarding_a_local_receive_receipt_releases_its_carried_state() {
        let destination = LocalProvenance::default();
        let carried = Arc::new(LocalProvenance::default());
        let weak = Arc::downgrade(&carried);
        let source = fresh_address();
        // Synthetic local registry key only; no datagram is sent.
        let packet = b"local move receipt";
        assert!(destination.register_local_rights(
            fresh_address(),
            packet,
            vec![(0, Arc::new(ReceiveTransferState::new(source, 0, carried)))],
            Vec::new(),
        ));
        assert!(destination.receipt(packet, true).is_none());
        assert!(in_transit_provenance(source).is_some());
        assert!(weak.upgrade().is_some());
        destination.retire();
        assert!(in_transit_provenance(source).is_none());
        assert!(weak.upgrade().is_none());
        assert!(destination.receipt(packet, false).is_none());
    }

    #[test]
    fn a_message_sent_to_a_bound_port_arrives_whole() {
        let port = Receiver::bind().expect("bind");
        send(port.address(), b"hello", &[]).expect("send");
        let message = port.receive(1000).expect("receive").expect("a message");
        assert_eq!(message.bytes, b"hello");
        assert!(message.fds.is_empty());
    }

    /// Nothing bound to an address is the same event as a dead port, and it has
    /// to be reported rather than silently dropped: it is how a client learns
    /// the other end is gone.
    #[test]
    fn a_send_to_an_address_nobody_holds_fails() {
        let error = send(fresh_address(), b"x", &[]).expect_err("no such port");
        assert!(matches!(
            error.raw_os_error(),
            Some(libc::ECONNREFUSED | libc::ENOENT)
        ));
    }

    /// Ports closing while others send must not fail a send to a live one,
    /// although every send goes through the same socket.
    #[test]
    fn a_port_closing_elsewhere_does_not_fail_a_send_to_a_live_one() {
        const SENDS: usize = 50_000;
        let live = Receiver::bind().expect("bind");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let churn = fresh_address();
        let workers: Vec<_> = (0..2)
            .map(|worker| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        match worker {
                            0 => drop(Receiver::bind_at(churn)),
                            _ => drop(send(churn, b"x", &[])),
                        }
                    }
                })
            })
            .collect();
        let mut failures = Vec::new();
        for _ in 0..SENDS {
            if let Err(error) = send(live.address(), b"x", &[]) {
                failures.push(error.raw_os_error());
            }
            // Keep the live port's queue from filling.
            while live.receive(0).expect("receive").is_some() {}
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(failures, [], "errnos of failed sends to a live port");
    }

    #[test]
    fn a_receive_with_a_timeout_gives_up_rather_than_waiting() {
        let port = Receiver::bind().expect("bind");
        let started = std::time::Instant::now();
        assert!(port.receive(50).expect("receive").is_none());
        assert!(started.elapsed() >= std::time::Duration::from_millis(40));
    }

    #[test]
    fn transferring_a_receive_right_wakes_every_old_waiter_and_preserves_state() {
        let port = std::sync::Arc::new(Receiver::bind().expect("bind"));
        port.set_queue_limit(9).expect("limit");
        port.set_context(0x1234_5678_9abc_def0);

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
        let waiters: Vec<_> = (0..4)
            .map(|_| {
                let port = std::sync::Arc::clone(&port);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    port.receive(-1)
                })
            })
            .collect();
        barrier.wait();

        let moved = port.transfer().expect("transfer");
        for waiter in waiters {
            let error = match waiter.join().expect("waiter") {
                Err(error) => error,
                Ok(_) => panic!("an old waiter consumed from the moved right"),
            };
            assert!(receive_owner_changed(&error));
        }
        assert_eq!(moved.queue_limit().expect("limit"), 9);
        assert_eq!(moved.context(), 0x1234_5678_9abc_def0);
        send(moved.address(), b"peeked across transfer", &[]).expect("send");
        moved
            .receive_filtered(0, &|_| true)
            .expect("peek")
            .expect("peeked message");
        let moved_again = moved.transfer().expect("second transfer");
        let error = match moved.receive(0) {
            Err(error) => error,
            Ok(_) => panic!("the intermediate owner was not revoked"),
        };
        assert!(receive_owner_changed(&error));
        assert_eq!(
            moved_again
                .receive(0)
                .expect("receive")
                .expect("peeked message")
                .bytes,
            b"peeked across transfer"
        );
        send(moved_again.address(), b"new owner", &[]).expect("send");
        assert_eq!(
            moved_again
                .receive(1000)
                .expect("receive")
                .expect("new message")
                .bytes,
            b"new owner"
        );
    }

    /// The property the whole design rests on: a receive right is a descriptor,
    /// so passing the descriptor passes the right - the adopting end answers on
    /// the same address the sender was bound to.
    #[test]
    fn a_receive_right_survives_being_passed_as_a_descriptor() {
        let mailbox = Receiver::bind().expect("mailbox");
        let mut moved = Receiver::bind().expect("the right being moved");
        let address = moved.address();

        let moved = moved.take_parts().expect("package the receive right");
        let (fd, senders) = (moved.fd, moved.senders);
        let mut fds = vec![fd];
        fds.extend_from_slice(&moved.queue);
        send(mailbox.address(), b"carrying a right", &fds).expect("send");
        // SAFETY: the sender's own copies, no longer used - the kernel holds the
        // in-flight reference until the receive below.
        unsafe {
            libc::close(fd);
            libc::close(senders);
            for fd in moved.queue {
                libc::close(fd);
            }
        }

        assert!(is_bound(address));
        send(address, b"sent while the right is in transit", &[]).expect("in-transit send");
        let mut message = mailbox.receive(1000).expect("receive").expect("a message");
        let carried = message.take_fd(0).expect("a right came with it");
        // SAFETY: the descriptor just received, bound to `address`.
        let queue = (1..message.fds.len())
            .map(|i| message.take_fd(i).unwrap())
            .collect();
        let adopted =
            unsafe { Receiver::adopt(carried, -1, Vec::new(), true, address, queue, None) }
                .expect("adopt");
        assert_eq!(adopted.address(), address);

        let in_transit = adopted
            .receive(1000)
            .expect("receive")
            .expect("in-transit message");
        assert_eq!(in_transit.bytes, b"sent while the right is in transit");
        send(address, b"to the new holder", &[]).expect("send to the moved right");
        let arrived = adopted.receive(1000).expect("receive").expect("a message");
        assert_eq!(arrived.bytes, b"to the new holder");
    }

    #[test]
    fn a_message_too_large_for_the_caller_is_kept_for_the_next_receive() {
        let port = Receiver::bind().expect("bind");
        send(port.address(), b"first", &[]).expect("send");
        let _preview = port
            .receive_filtered(1000, &|_| true)
            .expect("receive")
            .expect("a message");
        assert!(port.ready());
        let again = port.receive(0).expect("receive").expect("the held message");
        assert_eq!(again.bytes, b"first");
    }

    /// A control block as `recvmsg` would leave it: `uid`'s credentials, when
    /// given, then `fds` as `SCM_RIGHTS`.
    #[cfg(target_os = "linux")]
    fn admit_crafted(
        uid: Option<libc::uid_t>,
        fds: &[c_int],
    ) -> Option<(Vec<c_int>, Option<PeerCredentials>)> {
        let mut control = vec![0u8; receive_control_len()];
        // SAFETY: as in [`send`].
        let mut msg: libc::msghdr = unsafe { core::mem::zeroed() };
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control.len() as _;
        let rights = core::mem::size_of_val(fds);
        let credentials = core::mem::size_of::<libc::ucred>();
        // SAFETY: `control` has room for one credentials block and up to
        // `MAX_FDS` rights; each header is written inside it.
        unsafe {
            let mut used = 0;
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            if let Some(uid) = uid {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_CREDENTIALS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(credentials as u32) as _;
                let sender = libc::ucred {
                    pid: libc::getpid(),
                    uid,
                    gid: libc::getgid(),
                };
                libc::CMSG_DATA(cmsg)
                    .cast::<libc::ucred>()
                    .write_unaligned(sender);
                used += libc::CMSG_SPACE(credentials as u32) as usize;
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(rights as u32) as _;
            core::ptr::copy_nonoverlapping(fds.as_ptr().cast(), libc::CMSG_DATA(cmsg), rights);
            used += libc::CMSG_SPACE(rights as u32) as usize;
            msg.msg_controllen = used as _;
            admit(&msg)
        }
    }

    #[cfg(target_os = "linux")]
    fn open_descriptor() -> c_int {
        // SAFETY: a plain socket call with constant arguments.
        unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) }
    }

    #[cfg(target_os = "linux")]
    fn refused_descriptor_closes_its_peer(uid: Option<libc::uid_t>) {
        use std::{io::Read, os::unix::net::UnixStream};
        let (passed, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        assert!(admit_crafted(uid, &[passed.into_raw_fd()]).is_none());
        // Observe closure of this socket itself. Other threads may reuse its fd number.
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_datagram_from_another_user_is_dropped_with_its_rights() {
        // SAFETY: getuid cannot fail.
        let other = unsafe { libc::getuid() }.wrapping_add(1);
        refused_descriptor_closes_its_peer(Some(other));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_datagram_without_credentials_is_dropped() {
        refused_descriptor_closes_its_peer(None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_datagram_from_this_user_keeps_its_rights() {
        let fd = open_descriptor();
        // SAFETY: these getters have no pointer arguments or preconditions.
        let me = unsafe {
            PeerCredentials {
                pid: libc::getpid(),
                uid: libc::getuid(),
                gid: libc::getgid(),
            }
        };
        let admitted = admit_crafted(Some(me.uid), &[fd]);
        assert_eq!(
            admitted,
            Some((vec![fd], Some(me))),
            "the rights and the sender"
        );
        // SAFETY: the descriptor opened above, handed back by `admit`.
        unsafe { libc::close(fd) };
    }

    /// The credentials the kernel attaches are what lets a real message in.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_port_receives_credentials_with_every_datagram() {
        let port = Receiver::bind().expect("bind");
        let mut on: c_int = 0;
        let mut len = core::mem::size_of::<c_int>() as libc::socklen_t;
        // SAFETY: an `int` out-parameter of the length given.
        let rc = unsafe {
            libc::getsockopt(
                port.fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&raw mut on).cast(),
                &mut len,
            )
        };
        assert_eq!((rc, on), (0, 1));
    }
}
