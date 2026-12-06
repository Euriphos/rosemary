//! Uniform Type Identifiers: converting between a type identifier and the MIME
//! types and filename extensions that name the same kind of data.
//!
//! Only a table of the common types; Launch Services' database of every
//! installed application's declarations has no counterpart here. A tag the
//! table lacks gets a dynamic identifier, as Apple's does, which converts back
//! to the tag it came from.

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;

pub(crate) mod pasteboard;

pub(crate) use corefoundation::uti::{FILENAME_EXTENSION, MIME_TYPE, identifier_for, tag_for};
pub(crate) const NSPBOARD_TYPE: &str = "com.apple.nspboard-type";

fn read(string: *const c_void) -> Option<String> {
    // SAFETY: a CoreFoundation string or null, by the callers' contracts.
    let s = unsafe { corefoundation::string::as_string(string as CFTypeRef) }?;
    Some(String::from_utf8_lossy(&s.utf8()).into_owned())
}

fn make(text: &str) -> *const c_void {
    corefoundation::string::from_bytes(text.as_bytes(), false)
}

/// `CFStringRef UTTypeCreatePreferredIdentifierForTag(CFStringRef inTagClass,
/// CFStringRef inTag, CFStringRef inConformingToUTI)`
///
/// The legacy pasteboard class preserves tag spelling and the conformance hint.
pub unsafe extern "C" fn UTTypeCreatePreferredIdentifierForTag(
    tag_class: *const c_void,
    tag: *const c_void,
    conforming_to: *const c_void,
) -> *const c_void {
    let (Some(class), Some(tag)) = (read(tag_class), read(tag)) else {
        return std::ptr::null();
    };
    if class.eq_ignore_ascii_case(NSPBOARD_TYPE) {
        return make(&pasteboard::identifier(
            &tag,
            read(conforming_to).as_deref(),
        ));
    }
    match identifier_for(&class, &tag) {
        Some(id) => make(&id),
        None => std::ptr::null(),
    }
}

/// `CFStringRef UTTypeCopyPreferredTagWithClass(CFStringRef inUTI, CFStringRef
/// inTagClass)`, null for a type without a tag of that class.
pub unsafe extern "C" fn UTTypeCopyPreferredTagWithClass(
    identifier: *const c_void,
    tag_class: *const c_void,
) -> *const c_void {
    let (Some(id), Some(class)) = (read(identifier), read(tag_class)) else {
        return std::ptr::null();
    };
    let tag = if class == NSPBOARD_TYPE {
        pasteboard::preferred_tag(&id)
    } else {
        tag_for(&id, &class)
    };
    match tag {
        Some(tag) => make(&tag),
        None => std::ptr::null(),
    }
}

/// `Boolean UTTypeConformsTo(CFStringRef inUTI, CFStringRef inConformsToUTI)`
///
/// Against the declared types' table, so a type only an application declares
/// - which Launch Services would know from that application - conforms only
/// to itself, as on a Mac without that application.
pub unsafe extern "C" fn UTTypeConformsTo(identifier: *const c_void, other: *const c_void) -> u8 {
    match (read(identifier), read(other)) {
        (Some(identifier), Some(other)) => u8::from(crate::uttype::conforms(&identifier, &other)),
        _ => 0,
    }
}

/// What `UTTypeCopyDescription` says of each declared type, as macOS spells it.
const DESCRIPTIONS: &[(&str, &str)] = &[
    ("com.adobe.pdf", "PDF document"),
    ("com.apple.application", "application"),
    ("com.apple.application-bundle", "application"),
    ("com.apple.bundle", "bundle"),
    ("com.apple.framework", "framework"),
    ("com.apple.m4v-video", "Apple MPEG-4 movie"),
    ("com.apple.package", "Package"),
    ("com.apple.quicktime-movie", "QuickTime movie"),
    ("com.compuserve.gif", "GIF image"),
    ("com.microsoft.bmp", "Windows BMP image"),
    ("public.archive", "file archive"),
    ("public.audio", "Audio"),
    ("public.audiovisual-content", "Audiovisual Content"),
    ("public.composite-content", "content"),
    ("public.contact", "contact information"),
    ("public.content", "content"),
    ("public.data", "data"),
    ("public.directory", "directory"),
    ("public.executable", "executable"),
    ("public.file-url", "file URL"),
    ("public.folder", "folder"),
    ("public.html", "HTML text"),
    ("public.image", "image"),
    ("public.item", "item"),
    ("public.jpeg", "JPEG image"),
    ("public.json", "JSON"),
    ("public.movie", "movie"),
    ("public.mp3", "MP3 audio"),
    ("public.mpeg-4", "MPEG-4 movie"),
    ("public.plain-text", "text"),
    ("public.png", "PNG image"),
    ("public.rtf", "rich text (RTF)"),
    ("public.symlink", "symbolic link"),
    ("public.text", "text"),
    ("public.tiff", "TIFF image"),
    ("public.unix-executable", "Unix executable"),
    ("public.url", "URL"),
    ("public.utf8-plain-text", "text"),
    ("public.vcard", "electronic business card"),
    ("public.volume", "volume"),
    ("public.zip-archive", "Zip archive"),
];

/// `CFStringRef UTTypeCopyDescription(CFStringRef inUTI)`, null for a type
/// with no declaration here, as for one Launch Services has none for.
pub unsafe extern "C" fn UTTypeCopyDescription(identifier: *const c_void) -> *const c_void {
    let Some(identifier) = read(identifier) else {
        return std::ptr::null();
    };
    match DESCRIPTIONS.iter().find(|(id, _)| *id == identifier) {
        Some((_, text)) => make(text),
        None => std::ptr::null(),
    }
}

exports::exports! {
    functions {
        "UTTypeConformsTo" => UTTypeConformsTo,
        "UTTypeCopyDescription" => UTTypeCopyDescription,
        "UTTypeCreatePreferredIdentifierForTag" => UTTypeCreatePreferredIdentifierForTag,
        "UTTypeCopyPreferredTagWithClass" => UTTypeCopyPreferredTagWithClass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_pasteboard_tag_crosses_the_c_api_and_round_trips() {
        let name = "_kUTTagClassNSPboardType";
        let cell = crate::data_symbols()
            .into_iter()
            .find_map(|(symbol, cell)| (symbol == name).then_some(cell))
            .expect("CoreServices pasteboard tag class global");
        assert_eq!(crate::data_symbols(), vec![(name.into(), cell)]);
        // SAFETY: this is the owned cell for a CFStringRef data symbol.
        let class = unsafe { *(cell as *const CFTypeRef) };
        assert_eq!(read(class).as_deref(), Some(NSPBOARD_TYPE));
        let parent = make("public.data");
        for (tag, id) in [
            (
                "WebURLsWithTitlesPboardType",
                "dyn.ah62d4rv4gu8zs3pcnzme2641rf4guzdmsv0gn64uqm10c6xenv61a3k",
            ),
            (
                "a:b=c,d\\e\0f",
                "dyn.ah62d4rv4gu80c1b4qmsd4246fvwf21dfpuagq",
            ),
            ("Grüße日本語", "dyn.ah62d4rv4gu8ys60d1xb383tgw8w8rhfq7czm6"),
        ] {
            let tag_object = make(tag);
            // SAFETY: all arguments are live CFStrings; Create and Copy return owned strings.
            unsafe {
                let identifier = UTTypeCreatePreferredIdentifierForTag(class, tag_object, parent);
                assert_eq!(read(identifier).as_deref(), Some(id));
                let retrieved = UTTypeCopyPreferredTagWithClass(identifier, class);
                assert_eq!(read(retrieved).as_deref(), Some(tag));
                for object in [tag_object, identifier, retrieved] {
                    corefoundation::api::CFRelease(object);
                }
            }
        }
        // SAFETY: `parent` is owned by this test, `class` is an immortal exported constant.
        unsafe {
            assert!(
                UTTypeCreatePreferredIdentifierForTag(class, std::ptr::null(), parent).is_null()
            );
            assert!(UTTypeCopyPreferredTagWithClass(std::ptr::null(), class).is_null());
            corefoundation::api::CFRelease(parent);
        }
    }

    #[test]
    fn dynamic_pasteboard_conformance_follows_only_encoded_parents() {
        let class = make(NSPBOARD_TYPE);
        let tag = make("WebURLsWithTitlesPboardType");
        let data = make("public.data");
        let item = make("PUBLIC.ITEM");
        let text = make("public.text");
        let url = make("public.url");
        // SAFETY: all non-null arguments are live owned CFStrings, and the Create results are owned.
        unsafe {
            let parented = UTTypeCreatePreferredIdentifierForTag(class, tag, data);
            let standalone = UTTypeCreatePreferredIdentifierForTag(class, tag, std::ptr::null());
            let alias = UTTypeCreatePreferredIdentifierForTag(class, tag, url);
            assert_eq!(
                read(standalone).as_deref(),
                Some("dyn.agu8zs3pcnzme2641rf4guzdmsv0gn64uqm10c6xenv61a3k")
            );
            assert_eq!(UTTypeConformsTo(parented, data), 1);
            assert_eq!(UTTypeConformsTo(parented, item), 1);
            assert_eq!(UTTypeConformsTo(parented, text), 0);
            assert_eq!(UTTypeConformsTo(standalone, data), 0);
            assert_eq!(UTTypeConformsTo(standalone, item), 0);
            assert_eq!(UTTypeConformsTo(alias, url), 1);
            assert_eq!(UTTypeConformsTo(alias, data), 1);
            for object in [
                class, tag, data, item, text, url, parented, standalone, alias,
            ] {
                corefoundation::api::CFRelease(object);
            }
        }
    }

    #[test]
    fn pasteboard_copy_preserves_native_identifier_and_tag_class_case_rules() {
        let class = make(NSPBOARD_TYPE);
        let upper_class = make("COM.APPLE.NSPBOARD-TYPE");
        let dynamic = pasteboard::identifier("WebURLsWithTitlesPboardType", Some("public.data"));
        let upper = make(&dynamic.to_ascii_uppercase());
        let identifier = make(&dynamic);
        let empty = make(&pasteboard::identifier("", Some("public.data")));
        let pdf = make("COM.ADOBE.PDF");
        // SAFETY: all arguments are live owned CFStrings; Copy returns an owned string.
        unsafe {
            assert!(UTTypeCopyPreferredTagWithClass(identifier, upper_class).is_null());
            assert!(UTTypeCopyPreferredTagWithClass(upper, class).is_null());
            assert!(UTTypeCopyPreferredTagWithClass(empty, class).is_null());
            let tag = UTTypeCopyPreferredTagWithClass(pdf, class);
            assert_eq!(read(tag).as_deref(), Some("Apple PDF pasteboard type"));
            for object in [class, upper_class, identifier, upper, empty, pdf, tag] {
                corefoundation::api::CFRelease(object);
            }
        }
        assert_eq!(
            pasteboard::identifier("Apple PDF pasteboard type", Some("public.data")),
            "com.adobe.pdf"
        );
        assert!(
            pasteboard::identifier("NSPDFPboardType", Some("public.data")).starts_with("dyn.a")
        );
        assert!(
            pasteboard::identifier("Apple URL pasteboard type", Some("public.data"))
                .starts_with("dyn.a")
        );
    }

    #[test]
    fn pasteboard_resolves_coretypes_declarations_and_honors_the_parent() {
        assert_eq!(
            pasteboard::identifier("NSStringPboardType", Some("public.data")),
            "public.utf8-plain-text"
        );
        assert!(
            pasteboard::identifier("NSStringPboardType", Some("public.folder"))
                .starts_with("dyn.a")
        );
        assert_eq!(
            pasteboard::preferred_tag("public.rtf").as_deref(),
            Some("NeXT Rich Text Format v1.0 pasteboard type")
        );
    }
}
