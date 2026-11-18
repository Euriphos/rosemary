//! Bounded views of Mach-O embedded signatures and CodeDirectory metadata.

pub mod entitlements;

pub const EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
pub const CODE_DIRECTORY: u32 = 0xfade_0c02;
pub const SLOT_CODE_DIRECTORY: u32 = 0;
pub const SLOT_ALTERNATE_CODE_DIRECTORY: u32 = 0x1000;
pub const SLOT_ALTERNATE_CODE_DIRECTORY_LIMIT: u32 = 0x1005;
pub const SLOT_ENTITLEMENTS: u32 = 5;
pub const SLOT_DER_ENTITLEMENTS: u32 = 7;
const SUPPORTS_SCATTER: u32 = 0x20100;
const SUPPORTS_TEAM_ID: u32 = 0x20200;
const SUPPORTS_CODE_LIMIT_64: u32 = 0x20300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureError {
    Truncated,
    InvalidMagic,
    InvalidRange,
    InvalidDirectory,
}

fn word(bytes: &[u8], offset: usize) -> Result<u32, SignatureError> {
    let end = offset.checked_add(4).ok_or(SignatureError::InvalidRange)?;
    let bytes = bytes.get(offset..end).ok_or(SignatureError::Truncated)?;
    Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
}

#[derive(Clone, Copy)]
pub struct Blob<'a> {
    pub slot: u32,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy)]
pub struct Signature<'a> {
    bytes: &'a [u8],
    count: usize,
}

impl<'a> Signature<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, SignatureError> {
        if word(bytes, 0)? != EMBEDDED_SIGNATURE {
            return Err(SignatureError::InvalidMagic);
        }
        let length = word(bytes, 4)? as usize;
        let count = word(bytes, 8)? as usize;
        let bytes = bytes.get(..length).ok_or(SignatureError::Truncated)?;
        let table_end = count
            .checked_mul(8)
            .and_then(|size| size.checked_add(12))
            .ok_or(SignatureError::InvalidRange)?;
        if table_end > length {
            return Err(SignatureError::Truncated);
        }
        for index in 0..count {
            let offset = word(bytes, 16 + index * 8)? as usize;
            let size = word(
                bytes,
                offset.checked_add(4).ok_or(SignatureError::InvalidRange)?,
            )? as usize;
            let end = offset
                .checked_add(size)
                .ok_or(SignatureError::InvalidRange)?;
            if offset < table_end || size < 8 || end > length {
                return Err(SignatureError::InvalidRange);
            }
        }
        Ok(Self { bytes, count })
    }

    pub fn blobs(self) -> impl Iterator<Item = Blob<'a>> {
        (0..self.count).map(move |index| {
            let slot = word(self.bytes, 12 + index * 8).unwrap();
            let offset = word(self.bytes, 16 + index * 8).unwrap() as usize;
            let size = word(self.bytes, offset + 4).unwrap() as usize;
            Blob {
                slot,
                bytes: &self.bytes[offset..offset + size],
            }
        })
    }

    pub fn blob(self, slot: u32) -> Option<&'a [u8]> {
        self.blobs()
            .find(|blob| blob.slot == slot)
            .map(|blob| blob.bytes)
    }
}

#[derive(Clone, Copy)]
pub struct CodeDirectory<'a> {
    pub bytes: &'a [u8],
    pub flags: u32,
    pub hash_type: u8,
    pub hash_size: u8,
    pub page_shift: u8,
    pub code_slots: u32,
    pub special_slots: u32,
    pub code_limit: u64,
    pub scatter_offset: u32,
    hash_offset: usize,
    identifier_offset: usize,
    team_offset: usize,
}

impl<'a> CodeDirectory<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, SignatureError> {
        if word(bytes, 0)? != CODE_DIRECTORY {
            return Err(SignatureError::InvalidMagic);
        }
        let length = word(bytes, 4)? as usize;
        let bytes = bytes.get(..length).ok_or(SignatureError::Truncated)?;
        if length < 44 {
            return Err(SignatureError::InvalidDirectory);
        }
        let version = word(bytes, 8)?;
        let hash_offset = word(bytes, 16)? as usize;
        let identifier_offset = word(bytes, 20)? as usize;
        let special_slots = word(bytes, 24)?;
        let code_slots = word(bytes, 28)?;
        let hash_size = bytes[36];
        let preceding = (special_slots as usize)
            .checked_mul(hash_size as usize)
            .ok_or(SignatureError::InvalidRange)?;
        let following = (code_slots as usize)
            .checked_mul(hash_size as usize)
            .and_then(|size| hash_offset.checked_add(size))
            .ok_or(SignatureError::InvalidRange)?;
        if hash_size == 0 || hash_offset < preceding || following > length {
            return Err(SignatureError::InvalidRange);
        }
        let code_limit = u64::from(word(bytes, 32)?);
        let limit_64 = if version >= SUPPORTS_CODE_LIMIT_64 {
            u64::from(word(bytes, 56)?) << 32 | u64::from(word(bytes, 60)?)
        } else {
            0
        };
        let code_limit = if limit_64 != 0 { limit_64 } else { code_limit };
        let directory = Self {
            bytes,
            flags: word(bytes, 12)?,
            hash_type: bytes[37],
            hash_size,
            page_shift: bytes[39],
            code_slots,
            special_slots,
            code_limit,
            scatter_offset: if version >= SUPPORTS_SCATTER {
                word(bytes, 44)?
            } else {
                0
            },
            hash_offset,
            identifier_offset,
            team_offset: if version >= SUPPORTS_TEAM_ID {
                word(bytes, 48)? as usize
            } else {
                0
            },
        };
        directory.identifier()?;
        if directory.team_offset != 0 {
            directory.team_identifier()?;
        }
        Ok(directory)
    }

    fn string(self, offset: usize) -> Result<&'a [u8], SignatureError> {
        let bytes = self
            .bytes
            .get(offset..)
            .ok_or(SignatureError::InvalidRange)?;
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(SignatureError::InvalidRange)?;
        Ok(&bytes[..end])
    }

    pub fn identifier(self) -> Result<&'a [u8], SignatureError> {
        self.string(self.identifier_offset)
    }
    pub fn team_identifier(self) -> Result<Option<&'a [u8]>, SignatureError> {
        if self.team_offset == 0 {
            Ok(None)
        } else {
            self.string(self.team_offset).map(Some)
        }
    }
    pub fn code_hash(self, slot: u32) -> Option<&'a [u8]> {
        if slot >= self.code_slots {
            return None;
        }
        let start = self.hash_offset + slot as usize * self.hash_size as usize;
        Some(&self.bytes[start..start + self.hash_size as usize])
    }
    pub fn special_hash(self, slot: u32) -> Option<&'a [u8]> {
        if slot == 0 || slot > self.special_slots {
            return None;
        }
        let start = self.hash_offset - slot as usize * self.hash_size as usize;
        Some(&self.bytes[start..start + self.hash_size as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn put(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    #[test]
    fn directory_uses_nonzero_64_bit_limit_and_bounds_both_hash_ranges() {
        let mut bytes = vec![0u8; 152];
        for (offset, value) in [
            (0, CODE_DIRECTORY),
            (4, 152),
            (8, 0x20300),
            (16, 120),
            (20, 64),
            (24, 1),
            (28, 1),
            (32, 19),
            (48, 68),
            (56, 1),
            (60, 20),
        ] {
            put(&mut bytes, offset, value);
        }
        bytes[36] = 32;
        bytes[37] = 2;
        bytes[64..68].copy_from_slice(b"app\0");
        bytes[68..73].copy_from_slice(b"TEAM\0");
        bytes[88..120].fill(0x57);
        bytes[120..152].fill(0x81);
        let directory = CodeDirectory::parse(&bytes).unwrap();
        assert_eq!(directory.code_limit, (1u64 << 32) + 20);
        assert_eq!(directory.identifier().unwrap(), b"app");
        assert_eq!(
            directory.team_identifier().unwrap(),
            Some(b"TEAM".as_slice())
        );
        assert_eq!(directory.code_hash(0), Some([0x81; 32].as_slice()));
        assert_eq!(directory.special_hash(1), Some([0x57; 32].as_slice()));
        assert_eq!(directory.code_hash(1), None);
        assert_eq!(directory.special_hash(0), None);
        put(&mut bytes, 56, 0);
        put(&mut bytes, 60, 0);
        assert_eq!(CodeDirectory::parse(&bytes).unwrap().code_limit, 19);
        put(&mut bytes, 16, 121);
        assert!(CodeDirectory::parse(&bytes).is_err());
        put(&mut bytes, 16, 16);
        assert!(CodeDirectory::parse(&bytes).is_err());
    }

    #[test]
    fn superblob_rejects_indexes_into_its_table_and_overflowing_children() {
        let mut bytes = vec![0u8; 28];
        for (offset, value) in [
            (0, EMBEDDED_SIGNATURE),
            (4, 28),
            (8, 1),
            (12, 7),
            (16, 20),
            (20, 0xfade_7172),
            (24, 8),
        ] {
            put(&mut bytes, offset, value);
        }
        assert_eq!(
            Signature::parse(&bytes).unwrap().blob(7),
            Some(&bytes[20..])
        );
        put(&mut bytes, 16, 12);
        assert!(Signature::parse(&bytes).is_err());
        put(&mut bytes, 16, 20);
        put(&mut bytes, 24, u32::MAX);
        assert!(Signature::parse(&bytes).is_err());
        put(&mut bytes, 8, u32::MAX);
        assert!(Signature::parse(&bytes).is_err());
    }
}
