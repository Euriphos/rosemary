#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::Mutex;

use corefoundation::base::CFTypeRef;

mod color_space;
pub use color_space::{
    CGColorSpaceCopyICCData, CGColorSpaceCopyICCProfile, CGColorSpaceCopyName,
    CGColorSpaceCopyPropertyList, CGColorSpaceCreateDeviceGray, CGColorSpaceCreateDeviceRGB,
    CGColorSpaceCreatePattern, CGColorSpaceCreateSRGB, CGColorSpaceCreateWithICCData,
    CGColorSpaceCreateWithICCProfile, CGColorSpaceCreateWithName,
    CGColorSpaceCreateWithPlatformColorSpace, CGColorSpaceGetName,
    CGColorSpaceGetNumberOfComponents, CGColorSpaceRelease,
};
pub(crate) use color_space::{create_with_icc_bytes, profile_bytes, space_components, space_model};

/// `CGDataProviderReleaseDataCallback`.
type ReleaseData = Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>;

#[repr(C)]
struct DataProvider {
    isa: *const c_void,
    info: *mut c_void,
    data: *const u8,
    size: usize,
    release: ReleaseData,
}

/// A `CGImage` over the bytes of a data provider, which it retains.
#[repr(C)]
struct Image {
    isa: *const c_void,
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    bitmap_info: u32,
    provider: CFTypeRef,
    space: CFTypeRef,
    /// Made by `CGImageMaskCreate`: its samples say where to paint, 0 being
    /// "paint" and full scale "do not".
    is_mask: bool,
    /// A mask's decode array, which maps a sample's 0 and full scale to the
    /// values above: `[0, 1]` unless the caller gave another.
    decode: [f64; 2],
}

/// An ImageIO source. The encoded data stays retained so decoding can be
/// deferred until `CGImageSourceCreateImageAtIndex`, as it is on Darwin.
#[repr(C)]
struct ImageSource {
    isa: *const c_void,
    state: Mutex<ImageSourceState>,
}

struct ImageSourceState {
    data: CFTypeRef,
    reader: Option<crate::raster::Format>,
    hint: Option<crate::raster::Format>,
    fail_on_hint_mismatch: bool,
    incremental: bool,
    final_data: bool,
}

pub fn install() {
    color_space::install();
    let provider =
        corefoundation::base::register(c"__CGDataProvider", None, size_of::<DataProvider>(), true);
    provider.replace_method(
        objc::sel::get("dealloc"),
        provider_dealloc as *const c_void,
        c"v16@0:8",
    );
    let image = corefoundation::base::register(c"__CGImage", None, size_of::<Image>(), true);
    image.replace_method(
        objc::sel::get("dealloc"),
        image_dealloc as *const c_void,
        c"v16@0:8",
    );
    let source =
        corefoundation::base::register(c"__CGImageSource", None, size_of::<ImageSource>(), true);
    source.replace_method(
        objc::sel::get("dealloc"),
        image_source_dealloc as *const c_void,
        c"v16@0:8",
    );
}

/// Hands the bytes back to their owner, which is how Qt learns that the
/// `QImage` a `CGImage` was made over may be detached again.
unsafe extern "C" fn provider_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGDataProvider`, whose body is `DataProvider`.
    unsafe {
        let provider = &mut *(receiver as *mut DataProvider);
        if let Some(release) = provider.release.take() {
            release(provider.info, provider.data.cast(), provider.size);
        }
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn image_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGImage`, whose body is `Image`.
    unsafe {
        let image = &mut *(receiver as *mut Image);
        for object in [image.provider, image.space] {
            if !object.is_null() {
                corefoundation::api::CFRelease(object);
            }
        }
        image.provider = std::ptr::null();
        image.space = std::ptr::null();
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn image_source_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGImageSource`, whose body is `ImageSource`.
    unsafe {
        let source = &mut *(receiver as *mut ImageSource);
        let state = source
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        let data = std::mem::replace(&mut state.data, std::ptr::null());
        if !data.is_null() {
            corefoundation::api::CFRelease(data);
        }
        std::ptr::drop_in_place(&mut source.state);
        objc::arc::finalize(receiver);
    }
}

unsafe fn source_options(options: CFTypeRef) -> (Option<crate::raster::Format>, bool) {
    if options.is_null() {
        return (None, false);
    }
    let hint_key = foundation::notification::name_object("kCGImageSourceTypeIdentifierHint");
    let hint = unsafe { corefoundation::api::CFDictionaryGetValue(options, hint_key as CFTypeRef) };
    let hint = crate::raster::Format::from_type_identifier(&unsafe {
        foundation::string::bytes(hint as objc::object::Id)
    });
    let fail_key =
        foundation::notification::name_object("kCGImageSourceFailForDataNotMatchingHint");
    let fail = unsafe { corefoundation::api::CFDictionaryGetValue(options, fail_key as CFTypeRef) }
        == corefoundation::collections::boolean(true);
    (hint, hint.is_some() && fail)
}

fn new_image_source(state: ImageSourceState) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    let source = unsafe { corefoundation::base::allocate::<ImageSource>(class) };
    unsafe { std::ptr::addr_of_mut!((*source).state).write(Mutex::new(state)) };
    source as CFTypeRef
}

/// Makes an ImageIO source over encoded image data.
pub unsafe extern "C" fn CGImageSourceCreateWithData(
    data: CFTypeRef,
    options: CFTypeRef,
) -> CFTypeRef {
    // `CFDataGetBytePtr` rejects objects that are not this runtime's CFData.
    // An empty CFData has a non-null sentinel pointer, and is a valid source
    // even though it will not produce an image.
    if unsafe { corefoundation::api::CFDataGetBytePtr(data) }.is_null() {
        return std::ptr::null();
    }
    let (hint, fail_on_hint_mismatch) = unsafe { source_options(options) };
    new_image_source(ImageSourceState {
        data: unsafe { corefoundation::api::CFRetain(data) },
        reader: None,
        hint,
        fail_on_hint_mismatch,
        incremental: false,
        final_data: true,
    })
}

pub unsafe extern "C" fn CGImageSourceCreateIncremental(options: CFTypeRef) -> CFTypeRef {
    let (hint, fail_on_hint_mismatch) = unsafe { source_options(options) };
    new_image_source(ImageSourceState {
        data: std::ptr::null(),
        reader: None,
        hint,
        fail_on_hint_mismatch,
        incremental: true,
        final_data: false,
    })
}

unsafe fn source_bytes(data: CFTypeRef) -> Option<&'static [u8]> {
    if data.is_null() {
        return None;
    }
    let length = unsafe { corefoundation::api::CFDataGetLength(data) };
    let length = usize::try_from(length).ok()?;
    let bytes = unsafe { corefoundation::api::CFDataGetBytePtr(data) };
    if bytes.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(bytes, length) })
}

unsafe fn bind_reader(state: &mut ImageSourceState) -> Option<crate::raster::Format> {
    if let Some(reader) = state.reader {
        return Some(reader);
    }
    let bytes = unsafe { source_bytes(state.data) }?;
    let reader = crate::raster::identify_with_hint(bytes, state.hint, state.fail_on_hint_mismatch)?;
    state.reader = Some(reader);
    Some(reader)
}

/// A data source is final once its format has a reader; pixels may still be invalid.
pub unsafe extern "C" fn CGImageSourceGetStatus(source: CFTypeRef) -> i32 {
    const COMPLETE: i32 = 0;
    const INVALID_DATA: i32 = -4;
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: null or a live CF object supplied by the caller.
    if source.is_null() || !unsafe { corefoundation::base::is_kind_of(source, class) } {
        return INVALID_DATA;
    }
    let source = unsafe { &*(source as *const ImageSource) };
    let mut state = source
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match unsafe { bind_reader(&mut state) } {
        Some(_) if state.final_data => COMPLETE,
        Some(_) => -1,
        None => INVALID_DATA,
    }
}

unsafe fn update_image_source(source: CFTypeRef, data: CFTypeRef, final_data: bool) {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    if source.is_null()
        || !unsafe { corefoundation::base::is_kind_of(source, class) }
        || unsafe { corefoundation::api::CFDataGetBytePtr(data) }.is_null()
    {
        return;
    }
    let source = unsafe { &*(source as *const ImageSource) };
    let mut state = source
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !state.incremental || state.final_data {
        return;
    }
    let new_length = unsafe { corefoundation::api::CFDataGetLength(data) };
    let old_length = match state.data.is_null() {
        true => 0,
        false => unsafe { corefoundation::api::CFDataGetLength(state.data) },
    };
    if new_length < old_length {
        return;
    }
    let retained = unsafe { corefoundation::api::CFRetain(data) };
    let previous = std::mem::replace(&mut state.data, retained);
    if !previous.is_null() {
        unsafe { corefoundation::api::CFRelease(previous) };
    }
    state.final_data = final_data;
}

pub unsafe extern "C" fn CGImageSourceUpdateData(
    source: CFTypeRef,
    data: CFTypeRef,
    final_data: u8,
) {
    unsafe { update_image_source(source, data, final_data != 0) }
}

pub unsafe extern "C" fn CGImageSourceUpdateDataProvider(
    source: CFTypeRef,
    provider: CFTypeRef,
    final_data: u8,
) {
    let Some(bytes) = provider_bytes(provider) else {
        return;
    };
    let data = corefoundation::collections::new_data(bytes.to_vec());
    unsafe { update_image_source(source, data, final_data != 0) };
    unsafe { corefoundation::api::CFRelease(data) };
}

/// `CFArrayRef CGImageSourceCopyTypeIdentifiers(void)`: the formats
/// [`CGImageSourceCreateImageAtIndex`] can decode.
pub unsafe extern "C" fn CGImageSourceCopyTypeIdentifiers() -> CFTypeRef {
    let identifiers: Vec<CFTypeRef> = crate::raster::TYPE_IDENTIFIERS
        .iter()
        .map(|identifier| corefoundation::string::from_bytes(identifier.as_bytes(), false))
        .collect();
    let array = corefoundation::collections::new_array(
        &identifiers,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for identifier in identifiers {
        // SAFETY: each string was made above and is now held by the array.
        unsafe { corefoundation::api::CFRelease(identifier) };
    }
    array
}

/// `CFArrayRef CGImageDestinationCopyTypeIdentifiers(void)`: empty, because
/// there is no encoder here - see [`CGImageDestinationCreateWithData`].
pub unsafe extern "C" fn CGImageDestinationCopyTypeIdentifiers() -> CFTypeRef {
    corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    )
}

/// `CGImageDestinationRef CGImageDestinationCreateWithData(CFMutableDataRef,
/// CFStringRef type, size_t count, CFDictionaryRef options)`, and its
/// data-consumer spelling: null, the documented failure, for every type, as
/// [`CGImageDestinationCopyTypeIdentifiers`] lists none.
pub unsafe extern "C" fn CGImageDestinationCreateWithData(
    _data: CFTypeRef,
    _type: CFTypeRef,
    _count: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// Decodes the sole image in a source. The formats supported here are the same
/// ones NSImage accepts through the shared raster decoder.
pub unsafe extern "C" fn CGImageSourceCreateImageAtIndex(
    source: CFTypeRef,
    index: usize,
    _options: CFTypeRef,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGImageSource").expect("installed during bootstrap");
    // SAFETY: null or an object supplied by the guest.
    if index != 0 || source.is_null() || !unsafe { corefoundation::base::is_kind_of(source, class) }
    {
        return std::ptr::null();
    }
    let source = unsafe { &*(source as *const ImageSource) };
    let mut state = source
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(reader) = (unsafe { bind_reader(&mut state) }) else {
        return std::ptr::null();
    };
    let Some(encoded) = (unsafe { source_bytes(state.data) }) else {
        return std::ptr::null();
    };
    crate::raster::decode_as_profiled(encoded, reader).map_or(std::ptr::null(), image_from_decoded)
}

/// The bytes a data provider of this runtime's serves, or `None` for anything
/// else.
pub(crate) fn provider_bytes(provider: CFTypeRef) -> Option<&'static [u8]> {
    let class = objc::class::lookup(c"__CGDataProvider")?;
    // SAFETY: null or an object this runtime allocated; type-checked.
    if !unsafe { corefoundation::base::is_kind_of(provider, class) } {
        return None;
    }
    // SAFETY: a `__CGDataProvider`, whose body is `DataProvider` and whose
    // bytes live as long as it does - which the caller holds a reference for.
    unsafe {
        let provider = &*(provider as *const DataProvider);
        if provider.data.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(provider.data, provider.size))
    }
}

pub unsafe extern "C" fn CGDataProviderCreateWithData(
    info: *mut c_void,
    data: *const c_void,
    size: usize,
    release: ReleaseData,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGDataProvider").expect("installed during bootstrap");
    // SAFETY: `DataProvider` is the registered class layout.
    let provider = unsafe { corefoundation::base::allocate::<DataProvider>(class) };
    // SAFETY: a fresh allocation.
    unsafe {
        (*provider).info = info;
        (*provider).data = data.cast();
        (*provider).size = size;
        (*provider).release = release;
    }
    provider as CFTypeRef
}

/// A provider over the bytes of a CFData, which it retains until it goes.
pub unsafe extern "C" fn CGDataProviderCreateWithCFData(data: CFTypeRef) -> CFTypeRef {
    if data.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a CFData supplied by the guest.
    let Ok(size) = usize::try_from(unsafe { corefoundation::api::CFDataGetLength(data) }) else {
        return std::ptr::null();
    };
    // SAFETY: as above; the bytes live as long as the CFData, retained here.
    unsafe {
        let bytes = corefoundation::api::CFDataGetBytePtr(data);
        let data = corefoundation::api::CFRetain(data);
        CGDataProviderCreateWithData(
            data as *mut c_void,
            bytes.cast(),
            size,
            Some(release_cf_data),
        )
    }
}

/// The `release` of a provider over a CFData: the CFData is its `info`.
unsafe extern "C" fn release_cf_data(info: *mut c_void, _data: *const c_void, _size: usize) {
    // SAFETY: the CFData `CGDataProviderCreateWithCFData` retained.
    unsafe { corefoundation::api::CFRelease(info as CFTypeRef) };
}

pub unsafe extern "C" fn CGDataProviderRelease(provider: CFTypeRef) {
    if !provider.is_null() {
        unsafe { corefoundation::api::CFRelease(provider) };
    }
}

fn is_image(image: CFTypeRef) -> bool {
    let class = objc::class::lookup(c"__CGImage").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    !image.is_null() && unsafe { corefoundation::base::is_kind_of(image, class) }
}

fn image_of<'a>(image: CFTypeRef) -> Option<&'a Image> {
    // SAFETY: checked to be a `__CGImage`, whose body is `Image`.
    is_image(image).then(|| unsafe { &*(image as *const Image) })
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CGImageCreate(
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    space: CFTypeRef,
    bitmap_info: u32,
    provider: CFTypeRef,
    _decode: *const f64,
    _should_interpolate: u8,
    _intent: i32,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGDataProvider").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    if provider.is_null() || !unsafe { corefoundation::base::is_kind_of(provider, class) } {
        return std::ptr::null();
    }
    if width == 0 || height == 0 || bits_per_pixel == 0 {
        return std::ptr::null();
    }
    let class = objc::class::lookup(c"__CGImage").expect("installed during bootstrap");
    // SAFETY: `Image` is the registered class layout.
    let image = unsafe { corefoundation::base::allocate::<Image>(class) };
    // SAFETY: a fresh allocation; both retained objects are live.
    unsafe {
        *image = Image {
            isa: (*image).isa,
            width,
            height,
            bits_per_component,
            bits_per_pixel,
            bytes_per_row,
            bitmap_info,
            provider: corefoundation::api::CFRetain(provider),
            space: if space.is_null() {
                space
            } else {
                corefoundation::api::CFRetain(space)
            },
            is_mask: false,
            decode: [0.0, 1.0],
        };
    }
    image as CFTypeRef
}

/// A `CGImage` that owns `pixels`, laid out as the arguments say.
pub(crate) fn image_from_pixels(
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    bytes_per_row: usize,
    bitmap_info: u32,
) -> CFTypeRef {
    unsafe extern "C" fn release(info: *mut c_void, _data: *const c_void, _size: usize) {
        // SAFETY: the box `image_from_pixels` leaked into `info`.
        drop(unsafe { Box::from_raw(info as *mut Vec<u8>) });
    }
    let pixels = Box::new(pixels);
    let (data, size) = (pixels.as_ptr(), pixels.len());
    // SAFETY: the provider owns the box until its release callback frees it,
    // and the vector's buffer does not move while boxed.
    unsafe {
        let provider = CGDataProviderCreateWithData(
            Box::into_raw(pixels).cast(),
            data.cast(),
            size,
            Some(release),
        );
        let space = CGColorSpaceCreateDeviceRGB();
        let image = CGImageCreate(
            width,
            height,
            8,
            32,
            bytes_per_row,
            space,
            bitmap_info,
            provider,
            std::ptr::null(),
            0,
            0,
        );
        CGColorSpaceRelease(space);
        CGDataProviderRelease(provider);
        image
    }
}

/// A `CGImage` over a decoded bitmap, which it takes ownership of.
///
/// Straight alpha last in the color space's component order.
fn image_from_bitmap_with_space(bitmap: crate::raster::Bitmap, space: CFTypeRef) -> CFTypeRef {
    unsafe extern "C" fn release(info: *mut c_void, _data: *const c_void, _size: usize) {
        // SAFETY: the box `image_from_bitmap` leaked into `info`.
        drop(unsafe { Box::from_raw(info as *mut Vec<u8>) });
    }
    const ALPHA_LAST: u32 = 3;
    let (width, height) = (bitmap.width as usize, bitmap.height as usize);
    let (pixels, channels, alpha) = if space_model(space) == Some(0) {
        let rgba = bitmap.pixels.as_chunks::<4>().0;
        if rgba.iter().all(|pixel| pixel[3] == 255) {
            (rgba.iter().map(|pixel| pixel[0]).collect(), 1, 0)
        } else {
            (
                rgba.iter().flat_map(|pixel| [pixel[0], pixel[3]]).collect(),
                2,
                ALPHA_LAST,
            )
        }
    } else {
        (bitmap.pixels, 4, ALPHA_LAST)
    };
    let pixels = Box::new(pixels);
    let (data, size) = (pixels.as_ptr(), pixels.len());
    // SAFETY: the provider owns the box until its release callback frees it,
    // and the vector's buffer does not move while boxed.
    unsafe {
        let provider = CGDataProviderCreateWithData(
            Box::into_raw(pixels).cast(),
            data.cast(),
            size,
            Some(release),
        );
        let image = CGImageCreate(
            width,
            height,
            8,
            channels * 8,
            width * channels,
            space,
            alpha,
            provider,
            std::ptr::null(),
            0,
            0,
        );
        CGDataProviderRelease(provider);
        image
    }
}

pub(crate) fn image_from_bitmap(bitmap: crate::raster::Bitmap) -> CFTypeRef {
    unsafe {
        let space = CGColorSpaceCreateDeviceRGB();
        let image = image_from_bitmap_with_space(bitmap, space);
        CGColorSpaceRelease(space);
        image
    }
}

pub(crate) fn image_from_decoded(decoded: crate::raster::Decoded) -> CFTypeRef {
    unsafe {
        let space = decoded
            .icc_profile
            .as_deref()
            .filter(|profile| match crate::icc::model(profile) {
                Some(crate::icc::Model::Rgb) => true,
                Some(crate::icc::Model::Gray) => decoded
                    .bitmap
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[0] == pixel[1] && pixel[1] == pixel[2]),
                // The decoder outputs RGB samples. Other ICC models need color conversion.
                _ => false,
            })
            .map(create_with_icc_bytes)
            .filter(|space| !space.is_null())
            .unwrap_or_else(|| CGColorSpaceCreateDeviceRGB());
        let image = image_from_bitmap_with_space(decoded.bitmap, space);
        CGColorSpaceRelease(space);
        image
    }
}

pub(crate) fn image_icc_profile(image: CFTypeRef) -> Option<Vec<u8>> {
    profile_bytes(image_of(image)?.space).map(<[u8]>::to_vec)
}

/// The pixels stay shared with the original: only the color space differs,
/// and nothing here color-manages.
pub unsafe extern "C" fn CGImageCreateCopyWithColorSpace(
    image: CFTypeRef,
    space: CFTypeRef,
) -> CFTypeRef {
    let Some(original) = image_of(image) else {
        return std::ptr::null();
    };
    unsafe {
        CGImageCreate(
            original.width,
            original.height,
            original.bits_per_component,
            original.bits_per_pixel,
            original.bytes_per_row,
            space,
            original.bitmap_info,
            original.provider,
            std::ptr::null(),
            0,
            0,
        )
    }
}

pub unsafe extern "C" fn CGImageRetain(image: CFTypeRef) -> CFTypeRef {
    if image.is_null() {
        return image;
    }
    unsafe { corefoundation::api::CFRetain(image) }
}

pub unsafe extern "C" fn CGImageRelease(image: CFTypeRef) {
    if !image.is_null() {
        unsafe { corefoundation::api::CFRelease(image) };
    }
}

pub unsafe extern "C" fn CGImageGetWidth(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.width)
}

pub unsafe extern "C" fn CGImageGetHeight(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.height)
}

pub unsafe extern "C" fn CGImageGetBitsPerComponent(image: CFTypeRef) -> usize {
    image_of(image).map_or(0, |image| image.bits_per_component)
}

pub unsafe extern "C" fn CGImageGetAlphaInfo(image: CFTypeRef) -> u32 {
    image_of(image).map_or(0, |image| image.bitmap_info & ALPHA_INFO_MASK)
}

pub unsafe extern "C" fn CGImageGetColorSpace(image: CFTypeRef) -> CFTypeRef {
    image_of(image).map_or(std::ptr::null(), |image| image.space)
}

const ALPHA_INFO_MASK: u32 = 0x1f;
/// `kCGImageAlphaOnly`.
const ALPHA_ONLY: u32 = 7;
const BYTE_ORDER_MASK: u32 = 0x7000;
const BYTE_ORDER_32_LITTLE: u32 = 0x2000;

/// How much of each pixel an image lets through when it is used as a mask, top
/// row first: an image mask's inverted samples, an image's alpha, or an opaque
/// image's luminance.
pub(crate) fn image_coverage(image: CFTypeRef) -> Option<(usize, usize, Vec<u8>)> {
    let is_mask = image_of(image)?.is_mask;
    let [low, high] = image_of(image)?.decode;
    let has_alpha = matches!(
        image_of(image)?.bitmap_info & ALPHA_INFO_MASK,
        1..=4 | ALPHA_ONLY
    );
    let (width, height, bgra) = image_bgra(image)?;
    let coverage = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| match (is_mask, has_alpha) {
            (true, _) => {
                let decoded = low + f64::from(p[2]) / 255.0 * (high - low);
                ((1.0 - decoded).clamp(0.0, 1.0) * 255.0).round() as u8
            }
            (false, true) => p[3],
            (false, false) => {
                ((u32::from(p[2]) * 299 + u32::from(p[1]) * 587 + u32::from(p[0]) * 114) / 1000)
                    as u8
            }
        })
        .collect();
    Some((width, height, coverage))
}

/// Whether an image is an image mask, which paints the fill colour where its
/// samples allow rather than drawing pixels of its own.
pub(crate) fn is_image_mask(image: CFTypeRef) -> bool {
    image_of(image).is_some_and(|image| image.is_mask)
}

/// `CGImageRef CGImageMaskCreate(size_t width, size_t height, size_t bpc,
/// size_t bpp, size_t bytesPerRow, CGDataProviderRef, const CGFloat *decode,
/// bool shouldInterpolate)`
///
/// Eight-bit masks only; a one-bit mask is refused rather than read wrongly.
pub unsafe extern "C" fn CGImageMaskCreate(
    width: usize,
    height: usize,
    bits_per_component: usize,
    bits_per_pixel: usize,
    bytes_per_row: usize,
    provider: CFTypeRef,
    decode: *const f64,
    interpolate: u8,
) -> CFTypeRef {
    if bits_per_component != 8 || bits_per_pixel != 8 {
        return std::ptr::null();
    }
    // SAFETY: the caller's provider; a gray image of the same samples.
    let image = unsafe {
        let space = CGColorSpaceCreateDeviceGray();
        let image = CGImageCreate(
            width,
            height,
            8,
            8,
            bytes_per_row,
            space,
            0,
            provider,
            decode,
            interpolate,
            0,
        );
        CGColorSpaceRelease(space);
        image
    };
    if !image.is_null() {
        // SAFETY: an `Image` this call just made; `decode` is one pair for the
        // one component.
        unsafe {
            (*(image as *mut Image)).is_mask = true;
            if !decode.is_null() {
                (*(image as *mut Image)).decode = [*decode, *decode.add(1)];
            }
        }
    }
    image
}

/// `CGImageRef CGImageCreateWithImageInRect(CGImageRef, CGRect)`: the pixels
/// under the rectangle, which is in pixels from the top left and is cut to
/// the image.
pub unsafe extern "C" fn CGImageCreateWithImageInRect(
    image: CFTypeRef,
    rect: foundation::geometry::NSRect,
) -> CFTypeRef {
    let Some((width, height, bgra)) = image_bgra(image) else {
        return std::ptr::null();
    };
    let left = rect.origin.x.floor().max(0.0) as usize;
    let top = rect.origin.y.floor().max(0.0) as usize;
    let right = ((rect.origin.x + rect.size.width).ceil().max(0.0) as usize).min(width);
    let bottom = ((rect.origin.y + rect.size.height).ceil().max(0.0) as usize).min(height);
    if left >= right || top >= bottom {
        return std::ptr::null();
    }
    let (w, h) = (right - left, bottom - top);
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in top..bottom {
        pixels.extend_from_slice(&bgra[(row * width + left) * 4..(row * width + right) * 4]);
    }
    let mask = image_of(image).filter(|i| i.is_mask).map(|i| i.decode);
    let image = image_from_pixels(pixels, w, h, w * 4, PREMULTIPLIED_BGRA);
    if let Some(decode) = mask
        && !image.is_null()
    {
        // SAFETY: a fresh image of this module's.
        unsafe {
            (*(image as *mut Image)).is_mask = true;
            (*(image as *mut Image)).decode = decode;
        }
    }
    image
}

/// `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`, the layout
/// [`image_bgra`] answers in.
pub(crate) const PREMULTIPLIED_BGRA: u32 = 2 | BYTE_ORDER_32_LITTLE;

/// `CGImageRef CGImageCreateWithPNGDataProvider(CGDataProviderRef, const
/// CGFloat *decode, bool, CGColorRenderingIntent)`
pub unsafe extern "C" fn CGImageCreateWithPNGDataProvider(
    provider: CFTypeRef,
    _decode: *const f64,
    _interpolate: u8,
    _intent: i32,
) -> CFTypeRef {
    provider_bytes(provider)
        .and_then(crate::raster::decode_profiled)
        .map_or(std::ptr::null(), image_from_decoded)
}

/// A `CGImage`'s pixels as premultiplied B, G, R, A rows, top row first -
/// the layout [`crate::backing`] composites in.
///
/// `None` for pixel layouts outside the supported eight-bit RGB and gray forms.
pub(crate) fn image_bgra(image: CFTypeRef) -> Option<(usize, usize, Vec<u8>)> {
    let image = image_of(image)?;
    // SAFETY: a `__CGImage` holds a retained `__CGDataProvider`.
    let provider = unsafe { &*(image.provider as *const DataProvider) };
    if image.bits_per_component != 8 || provider.data.is_null() {
        return None;
    }
    let channels = match image.bits_per_pixel {
        32 => 4,
        24 => 3,
        16 if space_model(image.space) == Some(0) => 2,
        8 => 1,
        _ => return None,
    };
    let stride = image.bytes_per_row.max(image.width * channels);
    let needed = stride
        .checked_mul(image.height - 1)?
        .checked_add(image.width * channels)?;
    if provider.size < needed {
        return None;
    }
    // SAFETY: the provider was created over `size` readable bytes, which the
    // check above shows cover every row.
    let bytes = unsafe { std::slice::from_raw_parts(provider.data, needed) };
    let alpha = image.bitmap_info & ALPHA_INFO_MASK;
    let little = image.bitmap_info & BYTE_ORDER_MASK == BYTE_ORDER_32_LITTLE;
    // `First` alphas (and `NoneSkipFirst`) lead the component order; the
    // component order is reversed in memory for a little-endian 32-bit image.
    let alpha_first = matches!(alpha, 2 | 4 | 6);
    let has_alpha = matches!(alpha, 1..=4);
    let premultiplied = matches!(alpha, 1 | 2);
    let mut out = vec![0u8; image.width * image.height * 4];
    for row in 0..image.height {
        let from = &bytes[row * stride..row * stride + image.width * channels];
        let to = &mut out[row * image.width * 4..(row + 1) * image.width * 4];
        for (source, target) in from
            .chunks_exact(channels)
            .zip(to.as_chunks_mut::<4>().0.iter_mut())
        {
            let mut ordered = [0u8; 4];
            ordered[..channels].copy_from_slice(source);
            if little && channels == 4 {
                ordered.reverse();
            }
            let (a, r, g, b) = match (channels, alpha_first) {
                (4, true) => (ordered[0], ordered[1], ordered[2], ordered[3]),
                (4, false) => (ordered[3], ordered[0], ordered[1], ordered[2]),
                (2, true) => (ordered[0], ordered[1], ordered[1], ordered[1]),
                (2, false) => (ordered[1], ordered[0], ordered[0], ordered[0]),
                // `kCGImageAlphaOnly`: coverage and no colour.
                (1, _) if alpha == ALPHA_ONLY => (ordered[0], 0, 0, 0),
                // Gray, or an image mask read as one.
                (1, _) => (255, ordered[0], ordered[0], ordered[0]),
                _ => (255, ordered[0], ordered[1], ordered[2]),
            };
            let a = if has_alpha || (channels == 1 && alpha == ALPHA_ONLY) {
                a
            } else {
                255
            };
            let scale = |c: u8| match premultiplied || a == 255 {
                true => c.min(a),
                false => ((u16::from(c) * u16::from(a) + 127) / 255) as u8,
            };
            target.copy_from_slice(&[scale(b), scale(g), scale(r), a]);
        }
    }
    Some((image.width, image.height, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_source_status_binds_a_reader_without_decoding_pixels() {
        crate::bootstrap();
        unsafe {
            assert_eq!(CGImageSourceGetStatus(std::ptr::null()), -4);
            for (bytes, expected) in [
                (&b""[..], -4),
                (&b"not an image"[..], -4),
                (&b"icns"[..], -4),
                (&b"icns\0"[..], 0),
                (&b"\x89PNG\r\n\x1a\n"[..], -4),
                (&b"\x89PNG\r\n\x1a\n\0\0"[..], 0),
            ] {
                let data = corefoundation::api::CFDataCreate(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                );
                assert_eq!(CGImageSourceGetStatus(data), -4);
                let before = corefoundation::api::CFGetRetainCount(data);
                let source = CGImageSourceCreateWithData(data, std::ptr::null());
                assert!(!source.is_null());
                assert_eq!(corefoundation::api::CFGetRetainCount(data), before + 1);
                assert_eq!(CGImageSourceGetStatus(source), expected);
                assert_eq!(CGImageSourceGetStatus(source), expected);
                assert!(CGImageSourceCreateImageAtIndex(source, 0, std::ptr::null()).is_null());
                corefoundation::api::CFRelease(source);
                assert_eq!(corefoundation::api::CFGetRetainCount(data), before);
                corefoundation::api::CFRelease(data);
            }
        }
    }

    #[test]
    fn image_source_status_keeps_input_alive_and_can_bind_concurrently() {
        crate::bootstrap();
        let bytes = b"\x89PNG\r\n\x1a\n\0\0";
        let source = unsafe {
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as isize,
            );
            let source = CGImageSourceCreateWithData(data, std::ptr::null());
            corefoundation::api::CFRelease(data);
            source as usize
        };
        let workers: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        assert_eq!(unsafe { CGImageSourceGetStatus(source as CFTypeRef) }, 0);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        unsafe { corefoundation::api::CFRelease(source as CFTypeRef) };
    }

    fn image_source_options(hint: &str, fail_on_mismatch: bool) -> CFTypeRef {
        let hint_key =
            foundation::notification::name_object("kCGImageSourceTypeIdentifierHint") as CFTypeRef;
        let fail_key =
            foundation::notification::name_object("kCGImageSourceFailForDataNotMatchingHint")
                as CFTypeRef;
        let hint = foundation::string::from_str(hint) as CFTypeRef;
        let policy = corefoundation::callbacks::Policy::from_type_callbacks();
        let dictionary = corefoundation::collections::new_dictionary(
            &[
                (hint_key, hint),
                (
                    fail_key,
                    corefoundation::collections::boolean(fail_on_mismatch),
                ),
            ],
            policy,
            policy,
            false,
        );
        objc::arc::release(hint as objc::object::Id);
        dictionary
    }

    #[test]
    fn incremental_source_tracks_reader_finality_monotonic_data_and_lifetime() {
        crate::bootstrap();
        unsafe {
            let source = CGImageSourceCreateIncremental(std::ptr::null());
            assert!(!source.is_null());
            assert_eq!(CGImageSourceGetStatus(source), -4);

            let signature = b"\x89PNG\r\n\x1a\n";
            let short = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                signature.as_ptr(),
                signature.len() as isize,
            );
            CGImageSourceUpdateData(source, short, 0);
            corefoundation::api::CFRelease(short);
            assert_eq!(CGImageSourceGetStatus(source), -4);

            let header = b"\x89PNG\r\n\x1a\n\0\0";
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                header.as_ptr(),
                header.len() as isize,
            );
            CGImageSourceUpdateData(source, data, 0);
            corefoundation::api::CFRelease(data);
            assert_eq!(CGImageSourceGetStatus(source), -1);

            let shorter = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                signature.as_ptr(),
                signature.len() as isize,
            );
            CGImageSourceUpdateData(source, shorter, 1);
            corefoundation::api::CFRelease(shorter);
            assert_eq!(CGImageSourceGetStatus(source), -1);

            let extended_header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
            let data = corefoundation::collections::new_data(extended_header.to_vec());
            CGImageSourceUpdateData(source, data, 1);
            corefoundation::api::CFRelease(data);
            assert_eq!(CGImageSourceGetStatus(source), 0);

            let invalid = b"not an image after final";
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                invalid.as_ptr(),
                invalid.len() as isize,
            );
            CGImageSourceUpdateData(source, data, 1);
            corefoundation::api::CFRelease(data);
            assert_eq!(CGImageSourceGetStatus(source), 0);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn decoded_gray_images_pack_gray_components_and_keep_the_profile() {
        crate::bootstrap();
        let mut profile = vec![0; 132];
        profile[..4].copy_from_slice(&132u32.to_be_bytes());
        profile[16..24].copy_from_slice(b"GRAYXYZ ");
        profile[36..40].copy_from_slice(b"acsp");
        for (alpha, bytes_per_pixel, expected, drawn_value) in
            [(255, 1, vec![128], 128), (64, 2, vec![128, 64], 32)]
        {
            let image = image_from_decoded(crate::raster::Decoded {
                bitmap: crate::raster::Bitmap {
                    width: 1,
                    height: 1,
                    pixels: vec![128, 128, 128, alpha],
                },
                icc_profile: Some(profile.clone()),
            });
            let object = image_of(image).unwrap();
            assert_eq!(space_components(object.space), Some(1));
            assert_eq!(object.bits_per_pixel, bytes_per_pixel * 8);
            assert_eq!(object.bytes_per_row, bytes_per_pixel);
            assert_eq!(provider_bytes(object.provider).unwrap(), expected);
            assert_eq!(image_icc_profile(image), Some(profile.clone()));
            assert_eq!(
                image_bgra(image).unwrap().2,
                [drawn_value, drawn_value, drawn_value, alpha]
            );
            unsafe { CGImageRelease(image) };
        }
    }

    #[test]
    fn type_identifier_hints_prioritize_or_restrict_reader_binding() {
        crate::bootstrap();
        let png = b"\x89PNG\r\n\x1a\n\0\0";
        unsafe {
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                png.as_ptr(),
                png.len() as isize,
            );
            for (hint, fail, expected) in [
                ("public.png", true, 0),
                ("com.microsoft.bmp", false, 0),
                ("com.microsoft.bmp", true, -4),
                ("public.unknown-image", true, 0),
            ] {
                let options = image_source_options(hint, fail);
                let source = CGImageSourceCreateWithData(data, options);
                assert_eq!(CGImageSourceGetStatus(source), expected, "{hint}/{fail}");
                corefoundation::api::CFRelease(source);
                corefoundation::api::CFRelease(options);
            }
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn incremental_provider_update_copies_data_and_decodes_after_provider_release() {
        crate::bootstrap();
        let mut bmp = [0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[54..58].copy_from_slice(&[0, 0, 255, 0]);
        unsafe {
            let source = CGImageSourceCreateIncremental(std::ptr::null());
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                bmp.as_ptr().cast(),
                bmp.len(),
                None,
            );
            CGImageSourceUpdateDataProvider(source, provider, 1);
            CGDataProviderRelease(provider);
            assert_eq!(CGImageSourceGetStatus(source), 0);
            let image = CGImageSourceCreateImageAtIndex(source, 0, std::ptr::null());
            assert_eq!((CGImageGetWidth(image), CGImageGetHeight(image)), (1, 1));
            CGImageRelease(image);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn unprofiled_device_spaces_have_no_embedded_icc_data() {
        crate::bootstrap();
        unsafe {
            let space = CGColorSpaceCreateDeviceRGB();
            let before = corefoundation::api::CFGetRetainCount(space);
            assert!(CGColorSpaceCopyICCData(space).is_null());
            assert!(CGColorSpaceCopyICCProfile(space).is_null());
            assert_eq!(corefoundation::api::CFGetRetainCount(space), before);
            assert_eq!(CGColorSpaceGetNumberOfComponents(space), 3);
            CGColorSpaceRelease(space);
            assert!(CGColorSpaceCopyICCData(std::ptr::null()).is_null());
            assert!(CGColorSpaceCopyICCProfile(std::ptr::null()).is_null());
        }
    }

    #[test]
    fn image_source_decodes_its_first_image() {
        crate::bootstrap();
        // A one-pixel, 24-bit BMP. Its stored BGR pixel is red and the row is
        // padded to four bytes.
        let mut bmp = [0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[54..58].copy_from_slice(&[0, 0, 255, 0]);
        // SAFETY: every object remains live until its matching release.
        unsafe {
            let data = corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bmp.as_ptr(),
                bmp.len() as isize,
            );
            let source = CGImageSourceCreateWithData(data, std::ptr::null());
            corefoundation::api::CFRelease(data);
            assert!(!source.is_null());
            assert!(CGImageSourceCreateImageAtIndex(source, 1, std::ptr::null()).is_null());
            let image = CGImageSourceCreateImageAtIndex(source, 0, std::ptr::null());
            assert_eq!((CGImageGetWidth(image), CGImageGetHeight(image)), (1, 1));
            assert!(!CGImageGetColorSpace(image).is_null());
            CGImageRelease(image);
            corefoundation::api::CFRelease(source);
        }
    }

    #[test]
    fn a_provider_over_cfdata_serves_its_bytes_and_holds_them_until_it_goes() {
        crate::bootstrap();
        let bytes = [1u8, 2, 3, 4];
        // SAFETY: every object remains live until its matching release.
        unsafe {
            assert!(CGDataProviderCreateWithCFData(std::ptr::null()).is_null());
            let data = corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), 4);
            let before = corefoundation::api::CFGetRetainCount(data);
            let provider = CGDataProviderCreateWithCFData(data);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before + 1);
            assert_eq!(provider_bytes(provider), Some(&bytes[..]));
            CGDataProviderRelease(provider);
            assert_eq!(corefoundation::api::CFGetRetainCount(data), before);
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn image_over_little_endian_premultiplied_first_reads_as_bgra() {
        crate::bootstrap();
        static RELEASED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "C" fn release(_info: *mut c_void, _data: *const c_void, size: usize) {
            RELEASED.store(size, std::sync::atomic::Ordering::SeqCst);
        }
        // 0xAARRGGBB in host (little) order: two pixels, opaque red and
        // half-transparent green.
        let pixels: [u32; 2] = [0xffff_0000, 0x8000_8000];
        // SAFETY: the provider is released before `pixels` goes out of scope.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_ptr().cast(),
                8,
                Some(release),
            );
            let image = CGImageCreate(
                2,
                1,
                8,
                32,
                8,
                std::ptr::null(),
                0x2002,
                provider,
                std::ptr::null(),
                0,
                0,
            );
            CGDataProviderRelease(provider);
            assert_eq!(CGImageGetWidth(image), 2);
            let copy = CGImageCreateCopyWithColorSpace(image, std::ptr::null());
            CGImageRelease(image);
            let (width, height, bgra) = image_bgra(copy).expect("decodable");
            assert_eq!((width, height), (2, 1));
            assert_eq!(bgra, [0, 0, 0xff, 0xff, 0, 0x80, 0, 0x80]);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 0);
            CGImageRelease(copy);
            assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 8);
        }
    }
}
