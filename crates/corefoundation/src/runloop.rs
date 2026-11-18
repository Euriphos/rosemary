use std::any::TypeId;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::base::CFTypeRef;

/// `CFRunLoopSourceContext::perform` and the timer's callback: a C function this
/// process can call.
///
/// For a guest's own callback this is a trampoline `rosemary` compiled - see
/// `shims::corefoundation` - so nothing here ever holds a guest address.
pub type Perform = unsafe extern "C" fn(*mut c_void);
pub type TimerCallback = unsafe extern "C" fn(CFTypeRef, *mut c_void);

/// A version-0 source: a flag, and what to do when it is set.
pub struct Source {
    signalled: AtomicBool,
    perform: Option<Perform>,
    info: usize,
    /// Whether the calling thread may run the callback, asked with `info`; any
    /// thread may when unset.
    affinity: Option<fn(usize) -> bool>,
    /// Set when the source is invalidated, after which the loop drops it.
    valid: AtomicBool,
}

// SAFETY: the callback is a code address that outlives the process and `info` is
// an opaque number this crate never dereferences - it is handed back to the
// callback, which is the only thing that knows what it is.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

impl Source {
    pub fn signal(&self) {
        self.signalled.store(true, Ordering::Release);
    }

    pub fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    /// Run the callback if the source was signalled, clearing the flag first.
    ///
    /// Cleared *before* the callback, so that a callback which signals its own
    /// source runs again next time round rather than never.
    ///
    /// A signalled source without a callback is still a source handled, as in
    /// Apple's loop: a thread that parks in its loop and is woken that way
    /// relies on the run returning.
    fn fire(&self) -> bool {
        if self.affinity.is_some_and(|runs_here| !runs_here(self.info)) {
            return false;
        }
        if !self.signalled.swap(false, Ordering::AcqRel) || !self.is_valid() {
            return false;
        }
        if let Some(perform) = self.perform {
            // SAFETY: `perform` is a `void (*)(void *)` the creator supplied, and
            // `info` is the pointer it asked to be given back.
            unsafe { darwin::call_as_darwin!(perform(self.info as *mut c_void)) };
        }
        true
    }
}

pub struct Timer {
    next: Mutex<Instant>,
    interval: Option<Duration>,
    original_interval: AtomicU64,
    tolerance: AtomicU64,
    callback: Option<TimerCallback>,
    info: usize,
    valid: AtomicBool,
    owner: Mutex<Weak<RunLoop>>,
    firing: AtomicBool,
    /// The block a `...WithHandler` creation copied, released with the timer.
    _handler: OwnedBlock,
}

/// A block copied for the life of its owner.
pub struct OwnedBlock(usize);

impl OwnedBlock {
    pub const NONE: OwnedBlock = OwnedBlock(0);

    pub fn new(block: usize) -> Self {
        OwnedBlock(block)
    }
}

impl Drop for OwnedBlock {
    fn drop(&mut self) {
        objc::block::release(self.0 as objc::object::Id);
    }
}

// SAFETY: as [`Source`].
unsafe impl Send for Timer {}
unsafe impl Sync for Timer {}

impl Timer {
    pub fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
        let owner = std::mem::take(&mut *self.owner.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(owner) = owner.upgrade() {
            owner.remove_invalid_timers();
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    /// The `info` word the timer was created with.
    pub fn info(&self) -> usize {
        self.info
    }

    /// The repeat interval in seconds, or zero for a one-shot - which is how
    /// Apple's reports one, and what a caller testing "does this repeat" reads.
    pub fn interval_seconds(&self) -> f64 {
        f64::from_bits(self.original_interval.load(Ordering::Relaxed))
    }

    pub(crate) fn initialize_interval(&self, interval: f64) {
        // Native creation preserves signed zero and unordered inputs.
        let interval = if interval < 0.0 { 0.0 } else { interval };
        self.original_interval
            .store(interval.to_bits(), Ordering::Relaxed);
    }

    pub fn tolerance(&self) -> f64 {
        f64::from_bits(self.tolerance.load(Ordering::Relaxed))
    }

    pub fn set_tolerance(&self, value: f64) {
        let value = timer_tolerance(self.interval_seconds(), value);
        self.tolerance.store(value.to_bits(), Ordering::Relaxed);
    }

    /// Move the next fire date, as `CFRunLoopTimerSetNextFireDate` does.
    ///
    /// A deadline already past fires on the next turn of the loop rather than
    /// being refused: that is what a caller asking for "now" means.
    pub fn set_next(&self, when: Instant) {
        *self.next.lock().unwrap_or_else(|e| e.into_inner()) = when;
        let owner = self
            .owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        if let Some(owner) = owner {
            owner.wake();
        }
    }

    /// When this timer is next due, or `None` if it never is.
    fn due(&self) -> Option<Instant> {
        self.is_valid()
            .then(|| *self.next.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Fire if due, and schedule the next one.
    ///
    /// A repeating timer whose interval has passed several times over is fired
    /// *once* and rescheduled from now, which is what Apple's does: catching up
    /// on a backlog of frames is never what a caller wanted.
    fn fire(self: &Arc<Timer>, now: Instant) -> bool {
        {
            let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_valid() || now < *next || self.firing.swap(true, Ordering::AcqRel) {
                return false;
            }
            if let Some(interval) = self.interval {
                *next = now + interval;
            }
        }
        let handle = Arc::as_ptr(self) as CFTypeRef;
        // SAFETY: `callback` is a `void (*)(CFRunLoopTimerRef, void *)` the
        // creator supplied, and `info` is the pointer it asked for.
        if let Some(callback) = self.callback {
            unsafe { darwin::call_as_darwin!(callback(handle, self.info as *mut c_void)) };
        }
        if self.interval.is_none() {
            self.invalidate();
        }
        self.firing.store(false, Ordering::Release);
        true
    }
}

/// Normalize NSTimer and CFRunLoopTimer tolerance against the same interval.
pub fn timer_tolerance(interval: f64, value: f64) -> f64 {
    if interval > 0.0 {
        let limit = interval * 0.5;
        if value < limit { value } else { limit }
    } else if value < 0.0 {
        0.0
    } else {
        value
    }
}

/// `CFRunLoopObserverCallBack`.
pub type ObserverCallback = unsafe extern "C" fn(CFTypeRef, u64, *mut c_void);

#[derive(Clone, Copy)]
pub struct ObserverContext {
    pub info: usize,
    pub retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    pub release: Option<unsafe extern "C" fn(*const c_void)>,
    pub description: Option<unsafe extern "C" fn(*const c_void) -> CFTypeRef>,
}

impl ObserverContext {
    pub const fn borrowed(info: usize) -> Self {
        Self {
            info,
            retain: None,
            release: None,
            description: None,
        }
    }
}

/// `CFRunLoopActivity`. Apple's bit values, because a caller passes a mask of them
/// in and reads one back out in the callback.
pub mod activity {
    pub const ENTRY: u64 = 1 << 0;
    pub const BEFORE_TIMERS: u64 = 1 << 1;
    pub const BEFORE_SOURCES: u64 = 1 << 2;
    pub const BEFORE_WAITING: u64 = 1 << 5;
    pub const AFTER_WAITING: u64 = 1 << 6;
    pub const EXIT: u64 = 1 << 7;
}

/// An observer: a callback and the points in the loop it wants to hear about.
///
/// This is how a toolkit that is not *driving* the loop still gets to run on every
/// turn of it - Qt's Cocoa event dispatcher hangs its `processEvents` on
/// `BeforeWaiting`, so an observer that is never called is a Qt application whose
/// events are never delivered.
pub struct Observer {
    activities: u64,
    repeats: bool,
    /// Lower runs first among observers of the same activity, which is the whole
    /// of what `order` means.
    order: isize,
    callback: Option<ObserverCallback>,
    context: Mutex<ObserverContext>,
    valid: AtomicBool,
    _handler: OwnedBlock,
    firing: AtomicBool,
    owner: Mutex<Weak<RunLoop>>,
}

// SAFETY: as [`Source`].
unsafe impl Send for Observer {}
unsafe impl Sync for Observer {}

impl Observer {
    pub fn invalidate(&self) {
        if !self.valid.swap(false, Ordering::AcqRel) {
            return;
        }
        let (info, release) = {
            let mut context = self.context.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut context.info), context.release)
        };
        let owner = std::mem::take(&mut *self.owner.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(owner) = owner.upgrade() {
            owner.remove_invalid_observers();
        }
        if let Some(release) = release {
            unsafe { darwin::call_as_darwin!(release(info as *const c_void)) };
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    pub fn order(&self) -> isize {
        self.order
    }

    pub fn context(&self) -> ObserverContext {
        *self.context.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Call the callback if this observer asked about `what`.
    ///
    /// The firing guard prevents nested runs from calling the same observer again.
    fn fire(self: &Arc<Observer>, what: u64) {
        if !self.is_valid()
            || self.activities & what == 0
            || self.firing.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let handle = Arc::as_ptr(self) as CFTypeRef;
        // SAFETY: `callback` is a
        // `void (*)(CFRunLoopObserverRef, CFRunLoopActivity, void *)` the creator
        // supplied, and `info` is the pointer it asked to be given back.
        if let Some(callback) = self.callback {
            let info = self.context().info as *mut c_void;
            unsafe { darwin::call_as_darwin!(callback(handle, what, info)) };
        }
        if !self.repeats {
            self.invalidate();
        }
        self.firing.store(false, Ordering::Release);
    }
}

struct Common {
    names: Vec<String>,
    items: Mode,
}

#[derive(Default)]
struct Mode {
    sources: Vec<Arc<Source>>,
    timers: Vec<Arc<Timer>>,
    observers: Vec<Arc<Observer>>,
}

pub struct RunLoop {
    modes: Mutex<BTreeMap<String, Mode>>,
    /// What `kCFRunLoopCommonModes` stands for: the modes in the set, and every
    /// item added under the alias, which a mode joining the set later receives.
    ///
    /// Never held while `modes` is locked by the same call.
    common: Mutex<Common>,
    stopped: AtomicBool,
    waker: (Mutex<bool>, Condvar),
    /// Set while the loop is asleep, for `CFRunLoopIsWaiting`. A caller asks it
    /// from *another* thread to decide whether it needs to wake this one.
    waiting: AtomicBool,
    /// The modes of the runs in progress, innermost last: a modal or tracking
    /// loop runs inside the default one, and `CFRunLoopCopyCurrentMode` names
    /// the inner.
    running: Mutex<Vec<String>>,
    /// `CFRunLoopPerformBlock`'s blocks: each a copy this loop owns, and the
    /// modes it may run in.
    blocks: Mutex<Vec<(Vec<String>, usize)>>,
    counterpart: Mutex<usize>,
}

pub const DEFAULT_MODE: &str = "kCFRunLoopDefaultMode";
pub const COMMON_MODES: &str = "kCFRunLoopCommonModes";

pub mod result {
    pub const FINISHED: i32 = 1;
    pub const STOPPED: i32 = 2;
    pub const TIMED_OUT: i32 = 3;
    pub const HANDLED_SOURCE: i32 = 4;
}

const FINITE_TIMEOUT_LIMIT: f64 = 504_911_232.0;

fn timeout_duration(seconds: f64) -> Option<Duration> {
    if seconds <= 0.0 {
        Some(Duration::ZERO)
    } else if seconds <= FINITE_TIMEOUT_LIMIT {
        Some(Duration::from_secs_f64(seconds))
    } else {
        None
    }
}

impl RunLoop {
    fn new() -> RunLoop {
        RunLoop {
            modes: Mutex::new(BTreeMap::new()),
            common: Mutex::new(Common {
                names: vec![DEFAULT_MODE.to_string()],
                items: Mode::default(),
            }),
            stopped: AtomicBool::new(false),
            waker: (Mutex::new(false), Condvar::new()),
            waiting: AtomicBool::new(false),
            running: Mutex::new(Vec::new()),
            blocks: Mutex::new(Vec::new()),
            counterpart: Mutex::new(0),
        }
    }

    pub fn counterpart(&self, create: impl FnOnce() -> usize) -> usize {
        let mut cached = self.counterpart.lock().unwrap_or_else(|e| e.into_inner());
        if *cached == 0 {
            *cached = create();
        }
        *cached
    }

    fn release_counterpart(&self) {
        let object = *self.counterpart.lock().unwrap_or_else(|e| e.into_inner());
        if object != 0 {
            objc::arc::release(object as objc::object::Id);
            *self.counterpart.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        }
    }

    fn remove_all_sources(&self) {
        let mut removed = std::mem::take(
            &mut self
                .common
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .items
                .sources,
        );
        for mode in self
            .modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            removed.append(&mut mode.sources);
        }
        drop(removed);
    }

    /// Queue `block`, a copy this loop takes over, to run the next time the
    /// loop turns in one of `modes`.
    pub fn perform_block(&self, modes: &[String], block: usize) {
        let mut names = Vec::new();
        for mode in modes {
            names.extend(self.names(mode));
        }
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((names, block));
    }

    /// Run the queued blocks that may run in `mode`; true if any ran.
    fn run_blocks(&self, mode: &str) -> bool {
        let due: Vec<usize> = {
            let mut blocks = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let (due, kept) = blocks
                .drain(..)
                .partition::<Vec<_>, _>(|(modes, _)| modes.iter().any(|m| m == mode));
            *blocks = kept;
            due.into_iter().map(|(_, block)| block).collect()
        };
        for block in &due {
            // SAFETY: a `void (^)(void)` copied by `CFRunLoopPerformBlock`,
            // whose `invoke` takes the block alone.
            unsafe {
                if let Some(invoke) = objc::block::invoke(*block as objc::object::Id) {
                    let f: unsafe extern "C" fn(usize) = std::mem::transmute(invoke);
                    f(*block);
                }
            }
            objc::block::release(*block as objc::object::Id);
        }
        !due.is_empty()
    }

    /// The mode the innermost run in progress is in, or `None` when the loop
    /// is not running.
    pub fn current_mode(&self) -> Option<String> {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
    }

    /// Whether an item added under `requested` - a mode, or the common-modes
    /// alias - runs when the loop is in `mode`.
    pub fn includes(&self, requested: &str, mode: &str) -> bool {
        self.names(requested).iter().any(|name| name == mode)
    }

    /// The modes a name refers to: itself, or the common set for the alias.
    fn names(&self, mode: &str) -> Vec<String> {
        if mode != COMMON_MODES {
            return vec![mode.to_string()];
        }
        self.common
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .names
            .clone()
    }

    /// Record or forget an item added under the common alias, so a mode added to
    /// the set later gets it too.
    fn note_common(&self, mode: &str, update: impl FnOnce(&mut Mode)) {
        if mode == COMMON_MODES {
            update(&mut self.common.lock().unwrap_or_else(|e| e.into_inner()).items);
        }
    }

    pub fn add_source(&self, source: &Arc<Source>, mode: &str) {
        self.note_common(mode, |common| {
            if !common.sources.iter().any(|s| Arc::ptr_eq(s, source)) {
                common.sources.push(Arc::clone(source));
            }
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            let entry = modes.entry(name).or_default();
            if !entry.sources.iter().any(|s| Arc::ptr_eq(s, source)) {
                entry.sources.push(Arc::clone(source));
            }
        }
        self.wake();
    }

    pub fn remove_source(&self, source: &Arc<Source>, mode: &str) {
        self.note_common(mode, |common| {
            common.sources.retain(|s| !Arc::ptr_eq(s, source));
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = modes.get_mut(&name) {
                entry.sources.retain(|s| !Arc::ptr_eq(s, source));
            }
        }
    }

    pub fn contains_source(&self, source: &Arc<Source>, mode: &str) -> bool {
        let modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
        self.names(mode).iter().any(|name| {
            modes
                .get(name)
                .is_some_and(|m| m.sources.iter().any(|s| Arc::ptr_eq(s, source)))
        })
    }

    pub fn add_timer(self: &Arc<Self>, timer: &Arc<Timer>, mode: &str) {
        let mut owner = timer.owner.lock().unwrap_or_else(|e| e.into_inner());
        if !timer.is_valid()
            || owner
                .upgrade()
                .is_some_and(|current| !Arc::ptr_eq(&current, self))
        {
            return;
        }
        *owner = Arc::downgrade(self);
        self.note_common(mode, |common| {
            if !common.timers.iter().any(|t| Arc::ptr_eq(t, timer)) {
                common.timers.push(Arc::clone(timer));
            }
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            let entry = modes.entry(name).or_default();
            if !entry.timers.iter().any(|t| Arc::ptr_eq(t, timer)) {
                entry.timers.push(Arc::clone(timer));
            }
        }
        self.wake();
    }

    pub fn remove_timer(&self, timer: &Arc<Timer>, mode: &str) {
        let mut owner = timer.owner.lock().unwrap_or_else(|e| e.into_inner());
        self.note_common(mode, |common| {
            common.timers.retain(|t| !Arc::ptr_eq(t, timer));
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = modes.get_mut(&name) {
                entry.timers.retain(|t| !Arc::ptr_eq(t, timer));
            }
        }
        let common = self
            .common
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .timers
            .iter()
            .any(|t| Arc::ptr_eq(t, timer));
        let explicit = self
            .modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|mode| mode.timers.iter().any(|t| Arc::ptr_eq(t, timer)));
        if !common && !explicit {
            *owner = Weak::new();
        }
    }

    pub fn add_observer(self: &Arc<Self>, observer: &Arc<Observer>, mode: &str) {
        let mut owner = observer.owner.lock().unwrap_or_else(|e| e.into_inner());
        if !observer.is_valid()
            || owner
                .upgrade()
                .is_some_and(|current| !Arc::ptr_eq(&current, self))
        {
            return;
        }
        *owner = Arc::downgrade(self);
        self.note_common(mode, |common| {
            if !common.observers.iter().any(|o| Arc::ptr_eq(o, observer)) {
                common.observers.push(Arc::clone(observer));
            }
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            let entry = modes.entry(name).or_default();
            if !entry.observers.iter().any(|o| Arc::ptr_eq(o, observer)) {
                entry.observers.push(Arc::clone(observer));
                // Sorted on insertion rather than at every activity: the list
                // changes rarely and is walked several times per turn of the loop.
                entry.observers.sort_by_key(|o| o.order());
            }
        }
        self.wake();
    }

    pub fn remove_observer(&self, observer: &Arc<Observer>, mode: &str) {
        let mut owner = observer.owner.lock().unwrap_or_else(|e| e.into_inner());
        self.note_common(mode, |common| {
            common.observers.retain(|o| !Arc::ptr_eq(o, observer));
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = modes.get_mut(&name) {
                entry.observers.retain(|o| !Arc::ptr_eq(o, observer));
            }
        }
        let common = self
            .common
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .observers
            .iter()
            .any(|o| Arc::ptr_eq(o, observer));
        let explicit = self
            .modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|mode| mode.observers.iter().any(|o| Arc::ptr_eq(o, observer)));
        if !common && !explicit {
            *owner = Weak::new();
        }
    }

    pub fn contains_observer(&self, observer: &Arc<Observer>, mode: &str) -> bool {
        let modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
        self.names(mode).iter().any(|name| {
            modes
                .get(name)
                .is_some_and(|m| m.observers.iter().any(|o| Arc::ptr_eq(o, observer)))
        })
    }

    /// Add `mode` to the set `kCFRunLoopCommonModes` stands for.
    ///
    /// As CoreFoundation does, the mode also gets everything already added under
    /// the alias: AppKit makes its modal and tracking modes common after a toolkit
    /// may have scheduled its timers and sources, and those still have to fire
    /// while a modal session runs.
    pub fn add_common_mode(self: &Arc<Self>, mode: &str) {
        if mode == COMMON_MODES {
            return;
        }
        let (sources, timers, observers) = {
            let mut common = self.common.lock().unwrap_or_else(|e| e.into_inner());
            if common.names.iter().any(|name| name == mode) {
                return;
            }
            common.names.push(mode.to_string());
            let items = &common.items;
            (
                items.sources.clone(),
                items.timers.clone(),
                items.observers.clone(),
            )
        };
        for source in &sources {
            self.add_source(source, mode);
        }
        for timer in &timers {
            self.add_timer(timer, mode);
        }
        for observer in &observers {
            self.add_observer(observer, mode);
        }
        let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
        modes.entry(mode.to_string()).or_default();
    }

    /// Whether the loop is asleep waiting for something to happen.
    pub fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
    }

    /// Tell every observer of `what` in `mode` that it has happened.
    ///
    /// Copied out from under the lock for [`RunLoop::contents`]' reason: an
    /// observer's callback is entitled to add and remove observers, and Qt's does.
    fn observe(&self, mode: &str, what: u64) {
        let observers: Vec<Arc<Observer>> = {
            let modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            let mut all: Vec<Arc<Observer>> = self
                .names(mode)
                .iter()
                .filter_map(|name| modes.get(name))
                .flat_map(|m| m.observers.iter().cloned())
                .collect();
            all.sort_by_key(|o| o.order());
            all
        };
        for observer in &observers {
            observer.fire(what);
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
    }

    /// Interrupt a loop that is waiting, from any thread.
    pub fn wake(&self) {
        let (lock, condition) = &self.waker;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        condition.notify_all();
    }

    /// Whether `mode` has anything at all to service.
    ///
    /// `CFRunLoopRunInMode` on an empty mode returns immediately rather than
    /// waiting out its timeout: a loop with no sources is one nothing can ever
    /// wake, and sleeping in it is indistinguishable from a hang.
    pub fn is_empty(&self, mode: &str) -> bool {
        let modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
        self.names(mode).iter().all(|name| {
            modes.get(name).is_none_or(|m| {
                m.sources.iter().all(|s| !s.is_valid()) && m.timers.iter().all(|t| !t.is_valid())
            })
        })
    }

    /// Everything `mode` holds, copied out so the lock is not held across a
    /// callback.
    ///
    /// A callback is entitled to add or remove sources - `[NSApp run]`'s does,
    /// every frame - and holding the lock across one is a deadlock the first
    /// time it happens.
    fn contents(&self, mode: &str) -> (Vec<Arc<Source>>, Vec<Arc<Timer>>) {
        let modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
        let mut sources = Vec::new();
        let mut timers = Vec::new();
        for name in self.names(mode) {
            if let Some(entry) = modes.get(&name) {
                sources.extend(entry.sources.iter().cloned());
                timers.extend(entry.timers.iter().cloned());
            }
        }
        (sources, timers)
    }

    /// When the soonest valid timer in `mode` is due, if any is.
    pub fn next_timer(&self, mode: &str) -> Option<Instant> {
        self.contents(mode).1.iter().filter_map(|t| t.due()).min()
    }

    /// Run `mode` for at most `seconds`, as `CFRunLoopRunInMode` does.
    pub fn run_in_mode(&self, mode: &str, seconds: f64, return_after_source: bool) -> i32 {
        /// Pops the mode [`RunLoop::run_in_mode`] pushed, on every way out.
        struct Running<'a>(&'a Mutex<Vec<String>>);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
            }
        }
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(mode.to_string());
        let _running = Running(&self.running);
        self.stopped.store(false, Ordering::Release);
        if self.is_finished(mode) {
            return result::FINISHED;
        }
        self.observe(mode, activity::ENTRY);
        let deadline =
            timeout_duration(seconds).and_then(|duration| Instant::now().checked_add(duration));
        let services_main_queue = self.services_main_queue(mode);
        loop {
            if self.stopped.swap(false, Ordering::AcqRel) {
                self.observe(mode, activity::EXIT);
                return result::STOPPED;
            }
            if self.is_finished(mode) {
                self.observe(mode, activity::EXIT);
                return result::FINISHED;
            }

            let now = Instant::now();
            let (sources, timers) = self.contents(mode);
            let mut handled = false;
            crate::socket::poll();
            self.observe(mode, activity::BEFORE_TIMERS);
            // A fired timer is not a handled *source*: `returnAfterSourceHandled`
            // concerns sources alone, and a loop whose timer is always due (tao's
            // `ControlFlow::Poll`) must still reach `BeforeWaiting`, where toolkits
            // drain the work other threads queued for them.
            for timer in &timers {
                timer.fire(now);
            }
            self.observe(mode, activity::BEFORE_SOURCES);
            for source in &sources {
                handled |= source.fire();
            }
            handled |= self.run_blocks(mode);
            if services_main_queue {
                handled |= darwin::dispatch::queue::drain_main();
            }
            if handled && return_after_source {
                self.observe(mode, activity::EXIT);
                return result::HANDLED_SOURCE;
            }
            if let Some(deadline) = deadline
                && Instant::now() >= deadline
            {
                self.observe(mode, activity::EXIT);
                return result::TIMED_OUT;
            }
            // In CoreFoundation `___CFRunLoopRun`, handling a version-0 source
            // or run-loop block switches the iteration into poll mode: it skips
            // `BeforeWaiting` / `AfterWaiting` and checks immediately for the
            // next ready source instead of sleeping until the timer or deadline.
            if handled {
                continue;
            }

            // Sleep until the next timer, the deadline, or a wake-up - whichever
            // comes first. A loop that spun here would be a busy wait in every
            // program that idles, which is most of them.
            let next_timer = timers.iter().filter_map(|t| t.due()).min();
            let wait_until = [next_timer, deadline]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_millis(50));
            // `BeforeWaiting` is the activity a toolkit does its own work in, so it
            // is announced before the sleep and `AfterWaiting` after it - and an
            // observer that signals a source from here is why the sleep may end up
            // being no sleep at all.
            self.observe(mode, activity::BEFORE_WAITING);
            self.waiting.store(true, Ordering::Release);
            self.wait_until(wait_until);
            self.waiting.store(false, Ordering::Release);
            self.observe(mode, activity::AFTER_WAITING);
        }
    }

    /// Whether a run in `mode` services the main dispatch queue, as the main
    /// thread's loop does in its common modes. That makes the mode never empty:
    /// the queue is a source another thread can always add work to.
    fn services_main_queue(&self, mode: &str) -> bool {
        let is_main = MAIN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|main| std::ptr::eq(Arc::as_ptr(main), self));
        // SAFETY: no arguments; answers about the calling thread.
        is_main
            && unsafe { darwin::pthread::main_np() } != 0
            && !darwin::dispatch::queue::servicing_main()
            && self
                .common
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .names
                .iter()
                .any(|name| name == mode)
    }

    fn wait_until(&self, deadline: Instant) {
        let (lock, condition) = &self.waker;
        let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *woken {
            *woken = false;
            return;
        }
        let timeout = deadline.saturating_duration_since(Instant::now());
        let (mut woken, _) = condition
            .wait_timeout(woken, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *woken = false;
    }

    pub fn is_finished(&self, mode: &str) -> bool {
        if self.services_main_queue(mode) || !self.is_empty(mode) {
            return false;
        }
        !self
            .blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(modes, _)| modes.iter().any(|wanted| self.includes(wanted, mode)))
    }

    fn remove_invalid_observers(&self) {
        self.common
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .observers
            .retain(|o| o.is_valid());
        for mode in self
            .modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            mode.observers.retain(|o| o.is_valid());
        }
    }

    fn remove_invalid_timers(&self) {
        self.common
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .timers
            .retain(|t| t.is_valid());
        for mode in self
            .modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            mode.timers.retain(|t| t.is_valid());
        }
    }
}

/// Build an observer.
pub fn new_observer(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    info: usize,
) -> Arc<Observer> {
    new_observer_with_context(
        activities,
        repeats,
        order,
        callback,
        ObserverContext::borrowed(info),
    )
}

pub fn new_observer_with_context(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    context: ObserverContext,
) -> Arc<Observer> {
    observe(
        activities,
        repeats,
        order,
        callback,
        context,
        OwnedBlock::NONE,
    )
}

/// Build an observer and keep its copied block alive.
pub fn new_observer_owning(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    info: usize,
    handler: OwnedBlock,
) -> Arc<Observer> {
    observe(
        activities,
        repeats,
        order,
        callback,
        ObserverContext::borrowed(info),
        handler,
    )
}

fn observe(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    mut context: ObserverContext,
    handler: OwnedBlock,
) -> Arc<Observer> {
    if let Some(retain) = context.retain {
        context.info =
            unsafe { darwin::call_as_darwin!(retain(context.info as *const c_void)) } as usize;
    }
    let observer = Arc::new(Observer {
        activities,
        repeats,
        order,
        callback,
        context: Mutex::new(context),
        valid: AtomicBool::new(true),
        _handler: handler,
        firing: AtomicBool::new(false),
        owner: Mutex::new(Weak::new()),
    });
    note(Arc::as_ptr(&observer));
    observer
}

/// Build a version-0 source.
pub fn new_source(perform: Option<Perform>, info: usize) -> Arc<Source> {
    make_source(perform, info, None)
}

/// Build a version-0 source that fires only on a thread `affinity` accepts,
/// staying signalled until one runs its loop.
///
/// For work that belongs to one thread, on a loop more than one thread may run.
pub fn new_source_with_affinity(
    perform: Perform,
    info: usize,
    affinity: fn(usize) -> bool,
) -> Arc<Source> {
    make_source(Some(perform), info, Some(affinity))
}

fn make_source(
    perform: Option<Perform>,
    info: usize,
    affinity: Option<fn(usize) -> bool>,
) -> Arc<Source> {
    let source = Arc::new(Source {
        signalled: AtomicBool::new(false),
        perform,
        info,
        affinity,
        valid: AtomicBool::new(true),
    });
    note(Arc::as_ptr(&source));
    source
}

// Opaque Arc references need their type and ownership operations before isa access.
#[derive(Clone, Copy)]
struct Handle {
    kind: TypeId,
    retain: unsafe fn(usize),
    release: unsafe fn(usize),
    count: unsafe fn(usize) -> usize,
}

static HANDLES: Mutex<BTreeMap<usize, Handle>> = Mutex::new(BTreeMap::new());

/// Record a handle before it is handed to the C world.
pub fn note<T: 'static>(handle: *const T) {
    unsafe fn retain<T>(handle: usize) {
        unsafe { Arc::increment_strong_count(handle as *const T) };
    }
    unsafe fn release<T>(handle: usize) {
        unsafe { Arc::decrement_strong_count(handle as *const T) };
    }
    unsafe fn count<T>(handle: usize) -> usize {
        let arc = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(handle as *const T) });
        Arc::strong_count(&arc)
    }
    HANDLES.lock().unwrap_or_else(|e| e.into_inner()).insert(
        handle as usize,
        Handle {
            kind: TypeId::of::<T>(),
            retain: retain::<T>,
            release: release::<T>,
            count: count::<T>,
        },
    );
    // Run loops, sources and timers are CoreFoundation references even though
    // this implementation represents them as Rust allocations without an
    // Objective-C isa. Make the shared retain/release path recognize them too;
    // otherwise Darwin mistakes them for host CF objects and forwards them to
    // Apple's CoreFoundation.
    crate::base::note_opaque(handle.cast());
}

/// Whether `handle` is a `T` this module handed out.
pub fn is_noted<T: 'static>(handle: usize) -> bool {
    HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .is_some_and(|entry| entry.kind == TypeId::of::<T>())
}

fn handle(object: CFTypeRef) -> Option<Handle> {
    HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(object as usize))
        .copied()
}

pub unsafe fn retain_handle(object: CFTypeRef) -> bool {
    let Some(entry) = handle(object) else {
        return false;
    };
    unsafe { (entry.retain)(object as usize) };
    true
}

pub unsafe fn release_handle(object: CFTypeRef) -> bool {
    let Some(entry) = handle(object) else {
        return false;
    };
    unsafe { (entry.release)(object as usize) };
    true
}

pub unsafe fn handle_count(object: CFTypeRef) -> Option<usize> {
    handle(object).map(|entry| unsafe { (entry.count)(object as usize) })
}

fn forget<T>(object: &T) {
    let address = (object as *const T).cast();
    HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(address as usize));
    crate::base::forget_opaque(address);
}

impl Drop for Source {
    fn drop(&mut self) {
        forget(self);
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        forget(self);
    }
}
impl Drop for Observer {
    fn drop(&mut self) {
        self.invalidate();
        forget(self);
    }
}
impl Drop for RunLoop {
    fn drop(&mut self) {
        forget(self);
    }
}

/// Build a timer, first due `after` from now and repeating every `interval`.
pub fn new_timer(
    after: Duration,
    interval: Option<Duration>,
    callback: Option<TimerCallback>,
    info: usize,
) -> Arc<Timer> {
    new_timer_owning(after, interval, callback, info, OwnedBlock::NONE)
}

/// [`new_timer`], keeping `handler` alive for as long as the timer is.
pub fn new_timer_owning(
    after: Duration,
    interval: Option<Duration>,
    callback: Option<TimerCallback>,
    info: usize,
    handler: OwnedBlock,
) -> Arc<Timer> {
    let timer = Arc::new(Timer {
        next: Mutex::new(Instant::now() + after),
        interval,
        original_interval: AtomicU64::new(
            interval.map_or(0.0, |value| value.as_secs_f64()).to_bits(),
        ),
        tolerance: AtomicU64::new(0),
        callback,
        info,
        valid: AtomicBool::new(true),
        _handler: handler,
        owner: Mutex::new(Weak::new()),
        firing: AtomicBool::new(false),
    });
    note(Arc::as_ptr(&timer));
    timer
}

/// The main thread's, which `CFRunLoopGetMain` answers from any thread.
static MAIN: Mutex<Option<Arc<RunLoop>>> = Mutex::new(None);
static WORKERS: Mutex<BTreeMap<u64, Arc<RunLoop>>> = Mutex::new(BTreeMap::new());
const LOOP_CACHE: usize = 10;
const LOOP_FINALIZER: usize = 11;
const LOOP_FINALIZATION_PASSES: usize = 3;

/// This thread's run loop, made if it has none.
///
/// The main thread's is the one [`main`] answers, whoever asked for it first.
/// "First caller" is not the main thread: Unity's joystick thread asks for its
/// own loop before the main thread does, and main-loop timers then fired there.
pub fn current() -> Arc<RunLoop> {
    let cached = crate::tsd::get(LOOP_CACHE);
    if cached != 0 && is_noted::<RunLoop>(cached) {
        // The thread dictionary, main root, or active finalizer owns the cache.
        let cached =
            std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(cached as *const RunLoop) });
        return Arc::clone(&cached);
    }
    let loop_ = if unsafe { darwin::pthread::main_np() } != 0 {
        main()
    } else {
        let thread = unsafe { darwin::pthread::handle::pthread_self() };
        Arc::clone(
            WORKERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(thread)
                .or_insert_with(fresh),
        )
    };
    crate::tsd::set(LOOP_CACHE, Arc::as_ptr(&loop_) as usize, None);
    if crate::tsd::get(LOOP_FINALIZER) == 0 {
        crate::tsd::set(
            LOOP_FINALIZER,
            LOOP_FINALIZATION_PASSES,
            Some(finalize_loop),
        );
    }
    loop_
}

pub fn is_current(loop_: CFTypeRef) -> bool {
    if loop_.is_null() {
        return false;
    }
    let cached = crate::tsd::get(LOOP_CACHE);
    if cached != 0 {
        return cached == loop_ as usize;
    }
    if unsafe { darwin::pthread::main_np() } != 0 {
        MAIN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|main| Arc::as_ptr(main).cast() == loop_)
    } else {
        let thread = unsafe { darwin::pthread::handle::pthread_self() };
        WORKERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&thread)
            .is_some_and(|current| Arc::as_ptr(current).cast() == loop_)
    }
}

unsafe extern "C" fn finalize_loop(remaining: *mut c_void) {
    if remaining as usize > 1 {
        crate::tsd::set(LOOP_FINALIZER, remaining as usize - 1, Some(finalize_loop));
        return;
    }
    let thread = unsafe { darwin::pthread::handle::pthread_self() };
    let retired = WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&thread);
    if let Some(loop_) = retired {
        loop_.release_counterpart();
        loop_.remove_all_sources();
        crate::tsd::retire(Arc::into_raw(loop_).cast());
    }
}

/// The main thread's run loop, made if nothing has asked for it yet.
pub fn main() -> Arc<RunLoop> {
    let mut made = false;
    let main = Arc::clone(
        MAIN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| {
                made = true;
                fresh()
            }),
    );
    if made {
        // Outside the lock: the hook runs at once, and it asks for this loop.
        darwin::dispatch::queue::set_main_wake_hook(wake_main);
    }
    main
}

/// Work sent to the main queue ends the main loop's wait, as the queue's port
/// does on a Mac.
fn wake_main() {
    main().wake();
}

fn fresh() -> Arc<RunLoop> {
    let loop_ = Arc::new(RunLoop::new());
    note(Arc::as_ptr(&loop_));
    loop_
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn dynamic_destructors_keep_the_original_loop_until_framework_finalization() {
        use std::sync::atomic::AtomicUsize;
        static CHECKS: AtomicUsize = AtomicUsize::new(0);
        struct Probe {
            key: darwin::tls::key::Key,
            loop_: usize,
            passes: usize,
        }
        unsafe extern "C" fn inspect(pointer: *mut c_void) {
            let mut probe = unsafe { Box::from_raw(pointer.cast::<Probe>()) };
            assert_eq!(Arc::as_ptr(&current()) as usize, probe.loop_);
            CHECKS.fetch_add(1, Ordering::SeqCst);
            probe.passes += 1;
            if probe.passes < darwin::tls::key::DESTRUCTOR_ITERATIONS {
                let key = probe.key;
                assert_eq!(key.set(Box::into_raw(probe).cast()), 0);
            }
        }
        CHECKS.store(0, Ordering::SeqCst);
        let key = darwin::tls::key::Key::create(Some(inspect)).unwrap();
        std::thread::spawn(move || {
            let loop_ = current();
            let probe = Box::into_raw(Box::new(Probe {
                key,
                loop_: Arc::as_ptr(&loop_) as usize,
                passes: 0,
            }));
            assert_eq!(key.set(probe.cast()), 0);
        })
        .join()
        .unwrap();
        assert_eq!(
            CHECKS.load(Ordering::SeqCst),
            darwin::tls::key::DESTRUCTOR_ITERATIONS
        );
        assert_eq!(key.delete(), 0);
    }

    #[test]
    fn negative_timeouts_poll_and_native_unlimited_values_stay_unlimited() {
        for value in [-1.0, -0.0, 0.0, f64::NEG_INFINITY] {
            assert_eq!(timeout_duration(value), Some(Duration::ZERO));
        }
        for value in [f64::NAN, f64::INFINITY, FINITE_TIMEOUT_LIMIT + 1.0] {
            assert_eq!(timeout_duration(value), None);
        }
        assert_eq!(
            timeout_duration(FINITE_TIMEOUT_LIMIT),
            Some(Duration::from_secs(504_911_232))
        );
        let loop_ = Arc::new(RunLoop::new());
        loop_.add_source(&new_source(None, 0), DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, -100.0, false),
            result::TIMED_OUT
        );
    }

    #[test]
    fn observers_alone_do_not_keep_a_mode_alive() {
        let loop_ = Arc::new(RunLoop::new());
        let observer = new_observer(activity::BEFORE_TIMERS, true, 0, None, 0);
        loop_.add_observer(&observer, DEFAULT_MODE);
        assert!(loop_.is_finished(DEFAULT_MODE));
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.0, false),
            result::FINISHED
        );
    }

    #[test]
    fn observer_invalidation_drops_mode_ownership_and_its_context_once() {
        use crate::api;
        use std::sync::atomic::AtomicUsize;
        struct Counts {
            retained: AtomicUsize,
            released: AtomicUsize,
            fired: AtomicUsize,
        }
        unsafe extern "C" fn retain(info: *const c_void) -> *const c_void {
            unsafe { &*info.cast::<Counts>() }
                .retained
                .fetch_add(1, Ordering::SeqCst);
            info
        }
        unsafe extern "C" fn release(info: *const c_void) {
            unsafe { &*info.cast::<Counts>() }
                .released
                .fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn fire(observer: CFTypeRef, _activity: u64, info: *mut c_void) {
            assert_eq!(unsafe { api::CFRunLoopObserverIsValid(observer) }, 1);
            unsafe { &*info.cast::<Counts>() }
                .fired
                .fetch_add(1, Ordering::SeqCst);
            unsafe { api::CFRunLoopObserverInvalidate(observer) };
        }
        let counts = Counts {
            retained: AtomicUsize::new(0),
            released: AtomicUsize::new(0),
            fired: AtomicUsize::new(0),
        };
        let loop_ = current();
        let source = new_source(None, 0);
        loop_.add_source(&source, DEFAULT_MODE);
        let context = api::CFRunLoopObserverContext {
            version: 0,
            info: (&counts as *const Counts).cast_mut().cast(),
            retain: Some(retain),
            release: Some(release),
            copy_description: None,
        };
        unsafe {
            let observer = api::CFRunLoopObserverCreate(
                std::ptr::null(),
                activity::BEFORE_TIMERS,
                0,
                1isize << 40,
                Some(fire),
                &context,
            );
            assert_eq!(counts.retained.load(Ordering::SeqCst), 1);
            assert_eq!(api::CFRunLoopObserverGetOrder(observer), 1isize << 40);
            api::CFRetain(observer);
            assert_eq!(api::CFGetRetainCount(observer), 2);
            let pool = objc::arc::pool_push();
            api::CFAutorelease(observer);
            objc::arc::pool_pop(pool);
            assert_eq!(api::CFGetRetainCount(observer), 1);
            let mode = crate::base::interned_name(DEFAULT_MODE) as CFTypeRef;
            api::CFRunLoopAddObserver(Arc::as_ptr(&loop_).cast(), observer, mode);
            assert_eq!(api::CFGetRetainCount(observer), 2);
            loop_.run_in_mode(DEFAULT_MODE, 0.0, false);
            assert_eq!(counts.fired.load(Ordering::SeqCst), 1);
            assert_eq!(counts.released.load(Ordering::SeqCst), 1);
            assert_eq!(api::CFGetRetainCount(observer), 1);
            let mut context: api::CFRunLoopObserverContext = std::mem::zeroed();
            api::CFRunLoopObserverGetContext(observer, &mut context);
            assert!(context.info.is_null());
            api::CFRunLoopObserverInvalidate(observer);
            api::CFRelease(observer);
            assert!(!is_noted::<Observer>(observer as usize));
            assert_eq!(counts.released.load(Ordering::SeqCst), 1);
        }
        loop_.remove_source(&source, DEFAULT_MODE);
    }
    use std::sync::atomic::AtomicUsize;

    /// A counter and a pair of callbacks, per test.
    ///
    /// Per test rather than shared: the suite runs them on several threads at
    /// once, and one counter between them makes every assertion here depend on
    /// which other test happened to be running.
    macro_rules! counter {
        () => {{
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            unsafe extern "C" fn source(_info: *mut c_void) {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
            unsafe extern "C" fn timer(_timer: CFTypeRef, _info: *mut c_void) {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
            (
                || CALLS.load(Ordering::SeqCst),
                source as Perform,
                timer as TimerCallback,
            )
        }};
    }

    /// Unity's joystick thread asks for its own loop before the main thread
    /// asks for anything, and main-loop timers then fired on it.
    #[test]
    fn another_threads_loop_is_never_the_main_one() {
        // Neither the harness's thread nor a spawned one is the main thread.
        let theirs = std::thread::spawn(current).join().unwrap();
        let main = main();
        assert!(!Arc::ptr_eq(&main, &theirs));
        assert!(!Arc::ptr_eq(&main, &current()));
        assert!(Arc::ptr_eq(&main, &super::main()));
    }

    #[test]
    fn moving_a_timer_earlier_wakes_its_waiting_run_loop() {
        let (calls, _, callback) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let timer = new_timer(Duration::from_secs(30), None, Some(callback), 0);
        loop_.add_timer(&timer, DEFAULT_MODE);
        // Start without the pending wake from adding the timer.
        *loop_.waker.0.lock().unwrap() = false;
        let runner = Arc::clone(&loop_);
        let worker = std::thread::spawn(move || runner.run_in_mode(DEFAULT_MODE, 2.0, false));
        let timeout = Instant::now() + Duration::from_secs(1);
        while !loop_.is_waiting() && Instant::now() < timeout {
            std::thread::yield_now();
        }
        assert!(loop_.is_waiting());
        timer.set_next(Instant::now());
        assert_eq!(worker.join().unwrap(), result::FINISHED);
        assert_eq!(calls(), 1);
    }

    #[test]
    fn a_signalled_source_is_serviced_and_a_quiet_one_is_not() {
        let (calls, perform, _) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(Some(perform), 0);
        loop_.add_source(&source, DEFAULT_MODE);

        // Nothing signalled: the loop waits out its timeout and says so.
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.01, true),
            result::TIMED_OUT
        );
        assert_eq!(calls(), 0);

        source.signal();
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 1.0, true),
            result::HANDLED_SOURCE
        );
        assert_eq!(calls(), 1);
        // Signalled once, serviced once: the flag is cleared by the firing.
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.01, true),
            result::TIMED_OUT
        );
        assert_eq!(calls(), 1);
    }

    /// A thread parked in its loop and woken by signalling a source that has no
    /// callback gets its run back, as it does on a Mac.
    #[test]
    fn a_signalled_source_without_a_callback_ends_the_run() {
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(None, 0);
        loop_.add_source(&source, DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.01, true),
            result::TIMED_OUT
        );

        let woken = Arc::clone(&loop_);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            source.signal();
            woken.wake();
        });
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 10.0, true),
            result::HANDLED_SOURCE
        );
        waker.join().unwrap();
    }

    #[test]
    fn the_next_timer_is_the_soonest_valid_one_in_the_mode() {
        let (_, _, tick) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        assert_eq!(loop_.next_timer(DEFAULT_MODE), None, "nothing scheduled");

        let soon = new_timer(Duration::from_secs(10), None, Some(tick), 0);
        let later = new_timer(Duration::from_secs(20), None, Some(tick), 0);
        loop_.add_timer(&later, DEFAULT_MODE);
        loop_.add_timer(&soon, DEFAULT_MODE);
        let due = soon.due().expect("a valid timer is due");
        assert_eq!(loop_.next_timer(DEFAULT_MODE), Some(due));
        assert_eq!(loop_.next_timer("other"), None, "another mode is not asked");

        soon.invalidate();
        assert_eq!(loop_.next_timer(DEFAULT_MODE), later.due());
    }

    /// A counter that also records which activities it was told about.
    macro_rules! observer_counter {
        () => {{
            static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
            unsafe extern "C" fn observe(_observer: CFTypeRef, what: u64, _info: *mut c_void) {
                SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(what);
            }
            (
                || SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                observe as ObserverCallback,
            )
        }};
    }

    /// The activities a turn of the loop announces, in order. This is the contract
    /// an event dispatcher built on observers depends on.
    #[test]
    fn a_turn_of_the_loop_announces_its_activities_in_order() {
        let (seen, observe) = observer_counter!();
        let loop_ = Arc::new(RunLoop::new());
        loop_.add_source(&new_source(None, 0), DEFAULT_MODE);
        let observer = new_observer(
            activity::ENTRY
                | activity::BEFORE_TIMERS
                | activity::BEFORE_SOURCES
                | activity::BEFORE_WAITING
                | activity::AFTER_WAITING
                | activity::EXIT,
            true,
            0,
            Some(observe),
            0,
        );
        loop_.add_observer(&observer, DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.01, false),
            result::TIMED_OUT,
            "the quiet source keeps the mode active"
        );
        let seen = seen();
        assert_eq!(
            seen.first(),
            Some(&activity::ENTRY),
            "entry first: {seen:?}"
        );
        assert_eq!(seen.last(), Some(&activity::EXIT), "exit last: {seen:?}");
        let first_turn: Vec<u64> = seen
            .iter()
            .copied()
            .skip(1)
            .take_while(|a| *a != activity::EXIT)
            .take(4)
            .collect();
        assert_eq!(
            first_turn,
            [
                activity::BEFORE_TIMERS,
                activity::BEFORE_SOURCES,
                activity::BEFORE_WAITING,
                activity::AFTER_WAITING
            ],
            "{seen:?}"
        );
    }

    /// A one-shot observer fires once however many turns the loop takes, and an
    /// invalidated one does not fire at all.
    #[test]
    fn a_one_shot_observer_fires_once_and_an_invalid_one_never() {
        let (seen, observe) = observer_counter!();
        let loop_ = Arc::new(RunLoop::new());
        loop_.add_source(&new_source(None, 0), DEFAULT_MODE);
        let once = new_observer(activity::BEFORE_WAITING, false, 0, Some(observe), 0);
        loop_.add_observer(&once, DEFAULT_MODE);
        loop_.run_in_mode(DEFAULT_MODE, 0.03, false);
        assert_eq!(seen().len(), 1, "a one-shot observer fires once");
        assert!(!once.is_valid(), "and is spent");

        let never = new_observer(activity::BEFORE_WAITING, true, 0, Some(observe), 0);
        never.invalidate();
        loop_.add_observer(&never, DEFAULT_MODE);
        loop_.run_in_mode(DEFAULT_MODE, 0.03, false);
        assert_eq!(seen().len(), 1, "an invalidated observer is not called");
    }

    /// Lower order runs first, which is the whole of what `order` promises.
    #[test]
    fn observers_run_in_order() {
        static ORDER: Mutex<Vec<i32>> = Mutex::new(Vec::new());
        unsafe extern "C" fn first(_o: CFTypeRef, _w: u64, _i: *mut c_void) {
            ORDER.lock().unwrap_or_else(|e| e.into_inner()).push(1);
        }
        unsafe extern "C" fn second(_o: CFTypeRef, _w: u64, _i: *mut c_void) {
            ORDER.lock().unwrap_or_else(|e| e.into_inner()).push(2);
        }
        let loop_ = Arc::new(RunLoop::new());
        loop_.add_source(&new_source(None, 0), DEFAULT_MODE);
        // Added high-order first, so the ordering cannot come from insertion.
        let high = new_observer(
            activity::ENTRY,
            false,
            10,
            Some(second as ObserverCallback),
            0,
        );
        let low = new_observer(
            activity::ENTRY,
            false,
            -10,
            Some(first as ObserverCallback),
            0,
        );
        loop_.add_observer(&high, DEFAULT_MODE);
        loop_.add_observer(&low, DEFAULT_MODE);
        loop_.run_in_mode(DEFAULT_MODE, 0.0, false);
        assert_eq!(
            ORDER.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
            [1, 2]
        );
    }

    /// An empty mode returns at once rather than sleeping: a loop nothing can
    /// wake is indistinguishable from a hang.
    #[test]
    fn an_empty_mode_finishes_immediately() {
        let loop_ = Arc::new(RunLoop::new());
        let started = Instant::now();
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 30.0, false),
            result::FINISHED
        );
        assert!(started.elapsed() < Duration::from_secs(1), "it waited");
    }

    #[test]
    fn a_repeating_timer_fires_more_than_once_and_stops_when_invalidated() {
        let (calls, _, callback) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let timer = new_timer(
            Duration::from_millis(1),
            Some(Duration::from_millis(1)),
            Some(callback),
            0,
        );
        loop_.add_timer(&timer, DEFAULT_MODE);
        loop_.run_in_mode(DEFAULT_MODE, 0.05, false);
        let fired = calls();
        assert!(fired >= 2, "a repeating timer fired {fired} times");

        timer.invalidate();
        // With nothing valid left, the mode is empty.
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 1.0, false),
            result::FINISHED
        );
        assert_eq!(calls(), fired, "it fired after invalidation");
    }

    /// A one-shot timer fires once and invalidates itself.
    #[test]
    fn a_one_shot_timer_fires_once() {
        let (calls, _, callback) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let timer = new_timer(Duration::from_millis(1), None, Some(callback), 0);
        loop_.add_timer(&timer, DEFAULT_MODE);
        loop_.run_in_mode(DEFAULT_MODE, 0.05, false);
        assert_eq!(calls(), 1);
        assert!(!timer.is_valid());
    }

    /// Signalled from another thread while the loop is idle: the wake-up is what
    /// makes this finish in milliseconds rather than at the end of the timeout.
    #[test]
    fn a_source_signalled_from_another_thread_wakes_the_loop() {
        let (calls, perform, _) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(Some(perform), 0);
        loop_.add_source(&source, DEFAULT_MODE);

        let waker = Arc::clone(&loop_);
        let signal = Arc::clone(&source);
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            signal.signal();
            waker.wake();
        });
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 30.0, true),
            result::HANDLED_SOURCE
        );
        assert_eq!(calls(), 1);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "it slept the timeout out"
        );
    }

    /// `CFRunLoopStop` from inside a callback ends the loop.
    #[test]
    fn stopping_from_inside_a_callback_returns_stopped() {
        static LOOP: Mutex<Option<Arc<RunLoop>>> = Mutex::new(None);
        unsafe extern "C" fn stop_it(_info: *mut c_void) {
            if let Some(l) = LOOP.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                l.stop();
            }
        }
        let loop_ = Arc::new(RunLoop::new());
        *LOOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&loop_));
        let source = new_source(Some(stop_it), 0);
        loop_.add_source(&source, DEFAULT_MODE);
        source.signal();
        assert_eq!(loop_.run_in_mode(DEFAULT_MODE, 5.0, false), result::STOPPED);
        *LOOP.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A source added to the common modes is run by the default one.
    #[test]
    fn the_common_modes_alias_reaches_the_default_mode() {
        let (calls, perform, _) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(Some(perform), 0);
        loop_.add_source(&source, COMMON_MODES);
        source.signal();
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 1.0, true),
            result::HANDLED_SOURCE
        );
        assert_eq!(calls(), 1);
    }

    /// A mode made common later still runs what was added under the alias
    /// before, and a mode that is not common does not.
    #[test]
    fn a_mode_made_common_later_gets_what_the_alias_already_holds() {
        let (calls, perform, _) = counter!();
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(Some(perform), 0);
        loop_.add_source(&source, COMMON_MODES);
        source.signal();
        assert_eq!(
            loop_.run_in_mode("Private", 0.0, true),
            result::FINISHED,
            "a mode outside the common set holds nothing"
        );

        loop_.add_common_mode("Modal");
        assert_eq!(
            loop_.run_in_mode("Modal", 1.0, true),
            result::HANDLED_SOURCE
        );
        assert_eq!(calls(), 1);

        loop_.remove_source(&source, COMMON_MODES);
        assert_eq!(loop_.run_in_mode("Modal", 0.0, true), result::FINISHED);
        assert_eq!(loop_.run_in_mode(DEFAULT_MODE, 0.0, true), result::FINISHED);
    }

    /// tao runs `ControlFlow::Poll` with a timer that is always due and drains
    /// work other threads queued for it from `BeforeWaiting`. A fired timer is not
    /// a handled source, so a run that returns after one must still get there.
    #[test]
    fn a_due_timer_does_not_end_a_return_after_source_run_early() {
        thread_local! {
            static SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "C" fn observer(_: CFTypeRef, what: u64, _: *mut c_void) {
            if what == activity::BEFORE_WAITING {
                SEEN.with(|s| s.set(s.get() + 1));
            }
        }
        unsafe extern "C" fn timer_cb(_: CFTypeRef, _: *mut c_void) {}
        let loop_ = Arc::new(RunLoop::new());
        loop_.add_observer(
            &new_observer(activity::BEFORE_WAITING, true, 0, Some(observer), 0),
            DEFAULT_MODE,
        );
        loop_.add_timer(
            &new_timer(
                Duration::ZERO,
                Some(Duration::from_millis(1)),
                Some(timer_cb),
                0,
            ),
            DEFAULT_MODE,
        );
        loop_.run_in_mode(DEFAULT_MODE, 0.01, true);
        assert!(SEEN.with(|s| s.get()) > 0);
    }

    #[test]
    fn a_self_resignalling_source_drains_without_sleeping_or_before_waiting() {
        static SOURCE: Mutex<Option<Arc<Source>>> = Mutex::new(None);
        static LOOP: Mutex<Option<Arc<RunLoop>>> = Mutex::new(None);
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        static WAITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

        unsafe extern "C" fn observer(_: CFTypeRef, what: u64, _: *mut c_void) {
            if what == activity::BEFORE_WAITING {
                WAITS.fetch_add(1, Ordering::SeqCst);
            }
        }
        unsafe extern "C" fn perform(_: *mut c_void) {
            let next = COUNT.fetch_add(1, Ordering::SeqCst) + 1;
            if next < 250 {
                if let Some(source) = SOURCE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    source.signal();
                }
            } else if let Some(loop_) = LOOP.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                loop_.stop();
            }
        }

        COUNT.store(0, Ordering::SeqCst);
        WAITS.store(0, Ordering::SeqCst);
        let loop_ = Arc::new(RunLoop::new());
        let source = new_source(Some(perform), 0);
        *SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&source));
        *LOOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&loop_));
        loop_.add_observer(
            &new_observer(activity::BEFORE_WAITING, true, 0, Some(observer), 0),
            DEFAULT_MODE,
        );
        loop_.add_source(&source, DEFAULT_MODE);
        source.signal();

        let started = Instant::now();
        assert_eq!(loop_.run_in_mode(DEFAULT_MODE, 5.0, false), result::STOPPED);
        assert_eq!(COUNT.load(Ordering::SeqCst), 250);
        assert_eq!(WAITS.load(Ordering::SeqCst), 0);
        assert!(started.elapsed() < Duration::from_secs(1));
        *SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *LOOP.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
