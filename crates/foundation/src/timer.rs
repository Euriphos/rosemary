use std::ffi::c_void;
use std::sync::{Arc, Mutex, Weak};

use corefoundation::runloop as cfrl;

use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::runloop::{self, Retained};

/// Seconds between Apple's epoch, 2001-01-01, and the Unix one.
pub(crate) const UNIX_TO_REFERENCE: f64 = 978_307_200.0;

#[repr(C)]
pub struct Date {
    isa: *const c_void,
    /// Seconds since Apple's reference date.
    interval: f64,
}

#[repr(C)]
pub struct Timer {
    isa: *const c_void,
    /// Unretained, as Apple's is *not* - a scheduled timer retains its target.
    /// Retained here for the same reason: a target released while the timer is
    /// still scheduled would be messaged after it had gone.
    target: Id,
    user_info: Id,
    /// Null for an allocated but not initialized Objective-C instance.
    state: *mut Mutex<TimerState>,
    selector: Sel,
    interval: f64,
    repeats: usize,
    passes_timer: usize,
    /// A copied `void (^)(NSTimer *)`, which fires in place of the selector;
    /// held for the timer's life, as its target is.
    block: Id,
}

struct TimerState {
    valid: bool,
    attachment: Option<Attachment>,
}

impl TimerState {
    fn is_valid(&self) -> bool {
        self.valid
            && self
                .attachment
                .as_ref()
                .is_none_or(|attachment| attachment.timer.strong_count() != 0)
    }
}

struct Attachment {
    owner: Weak<cfrl::RunLoop>,
    timer: Weak<cfrl::Timer>,
    modes: Vec<String>,
}

pub const DATE_INSTANCE_SIZE: usize = size_of::<Date>();
pub const TIMER_INSTANCE_SIZE: usize = size_of::<Timer>();

pub(crate) fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
        - UNIX_TO_REFERENCE
}

/// A date object for `interval` seconds since the reference date, autoreleased.
pub fn date(interval: f64) -> Id {
    objc::arc::autorelease(make_date(interval))
}

/// A date object for `interval` seconds since the reference date, retained.
fn make_date(interval: f64) -> Id {
    let class = objc::class::lookup(c"NSDate").expect("registered by this module");
    // SAFETY: `Date` is the layout the class was registered with.
    let object = unsafe { corefoundation::base::allocate::<Date>(class) };
    // SAFETY: freshly allocated.
    unsafe { (*object).interval = interval };
    object as Id
}

/// A date object for a Unix timestamp, autoreleased.
pub fn date_since_1970(seconds: f64) -> Id {
    date(seconds - UNIX_TO_REFERENCE)
}

/// The Unix timestamp of an `NSDate`, or `None` for anything else.
///
/// Type-checked, because the caller is reading a value a guest put in a
/// dictionary: reading another class's second word as an interval is a date
/// with no relation to the one that was stored.
pub fn interval_since_1970(object: Id) -> Option<f64> {
    let class = objc::class::lookup(c"NSDate")?;
    // SAFETY: null or an object this runtime allocated.
    unsafe { corefoundation::base::is_kind_of(object as corefoundation::base::CFTypeRef, class) }
        .then(|| date_of(object) + UNIX_TO_REFERENCE)
}

pub(crate) fn date_of(receiver: Id) -> f64 {
    if receiver.is_null() {
        return 0.0;
    }
    // SAFETY: a date of this module's.
    unsafe { (*(receiver as *const Date)).interval }
}

/// Immutable, so a copy is the same date.
unsafe extern "C" fn date_copy_with_zone(receiver: Id, _sel: Sel, _zone: *const ()) -> Id {
    objc::arc::retain(receiver)
}

unsafe extern "C" fn date_now(_class: Id, _sel: Sel) -> Id {
    date(now())
}

unsafe extern "C" fn distant_future(_class: Id, _sel: Sel) -> Id {
    // Apple's is about ten thousand years out. The exact value is not the
    // interface; being past every deadline a program computes is.
    date(now() + 3600.0 * 24.0 * 365.0 * 10_000.0)
}

unsafe extern "C" fn distant_past(_class: Id, _sel: Sel) -> Id {
    date(now() - 3600.0 * 24.0 * 365.0 * 10_000.0)
}

unsafe extern "C" fn date_with_interval_since_now(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date(now() + seconds)
}

/// `+dateWithTimeIntervalSince1970:`, which is the one a program building a
/// date out of a server timestamp uses.
unsafe extern "C" fn date_with_interval_since_1970(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date_since_1970(seconds)
}

/// `+dateWithTimeIntervalSinceReferenceDate:`, the same constructor in Apple's
/// own epoch.
unsafe extern "C" fn date_with_interval_since_reference(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date(seconds)
}

/// `-dateByAddingTimeInterval:`, the one arithmetic method on a date.
///
/// A new object rather than a mutation: `NSDate` is immutable, and a caller
/// that got its own receiver back with a moved interval would find every date
/// it had kept a reference to had moved with it.
unsafe extern "C" fn date_by_adding_interval(receiver: Id, _sel: Sel, seconds: f64) -> Id {
    date(date_of(receiver) + seconds)
}

/// `-compare:`, which answers `NSComparisonResult`: -1, 0 or 1, in that
/// numbering and no other. A caller sorts with it and branches on the sign.
///
/// Two dates that are equal to the microsecond are equal here, because a date
/// *is* its interval - there is nothing else to break a tie with.
unsafe extern "C" fn compare(receiver: Id, _sel: Sel, other: Id) -> isize {
    let (mine, theirs) = (date_of(receiver), date_of(other));
    match mine.partial_cmp(&theirs) {
        Some(std::cmp::Ordering::Less) => -1,
        Some(std::cmp::Ordering::Greater) => 1,
        // Equal, and also the answer for a NaN interval: `NSOrderedSame` is the
        // only one of the three that does not claim an order that is not there.
        _ => 0,
    }
}

unsafe extern "C" fn is_equal_to_date(receiver: Id, _sel: Sel, other: Id) -> u8 {
    u8::from(date_of(receiver) == date_of(other))
}

/// `-earlierDate:` and `-laterDate:`, which answer with *one of the two
/// receivers* rather than a new date - a caller compares the answer against its
/// own pointer.
unsafe extern "C" fn earlier_date(receiver: Id, _sel: Sel, other: Id) -> Id {
    match date_of(receiver) <= date_of(other) {
        true => receiver,
        false => other,
    }
}

unsafe extern "C" fn later_date(receiver: Id, _sel: Sel, other: Id) -> Id {
    match date_of(receiver) >= date_of(other) {
        true => receiver,
        false => other,
    }
}

/// `+[NSDate timeIntervalSinceReferenceDate]`: the current time, no object.
unsafe extern "C" fn class_time_interval_since_reference(_class: Id, _sel: Sel) -> f64 {
    now()
}

unsafe extern "C" fn time_interval_since_reference(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver)
}

unsafe extern "C" fn time_interval_since_now(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver) - now()
}

unsafe extern "C" fn time_interval_since_date(receiver: Id, _sel: Sel, other: Id) -> f64 {
    date_of(receiver) - date_of(other)
}

unsafe extern "C" fn time_interval_since_1970(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver) + UNIX_TO_REFERENCE
}

fn timer_of<'a>(receiver: Id) -> &'a Timer {
    // SAFETY: a live timer of this module's; immutable except for its lock.
    unsafe { &*receiver.cast::<Timer>() }
}

impl Timer {
    fn state(&self) -> Option<std::sync::MutexGuard<'_, TimerState>> {
        // SAFETY: this live timer owns the box when initialized.
        unsafe { self.state.as_ref() }.map(|state| state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The CF timer owns this object throughout callback delivery.
unsafe extern "C" fn fire(_timer: *const c_void, info: *mut c_void) {
    let held = unsafe { &*info.cast::<Retained>() };
    let pool = objc::arc::pool_push();
    unsafe { fire_held(held.get()) };
    objc::arc::pool_pop(pool);
}

/// Send the selector to the target, or call the block.
///
/// # Safety
///
/// `object` is a live timer of this module's.
unsafe fn fire_held(object: Id) {
    let timer = timer_of(object);
    // A selected CF timer can be invalidated before entering its callback.
    // Re-check the shared NSTimer state at the actual delivery boundary.
    // Do not hold the lock over a call: Darwin permits an explicit -fire
    // from inside a callback and leaves the one-shot valid until it returns.
    if !timer.state().is_some_and(|state| state.is_valid()) {
        return;
    }
    if !timer.block.is_null() {
        // SAFETY: a copied `void (^)(NSTimer *)`.
        unsafe { crate::block::call_with(timer.block, object) };
    } else if !timer.target.is_null() && !timer.selector.is_null() {
        // SAFETY: the live target receives either the timer or the argument
        // of a delayed perform. Both are `void (id, SEL, id)`.
        unsafe {
            if objc::object::class_of(timer.target)
                .and_then(|class| class.method(timer.selector))
                .is_none()
            {
                objc::fail!(
                    "-[NSTimer fire]: the target does not respond to the selector it was scheduled with"
                );
            }
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(f(
                timer.target,
                timer.selector,
                if timer.passes_timer != 0 {
                    object
                } else {
                    timer.user_info
                },
            ));
        }
    }
    if timer.repeats == 0 {
        // SAFETY: `-invalidate` is `void (id, SEL)`.
        unsafe { invalidate(object, objc::sel::get("invalidate")) };
    }
}

/// Build a timer object, scheduling it on this thread’s loop if asked.
fn make(
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: bool,
    schedule: bool,
    passes_timer: bool,
) -> Id {
    let class = objc::class::lookup(c"NSTimer").expect("registered by this module");
    // SAFETY: `Timer` is the layout the class was registered with.
    let object = unsafe { corefoundation::base::allocate::<Timer>(class) };
    // A zero or negative interval is Apple's "as soon as possible", and a run
    // loop timer with one would fire in a tight loop; a tenth of a millisecond
    // is the smallest this tree will ask the loop for.
    let interval = interval.max(0.0001);
    // SAFETY: freshly allocated; every field is written before it is read.
    unsafe {
        (*object).target = objc::arc::retain(target);
        (*object).user_info = objc::arc::retain(user_info);
        (*object).selector = selector;
        (*object).interval = interval;
        (*object).repeats = repeats as usize;
        (*object).passes_timer = passes_timer as usize;
        (*object).block = std::ptr::null_mut();
        (*object).state = Box::into_raw(Box::new(Mutex::new(TimerState {
            valid: true,
            attachment: None,
        })));
    }
    let object = object as Id;
    if schedule {
        add_to_current_loop(object);
    }
    objc::arc::autorelease(object)
}

fn add_to_current_loop(object: Id) {
    if let Some(owner) = runloop::current_state() {
        add_to_loop(object, &owner, cfrl::DEFAULT_MODE);
    }
}

/// Schedule on the receiver's CF loop. A timer may be in several modes of
/// that loop, but it does not migrate to, or fire on, a different loop.
pub(crate) fn add_to_loop(object: Id, owner: &runloop::State, mode: &str) {
    let loop_ = owner.cf();
    let timer = timer_of(object);
    let Some(mut state) = timer.state() else {
        return;
    };
    if !state.valid {
        return;
    }
    if let Some(attachment) = &mut state.attachment {
        if let (Some(previous), Some(cf)) = (attachment.owner.upgrade(), attachment.timer.upgrade())
            && Arc::ptr_eq(&previous, loop_)
            && !attachment.modes.iter().any(|name| name == mode)
        {
            attachment.modes.push(mode.into());
            loop_.add_timer(&cf, mode);
        }
        return;
    }
    let interval = std::time::Duration::from_secs_f64(timer.interval);
    let repeat = (timer.repeats != 0).then_some(interval);
    let held = Arc::new(Retained::new(object));
    let run_loop_timer = cfrl::new_timer_with_context(interval, repeat, fire, Arc::clone(&held));
    state.attachment = Some(Attachment {
        owner: Arc::downgrade(loop_),
        timer: Arc::downgrade(&run_loop_timer),
        modes: vec![mode.into()],
    });
    if timer.passes_timer == 0 {
        let mut delayed = owner.delayed.lock().unwrap_or_else(|e| e.into_inner());
        delayed.retain(|timer| timer.strong_count() != 0);
        delayed.push(Arc::downgrade(&held));
    }
    loop_.add_timer(&run_loop_timer, mode);
}

unsafe extern "C" fn scheduled_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: u8,
) -> Id {
    make(
        interval,
        target,
        selector,
        user_info,
        repeats != 0,
        true,
        true,
    )
}

unsafe extern "C" fn unscheduled_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: u8,
) -> Id {
    make(
        interval,
        target,
        selector,
        user_info,
        repeats != 0,
        false,
        true,
    )
}

/// A timer that calls `block` with itself, scheduled on this thread’s loop if asked.
fn make_with_block(interval: f64, repeats: bool, block: Id, schedule: bool) -> Id {
    let object = make(
        interval,
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null_mut(),
        repeats,
        false,
        true,
    );
    // SAFETY: this new timer is not yet attached or shared with its caller.
    unsafe { (*object.cast::<Timer>()).block = objc::block::copy(block) };
    if schedule {
        add_to_current_loop(object);
    }
    object
}

unsafe extern "C" fn scheduled_block_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    repeats: u8,
    block: Id,
) -> Id {
    make_with_block(interval, repeats != 0, block, true)
}

unsafe extern "C" fn unscheduled_block_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    repeats: u8,
    block: Id,
) -> Id {
    make_with_block(interval, repeats != 0, block, false)
}

unsafe extern "C" fn perform_after_delay(
    receiver: Id,
    _sel: Sel,
    selector: Sel,
    object: Id,
    delay: f64,
) {
    let _ = make(delay, receiver, selector, object, false, true, false);
}

/// Invalidate every pending `-performSelector:withObject:afterDelay:` on
/// `target` that `matches` accepts.
fn cancel_delayed_performs(target: Id, matches: impl Fn(&Timer) -> bool) {
    // Retained and matched outside the lock: `matches` may send `-isEqual:`,
    // and `-invalidate` takes the lock itself.
    let Some(owner) = runloop::current_state() else {
        return;
    };
    let pending = {
        let mut delayed = owner.delayed.lock().unwrap_or_else(|e| e.into_inner());
        delayed.retain(|timer| timer.strong_count() != 0);
        delayed.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
    };
    for object in pending {
        let timer = timer_of(object.get());
        if timer.target == target && matches(timer) {
            unsafe { invalidate(object.get(), objc::sel::get("invalidate")) };
        }
    }
}

unsafe extern "C" fn cancel_previous_performs(_class: Id, _sel: Sel, target: Id) {
    cancel_delayed_performs(target, |_| true);
}

/// The argument is matched with `-isEqual:`, as Apple documents, so a nil
/// argument matches only requests made with nil.
unsafe extern "C" fn cancel_previous_performs_matching(
    _class: Id,
    _sel: Sel,
    target: Id,
    selector: Sel,
    argument: Id,
) {
    cancel_delayed_performs(target, |timer| {
        timer.selector == selector
            && (timer.user_info == argument
                || (!argument.is_null()
                    && !timer.user_info.is_null()
                    // SAFETY: `-isEqual:` is `BOOL (id, SEL, id)`, sent to a
                    // live argument the request retained.
                    && unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(argument, objc::sel::get("isEqual:"), timer.user_info)) != 0
                    }))
    });
}

unsafe extern "C" fn invalidate(receiver: Id, _sel: Sel) {
    let attachment = {
        let Some(mut state) = timer_of(receiver).state() else {
            return;
        };
        state.valid = false;
        state.attachment.take()
    };
    if let Some(attachment) = attachment
        && let Some(timer) = attachment.timer.upgrade()
    {
        timer.invalidate();
        if let Some(owner) = attachment.owner.upgrade() {
            for mode in &attachment.modes {
                owner.remove_timer(&timer, mode);
            }
        }
    }
}

/// The timer is no longer scheduled; otherwise its CF context still owns it.
unsafe extern "C" fn timer_dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: on its last reference none of these fields are shared.
    let timer = unsafe { &mut *receiver.cast::<Timer>() };
    objc::arc::release(std::mem::replace(&mut timer.target, std::ptr::null_mut()));
    objc::arc::release(std::mem::replace(
        &mut timer.user_info,
        std::ptr::null_mut(),
    ));
    objc::block::release(std::mem::replace(&mut timer.block, std::ptr::null_mut()));
    if !timer.state.is_null() {
        drop(unsafe { Box::from_raw(timer.state) });
    }
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn is_valid(receiver: Id, _sel: Sel) -> u8 {
    u8::from(
        timer_of(receiver)
            .state()
            .is_some_and(|state| state.is_valid()),
    )
}

unsafe extern "C" fn timer_fire(receiver: Id, _sel: Sel) {
    let held = Retained::new(receiver);
    unsafe { fire_held(held.get()) };
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    timer_of(receiver).user_info
}

unsafe extern "C" fn time_interval(receiver: Id, _sel: Sel) -> f64 {
    timer_of(receiver).interval
}

unsafe extern "C" fn fire_date(receiver: Id, _sel: Sel) -> Id {
    date(now() + timer_of(receiver).interval)
}

pub(crate) fn install() {
    let nsobject = objc::class::lookup(c"NSObject").expect("the runtime's own NSObject");
    methods!(nsobject, {
        "performSelector:withObject:afterDelay:" => perform_after_delay,
            c"v40@0:8:16@24d32";
    });
    class_methods!(nsobject, {
        "cancelPreviousPerformRequestsWithTarget:" => cancel_previous_performs, c"v24@0:8@16";
        "cancelPreviousPerformRequestsWithTarget:selector:object:"
            => cancel_previous_performs_matching, c"v40@0:8@16:24@32";
    });

    let date_class = corefoundation::base::register(c"NSDate", None, DATE_INSTANCE_SIZE, false);
    corefoundation::base::note_type_class(date_class);
    class_methods!(date_class, {
        "date" => date_now, c"@16@0:8";
        "distantFuture" => distant_future, c"@16@0:8";
        "distantPast" => distant_past, c"@16@0:8";
        "dateWithTimeIntervalSinceNow:" => date_with_interval_since_now, c"@24@0:8d16";
        "dateWithTimeIntervalSince1970:" => date_with_interval_since_1970, c"@24@0:8d16";
        "dateWithTimeIntervalSinceReferenceDate:" => date_with_interval_since_reference,
            c"@24@0:8d16";
        "timeIntervalSinceReferenceDate" => class_time_interval_since_reference, c"d16@0:8";
    });
    methods!(date_class, {
        "timeIntervalSinceReferenceDate" => time_interval_since_reference, c"d16@0:8";
        "copyWithZone:" => date_copy_with_zone, c"@24@0:8^v16";
        "timeIntervalSinceNow" => time_interval_since_now, c"d16@0:8";
        "timeIntervalSince1970" => time_interval_since_1970, c"d16@0:8";
        "timeIntervalSinceDate:" => time_interval_since_date, c"d24@0:8@16";
        "dateByAddingTimeInterval:" => date_by_adding_interval, c"@24@0:8d16";
        "compare:" => compare, c"q24@0:8@16";
        "isEqualToDate:" => is_equal_to_date, c"c24@0:8@16";
        "earlierDate:" => earlier_date, c"@24@0:8@16";
        "laterDate:" => later_date, c"@24@0:8@16";
    });

    let timer_class = corefoundation::base::register(c"NSTimer", None, TIMER_INSTANCE_SIZE, false);
    class_methods!(timer_class, {
        "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"
            => scheduled_timer, c"@48@0:8d16@24:32@40c48";
        "timerWithTimeInterval:target:selector:userInfo:repeats:"
            => unscheduled_timer, c"@48@0:8d16@24:32@40c48";
        "scheduledTimerWithTimeInterval:repeats:block:"
            => scheduled_block_timer, c"@36@0:8d16c24@?28";
        "timerWithTimeInterval:repeats:block:"
            => unscheduled_block_timer, c"@36@0:8d16c24@?28";
    });
    methods!(timer_class, {
        "dealloc" => timer_dealloc, c"v16@0:8";
        "invalidate" => invalidate, c"v16@0:8";
        "isValid" => is_valid, c"B16@0:8";
        "fire" => timer_fire, c"v16@0:8";
        "userInfo" => user_info, c"@16@0:8";
        "timeInterval" => time_interval, c"d16@0:8";
        "fireDate" => fire_date, c"@16@0:8";
    });
}

/// Core Foundation's toll-free bridge to `NSDate`.
pub mod cf {
    #![allow(non_snake_case)]

    use corefoundation::base::{CFTypeID, CFTypeRef};
    use objc::object::Id;

    unsafe extern "C" fn CFDateGetTypeID() -> CFTypeID {
        let class = objc::class::lookup(c"NSDate").expect("registered by timer::install");
        corefoundation::base::type_id(class)
    }

    unsafe extern "C" fn CFDateCreate(_allocator: CFTypeRef, interval: f64) -> Id {
        super::make_date(interval)
    }

    unsafe extern "C" fn CFDateGetAbsoluteTime(date: Id) -> f64 {
        super::date_of(date)
    }

    exports::exports! {
        functions {
            "CFDateGetTypeID" => CFDateGetTypeID,
            "CFDateCreate" => CFDateCreate,
            "CFDateGetAbsoluteTime" => CFDateGetAbsoluteTime,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static REPEATED: AtomicUsize = AtomicUsize::new(0);
    static ONCE: AtomicUsize = AtomicUsize::new(0);
    static DELIVERED_ON: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
    static REENTRANT_FIRES: AtomicUsize = AtomicUsize::new(0);
    static VALID_INSIDE: AtomicUsize = AtomicUsize::new(0);
    static INVALIDATED_FIRES: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn repeated(_receiver: Id, _sel: Sel, _timer: Id) {
        REPEATED.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn once(_receiver: Id, _sel: Sel, _timer: Id) {
        ONCE.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn record_thread(_receiver: Id, _sel: Sel, _timer: Id) {
        *DELIVERED_ON.lock().unwrap() = Some(std::thread::current().id());
    }

    unsafe extern "C" fn reenter_timer(_receiver: Id, _sel: Sel, timer: Id) {
        let sel = objc::sel::get("fire");
        VALID_INSIDE.fetch_add(unsafe { is_valid(timer, sel) } as usize, Ordering::SeqCst);
        if REENTRANT_FIRES.fetch_add(1, Ordering::SeqCst) == 0 {
            unsafe { timer_fire(timer, sel) };
        }
    }

    unsafe extern "C" fn record_unexpected_delivery(_receiver: Id, _sel: Sel, _timer: Id) {
        INVALIDATED_FIRES.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn a_one_shot_remains_valid_during_a_native_style_reentrant_fire() {
        let pool = objc::arc::pool_push();
        let target = target(c"RosemaryTestReentrantTimerTarget", reenter_timer);
        let tick = objc::sel::get("tick:");
        for schedule in [false, true] {
            REENTRANT_FIRES.store(0, Ordering::SeqCst);
            VALID_INSIDE.store(0, Ordering::SeqCst);
            let timer = make(
                0.001,
                target,
                tick,
                std::ptr::null_mut(),
                false,
                schedule,
                true,
            );
            if schedule {
                cfrl::current().run_in_mode(cfrl::DEFAULT_MODE, 0.1, false);
            } else {
                unsafe { timer_fire(timer, tick) };
            }
            assert_eq!(REENTRANT_FIRES.load(Ordering::SeqCst), 2);
            assert_eq!(VALID_INSIDE.load(Ordering::SeqCst), 2);
            assert_eq!(unsafe { is_valid(timer, tick) }, 0);
        }
        objc::arc::release(target);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn invalidation_suppresses_a_pending_cf_timer_callback() {
        let target = target(
            c"RosemaryTestInvalidatedSnapshotTimer",
            record_unexpected_delivery,
        );
        let pool = objc::arc::pool_push();
        let tick = objc::sel::get("tick:");
        let timer = make(0.001, target, tick, std::ptr::null_mut(), false, true, true);
        // Hold the same snapshot an already-turning CF loop can hold while a
        // peer invalidates the timer. The retained context must not fire it.
        let pending = timer_of(timer)
            .state()
            .unwrap()
            .attachment
            .as_ref()
            .unwrap()
            .timer
            .upgrade()
            .unwrap();
        unsafe {
            invalidate(timer, tick);
            fire(Arc::as_ptr(&pending).cast(), pending.info() as *mut c_void);
        }
        assert_eq!(INVALIDATED_FIRES.load(Ordering::SeqCst), 0);
        assert_eq!(unsafe { is_valid(timer, tick) }, 0);
        drop(pending);
        objc::arc::release(target);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn a_one_shot_without_a_callback_still_invalidates() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let timer = make(
            0.001,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            false,
            true,
            true,
        );
        cfrl::current().run_in_mode(cfrl::DEFAULT_MODE, 0.1, false);
        assert_eq!(unsafe { is_valid(timer, std::ptr::null()) }, 0);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn a_worker_scheduled_timer_runs_on_the_worker_not_the_main_loop() {
        use std::{sync::mpsc, time::Duration};

        let (ready, wait_for_ready) = mpsc::channel();
        let (done, wait_for_done) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let pool = objc::arc::pool_push();
            let target = target(c"RosemaryTestWorkerTimerTarget", record_thread);
            let selector = objc::sel::get("tick:");
            let timer = unsafe {
                scheduled_timer(
                    std::ptr::null_mut(),
                    selector,
                    0.001,
                    target,
                    selector,
                    std::ptr::null_mut(),
                    0,
                )
            };
            objc::arc::release(target);
            assert_ne!(unsafe { is_valid(timer, selector) }, 0);
            ready.send(std::thread::current().id()).unwrap();
            wait_for_done.recv_timeout(Duration::from_secs(2)).unwrap();
            cfrl::current().run_in_mode(cfrl::DEFAULT_MODE, 0.1, false);
            assert_eq!(unsafe { is_valid(timer, selector) }, 0);
            objc::arc::pool_pop(pool);
        });
        let owner = wait_for_ready.recv_timeout(Duration::from_secs(2)).unwrap();
        cfrl::main().run_in_mode(cfrl::DEFAULT_MODE, 0.02, false);
        assert_eq!(*DELIVERED_ON.lock().unwrap(), None);
        done.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(*DELIVERED_ON.lock().unwrap(), Some(owner));
    }

    static CANCEL_ARGUMENTS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    static CANCEL_ALL: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn record_argument(_receiver: Id, _sel: Sel, object: Id) {
        CANCEL_ARGUMENTS.lock().unwrap().push(object as usize);
    }

    unsafe extern "C" fn count_cancel_all(_receiver: Id, _sel: Sel, _object: Id) {
        CANCEL_ALL.fetch_add(1, Ordering::SeqCst);
    }

    /// A target of this test's own.
    ///
    /// Each test sets up an independent instance and timer callback.
    fn target(name: &std::ffi::CStr, imp: unsafe extern "C" fn(Id, Sel, Id)) -> Id {
        crate::bootstrap();
        let class = corefoundation::base::register(name, None, std::mem::size_of::<usize>(), false);
        methods!(class, {
            "tick:" => imp, c"v24@0:8@16";
        });
        objc::object::create_instance(class, 0)
    }

    /// A scheduled repeating timer fires from the run loop, and stops when it is
    /// invalidated.
    #[test]
    fn a_scheduled_timer_fires_until_it_is_invalidated() {
        let target = target(c"RosemaryTestRepeatingTarget", repeated);
        REPEATED.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:"),
                0.005,
                target,
                objc::sel::get("tick:"),
                std::ptr::null_mut(),
                1,
            )
        };
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 1);

        for _ in 0..100 {
            if REPEATED.load(Ordering::SeqCst) >= 2 {
                break;
            }
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert!(
            REPEATED.load(Ordering::SeqCst) >= 2,
            "the timer did not repeat"
        );

        // SAFETY: `-invalidate` is `void (id, SEL)`.
        unsafe { invalidate(timer, objc::sel::get("invalidate")) };
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
        let after = REPEATED.load(Ordering::SeqCst);
        for _ in 0..5 {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(
            REPEATED.load(Ordering::SeqCst),
            after,
            "it fired after invalidation"
        );
    }

    /// A non-repeating timer invalidates itself, which is what stops a
    /// one-shot from becoming a frame loop.
    #[test]
    fn a_one_shot_timer_stops_itself() {
        let target = target(c"RosemaryTestOneShotTarget", once);
        ONCE.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:"),
                0.005,
                target,
                objc::sel::get("tick:"),
                std::ptr::null_mut(),
                0,
            )
        };
        for _ in 0..100 {
            if ONCE.load(Ordering::SeqCst) >= 1 {
                break;
            }
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(
            ONCE.load(Ordering::SeqCst),
            1,
            "a one-shot fired more than once"
        );
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
    }

    static BLOCK_FIRED: AtomicUsize = AtomicUsize::new(0);
    static BLOCK_TIMER: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn block_body(_block: Id, timer: Id) {
        BLOCK_FIRED.fetch_add(1, Ordering::SeqCst);
        BLOCK_TIMER.store(timer as usize, Ordering::SeqCst);
    }

    /// A block timer calls its block with the timer, and a one-shot stops
    /// itself as the selector form does.
    #[test]
    fn a_block_timer_passes_itself_to_its_block() {
        crate::bootstrap();
        let block = crate::block::fake::block(block_body as *const c_void);
        BLOCK_FIRED.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_block_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:repeats:block:"),
                0.005,
                0,
                block.id(),
            )
        };
        for _ in 0..100 {
            if BLOCK_FIRED.load(Ordering::SeqCst) >= 1 {
                break;
            }
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(BLOCK_FIRED.load(Ordering::SeqCst), 1);
        assert_eq!(BLOCK_TIMER.load(Ordering::SeqCst), timer as usize);
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
    }

    /// Cancelling by selector and argument removes only the request made with
    /// that argument; the target's other delayed performs still run.
    #[test]
    fn cancelling_a_delayed_perform_spares_other_arguments() {
        let receiver = target(c"RosemaryTestCancelledPerformTarget", record_argument);
        let kept = target(c"RosemaryTestCancelledPerformKept", once);
        let cancelled = target(c"RosemaryTestCancelledPerformDropped", once);
        CANCEL_ARGUMENTS.lock().unwrap().clear();
        let tick = objc::sel::get("tick:");
        // SAFETY: live objects; `tick:` takes one object.
        unsafe {
            for argument in [cancelled, kept] {
                perform_after_delay(receiver, std::ptr::null(), tick, argument, 0.005);
            }
            cancel_previous_performs_matching(
                std::ptr::null_mut(),
                std::ptr::null(),
                receiver,
                tick,
                cancelled,
            );
        }
        for _ in 0..100 {
            if !CANCEL_ARGUMENTS.lock().unwrap().is_empty() {
                break;
            }
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(*CANCEL_ARGUMENTS.lock().unwrap(), [kept as usize]);
    }

    /// Cancelling by target alone removes every delayed perform on it.
    #[test]
    fn cancelling_by_target_removes_every_delayed_perform() {
        let receiver = target(c"RosemaryTestCancelAllTarget", count_cancel_all);
        CANCEL_ALL.store(0, Ordering::SeqCst);
        // SAFETY: a live object; `tick:` takes one object.
        unsafe {
            for _ in 0..2 {
                perform_after_delay(
                    receiver,
                    std::ptr::null(),
                    objc::sel::get("tick:"),
                    std::ptr::null_mut(),
                    0.005,
                );
            }
            cancel_previous_performs(std::ptr::null_mut(), std::ptr::null(), receiver);
        }
        for _ in 0..5 {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(CANCEL_ALL.load(Ordering::SeqCst), 0);
    }

    /// A date is seconds since Apple's epoch, and the Unix conversion is the
    /// difference between the two - which is the one number here that can be
    /// wrong by thirty years without looking wrong.
    #[test]
    fn a_date_agrees_with_the_unix_epoch() {
        crate::bootstrap();
        let d = date(0.0);
        // SAFETY: both are `double (id, SEL)`.
        unsafe {
            assert_eq!(
                time_interval_since_1970(d, objc::sel::get("timeIntervalSince1970")),
                UNIX_TO_REFERENCE
            );
            assert_eq!(
                time_interval_since_reference(d, objc::sel::get("timeIntervalSinceReferenceDate")),
                0.0
            );
        }
    }
}
