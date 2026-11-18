use std::ffi::c_void;
use std::ptr;

use foundation::geometry::NSSize;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[repr(C)]
struct GraphicsContext {
    isa: *const c_void,
    port: *const c_void,
}

#[repr(C)]
struct BitmapContext {
    graphics: GraphicsContext,
    window: u32,
    padding: u32,
    rep: Id,
    flags: u32,
}

// Apple's class ends at flags, before Rust's trailing alignment padding.
pub(crate) const INSTANCE_SIZE: usize =
    std::mem::offset_of!(BitmapContext, flags) + size_of::<u32>();
pub(crate) const CGS_INSTANCE_SIZE: usize = size_of::<GraphicsContext>();
pub(crate) const WINDOW_INSTANCE_SIZE: usize =
    std::mem::offset_of!(BitmapContext, window) + size_of::<u32>();
const BITMAP_CONTEXT: u32 = 2;
const FLIPPED: u32 = 1;

unsafe fn get<T>(object: Id, selector: &str) -> T {
    // SAFETY: each call uses the native method's return type, including CGSize.
    unsafe {
        let send: unsafe extern "C" fn(Id, Sel) -> T = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(send(object, objc::sel::get(selector)))
    }
}

unsafe extern "C" fn with_rep(_class: Id, _sel: Sel, rep: Id) -> Id {
    let class = objc::class::lookup(c"NSBitmapGraphicsContext").expect("registered bitmap context");
    let context = unsafe {
        let zone: *mut c_void = get(rep, "zone");
        let alloc: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
            std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(alloc(
            objc::class::ptr(class).cast(),
            objc::sel::get("allocWithZone:"),
            zone
        ))
    };
    let initialized = unsafe {
        let init: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        darwin::call_as_darwin!(init(
            context,
            objc::sel::get("_initWithBitmapImageRep:"),
            rep
        ))
    };
    objc::arc::autorelease(initialized)
}

unsafe extern "C" fn init_with_rep(receiver: Id, _sel: Sel, rep: Id) -> Id {
    if !rep.is_null() && unsafe { get::<u8>(rep, "isPlanar") } == 0 {
        let size: NSSize = unsafe { get(rep, "size") };
        let width: isize = unsafe { get(rep, "pixelsWide") };
        let height: isize = unsafe { get(rep, "pixelsHigh") };
        if size.width > 0.0 && size.height > 0.0 && width > 0 && height > 0 {
            let context = receiver.cast::<BitmapContext>();
            // SAFETY: native fields in the registered 36-byte class; no padded reference.
            unsafe { ptr::addr_of_mut!((*context).rep).write(objc::arc::retain(rep)) };
            let data: *mut c_void = unsafe { get(rep, "bitmapData") };
            let bits: isize = unsafe { get(rep, "bitsPerSample") };
            let row: isize = unsafe { get(rep, "bytesPerRow") };
            let space: Id = unsafe { get(rep, "colorSpace") };
            let cg_space: *const c_void = unsafe { get(space, "CGColorSpace") };
            let alpha = unsafe { get::<u8>(rep, "hasAlpha") } != 0;
            let format: usize = unsafe { get(rep, "bitmapFormat") };
            let planar = unsafe { get::<u8>(rep, "isPlanar") } != 0;
            let sample_bits: isize = unsafe { get(rep, "bitsPerSample") };
            let samples: isize = unsafe { get(rep, "samplesPerPixel") };
            let pixel_bits: isize = unsafe { get(rep, "bitsPerPixel") };
            let Some(info) = crate::image::bitmap::cg_bitmap_info(
                format,
                planar,
                sample_bits,
                samples,
                pixel_bits,
                alpha,
            ) else {
                // FIXME (ACCURACY): native raises a catchable NSInvalidArgumentException.
                objc::fail!("NSBitmapGraphicsContext: invalid NSBitmapFormat endian combination");
            };
            // AppKit narrows dimensions to signed int before passing them to Quartz.
            let pixel_width = width as i32;
            let pixel_height = height as i32;
            let port = unsafe {
                crate::cgcontext::CGBitmapContextCreate(
                    data,
                    pixel_width as u32 as usize,
                    pixel_height as u32 as usize,
                    bits as usize,
                    row as usize,
                    cg_space,
                    info,
                )
            };
            unsafe {
                ptr::addr_of_mut!((*context).graphics.port).write(port);
                crate::cgcontext::CGContextScaleCTM(
                    port,
                    pixel_width as f64 / size.width,
                    pixel_height as f64 / size.height,
                );
                crate::cgcontext::set_base_ctm(port, crate::cgcontext::CGContextGetCTM(port));
                let flags = ptr::addr_of_mut!((*context).flags);
                flags.write(flags.read() | BITMAP_CONTEXT);
            }
        }
    }
    if unsafe { (*receiver.cast::<GraphicsContext>()).port.is_null() } {
        objc::arc::release(receiver);
        ptr::null_mut()
    } else {
        receiver
    }
}

unsafe extern "C" fn port(receiver: Id, _sel: Sel) -> *const c_void {
    unsafe { (*receiver.cast::<GraphicsContext>()).port }
}

unsafe extern "C" fn invalidate(receiver: Id, _sel: Sel) {
    let context = receiver.cast::<GraphicsContext>();
    let port = unsafe { ptr::replace(ptr::addr_of_mut!((*context).port), ptr::null()) };
    unsafe { crate::cgcontext::CGContextRelease(port) };
    // FIXME (ACCURACY): NSCGSContext's associated CoreImage context is not implemented.
}

unsafe extern "C" fn dealloc(receiver: Id, sel: Sel) {
    unsafe { invalidate(receiver, sel) };
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn bitmap_dealloc(receiver: Id, sel: Sel) {
    let context = receiver.cast::<BitmapContext>();
    let rep = unsafe { ptr::replace(ptr::addr_of_mut!((*context).rep), ptr::null_mut()) };
    objc::arc::release(rep);
    unsafe { dealloc(receiver, sel) };
}

unsafe extern "C" fn is_flipped(receiver: Id, _sel: Sel) -> u8 {
    let flags = unsafe { ptr::addr_of!((*receiver.cast::<BitmapContext>()).flags).read() };
    (flags & FLIPPED) as u8
}

pub(super) fn install() {
    let graphics = objc::class::lookup(c"NSGraphicsContext").expect("registered graphics context");
    class_methods!(graphics, {
        "graphicsContextWithBitmapImageRep:" => with_rep, c"@24@0:8@16";
    });
    let cgs = objc::class::lookup(c"NSCGSContext").expect("registered Quartz context");
    methods!(cgs, {
        "CGContext" => port, c"^v16@0:8";
        "graphicsPort" => port, c"^v16@0:8";
        "_invalidate" => invalidate, c"v16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
    });
    let bitmap =
        objc::class::lookup(c"NSBitmapGraphicsContext").expect("registered bitmap context");
    methods!(bitmap, {
        "_initWithBitmapImageRep:" => init_with_rep, c"@24@0:8@16";
        "isFlipped" => is_flipped, c"c16@0:8";
        "dealloc" => bitmap_dealloc, c"v16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cgcontext::*;
    use foundation::geometry::{NSPoint, NSRect};

    unsafe fn rep(plane: *mut u8, width: isize, height: isize, format: usize) -> Id {
        let class = objc::class::lookup(c"NSBitmapImageRep").unwrap();
        let object = objc::object::create_instance(class, 0);
        let mut plane = plane;
        let init: unsafe extern "C" fn(
            Id,
            Sel,
            *mut *mut u8,
            isize,
            isize,
            isize,
            isize,
            u8,
            u8,
            Id,
            usize,
            isize,
            isize,
        ) -> Id = unsafe { std::mem::transmute(objc::msg::entry()) };
        unsafe {
            darwin::call_as_darwin!(init(
                object,
                objc::sel::get(
                    "initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bitmapFormat:bytesPerRow:bitsPerPixel:"
                ),
                &mut plane,
                width,
                height,
                8,
                4,
                1,
                0,
                foundation::notification::name_object("NSDeviceRGBColorSpace") as Id,
                format,
                width * 4,
                32
            ))
        }
    }

    unsafe fn context(rep: Id) -> Id {
        let class = objc::class::lookup(c"NSGraphicsContext").unwrap();
        let send: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        unsafe {
            darwin::call_as_darwin!(send(
                objc::class::ptr(class).cast(),
                objc::sel::get("graphicsContextWithBitmapImageRep:"),
                rep
            ))
        }
    }

    fn unit_rect() -> NSRect {
        NSRect {
            origin: NSPoint { x: 0.0, y: 0.0 },
            size: NSSize {
                width: 1.0,
                height: 1.0,
            },
        }
    }

    #[test]
    fn scaled_context_draws_into_its_retained_bitmap() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        unsafe {
            let rep = rep(ptr::null_mut(), 4, 4, 0);
            let set: unsafe extern "C" fn(Id, Sel, NSSize) =
                std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(set(
                rep,
                objc::sel::get("setSize:"),
                NSSize {
                    width: 2.0,
                    height: 2.0
                }
            ));
            let graphics = context(rep);
            assert!(!graphics.is_null());
            assert_eq!(objc::arc::retain_count(rep), 2);
            assert_eq!(get::<u8>(graphics, "isFlipped"), 0);
            let port: *const c_void = get(graphics, "CGContext");
            let data: *mut u8 = get(rep, "bitmapData");
            assert_eq!(CGBitmapContextGetData(port), data.cast());
            assert_eq!(
                CGContextGetCTM(port),
                CGAffineTransform {
                    a: 2.0,
                    d: 2.0,
                    ..IDENTITY
                }
            );
            assert_eq!(
                crate::quartz::state_of(port).unwrap().base_ctm,
                CGContextGetCTM(port)
            );
            CGContextSetRGBFillColor(port, 1.0, 0.0, 0.0, 1.0);
            CGContextFillRect(port, unit_rect());
            for y in 0..4 {
                for x in 0..4 {
                    let expected = if y >= 2 && x < 2 {
                        [255, 0, 0, 255]
                    } else {
                        [0; 4]
                    };
                    assert_eq!(
                        std::slice::from_raw_parts(data.add((y * 4 + x) * 4), 4),
                        expected
                    );
                }
            }
            let read: unsafe extern "C" fn(Id, Sel, *mut usize, isize, isize) =
                std::mem::transmute(objc::msg::entry());
            let mut pixel = [999; 4];
            darwin::call_as_darwin!(read(
                rep,
                objc::sel::get("getPixel:atX:y:"),
                pixel.as_mut_ptr(),
                0,
                2
            ));
            assert_eq!(pixel, [255, 0, 0, 255]);
            darwin::call_as_darwin!(read(
                rep,
                objc::sel::get("getPixel:atX:y:"),
                pixel.as_mut_ptr(),
                -1,
                0
            ));
            assert_eq!(pixel, [255, 0, 0, 255]);
            objc::arc::pool_pop(pool);
            assert_eq!(objc::arc::retain_count(rep), 1);
            objc::arc::release(rep);
        }
    }

    #[test]
    fn supplied_plane_keeps_its_format_and_storage_after_context_release() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let mut bytes = [0u8; 4];
        unsafe {
            let rep = rep(bytes.as_mut_ptr(), 1, 1, 1 | (2 << 8));
            let graphics = context(rep);
            assert_eq!(get::<usize>(rep, "bitmapFormat"), 1 | (2 << 8));
            objc::arc::release(rep);
            // Only the context owns the rep now; its caller's plane remains writable.
            assert_eq!(objc::arc::retain_count(rep), 1);
            let port: *const c_void = get(graphics, "graphicsPort");
            CGContextSetRGBFillColor(port, 1.0, 0.0, 0.0, 1.0);
            CGContextFillRect(port, unit_rect());
            assert_eq!(bytes, [0, 0, 255, 255]);
            objc::arc::pool_pop(pool);
        }
        bytes.fill(42);
        assert_eq!(bytes, [42; 4]);
    }

    #[test]
    fn nil_and_empty_point_size_do_not_create_a_context() {
        crate::bootstrap();
        unsafe {
            assert!(context(ptr::null_mut()).is_null());
            let rep = rep(ptr::null_mut(), 1, 1, 0);
            let set: unsafe extern "C" fn(Id, Sel, NSSize) =
                std::mem::transmute(objc::msg::entry());
            darwin::call_as_darwin!(set(rep, objc::sel::get("setSize:"), NSSize::default()));
            assert!(context(rep).is_null());
            assert_eq!(objc::arc::retain_count(rep), 1);
            objc::arc::release(rep);
        }
    }
}
