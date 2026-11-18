//! IOSurface: a block of pixel memory with a size, a layout and a use count.
//!
//! The pixel allocation is a shared regular-memory object. Its Mach send right
//! transfers that object to another guest process, where the same layout and
//! bytes are mapped into a new toll-free bridged IOSurface object. Seed, use
//! count and completed-publication revision live in the shared header as well.
//!
//! Packed and planar layouts keep the same property values and addresses that
//! callers supplied, over one page-aligned allocation.

#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use corefoundation::base::{CFTypeID, CFTypeRef};
use objc::class::Class;
use objc::object::Id;

/// `IOReturn` values.
const SUCCESS: i32 = 0;
/// `kIOReturnBadArgument`.
const BAD_ARGUMENT: i32 = 0xe00002c2_u32 as i32;
/// `kIOReturnNotLocked`.
const NOT_LOCKED: i32 = 0xe00002cd_u32 as i32;

/// `kIOSurfaceLockReadOnly`: an unlock of this kind leaves the seed alone.
pub const LOCK_READ_ONLY: u32 = 1;

/// `kCVPixelFormatType_32BGRA`: premultiplied B, G, R, A in memory order.
pub const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// Row and allocation alignment. Any alignment is correct as long as
/// `IOSurfaceAlignProperty`, `IOSurfaceGetPropertyAlignment` and
/// `IOSurfaceCreate` agree on it; a cache line keeps rows friendly to SIMD
/// copies.
const ROW_ALIGNMENT: usize = 64;
const PAGE: usize = 4096;

const HEADER_MAGIC: u64 = u64::from_le_bytes(*b"ROSEIOSF");
const HEADER_VERSION: u32 = 1;
const HEADER_SIZE: usize = PAGE;
const HEADER_IDENTITY: usize = 16;
const HEADER_ID: usize = 24;
const HEADER_PLANE_COUNT: usize = 28;
const HEADER_ALLOC_SIZE: usize = 32;
const HEADER_WIDTH: usize = 40;
const HEADER_HEIGHT: usize = 48;
const HEADER_BYTES_PER_ELEMENT: usize = 56;
const HEADER_BYTES_PER_ROW: usize = 64;
const HEADER_ELEMENT_WIDTH: usize = 72;
const HEADER_ELEMENT_HEIGHT: usize = 80;
const HEADER_PIXEL_FORMAT: usize = 88;
const HEADER_OFFSET: usize = 96;
const HEADER_USE_COUNT: usize = 104;
const HEADER_SEED: usize = 108;
const HEADER_REVISION: usize = 112;
const HEADER_CPU_EXPOSED: usize = 120;
const HEADER_MACH_PORTED: usize = 124;
const HEADER_PLANES: usize = 128;
const HEADER_PLANE_SIZE: usize = 64;
const MAX_PLANES: usize = (HEADER_SIZE - HEADER_PLANES) / HEADER_PLANE_SIZE;

/// The largest width or height `IOSurfaceGetPropertyMaximum` admits.
const MAX_EXTENT: usize = 16384;
const MAX_BYTES_PER_ELEMENT: usize = 16;

/// The property keys, as `(Mach-O name, text)`. The texts are Apple's: a
/// program may build a key with `CFSTR` instead of importing it, and the two
/// have to compare equal.
const KEYS: &[(&str, &str)] = &[
    ("_kIOSurfaceAllocSize", ALLOC_SIZE),
    ("_kIOSurfaceWidth", WIDTH),
    ("_kIOSurfaceHeight", HEIGHT),
    ("_kIOSurfaceBytesPerRow", BYTES_PER_ROW),
    ("_kIOSurfaceBytesPerElement", BYTES_PER_ELEMENT),
    ("_kIOSurfaceElementWidth", ELEMENT_WIDTH),
    ("_kIOSurfaceElementHeight", ELEMENT_HEIGHT),
    ("_kIOSurfaceOffset", OFFSET),
    ("_kIOSurfacePixelFormat", PIXEL_FORMAT),
    ("_kIOSurfacePlaneInfo", PLANE_INFO),
    ("_kIOSurfacePlaneWidth", PLANE_WIDTH),
    ("_kIOSurfacePlaneHeight", PLANE_HEIGHT),
    ("_kIOSurfacePlaneBytesPerRow", PLANE_BYTES_PER_ROW),
    ("_kIOSurfacePlaneBytesPerElement", PLANE_BYTES_PER_ELEMENT),
    ("_kIOSurfacePlaneElementWidth", PLANE_ELEMENT_WIDTH),
    ("_kIOSurfacePlaneElementHeight", PLANE_ELEMENT_HEIGHT),
    ("_kIOSurfacePlaneOffset", PLANE_OFFSET),
    ("_kIOSurfacePlaneSize", PLANE_SIZE),
    ("_kIOSurfaceCacheMode", "IOSurfaceCacheMode"),
    ("_kIOSurfaceIsGlobal", "IOSurfaceIsGlobal"),
    (
        "_kIOSurfacePixelSizeCastingAllowed",
        "IOSurfacePixelSizeCastingAllowed",
    ),
];

const ALLOC_SIZE: &str = "IOSurfaceAllocSize";
const WIDTH: &str = "IOSurfaceWidth";
const HEIGHT: &str = "IOSurfaceHeight";
const BYTES_PER_ROW: &str = "IOSurfaceBytesPerRow";
const BYTES_PER_ELEMENT: &str = "IOSurfaceBytesPerElement";
const ELEMENT_WIDTH: &str = "IOSurfaceElementWidth";
const ELEMENT_HEIGHT: &str = "IOSurfaceElementHeight";
const OFFSET: &str = "IOSurfaceOffset";
const PIXEL_FORMAT: &str = "IOSurfacePixelFormat";
const PLANE_INFO: &str = "IOSurfacePlaneInfo";
const PLANE_WIDTH: &str = "IOSurfacePlaneWidth";
const PLANE_HEIGHT: &str = "IOSurfacePlaneHeight";
const PLANE_BYTES_PER_ROW: &str = "IOSurfacePlaneBytesPerRow";
const PLANE_BYTES_PER_ELEMENT: &str = "IOSurfacePlaneBytesPerElement";
const PLANE_ELEMENT_WIDTH: &str = "IOSurfacePlaneElementWidth";
const PLANE_ELEMENT_HEIGHT: &str = "IOSurfacePlaneElementHeight";
const PLANE_OFFSET: &str = "IOSurfacePlaneOffset";
const PLANE_SIZE: &str = "IOSurfacePlaneSize";

/// The data symbols this crate publishes.
pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::bootstrap();
    corefoundation::base::string_globals(KEYS)
}

#[repr(C)]
struct Surface {
    isa: *const c_void,
    state: Option<Arc<State>>,
}

struct Backing {
    identity: u64,
    fd: OwnedFd,
    at: *mut u8,
    len: usize,
}

impl Backing {
    fn map(identity: u64, fd: OwnedFd, len: usize) -> Option<Self> {
        if identity == 0 || len < HEADER_SIZE || len > isize::MAX as usize {
            return None;
        }
        // SAFETY: a shared mapping of a validated read/write regular file.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        (at != libc::MAP_FAILED).then_some(Self {
            identity,
            fd,
            at: at.cast(),
            len,
        })
    }

    fn new(identity: u64, alloc_size: usize) -> Option<Self> {
        let len = HEADER_SIZE.checked_add(alloc_size)?;
        let fd = starnix::memory::object(len as u64).ok()?;
        Self::map(identity, fd, len)
    }

    fn duplicate_fd(&self) -> Option<OwnedFd> {
        let fd = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn same_file(&self, other: &OwnedFd) -> bool {
        let identity = |fd| {
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            (unsafe { libc::fstat(fd, &mut stat) } == 0).then_some((stat.st_dev, stat.st_ino))
        };
        identity(self.fd.as_raw_fd())
            .zip(identity(other.as_raw_fd()))
            .is_some_and(|(left, right)| left == right)
    }

    fn pixels(&self) -> *mut u8 {
        // SAFETY: every valid mapping includes the complete header page.
        unsafe { self.at.add(HEADER_SIZE) }
    }

    fn use_count(&self) -> &AtomicI32 {
        unsafe { &*self.at.add(HEADER_USE_COUNT).cast() }
    }

    fn seed(&self) -> &AtomicU32 {
        unsafe { &*self.at.add(HEADER_SEED).cast() }
    }

    fn revision(&self) -> &AtomicU64 {
        unsafe { &*self.at.add(HEADER_REVISION).cast() }
    }

    fn cpu_exposed(&self) -> &AtomicU32 {
        unsafe { &*self.at.add(HEADER_CPU_EXPOSED).cast() }
    }

    fn mach_ported(&self) -> &AtomicU32 {
        unsafe { &*self.at.add(HEADER_MACH_PORTED).cast() }
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        // SAFETY: the mapping `Backing::map` made and this object owns.
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

struct State {
    id: u32,
    width: usize,
    height: usize,
    bytes_per_element: usize,
    bytes_per_row: usize,
    element_width: usize,
    element_height: usize,
    pixel_format: u32,
    offset: usize,
    alloc_size: usize,
    memory: *mut u8,
    backing: Backing,
    planes: Vec<Plane>,
    cpu_access: Mutex<CpuAccess>,
    /// `IOSurfaceSetValue`'s pairs, both retained.
    values: Mutex<Vec<(usize, usize)>>,
}

// SAFETY: the mapping stays live with State. The metadata is immutable,
// counters are atomic, and safe operations on mutable state take its locks.
// The raw pixel pointer still requires the caller's IOSurface synchronization.
unsafe impl Send for State {}
unsafe impl Sync for State {}

struct LiveSurface {
    id: u32,
    identity: u64,
    state: Weak<State>,
}

static SURFACES: Mutex<Vec<LiveSurface>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
struct Plane {
    width: usize,
    height: usize,
    bytes_per_element: usize,
    bytes_per_row: usize,
    element_width: usize,
    element_height: usize,
    offset: usize,
    size: usize,
}

struct Description {
    id: u32,
    width: usize,
    height: usize,
    bytes_per_element: usize,
    bytes_per_row: usize,
    element_width: usize,
    element_height: usize,
    pixel_format: u32,
    offset: usize,
    alloc_size: usize,
    planes: Vec<Plane>,
}

fn write_u32(at: *mut u8, offset: usize, value: u32) {
    unsafe { at.add(offset).cast::<u32>().write_unaligned(value.to_le()) };
}

fn write_u64(at: *mut u8, offset: usize, value: u64) {
    unsafe { at.add(offset).cast::<u64>().write_unaligned(value.to_le()) };
}

fn read_u32(at: *const u8, offset: usize) -> u32 {
    u32::from_le(unsafe { at.add(offset).cast::<u32>().read_unaligned() })
}

fn read_u64(at: *const u8, offset: usize) -> u64 {
    u64::from_le(unsafe { at.add(offset).cast::<u64>().read_unaligned() })
}

fn write_header(backing: &Backing, description: &Description) -> bool {
    if description.planes.len() > MAX_PLANES {
        return false;
    }
    unsafe { std::ptr::write_bytes(backing.at, 0, HEADER_SIZE) };
    write_u64(backing.at, 0, HEADER_MAGIC);
    write_u32(backing.at, 8, HEADER_VERSION);
    write_u32(backing.at, 12, HEADER_SIZE as u32);
    write_u64(backing.at, HEADER_IDENTITY, backing.identity);
    write_u32(backing.at, HEADER_ID, description.id);
    write_u32(
        backing.at,
        HEADER_PLANE_COUNT,
        description.planes.len() as u32,
    );
    for (offset, value) in [
        (HEADER_ALLOC_SIZE, description.alloc_size),
        (HEADER_WIDTH, description.width),
        (HEADER_HEIGHT, description.height),
        (HEADER_BYTES_PER_ELEMENT, description.bytes_per_element),
        (HEADER_BYTES_PER_ROW, description.bytes_per_row),
        (HEADER_ELEMENT_WIDTH, description.element_width),
        (HEADER_ELEMENT_HEIGHT, description.element_height),
        (HEADER_OFFSET, description.offset),
    ] {
        let Ok(value) = u64::try_from(value) else {
            return false;
        };
        write_u64(backing.at, offset, value);
    }
    write_u32(backing.at, HEADER_PIXEL_FORMAT, description.pixel_format);
    for (index, plane) in description.planes.iter().enumerate() {
        let at = HEADER_PLANES + index * HEADER_PLANE_SIZE;
        for (field, value) in [
            (0, plane.width),
            (8, plane.height),
            (16, plane.bytes_per_element),
            (24, plane.bytes_per_row),
            (32, plane.element_width),
            (40, plane.element_height),
            (48, plane.offset),
            (56, plane.size),
        ] {
            let Ok(value) = u64::try_from(value) else {
                return false;
            };
            write_u64(backing.at, at + field, value);
        }
    }
    true
}

fn read_header(backing: &Backing) -> Option<Description> {
    if read_u64(backing.at, 0) != HEADER_MAGIC
        || read_u32(backing.at, 8) != HEADER_VERSION
        || read_u32(backing.at, 12) as usize != HEADER_SIZE
        || read_u64(backing.at, HEADER_IDENTITY) != backing.identity
    {
        return None;
    }
    let usize_at = |offset| usize::try_from(read_u64(backing.at, offset)).ok();
    let alloc_size = usize_at(HEADER_ALLOC_SIZE)?;
    if HEADER_SIZE.checked_add(alloc_size)? > backing.len || alloc_size == 0 {
        return None;
    }
    let count = read_u32(backing.at, HEADER_PLANE_COUNT) as usize;
    if count > MAX_PLANES {
        return None;
    }
    let mut planes = Vec::with_capacity(count);
    for index in 0..count {
        let at = HEADER_PLANES + index * HEADER_PLANE_SIZE;
        let value = |field| usize::try_from(read_u64(backing.at, at + field)).ok();
        let plane = Plane {
            width: value(0)?,
            height: value(8)?,
            bytes_per_element: value(16)?,
            bytes_per_row: value(24)?,
            element_width: value(32)?,
            element_height: value(40)?,
            offset: value(48)?,
            size: value(56)?,
        };
        if plane.width == 0
            || plane.height == 0
            || plane.width > MAX_EXTENT
            || plane.height > MAX_EXTENT
            || plane.bytes_per_element == 0
            || plane.bytes_per_element > MAX_BYTES_PER_ELEMENT
            || plane.bytes_per_row == 0
            || plane.element_width == 0
            || plane.element_height == 0
            || plane
                .width
                .div_ceil(plane.element_width)
                .checked_mul(plane.bytes_per_element)?
                > plane.bytes_per_row
            || plane.offset.checked_add(plane.size)? > alloc_size
        {
            return None;
        }
        planes.push(plane);
    }
    let description = Description {
        id: read_u32(backing.at, HEADER_ID),
        width: usize_at(HEADER_WIDTH)?,
        height: usize_at(HEADER_HEIGHT)?,
        bytes_per_element: usize_at(HEADER_BYTES_PER_ELEMENT)?,
        bytes_per_row: usize_at(HEADER_BYTES_PER_ROW)?,
        element_width: usize_at(HEADER_ELEMENT_WIDTH)?,
        element_height: usize_at(HEADER_ELEMENT_HEIGHT)?,
        pixel_format: read_u32(backing.at, HEADER_PIXEL_FORMAT),
        offset: usize_at(HEADER_OFFSET)?,
        alloc_size,
        planes,
    };
    if description.id == 0
        || description.width == 0
        || description.height == 0
        || description.width > MAX_EXTENT
        || description.height > MAX_EXTENT
        || description.bytes_per_element == 0
        || description.bytes_per_element > MAX_BYTES_PER_ELEMENT
        || description.bytes_per_row == 0
        || description.element_width == 0
        || description.element_height == 0
        || description.offset > alloc_size
        || description
            .width
            .div_ceil(description.element_width)
            .checked_mul(description.bytes_per_element)?
            > description.bytes_per_row
    {
        return None;
    }
    let end = if description.planes.is_empty() {
        description
            .height
            .div_ceil(description.element_height)
            .checked_mul(description.bytes_per_row)?
            .checked_add(description.offset)?
    } else {
        description
            .planes
            .iter()
            .map(|plane| plane.offset.checked_add(plane.size))
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .max()?
    };
    (end <= alloc_size).then_some(description)
}

struct CpuAccess {
    locks: usize,
    /// Locks without kIOSurfaceLockReadOnly. Only a writer can leave a
    /// publication half done, so readers never hold a snapshot back.
    writers: usize,
    /// Advanced as each writer locks, so a copy made outside this mutex can
    /// tell whether a writer started while it ran.
    write_epoch: u64,
    /// Independent of the public 32-bit seed, which can wrap.
    generation: Option<u64>,
    /// Replaced when a revalidation finds bytes written without a lock, which
    /// leave the generation alone, so older snapshots stop matching.
    identity: Arc<()>,
    /// One immutable image per surface publication, shared across layers.
    cached: Option<CachedSnapshot>,
}

impl Drop for State {
    fn drop(&mut self) {
        for (key, value) in self
            .values
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            release(key as CFTypeRef);
            release(value as CFTypeRef);
        }
    }
}

fn class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        corefoundation::bootstrap();
        // Apple's `IOSurfaceRef` is toll-free bridged to the `IOSurface` class.
        let class = corefoundation::base::register(c"IOSurface", None, size_of::<Surface>(), true);
        class.replace_method(
            objc::sel::get("dealloc"),
            dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: a leaked class registered above.
    unsafe { &*(p as *const Class) }
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of an `IOSurface`, whose body is `Surface`.
    let surface = unsafe { &mut *(receiver as *mut Surface) };
    drop(surface.state.take());
    objc::arc::finalize(receiver);
}

fn state<'a>(surface: CFTypeRef) -> Option<&'a State> {
    // SAFETY: null or an object a guest received from this runtime.
    let is_surface =
        !surface.is_null() && unsafe { corefoundation::base::is_kind_of(surface, class()) };
    // SAFETY: checked to be an `IOSurface`, whose body is `Surface`.
    is_surface.then_some(())?;
    unsafe { (*surface.cast::<Surface>()).state.as_deref() }
}

fn release(object: CFTypeRef) {
    if !object.is_null() {
        // SAFETY: an object this crate retained.
        unsafe { corefoundation::api::CFRelease(object) };
    }
}

fn retain(object: CFTypeRef) -> CFTypeRef {
    match object.is_null() {
        true => object,
        // SAFETY: a live CF object.
        false => unsafe { corefoundation::api::CFRetain(object) },
    }
}

fn key(text: &str) -> CFTypeRef {
    corefoundation::base::interned_name(text) as usize as CFTypeRef
}

fn value(properties: CFTypeRef, name: &str) -> CFTypeRef {
    // SAFETY: a dictionary the caller passed, and a key this crate made.
    unsafe { corefoundation::api::CFDictionaryGetValue(properties, key(name)) }
}

/// An integer property of `properties`, or `None` where it is absent or not a
/// number.
fn number(properties: CFTypeRef, name: &str) -> Option<i64> {
    let value = value(properties, name);
    // SAFETY: null or a CF object from the dictionary.
    unsafe { corefoundation::collections::number(value) }.map(|n| n.as_i64())
}

fn positive(properties: CFTypeRef, name: &str, default: usize) -> Option<usize> {
    number(properties, name)
        .map_or(Some(default), |n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
}

fn nonnegative(properties: CFTypeRef, name: &str, default: usize) -> Option<usize> {
    number(properties, name).map_or(Some(default), |n| usize::try_from(n).ok())
}

fn align_up(value: usize, alignment: usize) -> Option<usize> {
    value
        .checked_add(alignment - 1)
        .map(|v| v / alignment * alignment)
}

fn alignment_of(name: &str) -> usize {
    match name {
        BYTES_PER_ROW | PLANE_BYTES_PER_ROW => ROW_ALIGNMENT,
        ALLOC_SIZE => PAGE,
        _ => 1,
    }
}

/// The name of a property key, if it is one of Apple's.
fn key_name(key: CFTypeRef) -> Option<&'static str> {
    KEYS.iter().map(|(_, text)| *text).find(|text| {
        // SAFETY: null or a CF object the caller passed.
        unsafe { corefoundation::api::CFEqual(key, self::key(text)) != 0 }
    })
}

fn refuse(what: &str) -> CFTypeRef {
    eprintln!("rosemary: IOSurfaceCreate: {what}; no surface is made");
    std::ptr::null()
}

fn plane_layouts(properties: CFTypeRef) -> Option<Vec<Plane>> {
    let list = value(properties, PLANE_INFO);
    if list.is_null() {
        return Some(Vec::new());
    }
    // SAFETY: null was handled; a non-array is an invalid plane description.
    let values = unsafe { corefoundation::collections::array(list) }?
        .values
        .clone();
    if values.is_empty() || values.len() > 16 {
        return None;
    }
    let mut next = 0usize;
    let mut planes = Vec::with_capacity(values.len());
    for description in values {
        // SAFETY: every plane description must be a dictionary.
        unsafe { corefoundation::collections::dictionary(description) }?;
        let width = positive(description, PLANE_WIDTH, 0)?;
        let height = positive(description, PLANE_HEIGHT, 0)?;
        let bytes_per_element = positive(description, PLANE_BYTES_PER_ELEMENT, 1)?;
        let element_width = positive(description, PLANE_ELEMENT_WIDTH, 1)?;
        let element_height = positive(description, PLANE_ELEMENT_HEIGHT, 1)?;
        if width > MAX_EXTENT || height > MAX_EXTENT || bytes_per_element > MAX_BYTES_PER_ELEMENT {
            return None;
        }
        let minimum_row = width
            .div_ceil(element_width)
            .checked_mul(bytes_per_element)?;
        let requested_row = nonnegative(description, PLANE_BYTES_PER_ROW, 0)?;
        let bytes_per_row = align_up(requested_row.max(minimum_row), ROW_ALIGNMENT)?;
        let rows = height.div_ceil(element_height);
        let minimum_size = bytes_per_row.checked_mul(rows)?;
        let offset = nonnegative(description, PLANE_OFFSET, align_up(next, ROW_ALIGNMENT)?)?;
        let size = nonnegative(description, PLANE_SIZE, minimum_size)?.max(minimum_size);
        next = offset.checked_add(size)?;
        planes.push(Plane {
            width,
            height,
            bytes_per_element,
            bytes_per_row,
            element_width,
            element_height,
            offset,
            size,
        });
    }
    Some(planes)
}

#[allow(clippy::too_many_arguments)]
fn make_surface(
    width: usize,
    height: usize,
    bytes_per_element: usize,
    bytes_per_row: usize,
    element_width: usize,
    element_height: usize,
    pixel_format: u32,
    offset: usize,
    alloc_size: usize,
    planes: Vec<Plane>,
) -> CFTypeRef {
    let identity = darwin::mach::iosurface::fresh_identity();
    let mut id = (identity as u32) ^ (identity >> 32) as u32;
    if id == 0 {
        id = 1;
    }
    let description = Description {
        id,
        width,
        height,
        bytes_per_element,
        bytes_per_row,
        element_width,
        element_height,
        pixel_format,
        offset,
        alloc_size,
        planes,
    };
    let Some(backing) = Backing::new(identity, alloc_size) else {
        return refuse(&format!("{alloc_size} bytes could not be allocated"));
    };
    if !write_header(&backing, &description) {
        return std::ptr::null();
    }
    register_surface(backing, description).map_or(std::ptr::null(), allocate_surface)
}

fn allocate_surface(state: Arc<State>) -> CFTypeRef {
    // SAFETY: `Surface` is the registered layout.
    let surface = unsafe { corefoundation::base::allocate::<Surface>(class()) };
    if surface.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a fresh, zeroed allocation whose state is written once here.
    unsafe { std::ptr::addr_of_mut!((*surface).state).write(Some(state)) };
    surface as CFTypeRef
}

fn find_surface(matches: impl Fn(&LiveSurface) -> bool) -> Option<Arc<State>> {
    SURFACES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|entry| matches(entry))
        .find_map(|entry| entry.state.upgrade())
}

fn register_surface(backing: Backing, description: Description) -> Option<Arc<State>> {
    let mut list = SURFACES.lock().unwrap_or_else(|error| error.into_inner());
    list.retain(|entry| entry.state.strong_count() != 0);
    if let Some(state) = list
        .iter()
        .filter(|entry| entry.identity == backing.identity)
        .find_map(|entry| entry.state.upgrade())
    {
        // Two simultaneous imports share the same local access gate and values.
        drop(list);
        return state.backing.same_file(&backing.fd).then_some(state);
    }
    let state = Arc::new(State {
        id: description.id,
        width: description.width,
        height: description.height,
        bytes_per_element: description.bytes_per_element,
        bytes_per_row: description.bytes_per_row,
        element_width: description.element_width,
        element_height: description.element_height,
        pixel_format: description.pixel_format,
        offset: description.offset,
        alloc_size: description.alloc_size,
        memory: backing.pixels(),
        backing,
        planes: description.planes,
        cpu_access: Mutex::new(CpuAccess {
            locks: 0,
            writers: 0,
            write_epoch: 0,
            generation: Some(0),
            identity: Arc::new(()),
            cached: None,
        }),
        values: Mutex::new(Vec::new()),
    });
    list.push(LiveSurface {
        id: state.id,
        identity: state.backing.identity,
        state: Arc::downgrade(&state),
    });
    Some(state)
}

/// `IOSurfaceRef IOSurfaceCreate(CFDictionaryRef properties)`.
pub unsafe extern "C" fn IOSurfaceCreate(properties: CFTypeRef) -> CFTypeRef {
    if properties.is_null() {
        return std::ptr::null();
    }
    let (Some(width), Some(height)) = (
        positive(properties, WIDTH, 0),
        positive(properties, HEIGHT, 0),
    ) else {
        return std::ptr::null();
    };
    // Apple's documented defaults: one byte per element, one-by-one elements.
    let (Some(bytes_per_element), Some(element_width), Some(element_height)) = (
        positive(properties, BYTES_PER_ELEMENT, 1),
        positive(properties, ELEMENT_WIDTH, 1),
        positive(properties, ELEMENT_HEIGHT, 1),
    ) else {
        return std::ptr::null();
    };
    if width > MAX_EXTENT || height > MAX_EXTENT || bytes_per_element > MAX_BYTES_PER_ELEMENT {
        return refuse(&format!(
            "{width}x{height} at {bytes_per_element} bytes per element is past the maximum"
        ));
    }
    let Some(planes) = plane_layouts(properties) else {
        return std::ptr::null();
    };
    let Some(minimum_row) = width.div_ceil(element_width).checked_mul(bytes_per_element) else {
        return std::ptr::null();
    };
    let Some(requested_row) = nonnegative(properties, BYTES_PER_ROW, 0) else {
        return std::ptr::null();
    };
    let Some(bytes_per_row) = align_up(requested_row.max(minimum_row), ROW_ALIGNMENT) else {
        return std::ptr::null();
    };
    let Some(offset) = nonnegative(properties, OFFSET, 0) else {
        return std::ptr::null();
    };
    let packed_end = if planes.is_empty() {
        height
            .div_ceil(element_height)
            .checked_mul(bytes_per_row)
            .and_then(|bytes| bytes.checked_add(offset))
    } else {
        planes
            .iter()
            .map(|plane| plane.offset.checked_add(plane.size))
            .collect::<Option<Vec<_>>>()
            .and_then(|ends| ends.into_iter().max())
    };
    let Some(needed) = packed_end else {
        return std::ptr::null();
    };
    let Some(requested_size) = nonnegative(properties, ALLOC_SIZE, 0) else {
        return std::ptr::null();
    };
    let Some(alloc_size) = align_up(requested_size.max(needed), PAGE) else {
        return std::ptr::null();
    };
    let pixel_format = number(properties, PIXEL_FORMAT).map_or(0, |v| v as u32);
    make_surface(
        width,
        height,
        bytes_per_element,
        bytes_per_row,
        element_width,
        element_height,
        pixel_format,
        offset,
        alloc_size,
        planes,
    )
}

/// `IOSurfaceRef IOSurfaceLookup(IOSurfaceID)`: retained, as the name's
/// "create rule" sibling says.
pub unsafe extern "C" fn IOSurfaceLookup(id: u32) -> CFTypeRef {
    find_surface(|entry| entry.id == id).map_or(std::ptr::null(), allocate_surface)
}

/// `mach_port_t IOSurfaceCreateMachPort(IOSurfaceRef)`.
pub unsafe extern "C" fn IOSurfaceCreateMachPort(surface: CFTypeRef) -> u32 {
    let Some(state) = state(surface) else {
        return darwin::mach::space::MACH_PORT_NULL;
    };
    let Some(fd) = state.backing.duplicate_fd() else {
        return darwin::mach::space::MACH_PORT_NULL;
    };
    state.backing.mach_ported().store(1, Ordering::Release);
    darwin::mach::iosurface::insert(state.backing.identity, fd, state.backing.len as u64)
        .unwrap_or(darwin::mach::space::MACH_PORT_NULL)
}

/// `IOSurfaceRef IOSurfaceLookupFromMachPort(mach_port_t)`.
pub unsafe extern "C" fn IOSurfaceLookupFromMachPort(port: u32) -> CFTypeRef {
    let Ok((identity, fd, size)) = darwin::mach::iosurface::open(port) else {
        return std::ptr::null();
    };
    if let Some(state) = find_surface(|entry| entry.identity == identity) {
        return match state.backing.same_file(&fd) {
            true => allocate_surface(state),
            false => std::ptr::null(),
        };
    }
    let Ok(size) = usize::try_from(size) else {
        return std::ptr::null();
    };
    let Some(backing) = Backing::map(identity, fd, size) else {
        return std::ptr::null();
    };
    let Some(description) = read_header(&backing) else {
        return std::ptr::null();
    };
    register_surface(backing, description).map_or(std::ptr::null(), allocate_surface)
}

/// Whether two live IOSurface references name the same local backing.
///
/// # Safety
///
/// Both references are live CF objects or null.
pub unsafe fn same_backing(first: CFTypeRef, second: CFTypeRef) -> bool {
    match (state(first), state(second)) {
        (Some(first), Some(second)) => std::ptr::eq(first, second),
        _ => false,
    }
}

pub unsafe extern "C" fn IOSurfaceGetID(surface: CFTypeRef) -> u32 {
    state(surface).map_or(0, |s| s.id)
}

pub unsafe extern "C" fn IOSurfaceGetTypeID() -> CFTypeID {
    corefoundation::base::type_id(class())
}

/// `IOReturn IOSurfaceLock(IOSurfaceRef, IOSurfaceLockOptions, uint32_t *seed)`.
pub unsafe extern "C" fn IOSurfaceLock(surface: CFTypeRef, options: u32, seed: *mut u32) -> i32 {
    let Some(state) = state(surface) else {
        return BAD_ARGUMENT;
    };
    let mut access = state.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
    let Some(locks) = access.locks.checked_add(1) else {
        return BAD_ARGUMENT;
    };
    access.locks = locks;
    if options & LOCK_READ_ONLY == 0 {
        if access.writers == 0 {
            // Odd while a CPU writer may be changing shared bytes.
            state.backing.revision().fetch_add(1, Ordering::AcqRel);
        }
        access.writers += 1;
        access.write_epoch = access.write_epoch.wrapping_add(1);
    }
    if !seed.is_null() {
        // SAFETY: the caller's out-pointer.
        unsafe { *seed = state.backing.seed().load(Ordering::Acquire) };
    }
    SUCCESS
}

/// `IOSurfaceUnlock`: a write lock ending is a modification, which is what the
/// seed counts.
pub unsafe extern "C" fn IOSurfaceUnlock(surface: CFTypeRef, options: u32, seed: *mut u32) -> i32 {
    let Some(state) = state(surface) else {
        return BAD_ARGUMENT;
    };
    let mut access = state.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
    if access.locks == 0 {
        return NOT_LOCKED;
    }
    access.locks -= 1;
    if options & LOCK_READ_ONLY == 0 {
        access.writers = access.writers.saturating_sub(1);
        state.backing.seed().fetch_add(1, Ordering::AcqRel);
        access.generation = access.generation.and_then(|n| n.checked_add(1));
        if access.writers == 0 {
            // Even again: the publication is complete.
            state.backing.revision().fetch_add(1, Ordering::AcqRel);
        }
    }
    if access.locks == 0 {
        // Unlock options that did not match the lock's must not strand a writer.
        if access.writers != 0 {
            state.backing.revision().fetch_add(1, Ordering::AcqRel);
        }
        access.writers = 0;
    }
    if !seed.is_null() {
        // SAFETY: the caller's out-pointer.
        unsafe { *seed = state.backing.seed().load(Ordering::Acquire) };
    }
    SUCCESS
}

pub unsafe extern "C" fn IOSurfaceGetSeed(surface: CFTypeRef) -> u32 {
    state(surface).map_or(0, |s| s.backing.seed().load(Ordering::Acquire))
}

pub unsafe extern "C" fn IOSurfaceGetAllocSize(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.alloc_size)
}

pub unsafe extern "C" fn IOSurfaceGetWidth(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.width)
}

pub unsafe extern "C" fn IOSurfaceGetHeight(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.height)
}

pub unsafe extern "C" fn IOSurfaceGetBytesPerElement(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.bytes_per_element)
}

pub unsafe extern "C" fn IOSurfaceGetBytesPerRow(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.bytes_per_row)
}

pub unsafe extern "C" fn IOSurfaceGetElementWidth(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.element_width)
}

pub unsafe extern "C" fn IOSurfaceGetElementHeight(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.element_height)
}

pub unsafe extern "C" fn IOSurfaceGetPixelFormat(surface: CFTypeRef) -> u32 {
    state(surface).map_or(0, |s| s.pixel_format)
}

/// The base address, which a caller may use whether or not it holds a lock -
/// the lock is a coherency promise, not an access check.
pub unsafe extern "C" fn IOSurfaceGetBaseAddress(surface: CFTypeRef) -> *mut c_void {
    state(surface).map_or(std::ptr::null_mut(), |s| {
        s.backing.cpu_exposed().store(1, Ordering::Release);
        // SAFETY: the offset lies inside the allocation, which covers it.
        unsafe { s.memory.add(s.offset) }.cast()
    })
}

pub unsafe extern "C" fn IOSurfaceGetPlaneCount(surface: CFTypeRef) -> usize {
    state(surface).map_or(0, |s| s.planes.len())
}

fn plane(surface: CFTypeRef, index: usize) -> Option<&'static Plane> {
    state(surface)?.planes.get(index)
}

pub unsafe extern "C" fn IOSurfaceGetWidthOfPlane(surface: CFTypeRef, index: usize) -> usize {
    plane(surface, index).map_or(0, |p| p.width)
}

pub unsafe extern "C" fn IOSurfaceGetHeightOfPlane(surface: CFTypeRef, index: usize) -> usize {
    plane(surface, index).map_or(0, |p| p.height)
}

pub unsafe extern "C" fn IOSurfaceGetBytesPerRowOfPlane(surface: CFTypeRef, index: usize) -> usize {
    plane(surface, index).map_or(0, |p| p.bytes_per_row)
}

pub unsafe extern "C" fn IOSurfaceGetBytesPerElementOfPlane(
    surface: CFTypeRef,
    index: usize,
) -> usize {
    plane(surface, index).map_or(0, |p| p.bytes_per_element)
}

pub unsafe extern "C" fn IOSurfaceGetElementWidthOfPlane(
    surface: CFTypeRef,
    index: usize,
) -> usize {
    plane(surface, index).map_or(0, |p| p.element_width)
}

pub unsafe extern "C" fn IOSurfaceGetElementHeightOfPlane(
    surface: CFTypeRef,
    index: usize,
) -> usize {
    plane(surface, index).map_or(0, |p| p.element_height)
}

pub unsafe extern "C" fn IOSurfaceGetOffsetOfPlane(surface: CFTypeRef, index: usize) -> usize {
    plane(surface, index).map_or(0, |p| p.offset)
}

pub unsafe extern "C" fn IOSurfaceGetSizeOfPlane(surface: CFTypeRef, index: usize) -> usize {
    plane(surface, index).map_or(0, |p| p.size)
}

pub unsafe extern "C" fn IOSurfaceGetBaseAddressOfPlane(
    surface: CFTypeRef,
    index: usize,
) -> *mut c_void {
    let Some(state) = state(surface) else {
        return std::ptr::null_mut();
    };
    state.planes.get(index).map_or(std::ptr::null_mut(), |p| {
        state.backing.cpu_exposed().store(1, Ordering::Release);
        // SAFETY: every plane end was checked against the owning allocation.
        unsafe { state.memory.add(p.offset) }.cast()
    })
}

pub unsafe extern "C" fn IOSurfaceIncrementUseCount(surface: CFTypeRef) {
    if let Some(state) = state(surface) {
        state.backing.use_count().fetch_add(1, Ordering::AcqRel);
    }
}

pub unsafe extern "C" fn IOSurfaceDecrementUseCount(surface: CFTypeRef) {
    if let Some(state) = state(surface) {
        let _ = state
            .backing
            .use_count()
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n > 0).then(|| n - 1)
            });
    }
}

pub unsafe extern "C" fn IOSurfaceGetUseCount(surface: CFTypeRef) -> i32 {
    state(surface).map_or(0, |s| s.backing.use_count().load(Ordering::Acquire))
}

/// `Boolean IOSurfaceIsInUse(IOSurfaceRef)`: whether anything - here, a
/// layer showing it - holds a use count on it.
pub unsafe extern "C" fn IOSurfaceIsInUse(surface: CFTypeRef) -> u8 {
    u8::from(state(surface).is_some_and(|s| s.backing.use_count().load(Ordering::Acquire) > 0))
}

pub unsafe extern "C" fn IOSurfaceSetValue(surface: CFTypeRef, key: CFTypeRef, value: CFTypeRef) {
    let Some(state) = state(surface) else {
        return;
    };
    if key.is_null() || value.is_null() {
        return;
    }
    let (key, value) = (retain(key) as usize, retain(value) as usize);
    let mut values = state.values.lock().unwrap_or_else(|e| e.into_inner());
    let found = values.iter_mut().find(|(k, _)| {
        // SAFETY: two live CF objects.
        unsafe { corefoundation::api::CFEqual(*k as CFTypeRef, key as CFTypeRef) != 0 }
    });
    match found {
        Some(entry) => {
            let old = std::mem::replace(entry, (key, value));
            drop(values);
            release(old.0 as CFTypeRef);
            release(old.1 as CFTypeRef);
        }
        None => values.push((key, value)),
    }
}

/// `CFTypeRef IOSurfaceCopyValue(IOSurfaceRef, CFStringRef)`, retained.
pub unsafe extern "C" fn IOSurfaceCopyValue(surface: CFTypeRef, key: CFTypeRef) -> CFTypeRef {
    let Some(state) = state(surface) else {
        return std::ptr::null();
    };
    let values = state.values.lock().unwrap_or_else(|e| e.into_inner());
    values
        .iter()
        // SAFETY: a live key and the caller's.
        .find(|(k, _)| unsafe { corefoundation::api::CFEqual(*k as CFTypeRef, key) != 0 })
        .map_or(std::ptr::null(), |(_, v)| retain(*v as CFTypeRef))
}

pub unsafe extern "C" fn IOSurfaceRemoveValue(surface: CFTypeRef, key: CFTypeRef) {
    let Some(state) = state(surface) else {
        return;
    };
    let removed: Vec<(usize, usize)> = {
        let mut values = state.values.lock().unwrap_or_else(|e| e.into_inner());
        let (gone, kept) = std::mem::take(&mut *values)
            .into_iter()
            .partition(|(k, _)| {
                // SAFETY: a live key and the caller's.
                unsafe { corefoundation::api::CFEqual(*k as CFTypeRef, key) != 0 }
            });
        *values = kept;
        gone
    };
    for (k, v) in removed {
        release(k as CFTypeRef);
        release(v as CFTypeRef);
    }
}

/// `IOSurfaceSetValues`: every pair of `dictionary`, over what is there.
pub unsafe extern "C" fn IOSurfaceSetValues(surface: CFTypeRef, dictionary: CFTypeRef) {
    // SAFETY: null or a dictionary the caller passed.
    let Some(pairs) = (unsafe { corefoundation::collections::dictionary(dictionary) })
        .map(|d| d.entries().to_vec())
    else {
        return;
    };
    for (key, value) in pairs {
        // SAFETY: entries of a live dictionary.
        unsafe { IOSurfaceSetValue(surface, key, value) };
    }
}

/// `CFDictionaryRef IOSurfaceCopyAllValues(IOSurfaceRef)`, retained.
pub unsafe extern "C" fn IOSurfaceCopyAllValues(surface: CFTypeRef) -> CFTypeRef {
    let Some(state) = state(surface) else {
        return std::ptr::null();
    };
    let pairs: Vec<(CFTypeRef, CFTypeRef)> = state
        .values
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(k, v)| (*k as CFTypeRef, *v as CFTypeRef))
        .collect();
    corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    )
}

pub unsafe extern "C" fn IOSurfaceRemoveAllValues(surface: CFTypeRef) {
    let Some(state) = state(surface) else {
        return;
    };
    let removed = std::mem::take(&mut *state.values.lock().unwrap_or_else(|e| e.into_inner()));
    for (k, v) in removed {
        release(k as CFTypeRef);
        release(v as CFTypeRef);
    }
}

/// `size_t IOSurfaceAlignProperty(CFStringRef, size_t)`: `value` rounded up to
/// what `IOSurfaceCreate` will make of it.
pub unsafe extern "C" fn IOSurfaceAlignProperty(property: CFTypeRef, value: usize) -> usize {
    let alignment = key_name(property).map_or(1, alignment_of);
    align_up(value, alignment).unwrap_or(value)
}

pub unsafe extern "C" fn IOSurfaceGetPropertyAlignment(property: CFTypeRef) -> usize {
    key_name(property).map_or(1, alignment_of)
}

pub unsafe extern "C" fn IOSurfaceGetPropertyMaximum(property: CFTypeRef) -> usize {
    let row = MAX_EXTENT * MAX_BYTES_PER_ELEMENT;
    match key_name(property) {
        Some(
            WIDTH | HEIGHT | ELEMENT_WIDTH | ELEMENT_HEIGHT | PLANE_WIDTH | PLANE_HEIGHT
            | PLANE_ELEMENT_WIDTH | PLANE_ELEMENT_HEIGHT,
        ) => MAX_EXTENT,
        Some(BYTES_PER_ELEMENT | PLANE_BYTES_PER_ELEMENT) => MAX_BYTES_PER_ELEMENT,
        Some(BYTES_PER_ROW | PLANE_BYTES_PER_ROW) => row,
        Some(ALLOC_SIZE | PLANE_OFFSET | PLANE_SIZE) => row * MAX_EXTENT,
        _ => 0,
    }
}

/// A surface's pixels as a compositor reads them.
#[derive(Clone, Copy, Debug)]
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub bytes_per_row: usize,
    pub bytes_per_element: usize,
    pub pixel_format: u32,
    pub data: *const u8,
}

/// `object`'s pixels, or `None` for something that is not a surface.
///
/// The pointer is valid for `bytes_per_row * height` bytes for as long as the
/// caller holds a reference to `object`.
pub fn pixels(object: CFTypeRef) -> Option<Pixels> {
    let state = state(object)?;
    if !state.planes.is_empty() {
        return None;
    }
    Some(Pixels {
        width: state.width,
        height: state.height,
        bytes_per_row: state.bytes_per_row,
        bytes_per_element: state.bytes_per_element,
        pixel_format: state.pixel_format,
        // SAFETY: the offset lies inside the allocation.
        data: unsafe { state.memory.add(state.offset) },
    })
}

/// Owned visible pixels from a completed CPU publication. Padding is omitted.
#[derive(Clone)]
pub struct Snapshot {
    identity: Arc<()>,
    generation: u64,
    shared_generation: u64,
    published: bool,
    pub width: usize,
    pub height: usize,
    pub pixel_format: u32,
    bytes: Arc<[u8]>,
}

impl Snapshot {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_published(&self) -> bool {
        self.published
    }

    pub fn same_pixels(&self, other: &Self) -> bool {
        self.published
            && other.published
            && self.width == other.width
            && self.height == other.height
            && self.pixel_format == other.pixel_format
            && Arc::ptr_eq(&self.bytes, &other.bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    Busy,
    Unsupported,
}

/// A completed content publication, independent of the public 32-bit seed.
///
/// CPU write unlocks and completed GPU copies both move this revision.  The
/// public seed remains an IOSurfaceLock/IOSurfaceUnlock counter, as Apple's
/// API documents it.
#[derive(Clone)]
pub struct ContentRevision {
    identity: Arc<()>,
    generation: u64,
    shared_generation: u64,
}

/// The visible bytes copied from one IOSurface plane, together with the
/// publication they came from.
pub struct PlaneRows {
    pub bytes: Vec<u8>,
    pub revision: ContentRevision,
}

fn content_revision_locked(
    state: &State,
    access: &CpuAccess,
) -> Result<ContentRevision, SnapshotError> {
    if access.writers != 0 {
        return Err(SnapshotError::Busy);
    }
    let shared_generation = state.backing.revision().load(Ordering::Acquire);
    if shared_generation & 1 != 0 {
        return Err(SnapshotError::Busy);
    }
    Ok(ContentRevision {
        identity: access.identity.clone(),
        generation: access.generation.ok_or(SnapshotError::Unsupported)?,
        shared_generation,
    })
}

/// The current completed content revision.  Unlike [`publication`], this is
/// valid for packed and planar layouts of any pixel format.
pub fn content_revision(object: CFTypeRef) -> Result<ContentRevision, SnapshotError> {
    let state = state(object).ok_or(SnapshotError::Unsupported)?;
    let access = state
        .cpu_access
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    content_revision_locked(state, &access)
}

/// Whether no completed CPU or GPU publication has followed `revision`.
pub fn content_revision_is_current(object: CFTypeRef, revision: &ContentRevision) -> bool {
    let Some(state) = state(object) else {
        return false;
    };
    let access = state
        .cpu_access
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    access.writers == 0
        && access.generation == Some(revision.generation)
        && revision.shared_generation & 1 == 0
        && state.backing.revision().load(Ordering::Acquire) == revision.shared_generation
        && Arc::ptr_eq(&access.identity, &revision.identity)
}

fn transfer_layout(state: &State, plane: usize) -> Option<(usize, usize, usize)> {
    match state.planes.is_empty() {
        true if plane == 0 => Some((
            state.offset,
            state.bytes_per_row,
            state.alloc_size.checked_sub(state.offset)?,
        )),
        true => None,
        false => state
            .planes
            .get(plane)
            .map(|plane| (plane.offset, plane.bytes_per_row, plane.size)),
    }
}

fn transfer_length(
    row_bytes: usize,
    plane_size: usize,
    visible_row_bytes: usize,
    height: usize,
) -> Option<usize> {
    if visible_row_bytes == 0 || height == 0 || visible_row_bytes > row_bytes {
        return None;
    }
    let occupied = (height - 1)
        .checked_mul(row_bytes)?
        .checked_add(visible_row_bytes)?;
    (occupied <= plane_size)
        .then(|| visible_row_bytes.checked_mul(height))
        .flatten()
}

/// Copy the visible rows of one plane after the last completed publication.
///
/// The CPU-access gate stays held while the rows are copied, so a writer
/// cannot begin an IOSurfaceLock publication halfway through the image.
///
/// # Safety
///
/// `object` is retained for the duration of the call.
pub unsafe fn copy_plane_rows(
    object: CFTypeRef,
    plane: usize,
    visible_row_bytes: usize,
    height: usize,
) -> Result<PlaneRows, SnapshotError> {
    let state = state(object).ok_or(SnapshotError::Unsupported)?;
    let (offset, row_bytes, plane_size) =
        transfer_layout(state, plane).ok_or(SnapshotError::Unsupported)?;
    let length = transfer_length(row_bytes, plane_size, visible_row_bytes, height)
        .ok_or(SnapshotError::Unsupported)?;
    let access = state
        .cpu_access
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let revision = content_revision_locked(state, &access)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| SnapshotError::Unsupported)?;
    for row in 0..height {
        // SAFETY: transfer_length checked every visible row against the plane,
        // whose offset and size were checked when the surface was created.
        let source = unsafe { state.memory.add(offset + row * row_bytes) };
        // SAFETY: the range above is inside the retained surface allocation.
        bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(source, visible_row_bytes) });
    }
    if state.backing.revision().load(Ordering::Acquire) != revision.shared_generation {
        return Err(SnapshotError::Busy);
    }
    drop(access);
    Ok(PlaneRows { bytes, revision })
}

/// Publish rows read back from a GPU texture into one IOSurface plane.
///
/// This advances the internal content revision only when bytes changed.  It
/// deliberately does not advance IOSurfaceGetSeed: that counter describes
/// CPU lock/unlock publications.
///
/// # Safety
///
/// `object` is retained for the duration of the call.
pub unsafe fn publish_gpu_plane_rows(
    object: CFTypeRef,
    plane: usize,
    visible_row_bytes: usize,
    height: usize,
    bytes: &[u8],
) -> Result<ContentRevision, SnapshotError> {
    let state = state(object).ok_or(SnapshotError::Unsupported)?;
    let (offset, row_bytes, plane_size) =
        transfer_layout(state, plane).ok_or(SnapshotError::Unsupported)?;
    let length = transfer_length(row_bytes, plane_size, visible_row_bytes, height)
        .ok_or(SnapshotError::Unsupported)?;
    if bytes.len() != length {
        return Err(SnapshotError::Unsupported);
    }
    let mut access = state
        .cpu_access
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if access.writers != 0 {
        return Err(SnapshotError::Busy);
    }
    let first_changed = (0..height).position(|row| {
        let destination = unsafe { state.memory.add(offset + row * row_bytes) };
        let source = &bytes[row * visible_row_bytes..(row + 1) * visible_row_bytes];
        let current = unsafe { std::slice::from_raw_parts(destination, visible_row_bytes) };
        current != source
    });
    if let Some(first_row) = first_changed {
        // Seqlock-style shared publication: odd while bytes are copied, even
        // when another process may consume them.
        state.backing.revision().fetch_add(1, Ordering::AcqRel);
        // SAFETY: `first_row < height`, `transfer_length` checked every row
        // against the plane, and `bytes` is disjoint from `state.memory`.
        unsafe {
            let destination = state.memory.add(offset + first_row * row_bytes);
            let source = &bytes[first_row * visible_row_bytes..(first_row + 1) * visible_row_bytes];
            std::ptr::copy_nonoverlapping(source.as_ptr(), destination, visible_row_bytes);
        }
        for row in (first_row + 1)..height {
            // SAFETY: transfer_length checked the destination row against the
            // plane and the source slice is exactly `length` bytes.
            let destination = unsafe { state.memory.add(offset + row * row_bytes) };
            let source = &bytes[row * visible_row_bytes..(row + 1) * visible_row_bytes];
            // SAFETY: the destination range is inside the retained allocation.
            let current = unsafe { std::slice::from_raw_parts(destination, visible_row_bytes) };
            if current != source {
                // SAFETY: the source and destination do not overlap and both have
                // `visible_row_bytes` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(source.as_ptr(), destination, visible_row_bytes)
                };
            }
        }
        access.generation = access.generation.and_then(|value| value.checked_add(1));
        state.backing.revision().fetch_add(1, Ordering::AcqRel);
        access.identity = Arc::new(());
        access.cached = None;
    }
    content_revision_locked(state, &access)
}

/// Generation-only tracking for a surface too large to snapshot as owned pixels.
#[derive(Clone)]
pub struct Publication {
    identity: Arc<()>,
    generation: u64,
    shared_generation: u64,
}

/// The surface's last image, held weakly so a pooled surface no layer shows
/// does not pin a full frame for the rest of its life.
struct CachedSnapshot {
    generation: u64,
    shared_generation: u64,
    published: bool,
    width: usize,
    height: usize,
    pixel_format: u32,
    bytes: Weak<[u8]>,
}

impl CachedSnapshot {
    fn of(snapshot: &Snapshot) -> Self {
        Self {
            generation: snapshot.generation,
            shared_generation: snapshot.shared_generation,
            published: snapshot.published,
            width: snapshot.width,
            height: snapshot.height,
            pixel_format: snapshot.pixel_format,
            bytes: Arc::downgrade(&snapshot.bytes),
        }
    }
}

const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;

/// The visible row length and image size of a packed 32-bit surface, the
/// only kind whose publications are tracked.
fn packed_layout(s: &State) -> Result<(usize, usize), SnapshotError> {
    if !s.planes.is_empty()
        || s.bytes_per_element != 4
        || s.element_width != 1
        || s.element_height != 1
        || !matches!(s.pixel_format, PIXEL_FORMAT_BGRA | 0x52474241)
    {
        return Err(SnapshotError::Unsupported);
    }
    let row_bytes = s.width.checked_mul(4).ok_or(SnapshotError::Unsupported)?;
    let length = row_bytes
        .checked_mul(s.height)
        .ok_or(SnapshotError::Unsupported)?;
    let end = s
        .bytes_per_row
        .checked_mul(s.height)
        .and_then(|n| n.checked_add(s.offset))
        .ok_or(SnapshotError::Unsupported)?;
    if row_bytes > s.bytes_per_row || end > s.alloc_size {
        return Err(SnapshotError::Unsupported);
    }
    Ok((row_bytes, length))
}

/// Capture completed publication metadata without copying the pixel buffer.
/// The caller holds a reference to `object`.
pub fn publication(object: CFTypeRef) -> Result<Publication, SnapshotError> {
    let s = state(object).ok_or(SnapshotError::Unsupported)?;
    let access = s.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
    if access.writers != 0 {
        return Err(SnapshotError::Busy);
    }
    let shared_generation = s.backing.revision().load(Ordering::Acquire);
    if shared_generation & 1 != 0 {
        return Err(SnapshotError::Busy);
    }
    packed_layout(s)?;
    Ok(Publication {
        identity: access.identity.clone(),
        generation: access.generation.ok_or(SnapshotError::Unsupported)?,
        shared_generation,
    })
}

fn is_current(
    object: CFTypeRef,
    identity: &Arc<()>,
    generation: u64,
    shared_generation: u64,
) -> bool {
    let Some(s) = state(object) else {
        return false;
    };
    let access = s.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
    access.writers == 0
        && access.generation == Some(generation)
        && shared_generation & 1 == 0
        && s.backing.revision().load(Ordering::Acquire) == shared_generation
        && Arc::ptr_eq(&access.identity, identity)
}

pub fn publication_is_current(object: CFTypeRef, publication: &Publication) -> bool {
    is_current(
        object,
        &publication.identity,
        publication.generation,
        publication.shared_generation,
    )
}

/// What a snapshot needs from the gate. The compare and copy then run without
/// the mutex, so a guest's IOSurfaceLock never waits behind them.
struct Gate {
    generation: u64,
    shared_generation: u64,
    epoch: u64,
    identity: Arc<()>,
    row_bytes: usize,
    length: usize,
    cached: Option<Snapshot>,
}

fn open_gate(s: &State) -> Result<Gate, SnapshotError> {
    let access = s.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
    if access.writers != 0 {
        return Err(SnapshotError::Busy);
    }
    let generation = access.generation.ok_or(SnapshotError::Unsupported)?;
    let shared_generation = s.backing.revision().load(Ordering::Acquire);
    if shared_generation & 1 != 0 {
        return Err(SnapshotError::Busy);
    }
    let (row_bytes, length) = packed_layout(s)?;
    if length > MAX_SNAPSHOT_BYTES {
        return Err(SnapshotError::Unsupported);
    }
    let cached = access.cached.as_ref().and_then(|c| {
        Some(Snapshot {
            identity: access.identity.clone(),
            generation: c.generation,
            shared_generation: c.shared_generation,
            published: c.published,
            width: c.width,
            height: c.height,
            pixel_format: c.pixel_format,
            bytes: c.bytes.upgrade()?,
        })
    });
    Ok(Gate {
        generation,
        shared_generation,
        epoch: access.write_epoch,
        identity: access.identity.clone(),
        row_bytes,
        length,
        cached,
    })
}

impl Gate {
    fn fits(&self, s: &State, p: &Snapshot) -> bool {
        p.width == s.width && p.height == s.height && p.pixel_format == s.pixel_format
    }

    fn row<'a>(&self, s: &'a State, y: usize) -> &'a [u8] {
        // SAFETY: packed_layout bounds-checked every visible row, and the
        // caller retains the surface, which owns the memory.
        unsafe {
            std::slice::from_raw_parts(s.memory.add(s.offset + y * s.bytes_per_row), self.row_bytes)
        }
    }

    fn matches(&self, s: &State, p: &Snapshot) -> bool {
        (0..s.height)
            .all(|y| self.row(s, y) == &p.bytes[y * self.row_bytes..(y + 1) * self.row_bytes])
    }

    fn copy(&self, s: &State) -> Result<Arc<[u8]>, SnapshotError> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.length)
            .map_err(|_| SnapshotError::Unsupported)?;
        for y in 0..s.height {
            bytes.extend_from_slice(self.row(s, y));
        }
        Ok(bytes.into())
    }

    fn snapshot(&self, s: &State, bytes: Arc<[u8]>) -> Snapshot {
        Snapshot {
            identity: self.identity.clone(),
            generation: self.generation,
            shared_generation: self.shared_generation,
            published: self.generation != 0 || self.shared_generation != 0,
            width: s.width,
            height: s.height,
            pixel_format: s.pixel_format,
            bytes,
        }
    }

    /// Reacquire the mutex once the bytes were read. A writer that locked in
    /// the meantime may have torn them, and the read is thrown away.
    fn close<'a>(
        &self,
        s: &'a State,
    ) -> Result<std::sync::MutexGuard<'a, CpuAccess>, SnapshotError> {
        let access = s.cpu_access.lock().unwrap_or_else(|e| e.into_inner());
        if access.write_epoch != self.epoch
            || access.generation != Some(self.generation)
            || s.backing.revision().load(Ordering::Acquire) != self.shared_generation
            || !Arc::ptr_eq(&access.identity, &self.identity)
        {
            return Err(SnapshotError::Busy);
        }
        Ok(access)
    }
}

/// Copy a surface's last complete CPU publication. A writer that locks while
/// the bytes are read makes this Busy rather than waiting on it; this does
/// not serialize guest locks with one another or claim GPU exclusion.
///
/// # Safety
/// The caller retains `object`. CPU producers must bracket writes with
/// IOSurfaceLock/Unlock; unannounced writes through saved pointers cannot be
/// synchronized. Completed GPU publications advance the shared revision.
pub unsafe fn snapshot(
    object: CFTypeRef,
    previous: Option<&Snapshot>,
) -> Result<Snapshot, SnapshotError> {
    // SAFETY: the caller retains the surface and must respect the CPU lock contract.
    unsafe { snapshot_impl(object, previous, false) }
}

/// Recompare live bytes for an explicit layer contents assignment, even when
/// the publication generation is unchanged. This also handles guests which
/// edit their surface through IOSurfaceGetBaseAddress without CPU locks.
/// Such unsynchronized writers are not safe to read concurrently.
///
/// # Safety
/// The caller retains `object`. Concurrent writes must be synchronized.
pub unsafe fn snapshot_revalidated(
    object: CFTypeRef,
    previous: Option<&Snapshot>,
) -> Result<Snapshot, SnapshotError> {
    // SAFETY: as documented for snapshot_revalidated.
    unsafe { snapshot_impl(object, previous, true) }
}

const MAX_RECENT_BACKING_SNAPSHOTS: usize = 4;
const MAX_RECENT_BACKING_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

struct RecentBackingSnapshot {
    backing_identity: u64,
    shared_generation: u64,
    seed: u32,
    width: usize,
    height: usize,
    pixel_format: u32,
    bytes: Arc<[u8]>,
}

static RECENT_BACKING_SNAPSHOTS: Mutex<Vec<RecentBackingSnapshot>> = Mutex::new(Vec::new());

fn lookup_recent_backing_snapshot(
    s: &State,
    shared_generation: u64,
    seed: u32,
) -> Option<Arc<[u8]>> {
    let mut cache = RECENT_BACKING_SNAPSHOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let pos = cache.iter().position(|entry| {
        entry.backing_identity == s.backing.identity
            && entry.shared_generation == shared_generation
            && entry.seed == seed
            && entry.width == s.width
            && entry.height == s.height
            && entry.pixel_format == s.pixel_format
    })?;
    let entry = cache.remove(pos);
    let bytes = entry.bytes.clone();
    cache.push(entry);
    Some(bytes)
}

fn store_recent_backing_snapshot(s: &State, shared_generation: u64, seed: u32, bytes: &Arc<[u8]>) {
    if bytes.len() > MAX_RECENT_BACKING_SNAPSHOT_BYTES {
        return;
    }
    let mut cache = RECENT_BACKING_SNAPSHOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.retain(|entry| entry.backing_identity != s.backing.identity);
    if cache.len() >= MAX_RECENT_BACKING_SNAPSHOTS {
        cache.remove(0);
    }
    cache.push(RecentBackingSnapshot {
        backing_identity: s.backing.identity,
        shared_generation,
        seed,
        width: s.width,
        height: s.height,
        pixel_format: s.pixel_format,
        bytes: bytes.clone(),
    });
}

unsafe fn snapshot_impl(
    object: CFTypeRef,
    previous: Option<&Snapshot>,
    revalidate: bool,
) -> Result<Snapshot, SnapshotError> {
    let s = state(object).ok_or(SnapshotError::Unsupported)?;
    let gate = open_gate(s)?;
    let cpu_exposed = s.backing.cpu_exposed().load(Ordering::Acquire) != 0;
    let mach_ported = s.backing.mach_ported().load(Ordering::Acquire) != 0;
    let seed = s.backing.seed().load(Ordering::Acquire);
    let compatible = previous.filter(|p| gate.fits(s, p));
    let shared = gate.cached.as_ref().filter(|p| gate.fits(s, p));
    let current = |p: &&Snapshot| {
        p.published
            && p.generation == gate.generation
            && p.shared_generation == gate.shared_generation
            && Arc::ptr_eq(&p.identity, &gate.identity)
    };
    let reusable = [shared, compatible].into_iter().flatten().find(current);
    if (!revalidate || !cpu_exposed)
        && let Some(p) = reusable
    {
        return Ok(p.clone());
    }
    if mach_ported
        && !cpu_exposed
        && (gate.generation != 0 || gate.shared_generation != 0)
        && let Some(bytes) = lookup_recent_backing_snapshot(s, gate.shared_generation, seed)
    {
        let result = gate.snapshot(s, bytes);
        let mut access = gate.close(s)?;
        if s.backing.cpu_exposed().load(Ordering::Acquire) == 0
            && s.backing.seed().load(Ordering::Acquire) == seed
        {
            access.cached = Some(CachedSnapshot::of(&result));
            return Ok(result);
        }
    }
    let (bytes, stale) = match [shared, compatible]
        .into_iter()
        .flatten()
        .find(|p| gate.matches(s, p))
    {
        Some(p) => (p.bytes.clone(), false),
        None => (gate.copy(s)?, reusable.is_some()),
    };
    let mut result = gate.snapshot(s, bytes);
    let mut access = gate.close(s)?;
    if stale {
        // Bytes written without a lock left the generation alone, so every
        // snapshot of the old image would otherwise still look current.
        access.identity = Arc::new(());
        result.identity = access.identity.clone();
    } else if mach_ported
        && result.published
        && s.backing.cpu_exposed().load(Ordering::Acquire) == 0
        && s.backing.seed().load(Ordering::Acquire) == seed
    {
        store_recent_backing_snapshot(s, gate.shared_generation, seed, &result.bytes);
    }
    access.cached = Some(CachedSnapshot::of(&result));
    Ok(result)
}

/// Metadata only: an active CPU writer or a later publication needs a redraw.
/// An initial generation-zero snapshot can be current without being eligible
/// for content deduplication; its first completed CPU publication invalidates it.
/// The caller retains `object` for this call.
pub fn snapshot_is_current(object: CFTypeRef, snapshot: &Snapshot) -> bool {
    is_current(
        object,
        &snapshot.identity,
        snapshot.generation,
        snapshot.shared_generation,
    )
}

/// A CPU producer has an outstanding write lock, so there is no new complete
/// image to render yet. Read-only locks and GPU writes are not counted.
pub fn cpu_access_active(object: CFTypeRef) -> bool {
    state(object).is_some_and(|s| {
        s.cpu_access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .writers
            != 0
    })
}

/// Whether `object` is an `IOSurfaceRef`.
pub fn is_surface(object: CFTypeRef) -> bool {
    state(object).is_some()
}

/// Offset of the public base address in the surface allocation.
pub fn allocation_offset(object: CFTypeRef) -> Option<usize> {
    Some(state(object)?.offset)
}

exports::exports! {
    functions {
        "IOSurfaceCreate" => IOSurfaceCreate,
        "IOSurfaceLookup" => IOSurfaceLookup,
        "IOSurfaceCreateMachPort" => IOSurfaceCreateMachPort,
        "IOSurfaceLookupFromMachPort" => IOSurfaceLookupFromMachPort,
        "IOSurfaceGetID" => IOSurfaceGetID,
        "IOSurfaceGetTypeID" => IOSurfaceGetTypeID,
        "IOSurfaceLock" => IOSurfaceLock,
        "IOSurfaceUnlock" => IOSurfaceUnlock,
        "IOSurfaceGetSeed" => IOSurfaceGetSeed,
        "IOSurfaceGetAllocSize" => IOSurfaceGetAllocSize,
        "IOSurfaceGetWidth" => IOSurfaceGetWidth,
        "IOSurfaceGetHeight" => IOSurfaceGetHeight,
        "IOSurfaceGetBytesPerElement" => IOSurfaceGetBytesPerElement,
        "IOSurfaceGetBytesPerRow" => IOSurfaceGetBytesPerRow,
        "IOSurfaceGetElementWidth" => IOSurfaceGetElementWidth,
        "IOSurfaceGetElementHeight" => IOSurfaceGetElementHeight,
        "IOSurfaceGetPixelFormat" => IOSurfaceGetPixelFormat,
        "IOSurfaceGetBaseAddress" => IOSurfaceGetBaseAddress,
        "IOSurfaceGetPlaneCount" => IOSurfaceGetPlaneCount,
        "IOSurfaceGetWidthOfPlane" => IOSurfaceGetWidthOfPlane,
        "IOSurfaceGetHeightOfPlane" => IOSurfaceGetHeightOfPlane,
        "IOSurfaceGetBytesPerRowOfPlane" => IOSurfaceGetBytesPerRowOfPlane,
        "IOSurfaceGetBytesPerElementOfPlane" => IOSurfaceGetBytesPerElementOfPlane,
        "IOSurfaceGetElementWidthOfPlane" => IOSurfaceGetElementWidthOfPlane,
        "IOSurfaceGetElementHeightOfPlane" => IOSurfaceGetElementHeightOfPlane,
        "IOSurfaceGetOffsetOfPlane" => IOSurfaceGetOffsetOfPlane,
        "IOSurfaceGetSizeOfPlane" => IOSurfaceGetSizeOfPlane,
        "IOSurfaceGetBaseAddressOfPlane" => IOSurfaceGetBaseAddressOfPlane,
        "IOSurfaceIncrementUseCount" => IOSurfaceIncrementUseCount,
        "IOSurfaceDecrementUseCount" => IOSurfaceDecrementUseCount,
        "IOSurfaceGetUseCount" => IOSurfaceGetUseCount,
        "IOSurfaceIsInUse" => IOSurfaceIsInUse,
        "IOSurfaceSetValue" => IOSurfaceSetValue,
        "IOSurfaceCopyValue" => IOSurfaceCopyValue,
        "IOSurfaceRemoveValue" => IOSurfaceRemoveValue,
        "IOSurfaceSetValues" => IOSurfaceSetValues,
        "IOSurfaceCopyAllValues" => IOSurfaceCopyAllValues,
        "IOSurfaceRemoveAllValues" => IOSurfaceRemoveAllValues,
        "IOSurfaceAlignProperty" => IOSurfaceAlignProperty,
        "IOSurfaceGetPropertyAlignment" => IOSurfaceGetPropertyAlignment,
        "IOSurfaceGetPropertyMaximum" => IOSurfaceGetPropertyMaximum,
    }
}

#[cfg(test)]
mod tests;
