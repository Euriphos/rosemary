//! `CATransaction`: nested groups of layer changes, one stack per thread.
//!
//! Layer changes here apply as they are made and nothing animates implicitly,
//! so transactions group settings and callbacks while layer changes are applied.

use std::cell::{OnceCell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;

use corefoundation::{base::CFTypeRef, runloop};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::class_methods;

/// `+animationDuration`'s default.
const DEFAULT_DURATION: f64 = 0.25;

/// QuartzCore's commit order differs from the values of CATransactionPhase.
const POST_COMMIT_PHASE: usize = 5;
const COMMIT_PHASES: [usize; 6] = [4, 0, 3, 1, 2, POST_COMMIT_PHASE];
const COMMIT_OBSERVER_ORDER: i32 = 2_000_000;

/// An owned `void (^)(void)` block.
struct Callback(Id);

impl Callback {
    fn copy(block: Id) -> Option<Self> {
        if block.is_null() {
            return None;
        }
        let copied = darwin::call_as_darwin!(objc::block::copy(block));
        (!copied.is_null()).then(|| Self(copied))
    }

    fn call(&self) {
        // SAFETY: this block was copied from a transaction callback setter.
        unsafe {
            if let Some(invoke) = objc::block::invoke(self.0) {
                let call: unsafe extern "C" fn(Id) = std::mem::transmute(invoke);
                darwin::call_as_darwin!(call(self.0));
            }
        }
    }

    fn complete_on_main(self) {
        unsafe extern "C" fn complete(context: *mut c_void) {
            let pool = objc::arc::pool_push();
            // SAFETY: this is the unique owner passed to the main queue below.
            let callback = unsafe { Box::from_raw(context.cast::<Callback>()) };
            callback.call();
            drop(callback);
            objc::arc::pool_pop(pool);
        }

        use darwin::dispatch::queue;
        // SAFETY: the main queue owns this copied block until `complete` runs.
        unsafe {
            queue::async_f(
                queue::main_queue(),
                Box::into_raw(Box::new(self)) as u64,
                complete as *const () as u64,
            );
        }
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        darwin::call_as_darwin!(objc::block::release(self.0));
    }
}

/// One level of the stack. A setting left unset is the enclosing level's, as
/// Core Animation looks a key up from the innermost transaction outwards.
#[derive(Default)]
struct Transaction {
    /// Opened by a setter with nothing begun, rather than by `+begin`.
    implicit: bool,
    disable_actions: Option<bool>,
    duration: Option<f64>,
    /// Unset inherits; an explicitly nil block masks the enclosing level.
    completion: Option<Option<Callback>>,
}

#[derive(Default)]
struct State {
    /// The innermost transaction last.
    stack: Vec<Transaction>,
    /// Commit handlers belong to the outermost transaction.
    handlers: [Vec<Callback>; COMMIT_PHASES.len()],
    active_phase: Option<usize>,
    flush_pending: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static COMMIT_OBSERVER: OnceCell<Arc<runloop::Observer>> = const { OnceCell::new() };
}

/// The innermost transaction, opening the implicit one if nothing is begun.
fn with_current<T>(f: impl FnOnce(&mut Transaction) -> T) -> Option<T> {
    let (answer, implicit) = STATE
        .try_with(|state| {
            let mut state = state.borrow_mut();
            if state.stack.is_empty() {
                state.stack.push(Transaction {
                    implicit: true,
                    ..Transaction::default()
                });
            }
            let implicit = state.stack[0].implicit;
            (f(state.stack.last_mut().expect("just pushed")), implicit)
        })
        .ok()?;
    if implicit {
        observe_implicit_commit();
    }
    Some(answer)
}

/// The innermost value of a setting, or `default` if no level set it.
fn lookup<T>(setting: impl Fn(&Transaction) -> Option<T>, default: T) -> T {
    STATE
        .try_with(|state| state.borrow().stack.iter().rev().find_map(setting))
        .ok()
        .flatten()
        .unwrap_or(default)
}

unsafe extern "C" fn begin(_class: Id, _sel: Sel) {
    let _ = STATE.try_with(|state| state.borrow_mut().stack.push(Transaction::default()));
}

/// Run callbacks after returning the thread-local borrow, including release
/// helpers that can themselves call transaction methods.
fn commit_innermost() {
    let Ok((outermost, nested)) = STATE.try_with(|state| {
        let mut state = state.borrow_mut();
        match state.stack.len() {
            0 => (false, None),
            1 if state.active_phase.is_some() => (false, None),
            1 => {
                state.active_phase = Some(0);
                (true, None)
            }
            _ => (false, state.stack.pop()),
        }
    }) else {
        return;
    };
    if let Some(done) = nested {
        if let Some(callback) = done.completion.flatten() {
            callback.complete_on_main();
        }
        if STATE.with(|state| state.borrow().flush_pending) {
            commit_implicit();
        }
        return;
    }
    if !outermost {
        return;
    }
    let mut committed = Vec::new();
    for (position, phase) in COMMIT_PHASES.into_iter().enumerate() {
        let callbacks = STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.active_phase = Some(position);
            if phase == POST_COMMIT_PHASE {
                // The submitted settings are no longer visible to these
                // handlers. Their setters get a transient level of their own.
                committed = std::mem::take(&mut state.stack);
            }
            std::mem::take(&mut state.handlers[phase])
        });
        // QuartzCore prepends new handlers to its list for the phase.
        for callback in callbacks.into_iter().rev() {
            callback.call();
        }
    }
    let transient = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.active_phase = None;
        state.flush_pending = false;
        std::mem::take(&mut state.stack)
    });
    // A post-commit setter cannot change what was submitted or schedule a new
    // completion; drop its block outside the state borrow.
    drop(transient);
    for level in committed.into_iter().rev() {
        if let Some(callback) = level.completion.flatten() {
            callback.complete_on_main();
        }
    }
}

unsafe extern "C" fn commit(_class: Id, _sel: Sel) {
    commit_innermost();
}

fn commit_implicit() {
    let ready = STATE.try_with(|state| {
        let mut state = state.borrow_mut();
        if state.active_phase.is_some() || !state.stack.first().is_some_and(|root| root.implicit) {
            return false;
        }
        state.flush_pending = state.stack.len() > 1;
        !state.flush_pending
    });
    if matches!(ready, Ok(true)) {
        commit_innermost();
    }
}

unsafe extern "C" fn flush(_class: Id, _sel: Sel) {
    commit_implicit();
}

unsafe extern "C" fn commit_observer(_observer: CFTypeRef, _activity: u32, _info: *mut c_void) {
    let pool = objc::arc::pool_push();
    commit_implicit();
    objc::arc::pool_pop(pool);
}

fn observe_implicit_commit() {
    let loop_ = runloop::current();
    let _ = COMMIT_OBSERVER.try_with(|slot| {
        let observer = slot.get_or_init(|| {
            let observer = runloop::new_passive_observer(
                runloop::activity::BEFORE_WAITING | runloop::activity::EXIT,
                true,
                COMMIT_OBSERVER_ORDER,
                commit_observer,
                0,
            );
            loop_.add_observer(&observer, runloop::COMMON_MODES);
            observer
        });
        if let Some(mode) = loop_
            .current_mode()
            .filter(|mode| mode != runloop::DEFAULT_MODE)
        {
            loop_.add_observer(observer, &mode);
        }
    });
}

unsafe extern "C" fn add_commit_handler(_class: Id, _sel: Sel, block: Id, phase: i32) -> u8 {
    let Some(position) = COMMIT_PHASES
        .iter()
        .position(|&value| value as i32 == phase)
    else {
        return 0;
    };
    // A handler targeting a phase we've passed can still be saved for the
    // next transaction. Registration from phase 2 reports success for those
    // callbacks; earlier phases report NO even though they retain the block.
    let admission = |state: &State| match state.active_phase {
        None => Some(true),
        Some(active) if active == position => None,
        // QuartzCore raises CATransaction here. A native guest cannot unwind
        // a host IMP, so refuse the late registration instead.
        Some(active) if COMMIT_PHASES[active] == 2 => (phase != 5).then_some(true),
        Some(active) => Some(active < position),
    };
    if block.is_null()
        || STATE
            .try_with(|state| admission(&state.borrow()))
            .ok()
            .flatten()
            .is_none()
    {
        return 0;
    }
    let Some(callback) = Callback::copy(block) else {
        return 0;
    };
    // A copy helper may enter CATransaction, so check the phase again after it.
    let mut callback = Some(callback);
    let accepted = STATE
        .try_with(|state| {
            let mut state = state.borrow_mut();
            let accepted = admission(&state)?;
            state.handlers[phase as usize].push(callback.take().expect("copied callback"));
            // Registering a handler does not itself open a transaction level.
            Some((
                accepted,
                state.stack.first().is_some_and(|root| root.implicit),
            ))
        })
        .ok()
        .flatten();
    let Some((accepted, implicit)) = accepted else {
        return 0;
    };
    if implicit {
        observe_implicit_commit();
    }
    u8::from(accepted)
}

unsafe extern "C" fn disable_actions(_class: Id, _sel: Sel) -> u8 {
    u8::from(lookup(|t| t.disable_actions, false))
}

unsafe extern "C" fn set_disable_actions(_class: Id, _sel: Sel, flag: u8) {
    let _ = with_current(|t| t.disable_actions = Some(flag != 0));
}

unsafe extern "C" fn animation_duration(_class: Id, _sel: Sel) -> f64 {
    lookup(|t| t.duration, DEFAULT_DURATION)
}

unsafe extern "C" fn set_animation_duration(_class: Id, _sel: Sel, duration: f64) {
    let _ = with_current(|t| t.duration = Some(duration));
}

fn completion_value() -> Option<Id> {
    lookup(
        |t| {
            t.completion
                .as_ref()
                .map(|block| Some(block.as_ref().map_or(std::ptr::null_mut(), |block| block.0)))
        },
        None,
    )
}

/// The borrowed block, or nil, from the innermost level specifying a value.
unsafe extern "C" fn completion_block(_class: Id, _sel: Sel) -> Id {
    completion_value().unwrap_or(std::ptr::null_mut())
}

/// Replacing or clearing a continuation releases this level's claim to it.
/// Without any animations retaining it, that queues its block immediately.
unsafe extern "C" fn set_completion_block(_class: Id, _sel: Sel, block: Id) {
    if completion_value() == Some(block) {
        return;
    }
    let mut block = Callback::copy(block);
    let previous = with_current(|t| t.completion.replace(block.take()));
    if let Some(previous) = previous.flatten().flatten() {
        previous.complete_on_main();
    }
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"CATransaction").expect("declared before its methods");
    class_methods!(class, {
        "begin" => begin, c"v16@0:8";
        "commit" => commit, c"v16@0:8";
        "flush" => flush, c"v16@0:8";
        "disableActions" => disable_actions, c"c16@0:8";
        "setDisableActions:" => set_disable_actions, c"v20@0:8c16";
        "animationDuration" => animation_duration, c"d16@0:8";
        "setAnimationDuration:" => set_animation_duration, c"v24@0:8d16";
        "addCommitHandler:forPhase:" => add_commit_handler, c"c28@0:8@?16i24";
        "completionBlock" => completion_block, c"@?16@0:8";
        "setCompletionBlock:" => set_completion_block, c"v24@0:8@?16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Trace {
        calls: Mutex<Vec<u8>>,
        copies: AtomicUsize,
        disposals: AtomicUsize,
    }

    impl Trace {
        fn calls(&self) -> Vec<u8> {
            self.calls.lock().unwrap().clone()
        }

        fn copies(&self) -> usize {
            self.copies.load(Ordering::Relaxed)
        }

        fn disposals(&self) -> usize {
            self.disposals.load(Ordering::Relaxed)
        }
    }

    #[repr(C)]
    struct Descriptor {
        reserved: usize,
        size: usize,
        copy: unsafe extern "C" fn(*mut c_void, *const c_void),
        dispose: unsafe extern "C" fn(*mut c_void),
    }

    #[repr(C)]
    struct Literal {
        isa: *const objc::class::Class,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(Id),
        descriptor: &'static Descriptor,
        trace: Arc<Trace>,
        label: u8,
    }

    impl Literal {
        fn new(trace: &Arc<Trace>, label: u8, invoke: unsafe extern "C" fn(Id)) -> Self {
            let stack = objc::class::lookup(c"__NSStackBlock__").unwrap();
            Self {
                isa: objc::class::ptr(stack),
                flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
                reserved: 0,
                invoke,
                descriptor: &DESCRIPTOR,
                trace: Arc::clone(trace),
                label,
            }
        }

        fn id(&mut self) -> Id {
            (self as *mut Self).cast()
        }
    }

    static DESCRIPTOR: Descriptor = Descriptor {
        reserved: 0,
        size: size_of::<Literal>(),
        copy: count_copy,
        dispose: count_disposal,
    };

    unsafe extern "C" fn count_copy(dest: *mut c_void, source: *const c_void) {
        // SAFETY: the source is the Literal this descriptor belongs to.
        let trace = unsafe { &(*source.cast::<Literal>()).trace };
        trace.copies.fetch_add(1, Ordering::Relaxed);
        // SAFETY: libclosure byte-copied the capture. Give the copy its own
        // Arc without dropping those bytes as though they owned a reference.
        unsafe { (&raw mut (*dest.cast::<Literal>()).trace).write(Arc::clone(trace)) };
    }

    unsafe extern "C" fn count_disposal(block: *mut c_void) {
        // Read a transaction setting from the release helper to exercise the
        // same reentrancy as a compiler-generated capture destructor.
        unsafe { disable_actions(std::ptr::null_mut(), objc::sel::get("disableActions")) };
        // SAFETY: the block is the Literal this descriptor belongs to.
        let trace = unsafe { &(*block.cast::<Literal>()).trace };
        trace.disposals.fetch_add(1, Ordering::Relaxed);
        unsafe { std::ptr::drop_in_place(&raw mut (*block.cast::<Literal>()).trace) };
    }

    unsafe extern "C" fn record(block: Id) {
        // SAFETY: the caller passes this Literal as its hidden block argument.
        let literal = unsafe { &*block.cast::<Literal>() };
        literal.trace.calls.lock().unwrap().push(literal.label);
    }

    fn add(trace: &Arc<Trace>, phase: i32, label: u8, invoke: unsafe extern "C" fn(Id)) -> u8 {
        let mut block = Literal::new(trace, label, invoke);
        let class = objc::class::ptr(objc::class::lookup(c"CATransaction").unwrap()) as Id;
        // SAFETY: the installed selector takes a block and a signed int.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Id, i32) -> u8 =
                std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(send(
                class,
                objc::sel::get("addCommitHandler:forPhase:"),
                block.id(),
                phase
            ))
        }
    }

    #[test]
    fn outer_commit_runs_the_phases_in_order_and_releases_copied_handlers() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        unsafe { begin(nil, sel) };
        for phase in 0..=5 {
            assert_eq!(add(&trace, phase, b'0' + phase as u8, record), 1);
        }
        unsafe { begin(nil, sel) };
        assert_eq!(add(&trace, 1, b'X', record), 1);
        unsafe { commit(nil, sel) };
        assert!(trace.calls().is_empty());
        assert_eq!(trace.copies(), 7);
        assert_eq!(trace.disposals(), 0);
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"403X125");
        assert_eq!(trace.disposals(), 7);
    }

    #[test]
    fn an_implicit_transaction_commits_at_the_existing_run_loop_observer() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        unsafe { set_disable_actions(nil, objc::sel::get("setDisableActions:"), 1) };
        assert_eq!(add(&trace, 4, b'R', record), 1);
        assert!(trace.calls().is_empty());
        let run_loop = runloop::current();
        assert_eq!(
            run_loop.run_in_mode(runloop::DEFAULT_MODE, 0.02, false),
            runloop::result::FINISHED,
        );
        assert!(trace.calls().is_empty());
        let source = runloop::new_source(None, 0);
        run_loop.add_source(&source, runloop::DEFAULT_MODE);
        run_loop.run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
        assert_eq!(trace.calls(), b"R");
        assert_eq!(trace.disposals(), 1);
        runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
        assert_eq!(trace.calls(), b"R");
    }

    #[test]
    fn a_reentrant_handler_can_begin_a_level_and_add_to_a_later_phase() {
        unsafe extern "C" fn reenter(block: Id) {
            // SAFETY: this is a Literal copied by add below.
            let trace = unsafe { &(*block.cast::<Literal>()).trace };
            let nil = std::ptr::null_mut();
            let sel = objc::sel::get("commit");
            unsafe { begin(nil, sel) };
            assert_eq!(add(trace, 4, b'-', record), 0);
            assert_eq!(add(trace, 3, b'B', record), 1);
            unsafe { commit(nil, sel) };
            unsafe { record(block) };
        }

        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        unsafe { begin(nil, sel) };
        assert_eq!(add(&trace, 4, b'A', reenter), 1);
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"AB");
        assert_eq!(trace.disposals(), 2);
    }

    #[test]
    fn a_handler_registration_alone_does_not_open_a_transaction() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        assert_eq!(add(&trace, 1, b'R', record), 1);
        unsafe {
            commit(nil, sel);
            flush(nil, sel);
        }
        runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
        assert!(trace.calls().is_empty());
        assert_eq!(trace.copies(), 1);
        assert_eq!(trace.disposals(), 0);
        // A later explicit transaction consumes the still-pending handler.
        unsafe {
            begin(nil, sel);
            commit(nil, sel);
        }
        assert_eq!(trace.calls(), b"R");
        assert_eq!(trace.disposals(), 1);
    }

    #[test]
    fn active_phase_controls_reentrant_handler_admission() {
        unsafe extern "C" fn phase_one(block: Id) {
            let trace = unsafe { &(*block.cast::<Literal>()).trace };
            assert_eq!(add(trace, 0, b'A', record), 0);
            assert_eq!(add(trace, 1, b'-', record), 0);
            assert_eq!(add(trace, 2, b'C', record), 1);
            unsafe { record(block) };
        }

        unsafe extern "C" fn phase_two(block: Id) {
            let trace = unsafe { &(*block.cast::<Literal>()).trace };
            assert_eq!(add(trace, 0, b'B', record), 1);
            assert_eq!(add(trace, 2, b'-', record), 0);
            unsafe { record(block) };
        }

        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        unsafe { begin(nil, sel) };
        assert_eq!(add(&trace, 2, b'Y', phase_two), 1);
        assert_eq!(add(&trace, 1, b'X', phase_one), 1);
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"XCY");
        unsafe { flush(nil, sel) };
        assert_eq!(trace.calls(), b"XCY");
        unsafe {
            begin(nil, sel);
            commit(nil, sel);
        }
        assert_eq!(trace.calls(), b"XCYBA");
        assert_eq!(trace.disposals(), 5);
    }

    #[test]
    fn a_completion_getter_inherits_until_the_nested_level_explicitly_clears_it() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("completionBlock");
        let class = objc::class::ptr(objc::class::lookup(c"CATransaction").unwrap()) as Id;
        let send: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let installed = || unsafe { darwin::call_as_darwin!(send(class, sel)) };
        assert!(installed().is_null());
        unsafe { begin(nil, sel) };
        let mut outer = Literal::new(&trace, b'A', record);
        unsafe { set_completion_block(nil, sel, outer.id()) };
        let saved = installed();
        assert!(!saved.is_null());
        unsafe { begin(nil, sel) };
        assert_eq!(installed(), saved);
        unsafe { set_completion_block(nil, sel, nil) };
        assert!(installed().is_null());
        unsafe { commit(nil, sel) };
        assert_eq!(installed(), saved);
        assert!(trace.calls().is_empty());
        unsafe { commit(nil, sel) };
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"A");
    }

    #[test]
    fn replacement_and_nil_queue_the_old_completion_before_commit() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("setCompletionBlock:");
        unsafe { begin(nil, sel) };
        let mut first = Literal::new(&trace, b'A', record);
        let mut second = Literal::new(&trace, b'B', record);
        unsafe {
            set_completion_block(nil, sel, first.id());
            // Setting the identical block does not enqueue it early.
            set_completion_block(nil, sel, completion_block(nil, sel));
            set_completion_block(nil, sel, second.id());
        }
        assert!(trace.calls().is_empty());
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"A");
        unsafe { set_completion_block(nil, sel, nil) };
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"AB");
        unsafe { commit(nil, sel) };
        assert!(!darwin::dispatch::queue::drain_main());
        assert_eq!(trace.disposals(), 2);
    }

    #[test]
    fn a_nested_completion_with_no_animations_can_run_before_outer_commit() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        unsafe { begin(nil, sel) };
        assert_eq!(add(&trace, 1, b'H', record), 1);
        unsafe { begin(nil, sel) };
        let mut inner = Literal::new(&trace, b'I', record);
        unsafe {
            set_completion_block(nil, sel, inner.id());
            commit(nil, sel);
        }
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"I");
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"IH");
    }

    #[test]
    fn post_commit_setters_are_visible_only_inside_the_handler() {
        unsafe extern "C" fn during_post_commit(block: Id) {
            let trace = unsafe { &(*block.cast::<Literal>()).trace };
            let nil = std::ptr::null_mut();
            let sel = objc::sel::get("completionBlock");
            let mut late = Literal::new(trace, b'B', record);
            unsafe {
                assert!(completion_block(nil, sel).is_null());
                assert_eq!(disable_actions(nil, sel), 0);
                set_completion_block(nil, sel, late.id());
                set_disable_actions(nil, sel, 1);
                assert!(!completion_block(nil, sel).is_null());
                assert_eq!(disable_actions(nil, sel), 1);
                record(block);
            }
        }
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("completionBlock");
        let mut completion = Literal::new(&trace, b'A', record);
        unsafe {
            begin(nil, sel);
            set_completion_block(nil, sel, completion.id());
        }
        assert_eq!(
            add(&trace, POST_COMMIT_PHASE as i32, b'H', during_post_commit),
            1
        );
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"H");
        assert_eq!(unsafe { disable_actions(nil, sel) }, 0);
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"HA");
        unsafe {
            begin(nil, sel);
            commit(nil, sel);
        }
        assert!(!darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"HA");
        assert_eq!(trace.disposals(), 3);
    }

    #[test]
    fn the_completion_follows_handlers_on_the_main_queue() {
        crate::bootstrap();
        let trace = Arc::new(Trace::default());
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get("commit");
        unsafe { begin(nil, sel) };
        {
            let mut completion = Literal::new(&trace, b'C', record);
            unsafe { set_completion_block(nil, sel, completion.id()) };
        }
        assert_eq!(add(&trace, 1, b'H', record), 1);
        unsafe { commit(nil, sel) };
        assert_eq!(trace.calls(), b"H");
        assert_eq!(trace.disposals(), 1);
        assert!(darwin::dispatch::queue::drain_main());
        assert_eq!(trace.calls(), b"HC");
        assert_eq!(trace.disposals(), 2);
    }

    #[test]
    fn a_nested_transaction_inherits_settings_until_it_sets_its_own() {
        // SAFETY: class methods that ignore their receiver.
        unsafe {
            let none = std::ptr::null_mut();
            let sel = objc::sel::get("t");
            begin(none, sel);
            set_disable_actions(none, sel, 1);
            begin(none, sel);
            assert_eq!(disable_actions(none, sel), 1);
            assert_eq!(animation_duration(none, sel), DEFAULT_DURATION);
            set_disable_actions(none, sel, 0);
            assert_eq!(disable_actions(none, sel), 0);
            commit(none, sel);
            assert_eq!(disable_actions(none, sel), 1);
            commit(none, sel);
            assert_eq!(disable_actions(none, sel), 0);
        }
    }

    #[test]
    fn flush_leaves_an_explicit_transaction_open() {
        // SAFETY: class methods that ignore their receiver.
        unsafe {
            let none = std::ptr::null_mut();
            let sel = objc::sel::get("t");
            begin(none, sel);
            set_disable_actions(none, sel, 1);
            flush(none, sel);
            assert_eq!(disable_actions(none, sel), 1);
            commit(none, sel);
            set_disable_actions(none, sel, 1);
            flush(none, sel);
            assert_eq!(disable_actions(none, sel), 0);
        }
    }
}
