//! Code-signing queries about the image the guest process loaded.

use std::ffi::{c_int, c_void};
use std::sync::{LazyLock, RwLock};

use machish::codesign::{CodeDirectory, Signature};
use sha2::Digest;

const CS_VALID: u32 = 0x1;
const CS_SIGNED: u32 = 0x2000_0000;
const CS_ALLOWED_MACHO: u32 = 0x0003_3f02;
pub const CS_OPS_STATUS: u32 = 0;
const CS_OPS_ENTITLEMENTS_BLOB: u32 = 7;
const CS_OPS_IDENTITY: u32 = 11;
const CS_OPS_TEAMID: u32 = 14;
const CS_OPS_DER_ENTITLEMENTS_BLOB: u32 = 16;

#[derive(Clone, Default)]
pub struct ProgramSigning {
    flags: u32,
    xml: Option<Vec<u8>>,
    der: Option<Vec<u8>>,
    identifier: Vec<u8>,
    team: Option<Vec<u8>>,
}

static PROGRAM: LazyLock<RwLock<Result<ProgramSigning, c_int>>> =
    LazyLock::new(|| RwLock::new(Ok(ProgramSigning::default())));

fn digest(kind: u8, bytes: &[u8]) -> Option<Vec<u8>> {
    match kind {
        1 => Some(sha1::Sha1::digest(bytes).to_vec()),
        2 => Some(sha2::Sha256::digest(bytes).to_vec()),
        3 => Some(sha2::Sha256::digest(bytes)[..20].to_vec()),
        4 => Some(sha2::Sha384::digest(bytes).to_vec()),
        _ => None,
    }
}

fn from_image<S: machish::spec::MachSpec>(bytes: &[u8], spec: S) -> Result<ProgramSigning, c_int> {
    let object = machish::image::MachObject::parse_any(bytes, spec).map_err(|_| libc::ENOEXEC)?;
    let Some(linkedit) = object.commands.iter().find_map(|command| match command {
        machish::image::LoadCommand::CodeSignature(data) => Some(*data),
        _ => None,
    }) else {
        return Ok(ProgramSigning::default());
    };
    let image = object.bytes();
    let start = linkedit.dataoff as usize;
    let end = start
        .checked_add(linkedit.datasize as usize)
        .ok_or(libc::EINVAL)?;
    let signature =
        Signature::parse(image.get(start..end).ok_or(libc::EINVAL)?).map_err(|_| libc::EINVAL)?;
    let mut selected = None;
    for blob in signature.blobs().filter(|blob| {
        blob.slot == machish::codesign::SLOT_CODE_DIRECTORY
            || (machish::codesign::SLOT_ALTERNATE_CODE_DIRECTORY
                ..machish::codesign::SLOT_ALTERNATE_CODE_DIRECTORY_LIMIT)
                .contains(&blob.slot)
    }) {
        let directory = CodeDirectory::parse(blob.bytes).map_err(|_| libc::EINVAL)?;
        let rank = match directory.hash_type {
            1 => 1,
            3 => 2,
            2 => 3,
            4 => 4,
            _ => continue,
        };
        if selected.is_none_or(|(previous, _)| rank > previous) {
            selected = Some((rank, directory));
        }
    }
    let Some((_, directory)) = selected else {
        return Err(libc::ENOTSUP);
    };
    if directory.scatter_offset != 0 || directory.page_shift > 31 {
        return Err(libc::ENOTSUP);
    }
    let limit = usize::try_from(directory.code_limit).map_err(|_| libc::EINVAL)?;
    if limit > image.len() || limit > start {
        return Err(libc::EINVAL);
    }
    let page_size = if directory.page_shift == 0 {
        limit.max(1)
    } else {
        1usize << directory.page_shift
    };
    if limit.div_ceil(page_size) != directory.code_slots as usize {
        return Err(libc::EINVAL);
    }
    let mut valid = true;
    for (index, page) in image[..limit].chunks(page_size).enumerate() {
        let hash = digest(directory.hash_type, page).ok_or(libc::ENOTSUP)?;
        if hash.len() != directory.hash_size as usize {
            return Err(libc::EINVAL);
        }
        valid &= directory.code_hash(index as u32) == Some(hash.as_slice());
    }
    for slot in [2, 5, 7] {
        if let Some(blob) = signature.blob(slot) {
            let hash = digest(directory.hash_type, blob).ok_or(libc::ENOTSUP)?;
            valid &= directory.special_hash(slot) == Some(hash.as_slice());
        }
    }
    // FIXME (ACCURACY): AMFI trust and live runtime-policy additions are not modeled.
    Ok(ProgramSigning {
        flags: (directory.flags & CS_ALLOWED_MACHO) | CS_SIGNED | if valid { CS_VALID } else { 0 },
        xml: signature
            .blob(machish::codesign::SLOT_ENTITLEMENTS)
            .map(Vec::from),
        der: signature
            .blob(machish::codesign::SLOT_DER_ENTITLEMENTS)
            .map(Vec::from),
        identifier: directory.identifier().map_err(|_| libc::EINVAL)?.to_vec(),
        team: directory
            .team_identifier()
            .map_err(|_| libc::EINVAL)?
            .map(Vec::from),
    })
}

/// Record immutable signing data from the same bytes used for executable loading.
pub fn record_program(bytes: &[u8], arch: crate::sysctl::GuestArch) {
    let signing = match arch {
        crate::sysctl::GuestArch::X86_64 => from_image(bytes, machish::spec::arch::X86_64),
        crate::sysctl::GuestArch::Arm64 => from_image(bytes, machish::spec::arch::Arm64),
    };
    *PROGRAM.write().unwrap_or_else(|error| error.into_inner()) = signing;
}

unsafe fn copy_blob(blob: &[u8], output: *mut u8, size: usize) -> Result<(), c_int> {
    if size < 8 {
        return Err(libc::ERANGE);
    }
    if output.is_null() {
        return Err(libc::EFAULT);
    }
    if size < blob.len() {
        // XNU's short probe returns a zero magic and the network-order length.
        let mut header = [0u8; 8];
        header[4..].copy_from_slice(&(blob.len() as u32).to_be_bytes());
        // SAFETY: the caller's output fits the eight-byte probe header.
        unsafe { std::ptr::copy_nonoverlapping(header.as_ptr(), output, header.len()) };
        return Err(libc::ERANGE);
    }
    // SAFETY: the caller's output capacity covers the complete blob.
    unsafe { std::ptr::copy_nonoverlapping(blob.as_ptr(), output, blob.len()) };
    Ok(())
}

unsafe fn query(
    pid: c_int,
    op: u32,
    output: *mut c_void,
    size: usize,
    token: *const crate::audit::AuditToken,
) -> Result<(), c_int> {
    let current = crate::audit::current_token().ok_or(libc::ESRCH)?;
    if pid != 0 && pid != current.values[5] as c_int {
        return Err(libc::ESRCH);
    }
    if !token.is_null() {
        // SAFETY: the caller supplies a readable native audit token.
        let token = unsafe { token.read_unaligned() };
        if token.values[5] != current.values[5] || token.values[7] != current.values[7] {
            return Err(libc::ESRCH);
        }
    }
    let signing = PROGRAM.read().unwrap_or_else(|error| error.into_inner());
    let signing = signing.as_ref().map_err(|error| *error)?;
    if op == CS_OPS_STATUS {
        if !output.is_null() {
            // SAFETY: CS_OPS_STATUS copies one word regardless of usersize on XNU.
            unsafe { output.cast::<u32>().write_unaligned(signing.flags) };
        }
        return Ok(());
    }
    if !matches!(
        op,
        CS_OPS_ENTITLEMENTS_BLOB | CS_OPS_DER_ENTITLEMENTS_BLOB | CS_OPS_IDENTITY | CS_OPS_TEAMID
    ) {
        return Err(if op <= 18 {
            libc::ENOTSUP
        } else {
            libc::EINVAL
        });
    }
    if matches!(op, CS_OPS_IDENTITY | CS_OPS_TEAMID) && size < 8 {
        return Err(libc::ERANGE);
    }
    if signing.flags & CS_VALID == 0 {
        return Err(libc::EINVAL);
    }
    let mut identifier;
    let blob = match op {
        CS_OPS_ENTITLEMENTS_BLOB => signing.xml.as_deref(),
        CS_OPS_DER_ENTITLEMENTS_BLOB => {
            // FIXME (ACCURACY): AMFI's XML-to-DER transmutation is not implemented.
            if signing.der.is_none() && signing.xml.is_some() {
                return Err(libc::ENOTSUP);
            }
            signing.der.as_deref()
        }
        CS_OPS_IDENTITY | CS_OPS_TEAMID => {
            let text = if op == CS_OPS_IDENTITY {
                Some(signing.identifier.as_slice())
            } else {
                signing.team.as_deref()
            };
            let Some(text) = text else {
                return Err(libc::ENOENT);
            };
            identifier = vec![0u8; 8];
            identifier.extend_from_slice(text);
            identifier.push(0);
            let length = identifier.len() as u32;
            identifier[4..8].copy_from_slice(&length.to_be_bytes());
            Some(identifier.as_slice())
        }
        _ => return Err(libc::ENOTSUP),
    };
    if let Some(blob) = blob {
        // SAFETY: forwards the caller's output pointer and size.
        unsafe { copy_blob(blob, output.cast(), size) }?;
    }
    Ok(())
}

/// # Safety
/// The output satisfies the selected operation's native buffer contract.
pub unsafe extern "C" fn csops(pid: c_int, op: u32, output: *mut c_void, size: usize) -> c_int {
    // SAFETY: forwards the caller's operation and buffer.
    unsafe { csops_audittoken(pid, op, output, size, std::ptr::null()) }
}

/// # Safety
/// The optional audit token is readable and the output satisfies `op`'s contract.
pub unsafe extern "C" fn csops_audittoken(
    pid: c_int,
    op: u32,
    output: *mut c_void,
    size: usize,
    token: *const crate::audit::AuditToken,
) -> c_int {
    // SAFETY: the caller supplies the native operation-specific pointers.
    match unsafe { query(pid, op, output, size, token) } {
        Ok(()) => 0,
        Err(error) => {
            crate::errno::set(error);
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn signed_image() -> Vec<u8> {
        const CODE_SIZE: usize = 512;
        const HASH_OFFSET: usize = 304;
        const DIRECTORY_SIZE: usize = HASH_OFFSET + 32;
        let mut der = vec![0u8; 8];
        der.extend_from_slice(b"\x31\x08\x30\x06\x0c\x01a\x01\x01\x01");
        let der_len = der.len() as u32;
        put(&mut der, 0, 0xfade_7172);
        put(&mut der, 4, der_len);
        let signature_size = 28 + DIRECTORY_SIZE + der.len();
        let mut code = vec![0u8; CODE_SIZE];
        for (offset, value) in [
            (0, 0xfeed_facf),
            (4, 0x0100_0007),
            (8, 3),
            (12, 2),
            (16, 1),
            (20, 16),
            (32, 0x1d),
            (36, 16),
            (40, CODE_SIZE as u32),
            (44, signature_size as u32),
        ] {
            code[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut directory = vec![0u8; DIRECTORY_SIZE];
        for (offset, value) in [
            (0, machish::codesign::CODE_DIRECTORY),
            (4, DIRECTORY_SIZE as u32),
            (8, 0x20300),
            (12, 0x10000),
            (16, HASH_OFFSET as u32),
            (20, 64),
            (24, 7),
            (28, 1),
            (32, CODE_SIZE as u32),
            (48, 68),
        ] {
            put(&mut directory, offset, value);
        }
        directory[36] = 32;
        directory[37] = 2;
        directory[39] = 12;
        directory[64..68].copy_from_slice(b"app\0");
        directory[68..73].copy_from_slice(b"TEAM\0");
        directory[80..112].copy_from_slice(&sha2::Sha256::digest(&der));
        directory[HASH_OFFSET..].copy_from_slice(&sha2::Sha256::digest(&code));
        let mut signature = vec![0u8; 28];
        for (offset, value) in [
            (0, machish::codesign::EMBEDDED_SIGNATURE),
            (4, signature_size as u32),
            (8, 2),
            (12, 0),
            (16, 28),
            (20, 7),
            (24, (28 + DIRECTORY_SIZE) as u32),
        ] {
            put(&mut signature, offset, value);
        }
        signature.extend(directory);
        signature.extend(der);
        code.extend(signature);
        code
    }

    #[test]
    fn loaded_image_hashes_and_embedded_entitlements_control_validity() {
        let mut image = signed_image();
        let signing = from_image(&image, machish::spec::arch::X86_64).unwrap();
        assert_eq!(signing.flags, CS_SIGNED | CS_VALID | 0x10000);
        assert_eq!(signing.identifier, b"app");
        assert_eq!(signing.team.as_deref(), Some(b"TEAM".as_slice()));
        assert!(machish::codesign::entitlements::parse(&signing.der.unwrap()[8..]).is_ok());
        image[256] ^= 1;
        assert_eq!(
            from_image(&image, machish::spec::arch::X86_64)
                .unwrap()
                .flags
                & CS_VALID,
            0
        );
        image[256] ^= 1;
        *image.last_mut().unwrap() ^= 1;
        assert_eq!(
            from_image(&image, machish::spec::arch::X86_64)
                .unwrap()
                .flags
                & CS_VALID,
            0
        );
    }

    #[test]
    fn blob_probes_preserve_native_header_and_range_errors() {
        let blob = b"\xfa\xde\x71\x72\x00\x00\x00\x0a\x31\x00";
        let mut output = [0xffu8; 16];
        // SAFETY: output is writable for every supplied size.
        unsafe {
            assert_eq!(copy_blob(blob, output.as_mut_ptr(), 7), Err(libc::ERANGE));
            assert_eq!(output, [0xff; 16]);
            assert_eq!(copy_blob(blob, output.as_mut_ptr(), 8), Err(libc::ERANGE));
            assert_eq!(&output[..8], b"\0\0\0\0\0\0\0\x0a");
            assert_eq!(copy_blob(blob, output.as_mut_ptr(), 16), Ok(()));
            assert_eq!(&output[..10], blob);
            assert_eq!(&output[10..], &[0xff; 6]);
            assert_eq!(copy_blob(blob, std::ptr::null_mut(), 8), Err(libc::EFAULT));
        }
    }

    #[test]
    fn status_checks_pid_and_generation_without_requiring_an_output_buffer() {
        let token = crate::audit::current_token().unwrap();
        let mut wrong = token;
        wrong.values[7] = wrong.values[7].wrapping_add(1);
        // SAFETY: status accepts a null output; the tokens are readable.
        unsafe {
            assert_eq!(
                query(0, CS_OPS_STATUS, std::ptr::null_mut(), 0, &token),
                Ok(())
            );
            assert_eq!(
                query(0, CS_OPS_STATUS, std::ptr::null_mut(), 0, &wrong),
                Err(libc::ESRCH)
            );
            wrong = token;
            wrong.values[0] ^= 1;
            assert_eq!(
                query(0, CS_OPS_STATUS, std::ptr::null_mut(), 0, &wrong),
                Ok(())
            );
            assert_eq!(
                query(-1, CS_OPS_STATUS, std::ptr::null_mut(), 0, &token),
                Err(libc::ESRCH)
            );
            assert_eq!(
                query(0, 99, std::ptr::null_mut(), 0, &token),
                Err(libc::EINVAL)
            );
            assert_eq!(
                query(0, CS_OPS_IDENTITY, std::ptr::null_mut(), 0, &token),
                Err(libc::ERANGE)
            );
        }
    }

    #[test]
    fn missing_or_out_of_bounds_signature_is_not_a_signed_valid_image() {
        let mut image = signed_image();
        image[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            from_image(&image, machish::spec::arch::X86_64).err(),
            Some(libc::EINVAL)
        );
        image[16..20].copy_from_slice(&0u32.to_le_bytes());
        image[20..24].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            from_image(&image, machish::spec::arch::X86_64)
                .unwrap()
                .flags,
            0
        );
    }
}
