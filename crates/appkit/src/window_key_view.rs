use super::{Id, Sel, is_window, window_of};

/// NSSelectionDirection. An allocated window's zero means a direct selection.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum Direction {
    Direct = 0,
    Next = 1,
    Previous = 2,
}

impl Direction {
    fn neighbor(self) -> &'static str {
        match self {
            Self::Next => "nextValidKeyView",
            Self::Previous => "previousValidKeyView",
            Self::Direct => unreachable!("a direct selection has no neighbor"),
        }
    }

    fn follow(self) -> &'static str {
        match self {
            Self::Next => "selectKeyViewFollowingView:",
            Self::Previous => "selectKeyViewPrecedingView:",
            Self::Direct => unreachable!("a direct selection does not traverse"),
        }
    }
}

pub(super) unsafe extern "C" fn selection_direction(window: Id, _sel: Sel) -> usize {
    window_of(window).key_view_direction as usize
}

pub(super) unsafe extern "C" fn autorecalculates(window: Id, _sel: Sel) -> u8 {
    u8::from(window_of(window).autorecalculates_key_view_loop)
}

pub(super) unsafe extern "C" fn set_autorecalculates(window: Id, _sel: Sel, enabled: u8) {
    window_of(window).autorecalculates_key_view_loop = enabled != 0;
}

pub(super) unsafe extern "C" fn recalculate_if_needed(window: Id, _sel: Sel) {
    let needed = {
        let window = window_of(window);
        window.autorecalculates_key_view_loop && window.key_view_loop_dirty
    };
    if needed {
        unsafe { send_void(window, "recalculateKeyViewLoop") };
    }
}

struct Holding(Id);

impl Holding {
    fn retain(object: Id) -> Self {
        Self(objc::arc::retain(object))
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

struct Selection {
    window: Holding,
}

impl Selection {
    fn begin(window: Id, direction: Direction) -> Self {
        let held = Holding::retain(window);
        window_of(window).key_view_direction = direction;
        Self { window: held }
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        // A nested selection clears to direct too, rather than restoring the
        // outer call's direction after returning from a responder callback.
        window_of(self.window.0).key_view_direction = Direction::Direct;
    }
}

unsafe fn object(receiver: Id, selector: &str) -> Id {
    let send: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) }
}

unsafe fn send_void(receiver: Id, selector: &str) {
    let send: unsafe extern "C" fn(Id, Sel) = unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) };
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

unsafe fn make_first_responder(window: Id, candidate: Id) {
    let send: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(send(
            window,
            objc::sel::get("makeFirstResponder:"),
            candidate
        ))
    };
}

unsafe fn select(window: Id, from: Id, direction: Direction) {
    let from = Holding::retain(from);
    unsafe { send_void(window, "_recalculateKeyViewLoopIfNeeded") };
    let neighbor = direction.neighbor();
    if from.0.is_null() || !unsafe { responds(from.0, neighbor) } {
        return;
    }
    let _direction = Selection::begin(window, direction);
    let candidate = Holding::retain(unsafe { object(from.0, neighbor) });
    if candidate.0.is_null() {
        return;
    }
    let destination = Holding::retain(unsafe { object(candidate.0, "window") });
    if destination.0 == window {
        unsafe { make_first_responder(window, candidate.0) };
    } else if is_window(destination.0)
        && (unsafe { flag(window, "_keyViewLoopsMayCrossWindows") }
            || unsafe { flag(destination.0, "_keyViewLoopsMayCrossWindows") })
    {
        unsafe { make_first_responder(destination.0, candidate.0) };
        if unsafe { flag(window, "isKeyWindow") } {
            let send: unsafe extern "C" fn(Id, Sel) =
                unsafe { std::mem::transmute(objc::msg::entry()) };
            unsafe {
                darwin::call_as_darwin!(send(destination.0, objc::sel::get("makeKeyWindow")))
            };
        }
    }
}

unsafe fn select_from_current(window: Id, direction: Direction) {
    let current = Holding(objc::arc::load_weak_retained(
        &mut window_of(window).first_responder,
    ));
    let initial;
    let from = if current.0.is_null() || current.0 == window {
        initial = Holding::retain(unsafe { object(window, "initialFirstResponder") });
        if !initial.0.is_null()
            && unsafe { flag(initial.0, "acceptsFirstResponder") }
            // Full Keyboard Access is disabled in this runtime.
            && unsafe { responds(initial.0, "needsPanelToBecomeKey") }
            && unsafe { flag(initial.0, "needsPanelToBecomeKey") }
        {
            let _direction = Selection::begin(window, direction);
            unsafe { make_first_responder(window, initial.0) };
            return;
        }
        initial.0
    } else {
        // A shared field editor traverses from the text field it belongs to.
        crate::text::input_area(current.0)
    };
    let send: unsafe extern "C" fn(Id, Sel, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(window, objc::sel::get(direction.follow()), from)) };
}

pub(super) unsafe extern "C" fn select_following(window: Id, _sel: Sel, view: Id) {
    unsafe { select(window, view, Direction::Next) }
}

pub(super) unsafe extern "C" fn select_preceding(window: Id, _sel: Sel, view: Id) {
    unsafe { select(window, view, Direction::Previous) }
}

pub(super) unsafe extern "C" fn select_next(window: Id, _sel: Sel, _sender: Id) {
    unsafe { select_from_current(window, Direction::Next) }
}

pub(super) unsafe extern "C" fn select_previous(window: Id, _sel: Sel, _sender: Id) {
    unsafe { select_from_current(window, Direction::Previous) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static NEST: Cell<bool> = const { Cell::new(false) };
        static BECAME: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn yes(_view: Id, _sel: Sel) -> u8 {
        1
    }

    unsafe extern "C" fn became(view: Id, _sel: Sel) -> u8 {
        let window = unsafe { object(view, "window") };
        let direction: unsafe extern "C" fn(Id, Sel) -> usize =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let read = || unsafe { direction(window, objc::sel::get("keyViewSelectionDirection")) };
        BECAME.with(|seen| seen.borrow_mut().push(read()));
        if NEST.replace(false) {
            unsafe { select_preceding(window, Sel::default(), view) };
            BECAME.with(|seen| seen.borrow_mut().push(read()));
        }
        1
    }

    #[test]
    fn key_view_direction_is_visible_to_callbacks_and_clears_after_selection() {
        crate::bootstrap();
        let base = objc::class::lookup(c"NSView").unwrap();
        let class = objc::class::allocate_pair(Some(base), c"DirectionRecordingNSView", 0).unwrap();
        for name in ["acceptsFirstResponder", "needsPanelToBecomeKey"] {
            class.add_method(objc::sel::get(name), yes as _, c"c16@0:8");
        }
        class.add_method(
            objc::sel::get("becomeFirstResponder"),
            became as _,
            c"c16@0:8",
        );
        objc::class::register_pair(class);
        let a = Holding(objc::object::create_instance(class, 0));
        let b = Holding(objc::object::create_instance(class, 0));
        let window = Holding(objc::object::create_instance(
            objc::class::lookup(c"NSWindow").unwrap(),
            0,
        ));
        let window_id = window.0;
        let nil = std::ptr::null_mut();
        // SAFETY: typed sends match the installed methods on live objects.
        unsafe {
            crate::view::set_window(a.0, window_id);
            crate::view::set_window(b.0, window_id);
            let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let direction: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let read = || direction(window_id, objc::sel::get("keyViewSelectionDirection"));
            send(a.0, objc::sel::get("setNextKeyView:"), b.0);
            send(b.0, objc::sel::get("setNextKeyView:"), a.0);
            send(window_id, objc::sel::get("setInitialFirstResponder:"), a.0);
            assert_eq!(read(), 0);

            send(window_id, objc::sel::get("selectNextKeyView:"), nil);
            assert_eq!(object(window_id, "firstResponder"), a.0);
            assert_eq!(read(), 0);
            send(window_id, objc::sel::get("insertTab:"), nil);
            assert_eq!(object(window_id, "firstResponder"), b.0);
            assert_eq!(read(), 0);
            send(window_id, objc::sel::get("insertBacktab:"), nil);
            assert_eq!(object(window_id, "firstResponder"), a.0);
            assert_eq!(read(), 0);

            make_first_responder(window_id, b.0);
            assert_eq!(object(window_id, "firstResponder"), b.0);
            NEST.set(true);
            send(window_id, objc::sel::get("selectNextKeyView:"), nil);
            assert_eq!(object(window_id, "firstResponder"), b.0);
            assert_eq!(read(), 0);
            BECAME.with(|seen| assert_eq!(*seen.borrow(), [1, 1, 2, 0, 1, 2, 0]));
            crate::view::set_window(a.0, nil);
            crate::view::set_window(b.0, nil);
        }
    }
}
