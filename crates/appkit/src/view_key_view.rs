use super::*;

#[derive(Default)]
struct Links {
    next: HashMap<usize, usize>,
    previous: HashMap<usize, usize>,
    automatic: HashMap<usize, (usize, usize)>,
}

fn links() -> &'static Mutex<Links> {
    static LINKS: std::sync::OnceLock<Mutex<Links>> = std::sync::OnceLock::new();
    LINKS.get_or_init(|| Mutex::new(Links::default()))
}

unsafe fn get(receiver: Id, selector: &str) -> Id {
    let send: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector))) }
}

unsafe fn set(receiver: Id, selector: &str, value: Id) {
    let send: unsafe extern "C" fn(Id, Sel, Id) =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { darwin::call_as_darwin!(send(receiver, objc::sel::get(selector), value)) };
}

pub(super) unsafe extern "C" fn set_next_key_view(receiver: Id, _sel: Sel, next: Id) {
    if !next.is_null() {
        unsafe { set(next, "_primitiveSetPreviousKeyView:", receiver) };
    } else {
        let old = unsafe { get(receiver, "nextKeyView") };
        if !old.is_null() && unsafe { get(old, "previousKeyView") } == receiver {
            unsafe { set(old, "_primitiveSetPreviousKeyView:", std::ptr::null_mut()) };
        }
    }
    unsafe { set(receiver, "_primitiveSetNextKeyView:", next) };
}

pub(super) unsafe extern "C" fn next_key_view(receiver: Id, _sel: Sel) -> Id {
    neighbor(receiver, false)
}

pub(super) unsafe extern "C" fn previous_key_view(receiver: Id, _sel: Sel) -> Id {
    neighbor(receiver, true)
}

fn neighbor(receiver: Id, previous: bool) -> Id {
    let links = links().lock().unwrap_or_else(|e| e.into_inner());
    let receiver = receiver as usize;
    let explicit = if previous {
        &links.previous
    } else {
        &links.next
    };
    explicit
        .get(&receiver)
        .copied()
        .or_else(|| {
            let &(next, back) = links.automatic.get(&receiver)?;
            Some(if previous { back } else { next })
        })
        .unwrap_or(0) as Id
}

pub(super) fn default_loop(root: Id, views: &[Id], ordered: &[Id]) {
    let mut links = links().lock().unwrap_or_else(|e| e.into_inner());
    for &view in views {
        links.automatic.remove(&(view as usize));
    }
    let Some((&first, &last)) = ordered.first().zip(ordered.last()) else {
        return;
    };
    for (at, &view) in ordered.iter().enumerate() {
        let next = ordered.get(at + 1).copied().unwrap_or(first);
        let previous = at.checked_sub(1).map_or(last, |at| ordered[at]);
        links
            .automatic
            .insert(view as usize, (next as usize, previous as usize));
    }
    links
        .automatic
        .entry(root as usize)
        .or_insert((first as usize, last as usize));
}

pub(super) fn forget_automatic(view: Id) {
    let view = view as usize;
    links()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .automatic
        .retain(|&from, pair| from != view && pair.0 != view && pair.1 != view);
}

fn replace(table: &mut HashMap<usize, usize>, receiver: Id, value: Id) {
    if value.is_null() {
        table.remove(&(receiver as usize));
    } else {
        table.insert(receiver as usize, value as usize);
    }
}

pub(super) unsafe extern "C" fn primitive_set_next(receiver: Id, _sel: Sel, next: Id) {
    replace(
        &mut links().lock().unwrap_or_else(|e| e.into_inner()).next,
        receiver,
        next,
    );
    // FIXME (ACCURACY): Native key-group invalidation is unported.
}

pub(super) unsafe extern "C" fn primitive_set_previous(receiver: Id, _sel: Sel, previous: Id) {
    replace(
        &mut links().lock().unwrap_or_else(|e| e.into_inner()).previous,
        receiver,
        previous,
    );
}

unsafe fn valid(receiver: Id, selector: &str) -> Id {
    let can_become_key: unsafe extern "C" fn(Id, Sel) -> u8 =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    let mut visited = Vec::new();
    let mut candidate = unsafe { get(receiver, selector) };
    while !candidate.is_null() && candidate != receiver && !visited.contains(&candidate) {
        if !is_hidden_or_has_hidden_ancestor(candidate)
            && unsafe {
                darwin::call_as_darwin!(can_become_key(
                    candidate,
                    objc::sel::get("canBecomeKeyView"),
                ))
            } != 0
        {
            break;
        }
        visited.push(candidate);
        candidate = unsafe { get(candidate, selector) };
    }
    if candidate == receiver || visited.contains(&candidate) {
        candidate = std::ptr::null_mut();
    }
    // FIXME (ACCURACY): Key-loop grouping/redirection is not implemented yet.
    candidate
}

pub(super) unsafe extern "C" fn next_valid_key_view(receiver: Id, _sel: Sel) -> Id {
    unsafe { valid(receiver, "nextKeyView") }
}

pub(super) unsafe extern "C" fn previous_valid_key_view(receiver: Id, _sel: Sel) -> Id {
    unsafe { valid(receiver, "previousKeyView") }
}

pub(super) unsafe extern "C" fn remove_from_loop(receiver: Id, _sel: Sel) {
    forget_automatic(receiver);
    let nil = std::ptr::null_mut();
    let previous = unsafe { get(receiver, "previousKeyView") };
    if !previous.is_null() && unsafe { get(previous, "nextKeyView") } == receiver {
        unsafe { set(previous, "setNextKeyView:", nil) };
    }
    unsafe { set(receiver, "setNextKeyView:", nil) };
    let next = unsafe { get(receiver, "nextKeyView") };
    if !next.is_null() && unsafe { get(next, "previousKeyView") } == receiver {
        unsafe { set(next, "_primitiveSetPreviousKeyView:", nil) };
    }
    unsafe {
        set(receiver, "_primitiveSetNextKeyView:", nil);
        set(receiver, "_primitiveSetPreviousKeyView:", nil);
    }
    let send: unsafe extern "C" fn(Id, Sel) = unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe {
        darwin::call_as_darwin!(send(receiver, objc::sel::get("_removeNextPointersToMe")));
        darwin::call_as_darwin!(send(
            receiver,
            objc::sel::get("_removePreviousPointersToMe")
        ));
    }
}

unsafe fn remove_incoming(receiver: Id, previous: bool) {
    // A next-link callback may change the backward links before their scan.
    let views = {
        let links = links().lock().unwrap_or_else(|e| e.into_inner());
        let table = if previous {
            &links.previous
        } else {
            &links.next
        };
        table
            .iter()
            .filter_map(|(&view, &to)| (to == receiver as usize).then_some(view))
            .collect::<Vec<_>>()
    };
    let selector = if previous {
        "_primitiveSetPreviousKeyView:"
    } else {
        "setNextKeyView:"
    };
    for view in views {
        unsafe { set(view as Id, selector, std::ptr::null_mut()) };
    }
}

pub(super) unsafe extern "C" fn remove_next_pointers(receiver: Id, _sel: Sel) {
    unsafe { remove_incoming(receiver, false) };
}

pub(super) unsafe extern "C" fn remove_previous_pointers(receiver: Id, _sel: Sel) {
    unsafe { remove_incoming(receiver, true) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Id {
        crate::bootstrap();
        objc::object::create_instance(objc::class::lookup(c"NSView").unwrap(), 0)
    }

    #[test]
    fn rewiring_keeps_the_old_backward_link_until_explicitly_removed() {
        let (a, b, c) = (view(), view(), view());
        unsafe {
            set_next_key_view(a, Sel::default(), b);
            set_next_key_view(a, Sel::default(), c);
            assert_eq!(get(b, "previousKeyView"), a);
            assert_eq!(get(c, "previousKeyView"), a);
            set_next_key_view(a, Sel::default(), std::ptr::null_mut());
            assert!(get(c, "previousKeyView").is_null());
            assert_eq!(get(b, "previousKeyView"), a);
            remove_from_loop(a, Sel::default());
            assert!(get(b, "previousKeyView").is_null());
        }
        for view in [a, b, c] {
            objc::arc::release(view);
        }
    }

    #[test]
    fn freeing_a_key_view_clears_all_incoming_links_without_bridging() {
        let (a, b, c, d) = (view(), view(), view(), view());
        unsafe {
            set_next_key_view(a, Sel::default(), b);
            set_next_key_view(d, Sel::default(), b);
            set_next_key_view(b, Sel::default(), c);
        }
        objc::arc::release(b);
        unsafe {
            assert!(get(a, "nextKeyView").is_null());
            assert!(get(d, "nextKeyView").is_null());
            assert!(get(c, "previousKeyView").is_null());
        }
        for view in [a, c, d] {
            objc::arc::release(view);
        }
    }

    #[test]
    fn backward_link_cleanup_observes_changes_from_forward_link_callbacks() {
        static TARGETS: Mutex<(usize, usize)> = Mutex::new((0, 0));
        unsafe extern "C" fn change_previous(receiver: Id, selector: Sel, next: Id) {
            let (from, to) = *TARGETS.lock().unwrap();
            if next.is_null() && from != 0 {
                unsafe { primitive_set_previous(from as Id, Sel::default(), to as Id) };
            }
            unsafe { set_next_key_view(receiver, selector, next) };
        }
        let (a, c, d) = (view(), view(), view());
        let class = objc::class::allocate_pair(
            objc::class::lookup(c"NSView"),
            c"IncomingLinkMutationView",
            0,
        )
        .unwrap();
        class.add_method(
            objc::sel::get("setNextKeyView:"),
            change_previous as objc::class::Imp,
            c"v24@0:8@16",
        );
        objc::class::register_pair(class);
        let b = objc::object::create_instance(class, 0);
        unsafe {
            set_next_key_view(b, Sel::default(), a);
            set_next_key_view(d, Sel::default(), a);
            *TARGETS.lock().unwrap() = (c as usize, a as usize);
            remove_from_loop(a, Sel::default());
            assert!(get(c, "previousKeyView").is_null());
        }
        *TARGETS.lock().unwrap() = (0, 0);
        for view in [a, b, c, d] {
            objc::arc::release(view);
        }
    }
}
