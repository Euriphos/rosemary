use foundation::geometry::{NSPoint, NSRect, NSSize};

use crate::cgcontext::{CGAffineTransform, IDENTITY};

/// Local layer coordinates to the superlayer, before its sublayer transform.
pub(super) fn frame_transform(
    position: NSPoint,
    bounds: NSRect,
    anchor: NSPoint,
    flipped: bool,
) -> CGAffineTransform {
    let mut transform = CGAffineTransform {
        tx: position.x - bounds.size.width * anchor.x,
        ty: position.y - bounds.size.height * anchor.y,
        ..IDENTITY
    };
    if flipped {
        transform = CGAffineTransform {
            d: -1.0,
            ty: bounds.size.height,
            ..IDENTITY
        }
        .then(transform);
    }
    if bounds.origin.x != 0.0 || bounds.origin.y != 0.0 {
        transform = CGAffineTransform {
            tx: -bounds.origin.x,
            ty: -bounds.origin.y,
            ..IDENTITY
        }
        .then(transform);
    }
    transform
}

const RESIZE_FACTORS: [f64; 8] = [0.0, 1.0, 1.0, 2.0 / 3.0, 1.0, 0.5, 2.0 / 3.0, 1.0 / 3.0];

fn resize_axis(origin: f64, length: f64, old: f64, new: f64, mask: u32) -> (f64, f64) {
    let mut near = origin;
    let mut far = origin + length;
    if mask != 0 {
        let delta = (new - old) * RESIZE_FACTORS[mask as usize];
        if mask & 1 != 0 {
            near += delta;
        }
        let mut margin = old - far;
        if mask & 4 != 0 {
            margin += delta;
        }
        far = new - margin;
    }
    (near, far - near)
}

pub(super) fn resized_frame(frame: NSRect, old: NSSize, new: NSSize, mask: u32) -> NSRect {
    if mask == 0 {
        return frame;
    }
    let (x, width) = resize_axis(
        frame.origin.x,
        frame.size.width,
        old.width,
        new.width,
        mask & 7,
    );
    let (y, height) = resize_axis(
        frame.origin.y,
        frame.size.height,
        old.height,
        new.height,
        (mask >> 3) & 7,
    );
    // Native CA rounds even when only unknown mask bits are set.
    unsafe {
        crate::geometry::CGRectIntegral(NSRect {
            origin: NSPoint { x, y },
            size: NSSize { width, height },
        })
    }
}
