#![allow(clippy::missing_safety_doc)]

mod block_buffer;
pub mod format_description;
mod h264;
pub mod sample_buffer;
mod time;

pub use time::{CMTime, CMTimeGetSeconds, CMTimeMake};

/// The extension keys and values, as the constant strings a guest imports.
pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::bootstrap();
    let mut values = corefoundation::base::string_globals(format_description::KEYS);
    values.extend(corefoundation::base::string_globals(&[
        ("_kCMSampleAttachmentKey_NotSync", "NotSync"),
        ("_kCMSampleAttachmentKey_PartialSync", "PartialSync"),
        ("_kCMSampleAttachmentKey_DependsOnOthers", "DependsOnOthers"),
        (
            "_kCMSampleAttachmentKey_IsDependedOnByOthers",
            "IsDependedOnByOthers",
        ),
        (
            "_kCMSampleAttachmentKey_DisplayImmediately",
            "DisplayImmediately",
        ),
    ]));
    values.extend(aperture_keys().iter().cloned());
    values
}

/// These legacy exports have their own cells and constant CFStrings even
/// when the SDK aliases their names to the equal CoreVideo strings.
fn aperture_keys() -> &'static [(String, u64)] {
    static KEYS: std::sync::OnceLock<Vec<(String, u64)>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        [
            (
                "_kCMFormatDescriptionExtension_CleanAperture",
                "CVCleanAperture",
            ),
            ("_kCMFormatDescriptionKey_CleanApertureWidth", "Width"),
            ("_kCMFormatDescriptionKey_CleanApertureHeight", "Height"),
            (
                "_kCMFormatDescriptionKey_CleanApertureHorizontalOffset",
                "HorizontalOffset",
            ),
            (
                "_kCMFormatDescriptionKey_CleanApertureVerticalOffset",
                "VerticalOffset",
            ),
            (
                "_kCMFormatDescriptionKey_CleanApertureWidthRational",
                "WidthAsRational",
            ),
            (
                "_kCMFormatDescriptionKey_CleanApertureHeightRational",
                "HeightAsRational",
            ),
            (
                "_kCMFormatDescriptionKey_CleanApertureHorizontalOffsetRational",
                "HorizontalOffsetAsRational",
            ),
            (
                "_kCMFormatDescriptionKey_CleanApertureVerticalOffsetRational",
                "VerticalOffsetAsRational",
            ),
        ]
        .into_iter()
        .map(|(symbol, text)| {
            let object = corefoundation::string::immortal(text) as u64;
            (
                symbol.to_string(),
                corefoundation::base::global_cell(symbol, object),
            )
        })
        .collect()
    })
}

exports::exports! {
    groups {
        format_description,
        block_buffer,
        sample_buffer,
        time,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn legacy_aperture_globals_are_stable_cells_with_the_apple_key_strings() {
        use corefoundation::base::CFTypeRef;
        let published = super::data_symbols();
        for (export, text) in [
            ("Extension_CleanAperture", "CVCleanAperture"),
            ("Key_CleanApertureWidthRational", "WidthAsRational"),
            ("Key_CleanApertureHeightRational", "HeightAsRational"),
            (
                "Key_CleanApertureHorizontalOffsetRational",
                "HorizontalOffsetAsRational",
            ),
            (
                "Key_CleanApertureVerticalOffsetRational",
                "VerticalOffsetAsRational",
            ),
        ] {
            let name = format!("_kCMFormatDescription{export}");
            let cell =
                |rows: &[(String, u64)]| rows.iter().find(|(symbol, _)| *symbol == name).unwrap().1;
            let address = cell(&published);
            assert_eq!(address, cell(&super::data_symbols()));
            // SAFETY: this is a published pointer-typed CFString cell.
            let object = unsafe { *(address as *const CFTypeRef) };
            assert_eq!(
                unsafe { corefoundation::string::as_string(object) }
                    .unwrap()
                    .utf8(),
                text.as_bytes()
            );
            let peer = corefoundation::base::interned_name(text) as CFTypeRef;
            assert_ne!(object, peer);
            assert_ne!(unsafe { corefoundation::api::CFEqual(object, peer) }, 0);
        }
    }
}
