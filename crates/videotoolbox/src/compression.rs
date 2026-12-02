#![allow(non_snake_case)]

use crate::constants::{
    kVTCouldNotFindVideoDecoderErr, kVTCouldNotFindVideoEncoderErr, kVTVideoDecoderMalfunctionErr,
};
use crate::types::{
    OSStatus, VTCompressionSessionRef, VTDecodeFrameFlags, VTDecodeInfoFlags,
    VTDecompressionSessionRef,
};
use corefoundation::{api::CFAllocatorRef, collections::CFDictionaryRef};
use coremedia::format_description::CMVideoFormatDescriptionRef;
use coremedia::sample_buffer::CMSampleBufferRef;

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

pub unsafe extern "C" fn VTCompressionSessionCreate(
    _allocator: CFAllocatorRef,
    _width: i32,
    _height: i32,
    _codec_type: u32,
    _encoder_specification: CFDictionaryRef,
    _source_image_buffer_attributes: CFDictionaryRef,
    _compressed_data_allocator: CFAllocatorRef,
    _output_callback: Option<unsafe extern "C" fn()>,
    _output_callback_refcon: *mut std::ffi::c_void,
    _compression_session_out: *mut VTCompressionSessionRef,
) -> OSStatus {
    kVTCouldNotFindVideoEncoderErr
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

    #[test]
    fn unavailable_encoder_is_refused_instead_of_approximated() {
        let mut session = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                VTCompressionSessionCreate(
                    std::ptr::null(),
                    1920,
                    1080,
                    u32::from_be_bytes(*b"avc1"),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    None,
                    std::ptr::null_mut(),
                    &mut session,
                )
            },
            kVTCouldNotFindVideoEncoderErr
        );
        assert!(session.is_null());
    }
}
