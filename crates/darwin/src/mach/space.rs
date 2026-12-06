use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, RwLock};

use super::kern::*;
use super::wire::{self, Address, Receiver};

mod construction;
mod limits;
pub(crate) use construction::PortOptions;
pub use construction::{
    mach_port_construct, mach_port_destruct, mach_port_get_context, mach_port_set_context,
};
pub use limits::{mach_port_get_attributes, mach_port_set_attributes};

/// `mach_port_name_t`, and the two values that are not names.
pub type Name = u32;
pub const MACH_PORT_NULL: Name = 0;
pub const MACH_PORT_DEAD: Name = !0;

/// `MACH_PORT_RIGHT_*`, in the order `<mach/port.h>` declares them. Send is
/// zero, which is the one worth reading twice - `mach_port_allocate` is nearly
/// always called with `1`.
pub const RIGHT_SEND: u32 = 0;
pub const RIGHT_RECEIVE: u32 = 1;
pub const RIGHT_SEND_ONCE: u32 = 2;
pub const RIGHT_PORT_SET: u32 = 3;
pub const RIGHT_DEAD_NAME: u32 = 4;
pub const RIGHT_NUMBER: u32 = 6;

/// `MACH_PORT_TYPE(right)`, which is `1 << (right + 16)`.
pub const fn type_of(right: u32) -> u32 {
    1 << (right + 16)
}

/// The names that exist before anything is allocated.
///
/// Fixed rather than drawn from the counter so that `mach_task_self_` can be a
/// constant: it is a *data* import, bound before a line of guest code runs, and
/// a data import that read zero is the segfault this whole directory exists to
/// stop.
pub const TASK_SELF: Name = 0x103;
pub const HOST_SELF: Name = 0x203;
pub const BOOTSTRAP: Name = 0x303;
/// The two clock services `host_get_clock_service` hands out. Fixed because
/// every caller asking for the same clock gets the same port on a real system.
pub const SYSTEM_CLOCK: Name = 0x403;
pub const CALENDAR_CLOCK: Name = 0x503;
/// The one processor set there is, by its name port and its control port.
/// `host_processor_sets` hands out the first and `host_processor_set_priv`
/// turns it into the second, which is what enumerates tasks.
pub const PSET_NAME: Name = 0x603;
pub const PSET_CONTROL: Name = 0x703;
/// The first name [`allocate`] hands out. Above the fixed ones, and stepped by
/// four the way a real space's names are, so a caller that assumes a name is
/// not a small integer is not surprised.
const FIRST_DYNAMIC: Name = 0x1003;

/// User references occupy the low sixteen bits of an XNU IPC entry.
const UREFS_MAX: u32 = u16::MAX as u32;
const MACH_PORT_QLIMIT_MAX: u32 = 1024;

#[derive(Clone, Copy)]
struct ReceiveGuard {
    strict: bool,
    immovable: bool,
}

/// A receive name may hold send references to the same port too.
pub struct ReceiveRight {
    receiver: Arc<Receiver>,
    send_refs: u32,
    claim: Option<OwnedFd>,
    guard: Option<ReceiveGuard>,
}

impl ReceiveRight {
    fn new(receiver: Receiver) -> Self {
        Self {
            receiver: Arc::new(receiver),
            send_refs: 0,
            claim: None,
            guard: None,
        }
    }
}

/// The member list and the notification shared by its current waiters. The
/// notification is replaced after changes so every waiter on the old list
/// wakes, without leaving future waits permanently readable.
#[derive(Default)]
pub struct PortSet {
    state: Mutex<PortSetState>,
}

#[derive(Default)]
struct PortSetState {
    members: Vec<Name>,
    changed: Option<Arc<wire::Cancellation>>,
    retired: bool,
}

impl PortSetState {
    fn notify(&mut self) {
        if let Some(changed) = self.changed.take() {
            changed.signal();
        }
    }
}

impl PortSet {
    pub(crate) fn watch(&self) -> std::io::Result<Option<Arc<wire::Cancellation>>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.retired {
            return Ok(None);
        }
        if state.changed.is_none() {
            state.changed = Some(Arc::new(wire::Cancellation::new()?));
        }
        Ok(state.changed.clone())
    }

    pub(crate) fn retired(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).retired
    }

    fn insert(&self, name: Name) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.retired && !state.members.contains(&name) {
            state.members.push(name);
            state.notify();
        }
    }

    fn remove(&self, name: Name) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let len = state.members.len();
        state.members.retain(|member| *member != name);
        if state.members.len() == len {
            return false;
        }
        state.notify();
        true
    }

    fn retire(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.retired = true;
        state.members.clear();
        state.notify();
    }

    fn members(&self) -> Vec<Name> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .members
            .clone()
    }

    pub(crate) fn receivers(&self) -> Vec<(Name, Arc<Receiver>)> {
        let space = space().read().unwrap_or_else(|e| e.into_inner());
        self.members()
            .into_iter()
            .filter_map(|name| match space.names.get(&name) {
                Some(Right::Receive(right)) => Some((name, Arc::clone(&right.receiver))),
                _ => None,
            })
            .collect()
    }
}

/// What a name refers to.
pub enum Right {
    /// The receiving end. Held by `Arc` because a port set names its members and
    /// a receive in progress must keep the socket alive.
    Receive(ReceiveRight),
    /// A send right: the address of somebody else's receive right, and the user
    /// reference count Mach makes the caller balance.
    ///
    /// `claim` is what makes this right count as a sender: an open connection to
    /// the port's listener, closed when the name is, or when this process exits.
    /// `None` when the port could not be reached, which reports no senders
    /// changes for it.
    Send {
        address: Address,
        refs: u32,
        claim: Option<OwnedFd>,
    },
    /// A send-once right, which is destroyed by the message that uses it.
    SendOnce { address: Address },
    /// A port set, which has no queue of its own - only members.
    Set(Arc<PortSet>),
    /// A right whose port has been destroyed.
    Dead { refs: u32 },
    /// A Mach semaphore, which is named out of the same space and is not a port.
    Semaphore(Arc<super::sync::Semaphore>),
    /// A send right to a named memory entry, from `mach_make_memory_entry_64`.
    Memory {
        entry: Arc<super::entry::Entry>,
        refs: u32,
    },
    /// A send right that keeps one open file description alive.
    Fileport {
        fileport: Arc<super::fileport::Fileport>,
        refs: u32,
    },
    /// A send right to a task: another guest's, from `task_for_pid`, by its
    /// guest pid. Every question about the task goes to the process server,
    /// and every change to it to the task itself through the server.
    ///
    /// `image` is the process server's for the image the right was made for:
    /// an `exec` makes a new task on Darwin, and this right dies with the old
    /// one. Zero where there is no server to number images.
    Task { pid: i32, image: u64, refs: u32 },
    /// A send right to a thread of some task, by its host thread id.
    Thread { pid: i32, tid: i32, refs: u32 },
    /// A name this runtime answers for without a port behind it: the task, the
    /// host, the bootstrap server, a clock, the processor set.
    Special,
}

impl Right {
    fn send_refs(&self) -> u32 {
        match self {
            Right::Receive(port) => port.send_refs,
            Right::Send { refs, .. }
            | Right::Task { refs, .. }
            | Right::Thread { refs, .. }
            | Right::Memory { refs, .. }
            | Right::Fileport { refs, .. } => *refs,
            Right::Special => UREFS_MAX,
            _ => 0,
        }
    }

    fn type_bits(&self) -> u32 {
        match self {
            Right::Receive(port) => {
                type_of(RIGHT_RECEIVE)
                    | if port.send_refs != 0 {
                        type_of(RIGHT_SEND)
                    } else {
                        0
                    }
            }
            Right::Send { .. } => type_of(RIGHT_SEND),
            Right::SendOnce { .. } => type_of(RIGHT_SEND_ONCE),
            Right::Set(_) => type_of(RIGHT_PORT_SET),
            Right::Dead { .. } => type_of(RIGHT_DEAD_NAME),
            // Neither is a port right. A caller asking after one is asking about
            // something this host does not model, and `mach_port_type` reports
            // it as a send right because that is what the task and host ports
            // are on a real system.
            Right::Semaphore(_) | Right::Special => type_of(RIGHT_SEND),
            Right::Task { .. }
            | Right::Thread { .. }
            | Right::Memory { .. }
            | Right::Fileport { .. } => type_of(RIGHT_SEND),
        }
    }
}

struct Space {
    names: HashMap<Name, Right>,
    next: Name,
    transferring: HashMap<Name, Vec<Arc<wire::ReceiveTransferState>>>,
    next_transfer: u64,
    moving: HashMap<Name, u32>,
}

impl Space {
    fn fresh_name(&mut self) -> Name {
        loop {
            let name = self.next;
            self.next = name.wrapping_add(4);
            if name != MACH_PORT_DEAD
                && !self.names.contains_key(&name)
                && !self.transferring.contains_key(&name)
                && !self.moving.contains_key(&name)
            {
                return name;
            }
        }
    }
}

fn space() -> &'static RwLock<Space> {
    static SPACE: std::sync::OnceLock<RwLock<Space>> = std::sync::OnceLock::new();
    SPACE.get_or_init(|| {
        let mut names = HashMap::new();
        names.insert(TASK_SELF, Right::Special);
        names.insert(HOST_SELF, Right::Special);
        names.insert(BOOTSTRAP, Right::Special);
        names.insert(SYSTEM_CLOCK, Right::Special);
        names.insert(CALENDAR_CLOCK, Right::Special);
        names.insert(PSET_NAME, Right::Special);
        names.insert(PSET_CONTROL, Right::Special);
        RwLock::new(Space {
            names,
            next: FIRST_DYNAMIC,
            transferring: HashMap::new(),
            next_transfer: 0,
            moving: HashMap::new(),
        })
    })
}

fn with<R>(f: impl FnOnce(&mut Space) -> R) -> R {
    let mut guard = space().write().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Put `right` in the table under a fresh name.
pub fn insert(right: Right) -> Name {
    with(|space| {
        let name = space.fresh_name();
        space.names.insert(name, right);
        name
    })
}

/// The address a send or send-once right names, and whether it was send-once.
///
/// A send-once right is *not* consumed here: a message that fails to send has
/// not used it, so [`super::msg`] consumes it only once the datagram is away.
pub fn destination(name: Name) -> Result<(Address, bool), i32> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Send { address, .. }) => Ok((*address, false)),
        Some(Right::SendOnce { address }) => Ok((*address, true)),
        // A receive right is a legal destination: a task can send to itself.
        Some(Right::Receive(port)) => Ok((port.receiver.address(), false)),
        Some(Right::Dead { .. }) => Err(MACH_SEND_INVALID_DEST),
        Some(_) => Err(MACH_SEND_INVALID_RIGHT),
        None => Err(MACH_SEND_INVALID_DEST),
    }
}

/// The receive right `name` refers to.
pub fn receiver(name: Name) -> Option<Arc<Receiver>> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Receive(port)) => Some(Arc::clone(&port.receiver)),
        _ => None,
    }
}

/// Find the receive-side provenance for a destination owned by this process,
/// including a receive right carried by an outstanding local message.
pub(super) fn local_destination_provenance(address: Address) -> Option<Arc<wire::LocalProvenance>> {
    // Named publication, detached reservations and reservation removal
    // all take the write lock. Queued handoff publishes its weak entry
    // before relinquishing the detached reservation.
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    guard
        .names
        .values()
        .find_map(|right| match right {
            Right::Receive(port) if port.receiver.address() == address => {
                port.receiver.local_provenance()
            }
            _ => None,
        })
        .or_else(|| wire::in_transit_provenance(address))
        .or_else(|| {
            guard
                .transferring
                .values()
                .flatten()
                .filter(|transfer| transfer.address == address && transfer.provenance.is_local())
                .max_by_key(|transfer| transfer.generation)
                .map(|transfer| Arc::clone(&transfer.provenance))
        })
}

/// XNU `ipc_port_translate_receive`: resolves `name` in `task` to a receive
/// right, distinguishing `KERN_INVALID_TASK`, `KERN_INVALID_NAME`, and
/// `KERN_INVALID_RIGHT`.
pub fn translate_receive(task: Name, name: Name) -> Result<Arc<Receiver>, i32> {
    if task == MACH_PORT_NULL || task != TASK_SELF {
        return Err(KERN_INVALID_TASK);
    }
    if name == MACH_PORT_NULL || name == MACH_PORT_DEAD {
        return Err(KERN_INVALID_RIGHT);
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Receive(port)) => Ok(Arc::clone(&port.receiver)),
        Some(_) => Err(KERN_INVALID_RIGHT),
        None => Err(KERN_INVALID_NAME),
    }
}

/// Look at whatever `name` refers to, without copying it out.
pub fn with_right<R>(name: Name, f: impl FnOnce(&Right) -> R) -> Option<R> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    guard.names.get(&name).map(f)
}

pub(crate) fn has_send_ref(name: Name) -> bool {
    with_right(name, |right| right.send_refs() != 0).unwrap_or(false)
}

/// A reference promised to one outgoing message until it commits or fails.
pub(crate) struct MoveReservation(Name);

impl MoveReservation {
    pub fn commit(mut self) {
        let name = std::mem::replace(&mut self.0, MACH_PORT_NULL);
        with(|space| {
            unreserve_move(space, name);
            release(space, name);
        });
    }
}

impl Drop for MoveReservation {
    fn drop(&mut self) {
        if self.0 != MACH_PORT_NULL {
            with(|space| unreserve_move(space, self.0));
        }
    }
}

fn unreserve_move(space: &mut Space, name: Name) {
    let reserved = space.moving.get_mut(&name).expect("reserved send right");
    *reserved -= 1;
    if *reserved == 0 {
        space.moving.remove(&name);
    }
}

pub(crate) fn reserve_move(name: Name, once: bool) -> Result<MoveReservation, i32> {
    with(|space| {
        let held = space.names.get(&name).ok_or(MACH_SEND_INVALID_RIGHT)?;
        let available = if once {
            u32::from(matches!(held, Right::SendOnce { .. }))
        } else {
            held.send_refs()
        };
        let reserved = space.moving.get(&name).copied().unwrap_or(0);
        if reserved >= available {
            return Err(MACH_SEND_INVALID_RIGHT);
        }
        space.moving.insert(name, reserved + 1);
        Ok(MoveReservation(name))
    })
}

/// The members of a port set, or `None` if `name` is not one.
pub fn members(name: Name) -> Option<Vec<Name>> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Set(set)) => Some(set.members()),
        _ => None,
    }
}

pub(crate) fn port_set(name: Name) -> Option<Arc<PortSet>> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Set(set)) => Some(Arc::clone(set)),
        _ => None,
    }
}

/// The address a right names, whatever kind it is - for a descriptor that has
/// to be encoded without regard to what the caller is doing with it.
pub fn address_of(name: Name) -> Option<Address> {
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Receive(port)) => Some(port.receiver.address()),
        Some(Right::Send { address, .. }) | Some(Right::SendOnce { address }) => Some(*address),
        _ => None,
    }
}

/// Take a receive right out of the space so its descriptor can be sent
/// elsewhere - `MACH_MSG_TYPE_MOVE_RECEIVE`. Outstanding waiters retain a
/// revoked transport handle and wake with `MACH_RCV_PORT_CHANGED`.
pub fn move_receive(name: Name) -> Result<Receiver, i32> {
    transfer_receive(name, |_| Ok(())).map(|(_, receiver, _)| {
        receiver.reset_receive_state();
        receiver
    })
}

pub(crate) struct ReceiveTransfer {
    name: Name,
    pub(super) state: Arc<wire::ReceiveTransferState>,
    guard: Option<ReceiveGuard>,
    memberships: Vec<Arc<PortSet>>,
}

impl Drop for ReceiveTransfer {
    fn drop(&mut self) {
        with(|space| {
            if let Some(pending) = space.transferring.get_mut(&self.name) {
                pending.retain(|candidate| !Arc::ptr_eq(candidate, &self.state));
                if pending.is_empty() {
                    space.transferring.remove(&self.name);
                }
            }
        });
    }
}

pub(crate) fn take_receive_for_message(
    name: Name,
) -> Result<(Address, wire::Moved, Receiver, ReceiveTransfer), i32> {
    transfer_receive(name, |receiver| {
        let address = receiver.address();
        receiver
            .take_parts_for_rollback()
            .map(|parts| (address, parts))
            .map_err(|_| MACH_SEND_NO_BUFFER)
    })
    .map(|((address, parts), receiver, transfer)| (address, parts, receiver, transfer))
}

/// Keep the name and port-set membership valid if packaging fails.
fn transfer_receive<T>(
    name: Name,
    finish: impl FnOnce(&mut Receiver) -> Result<T, i32>,
) -> Result<(T, Receiver, ReceiveTransfer), i32> {
    with(|space| {
        match space.names.get(&name) {
            Some(Right::Receive(port)) if port.guard.is_some_and(|guard| guard.immovable) => {
                return Err(MACH_SEND_INVALID_RIGHT);
            }
            Some(Right::Receive(_)) => {}
            _ => return Err(MACH_SEND_INVALID_RIGHT),
        }
        let Some(Right::Receive(port)) = space.names.remove(&name) else {
            unreachable!()
        };
        let ReceiveRight {
            receiver,
            send_refs,
            claim,
            guard,
        } = port;
        match receiver.transfer() {
            Ok(mut moved) => {
                let address = moved.address();
                let result = match finish(&mut moved) {
                    Ok(result) => result,
                    Err(error) => {
                        space.names.insert(
                            name,
                            Right::Receive(ReceiveRight {
                                receiver: Arc::new(moved),
                                send_refs,
                                claim,
                                guard,
                            }),
                        );
                        return Err(error);
                    }
                };
                if send_refs != 0 {
                    space.names.insert(
                        name,
                        Right::Send {
                            address,
                            refs: send_refs,
                            claim,
                        },
                    );
                }
                let mut memberships = Vec::new();
                for right in space.names.values() {
                    if let Right::Set(set) = right
                        && set.remove(name)
                    {
                        memberships.push(Arc::clone(set));
                    }
                }
                // Keep the reservation through registration and rollback.
                // A received name can be moved again before its sender returns.
                let state = Arc::new(wire::ReceiveTransferState::new(
                    address,
                    space.next_transfer,
                    moved.transfer_provenance(),
                ));
                space.next_transfer += 1;
                space
                    .transferring
                    .entry(name)
                    .or_default()
                    .push(Arc::clone(&state));
                Ok((
                    result,
                    moved,
                    ReceiveTransfer {
                        name,
                        state,
                        guard,
                        memberships,
                    },
                ))
            }
            Err(_) => {
                space.names.insert(
                    name,
                    Right::Receive(ReceiveRight {
                        receiver,
                        send_refs,
                        claim,
                        guard,
                    }),
                );
                Err(MACH_SEND_INVALID_RIGHT)
            }
        }
    })
}

/// Add a send right for `address`, reusing an existing name for the same port.
///
/// Reuse is what Mach does and what callers depend on: two messages carrying a
/// send right to the same port arrive naming the same integer, and a client that
/// compares them - a crash reporter deciding whether it already knows this
/// sender - would otherwise see two ports where there is one.
pub fn insert_send(address: Address) -> Name {
    insert_send_with(address, None)
}

/// [`insert_send`] for a right that arrived with its claim, which is the one
/// that was made when it was sent and so kept the port's count up while the
/// message was in flight.
pub fn insert_send_with(address: Address, carried: Option<OwnedFd>) -> Name {
    with(|space| {
        for (name, right) in space.names.iter_mut() {
            if let Right::Receive(port) = right
                && port.receiver.address() == address
            {
                port.send_refs = port.send_refs.saturating_add(1).min(UREFS_MAX);
                if port.claim.is_none() {
                    port.claim = carried.or_else(|| super::wire::claim(address));
                }
                return *name;
            }
            if let Right::Send {
                address: existing,
                refs,
                claim,
            } = right
                && *existing == address
            {
                *refs = refs.saturating_add(1).min(UREFS_MAX);
                if claim.is_none() {
                    *claim = carried;
                }
                return *name;
            }
        }
        let claim = carried.or_else(|| super::wire::claim(address));
        let pending = space
            .transferring
            .iter()
            .flat_map(|(&name, transfers)| transfers.iter().map(move |transfer| (name, transfer)))
            .filter(|(_, transfer)| transfer.address == address)
            .max_by_key(|(_, transfer)| transfer.generation)
            .map(|(name, _)| name);
        let name = pending.unwrap_or_else(|| space.fresh_name());
        space.names.insert(
            name,
            Right::Send {
                address,
                refs: 1,
                claim,
            },
        );
        name
    })
}

/// A send right to the task `pid` (a guest pid) at `image`, reusing the name
/// already held for it.
///
/// One name per task for the same reason as [`insert_send`]: `top` compares
/// what two calls handed back, and a task that answered to two names would be
/// two tasks. This task is always [`TASK_SELF`].
pub fn insert_task(pid: i32, image: u64) -> Name {
    if crate::process::host_pid(pid) == own_pid() {
        return TASK_SELF;
    }
    with(|space| {
        for (name, right) in space.names.iter_mut() {
            if let Right::Task {
                pid: held,
                image: held_image,
                refs,
            } = right
                && (*held, *held_image) == (pid, image)
            {
                *refs = refs.saturating_add(1);
                return *name;
            }
        }
        let name = space.fresh_name();
        space.names.insert(
            name,
            Right::Task {
                pid,
                image,
                refs: 1,
            },
        );
        name
    })
}

/// The task `name` is a send right to, as `(guest pid, image)`: this one for
/// [`TASK_SELF`], or another guest's.
pub fn task_of(name: Name) -> Option<(i32, u64)> {
    if name == TASK_SELF {
        let pid = crate::process::guest_pid(own_pid());
        let image = crate::process::describe(pid).map_or(0, |p| p.image);
        return Some((pid, image));
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Task { pid, image, .. }) => Some((*pid, *image)),
        _ => None,
    }
}

/// Which task an operation names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// This one, whose memory and threads the caller can reach directly.
    Local,
    /// Another guest, by its guest pid and the image the right was made for.
    Remote { pid: i32, image: u64 },
}

/// The task `name` is a right to, or what Darwin's MIG answers when it is not
/// one: `MACH_SEND_INVALID_DEST` for a name that holds nothing (or a dead
/// name), and `KERN_INVALID_ARGUMENT` for a right to something else.
pub fn target(name: Name) -> Result<Target, i32> {
    if name == TASK_SELF {
        return Ok(Target::Local);
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Task { pid, image, .. }) => match crate::process::host_pid(*pid) == own_pid() {
            true => Ok(Target::Local),
            false => Ok(Target::Remote {
                pid: *pid,
                image: *image,
            }),
        },
        None | Some(Right::Dead { .. }) => Err(MACH_SEND_INVALID_DEST),
        Some(_) => Err(KERN_INVALID_ARGUMENT),
    }
}

/// The task behind `name` is gone - it exited, or `exec` replaced it - and
/// `name` is a dead name from now on, as the kernel makes it on Darwin.
pub fn task_died(name: Name) {
    with(|space| {
        if let Some(Right::Task { refs, .. }) = space.names.get(&name) {
            let refs = *refs;
            space.names.insert(name, Right::Dead { refs });
        }
    })
}

/// A send right to thread `tid` of task `pid`, reusing a name already held.
pub fn insert_thread(pid: i32, tid: i32) -> Name {
    thread_name(pid, tid, true)
}

/// A borrowed thread name, as `pthread_mach_thread_np` returns.
pub fn borrow_thread(pid: i32, tid: i32) -> Name {
    thread_name(pid, tid, false)
}

fn thread_name(pid: i32, tid: i32, add_reference: bool) -> Name {
    with(|space| {
        for (name, right) in space.names.iter_mut() {
            if let Right::Thread {
                pid: held_pid,
                tid: held_tid,
                refs,
            } = right
                && (*held_pid, *held_tid) == (pid, tid)
            {
                if add_reference {
                    *refs = refs.saturating_add(1);
                }
                return *name;
            }
        }
        let name = space.fresh_name();
        space
            .names
            .insert(name, Right::Thread { pid, tid, refs: 1 });
        name
    })
}

fn own_pid() -> i32 {
    crate::process::host_self()
}

/// The pid of the task `name` is a right to.
pub fn task_pid(name: Name) -> Option<i32> {
    if name == TASK_SELF {
        return Some(own_pid());
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    match guard.names.get(&name) {
        Some(Right::Task { pid, .. }) => Some(*pid),
        _ => None,
    }
}

/// The task and thread `name` is a right to.
///
/// Other hosts use a kernel thread id as the borrowed pthread port name.
pub fn thread_of(name: Name) -> Option<(i32, i32)> {
    {
        let guard = space().read().unwrap_or_else(|e| e.into_inner());
        match guard.names.get(&name) {
            Some(Right::Thread { pid, tid, .. }) => return Some((*pid, *tid)),
            Some(_) => return None,
            None => {}
        }
    }
    let pid = own_pid();
    let tid = name as i32;
    starnix::process::has_thread(tid).then_some((pid, tid))
}

/// How many names the space holds, for `mach_port_space_basic_info`.
pub fn count() -> usize {
    space()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .names
        .len()
}

/// Add a send-once right, which is never shared with an existing name.
pub fn insert_send_once(address: Address) -> Name {
    insert(Right::SendOnce { address })
}

pub(crate) fn insert_memory(entry: Arc<super::entry::Entry>) -> Result<Name, i32> {
    with(|space| {
        for (&name, right) in &mut space.names {
            if let Right::Memory {
                entry: existing,
                refs,
            } = right
                && existing.identity == entry.identity
            {
                if !existing.same_capability(&entry) {
                    return Err(MACH_RCV_BODY_ERROR);
                }
                if *refs < UREFS_MAX {
                    *refs += 1;
                }
                return Ok(name);
            }
        }
        let name = space.fresh_name();
        space.names.insert(name, Right::Memory { entry, refs: 1 });
        Ok(name)
    })
}

pub(crate) fn insert_fileport(fileport: Arc<super::fileport::Fileport>) -> Result<Name, i32> {
    with(|space| {
        for (&name, right) in &mut space.names {
            if let Right::Fileport {
                fileport: existing,
                refs,
            } = right
                && existing.identity == fileport.identity
            {
                match existing.same_capability(&fileport) {
                    Some(true) => {
                        *refs = refs.saturating_add(1).min(UREFS_MAX);
                        return Ok(name);
                    }
                    Some(false) => return Err(MACH_RCV_BODY_ERROR),
                    // FIXME (ACCURACY): without host identity, give the valid
                    // incoming capability its own name.
                    None => continue,
                }
            }
        }
        let name = space.fresh_name();
        space
            .names
            .insert(name, Right::Fileport { fileport, refs: 1 });
        Ok(name)
    })
}

/// Add a receive right this process has just acquired.
pub fn insert_receive(port: Receiver) -> Name {
    insert_receive_from_message(port, None)
}

/// Install the new receive name and retire its weak transit entry together.
pub(super) fn insert_receive_from_message(
    port: Receiver,
    transit: Option<Arc<wire::InTransit>>,
) -> Name {
    with(|space| {
        let existing = space.names.iter().find_map(|(name, right)| match right {
            Right::Send { address, .. } if *address == port.address() => Some(*name),
            _ => None,
        });
        let mut receive = ReceiveRight::new(port);
        let name = existing.unwrap_or_else(|| space.fresh_name());
        if let Some(Right::Send { refs, claim, .. }) = space.names.remove(&name) {
            receive.send_refs = refs;
            receive.claim = claim;
        }
        space.names.insert(name, Right::Receive(receive));
        if let Some(transit) = transit {
            transit.adopt();
        }
        name
    })
}

/// Restore a receive right after its attempted message transfer failed.
pub(crate) fn restore_receive(transfer: ReceiveTransfer, port: Receiver) {
    with(|space| {
        let name = transfer.name;
        let mut receive = ReceiveRight::new(port);
        receive.guard = transfer.guard;
        match space.names.remove(&name) {
            Some(Right::Send {
                address,
                refs,
                claim,
            }) if address == receive.receiver.address() => {
                receive.send_refs = refs;
                receive.claim = claim;
            }
            None => {}
            Some(other) => {
                space.names.insert(name, other);
                panic!("pending receive name was reused");
            }
        }
        space.names.insert(name, Right::Receive(receive));
        for set in &transfer.memberships {
            set.insert(name);
        }
    });
}

/// Drop one user reference to `name`, removing it when the last one goes.
///
/// This is `mach_port_deallocate`'s whole behaviour and the tail of several
/// others, so it is spelled once.
fn release(space: &mut Space, name: Name) -> i32 {
    let Some(right) = space.names.get_mut(&name) else {
        return KERN_INVALID_NAME;
    };
    match right {
        Right::Receive(port) if port.send_refs != 0 => {
            if port.send_refs != UREFS_MAX {
                port.send_refs -= 1;
                if port.send_refs == 0 {
                    port.claim = None;
                }
            }
            KERN_SUCCESS
        }
        Right::Send { refs, .. }
        | Right::Dead { refs }
        | Right::Task { refs, .. }
        | Right::Thread { refs, .. }
        | Right::Memory { refs, .. }
        | Right::Fileport { refs, .. } => {
            if *refs == UREFS_MAX {
                return KERN_SUCCESS;
            }
            *refs -= 1;
            if *refs == 0 {
                space.names.remove(&name);
            }
            KERN_SUCCESS
        }
        Right::SendOnce { .. } => {
            space.names.remove(&name);
            KERN_SUCCESS
        }
        // `mach_port_deallocate` on a receive right is an error on a real
        // system, and the mistake it catches - deallocating the port you are
        // about to listen on - is one worth still catching here.
        Right::Receive(_) | Right::Set(_) => KERN_INVALID_RIGHT,
        Right::Semaphore(_) | Right::Special => KERN_SUCCESS,
    }
}

/// Remove `name` and everything behind it, whatever kind of right it is.
pub fn destroy(name: Name) -> i32 {
    destroy_right(name, false)
}

fn destroy_right(name: Name, check_guard: bool) -> i32 {
    let retired = with(|space| {
        if check_guard
            && let Some(Right::Receive(port)) = space.names.get(&name)
            && port.guard.is_some()
            && port.receiver.context() != 0
        {
            return Err(KERN_INVALID_RIGHT);
        }
        match space.names.remove(&name) {
            Some(Right::Receive(port)) => {
                remove_from_sets(space, name);
                Ok(Some(port.receiver))
            }
            Some(Right::Set(set)) => {
                set.retire();
                Ok(None)
            }
            Some(_) => Ok(None),
            None => Err(KERN_INVALID_NAME),
        }
    });
    match retired {
        Ok(Some(receiver)) => {
            receiver.revoke();
            KERN_SUCCESS
        }
        Ok(None) => KERN_SUCCESS,
        Err(code) => code,
    }
}

/// The task a port call names, when it is another one: its pid and image.
/// `Err` for a name that is no task.
fn other_task(task: Name) -> Result<Option<(i32, u64)>, i32> {
    match target(task) {
        Ok(Target::Local) => Ok(None),
        Ok(Target::Remote { pid, image }) => Ok(Some((pid, image))),
        Err(_) => Err(KERN_INVALID_TASK),
    }
}

/// `kern_return_t mach_port_allocate(ipc_space_t, mach_port_right_t, mach_port_name_t *)`
///
/// # Safety
///
/// `out` is a writable `mach_port_name_t`.
pub unsafe extern "C" fn mach_port_allocate(task: Name, right: u32, out: *mut Name) -> i32 {
    if out.is_null() {
        return KERN_INVALID_ADDRESS;
    }
    match other_task(task) {
        Err(code) => return code,
        Ok(Some((pid, image))) => {
            let op = super::control::Op::Allocate { right };
            return match super::control::request(task, pid, image, op) {
                Ok(answer) if answer.result == KERN_SUCCESS => {
                    // SAFETY: the caller's `mach_port_name_t`.
                    unsafe { out.write(answer.name) };
                    KERN_SUCCESS
                }
                Ok(answer) => answer.result,
                Err(code) => code,
            };
        }
        Ok(None) => {}
    }
    let name = match right {
        RIGHT_RECEIVE => match Receiver::bind() {
            Ok(port) => insert_receive(port),
            Err(_) => return KERN_RESOURCE_SHORTAGE,
        },
        RIGHT_PORT_SET => insert(Right::Set(Arc::new(PortSet::default()))),
        // A dead name with no port behind it; Mach allows this and nothing this
        // runtime has met asks for it, but the alternative is answering an
        // unknown right with a receive right, which is a live port a caller
        // would then listen on.
        RIGHT_DEAD_NAME => insert(Right::Dead { refs: 1 }),
        _ => return KERN_INVALID_VALUE,
    };
    // SAFETY: the caller's `mach_port_name_t`.
    unsafe { out.write(name) };
    KERN_SUCCESS
}

/// `kern_return_t mach_port_deallocate(ipc_space_t, mach_port_name_t)`
pub extern "C" fn mach_port_deallocate(task: Name, name: Name) -> i32 {
    match other_task(task) {
        Err(code) => return code,
        Ok(Some((pid, image))) => {
            let op = super::control::Op::Deallocate { name };
            return super::control::request(task, pid, image, op).map_or_else(|c| c, |a| a.result);
        }
        Ok(None) => {}
    }
    if name == MACH_PORT_NULL || name == MACH_PORT_DEAD {
        return KERN_SUCCESS;
    }
    with(|space| release(space, name))
}

/// `kern_return_t mach_port_destroy(ipc_space_t, mach_port_name_t)`
pub extern "C" fn mach_port_destroy(task: Name, name: Name) -> i32 {
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    if matches!(name, MACH_PORT_NULL | MACH_PORT_DEAD) {
        return KERN_SUCCESS;
    }
    destroy_right(name, true)
}

/// `kern_return_t mach_port_mod_refs(ipc_space_t, mach_port_name_t,
/// mach_port_right_t, mach_port_delta_t)`
pub extern "C" fn mach_port_mod_refs(task: Name, name: Name, right: u32, delta: i32) -> i32 {
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    if right >= RIGHT_NUMBER {
        return KERN_INVALID_VALUE;
    }
    if matches!(name, MACH_PORT_NULL | MACH_PORT_DEAD) {
        return if matches!(right, RIGHT_SEND | RIGHT_SEND_ONCE) {
            KERN_SUCCESS
        } else {
            KERN_INVALID_NAME
        };
    }
    let mut retired = None;
    let result = with(|space| {
        let Some(held) = space.names.get_mut(&name) else {
            return KERN_INVALID_NAME;
        };
        if held.type_bits() & type_of(right) == 0 {
            return KERN_INVALID_RIGHT;
        }
        match held {
            Right::Receive(port) => match right {
                RIGHT_SEND => {
                    port.send_refs = match modified_refs(port.send_refs, delta) {
                        Ok(refs) => refs,
                        Err(error) => return error,
                    };
                    if port.send_refs == 0 {
                        port.claim = None;
                    }
                    KERN_SUCCESS
                }
                RIGHT_RECEIVE => match delta {
                    0 => KERN_SUCCESS,
                    -1 if port.guard.is_none() => {
                        retired = remove_receive(space, name);
                        KERN_SUCCESS
                    }
                    -1 => KERN_INVALID_RIGHT,
                    _ => KERN_INVALID_VALUE,
                },
                _ => KERN_INVALID_RIGHT,
            },
            Right::Send { refs, .. }
            | Right::Dead { refs }
            | Right::Task { refs, .. }
            | Right::Thread { refs, .. }
            | Right::Memory { refs, .. }
            | Right::Fileport { refs, .. } => {
                let updated = match modified_refs(*refs, delta) {
                    Ok(refs) => refs,
                    Err(error) => return error,
                };
                *refs = updated;
                if updated == 0 {
                    space.names.remove(&name);
                }
                KERN_SUCCESS
            }
            // A receive right and a port set have exactly one reference, so the
            // only legal delta is the one that destroys them.
            _ => match delta {
                0 => KERN_SUCCESS,
                -1 => {
                    if let Some(Right::Set(set)) = space.names.remove(&name) {
                        set.retire();
                    }
                    KERN_SUCCESS
                }
                _ => KERN_INVALID_VALUE,
            },
        }
    });
    if let Some(receiver) = retired {
        receiver.revoke();
    }
    result
}

fn modified_refs(refs: u32, delta: i32) -> Result<u32, i32> {
    if delta.unsigned_abs() > UREFS_MAX {
        return Err(KERN_INVALID_VALUE);
    }
    // XNU pegs an overflowing count until every reference is removed at once.
    if refs == UREFS_MAX && delta != -(UREFS_MAX as i32) {
        return Ok(refs);
    }
    let updated = i64::from(refs) + i64::from(delta);
    if updated < 0 {
        return Err(KERN_INVALID_VALUE);
    }
    Ok((updated as u32).min(UREFS_MAX))
}

fn remove_receive(space: &mut Space, name: Name) -> Option<Arc<Receiver>> {
    let Some(Right::Receive(port)) = space.names.remove(&name) else {
        return None;
    };
    if port.send_refs != 0 {
        space.names.insert(
            name,
            Right::Dead {
                refs: port.send_refs,
            },
        );
    }
    remove_from_sets(space, name);
    Some(port.receiver)
}

fn remove_from_sets(space: &mut Space, name: Name) {
    for right in space.names.values() {
        if let Right::Set(set) = right {
            set.remove(name);
        }
    }
}

/// `kern_return_t mach_port_get_refs(ipc_space_t, mach_port_name_t,
/// mach_port_right_t, mach_port_urefs_t *)`
///
/// # Safety
///
/// `out` is a writable `mach_port_urefs_t`.
pub unsafe extern "C" fn mach_port_get_refs(
    task: Name,
    name: Name,
    right: u32,
    out: *mut u32,
) -> i32 {
    if out.is_null() {
        return KERN_INVALID_ADDRESS;
    }
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    if right >= RIGHT_NUMBER {
        return KERN_INVALID_VALUE;
    }
    if matches!(name, MACH_PORT_NULL | MACH_PORT_DEAD) {
        return match right {
            RIGHT_SEND | RIGHT_SEND_ONCE => {
                // SAFETY: the caller's output was checked above.
                unsafe { out.write(1) };
                KERN_SUCCESS
            }
            _ => KERN_INVALID_NAME,
        };
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    let Some(held) = guard.names.get(&name) else {
        return KERN_INVALID_NAME;
    };
    let refs = match (held, held.type_bits() & type_of(right) != 0) {
        (_, false) => 0,
        (Right::Receive(port), true) if right == RIGHT_SEND => port.send_refs,
        (
            Right::Send { refs, .. }
            | Right::Dead { refs }
            | Right::Memory { refs, .. }
            | Right::Task { refs, .. }
            | Right::Thread { refs, .. }
            | Right::Fileport { refs, .. },
            true,
        ) => *refs,
        (_, true) => 1,
    };
    // SAFETY: the caller's `mach_port_urefs_t`.
    unsafe { out.write(refs) };
    KERN_SUCCESS
}

/// `kern_return_t mach_port_insert_right(ipc_space_t, mach_port_name_t,
/// mach_port_poly_t, mach_msg_type_name_t)`
///
/// The name is the caller's choice, not this space's, which is the one place a
/// caller writes into the namespace rather than reading a name out of it.
pub extern "C" fn mach_port_insert_right(
    task: Name,
    name: Name,
    right: Name,
    disposition: u32,
) -> i32 {
    use super::msg::{COPY_SEND, MAKE_SEND, MAKE_SEND_ONCE, MOVE_SEND, MOVE_SEND_ONCE};

    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    if matches!(name, MACH_PORT_NULL | MACH_PORT_DEAD)
        || !matches!(
            disposition,
            COPY_SEND | MAKE_SEND | MAKE_SEND_ONCE | MOVE_SEND | MOVE_SEND_ONCE
        )
    {
        return KERN_INVALID_VALUE;
    }
    if matches!(right, MACH_PORT_NULL | MACH_PORT_DEAD) {
        return KERN_INVALID_CAPABILITY;
    }
    with(|space| {
        if matches!(disposition, COPY_SEND | MAKE_SEND | MOVE_SEND) {
            let Some(held) = space.names.get_mut(&right) else {
                return KERN_INVALID_NAME;
            };
            if matches!(held, Right::Dead { .. }) {
                return KERN_INVALID_CAPABILITY;
            }
            let kind = if disposition == MAKE_SEND {
                RIGHT_RECEIVE
            } else {
                RIGHT_SEND
            };
            if held.type_bits() & type_of(kind) == 0 {
                return KERN_INVALID_RIGHT;
            }
            if name != right {
                return KERN_RIGHT_EXISTS;
            }
            return match held {
                Right::Receive(port) => {
                    if disposition == MOVE_SEND {
                        return KERN_SUCCESS;
                    }
                    if port.claim.is_none() {
                        port.claim = super::wire::claim(port.receiver.address());
                    }
                    port.send_refs = (port.send_refs + 1).min(UREFS_MAX);
                    KERN_SUCCESS
                }
                Right::Send { refs, .. }
                | Right::Task { refs, .. }
                | Right::Thread { refs, .. }
                | Right::Memory { refs, .. }
                | Right::Fileport { refs, .. }
                    if disposition != MAKE_SEND =>
                {
                    if disposition == COPY_SEND {
                        *refs = (*refs + 1).min(UREFS_MAX);
                    }
                    KERN_SUCCESS
                }
                Right::Special if disposition != MAKE_SEND => KERN_SUCCESS,
                Right::Dead { .. } => KERN_INVALID_CAPABILITY,
                _ => KERN_INVALID_RIGHT,
            };
        }
        let address = match space.names.get(&right) {
            Some(Right::Receive(port)) if disposition == MAKE_SEND_ONCE => port.receiver.address(),
            Some(Right::SendOnce { address }) if disposition == MOVE_SEND_ONCE => *address,
            Some(Right::Dead { .. }) => return KERN_INVALID_CAPABILITY,
            Some(_) => return KERN_INVALID_RIGHT,
            None => return KERN_INVALID_NAME,
        };
        if name == right && disposition == MOVE_SEND_ONCE {
            return KERN_SUCCESS;
        }
        if space.transferring.contains_key(&name)
            || space.moving.contains_key(&name)
            || space.names.contains_key(&name)
        {
            return KERN_NAME_EXISTS;
        }
        if disposition == MOVE_SEND_ONCE {
            space.names.remove(&right);
        }
        space.names.insert(name, Right::SendOnce { address });
        KERN_SUCCESS
    })
}

/// `kern_return_t mach_port_extract_right(ipc_space_t, mach_port_name_t,
/// mach_msg_type_name_t, mach_port_poly_t *, mach_msg_type_name_t *)`
///
/// The call a crash reporter makes to keep a send right to the port whose
/// receive right it is about to hand its handler.
///
/// # Safety
///
/// `out` and `out_type` are writable 32-bit words, or null.
pub unsafe extern "C" fn mach_port_extract_right(
    task: Name,
    name: Name,
    disposition: u32,
    out: *mut Name,
    out_type: *mut u32,
) -> i32 {
    match other_task(task) {
        Err(code) => return code,
        Ok(Some((pid, image))) => {
            let op = super::control::Op::Extract { name, disposition };
            let answer = match super::control::request(task, pid, image, op) {
                Ok(answer) => answer,
                Err(code) => return code,
            };
            let Some((extracted, kind)) = answer.right else {
                return match answer.result {
                    KERN_SUCCESS => KERN_FAILURE,
                    error => error,
                };
            };
            // SAFETY: the caller's out-parameters, written when not null.
            unsafe {
                if !out.is_null() {
                    out.write(extracted);
                }
                if !out_type.is_null() {
                    out_type.write(kind);
                }
            }
            return KERN_SUCCESS;
        }
        Ok(None) => {}
    }
    let Some(address) = address_of(name) else {
        return KERN_INVALID_NAME;
    };
    let (extracted, kind) = match disposition {
        super::msg::MAKE_SEND | super::msg::COPY_SEND => {
            (insert_send(address), super::msg::MOVE_SEND)
        }
        super::msg::MAKE_SEND_ONCE => (insert_send_once(address), super::msg::MOVE_SEND_ONCE),
        super::msg::MOVE_SEND => (name, super::msg::MOVE_SEND),
        _ => return KERN_INVALID_VALUE,
    };
    if !out.is_null() {
        // SAFETY: the caller's `mach_port_t`.
        unsafe { out.write(extracted) };
    }
    if !out_type.is_null() {
        // SAFETY: the caller's `mach_msg_type_name_t`.
        unsafe { out_type.write(kind) };
    }
    KERN_SUCCESS
}

/// `kern_return_t mach_port_type(ipc_space_t, mach_port_name_t, mach_port_type_t *)`
///
/// # Safety
///
/// `out` is a writable `mach_port_type_t`.
pub unsafe extern "C" fn mach_port_type(task: Name, name: Name, out: *mut u32) -> i32 {
    if out.is_null() {
        return KERN_INVALID_ADDRESS;
    }
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    let guard = space().read().unwrap_or_else(|e| e.into_inner());
    let Some(held) = guard.names.get(&name) else {
        return KERN_INVALID_NAME;
    };
    // SAFETY: the caller's `mach_port_type_t`.
    unsafe { out.write(held.type_bits()) };
    KERN_SUCCESS
}

/// `kern_return_t mach_port_insert_member(ipc_space_t, mach_port_name_t,
/// mach_port_name_t pset)`
pub extern "C" fn mach_port_insert_member(task: Name, name: Name, pset: Name) -> i32 {
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    with(|space| {
        if !matches!(space.names.get(&name), Some(Right::Receive(_))) {
            return KERN_INVALID_RIGHT;
        }
        match space.names.get(&pset) {
            Some(Right::Set(set)) => {
                set.insert(name);
                KERN_SUCCESS
            }
            Some(_) => KERN_INVALID_RIGHT,
            None => KERN_INVALID_NAME,
        }
    })
}

/// `kern_return_t mach_port_move_member(ipc_space_t, mach_port_name_t,
/// mach_port_name_t after)`
///
/// A member belongs to at most one set, so this is a removal from every set
/// followed by an insertion - and `MACH_PORT_NULL` for `after` is the removal
/// on its own.
pub extern "C" fn mach_port_move_member(task: Name, name: Name, after: Name) -> i32 {
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    with(|space| {
        if !matches!(space.names.get(&name), Some(Right::Receive(_))) {
            return KERN_INVALID_RIGHT;
        }
        remove_from_sets(space, name);
        if after == MACH_PORT_NULL {
            return KERN_SUCCESS;
        }
        match space.names.get_mut(&after) {
            Some(Right::Set(set)) => {
                set.insert(name);
                KERN_SUCCESS
            }
            Some(_) => KERN_INVALID_RIGHT,
            None => KERN_INVALID_NAME,
        }
    })
}

/// `MACH_NOTIFY_NO_SENDERS`, from `<mach/notify.h>`: `MACH_NOTIFY_FIRST + 6`.
pub const NOTIFY_NO_SENDERS: i32 = 0o106;

/// `kern_return_t mach_port_request_notification(ipc_space_t, mach_port_name_t,
/// mach_msg_id_t, mach_port_mscount_t, mach_port_name_t notify,
/// mach_msg_type_name_t, mach_port_name_t *previous)`
///
/// `MACH_NOTIFY_NO_SENDERS` is delivered - see [`super::senders`] - because a
/// process that is the only thing keeping a helper alive is what the helper
/// watches for: a crash handler that is never told its client has exited stays
/// behind forever. Every other notification is recorded and never delivered.
/// Inventing one would be worse than withholding it: a dead-name notification
/// tells a client its server has died, so a spurious one makes a working server
/// look dead, where the withheld direction says "still alive", which is the
/// failure a caller can survive.
///
/// # Safety
///
/// `previous` is a writable `mach_port_name_t`, or null.
pub unsafe extern "C" fn mach_port_request_notification(
    task: Name,
    name: Name,
    id: i32,
    sync: u32,
    notify: Name,
    disposition: u32,
    previous: *mut Name,
) -> i32 {
    if task != TASK_SELF {
        return KERN_INVALID_TASK;
    }
    let held = with_right(name, |right| matches!(right, Right::Receive(_)));
    let Some(is_receive) = held else {
        return KERN_INVALID_NAME;
    };
    if id == NOTIFY_NO_SENDERS && !is_receive {
        return KERN_INVALID_RIGHT;
    }
    let port = receiver(name);
    // Where the notification goes. A `MAKE_` disposition names the receive right
    // it is made from and leaves it alone; a `MOVE_` one hands over a send-once
    // right, which the request consumes whether or not it ever fires.
    let destination = (notify != MACH_PORT_NULL)
        .then(|| address_of(notify))
        .flatten();
    if notify != MACH_PORT_NULL
        && matches!(
            disposition,
            super::msg::MOVE_SEND_ONCE | super::msg::MOVE_SEND
        )
    {
        with(|space| release(space, notify));
    }
    if !previous.is_null() {
        // SAFETY: the caller's `mach_port_name_t`.
        unsafe { previous.write(MACH_PORT_NULL) };
    }
    if id == NOTIFY_NO_SENDERS
        && let Some(port) = port
        && super::senders::request(port.address(), destination, sync)
    {
        return KERN_SUCCESS;
    }
    announce_undelivered_notifications(id);
    KERN_SUCCESS
}

fn announce_undelivered_notifications(id: i32) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!(
            "rosemary: mach_port_request_notification {id:#o} accepted but never delivered - \
             nothing here watches this kind of port event, so a caller waiting for it waits \
             forever rather than being told a live port died"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receive right with a send right made at its own name, as Firefox's
    /// crash helper builds each end of a channel.
    fn receive_with_send() -> Name {
        let mut name = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut name) };
        assert_eq!(
            mach_port_insert_right(TASK_SELF, name, name, super::super::msg::MAKE_SEND),
            KERN_SUCCESS
        );
        name
    }

    fn refs(name: Name, right: u32) -> u32 {
        let mut refs = 0;
        // SAFETY: a live local for the out-parameter.
        assert_eq!(
            unsafe { mach_port_get_refs(TASK_SELF, name, right, &mut refs) },
            KERN_SUCCESS
        );
        refs
    }

    #[test]
    fn deallocating_a_receive_rights_name_drops_its_send_right_first() {
        let name = receive_with_send();
        let mut kind = 0;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_type(TASK_SELF, name, &mut kind) };
        assert_eq!(kind, type_of(RIGHT_RECEIVE) | type_of(RIGHT_SEND));
        assert_eq!(refs(name, RIGHT_SEND), 1);

        assert_eq!(mach_port_deallocate(TASK_SELF, name), KERN_SUCCESS);
        assert_eq!(refs(name, RIGHT_SEND), 0);
        assert!(receiver(name).is_some(), "the receive right stays");
        assert_eq!(mach_port_deallocate(TASK_SELF, name), KERN_INVALID_RIGHT);
        destroy(name);
    }

    #[test]
    fn destroying_a_receive_right_leaves_its_send_rights_dead() {
        let name = receive_with_send();
        assert_eq!(
            mach_port_mod_refs(TASK_SELF, name, RIGHT_SEND, 1),
            KERN_SUCCESS
        );
        assert_eq!(
            mach_port_mod_refs(TASK_SELF, name, RIGHT_RECEIVE, -1),
            KERN_SUCCESS
        );
        assert!(receiver(name).is_none());
        assert_eq!(refs(name, RIGHT_DEAD_NAME), 2);
        destroy(name);
    }

    /// The mistake this constant exists to stop: `MACH_PORT_RIGHT_SEND` is
    /// zero and `MACH_PORT_RIGHT_RECEIVE` is one, so a table indexed the
    /// intuitive way round hands out a send right to a caller that asked to
    /// receive.
    #[test]
    fn the_right_numbers_are_the_headers_and_not_the_intuitive_order() {
        assert_eq!(RIGHT_SEND, 0);
        assert_eq!(RIGHT_RECEIVE, 1);
        assert_eq!(type_of(RIGHT_SEND), 0x0001_0000);
        assert_eq!(type_of(RIGHT_RECEIVE), 0x0002_0000);
        assert_eq!(type_of(RIGHT_DEAD_NAME), 0x0010_0000);
    }

    #[test]
    fn allocating_a_receive_right_gives_a_name_that_reports_itself_as_one() {
        let mut name = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        assert_eq!(
            unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut name) },
            KERN_SUCCESS
        );
        assert_ne!(name, MACH_PORT_NULL);

        let mut bits = 0;
        assert_eq!(
            unsafe { mach_port_type(TASK_SELF, name, &mut bits) },
            KERN_SUCCESS
        );
        assert_eq!(bits, type_of(RIGHT_RECEIVE));

        // A receive right cannot be deallocated, only destroyed - the check
        // that catches "deallocate the port you are about to listen on".
        assert_eq!(mach_port_deallocate(TASK_SELF, name), KERN_INVALID_RIGHT);
        assert_eq!(mach_port_destroy(TASK_SELF, name), KERN_SUCCESS);
        assert_eq!(mach_port_destroy(TASK_SELF, name), KERN_INVALID_NAME);
    }

    /// CoreCLR's exception port: a send right made at the receive right's own
    /// name, after which the name must still be receivable.
    #[test]
    fn a_send_right_inserted_at_its_receive_name_keeps_the_receive_right() {
        let mut name = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut name) };
        assert_eq!(
            mach_port_insert_right(TASK_SELF, name, name, super::super::msg::MAKE_SEND),
            KERN_SUCCESS
        );
        assert!(receiver(name).is_some());
        assert_eq!(mach_port_destroy(TASK_SELF, name), KERN_SUCCESS);
    }

    /// Crashpad's sequence: allocate a receive right, extract a send right to
    /// keep, hand the receive right away.
    #[test]
    fn a_send_right_extracted_from_a_receive_right_names_the_same_port() {
        let mut receive = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut receive) };

        let (mut send, mut kind) = (MACH_PORT_NULL, 0);
        // SAFETY: two live locals for the out-parameters.
        let rc = unsafe {
            mach_port_extract_right(
                TASK_SELF,
                receive,
                super::super::msg::MAKE_SEND,
                &mut send,
                &mut kind,
            )
        };
        assert_eq!(rc, KERN_SUCCESS);
        assert_eq!(kind, super::super::msg::MOVE_SEND);
        assert_eq!(
            send, receive,
            "copyout coalesces with the local receive name"
        );
        assert_eq!(address_of(send), address_of(receive));
        assert_eq!(destination(send).unwrap().1, false, "not send-once");

        mach_port_deallocate(TASK_SELF, send);
        mach_port_destroy(TASK_SELF, receive);
    }

    #[test]
    fn a_send_right_is_reference_counted_and_the_name_survives_until_the_last_one() {
        let mut receive = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut receive) };
        let address = address_of(receive).unwrap();

        let first = insert_send(address);
        let second = insert_send(address);
        assert_eq!(first, second, "the same port keeps the same name");

        assert_eq!(mach_port_deallocate(TASK_SELF, first), KERN_SUCCESS);
        assert!(address_of(first).is_some(), "one reference is still held");
        assert_eq!(mach_port_deallocate(TASK_SELF, first), KERN_SUCCESS);
        assert!(
            receiver(receive).is_some(),
            "deallocation preserves the receive right"
        );
        let mut bits = 0;
        unsafe { mach_port_type(TASK_SELF, receive, &mut bits) };
        assert_eq!(bits, type_of(RIGHT_RECEIVE));
        mach_port_destroy(TASK_SELF, receive);
    }

    #[test]
    fn a_port_set_holds_the_members_put_into_it() {
        let mut set = MACH_PORT_NULL;
        let mut member = MACH_PORT_NULL;
        // SAFETY: live locals for the out-parameters.
        unsafe {
            mach_port_allocate(TASK_SELF, RIGHT_PORT_SET, &mut set);
            mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut member);
        }
        assert_eq!(
            mach_port_insert_member(TASK_SELF, member, set),
            KERN_SUCCESS
        );
        assert_eq!(members(set).unwrap(), vec![member]);
        // A set is not a receive right, and inserting one into itself is not a
        // question with an answer.
        assert_eq!(
            mach_port_insert_member(TASK_SELF, set, set),
            KERN_INVALID_RIGHT
        );
        assert_eq!(
            mach_port_move_member(TASK_SELF, member, MACH_PORT_NULL),
            KERN_SUCCESS
        );
        assert!(members(set).unwrap().is_empty());

        mach_port_destroy(TASK_SELF, set);
        mach_port_destroy(TASK_SELF, member);
    }

    #[test]
    fn moving_a_receive_right_revokes_existing_handles() {
        let mut name = MACH_PORT_NULL;
        // SAFETY: a live local for the out-parameter.
        unsafe { mach_port_allocate(TASK_SELF, RIGHT_RECEIVE, &mut name) };
        let held = receiver(name).expect("a receive right");
        let moved = move_receive(name).expect("the right moves while held");
        assert!(receiver(name).is_none());
        let error = match held.receive(0) {
            Err(error) => error,
            Ok(_) => panic!("the old handle was not revoked"),
        };
        assert!(crate::mach::wire::receive_owner_changed(&error));
        let moved = insert_receive(moved);
        assert!(receiver(moved).is_some());
        destroy(moved);
    }
}
