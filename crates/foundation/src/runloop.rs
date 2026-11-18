use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use corefoundation::{api, callbacks::Policy, collections, runloop as cf};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[repr(C)]
struct RunLoop {
    isa: *const c_void,
    loop_: CFTypeRef,
    delayed: Id,
    ordered: Id,
    info: Id,
    ports: Id,
    current_mode: Id,
}

#[repr(C)]
struct Perform {
    target: Id,
    selector: Sel,
    argument: Id,
    modes: Id,
    observer: CFTypeRef,
    loop_: Id,
}

struct Locked(Id);

impl Locked {
    fn new(object: Id) -> Self {
        objc::arc::sync_enter(object);
        Self(object)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        objc::arc::sync_exit(self.0);
    }
}

unsafe fn get<T>(object: Id, selector: &str) -> T {
    let send: unsafe extern "C" fn(Id, Sel) -> T =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(object, objc::sel::get(selector))) }
}

fn mode_name(mode: Id, default_alias: bool) -> String {
    let bytes = unsafe { crate::string::bytes(mode) };
    match bytes.as_slice() {
        b"NSDefaultRunLoopMode" if default_alias => cf::DEFAULT_MODE.into(),
        b"NSRunLoopCommonModes" => cf::COMMON_MODES.into(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

unsafe fn modes(array: Id) -> Vec<Id> {
    let count: usize = unsafe { get(array, "count") };
    let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    (0..count)
        .map(|index| unsafe {
            darwin::call_as_darwin!(at(array, objc::sel::get("objectAtIndex:"), index))
        })
        .collect()
}

unsafe extern "C" fn new(_class: Id, _sel: Sel, loop_: CFTypeRef) -> Id {
    let class = objc::class::lookup(c"NSRunLoop").expect("registered run loop");
    let object = objc::object::create_instance(class, 0);
    let array = || collections::new_array(&[], Policy::from_type_callbacks(), true).cast_mut();
    let counted = objc::class::lookup(c"NSCountedSet").expect("registered counted set");
    let ports = unsafe { get::<Id>(objc::class::ptr(counted).cast(), "new") };
    let init: unsafe extern "C" fn(Id, Sel, CFTypeRef, Id, Id, Id, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let object = unsafe {
        darwin::call_as_darwin!(init(
            object,
            objc::sel::get("_initWithRl:dperf:perft:info:ports:"),
            loop_,
            array(),
            array(),
            array(),
            ports
        ))
    };
    objc::arc::autorelease(object)
}

unsafe extern "C" fn initialize(
    receiver: Id,
    _sel: Sel,
    loop_: CFTypeRef,
    delayed: Id,
    ordered: Id,
    info: Id,
    ports: Id,
) -> Id {
    let object = unsafe { &mut *receiver.cast::<RunLoop>() };
    object.loop_ = unsafe { api::CFRetain(loop_) };
    object.delayed = delayed;
    object.ordered = ordered;
    object.info = info;
    object.ports = ports;
    receiver
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    objc::arc::release(receiver);
    std::ptr::null_mut()
}

unsafe extern "C" fn cleanup(receiver: Id, _sel: Sel) {
    let _lock = Locked::new(receiver);
    let object = unsafe { &mut *receiver.cast::<RunLoop>() };
    let values = [
        object.delayed.cast(),
        object.ordered.cast(),
        object.loop_,
        object.info.cast(),
        object.ports.cast(),
    ];
    object.loop_ = std::ptr::null();
    object.delayed = std::ptr::null_mut();
    object.ordered = std::ptr::null_mut();
    object.info = std::ptr::null_mut();
    object.ports = std::ptr::null_mut();
    for value in values {
        unsafe { api::CFRelease(value) };
    }
}

unsafe extern "C" fn dealloc(receiver: Id, sel: Sel) {
    unsafe { cleanup(receiver, sel) };
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn get_cf(receiver: Id, _sel: Sel) -> CFTypeRef {
    unsafe { (*receiver.cast::<RunLoop>()).loop_ }
}
unsafe extern "C" fn delayed(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<RunLoop>()).delayed }
}
unsafe extern "C" fn ordered(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<RunLoop>()).ordered }
}
unsafe extern "C" fn info(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<RunLoop>()).info }
}
unsafe extern "C" fn ports(receiver: Id, _sel: Sel) -> Id {
    unsafe { (*receiver.cast::<RunLoop>()).ports }
}

unsafe extern "C" fn current(_class: Id, _sel: Sel) -> Id {
    let pool = objc::arc::pool_push();
    let loop_ = unsafe { api::_CFRunLoopGet2(api::CFRunLoopGetCurrent()) };
    objc::arc::pool_pop(pool);
    loop_
}

unsafe extern "C" fn main(_class: Id, _sel: Sel) -> Id {
    let pool = objc::arc::pool_push();
    let loop_ = unsafe { api::_CFRunLoopGet2(api::CFRunLoopGetMain()) };
    objc::arc::pool_pop(pool);
    loop_
}

unsafe extern "C" fn current_mode(receiver: Id, _sel: Sel) -> Id {
    let loop_: CFTypeRef = unsafe { get(receiver, "getCFRunLoop") };
    if loop_.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { api::CFAutorelease(api::CFRunLoopCopyCurrentMode(loop_)) }.cast_mut()
}

unsafe extern "C" fn run_mode(receiver: Id, _sel: Sel, mode: Id, date: Id) -> u8 {
    if mode.is_null() {
        // FIXME (ACCURACY): native raises a catchable exception for modern clients.
        objc::fail!("NSRunLoop runMode:beforeDate:: mode argument cannot be nil");
    }
    let loop_: CFTypeRef = unsafe { get(receiver, "getCFRunLoop") };
    if loop_.is_null() || unsafe { api::_CFRunLoopIsCurrent(loop_) } == 0 {
        return 0;
    }
    let mode = mode_name(mode, true);
    let cfmode = corefoundation::base::interned_name(&mode) as CFTypeRef;
    if unsafe { api::_CFRunLoopFinished(loop_, cfmode) } != 0 {
        return 0;
    }
    let pool = objc::arc::pool_push();
    let limit: f64 = unsafe { get(date, "timeIntervalSinceReferenceDate") };
    unsafe { api::CFRunLoopRunInMode(cfmode, limit - api::CFAbsoluteTimeGetCurrent(), 1) };
    objc::arc::pool_pop(pool);
    1
}

unsafe extern "C" fn run_until(receiver: Id, sel: Sel, date: Id) {
    let date = objc::arc::retain(date);
    let mode = corefoundation::base::interned_name(cf::DEFAULT_MODE) as Id;
    while unsafe { run_mode(receiver, sel, mode, date) } != 0 {
        let limit: f64 = unsafe { get(date, "timeIntervalSinceReferenceDate") };
        if limit > unsafe { api::CFAbsoluteTimeGetCurrent() } {
            continue;
        }
        break;
    }
    objc::arc::release(date);
}

unsafe extern "C" fn add_timer(receiver: Id, _sel: Sel, timer: Id, mode: Id) {
    let loop_: CFTypeRef = unsafe { get(receiver, "getCFRunLoop") };
    if !loop_.is_null() && !timer.is_null() {
        let mode = mode_name(mode, true);
        crate::timer::add_to_loop(timer, loop_, &mode);
    }
}

unsafe extern "C" fn release_perform(info: *const c_void) {
    let pool = objc::arc::pool_push();
    let perform = unsafe { Box::from_raw(info.cast_mut().cast::<Perform>()) };
    for object in [perform.target, perform.argument, perform.modes] {
        objc::arc::release(object);
    }
    drop(perform);
    objc::arc::pool_pop(pool);
}

unsafe extern "C" fn fire_perform(observer: CFTypeRef, _activity: u64, info: *mut c_void) {
    let perform = unsafe { &*info.cast::<Perform>() };
    let (target, selector, argument, modes, loop_) = (
        perform.target,
        perform.selector,
        perform.argument,
        perform.modes,
        perform.loop_,
    );
    let pool = objc::arc::pool_push();
    unsafe { api::CFRetain(observer) };
    {
        let _lock = Locked::new(loop_);
        let array: Id = unsafe { get(loop_, "_perft") };
        if let Some(array_contents) = unsafe { collections::array(array.cast()) }
            && let Some(index) = array_contents
                .values
                .iter()
                .position(|value| *value == observer)
        {
            unsafe { api::CFArrayRemoveValueAtIndex(array.cast(), index as isize) };
        }
        for mode in unsafe { self::modes(modes) } {
            let mode = corefoundation::base::interned_name(&mode_name(mode, false)) as CFTypeRef;
            unsafe { api::CFRunLoopRemoveObserver(api::CFRunLoopGetCurrent(), observer, mode) };
        }
    }
    let send: unsafe extern "C" fn(Id, Sel, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(target, selector, argument)) };
    unsafe { api::CFRelease(observer) };
    objc::arc::pool_pop(pool);
}

unsafe extern "C" fn perform(
    receiver: Id,
    _sel: Sel,
    selector: Sel,
    target: Id,
    argument: Id,
    order: usize,
    modes: Id,
) {
    let loop_: CFTypeRef = unsafe { get(receiver, "getCFRunLoop") };
    if loop_.is_null() || unsafe { get::<usize>(modes, "count") } == 0 {
        return;
    }
    let _lock = Locked::new(receiver);
    let copied_modes: Id = unsafe { get(modes, "copy") };
    let payload = Box::into_raw(Box::new(Perform {
        target: objc::arc::retain(target),
        selector,
        argument: objc::arc::retain(argument),
        modes: copied_modes,
        observer: std::ptr::null(),
        loop_: receiver,
    }));
    let context = api::CFRunLoopObserverContext {
        version: 0,
        info: payload.cast(),
        retain: None,
        release: Some(release_perform),
        copy_description: None,
    };
    let observer = unsafe {
        api::CFRunLoopObserverCreate(
            std::ptr::null(),
            cf::activity::BEFORE_TIMERS,
            0,
            order.min(isize::MAX as usize) as isize,
            Some(fire_perform),
            &context,
        )
    };
    unsafe { (*payload).observer = observer };
    for mode in unsafe { self::modes(modes) } {
        let name = corefoundation::base::interned_name(&mode_name(mode, true)) as CFTypeRef;
        unsafe { api::CFRunLoopAddObserver(loop_, observer, name) };
    }
    let array: Id = unsafe { get(receiver, "_perft") };
    unsafe {
        api::CFArrayAppendValue(array.cast(), observer);
        api::CFRelease(observer);
    }
}

unsafe fn equal(object: Id, other: Id) -> bool {
    let send: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    (unsafe { darwin::call_as_darwin!(send(object, objc::sel::get("isEqual:"), other)) }) != 0
}

unsafe fn cancel(receiver: Id, matches: impl Fn(&Perform) -> bool) {
    let loop_: CFTypeRef = unsafe { get(receiver, "getCFRunLoop") };
    if loop_.is_null() {
        return;
    }
    let _lock = Locked::new(receiver);
    let array: Id = unsafe { get(receiver, "_perft") };
    let count = unsafe { api::CFArrayGetCount(array.cast()) };
    for index in (0..count).rev() {
        let observer = unsafe { api::CFArrayGetValueAtIndex(array.cast(), index) };
        let mut context: api::CFRunLoopObserverContext = unsafe { std::mem::zeroed() };
        unsafe { api::CFRunLoopObserverGetContext(observer, &mut context) };
        let Some(perform) = (unsafe { context.info.cast::<Perform>().as_ref() }) else {
            continue;
        };
        if !matches(perform) {
            continue;
        }
        unsafe { api::CFRetain(observer) };
        for mode in unsafe { modes(perform.modes) } {
            let mode = corefoundation::base::interned_name(&mode_name(mode, false)) as CFTypeRef;
            unsafe { api::CFRunLoopRemoveObserver(loop_, observer, mode) };
        }
        unsafe {
            api::CFRunLoopObserverInvalidate(observer);
            api::CFRelease(observer);
            api::CFArrayRemoveValueAtIndex(array.cast(), index);
        }
    }
}

unsafe extern "C" fn cancel_selector(
    receiver: Id,
    _sel: Sel,
    selector: Sel,
    target: Id,
    argument: Id,
) {
    unsafe {
        cancel(receiver, |perform| {
            perform.selector == selector
                && equal(perform.target, target)
                && ((perform.argument.is_null() && argument.is_null())
                    || equal(perform.argument, argument))
        })
    };
}

unsafe extern "C" fn cancel_target(receiver: Id, _sel: Sel, target: Id) {
    unsafe {
        cancel(receiver, |perform| {
            perform.target == target || equal(perform.target, target)
        })
    };
}

pub(crate) fn install() {
    let class = corefoundation::base::register(c"NSRunLoop", None, size_of::<RunLoop>(), false);
    class_methods!(class, {
        "_new:" => new, c"@24@0:8@16";
        "currentRunLoop" => current, c"@16@0:8";
        "mainRunLoop" => main, c"@16@0:8";
    });
    methods!(class, {
        "init" => init, c"@16@0:8";
        "_initWithRl:dperf:perft:info:ports:" => initialize, c"@56@0:8@16@24@32@40@48";
        "_deallocHelper" => cleanup, c"v16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
        "getCFRunLoop" => get_cf, c"^{__CFRunLoop=}16@0:8";
        "_dperf" => delayed, c"@16@0:8";
        "_perft" => ordered, c"@16@0:8";
        "_info" => info, c"@16@0:8";
        "_ports" => ports, c"@16@0:8";
        "currentMode" => current_mode, c"@16@0:8";
        "runMode:beforeDate:" => run_mode, c"c32@0:8@16@24";
        "runUntilDate:" => run_until, c"v24@0:8@16";
        "addTimer:forMode:" => add_timer, c"v32@0:8@16@24";
        "performSelector:target:argument:order:modes:" => perform, c"v56@0:8:16@24@32Q40@48";
        "cancelPerformSelector:target:argument:" => cancel_selector, c"v40@0:8:16@24@32";
        "cancelPerformSelectorsWithTarget:" => cancel_target, c"v24@0:8@16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn loop_object(selector: &str) -> Id {
        unsafe {
            get(
                objc::class::ptr(objc::class::lookup(c"NSRunLoop").unwrap()).cast(),
                selector,
            )
        }
    }

    fn mode() -> Id {
        corefoundation::base::interned_name(cf::DEFAULT_MODE) as Id
    }

    #[test]
    fn current_loop_identity_and_retained_wrapper_survive_thread_exit() {
        crate::bootstrap();
        let parent = unsafe { loop_object("currentRunLoop") };
        let main = unsafe { loop_object("mainRunLoop") } as usize;
        let (worker, cf_loop, source) = std::thread::spawn(move || unsafe {
            let current = loop_object("currentRunLoop");
            assert_eq!(current, loop_object("currentRunLoop"));
            assert_eq!(loop_object("mainRunLoop") as usize, main);
            let cf_loop: CFTypeRef = get(current, "getCFRunLoop");
            assert_eq!(cf_loop, api::CFRunLoopGetCurrent());
            assert_eq!(api::_CFRunLoopIsCurrent(cf_loop), 1);
            let source = cf::new_source(None, 0);
            cf::current().add_source(&source, cf::DEFAULT_MODE);
            objc::arc::retain(current);
            (
                current as usize,
                cf_loop as usize,
                std::sync::Arc::into_raw(source) as usize,
            )
        })
        .join()
        .unwrap();
        assert_ne!(worker, parent as usize);
        assert_ne!(worker, main);
        unsafe {
            let worker = worker as Id;
            assert_eq!(objc::arc::retain_count(worker), 1);
            assert_eq!(get::<CFTypeRef>(worker, "getCFRunLoop") as usize, cf_loop);
            assert_eq!(api::CFGetRetainCount(cf_loop as CFTypeRef), 1);
            assert_eq!(
                api::CFRunLoopContainsSource(
                    cf_loop as CFTypeRef,
                    source as CFTypeRef,
                    mode().cast()
                ),
                0
            );
            assert_eq!(api::CFRunLoopSourceIsValid(source as CFTypeRef), 1);
            objc::arc::release(worker);
            api::CFRelease(source as CFTypeRef);
        }
        assert!(!cf::is_noted::<cf::RunLoop>(cf_loop));
        assert_eq!(size_of::<RunLoop>(), 56);
    }

    unsafe extern "C" fn note_source(info: *mut c_void) {
        unsafe { &*info.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn running_a_foreign_loop_never_consumes_its_source() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let calls = AtomicUsize::new(0);
        let source = cf::new_source(Some(note_source), (&calls as *const AtomicUsize) as usize);
        let loop_ = cf::current();
        loop_.add_source(&source, cf::DEFAULT_MODE);
        source.signal();
        let object = unsafe { loop_object("currentRunLoop") };
        let date = crate::timer::date(0.0);
        let raw = (object as usize, date as usize, mode() as usize);
        std::thread::spawn(move || unsafe {
            assert_eq!(
                run_mode(
                    raw.0 as Id,
                    objc::sel::get("runMode:beforeDate:"),
                    raw.2 as Id,
                    raw.1 as Id
                ),
                0
            );
        })
        .join()
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        unsafe {
            assert_eq!(
                run_mode(object, objc::sel::get("runMode:beforeDate:"), mode(), date),
                1
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        loop_.remove_source(&source, cf::DEFAULT_MODE);
        objc::arc::pool_pop(pool);
    }

    #[repr(C)]
    struct Target {
        isa: *const c_void,
        values: *mut Vec<Vec<u8>>,
    }

    unsafe extern "C" fn mark(receiver: Id, _sel: Sel, argument: Id) {
        let values = unsafe { &mut *(*receiver.cast::<Target>()).values };
        values.push(unsafe { crate::string::bytes(argument) }.to_vec());
    }

    #[test]
    fn ordered_performs_cancel_equal_arguments_and_release_before_the_next_turn() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = corefoundation::base::register(
            c"RosemaryRunLoopPerformTarget",
            None,
            size_of::<Target>(),
            false,
        );
        methods!(class, { "mark:" => mark, c"v24@0:8@16"; });
        let target = objc::object::create_instance(class, 0);
        let mut values = Vec::<Vec<u8>>::new();
        unsafe {
            (*target.cast::<Target>()).values = &mut values;
        }
        let object = unsafe { loop_object("currentRunLoop") };
        let modes = collections::new_array(&[mode().cast()], Policy::from_type_callbacks(), false)
            .cast_mut();
        let a = crate::string::from_str("late");
        let b = crate::string::from_str("early");
        let canceled = crate::string::from_str("cancel");
        let equal = crate::string::from_str("cancel");
        let selector = objc::sel::get("mark:");
        unsafe {
            perform(
                object,
                std::ptr::null(),
                selector,
                target,
                a,
                usize::MAX,
                modes,
            );
            perform(object, std::ptr::null(), selector, target, b, 2, modes);
            perform(
                object,
                std::ptr::null(),
                selector,
                target,
                canceled,
                0,
                modes,
            );
            cancel_selector(object, std::ptr::null(), selector, target, equal);
        }
        assert_eq!(objc::arc::retain_count(canceled), 1);
        assert_eq!(objc::arc::retain_count(target), 3);
        let source = cf::new_source(None, 0);
        let loop_ = cf::current();
        loop_.add_source(&source, cf::DEFAULT_MODE);
        unsafe {
            run_mode(object, std::ptr::null(), mode(), crate::timer::date(0.0));
        }
        assert_eq!(values, [b"early".to_vec(), b"late".to_vec()]);
        assert_eq!(objc::arc::retain_count(target), 1);
        assert_eq!(objc::arc::retain_count(a), 1);
        assert_eq!(objc::arc::retain_count(b), 1);
        assert_eq!(unsafe { get::<usize>(get(object, "_perft"), "count") }, 0);
        loop_.remove_source(&source, cf::DEFAULT_MODE);
        for value in [target, modes, a, b, canceled, equal] {
            objc::arc::release(value);
        }
        objc::arc::pool_pop(pool);
    }
}
