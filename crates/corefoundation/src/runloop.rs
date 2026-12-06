use std::any::TypeId;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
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
    /// The wakers of the loops it was added to, for [`Source::deliver`].
    loops: Mutex<Vec<Weak<Waker>>>,
}

/// What ends a loop's wait: a flag, set before the condition is notified.
type Waker = (Mutex<bool>, Condvar);

fn wake(waker: &Waker) {
    let (lock, condition) = waker;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    condition.notify_all();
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

    /// Signal the source and wake every loop it is in, as a message arriving
    /// on a version-1 source's port does; a version-0 source's signal alone
    /// leaves waking to its owner.
    pub fn deliver(&self) {
        self.signal();
        let loops = self.loops.lock().unwrap_or_else(|e| e.into_inner());
        for waker in loops.iter().filter_map(Weak::upgrade) {
            wake(&waker);
        }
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
            unsafe { perform(self.info as *mut c_void) };
        }
        true
    }
}

pub struct Timer {
    next: Mutex<Instant>,
    interval: Option<Duration>,
    callback: Option<TimerCallback>,
    info: usize,
    valid: AtomicBool,
    /// `CFRunLoopTimerSetTolerance`'s seconds, as `f64` bits. Only a hint:
    /// firing on time is always within it.
    tolerance: AtomicU64,
    /// The block a `...WithHandler` creation copied, released with the timer.
    _handler: OwnedBlock,
    _context: Option<Arc<dyn Send + Sync>>,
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
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    /// The `info` word the timer was created with.
    pub fn info(&self) -> usize {
        self.info
    }

    pub fn tolerance(&self) -> f64 {
        f64::from_bits(self.tolerance.load(Ordering::Relaxed))
    }

    /// A negative tolerance is no tolerance, as Apple's clamps it.
    pub fn set_tolerance(&self, seconds: f64) {
        self.tolerance
            .store(seconds.max(0.0).to_bits(), Ordering::Relaxed);
    }

    /// The repeat interval in seconds, or zero for a one-shot - which is how
    /// Apple's reports one, and what a caller testing "does this repeat" reads.
    pub fn interval_seconds(&self) -> f64 {
        self.interval.map_or(0.0, |i| i.as_secs_f64())
    }

    /// Move the next fire date, as `CFRunLoopTimerSetNextFireDate` does.
    ///
    /// A deadline already past fires on the next turn of the loop rather than
    /// being refused: that is what a caller asking for "now" means.
    pub fn set_next(&self, when: Instant) {
        *self.next.lock().unwrap_or_else(|e| e.into_inner()) = when;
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
            if !self.is_valid() || now < *next {
                return false;
            }
            match self.interval {
                Some(interval) => *next = now + interval,
                None => {
                    self.valid.store(false, Ordering::Release);
                }
            }
        }
        let Some(callback) = self.callback else {
            return false;
        };
        let handle = Arc::as_ptr(self) as CFTypeRef;
        // SAFETY: `callback` is a `void (*)(CFRunLoopTimerRef, void *)` the
        // creator supplied, and `info` is the pointer it asked for.
        unsafe { callback(handle, self.info as *mut c_void) };
        true
    }
}

/// `CFRunLoopObserverCallBack`.
pub type ObserverCallback = unsafe extern "C" fn(CFTypeRef, u64, *mut c_void);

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
    info: usize,
    valid: AtomicBool,
    _handler: OwnedBlock,
    _context: Option<Arc<dyn Send + Sync>>,
}

// SAFETY: as [`Source`].
unsafe impl Send for Observer {}
unsafe impl Sync for Observer {}

impl Observer {
    pub fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    pub fn order(&self) -> isize {
        self.order
    }

    /// Call the callback if this observer asked about `what`.
    ///
    /// A one-shot observer is invalidated *before* the callback, so that a callback
    /// which re-adds it gets an observer that fires again rather than one already
    /// spent.
    fn fire(self: &Arc<Observer>, what: u64) {
        if !self.is_valid() || self.activities & what == 0 {
            return;
        }
        if !self.repeats {
            self.valid.store(false, Ordering::Release);
        }
        let Some(callback) = self.callback else {
            return;
        };
        let handle = Arc::as_ptr(self) as CFTypeRef;
        // SAFETY: `callback` is a
        // `void (*)(CFRunLoopObserverRef, CFRunLoopActivity, void *)` the creator
        // supplied, and `info` is the pointer it asked to be given back.
        unsafe { callback(handle, what, self.info as *mut c_void) };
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
    /// Persistent CF ownership: the thread's loop, plus CFRetain and scoped
    /// holds such as an external callback registration. Temporary Rust Arc
    /// clones for delivery are not CF retains.
    retains: AtomicUsize,
    /// Explicit CFRetain calls, independent of holds owned by Rust guards.
    guest_retains: AtomicUsize,
    /// Set only by the public main-loop getters, not by implicit main-loop use.
    main_published: AtomicBool,
    modes: Mutex<BTreeMap<String, Mode>>,
    /// What `kCFRunLoopCommonModes` stands for: the modes in the set, and every
    /// item added under the alias, which a mode joining the set later receives.
    ///
    /// Never held while `modes` is locked by the same call.
    common: Mutex<Common>,
    stopped: AtomicBool,
    waker: Arc<Waker>,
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
}

pub const DEFAULT_MODE: &str = "kCFRunLoopDefaultMode";
pub const COMMON_MODES: &str = "kCFRunLoopCommonModes";

pub mod result {
    pub const FINISHED: i32 = 1;
    pub const STOPPED: i32 = 2;
    pub const TIMED_OUT: i32 = 3;
    pub const HANDLED_SOURCE: i32 = 4;
}

impl RunLoop {
    fn new() -> RunLoop {
        RunLoop {
            retains: AtomicUsize::new(1),
            guest_retains: AtomicUsize::new(0),
            main_published: AtomicBool::new(false),
            modes: Mutex::new(BTreeMap::new()),
            common: Mutex::new(Common {
                names: vec![DEFAULT_MODE.to_string()],
                items: Mode::default(),
            }),
            stopped: AtomicBool::new(false),
            waker: Arc::new((Mutex::new(false), Condvar::new())),
            waiting: AtomicBool::new(false),
            running: Mutex::new(Vec::new()),
            blocks: Mutex::new(Vec::new()),
        }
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
        let mut loops = source.loops.lock().unwrap_or_else(|e| e.into_inner());
        loops.retain(|waker| waker.strong_count() != 0);
        if !loops
            .iter()
            .any(|waker| std::ptr::eq(waker.as_ptr(), &*self.waker))
        {
            loops.push(Arc::downgrade(&self.waker));
        }
        drop(loops);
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

    pub fn add_timer(&self, timer: &Arc<Timer>, mode: &str) {
        self.note_common(mode, |common| {
            if timer.is_valid() && !common.timers.iter().any(|t| Arc::ptr_eq(t, timer)) {
                common.timers.push(Arc::clone(timer));
            }
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            // A common-mode promotion can hold an old snapshot while a
            // cancellation invalidates and removes this timer.
            if !timer.is_valid() {
                break;
            }
            let entry = modes.entry(name).or_default();
            if !entry.timers.iter().any(|t| Arc::ptr_eq(t, timer)) {
                entry.timers.push(Arc::clone(timer));
            }
        }
        self.wake();
    }

    pub fn remove_timer(&self, timer: &Arc<Timer>, mode: &str) {
        self.note_common(mode, |common| {
            common.timers.retain(|t| !Arc::ptr_eq(t, timer));
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = modes.get_mut(&name) {
                entry.timers.retain(|t| !Arc::ptr_eq(t, timer));
            }
        }
    }

    pub fn add_observer(&self, observer: &Arc<Observer>, mode: &str) {
        self.note_common(mode, |common| {
            if observer.is_valid() && !common.observers.iter().any(|o| Arc::ptr_eq(o, observer)) {
                common.observers.push(Arc::clone(observer));
            }
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if !observer.is_valid() {
                break;
            }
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
        self.note_common(mode, |common| {
            common.observers.retain(|o| !Arc::ptr_eq(o, observer));
        });
        for name in self.names(mode) {
            let mut modes = self.modes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = modes.get_mut(&name) {
                entry.observers.retain(|o| !Arc::ptr_eq(o, observer));
            }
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
    pub fn add_common_mode(&self, mode: &str) {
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
        wake(&self.waker);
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

    /// Whether a mode can be entered. As in CoreFoundation, an observer
    /// sees an active turn but is not itself a reason to run the mode.
    pub fn can_run_mode(&self, mode: &str) -> bool {
        self.has_work(mode, self.services_main_queue(mode))
    }

    fn has_work(&self, mode: &str, services_main_queue: bool) -> bool {
        services_main_queue || !self.is_empty(mode) || self.has_queued_blocks(mode)
    }

    fn has_queued_blocks(&self, mode: &str) -> bool {
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(modes, _)| modes.iter().any(|name| name == mode))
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
        let services_main_queue = self.services_main_queue(mode);
        // Apple's CFRunLoopRunSpecific does not enter an empty mode. An
        // observer must not receive ENTRY or EXIT if the loop never started.
        if !self.has_work(mode, services_main_queue) {
            return result::FINISHED;
        }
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
        self.observe(mode, activity::ENTRY);
        let deadline = match seconds.is_finite() && seconds >= 0.0 {
            true => Instant::now().checked_add(Duration::from_secs_f64(seconds.min(1e9))),
            false => None,
        };

        loop {
            if self.stopped.swap(false, Ordering::AcqRel) {
                self.observe(mode, activity::EXIT);
                return result::STOPPED;
            }
            if !self.has_work(mode, services_main_queue) {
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
            // A one-shot timer or observer may have removed the last item in
            // this mode. Do not sleep until the (possibly distant) deadline
            // when the mode has nothing left to wait for.
            if !self.has_work(mode, services_main_queue) {
                self.observe(mode, activity::EXIT);
                return result::FINISHED;
            }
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
            && self
                .common
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .names
                .iter()
                .any(|name| name == mode)
    }

    fn wait_until(&self, deadline: Instant) {
        let (lock, condition) = &*self.waker;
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
}

/// One published retain on a run loop, together with the Arc that keeps it
/// live. Borrow or clone the Arc for short-lived work; neither modifies CF's
/// reference count. Creating a second guard is a second CF ownership claim.
pub struct RetainedRunLoop(Arc<RunLoop>);

impl RetainedRunLoop {
    pub fn new(loop_: Arc<RunLoop>) -> Self {
        loop_.retains.fetch_add(1, Ordering::Relaxed);
        Self(loop_)
    }

    pub fn as_arc(&self) -> &Arc<RunLoop> {
        &self.0
    }
}

impl Drop for RetainedRunLoop {
    fn drop(&mut self) {
        self.0.retains.fetch_sub(1, Ordering::Relaxed);
    }
}

fn run_loop_handle(pointer: CFTypeRef) -> Option<*const RunLoop> {
    is_noted::<RunLoop>(pointer as usize).then_some(pointer.cast())
}

/// # Safety
///
/// The caller has a live CF object, including borrowed RunLoop Get results.
pub(crate) unsafe fn cf_retain(pointer: CFTypeRef) {
    let Some(pointer) = run_loop_handle(pointer) else {
        return;
    };
    // SAFETY: this live handle originated at Arc::as_ptr; the new C ownership
    // reference keeps it live even after the canonical TLS reference drops.
    unsafe { Arc::increment_strong_count(pointer) };
    let loop_ = unsafe { &*pointer };
    loop_.retains.fetch_add(1, Ordering::Relaxed);
    loop_.guest_retains.fetch_add(1, Ordering::Release);
}

/// # Safety
///
/// A live CF object. A run-loop release may consume a prior CFRetain only,
/// not the loop's canonical thread owner or another framework's Rust guard.
pub(crate) unsafe fn cf_release(pointer: CFTypeRef) {
    let Some(pointer) = run_loop_handle(pointer) else {
        return;
    };
    let loop_ = unsafe { &*pointer };
    if consume_guest_retain(loop_) {
        loop_.retains.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: this consumes one C reference counted by CFRetain.
        unsafe { Arc::decrement_strong_count(pointer) };
    }
}

fn consume_guest_retain(loop_: &RunLoop) -> bool {
    let mut count = loop_.guest_retains.load(Ordering::Acquire);
    while count > 0 {
        match loop_.guest_retains.compare_exchange_weak(
            count,
            count - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(now) => count = now,
        }
    }
    false
}

/// # Safety
///
/// The caller owns a CFRetain reference to the live run loop, or is passing
/// another opaque handle that was not made here.
pub(crate) unsafe fn cf_autorelease(object: CFTypeRef) {
    let Some(pointer) = run_loop_handle(object) else {
        return;
    };
    if !consume_guest_retain(unsafe { &*pointer }) {
        return;
    }
    // Transfer the existing logical retain to an Objective-C pool carrier.
    // Only the pool now owns its Arc; another CFRelease cannot consume it.
    let held = RetainedRunLoop(unsafe { Arc::from_raw(pointer) });
    static CARRIER: OnceLock<&'static objc::class::Class> = OnceLock::new();
    let carrier = *CARRIER.get_or_init(|| {
        crate::boxed::register::<RetainedRunLoop>(c"RosemaryCFRunLoopAutorelease", None, false)
    });
    objc::arc::autorelease(crate::boxed::make(carrier, held).cast_mut());
}

/// # Safety
///
/// The caller has a live CF object.
pub(crate) unsafe fn cf_retain_count(pointer: CFTypeRef) -> Option<isize> {
    let pointer = run_loop_handle(pointer)?;
    let loop_ = unsafe { &*pointer };
    if loop_.main_published.load(Ordering::Acquire) {
        // The immortal main CFRunLoop's native 64-bit retain-count sentinel.
        // Still balance explicit C/RAII references, including ones taken
        // before publication, rather than pinning those Arc references too.
        return Some(((1_i64 << 60) - 1) as isize);
    }
    // Short-lived Rust snapshots can still keep a borrowed object live after
    // a thread's final permanent owner releases it.
    Some(loop_.retains.load(Ordering::Relaxed).max(1) as isize)
}

/// Build an observer.
pub fn new_observer(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    info: usize,
) -> Arc<Observer> {
    new_observer_owning(activities, repeats, order, callback, info, OwnedBlock::NONE)
}

/// [`new_observer`], keeping `handler` alive for as long as the observer is.
pub fn new_observer_owning(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    info: usize,
    handler: OwnedBlock,
) -> Arc<Observer> {
    build_observer(activities, repeats, order, callback, info, handler, None)
}

/// Keep a framework-owned callback context alive through the observer's last
/// delivery, including a delivery whose loop already took a snapshot.
pub fn new_ordered_observer<T: Send + Sync + 'static>(
    activities: u64,
    order: isize,
    callback: ObserverCallback,
    context: Arc<T>,
) -> Arc<Observer> {
    build_observer(
        activities,
        false,
        order,
        Some(callback),
        Arc::as_ptr(&context) as usize,
        OwnedBlock::NONE,
        Some(context),
    )
}

fn build_observer(
    activities: u64,
    repeats: bool,
    order: isize,
    callback: Option<ObserverCallback>,
    info: usize,
    handler: OwnedBlock,
    context: Option<Arc<dyn Send + Sync>>,
) -> Arc<Observer> {
    let observer = Arc::new(Observer {
        activities,
        repeats,
        order,
        callback,
        info,
        valid: AtomicBool::new(true),
        _handler: handler,
        _context: context,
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
        loops: Mutex::new(Vec::new()),
    });
    note(Arc::as_ptr(&source));
    source
}

/// Every run loop, source and timer this module made, and which of the three it
/// is.
///
/// These are the one family of CoreFoundation handles that is *not* an object
/// with an isa - a `CFRunLoopSourceRef` here is a leaked `Arc` - so nothing
/// about the pointer says what it points at, and the isa check
/// [`crate::foreign`] uses cannot be asked. It has to be asked of something: a
/// program under the builtin frameworks still gets sources from Apple's own
/// libraries, IOKit's notification port among them, and one of those read as a
/// [`Source`] turns a field of a structure this crate did not lay out into the
/// callback the loop then calls.
static HANDLES: Mutex<BTreeMap<usize, TypeId>> = Mutex::new(BTreeMap::new());

/// Record a handle before it is handed to the C world.
pub fn note<T: 'static>(handle: *const T) {
    HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle as usize, TypeId::of::<T>());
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
        == Some(&TypeId::of::<T>())
}

fn forget<T>(reference: &T) {
    let address = std::ptr::from_ref(reference) as usize;
    HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&address);
    crate::base::forget_opaque(address as CFTypeRef);
}

impl Drop for Observer {
    fn drop(&mut self) {
        forget(self);
    }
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
    build_timer(after, interval, callback, info, handler, None)
}

/// Keep a framework-owned callback context alive through the timer's last
/// delivery, even if the callback removes the timer from its loop.
pub fn new_timer_with_context<T: Send + Sync + 'static>(
    after: Duration,
    interval: Option<Duration>,
    callback: TimerCallback,
    context: Arc<T>,
) -> Arc<Timer> {
    build_timer(
        after,
        interval,
        Some(callback),
        Arc::as_ptr(&context) as usize,
        OwnedBlock::NONE,
        Some(context),
    )
}

fn build_timer(
    after: Duration,
    interval: Option<Duration>,
    callback: Option<TimerCallback>,
    info: usize,
    handler: OwnedBlock,
    context: Option<Arc<dyn Send + Sync>>,
) -> Arc<Timer> {
    let timer = Arc::new(Timer {
        next: Mutex::new(Instant::now() + after),
        interval,
        callback,
        info,
        valid: AtomicBool::new(true),
        tolerance: AtomicU64::new(0),
        _handler: handler,
        _context: context,
    });
    note(Arc::as_ptr(&timer));
    timer
}

thread_local! {
    /// This thread's run loop, made on the first `CFRunLoopGetCurrent`.
    static CURRENT: std::cell::OnceCell<Current> = const { std::cell::OnceCell::new() };
}

struct Current {
    loop_: Arc<RunLoop>,
    /// Main has its permanent owner in MAIN, not a second one here.
    worker: bool,
}

impl Drop for Current {
    fn drop(&mut self) {
        if self.worker {
            self.loop_.retains.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The main thread's, which `CFRunLoopGetMain` answers from any thread.
static MAIN: Mutex<Option<Arc<RunLoop>>> = Mutex::new(None);

/// This thread's run loop, made if it has none.
///
/// The main thread's is the one [`main`] answers, whoever asked for it first.
/// "First caller" is not the main thread: Unity's joystick thread asks for its
/// own loop before the main thread does, and main-loop timers then fired there.
pub fn current() -> Arc<RunLoop> {
    // SAFETY: no arguments; answers from thread ids.
    let on_main = || unsafe { darwin::pthread::main_np() } != 0;
    CURRENT
        .try_with(|cell| {
            let current = cell.get_or_init(|| {
                let worker = !on_main();
                let loop_ = if worker { fresh() } else { main() };
                Current { loop_, worker }
            });
            Arc::clone(&current.loop_)
        })
        .unwrap_or_else(|_| {
            // Asked from a destructor as the thread exits - a guest's `atexit`
            // handler, say - when this thread's slot is already gone. The
            // pointer the caller gets must stay valid, so a loop made now is
            // kept for the rest of the process.
            match on_main() {
                true => main(),
                false => {
                    let loop_ = fresh();
                    std::mem::forget(Arc::clone(&loop_));
                    loop_
                }
            }
        })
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

/// Publish the main loop, as CFRunLoopGetMain and +[NSRunLoop mainRunLoop]
/// do. Internal loop users and the public current getters leave its retain
/// count ordinary until an actual public main getter is called.
pub fn main_for_guest() -> Arc<RunLoop> {
    let loop_ = main();
    loop_.main_published.store(true, Ordering::Release);
    loop_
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
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_public_main_getter_marks_main_immortal_but_balances_existing_retains() {
        const CHILD: &str = "ROSEMARY_TEST_CF_MAIN_PUBLICATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // A main getter marks this process's loop forever. Run in an
            // isolated child so the order of XCTest-like fixtures cannot
            // accidentally establish or erase the before state.
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runloop::tests::the_public_main_getter_marks_main_immortal_but_balances_existing_retains",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        crate::bootstrap();
        use crate::api::{CFAutorelease, CFGetRetainCount, CFRelease, CFRetain, CFRunLoopGetMain};
        let main = main();
        let original = Arc::as_ptr(&main).cast();
        let baseline = Arc::strong_count(&main);
        unsafe {
            assert_eq!(CFGetRetainCount(original), 1);
            CFRetain(original);
            assert_eq!(CFGetRetainCount(original), 2);
            assert_eq!(Arc::strong_count(&main), baseline + 1);
            assert_eq!(CFRunLoopGetMain(), original);
            let immortal = ((1_i64 << 60) - 1) as isize;
            assert_eq!(CFGetRetainCount(original), immortal);
            CFRelease(original);
            assert_eq!(Arc::strong_count(&main), baseline);
            let pool = objc::arc::pool_push();
            CFAutorelease(CFRetain(original));
            assert_eq!(Arc::strong_count(&main), baseline + 1);
            assert_eq!(CFGetRetainCount(original), immortal);
            objc::arc::pool_pop(pool);
            assert_eq!(Arc::strong_count(&main), baseline);
        }
    }

    #[test]
    fn autoreleasing_a_retained_run_loop_drops_only_the_pools_reference() {
        use crate::api::{
            CFAutorelease, CFGetRetainCount, CFRelease, CFRetain, CFRunLoopGetCurrent,
        };
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        // SAFETY: this test owns each CFRetain until it is handed to the pool
        // or released below. The worker's original borrowed reference lives.
        unsafe {
            let handle = CFRunLoopGetCurrent();
            let base = CFGetRetainCount(handle);
            CFRetain(handle);
            assert_eq!(CFAutorelease(handle), handle);
            CFRetain(handle);
            assert_eq!(CFGetRetainCount(handle), base + 2);
            CFRelease(handle);
            assert_eq!(CFGetRetainCount(handle), base + 1);
            objc::arc::pool_pop(pool);
            assert_eq!(CFGetRetainCount(handle), base);
        }
    }

    #[test]
    fn cf_and_framework_retains_are_counted_but_temporary_arc_snapshots_are_not() {
        use crate::api::{CFGetRetainCount, CFRelease, CFRetain, CFRunLoopGetCurrent};
        let (handle, registration) = std::thread::spawn(|| unsafe {
            let handle = CFRunLoopGetCurrent();
            let snapshot = current();
            let duplicate_snapshot = Arc::clone(&snapshot);
            assert_eq!(CFGetRetainCount(handle), 1);
            let registration = RetainedRunLoop::new(snapshot);
            assert_eq!(CFGetRetainCount(handle), 2);
            assert_eq!(CFRetain(handle), handle);
            assert_eq!(CFGetRetainCount(handle), 3);
            drop(duplicate_snapshot);
            assert_eq!(CFGetRetainCount(handle), 3);
            (handle as usize, registration)
        })
        .join()
        .unwrap();
        let pointer = handle as CFTypeRef;
        assert!(is_noted::<RunLoop>(handle));
        // The worker is gone; guest and framework references retain it until
        // they are independently released from this other thread.
        assert_eq!(unsafe { CFGetRetainCount(pointer) }, 2);
        drop(registration);
        assert_eq!(unsafe { CFGetRetainCount(pointer) }, 1);
        unsafe { CFRelease(pointer) };
        assert!(!is_noted::<RunLoop>(handle));
    }

    #[test]
    fn a_mode_returns_finished_after_its_last_timer_fires_without_a_pending_wakeup() {
        let loop_ = RunLoop::new();
        let timer = new_timer(Duration::ZERO, None, None, 0);
        loop_.add_timer(&timer, "TimerOnly");
        // Model another turn having already consumed the registration wake.
        *loop_.waker.0.lock().unwrap() = false;
        assert_eq!(
            loop_.run_in_mode("TimerOnly", 0.05, false),
            result::FINISHED,
        );
    }

    #[test]
    fn a_stale_common_mode_snapshot_cannot_reattach_invalidated_items() {
        let loop_ = RunLoop::new();
        let timer = new_timer(Duration::ZERO, None, None, 0);
        let observer = new_observer(activity::BEFORE_TIMERS, false, 0, None, 0);
        loop_.add_timer(&timer, COMMON_MODES);
        loop_.add_observer(&observer, COMMON_MODES);
        let (old_timer, old_observer) = {
            let mut common = loop_.common.lock().unwrap();
            // Same order as add_common_mode: publish the name and retain a
            // snapshot before leaving the common-mode lock.
            common.names.push("Tracking".into());
            (
                Arc::clone(&common.items.timers[0]),
                Arc::clone(&common.items.observers[0]),
            )
        };
        timer.invalidate();
        observer.invalidate();
        loop_.remove_timer(&timer, COMMON_MODES);
        loop_.remove_observer(&observer, COMMON_MODES);
        loop_.add_timer(&old_timer, "Tracking");
        loop_.add_observer(&old_observer, "Tracking");
        drop(old_timer);
        drop(old_observer);
        assert_eq!(Arc::strong_count(&timer), 1);
        assert_eq!(Arc::strong_count(&observer), 1);
    }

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
            "the mode has an unsignalled source to wait on"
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

    #[test]
    fn an_observer_only_runs_when_a_source_or_timer_opens_its_mode() {
        let (seen, observe) = observer_counter!();
        let loop_ = Arc::new(RunLoop::new());
        let observer = new_observer(activity::ENTRY | activity::EXIT, true, 0, Some(observe), 0);
        loop_.add_observer(&observer, DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.05, false),
            result::FINISHED
        );
        assert!(seen().is_empty());

        let timer = new_timer(Duration::from_secs(60), None, None, 0);
        loop_.add_timer(&timer, DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.0, false),
            result::TIMED_OUT
        );
        assert_eq!(seen(), [activity::ENTRY, activity::EXIT]);
        loop_.remove_timer(&timer, DEFAULT_MODE);
        assert_eq!(
            loop_.run_in_mode(DEFAULT_MODE, 0.05, false),
            result::FINISHED
        );
        assert_eq!(seen(), [activity::ENTRY, activity::EXIT]);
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
}
