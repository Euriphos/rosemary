use super::*;

fn string(text: &str) -> CFTypeRef {
    unsafe {
        corefoundation::api::CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            corefoundation::string::encoding::UTF8,
            0,
        )
    }
}

// Other tests retain and release the same cached sRGB color space.
fn isolated_srgb_test(name: &str) -> bool {
    const CHILD: &str = "ROSEMARY_SRGB_OWNERSHIP_TEST";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{}::{name}", module_path!().trim_start_matches("appkit::")),
        ])
        .env(CHILD, "1")
        .output()
        .expect("run sRGB ownership test in a fresh process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    true
}

#[test]
fn named_srgb_cache_returns_owned_references_and_canonical_name() {
    if isolated_srgb_test("named_srgb_cache_returns_owned_references_and_canonical_name") {
        return;
    }
    crate::bootstrap();
    unsafe {
        let name = string("kCGColorSpaceSRGB");
        let first = CGColorSpaceCreateSRGB();
        let before = corefoundation::api::CFGetRetainCount(first);
        let second = CGColorSpaceCreateWithName(name);
        corefoundation::api::CFRelease(name);
        assert_eq!(first, second);
        assert_eq!(corefoundation::api::CFGetRetainCount(first), before + 1);
        assert_eq!(CGColorSpaceGetNumberOfComponents(first), 3);
        assert_eq!(
            foundation::string::bytes(CGColorSpaceGetName(first) as _),
            b"kCGColorSpaceSRGB"
        );
        CGColorSpaceRelease(second);
        assert_eq!(corefoundation::api::CFGetRetainCount(first), before);
        CGColorSpaceRelease(first);
        let third = CGColorSpaceCreateSRGB();
        assert_eq!(third, first);
        CGColorSpaceRelease(third);
    }
}

#[test]
fn icc_copies_outlive_the_callers_color_space_reference() {
    crate::bootstrap();
    unsafe {
        let space = CGColorSpaceCreateSRGB();
        let first = CGColorSpaceCopyICCData(space);
        let second = CGColorSpaceCopyICCProfile(space);
        assert!(!first.is_null() && !second.is_null());
        assert_ne!(first, second);
        CGColorSpaceRelease(space);
        assert_eq!(corefoundation::api::CFDataGetLength(first), 3144);
        assert_eq!(corefoundation::api::CFDataGetLength(second), 3144);
        corefoundation::api::CFRelease(second);
        let bytes = std::slice::from_raw_parts(corefoundation::api::CFDataGetBytePtr(first), 3144);
        assert_eq!(bytes, crate::icc::srgb_profile());
        assert_eq!(&bytes[36..40], b"acsp");
        let notice = b"Copyright (c) 1998 Hewlett-Packard Company\0";
        assert!(bytes.windows(notice.len()).any(|x| x == notice));
        corefoundation::api::CFRelease(first);
    }
}

#[test]
fn display_p3_copies_its_profile_and_unmaterialized_spaces_return_nil() {
    crate::bootstrap();
    unsafe {
        let name = string("kCGColorSpaceDisplayP3");
        let space = CGColorSpaceCreateWithName(name);
        assert!(!space.is_null());
        assert_eq!(CGColorSpaceGetNumberOfComponents(space), 3);
        let data = CGColorSpaceCopyICCData(space);
        CGColorSpaceRelease(space);
        corefoundation::api::CFRelease(name);
        let bytes = corefoundation::collections::data_bytes(data).expect("P3 profile data");
        assert_eq!(crate::icc::model(bytes), Some(crate::icc::Model::Rgb));
        assert_eq!(bytes, crate::icc::DISPLAY_P3);
        assert_ne!(bytes, crate::icc::SRGB);
        let reconstructed = CGColorSpaceCreateWithICCData(data);
        assert!(!reconstructed.is_null());
        CGColorSpaceRelease(reconstructed);
        corefoundation::api::CFRelease(data);

        let name = string("kCGColorSpaceExtendedLinearDisplayP3");
        let space = CGColorSpaceCreateWithName(name);
        assert!(!space.is_null());
        assert!(CGColorSpaceCopyICCData(space).is_null());
        CGColorSpaceRelease(space);
        corefoundation::api::CFRelease(name);
    }
}

#[test]
fn icc_data_creates_a_profile_space_with_independent_owned_bytes() {
    crate::bootstrap();
    let profile = crate::icc::srgb_profile();
    unsafe {
        let data = corefoundation::collections::new_data(profile.clone());
        let space = CGColorSpaceCreateWithICCData(data);
        corefoundation::api::CFRelease(data);
        assert!(!space.is_null());
        assert_eq!(CGColorSpaceGetNumberOfComponents(space), 3);
        assert_eq!(crate::cgcontext::CGColorSpaceGetModel(space), 1);
        assert!(CGColorSpaceGetName(space).is_null());
        let copy = CGColorSpaceCopyICCData(space);
        CGColorSpaceRelease(space);
        assert_eq!(
            corefoundation::collections::data_bytes(copy),
            Some(profile.as_slice())
        );
        corefoundation::api::CFRelease(copy);

        let invalid = corefoundation::collections::new_data(b"not an ICC profile".to_vec());
        assert!(CGColorSpaceCreateWithICCData(invalid).is_null());
        assert!(CGColorSpaceCreateWithICCProfile(invalid).is_null());
        corefoundation::api::CFRelease(invalid);
    }
}

#[test]
fn native_name_registry_rejects_unknown_names_and_normalizes_legacy_aliases() {
    crate::bootstrap();
    unsafe {
        assert!(CGColorSpaceCreateWithName(std::ptr::null()).is_null());
        for name in [
            "",
            "arbitraryGray",
            "kCGColorSpaceNotARealSpace",
            "kcgcolorspacesrgb",
        ] {
            let name = string(name);
            assert!(CGColorSpaceCreateWithName(name).is_null());
            corefoundation::api::CFRelease(name);
        }
        for (alias, canonical) in [
            ("kCGColorSpaceITUR_2020_PQ", "kCGColorSpaceITUR_2100_PQ"),
            (
                "kCGColorSpaceITUR_2020_PQ_EOTF",
                "kCGColorSpaceITUR_2100_PQ",
            ),
            ("kCGColorSpaceITUR_2020_HLG", "kCGColorSpaceITUR_2100_HLG"),
            (
                "kCGColorSpaceDisplayP3_PQ_EOTF",
                "kCGColorSpaceDisplayP3_PQ",
            ),
        ] {
            let name = string(alias);
            let space = CGColorSpaceCreateWithName(name);
            corefoundation::api::CFRelease(name);
            assert!(!space.is_null());
            assert_eq!(
                foundation::string::bytes(CGColorSpaceGetName(space) as _),
                canonical.as_bytes()
            );
            CGColorSpaceRelease(space);
        }
    }
}

#[test]
fn absent_display_profiles_use_the_owned_named_srgb_fallback() {
    crate::bootstrap();
    unsafe {
        let expected = CGColorSpaceCreateSRGB();
        for display in [0, 3, u32::MAX, 0x80000000] {
            let space = crate::screen::CGDisplayCopyColorSpace(display);
            assert_eq!(space, expected);
            let data = CGColorSpaceCopyICCData(space);
            assert_eq!(corefoundation::api::CFDataGetLength(data), 3144);
            corefoundation::api::CFRelease(data);
            CGColorSpaceRelease(space);
        }
        CGColorSpaceRelease(expected);
    }
}

#[test]
fn concurrent_srgb_creates_share_the_cache_without_losing_owned_references() {
    if isolated_srgb_test("concurrent_srgb_creates_share_the_cache_without_losing_owned_references")
    {
        return;
    }
    crate::bootstrap();
    let pointer = unsafe { CGColorSpaceCreateSRGB() } as usize;
    let before = unsafe { corefoundation::api::CFGetRetainCount(pointer as CFTypeRef) };
    let workers: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(move || {
                for _ in 0..100 {
                    unsafe {
                        let space = CGColorSpaceCreateSRGB();
                        assert_eq!(space as usize, pointer);
                        CGColorSpaceRelease(space);
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    unsafe {
        assert_eq!(
            corefoundation::api::CFGetRetainCount(pointer as CFTypeRef),
            before
        );
        CGColorSpaceRelease(pointer as CFTypeRef);
    }
}
