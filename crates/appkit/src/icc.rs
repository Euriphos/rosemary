//! ICC profile validation and the bundled standard RGB profiles.

use md5::{Digest, Md5};

pub(crate) const SRGB: &[u8] = include_bytes!("../resources/sRGB.icc");
pub(crate) const DISPLAY_P3: &[u8] = include_bytes!("../resources/DisplayP3.icc");

const HEADER_SIZE: usize = 128;
const TAG_COUNT_SIZE: usize = 4;
const TAG_RECORD_SIZE: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Model {
    Gray,
    Rgb,
    Cmyk,
    Lab,
    Xyz,
    DeviceN(usize),
}

impl Model {
    pub(crate) fn components(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb | Self::Lab | Self::Xyz => 3,
            Self::Cmyk => 4,
            Self::DeviceN(count) => count,
        }
    }

    pub(crate) fn color_space_model(self) -> isize {
        match self {
            Self::Gray => 0,
            Self::Rgb => 1,
            Self::Cmyk => 2,
            Self::Lab => 3,
            Self::DeviceN(_) => 4,
            Self::Xyz => -1,
        }
    }

    pub(crate) fn cg_model(self) -> i32 {
        match self {
            Self::Xyz => 7,
            _ => self.color_space_model() as i32,
        }
    }
}

fn be32(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

/// Validate an ICC profile and return the model named by its header.
pub(crate) fn model(profile: &[u8]) -> Option<Model> {
    let declared = be32(profile, 0)?;
    let table_end = HEADER_SIZE.checked_add(TAG_COUNT_SIZE)?;
    if declared < table_end || declared > profile.len() || profile.get(36..40)? != b"acsp" {
        return None;
    }
    if !matches!(profile.get(20..24)?, b"XYZ " | b"Lab ") {
        return None;
    }
    let tags = be32(profile, HEADER_SIZE)?;
    let records_end = table_end.checked_add(tags.checked_mul(TAG_RECORD_SIZE)?)?;
    if records_end > declared {
        return None;
    }
    for record in profile[table_end..records_end]
        .as_chunks::<TAG_RECORD_SIZE>()
        .0
    {
        let offset = u32::from_be_bytes(record[4..8].try_into().ok()?) as usize;
        let length = u32::from_be_bytes(record[8..12].try_into().ok()?) as usize;
        if offset < HEADER_SIZE || offset.checked_add(length)? > declared {
            return None;
        }
    }
    match profile.get(16..20)? {
        b"GRAY" => Some(Model::Gray),
        b"RGB " => Some(Model::Rgb),
        b"CMYK" => Some(Model::Cmyk),
        b"Lab " => Some(Model::Lab),
        b"XYZ " => Some(Model::Xyz),
        [digit @ b'2'..=b'9', b'C', b'L', b'R'] => Some(Model::DeviceN(usize::from(*digit - b'0'))),
        [digit @ b'A'..=b'F', b'C', b'L', b'R'] => {
            Some(Model::DeviceN(usize::from(*digit - b'A' + 10)))
        }
        _ => None,
    }
}

pub(crate) fn digest(profile: &[u8]) -> [u8; 16] {
    Md5::digest(profile).into()
}

/// The shared space Apple substitutes for an exact generic ColorSync profile.
fn generic_model_for_digest(digest: [u8; 16]) -> Option<Model> {
    const GENERIC_GRAY: [u8; 16] = [
        0x4a, 0x1f, 0x19, 0xd4, 0x0f, 0x5d, 0xfc, 0xf0, 0x18, 0x0f, 0x59, 0xb6, 0xb9, 0xf6, 0xc7,
        0x46,
    ];
    const GENERIC_RGB: [u8; 16] = [
        0x92, 0x77, 0xfd, 0xbc, 0x2a, 0x56, 0x64, 0xe6, 0x87, 0xca, 0x50, 0x45, 0xee, 0xaf, 0x9a,
        0x1f,
    ];
    const GENERIC_CMYK: [u8; 16] = [
        0x64, 0xf4, 0xb9, 0xc4, 0x2f, 0x7a, 0x0a, 0xe4, 0x0f, 0x05, 0x29, 0x4f, 0xe2, 0x50, 0x2a,
        0xc6,
    ];
    match digest {
        GENERIC_GRAY => Some(Model::Gray),
        GENERIC_RGB => Some(Model::Rgb),
        GENERIC_CMYK => Some(Model::Cmyk),
        _ => None,
    }
}

pub(crate) fn generic_model(profile: &[u8]) -> Option<Model> {
    generic_model_for_digest(digest(profile))
}

pub fn srgb_profile() -> Vec<u8> {
    SRGB.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_the_bundled_srgb_header_and_tag_bounds() {
        let profile = srgb_profile();
        assert_eq!(model(&profile), Some(Model::Rgb));
        assert_eq!(
            digest(&profile),
            [
                0x1d, 0x3f, 0xda, 0x2e, 0xdb, 0x4a, 0x89, 0xab, 0x60, 0xa2, 0x3c, 0x5f, 0x7c, 0x7d,
                0x81, 0xdd
            ]
        );

        let mut bad = profile.clone();
        bad[36..40].copy_from_slice(b"nope");
        assert_eq!(model(&bad), None);
        let mut bad = profile;
        bad[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(model(&bad), None);
    }

    #[test]
    fn recovered_generic_profile_hashes_select_the_native_models() {
        for (digest, expected) in [
            (
                [
                    0x4a, 0x1f, 0x19, 0xd4, 0x0f, 0x5d, 0xfc, 0xf0, 0x18, 0x0f, 0x59, 0xb6, 0xb9,
                    0xf6, 0xc7, 0x46,
                ],
                Model::Gray,
            ),
            (
                [
                    0x92, 0x77, 0xfd, 0xbc, 0x2a, 0x56, 0x64, 0xe6, 0x87, 0xca, 0x50, 0x45, 0xee,
                    0xaf, 0x9a, 0x1f,
                ],
                Model::Rgb,
            ),
            (
                [
                    0x64, 0xf4, 0xb9, 0xc4, 0x2f, 0x7a, 0x0a, 0xe4, 0x0f, 0x05, 0x29, 0x4f, 0xe2,
                    0x50, 0x2a, 0xc6,
                ],
                Model::Cmyk,
            ),
        ] {
            assert_eq!(generic_model_for_digest(digest), Some(expected));
        }
        assert_eq!(generic_model(&srgb_profile()), None);
    }
}
