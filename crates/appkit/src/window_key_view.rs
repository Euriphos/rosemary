use super::*;

const DIRECT: usize = 0;
const NEXT: usize = 1;
const PREVIOUS: usize = 2;

pub(super) unsafe extern "C" fn selection_direction(receiver: Id, _sel: Sel) -> usize {
    window_of(receiver).key_view_selection_direction & 3
}

pub(super) unsafe extern "C" fn may_cross_windows(_receiver: Id, _sel: Sel) -> u8 {
    0
}

pub(super) unsafe extern "C" fn autorecalculates(receiver: Id, _sel: Sel) -> u8 {
    u8::from(window_of(receiver).autorecalculates_key_view_loop)
}

pub(super) unsafe extern "C" fn set_autorecalculates(receiver: Id, _sel: Sel, enabled: u8) {
    window_of(receiver).autorecalculates_key_view_loop = enabled != 0;
}

pub(super) unsafe extern "C" fn set_needs_recalculation(receiver: Id, _sel: Sel, dirty: u8) {
    let window = window_of(receiver);
    window.key_view_loop_dirty = window.autorecalculates_key_view_loop && dirty != 0;
}

pub(super) unsafe extern "C" fn recalculate_if_needed(receiver: Id, _sel: Sel) {
    if window_of(receiver).autorecalculates_key_view_loop {
        recalculate_if_dirty(receiver);
    }
}

pub(super) fn recalculate_if_dirty(receiver: Id) {
    if window_of(receiver).key_view_loop_dirty {
        unsafe { send_void(receiver, "recalculateKeyViewLoop") };
    }
}

unsafe fn send_void(receiver: Id, selector: &str) {
    let send: unsafe extern "C" fn(Id, Sel) = unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) };
}

struct ViewSnapshot(Vec<Id>);

impl Drop for ViewSnapshot {
    fn drop(&mut self) {
        self.0.drain(..).for_each(objc::arc::release);
    }
}

pub(super) unsafe extern "C" fn recalculate(receiver: Id, _sel: Sel) {
    let window = window_of(receiver);
    window.key_view_loop_dirty = false;
    let root = window.content_view;
    if !crate::view::is_view(root) {
        return;
    }
    let mut views = ViewSnapshot(vec![objc::arc::retain(root)]);
    let mut seen = std::collections::HashSet::from([root]);
    let mut at = 0;
    while let Some(&view) = views.0.get(at) {
        for child in unsafe { crate::view::children(view) } {
            if seen.insert(child) {
                views.0.push(objc::arc::retain(child));
            }
        }
        at += 1;
    }
    let mut ordered: Vec<_> = views
        .0
        .iter()
        .copied()
        .filter(|&view| can_tab_to(view))
        .filter(|&view| unsafe { crate::view::window_of(view) } == receiver)
        .map(|view| (view, crate::view::rect_in_window(view)))
        .collect();
    // FIXME (ACCURACY): Native key groups, toolbar and titlebar accessories
    // have separate ordering rules. This orders the content hierarchy.
    ordered.sort_by(|(_, a), (_, b)| {
        (b.origin.y + b.size.height)
            .total_cmp(&(a.origin.y + a.size.height))
            .then_with(|| a.origin.x.total_cmp(&b.origin.x))
    });
    let ordered: Vec<_> = ordered.into_iter().map(|(view, _)| view).collect();
    crate::view::set_default_key_view_loop(root, &views.0, &ordered);
}

pub(super) fn can_tab_to(view: Id) -> bool {
    if crate::view::is_hidden_or_has_hidden_ancestor(view) {
        return false;
    }
    let Some(class) = (unsafe { objc::object::class_of(view) }) else {
        return false;
    };
    let base = objc::class::lookup(c"NSView").unwrap();
    let can = objc::sel::get("canBecomeKeyView");
    let accepts = objc::sel::get("acceptsFirstResponder");
    let custom = |selector| {
        class.method(selector).map(|method| method.implementation())
            != base.method(selector).map(|method| method.implementation())
    };
    let control = class.chain().any(|class| class.name_str() == "NSControl");
    // The base view answers YES for manual links and responder tests.
    // Automatic traversal includes controls and views opting in.
    (control || custom(can) || custom(accepts))
        && unsafe { flag(view, "canBecomeKeyView") && flag(view, "acceptsFirstResponder") }
}

unsafe fn object(receiver: Id, selector: &str) -> Id {
    let send: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) }
}

unsafe fn flag(receiver: Id, selector: &str) -> bool {
    let send: unsafe extern "C" fn(Id, Sel) -> u8 =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) != 0 }
}

unsafe fn responds(receiver: Id, selector: &str) -> bool {
    let send: unsafe extern "C" fn(Id, Sel, Sel) -> u8 =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(send(
            receiver,
            objc::sel::get("respondsToSelector:"),
            objc::sel::get(selector),
        )) != 0
    }
}

unsafe fn select(receiver: Id, view: Id, direction: usize) {
    let send: unsafe extern "C" fn(Id, Sel) = unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { send_void(receiver, "_recalculateKeyViewLoopIfNeeded") };
    let selector = if direction == NEXT {
        "nextValidKeyView"
    } else {
        "previousValidKeyView"
    };
    if view.is_null() || !unsafe { responds(view, selector) } {
        return;
    }
    window_of(receiver).key_view_selection_direction = direction;
    let candidate = unsafe { object(view, selector) };
    if !candidate.is_null() {
        let destination = unsafe { object(candidate, "window") };
        let same_window = destination == receiver;
        if same_window
            || unsafe { flag(receiver, "_keyViewLoopsMayCrossWindows") }
            || unsafe { flag(destination, "_keyViewLoopsMayCrossWindows") }
        {
            let make: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                unsafe { std::mem::transmute(objc::msg::entry()) };
            unsafe {
                darwin::call_as_darwin!(make(
                    destination,
                    objc::sel::get("makeFirstResponder:"),
                    candidate,
                ));
                if !same_window && flag(receiver, "isKeyWindow") {
                    darwin::call_as_darwin!(send(destination, objc::sel::get("makeKeyWindow")));
                }
            }
        }
    }
    // Nested selections also clear to direct; they do not restore the old value.
    window_of(receiver).key_view_selection_direction = DIRECT;
}

pub(super) unsafe extern "C" fn select_following(receiver: Id, _sel: Sel, view: Id) {
    unsafe { select(receiver, view, NEXT) };
}

pub(super) unsafe extern "C" fn select_preceding(receiver: Id, _sel: Sel, view: Id) {
    unsafe { select(receiver, view, PREVIOUS) };
}

unsafe fn select_from_current(receiver: Id, direction: usize) {
    let current = crate::text::input_area(window_of(receiver).first_responder);
    let view = if crate::view::is_view(current) {
        current
    } else {
        let initial = window_of(receiver).initial_first_responder;
        if !initial.is_null()
            && unsafe { flag(initial, "acceptsFirstResponder") }
            && !crate::view::is_hidden_or_has_hidden_ancestor(initial)
        {
            window_of(receiver).key_view_selection_direction = direction;
            let make: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                unsafe { std::mem::transmute(objc::msg::entry()) };
            unsafe {
                darwin::call_as_darwin!(make(
                    receiver,
                    objc::sel::get("makeFirstResponder:"),
                    initial
                ))
            };
            window_of(receiver).key_view_selection_direction = DIRECT;
            return;
        }
        window_of(receiver).content_view
    };
    let selector = if direction == NEXT {
        "selectKeyViewFollowingView:"
    } else {
        "selectKeyViewPrecedingView:"
    };
    let select: unsafe extern "C" fn(Id, Sel, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(select(receiver, objc::sel::get(selector), view)) };
}

pub(super) unsafe extern "C" fn select_next(receiver: Id, _sel: Sel, _sender: Id) {
    unsafe { select_from_current(receiver, NEXT) };
}

pub(super) unsafe extern "C" fn select_previous(receiver: Id, _sel: Sel, _sender: Id) {
    unsafe { select_from_current(receiver, PREVIOUS) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static NEST: AtomicBool = AtomicBool::new(false);
    static OBSERVED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "C" fn became(receiver: Id, _sel: Sel) -> u8 {
        let window = unsafe { object(receiver, "window") };
        OBSERVED
            .lock()
            .unwrap()
            .push(unsafe { selection_direction(window, Sel::default()) });
        if NEST.swap(false, Ordering::Relaxed) {
            unsafe { select_preceding(window, Sel::default(), receiver) };
            OBSERVED
                .lock()
                .unwrap()
                .push(unsafe { selection_direction(window, Sel::default()) });
        }
        1
    }

    #[test]
    fn key_traversal_builds_and_refreshes_an_unwired_content_loop() {
        crate::bootstrap();
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        let root = objc::object::create_instance(objc::class::lookup(c"NSView").unwrap(), 0);
        let button = objc::class::lookup(c"NSButton").unwrap();
        let left = objc::object::create_instance(button, 0);
        let right = objc::object::create_instance(button, 0);
        let sel = Sel::default();
        unsafe {
            crate::view::init_with_frame(root, sel, focus_rect(0.0, 200.0));
            crate::view::init_with_frame(left, sel, focus_rect(10.0, 30.0));
            crate::view::init_with_frame(right, sel, focus_rect(50.0, 30.0));
            set_content_view(window, sel, root);
            let add: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(add(root, objc::sel::get("addSubview:"), right));
            darwin::call_as_darwin!(add(root, objc::sel::get("addSubview:"), left));
            assert_eq!(autorecalculates(window, sel), 0);
            assert!(!window_of(window).key_view_loop_dirty);
            set_up_first_responder(window);
            assert_eq!(window_of(window).initial_first_responder, root);
            assert_eq!(window_of(window).first_responder, left);
            select_following(window, sel, left);
            assert_eq!(window_of(window).first_responder, right);
            select_preceding(window, sel, right);
            assert_eq!(window_of(window).first_responder, left);
            set_autorecalculates(window, sel, 1);
            assert!(!window_of(window).key_view_loop_dirty);
            let hide: unsafe extern "C" fn(Id, Sel, u8) = std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(hide(left, objc::sel::get("setHidden:"), 1));
            assert!(window_of(window).key_view_loop_dirty);
            select_following(window, sel, root);
            assert_eq!(window_of(window).first_responder, right);
        }
        for object in [left, right, root, window] {
            objc::arc::release(object);
        }
    }

    fn focus_rect(x: f64, width: f64) -> NSRect {
        NSRect {
            origin: NSPoint { x, y: 0.0 },
            size: NSSize {
                width,
                height: 30.0,
            },
        }
    }

    #[test]
    fn responder_callbacks_see_the_direction_and_nested_selections_clear_it() {
        crate::bootstrap();
        let class = objc::class::allocate_pair(
            objc::class::lookup(c"NSView"),
            c"DirectionReportingKeyView",
            0,
        )
        .unwrap();
        class.add_method(
            objc::sel::get("becomeFirstResponder"),
            became as objc::class::Imp,
            c"c16@0:8",
        );
        objc::class::register_pair(class);
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        let (a, b) = (
            objc::object::create_instance(class, 0),
            objc::object::create_instance(class, 0),
        );
        unsafe {
            crate::view::set_window(a, window);
            crate::view::set_window(b, window);
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(set(a, objc::sel::get("setNextKeyView:"), b));
            assert_eq!(selection_direction(window, Sel::default()), DIRECT);
            select_following(window, Sel::default(), a);
            assert_eq!(first_responder(window, Sel::default()), b);
            assert_eq!(selection_direction(window, Sel::default()), DIRECT);
            select_preceding(window, Sel::default(), b);
            assert_eq!(first_responder(window, Sel::default()), a);
            assert_eq!(*OBSERVED.lock().unwrap(), [NEXT, PREVIOUS]);
            OBSERVED.lock().unwrap().clear();
            NEST.store(true, Ordering::Relaxed);
            select_following(window, Sel::default(), a);
            assert_eq!(*OBSERVED.lock().unwrap(), [NEXT, PREVIOUS, DIRECT]);
            assert_eq!(selection_direction(window, Sel::default()), DIRECT);
        }
        for view in [a, b] {
            unsafe { crate::view::set_window(view, std::ptr::null_mut()) };
            objc::arc::release(view);
        }
        objc::arc::release(window);
    }
}
