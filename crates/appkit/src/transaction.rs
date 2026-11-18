//! `CATransaction`: nested groups of layer changes, one stack per thread.
//!
//! Layer changes here apply as they are made and nothing animates implicitly,
//! transactions hold their settings and callbacks while the host applies layer changes.

use std::cell::{OnceCell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;

use corefoundation::{base::CFTypeRef, runloop};

use objc::object::Id;
use objc::sel::Sel;

use crate::define::class_methods;

/// `+animationDuration`'s default.
const DEFAULT_DURATION: f64 = 0.25;

// CATransactionInternal's execution order, which differs from the phase numbers.
const COMMIT_PHASES: [usize; 6] = [4, 0, 3, 1, 2, 5];
const COMMIT_OBSERVER_ORDER: isize = 2_000_000;

struct CommitHandler(Id);

impl Drop for CommitHandler {
    fn drop(&mut self) {
        objc::block::release(self.0);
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
    /// A copied `void (^)(void)`, run when the transaction commits.
    completion: Option<Id>,
    // Commit handlers belong to the outermost transaction.
    handlers: [Vec<CommitHandler>; COMMIT_PHASES.len()],
    commit_phase: Option<usize>,
}

thread_local! {
    /// The innermost transaction last.
    static STACK: RefCell<Vec<Transaction>> = const { RefCell::new(Vec::new()) };
    static COMMIT_OBSERVER: OnceCell<Arc<runloop::Observer>> = const { OnceCell::new() };
}

/// The innermost transaction, opening the implicit one if nothing is begun.
fn with_current<T>(f: impl FnOnce(&mut Transaction) -> T) -> T {
    STACK.with(|stack| {
        let mut stack = stack.borrow_mut();
        if stack.is_empty() {
            stack.push(Transaction {
                implicit: true,
                ..Transaction::default()
            });
        }
        f(stack.last_mut().expect("just pushed"))
    })
}

/// The innermost value of a setting, or `default` if no level set it.
fn lookup<T>(setting: impl Fn(&Transaction) -> Option<T>, default: T) -> T {
    STACK.with(|stack| {
        stack
            .borrow()
            .iter()
            .rev()
            .find_map(setting)
            .unwrap_or(default)
    })
}

unsafe extern "C" fn begin(_class: Id, _sel: Sel) {
    STACK.with(|stack| stack.borrow_mut().push(Transaction::default()));
}

/// Invoke a copied `void (^)(void)` block with its guest ABI.
fn invoke(block: Id) {
    // SAFETY: the handlers and completion setters take blocks with this signature.
    unsafe {
        if let Some(invoke) = objc::block::invoke(block) {
            let call: unsafe extern "C" fn(Id) = std::mem::transmute(invoke);
            darwin::call_as_darwin!(call(block));
        }
    }
}

/// Pop the innermost transaction and run its completion block.
///
/// FIXME (ACCURACY): Core Animation runs a completion block once the
/// animations added inside its transaction finish; this runs it at commit.
fn commit_innermost() {
    let (depth, root_committing) = STACK.with(|stack| {
        let stack = stack.borrow();
        (
            stack.len(),
            stack
                .first()
                .is_some_and(|root| root.commit_phase.is_some()),
        )
    });
    let done = match depth {
        0 => return,
        1 if root_committing => return,
        1 => {
            for (position, phase) in COMMIT_PHASES.into_iter().enumerate() {
                let handlers = STACK.with(|stack| {
                    let mut stack = stack.borrow_mut();
                    let root = &mut stack[0];
                    root.commit_phase = Some(position);
                    std::mem::take(&mut root.handlers[phase])
                });
                // QuartzCore prepends new blocks to the phase's handler list.
                for handler in handlers.into_iter().rev() {
                    invoke(handler.0);
                }
            }
            Some(STACK.with(|stack| stack.borrow_mut().remove(0)))
        }
        _ => STACK.with(|stack| stack.borrow_mut().pop()),
    };
    if let Some(block) = done.and_then(|transaction| transaction.completion) {
        invoke(block);
        objc::block::release(block);
    }
}

unsafe extern "C" fn commit(_class: Id, _sel: Sel) {
    commit_innermost();
}

fn commit_implicit() {
    let only_implicit = STACK.with(|stack| {
        let stack = stack.borrow();
        stack.len() == 1 && stack[0].implicit
    });
    if only_implicit {
        commit_innermost();
    }
}

unsafe extern "C" fn flush(_class: Id, _sel: Sel) {
    commit_implicit();
}

unsafe extern "C" fn commit_observer(_observer: CFTypeRef, _activity: u64, _info: *mut c_void) {
    commit_implicit();
}

unsafe extern "C" fn add_commit_handler(_class: Id, _sel: Sel, block: Id, phase: i32) -> u8 {
    // FIXME (ACCURACY): Apple's invalid-phase exception and late-phase
    // deferral are outside the modeled transaction phases.
    let Some(position) = COMMIT_PHASES
        .iter()
        .position(|&value| value as i32 == phase)
    else {
        return 0;
    };
    if block.is_null()
        || STACK.with(|stack| {
            stack
                .borrow()
                .first()
                .and_then(|root| root.commit_phase)
                .is_some_and(|active| active >= position)
        })
    {
        return 0;
    }
    let block = objc::block::copy(block);
    if block.is_null() {
        return 0;
    }
    with_current(|_| {});
    STACK.with(|stack| {
        stack.borrow_mut()[0].handlers[phase as usize].push(CommitHandler(block));
    });
    let run_loop = runloop::current();
    COMMIT_OBSERVER.with(|slot| {
        let observer = slot.get_or_init(|| {
            let observer = runloop::new_observer(
                runloop::activity::BEFORE_WAITING | runloop::activity::EXIT,
                true,
                COMMIT_OBSERVER_ORDER,
                Some(commit_observer),
                0,
            );
            run_loop.add_observer(&observer, runloop::COMMON_MODES);
            observer
        });
        if let Some(mode) = run_loop
            .current_mode()
            .filter(|mode| mode != runloop::DEFAULT_MODE)
        {
            run_loop.add_observer(observer, &mode);
        }
    });
    1
}

unsafe extern "C" fn disable_actions(_class: Id, _sel: Sel) -> u8 {
    u8::from(lookup(|t| t.disable_actions, false))
}

unsafe extern "C" fn set_disable_actions(_class: Id, _sel: Sel, flag: u8) {
    with_current(|t| t.disable_actions = Some(flag != 0));
}

unsafe extern "C" fn animation_duration(_class: Id, _sel: Sel) -> f64 {
    lookup(|t| t.duration, DEFAULT_DURATION)
}

unsafe extern "C" fn set_animation_duration(_class: Id, _sel: Sel, duration: f64) {
    with_current(|t| t.duration = Some(duration));
}

/// `+setCompletionBlock:` replaces the transaction's block; nil clears it.
unsafe extern "C" fn set_completion_block(_class: Id, _sel: Sel, block: Id) {
    let block = Some(objc::block::copy(block)).filter(|block| !block.is_null());
    let replaced = with_current(|t| std::mem::replace(&mut t.completion, block));
    if let Some(replaced) = replaced {
        objc::block::release(replaced);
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
        "setCompletionBlock:" => set_completion_block, c"v24@0:8@?16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
