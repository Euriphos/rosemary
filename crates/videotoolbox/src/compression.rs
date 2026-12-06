#![allow(non_snake_case)]

use crate::constants::{
    kVTCouldNotFindVideoDecoderErr, kVTCouldNotFindVideoEncoderErr, kVTParameterErr,
    kVTVideoDecoderMalfunctionErr,
};
use crate::types::{
    OSStatus, VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionSessionRef, VTSessionRef,
};
use corefoundation::{api::CFAllocatorRef, collections::CFDictionaryRef};
use coremedia::format_description::CMVideoFormatDescriptionRef;
use coremedia::sample_buffer::CMSampleBufferRef;
use std::ffi::c_void;

#[cfg(target_os = "macos")]
mod host;

pub(crate) const KEYS: &[(&str, &str)] = &[
    (
        "_kVTCompressionPropertyKey_AllowFrameReordering",
        "AllowFrameReordering",
    ),
    (
        "_kVTCompressionPropertyKey_AverageBitRate",
        "AverageBitRate",
    ),
    (
        "_kVTCompressionPropertyKey_MaxKeyFrameInterval",
        "MaxKeyFrameInterval",
    ),
    ("_kVTCompressionPropertyKey_RealTime", "RealTime"),
    (
        "_kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder",
        "UsingHardwareAcceleratedVideoEncoder",
    ),
    ("_kVTDecompressionPropertyKey_RealTime", "RealTime"),
    (
        "_kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder",
        "UsingHardwareAcceleratedVideoDecoder",
    ),
    (
        "_kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder",
        "EnableHardwareAcceleratedVideoDecoder",
    ),
    (
        "_kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder",
        "RequireHardwareAcceleratedVideoDecoder",
    ),
    (
        "_kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder",
        "RequireHardwareAcceleratedVideoEncoder",
    ),
    ("_kVTVideoEncoderList_CodecType", "CodecType"),
];

type CompressionOutput =
    unsafe extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef);

/// The builtin framework has no compression backend. Apple can supply an
/// encoder on macOS only when the inputs belong to the host object graph.
///
/// # Safety
/// Object arguments are null or valid CF objects. `session_out` is either
/// null or points to a writable result slot.
#[allow(unused_variables)] // Host inputs have no reader on non-macOS builds.
pub unsafe extern "C" fn VTCompressionSessionCreate(
    allocator: CFAllocatorRef,
    width: i32,
    height: i32,
    codec: u32,
    encoder_specification: CFDictionaryRef,
    image_buffer_attributes: CFDictionaryRef,
    compressed_data_allocator: CFAllocatorRef,
    callback: Option<CompressionOutput>,
    refcon: *mut c_void,
    session_out: *mut VTSessionRef,
) -> OSStatus {
    if session_out.is_null() || width <= 0 || height <= 0 {
        return kVTParameterErr;
    }
    // SAFETY: checked for null, otherwise writable by the caller's contract.
    unsafe { session_out.write(std::ptr::null_mut()) };
    #[cfg(target_os = "macos")]
    if let Some(create) = unsafe {
        host::encoder_for([
            allocator,
            encoder_specification,
            image_buffer_attributes,
            compressed_data_allocator,
        ])
    } {
        // SAFETY: each CF argument is now known to be null or a host object;
        // the import bridge has already translated the guest callback, if any.
        return unsafe {
            create(
                allocator,
                width,
                height,
                codec,
                encoder_specification,
                image_buffer_attributes,
                compressed_data_allocator,
                callback,
                refcon,
                session_out,
            )
        };
    }
    kVTCouldNotFindVideoEncoderErr
}

#[repr(C)]
pub struct VTDecompressionOutputCallbackRecord {
    pub decompression_output_callback: Option<unsafe extern "C" fn()>,
    pub decompression_output_ref_con: *mut std::ffi::c_void,
}

pub unsafe extern "C" fn VTDecompressionSessionCreate(
    _allocator: CFAllocatorRef,
    _videoFormatDescription: CMVideoFormatDescriptionRef,
    _videoDecoderSpecification: CFDictionaryRef,
    _destinationImageBufferAttributes: CFDictionaryRef,
    _outputCallback: *const VTDecompressionOutputCallbackRecord,
    _decompressionSessionOut: *mut VTDecompressionSessionRef,
) -> OSStatus {
    kVTCouldNotFindVideoDecoderErr
}

pub unsafe extern "C" fn VTDecompressionSessionDecodeFrame(
    _session: VTDecompressionSessionRef,
    _sampleBuffer: CMSampleBufferRef,
    _decodeFlags: VTDecodeFrameFlags,
    _sourceFrameRefCon: *mut std::ffi::c_void,
    _infoFlagsOut: *mut VTDecodeInfoFlags,
) -> OSStatus {
    kVTVideoDecoderMalfunctionErr
}

pub unsafe extern "C" fn VTDecompressionSessionInvalidate(_session: VTDecompressionSessionRef) {}

pub unsafe extern "C" fn VTDecompressionSessionWaitForAsynchronousFrames(
    _session: VTDecompressionSessionRef,
) -> OSStatus {
    kVTVideoDecoderMalfunctionErr
}

pub unsafe extern "C" fn VTDecompressionSessionCanAcceptFormatDescription(
    _session: VTDecompressionSessionRef,
    _newFormatDescription: CMVideoFormatDescriptionRef,
) -> bool {
    false
}

exports::exports! {
    functions {
        "VTCompressionSessionCreate" => VTCompressionSessionCreate,
        "VTDecompressionSessionCreate" => VTDecompressionSessionCreate,
        "VTDecompressionSessionDecodeFrame" => VTDecompressionSessionDecodeFrame,
        "VTDecompressionSessionInvalidate" => VTDecompressionSessionInvalidate,
        "VTDecompressionSessionWaitForAsynchronousFrames" => VTDecompressionSessionWaitForAsynchronousFrames,
        "VTDecompressionSessionCanAcceptFormatDescription" => VTDecompressionSessionCanAcceptFormatDescription,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corefoundation::base::CFTypeRef;
    use std::ptr::{null, null_mut};

    #[test]
    fn hardware_encoder_probe_binds_the_key_and_refuses_an_unavailable_session() {
        let name = "_kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder";
        let data = crate::data_symbols();
        let cell =
            |rows: &[(String, u64)]| rows.iter().find(|(symbol, _)| symbol == name).unwrap().1;
        let require_cell = cell(&data);
        assert_eq!(require_cell, cell(&crate::data_symbols()));
        // SAFETY: this is the data table's permanent pointer-typed CFString cell.
        let require = unsafe { *(require_cell as *const CFTypeRef) };
        assert_eq!(
            unsafe { corefoundation::string::as_string(require) }
                .unwrap()
                .utf8(),
            b"RequireHardwareAcceleratedVideoEncoder"
        );
        let policy = corefoundation::callbacks::Policy::from_type_callbacks();
        let spec = corefoundation::collections::new_dictionary(
            &[(require, corefoundation::collections::boolean(true))],
            policy,
            policy,
            false,
        );
        let mut callback_count = 0u32;
        unsafe extern "C" fn callback(
            refcon: *mut c_void,
            _: *mut c_void,
            _: OSStatus,
            _: u32,
            _: CMSampleBufferRef,
        ) {
            unsafe { *refcon.cast::<u32>() += 1 };
        }
        let sentinel = std::ptr::dangling_mut::<c_void>();
        let mut session = sentinel;
        // SAFETY: all non-null arguments are live owned test values, including the result slot.
        let result = unsafe {
            VTCompressionSessionCreate(
                null(),
                640,
                480,
                u32::from_be_bytes(*b"avc1"),
                spec,
                null(),
                null(),
                Some(callback),
                (&raw mut callback_count).cast(),
                &mut session,
            )
        };
        assert_eq!(result, kVTCouldNotFindVideoEncoderErr);
        assert!(session.is_null());
        assert_eq!(callback_count, 0);
        for (width, height) in [(0, 480), (640, -1)] {
            session = sentinel;
            let status = unsafe {
                VTCompressionSessionCreate(
                    null(),
                    width,
                    height,
                    u32::from_be_bytes(*b"avc1"),
                    spec,
                    null(),
                    null(),
                    Some(callback),
                    (&raw mut callback_count).cast(),
                    &mut session,
                )
            };
            assert_eq!(status, kVTParameterErr);
            assert_eq!(session, sentinel);
            assert_eq!(callback_count, 0);
        }
        unsafe { corefoundation::api::CFRelease(spec) };
        assert_eq!(
            unsafe {
                VTCompressionSessionCreate(
                    null(),
                    640,
                    480,
                    u32::from_be_bytes(*b"avc1"),
                    null(),
                    null(),
                    null(),
                    None,
                    null_mut(),
                    null_mut(),
                )
            },
            kVTParameterErr,
        );
    }
}
