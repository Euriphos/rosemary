use super::*;

struct DeviceObserver {
    handler: Id,
}

static DEVICE_OBSERVERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub(super) fn install() {
    let observer = object::register::<DeviceObserver>(c"RosemaryMTLDeviceObserver");
    methods!(observer, {
        "dealloc" => device_observer_dealloc, c"v16@0:8";
    });
}

unsafe extern "C" fn device_observer_dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: an observer of this crate whose handler was copied at creation.
    let handler = unsafe { object::body::<DeviceObserver>(receiver) }.handler;
    darwin::call_as_darwin!(objc::block::release(handler));
    objc::arc::finalize(receiver);
}

pub(super) fn devices() -> &'static [usize] {
    #[cfg(not(target_os = "macos"))]
    if std::env::var("ROSEMARY_METAL_BACKEND").as_deref() == Ok("native") {
        eprintln!("rosemary: native Metal backend requires macOS");
        return &[];
    }
    #[cfg(target_os = "macos")]
    if native::enabled() {
        return native::devices();
    }
    static DEVICES: OnceLock<Vec<usize>> = OnceLock::new();
    DEVICES.get_or_init(|| {
        bootstrap();
        let adapters = match vulkan::adapters() {
            Ok(adapters) => adapters,
            Err(reason) => {
                eprintln!("rosemary: Metal: {reason}");
                return Vec::new();
            }
        };
        adapters
            .iter()
            .enumerate()
            .map(|(ordinal, adapter)| {
                let gpu = match adapter.gpu() {
                    Ok(gpu) => Some(gpu),
                    Err(reason) => {
                        eprintln!(
                            "rosemary: Metal: {} has no logical device: {reason}",
                            adapter.name
                        );
                        None
                    }
                };
                object::make(
                    c"RosemaryMTLDevice",
                    Device {
                        ordinal: ordinal as u64 + 1,
                        name: foundation::string::from_str(&adapter.name),
                        recommended_working_set: adapter.recommended_working_set,
                        target: &adapter.target,
                        gpu,
                    },
                ) as usize
            })
            .filter(|device| *device != 0)
            // Cached and handed out at +0, so a guest that releases what
            // `MTLCreateSystemDefaultDevice` returned must not free it.
            .inspect(|device| objc::arc::make_immortal(*device as Id))
            .collect()
    })
}

/// Return the first Vulkan-backed Metal device, or nil when Vulkan is unavailable.
///
/// # Safety
///
/// Called through the Metal framework ABI.
pub unsafe extern "C" fn MTLCreateSystemDefaultDevice() -> Id {
    #[cfg(target_os = "macos")]
    if native::enabled() {
        return native::default_device();
    }
    devices()
        .first()
        .copied()
        .map_or(std::ptr::null_mut(), |device| device as Id)
}

/// Return a retained array containing every Vulkan-backed Metal device.
///
/// # Safety
///
/// Called through the Metal framework ABI.
pub unsafe extern "C" fn MTLCopyAllDevices() -> Id {
    bootstrap();
    let values = devices()
        .iter()
        .map(|device| *device as CFTypeRef)
        .collect::<Vec<_>>();
    corefoundation::collections::new_array(
        &values,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    ) as Id
}

/// Return the current devices and register a handler for later device changes.
///
/// Rosemary's Vulkan adapter inventory is immutable after first discovery, so
/// no device-change notifications can currently be produced.
/// FIXME (ACCURACY): add notifications when the Vulkan backend gains hot-plug events.
///
/// # Safety
///
/// `observer` is writable and `handler` is a live Objective-C block.
pub unsafe extern "C" fn MTLCopyAllDevicesWithObserver(observer: *mut Id, handler: Id) -> Id {
    bootstrap();
    // Apple's private `_MTLDeviceNotifier` owns a `_Block_copy` of `handler`
    // and returns `nil` when `_Block_copy` returns null.
    let handler = darwin::call_as_darwin!(unsafe { objc::shorthand::objc_retainBlock(handler) });
    let token = match handler.is_null() {
        true => std::ptr::null_mut(),
        false => object::make(c"RosemaryMTLDeviceObserver", DeviceObserver { handler }),
    };
    if token.is_null() && !handler.is_null() {
        darwin::call_as_darwin!(objc::block::release(handler));
    }

    // Native Metal takes the device snapshot and adds the observer under one
    // serial queue. Both collections here have immutable membership except at
    // this registration boundary, so the same observable order is sufficient.
    let devices = unsafe { MTLCopyAllDevices() };
    if !token.is_null() {
        let retained = objc::arc::retain(token);
        DEVICE_OBSERVERS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(retained as usize);
    }
    unsafe { observer.write(token) };
    devices
}

/// Remove a token returned by [`MTLCopyAllDevicesWithObserver`].
///
/// # Safety
///
/// `observer` is null or a live Objective-C object.
pub unsafe extern "C" fn MTLRemoveDeviceObserver(observer: Id) {
    let removed = {
        let mut observers = DEVICE_OBSERVERS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        observers
            .iter()
            .position(|candidate| *candidate == observer as usize)
            .map(|index| observers.remove(index))
    };
    if let Some(removed) = removed {
        // Outside the registry lock: the last release runs the block's dispose
        // helper and may enter guest code.
        darwin::call_as_darwin!(objc::arc::release(removed as Id));
    }
}

/// Return a retained device for the requested display.
///
/// # Safety
///
/// Called through the CoreGraphics framework ABI.
pub unsafe extern "C" fn CGDirectDisplayCopyCurrentMetalDevice(_display: u32) -> Id {
    // SAFETY: called through the framework ABI.
    let device = unsafe { MTLCreateSystemDefaultDevice() };
    objc::arc::retain(device)
}

pub fn data_symbols() -> Vec<(String, u64)> {
    bootstrap();
    let mut symbols = [
        "MTLTextureDescriptor",
        "MTLVertexDescriptor",
        "MTLVertexAttributeDescriptor",
        "MTLVertexBufferLayoutDescriptor",
        "MTLSamplerDescriptor",
        "MTLHeapDescriptor",
        "MTLDepthStencilDescriptor",
        "MTLStencilDescriptor",
        "MTLRenderPipelineDescriptor",
        "MTLRenderPipelineColorAttachmentDescriptor",
        "MTLRenderPassDescriptor",
        "MTLRenderPassAttachmentDescriptor",
        "MTLRenderPassColorAttachmentDescriptor",
        "MTLRenderPassDepthAttachmentDescriptor",
        "MTLRenderPassStencilAttachmentDescriptor",
        "MTLCompileOptions",
        "MTLComputePipelineDescriptor",
        "MTLPipelineBufferDescriptor",
        "MTLPipelineBufferDescriptorArray",
        "MTLFunctionConstantValues",
        "MTLStageInputOutputDescriptor",
        "MTLSharedEventListener",
        "MTLCommandBufferDescriptor",
    ]
    .into_iter()
    .filter_map(|name| {
        let name_c = std::ffi::CString::new(name).ok()?;
        let class = objc::class::lookup(&name_c)?;
        Some((
            format!("_OBJC_CLASS_$_{name}"),
            objc::class::ptr(class) as usize as u64,
        ))
    })
    .collect::<Vec<_>>();
    symbols.extend(corefoundation::base::string_globals(&[
        ("_MTLDeviceWasAddedNotification", "MTLDeviceWasAdded"),
        (
            "_MTLDeviceRemovalRequestedNotification",
            "MTLDeviceRemovalRequested",
        ),
        ("_MTLDeviceWasRemovedNotification", "MTLDeviceWasRemoved"),
        ("_MTLCommonCounterSetTimestamp", "timestamp"),
        ("_MTLCommonCounterSetStageUtilization", "stageutilization"),
        ("_MTLCommonCounterSetStatistic", "statistic"),
    ]));
    symbols
}

/// Metal's entry points.
///
/// The crate has a module of this name too, so the macro is spelled absolutely.
mod entries {
    use super::{
        CGDirectDisplayCopyCurrentMetalDevice, MTLCopyAllDevices, MTLCopyAllDevicesWithObserver,
        MTLCreateSystemDefaultDevice, MTLRemoveDeviceObserver,
    };

    ::exports::exports! {
        functions {
            "MTLCreateSystemDefaultDevice" => MTLCreateSystemDefaultDevice,
            "MTLCopyAllDevices" => MTLCopyAllDevices,
            "MTLCopyAllDevicesWithObserver" => MTLCopyAllDevicesWithObserver,
            "MTLRemoveDeviceObserver" => MTLRemoveDeviceObserver,
            "CGDirectDisplayCopyCurrentMetalDevice" => CGDirectDisplayCopyCurrentMetalDevice,
        }
    }
}

#[allow(unused_imports)]
pub use entries::{MODULE, names, provide};

/// The address `name` has here, in either spelling.
///
/// Both, unlike every other crate's: a caller that has not stripped the Mach-O
/// underscore gets the same answer as one that has.
pub fn symbol(name: &str) -> Option<u64> {
    entries::symbol(name.trim_start_matches('_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BLOCK_IS_GLOBAL: i32 = 1 << 28;

    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
    }

    #[repr(C)]
    struct GlobalBlock {
        isa: *const objc::class::Class,
        flags: i32,
        reserved: i32,
        invoke: *const c_void,
        descriptor: *const BlockDescriptor,
    }

    static INVOCATIONS: AtomicUsize = AtomicUsize::new(0);
    static DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: size_of::<GlobalBlock>(),
    };

    // SAFETY: immutable words and a process-lifetime function pointer.
    unsafe impl Sync for BlockDescriptor {}

    unsafe extern "C" fn handler(_block: Id, _device: Id, _name: Id) {
        INVOCATIONS.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn device_observer_owns_its_handler_until_removal_without_initial_callback() {
        bootstrap();
        let class = objc::class::lookup(c"__NSGlobalBlock__").unwrap();
        let block = GlobalBlock {
            isa: objc::class::ptr(class),
            flags: BLOCK_IS_GLOBAL,
            reserved: 0,
            invoke: handler as *const c_void,
            descriptor: &DESCRIPTOR,
        };
        let mut observer = std::ptr::null_mut();
        INVOCATIONS.store(0, Ordering::Relaxed);
        let devices = unsafe {
            MTLCopyAllDevicesWithObserver(&raw mut observer, (&raw const block).cast_mut().cast())
        };
        assert!(!devices.is_null());
        assert!(!observer.is_null());
        assert_eq!(INVOCATIONS.load(Ordering::Relaxed), 0);
        assert!(
            DEVICE_OBSERVERS
                .lock()
                .unwrap()
                .contains(&(observer as usize))
        );
        assert_eq!(objc::arc::retain_count(observer), 2);

        objc::arc::release(devices);
        objc::arc::release(observer);
        unsafe { MTLRemoveDeviceObserver(observer) };
        assert!(
            !DEVICE_OBSERVERS
                .lock()
                .unwrap()
                .contains(&(observer as usize))
        );
    }

    #[test]
    fn device_notification_globals_hold_apples_notification_names() {
        let symbols = data_symbols();
        for (symbol, expected) in [
            (
                "_MTLDeviceWasAddedNotification",
                b"MTLDeviceWasAdded".as_slice(),
            ),
            (
                "_MTLDeviceRemovalRequestedNotification",
                b"MTLDeviceRemovalRequested".as_slice(),
            ),
            (
                "_MTLDeviceWasRemovedNotification",
                b"MTLDeviceWasRemoved".as_slice(),
            ),
            ("_MTLCommonCounterSetTimestamp", b"timestamp".as_slice()),
            (
                "_MTLCommonCounterSetStageUtilization",
                b"stageutilization".as_slice(),
            ),
            ("_MTLCommonCounterSetStatistic", b"statistic".as_slice()),
        ] {
            let cell = symbols.iter().find(|(name, _)| name == symbol).unwrap().1;
            let object = unsafe { *(cell as *const Id) };
            assert_eq!(unsafe { foundation::string::bytes(object) }, expected);
        }
    }
}
