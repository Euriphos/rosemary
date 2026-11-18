//! Membership's compatibility UUIDs when no directory provider is available.

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::{c_int, c_void};

    unsafe extern "C" {
        pub fn mbr_identifier_translate(
            id_type: c_int,
            identifier: *const c_void,
            identifier_size: usize,
            target_type: c_int,
            result: *mut *mut c_void,
            rec_type: *mut c_int,
        ) -> c_int;
        pub fn mbr_uid_to_uuid(uid: u32, uuid: *mut u8) -> c_int;
        pub fn mbr_gid_to_uuid(gid: u32, uuid: *mut u8) -> c_int;
        pub fn mbr_uuid_to_id(uuid: *const u8, id: *mut u32, id_type: *mut c_int) -> c_int;
    }
}

#[cfg(target_os = "macos")]
pub use native::*;

#[cfg(not(target_os = "macos"))]
mod local {
    use std::ffi::{c_int, c_void};

    const ID_TYPE_UID: c_int = 0;
    const ID_TYPE_GID: c_int = 1;
    const ID_TYPE_UUID: c_int = 6;
    const ID_TYPE_UID_OR_GID: c_int = 30;
    const MBR_REC_TYPE_USER: c_int = 1;
    const MBR_REC_TYPE_GROUP: c_int = 2;
    const USER_PREFIX: [u8; 12] = [
        0xff, 0xff, 0xee, 0xee, 0xdd, 0xdd, 0xcc, 0xcc, 0xbb, 0xbb, 0xaa, 0xaa,
    ];
    const GROUP_PREFIX: [u8; 12] = [
        0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef,
    ];

    /// Results are caller-owned allocations, as in Libinfo's unavailable-OD path.
    ///
    /// # Safety
    /// Input and output storage must have the sizes declared by their identifier types.
    pub unsafe extern "C" fn mbr_identifier_translate(
        id_type: c_int,
        identifier: *const c_void,
        identifier_size: usize,
        target_type: c_int,
        result: *mut *mut c_void,
        rec_type: *mut c_int,
    ) -> c_int {
        if identifier.is_null() || result.is_null() || identifier_size == 0 {
            return libc::EIO;
        }
        // SIZE_MAX requests string sizing, bypassing the fixed-size validation.
        if identifier_size != usize::MAX {
            let required = match id_type {
                ID_TYPE_UID | ID_TYPE_GID => Some(size_of::<u32>()),
                ID_TYPE_UUID => Some(16),
                _ => None,
            };
            if required.is_some_and(|size| size != identifier_size) {
                return libc::EINVAL;
            }
        }
        if target_type == ID_TYPE_UUID && matches!(id_type, ID_TYPE_UID | ID_TYPE_GID) {
            // Read before allocation: a guest allocation hook may reenter.
            let id = unsafe { identifier.cast::<u32>().read_unaligned() };
            let output = unsafe { crate::malloc::malloc(16) }.cast::<u8>();
            if output.is_null() {
                return libc::ENOMEM;
            }
            let (prefix, kind) = if id_type == ID_TYPE_UID {
                (&USER_PREFIX, MBR_REC_TYPE_USER)
            } else {
                (&GROUP_PREFIX, MBR_REC_TYPE_GROUP)
            };
            unsafe {
                std::ptr::copy_nonoverlapping(prefix.as_ptr(), output, prefix.len());
                std::ptr::copy_nonoverlapping(
                    id.to_be_bytes().as_ptr(),
                    output.add(prefix.len()),
                    4,
                );
                result.write(output.cast());
                if !rec_type.is_null() {
                    rec_type.write(kind);
                }
            }
            return 0;
        }
        if id_type == ID_TYPE_UUID
            && matches!(target_type, ID_TYPE_UID | ID_TYPE_GID | ID_TYPE_UID_OR_GID)
        {
            let output = unsafe { crate::malloc::malloc(size_of::<u32>()) }.cast::<u32>();
            if output.is_null() {
                return libc::ENOMEM;
            }
            let uuid = unsafe { identifier.cast::<[u8; 16]>().read_unaligned() };
            let kind = if uuid[..12] == USER_PREFIX {
                MBR_REC_TYPE_USER
            } else if uuid[..12] == GROUP_PREFIX {
                MBR_REC_TYPE_GROUP
            } else {
                unsafe { crate::malloc::free(output.cast()) };
                return libc::EIO;
            };
            unsafe {
                output.write(u32::from_be_bytes(uuid[12..].try_into().unwrap()));
                result.write(output.cast());
                if !rec_type.is_null() {
                    rec_type.write(kind);
                }
            }
            return 0;
        }
        // FIXME (ACCURACY): Live DirectoryService and Darwin Directory records remain.
        libc::EIO
    }

    unsafe fn numeric_uuid(id_type: c_int, id: u32, uuid: *mut u8) -> c_int {
        let mut result = std::ptr::null_mut();
        let status = unsafe {
            mbr_identifier_translate(
                id_type,
                (&id as *const u32).cast(),
                size_of::<u32>(),
                ID_TYPE_UUID,
                &mut result,
                std::ptr::null_mut(),
            )
        };
        if status == 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(result.cast::<u8>(), uuid, 16);
                crate::malloc::free(result);
            }
        }
        status
    }

    /// # Safety
    /// `uuid` is writable for sixteen bytes.
    pub unsafe extern "C" fn mbr_uid_to_uuid(uid: u32, uuid: *mut u8) -> c_int {
        unsafe { numeric_uuid(ID_TYPE_UID, uid, uuid) }
    }

    /// # Safety
    /// `uuid` is writable for sixteen bytes.
    pub unsafe extern "C" fn mbr_gid_to_uuid(gid: u32, uuid: *mut u8) -> c_int {
        unsafe { numeric_uuid(ID_TYPE_GID, gid, uuid) }
    }

    /// # Safety
    /// `uuid` contains sixteen readable bytes; `id` and `id_type` are writable.
    pub unsafe extern "C" fn mbr_uuid_to_id(
        uuid: *const u8,
        id: *mut u32,
        id_type: *mut c_int,
    ) -> c_int {
        let mut result = std::ptr::null_mut();
        let mut kind = 0;
        let status = unsafe {
            mbr_identifier_translate(
                ID_TYPE_UUID,
                uuid.cast(),
                16,
                ID_TYPE_UID_OR_GID,
                &mut result,
                &mut kind,
            )
        };
        if status == 0 {
            unsafe {
                id_type.write(match kind {
                    MBR_REC_TYPE_USER => ID_TYPE_UID,
                    MBR_REC_TYPE_GROUP => ID_TYPE_GID,
                    _ => -1,
                });
                id.write(result.cast::<u32>().read());
                crate::malloc::free(result);
            }
        }
        status
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn compatibility_ids_round_trip_and_preserve_the_actual_record_kind() {
            for id in [0, 1000, u32::MAX] {
                for (encode, kind) in [
                    (
                        mbr_uid_to_uuid as unsafe extern "C" fn(u32, *mut u8) -> c_int,
                        ID_TYPE_UID,
                    ),
                    (mbr_gid_to_uuid, ID_TYPE_GID),
                ] {
                    let mut uuid = [0; 16];
                    assert_eq!(unsafe { encode(id, uuid.as_mut_ptr()) }, 0);
                    let mut decoded = 0;
                    let mut actual = -1;
                    assert_eq!(
                        unsafe { mbr_uuid_to_id(uuid.as_ptr(), &mut decoded, &mut actual) },
                        0
                    );
                    assert_eq!((decoded, actual), (id, kind));
                    // Native compatibility UUIDs also pass a differently typed numeric request.
                    let mut result = std::ptr::null_mut();
                    let mut record = 0;
                    assert_eq!(
                        unsafe {
                            mbr_identifier_translate(
                                ID_TYPE_UUID,
                                uuid.as_ptr().cast(),
                                16,
                                1 - kind,
                                &mut result,
                                &mut record,
                            )
                        },
                        0
                    );
                    assert_eq!(
                        record,
                        if kind == ID_TYPE_UID {
                            MBR_REC_TYPE_USER
                        } else {
                            MBR_REC_TYPE_GROUP
                        }
                    );
                    assert_eq!(unsafe { result.cast::<u32>().read() }, id);
                    unsafe { crate::malloc::free(result) };
                }
            }
        }

        #[test]
        fn invalid_arguments_return_status_without_overwriting_outputs() {
            let id = 1000u32;
            let sentinel = std::ptr::without_provenance_mut::<c_void>(1);
            let mut result = sentinel;
            let mut record = 77;
            crate::errno::set(libc::EACCES);
            assert_eq!(
                unsafe {
                    mbr_identifier_translate(
                        ID_TYPE_UID,
                        std::ptr::null(),
                        4,
                        ID_TYPE_UUID,
                        &mut result,
                        &mut record,
                    )
                },
                libc::EIO
            );
            assert_eq!(
                unsafe {
                    mbr_identifier_translate(
                        ID_TYPE_UID,
                        (&id as *const u32).cast(),
                        8,
                        ID_TYPE_UUID,
                        &mut result,
                        &mut record,
                    )
                },
                libc::EINVAL
            );
            assert_eq!(
                (result, record, crate::errno::get()),
                (sentinel, 77, libc::EACCES)
            );
        }

        #[test]
        fn arbitrary_uuid_needs_a_directory_record() {
            let uuid = [42; 16];
            let mut id = 123;
            let mut kind = 456;
            assert_eq!(
                unsafe { mbr_uuid_to_id(uuid.as_ptr(), &mut id, &mut kind) },
                libc::EIO
            );
            assert_eq!((id, kind), (123, 456));
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use local::*;
