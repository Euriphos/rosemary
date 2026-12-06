//! NSRunLoop is the Objective-C wrapper of one thread's existing CFRunLoop.

use std::cell::{Cell, OnceCell};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use corefoundation::{api, base::CFTypeRef, runloop as cf};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

/// One retained object. Run-loop work can be enqueued by another thread.
pub(crate) struct Retained(usize);

impl Retained {
    pub(crate) fn new(object: Id) -> Self {
        Self(darwin::call_as_darwin!(objc::arc::retain(object)) as usize)
    }

    pub(crate) fn get(&self) -> Id {
        self.0 as Id
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        darwin::call_as_darwin!(objc::arc::release(self.get()));
    }
}

pub(crate) struct State {
    cf: cf::RetainedRunLoop,
    ordered: Mutex<Ordered>,
    pub(crate) delayed: Mutex<Vec<Weak<Retained>>>,
}

#[repr(C)]
struct RunLoop {
    isa: *const c_void,
    state: *const State,
}

static MAIN: OnceLock<usize> = OnceLock::new();
thread_local! {
    static CURRENT: OnceCell<WorkerLoop> = const { OnceCell::new() };
    // Non-destructing TLS: CURRENT is already inaccessible while dropping.
    static EXIT: Cell<Exit> = const { Cell::new(Exit::Live) };
}

#[derive(Clone, Copy)]
enum Exit {
    Live,
    Releasing(Id),
    Finished,
}

struct WorkerLoop(Retained);

impl Drop for WorkerLoop {
    fn drop(&mut self) {
        let object = self.0.get();
        if objc::arc::retain_count(object) != 1 {
            EXIT.set(Exit::Finished);
            return; // A caller still owns the wrapper and its pending state.
        }
        // Keep the worker's actual NS/CF pair accessible while releasing the
        // targets that the loop owned. Their -dealloc methods may ask for the
        // current loop. The wrapper still has its thread's strong reference.
        EXIT.set(Exit::Releasing(object));
        let pool = objc::arc::pool_push();
        if let Some(state) = state(object) {
            state.close_ordered();
        }
        objc::arc::pool_pop(pool);
        EXIT.set(Exit::Finished);
    }
}

fn wrapper(cf: Arc<cf::RunLoop>) -> Id {
    let class = objc::class::lookup(c"NSRunLoop").expect("registered by runloop::install");
    let state = Arc::new(State {
        cf: cf::RetainedRunLoop::new(cf),
        ordered: Mutex::new(Ordered::default()),
        delayed: Mutex::new(Vec::new()),
    });
    // SAFETY: this is the layout NSRunLoop was registered with.
    let object = unsafe { corefoundation::base::allocate::<RunLoop>(class) };
    unsafe { (*object).state = Arc::into_raw(state) };
    object as Id
}

fn main_object() -> Id {
    *MAIN.get_or_init(|| wrapper(cf::main()) as usize) as Id
}

fn current_object() -> Id {
    if unsafe { darwin::pthread::main_np() } != 0 {
        return main_object();
    }
    match EXIT.get() {
        Exit::Releasing(object) => return object,
        Exit::Finished => return std::ptr::null_mut(),
        Exit::Live => {}
    }
    // Register the CF owner before the wrapper, so it remains current while
    // the wrapper releases its Objective-C participants at thread exit.
    let cf = cf::current();
    CURRENT
        .try_with(|cell| {
            cell.get_or_init(|| WorkerLoop(Retained(wrapper(cf) as usize)))
                .0
                .get()
        })
        .unwrap_or_default()
}

fn state(object: Id) -> Option<Arc<State>> {
    if object.is_null() {
        return None;
    }
    // SAFETY: the live NSRunLoop owns one reference to its state throughout
    // this call; a fresh instance can have a null state until initialization.
    let raw = unsafe { (*object.cast::<RunLoop>()).state };
    if raw.is_null() {
        return None;
    }
    unsafe {
        Arc::increment_strong_count(raw);
        Some(Arc::from_raw(raw))
    }
}

pub(crate) fn current_state() -> Option<Arc<State>> {
    state(current_object())
}

unsafe extern "C" fn current(_class: Id, _sel: Sel) -> Id {
    current_object()
}

unsafe extern "C" fn main(_class: Id, _sel: Sel) -> Id {
    let loop_ = cf::main_for_guest();
    *MAIN.get_or_init(|| wrapper(loop_) as usize) as Id
}

unsafe extern "C" fn dealloc(object: Id, _sel: Sel) {
    // SAFETY: the object owns this strong reference, initialized by wrapper.
    let raw = unsafe { (*object.cast::<RunLoop>()).state };
    if !raw.is_null() {
        drop(unsafe { Arc::from_raw(raw) });
    }
    objc::arc::finalize(object);
}

unsafe extern "C" fn get_cf(object: Id, _sel: Sel) -> CFTypeRef {
    state(object).map_or(std::ptr::null(), |state| Arc::as_ptr(state.cf()).cast())
}

unsafe extern "C" fn current_mode(object: Id, sel: Sel) -> Id {
    // SAFETY: a live run loop and a CF function returning an owned string.
    unsafe { api::CFAutorelease(api::CFRunLoopCopyCurrentMode(get_cf(object, sel))) as Id }
}

fn mode_name(mode: Id) -> String {
    let bytes = unsafe { crate::string::bytes(mode) };
    match bytes.as_slice() {
        b"" | b"NSDefaultRunLoopMode" => cf::DEFAULT_MODE.into(),
        b"NSRunLoopCommonModes" => cf::COMMON_MODES.into(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn run_mode(object: Id, mode: &str, limit: Id) -> bool {
    let Some(state) = state(object) else {
        return false;
    };
    // A reference can be passed across threads to schedule work, not to take
    // over another thread's loop. Foundation must never fire a foreign timer.
    if !Arc::ptr_eq(state.cf(), &cf::current()) || !state.cf().can_run_mode(mode) {
        return false;
    }
    let seconds = (crate::timer::date_of(limit) - crate::timer::now()).max(0.0);
    let pool = objc::arc::pool_push();
    state.cf().run_in_mode(mode, seconds, true);
    objc::arc::pool_pop(pool);
    // Native Foundation reports whether it entered the mode, even when it
    // finished because its last timer fired during this call.
    true
}

unsafe extern "C" fn run_mode_before_date(object: Id, _sel: Sel, mode: Id, limit: Id) -> u8 {
    u8::from(run_mode(object, &mode_name(mode), limit))
}

unsafe extern "C" fn run_until_date(object: Id, _sel: Sel, limit: Id) {
    let limit = Retained::new(limit);
    while run_mode(object, cf::DEFAULT_MODE, limit.get())
        && crate::timer::date_of(limit.get()) > crate::timer::now()
    {}
}

unsafe extern "C" fn add_timer(object: Id, _sel: Sel, timer: Id, mode: Id) {
    if timer.is_null() {
        return;
    }
    if let Some(state) = state(object) {
        let mode = mode_name(mode);
        if cf::is_noted::<cf::Timer>(timer as usize) {
            // SAFETY: this is a native CFRunLoopTimerRef, not the NSTimer
            // wrapper below. It already has its own CF callback lifetime.
            unsafe {
                api::CFRunLoopAddTimer(
                    Arc::as_ptr(state.cf()).cast(),
                    timer.cast(),
                    corefoundation::base::interned_name(&mode) as CFTypeRef,
                );
            }
        } else {
            crate::timer::add_to_loop(timer, &state, &mode);
        }
    }
}

struct Perform {
    owner: Weak<State>,
    modes: Vec<String>,
    target: Retained,
    argument: Retained,
    selector: usize,
}

#[derive(Clone)]
struct Pending {
    request: Arc<Perform>,
    observer: Arc<cf::Observer>,
}

#[derive(Default)]
struct Ordered {
    closing: bool,
    pending: Vec<Pending>,
}

impl State {
    pub(crate) fn cf(&self) -> &Arc<cf::RunLoop> {
        self.cf.as_arc()
    }

    fn take(&self, request: &Perform) -> Option<Pending> {
        let pending = {
            let mut queue = self.ordered.lock().unwrap_or_else(|e| e.into_inner());
            let index = queue
                .pending
                .iter()
                .position(|p| std::ptr::eq(p.request.as_ref(), request))?;
            queue.pending.remove(index)
        };
        self.detach(&pending);
        Some(pending)
    }

    fn detach(&self, pending: &Pending) {
        pending.observer.invalidate();
        for mode in &pending.request.modes {
            self.cf().remove_observer(&pending.observer, mode);
        }
    }

    fn close_ordered(&self) {
        let pending = {
            let mut queue = self.ordered.lock().unwrap_or_else(|e| e.into_inner());
            queue.closing = true;
            std::mem::take(&mut queue.pending)
        };
        for request in pending {
            self.detach(&request);
            // Drops both the target and argument outside the queue lock.
        }
    }
}

unsafe extern "C" fn deliver(_observer: CFTypeRef, _activity: u64, context: *mut c_void) {
    // SAFETY: the observer retains this Perform, even if cancellation raced
    // its selection from the loop's observer list.
    let request = unsafe { &*context.cast::<Perform>() };
    let Some(state) = request.owner.upgrade() else {
        return;
    };
    if state.take(request).is_none() {
        return;
    }
    let pool = objc::arc::pool_push();
    // SAFETY: the call's target and argument are retained by the request.
    let send: unsafe extern "C" fn(Id, Sel, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(send(
            request.target.get(),
            request.selector as Sel,
            request.argument.get()
        ))
    };
    objc::arc::pool_pop(pool);
}

unsafe extern "C" fn perform(
    object: Id,
    _sel: Sel,
    selector: Sel,
    target: Id,
    argument: Id,
    order: usize,
    modes: Id,
) {
    let Some(state) = state(object) else { return };
    let modes = unsafe { crate::collections::elements_of(modes) }
        .unwrap_or_default()
        .into_iter()
        .map(|mode| mode_name(mode as Id))
        .collect::<Vec<_>>();
    if modes.is_empty() || selector.is_null() || target.is_null() {
        return;
    }
    let request = Arc::new(Perform {
        owner: Arc::downgrade(&state),
        modes,
        target: Retained::new(target),
        argument: Retained::new(argument),
        selector: selector as usize,
    });
    let observer = cf::new_ordered_observer(
        cf::activity::BEFORE_TIMERS,
        order.min(isize::MAX as usize) as isize,
        deliver,
        Arc::clone(&request),
    );
    // Publish the request before exposing the observer to its owner. Keep the
    // lock through registration so firing/cancelling can remove every mode.
    let mut queue = state.ordered.lock().unwrap_or_else(|e| e.into_inner());
    if queue.closing {
        return;
    }
    queue.pending.push(Pending {
        request: Arc::clone(&request),
        observer: Arc::clone(&observer),
    });
    for mode in &request.modes {
        state.cf().add_observer(&observer, mode);
    }
}

fn equals(object: Id, other: Id) -> bool {
    object == other
        || (!object.is_null()
            && !other.is_null()
            && unsafe {
                let send: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                    std::mem::transmute(objc::msg::entry());
                darwin::call_as_darwin!(send(object, objc::sel::get("isEqual:"), other)) != 0
            })
}

fn cancel(object: Id, filter: impl Fn(&Perform) -> bool) {
    let Some(state) = state(object) else { return };
    let pending = state
        .ordered
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending
        .clone();
    for pending in pending {
        // Never run -isEqual: or release a guest object under the queue lock.
        if filter(&pending.request) {
            state.take(&pending.request);
        }
    }
}

unsafe extern "C" fn cancel_selector(
    object: Id,
    _sel: Sel,
    selector: Sel,
    target: Id,
    argument: Id,
) {
    cancel(object, |p| {
        p.selector == selector as usize
            && equals(p.target.get(), target)
            && equals(p.argument.get(), argument)
    });
}

unsafe extern "C" fn cancel_target(object: Id, _sel: Sel, target: Id) {
    cancel(object, |p| equals(p.target.get(), target));
}

pub(crate) fn install() {
    let class = corefoundation::base::register(c"NSRunLoop", None, size_of::<RunLoop>(), false);
    class_methods!(class, {
        "currentRunLoop" => current, c"@16@0:8";
        "mainRunLoop" => main, c"@16@0:8";
    });
    methods!(class, {
        "dealloc" => dealloc, c"v16@0:8";
        "getCFRunLoop" => get_cf, c"^{__CFRunLoop=}16@0:8";
        "currentMode" => current_mode, c"@16@0:8";
        "runMode:beforeDate:" => run_mode_before_date, c"B32@0:8@16@24";
        "runUntilDate:" => run_until_date, c"v24@0:8@16";
        "addTimer:forMode:" => add_timer, c"v32@0:8@16@24";
        "performSelector:target:argument:order:modes:" => perform, c"v56@0:8:16@24@32Q40@48";
        "cancelPerformSelector:target:argument:" => cancel_selector, c"v40@0:8:16@24@32";
        "cancelPerformSelectorsWithTarget:" => cancel_target, c"v24@0:8@16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use corefoundation::callbacks::Policy;

    #[test]
    fn the_ns_main_getter_marks_the_loop_where_the_current_wrapper_does_not() {
        const CHILD: &str = "ROSEMARY_TEST_NS_MAIN_PUBLICATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runloop::tests::the_ns_main_getter_marks_the_loop_where_the_current_wrapper_does_not",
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
        unsafe {
            // This is the branch +currentRunLoop uses when on the main thread.
            let object = main_object();
            let loop_ = get_cf(object, objc::sel::get("getCFRunLoop"));
            assert_eq!(api::CFGetRetainCount(loop_), 2);
            assert_eq!(
                main(std::ptr::null_mut(), objc::sel::get("mainRunLoop")),
                object
            );
            assert_eq!(api::CFGetRetainCount(loop_), ((1_i64 << 60) - 1) as isize);
        }
    }

    #[test]
    fn a_retained_cf_run_loop_keeps_pending_observers_after_the_ns_wrapper_releases() {
        use std::sync::atomic::{AtomicU8, Ordering};
        static DESTROYED: AtomicU8 = AtomicU8::new(0);

        unsafe extern "C" fn target_dealloc(object: Id, _sel: Sel) {
            DESTROYED.fetch_add(1, Ordering::Release);
            objc::arc::finalize(object);
        }

        crate::bootstrap();
        let (wrapper, loop_) = std::thread::spawn(|| unsafe {
            let class = corefoundation::base::register(
                c"RosemaryRetainedLoopOrderedTarget",
                None,
                size_of::<usize>(),
                false,
            );
            methods!(class, { "dealloc" => target_dealloc, c"v16@0:8"; });
            let target = objc::object::create_instance(class, 0);
            let wrapper = objc::arc::retain(current_object());
            let loop_ = api::CFRetain(get_cf(wrapper, objc::sel::get("getCFRunLoop")));
            let mode = crate::string::from_str("NeverDrained");
            let modes = corefoundation::collections::new_array(
                &[mode.cast()],
                Policy::from_type_callbacks(),
                false,
            );
            let sel = objc::sel::get("neverCalled:");
            perform(
                wrapper,
                sel,
                sel,
                target,
                std::ptr::null_mut(),
                0,
                modes.cast_mut(),
            );
            api::CFRelease(modes);
            objc::arc::release(mode);
            objc::arc::release(target);
            (wrapper as usize, loop_ as usize)
        })
        .join()
        .unwrap();
        assert_eq!(DESTROYED.load(Ordering::Acquire), 0);
        objc::arc::release(wrapper as Id);
        assert_eq!(DESTROYED.load(Ordering::Acquire), 0);
        unsafe { api::CFRelease(loop_ as CFTypeRef) };
        assert_eq!(DESTROYED.load(Ordering::Acquire), 1);
    }

    #[test]
    fn a_released_ordered_target_sees_its_original_run_loop_on_worker_exit() {
        use std::sync::atomic::{AtomicU8, Ordering};
        static OBSERVED: AtomicU8 = AtomicU8::new(0);

        #[repr(C)]
        struct Target {
            isa: *const c_void,
            expected: Id,
        }

        unsafe extern "C" fn target_dealloc(object: Id, _sel: Sel) {
            let expected = unsafe { (*object.cast::<Target>()).expected };
            let class = objc::class::ptr(objc::class::lookup(c"NSRunLoop").unwrap()) as Id;
            let send: unsafe extern "C" fn(Id, Sel) -> Id =
                unsafe { std::mem::transmute(objc::msg::entry()) };
            let loop_ =
                unsafe { darwin::call_as_darwin!(send(class, objc::sel::get("currentRunLoop"))) };
            let sel = objc::sel::get("getCFRunLoop");
            let same_cf =
                !loop_.is_null() && unsafe { get_cf(loop_, sel) == api::CFRunLoopGetCurrent() };
            OBSERVED.store(
                1 | (u8::from(loop_ == expected) << 1) | (u8::from(same_cf) << 2),
                Ordering::Release,
            );
            objc::arc::finalize(object);
        }

        crate::bootstrap();
        std::thread::spawn(|| unsafe {
            let class = corefoundation::base::register(
                c"RosemaryWorkerExitOrderedTarget",
                None,
                size_of::<Target>(),
                false,
            );
            methods!(class, { "dealloc" => target_dealloc, c"v16@0:8"; });
            let target = corefoundation::base::allocate::<Target>(class);
            let loop_ = current_object();
            (*target).expected = loop_;
            let mode = crate::string::from_str("NeverDrained");
            let modes = corefoundation::collections::new_array(
                &[mode.cast()],
                Policy::from_type_callbacks(),
                false,
            );
            let sel = objc::sel::get("neverCalled:");
            perform(
                loop_,
                sel,
                sel,
                target.cast(),
                std::ptr::null_mut(),
                0,
                modes.cast_mut(),
            );
            api::CFRelease(modes);
            objc::arc::release(mode);
            objc::arc::release(target.cast());
            assert_eq!(OBSERVED.load(Ordering::Acquire), 0);
        })
        .join()
        .unwrap();
        assert_eq!(OBSERVED.load(Ordering::Acquire), 7);
    }

    #[test]
    fn current_and_main_wrap_the_existing_cf_loop_with_thread_affinity() {
        crate::bootstrap();
        let parent = current_object() as usize;
        let main = main_object() as usize;
        let (worker, worker_cf) = std::thread::spawn(move || unsafe {
            assert_eq!(api::CFGetRetainCount(api::CFRunLoopGetCurrent()), 1);
            let object = current_object();
            assert_ne!(object as usize, parent);
            assert_eq!(current_object(), object);
            assert_eq!(main_object() as usize, main);
            let sel = objc::sel::get("getCFRunLoop");
            assert_eq!(get_cf(object, sel), api::CFRunLoopGetCurrent());
            assert_eq!(api::CFGetRetainCount(get_cf(object, sel)), 2);
            assert_eq!(get_cf(main_object(), sel), api::CFRunLoopGetMain());
            assert_ne!(get_cf(object, sel), get_cf(main_object(), sel));
            assert!(!run_mode(
                main_object(),
                cf::DEFAULT_MODE,
                std::ptr::null_mut()
            ));
            objc::arc::retain(object);
            (object as usize, get_cf(object, sel) as usize)
        })
        .join()
        .unwrap();
        let worker = worker as Id;
        assert_eq!(objc::arc::retain_count(worker), 1);
        assert_eq!(
            unsafe { get_cf(worker, objc::sel::get("getCFRunLoop")) } as usize,
            worker_cf
        );
        assert!(!run_mode(worker, cf::DEFAULT_MODE, std::ptr::null_mut()));
        objc::arc::release(worker);
    }

    #[repr(C)]
    struct Target {
        isa: *const c_void,
        calls: *const Mutex<Vec<usize>>,
    }

    unsafe extern "C" fn record(object: Id, _selector: Sel, argument: Id) {
        let target = unsafe { &*object.cast::<Target>() };
        unsafe { &*target.calls }
            .lock()
            .unwrap()
            .push(argument as usize);
    }

    fn target(calls: &Mutex<Vec<usize>>) -> Id {
        let class = corefoundation::base::register(
            c"RosemaryRunLoopTestTarget",
            None,
            size_of::<Target>(),
            false,
        );
        methods!(class, { "record:" => record, c"v24@0:8@16"; });
        let object = unsafe { corefoundation::base::allocate::<Target>(class) };
        unsafe { (*object).calls = calls };
        object as Id
    }

    #[test]
    fn ordered_performs_run_in_order_on_the_owner_in_their_mode_once() {
        crate::bootstrap();
        let calls = Mutex::new(Vec::new());
        let target = target(&calls);
        let mode = crate::string::from_str("RosemaryOrderedMode");
        let default = crate::string::from_str(cf::DEFAULT_MODE);
        let modes = corefoundation::collections::new_array(
            &[mode.cast(), default.cast()],
            Policy::from_type_callbacks(),
            false,
        );
        let custom = corefoundation::collections::new_array(
            &[mode.cast()],
            Policy::from_type_callbacks(),
            false,
        );
        let args = ["a", "b", "c"].map(crate::string::from_str);
        let sel = objc::sel::get("record:");
        let object = current_object();
        let (owner, target_raw, sel_raw, modes_raw, arg_raw) = (
            object as usize,
            target as usize,
            sel as usize,
            modes as usize,
            args[2] as usize,
        );
        std::thread::spawn(move || unsafe {
            let sel = sel_raw as Sel;
            perform(
                owner as Id,
                sel,
                sel,
                target_raw as Id,
                arg_raw as Id,
                2,
                modes_raw as Id,
            );
            assert!(!run_mode(
                owner as Id,
                cf::DEFAULT_MODE,
                std::ptr::null_mut()
            ));
        })
        .join()
        .unwrap();

        unsafe {
            perform(object, sel, sel, target, args[0], 1, custom.cast_mut());
            perform(object, sel, sel, target, args[1], 0, modes.cast_mut());
            let equal_argument = crate::string::from_str("b");
            cancel_selector(object, sel, sel, target, equal_argument);
            objc::arc::release(equal_argument);
            assert_eq!(objc::arc::retain_count(args[1]), 1);
            api::CFRelease(modes);
            api::CFRelease(custom);
        }
        assert!(!run_mode(object, "WrongMode", std::ptr::null_mut()));
        assert!(!run_mode(
            object,
            "RosemaryOrderedMode",
            std::ptr::null_mut()
        ));
        assert!(calls.lock().unwrap().is_empty());
        // Observers run during an active turn; on macOS a mode with nothing
        // but the ordered perform does not turn and retains its work.
        let source = cf::new_source(None, 0);
        let loop_ = cf::current();
        loop_.add_source(&source, "RosemaryOrderedMode");
        run_mode(object, "RosemaryOrderedMode", std::ptr::null_mut());
        loop_.add_source(&source, cf::DEFAULT_MODE);
        run_mode(object, cf::DEFAULT_MODE, std::ptr::null_mut());
        assert_eq!(*calls.lock().unwrap(), [args[0] as usize, args[2] as usize]);
        for object in args.into_iter().chain([mode, default, target]) {
            objc::arc::release(object);
        }
    }
}
