use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// AppKit snaps coordinates within one eighth of a point before integral alignment.
pub(super) fn snap(value: f64) -> f64 {
    let nearest = value.round();
    if (value - nearest).abs() < 0.125 {
        nearest
    } else {
        value
    }
}

fn integral(rect: NSRect) -> NSRect {
    if rect.size.width < 0.0 || rect.size.height < 0.0 {
        return NSRect::default();
    }
    let origin = NSPoint {
        x: snap(rect.origin.x).floor(),
        y: snap(rect.origin.y).floor(),
    };
    NSRect {
        origin,
        size: NSSize {
            width: if rect.size.width < 0.125 {
                0.0
            } else {
                snap(rect.origin.x + rect.size.width).ceil() - origin.x
            },
            height: if rect.size.height < 0.125 {
                0.0
            } else {
                snap(rect.origin.y + rect.size.height).ceil() - origin.y
            },
        },
    }
}

fn intersects(a: NSRect, b: NSRect) -> bool {
    a.size.width > 0.0
        && a.size.height > 0.0
        && b.size.width > 0.0
        && b.size.height > 0.0
        && a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < b.origin.y + b.size.height
        && b.origin.y < a.origin.y + a.size.height
}

fn outside_x(x: f64, width: f64, visible: NSRect) -> bool {
    x < visible.origin.x || x + width > visible.origin.x + visible.size.width
}

fn recascade_x(width: f64, visible: NSRect, amount: f64, offset: &mut f64) -> f64 {
    *offset += amount * 0.5;
    let mut x = visible.origin.x + *offset;
    if outside_x(x, width, visible) {
        *offset = if *offset == 0.0 {
            snap(amount * 0.5).floor()
        } else {
            0.0
        };
        x = visible.origin.x + *offset;
    }
    x
}

fn recascade_y(height: f64, visible: NSRect, amount: f64, offset: &mut f64) -> f64 {
    *offset += snap(amount * 0.5).floor();
    let top = visible.origin.y + visible.size.height;
    let mut y = top - *offset;
    let bottom = visible.origin.y + height;
    // MAXSD chooses the second operand for unordered or equal operands.
    let minimum = if bottom > amount * 4.0 {
        bottom
    } else {
        amount * 4.0
    };
    if y < minimum || y > top {
        *offset = if *offset == 0.0 {
            snap(amount * 0.5).floor()
        } else {
            0.0
        };
        y = top - *offset;
    }
    y
}

struct Amount {
    key: &'static str,
    value: AtomicU64,
    ready: AtomicBool,
}

impl Amount {
    const fn new(key: &'static str) -> Self {
        Self {
            key,
            value: AtomicU64::new(0),
            ready: AtomicBool::new(false),
        }
    }

    fn get(&self) -> f64 {
        if self.ready.load(Ordering::Acquire) {
            return f64::from_bits(self.value.load(Ordering::Acquire));
        }
        // No lock is held across overridable Objective-C calls.
        // SAFETY: the registered defaults selectors have these signatures.
        let value = unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let object: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let number: unsafe extern "C" fn(Id, Sel, Id) -> f32 =
                std::mem::transmute(objc::msg::entry());
            let class =
                objc::class::ptr(objc::class::lookup(c"NSUserDefaults").expect("NSUserDefaults"))
                    as Id;
            let defaults =
                darwin::call_as_darwin!(get(class, objc::sel::get("standardUserDefaults")));
            let key = foundation::string::from_str(self.key);
            if darwin::call_as_darwin!(object(defaults, objc::sel::get("objectForKey:"), key))
                .is_null()
            {
                29.0
            } else {
                f64::from(darwin::call_as_darwin!(number(
                    defaults,
                    objc::sel::get("floatForKey:"),
                    key
                )))
            }
        };
        self.value.store(value.to_bits(), Ordering::Release);
        self.ready.store(true, Ordering::Release);
        value
    }
}

static HORIZONTAL: Amount = Amount::new("NSWindowHorizontalCascadeAmount");
static VERTICAL: Amount = Amount::new("NSWindowVerticalCascadeAmount");
static X_OFFSET: Mutex<f64> = Mutex::new(0.0);
static Y_OFFSET: Mutex<f64> = Mutex::new(0.0);

unsafe fn rect_message(receiver: Id, selector: &str) -> NSRect {
    // objc_msgSend_stret cannot initialize a nil receiver's arbitrary return buffer.
    if receiver.is_null() {
        return NSRect::default();
    }
    // SAFETY: each caller supplies a registered NSRect-returning selector.
    unsafe {
        let call: unsafe extern "C" fn(Id, Sel) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        darwin::call_as_darwin!(call(receiver, objc::sel::get(selector)))
    }
}

pub(super) unsafe extern "C" fn reference_frame(receiver: Id, _sel: Sel) -> NSRect {
    // FIXME (ACCURACY): SDL does not expose the untiled restore frame.
    unsafe { rect_message(receiver, "frame") }
}

unsafe fn main_screen() -> Id {
    unsafe {
        let class = objc::class::ptr(objc::class::lookup(c"NSScreen").expect("NSScreen")) as Id;
        let call: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(call(class, objc::sel::get("mainScreen")))
    }
}

/// Match the largest overlap in device pixels, as AppKit's screen selection does.
pub(super) unsafe fn screen_for_rect(mut rect: NSRect, nearest: bool) -> Id {
    if rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        rect.size = NSSize {
            width: 1.0,
            height: 1.0,
        };
    }
    unsafe {
        let class = objc::class::ptr(objc::class::lookup(c"NSScreen").expect("NSScreen")) as Id;
        let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        let count: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
        let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
            std::mem::transmute(objc::msg::entry());
        let scale: unsafe extern "C" fn(Id, Sel) -> f64 = std::mem::transmute(objc::msg::entry());
        let screens = darwin::call_as_darwin!(get(class, objc::sel::get("screens")));
        let count = darwin::call_as_darwin!(count(screens, objc::sel::get("count")));
        if nearest && count == 1 {
            return darwin::call_as_darwin!(at(screens, objc::sel::get("objectAtIndex:"), 0));
        }
        let (mut selected, mut largest) = (std::ptr::null_mut(), 0.0);
        let (mut closest, mut distance) = (std::ptr::null_mut(), f64::from(f32::MAX));
        for index in 0..count {
            let screen =
                darwin::call_as_darwin!(at(screens, objc::sel::get("objectAtIndex:"), index));
            let bounds = rect_message(screen, "frame");
            let width = (rect.origin.x + rect.size.width).min(bounds.origin.x + bounds.size.width)
                - rect.origin.x.max(bounds.origin.x);
            let height = (rect.origin.y + rect.size.height)
                .min(bounds.origin.y + bounds.size.height)
                - rect.origin.y.max(bounds.origin.y);
            let factor =
                darwin::call_as_darwin!(scale(screen, objc::sel::get("backingScaleFactor")));
            let area = width.max(0.0) * factor * height.max(0.0) * factor;
            if area > largest {
                largest = area;
                selected = screen;
            }
            if nearest {
                let dx = bounds.origin.x + bounds.size.width * 0.5
                    - (rect.origin.x + rect.size.width * 0.5);
                let dy = bounds.origin.y + bounds.size.height * 0.5
                    - (rect.origin.y + rect.size.height * 0.5);
                let squared = dx * dx + dy * dy;
                if squared < distance {
                    distance = squared;
                    closest = screen;
                }
            }
        }
        if selected.is_null() && nearest {
            selected = closest;
        }
        if selected.is_null() {
            main_screen()
        } else {
            selected
        }
    }
}

pub(super) unsafe extern "C" fn cascade_top_left(
    receiver: Id,
    _sel: Sel,
    mut point: NSPoint,
) -> NSPoint {
    // SAFETY: this window and its screens implement the selectors with these signatures.
    unsafe {
        let full: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
        if darwin::call_as_darwin!(full(receiver, objc::sel::get("_inFullScreen"))) != 0 {
            return point;
        }
        let zero = point == NSPoint::default();
        let reference = rect_message(receiver, "cascadingReferenceFrame");
        let screen = if zero {
            main_screen()
        } else {
            screen_for_rect(
                NSRect {
                    origin: NSPoint {
                        x: point.x,
                        y: point.y - reference.size.height,
                    },
                    size: reference.size,
                },
                false,
            )
        };
        // FIXME (ACCURACY): host desktops have no AppKit Stage Manager frame.
        let visible = rect_message(screen, "visibleFrame");
        let constrain: unsafe extern "C" fn(Id, Sel, NSRect, Id) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        let bounds = integral(darwin::call_as_darwin!(constrain(
            receiver,
            objc::sel::get("constrainFrameRect:toScreen:"),
            reference,
            std::ptr::null_mut()
        )));
        if !(zero && intersects(bounds, visible))
            && bounds.size != frame(receiver, objc::sel::get("frame")).size
        {
            let set: unsafe extern "C" fn(Id, Sel, NSRect, u8) =
                std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(set(
                receiver,
                objc::sel::get("setFrame:display:"),
                bounds,
                0
            ));
        }
        if zero {
            point = NSPoint {
                x: bounds.origin.x,
                y: bounds.origin.y + bounds.size.height,
            };
        } else if outside_x(point.x, bounds.size.width, visible) {
            let amount = HORIZONTAL.get();
            point.x = recascade_x(
                bounds.size.width,
                visible,
                amount,
                &mut X_OFFSET.lock().unwrap_or_else(|e| e.into_inner()),
            );
        }
        if (!zero && point.y < visible.origin.y + bounds.size.height)
            || point.y > visible.origin.y + visible.size.height
        {
            let amount = VERTICAL.get();
            point.y = recascade_y(
                bounds.size.height,
                visible,
                amount,
                &mut Y_OFFSET.lock().unwrap_or_else(|e| e.into_inner()),
            );
        }
        if !zero {
            let set: unsafe extern "C" fn(Id, Sel, NSPoint) =
                std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(set(
                receiver,
                objc::sel::get("setFrameOrigin:"),
                NSPoint {
                    x: point.x,
                    y: point.y - bounds.size.height
                }
            ));
        }
        NSPoint {
            x: point.x + HORIZONTAL.get(),
            y: point.y - VERTICAL.get(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect {
            origin: NSPoint { x, y },
            size: NSSize { width, height },
        }
    }

    // macOS15.6.1 AppKit machine-code probe, with fixed frame/screen dependencies.
    #[test]
    fn integral_cascade_geometry_snaps_at_one_eighth_of_a_point() {
        assert_eq!(
            integral(rect(100.01, 100.99, 300.1, 200.1)),
            rect(100.0, 101.0, 300.0, 200.0)
        );
        assert_eq!(
            integral(rect(10.125, 20.875, 0.125, 0.125)),
            rect(10.0, 20.0, 1.0, 1.0)
        );
        assert_eq!(
            integral(rect(10.125, 20.875, 0.124, 0.124)),
            rect(10.0, 20.0, 0.0, 0.0)
        );
        assert_eq!(integral(rect(100.0, 200.0, -1.0, 20.0)), NSRect::default());
    }

    #[test]
    fn recascading_keeps_independent_offsets_and_restarts_when_the_window_wont_fit() {
        let visible = rect(0.0, 0.0, 1440.0, 900.0);
        let mut x = 0.0;
        let mut y = 0.0;
        assert_eq!(recascade_x(300.0, visible, 29.0, &mut x), 14.5);
        assert_eq!(recascade_y(200.0, visible, 29.0, &mut y), 886.0);
        assert_eq!((x, y), (14.5, 14.0));
        assert_eq!(recascade_x(300.0, visible, 29.0, &mut x), 29.0);
        x = 1140.0;
        y = 700.0;
        assert_eq!(recascade_x(300.0, visible, 29.0, &mut x), 0.0);
        assert_eq!(recascade_y(200.0, visible, 29.0, &mut y), 900.0);
        assert_eq!((x, y), (0.0, 0.0));
    }

    #[test]
    fn frame_constraints_preserve_reachable_titles_and_honor_size_limits() {
        let visible = rect(0.0, 48.0, 1440.0, 852.0);
        let constrain = |frame: NSRect, resizable, hidden, minimum, maximum| {
            let drag = rect(
                frame.origin.x,
                frame.origin.y + frame.size.height - 29.0,
                frame.size.width,
                29.0,
            );
            constrain_frame_geometry(frame, visible, resizable, hidden, minimum, maximum, drag)
        };
        let defaults = |frame, resizable, hidden| {
            constrain(
                frame,
                resizable,
                hidden,
                NSSize::default(),
                NSSize::default(),
            )
        };
        assert_eq!(
            defaults(rect(0.0, 0.0, 300.0, 200.0), true, true),
            rect(0.0, 48.0, 300.0, 200.0)
        );
        assert_eq!(
            defaults(rect(-400.0, 0.0, 2000.0, 1200.0), true, true),
            visible
        );
        assert_eq!(
            defaults(rect(-400.0, 0.0, 2000.0, 1200.0), false, true),
            rect(0.0, -300.0, 2000.0, 1200.0)
        );
        assert_eq!(
            defaults(rect(-1000.0, 100.0, 300.0, 200.0), false, false),
            rect(-260.0, 100.0, 300.0, 200.0)
        );
        let huge = rect(-400.0, 0.0, 2400.0, 1600.0);
        assert_eq!(
            constrain(
                huge,
                true,
                true,
                NSSize {
                    width: 2000.0,
                    height: 1200.0
                },
                NSSize::default()
            ),
            rect(0.0, -300.0, 2000.0, 1200.0)
        );
        assert_eq!(
            constrain(
                huge,
                true,
                true,
                NSSize::default(),
                NSSize {
                    width: 800.0,
                    height: 600.0
                }
            ),
            rect(0.0, 174.0, 800.0, 600.0)
        );
    }

    #[test]
    fn the_registered_cascade_method_leaves_fullscreen_windows_and_the_point_unchanged() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSWindow").unwrap();
        let window = objc::object::create_instance(class, 0);
        let selector = objc::sel::get("cascadeTopLeftFromPoint:");
        let method = class.method(selector).expect("cascade selector registered");
        let original = rect(50.0, 60.0, 800.0, 600.0);
        // SAFETY: a test-owned Window and the registered point-returning IMP.
        unsafe {
            window_of(window).fullscreen = 1;
            window_of(window).requested = original;
            let call: unsafe extern "C" fn(Id, Sel, NSPoint) -> NSPoint =
                std::mem::transmute(method.implementation());
            let point = NSPoint { x: 17.5, y: -6.25 };
            assert_eq!(call(window, selector, point), point);
            assert_eq!(window_of(window).requested, original);
            assert_eq!(
                rect_message(std::ptr::null_mut(), "visibleFrame"),
                NSRect::default()
            );
            window_of(window).fullscreen = 0;
        }
        objc::arc::release(window);
    }
}
