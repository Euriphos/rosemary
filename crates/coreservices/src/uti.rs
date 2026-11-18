//! Uniform Type Identifiers: converting between a type identifier and the MIME
//! types and filename extensions that name the same kind of data.
//!
//! Declared tags and Launch Services' dynamic-identifier encoding.

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;

mod dynamic;

/// `kUTTagClassMIMEType` and `kUTTagClassFilenameExtension`, as published by
/// AppKit's string globals - the same characters, which is what is compared.
pub(crate) const MIME_TYPE: &str = "public.mime-type";
pub(crate) const FILENAME_EXTENSION: &str = "public.filename-extension";
pub(crate) const NSPBOARD_TYPE: &str = "com.apple.nspboard-type";

/// Identifier, preferred MIME type, preferred extension.
pub(crate) type Row = (&'static str, &'static str, &'static str);

pub(crate) const TYPES: &[Row] = &[
    ("public.utf8-plain-text", "text/plain;charset=utf-8", "txt"),
    ("public.plain-text", "text/plain", "txt"),
    ("public.html", "text/html", "html"),
    ("public.rtf", "text/rtf", "rtf"),
    ("public.url", "text/uri-list", "url"),
    ("public.png", "image/png", "png"),
    ("public.jpeg", "image/jpeg", "jpeg"),
    ("com.compuserve.gif", "image/gif", "gif"),
    ("public.tiff", "image/tiff", "tiff"),
    ("com.microsoft.bmp", "image/bmp", "bmp"),
    ("public.json", "application/json", "json"),
    ("com.adobe.pdf", "application/pdf", "pdf"),
    ("public.zip-archive", "application/zip", "zip"),
    ("public.vcard", "text/vcard", "vcf"),
];

// CoreTypes declarations from macOS 15.6.1.
const NSPBOARD_TYPES: &[(&str, &[&str], &[&str])] = &[
    (
        "public.vcard",
        &["Apple VCard pasteboard type"],
        &["public.text", "public.contact"],
    ),
    (
        "public.utf8-plain-text",
        &["NSStringPboardType"],
        &["public.plain-text"],
    ),
    (
        "com.apple.cocoa.pasteboard.color",
        &["NSColor pasteboard type"],
        &["public.data"],
    ),
    (
        "com.apple.cocoa.pasteboard.sound",
        &["NSSoundPboardType"],
        &["public.data"],
    ),
    (
        "com.apple.cocoa.pasteboard.character-formatting",
        &["NeXT font pasteboard type"],
        &["public.data"],
    ),
    (
        "com.apple.cocoa.pasteboard.paragraph-formatting",
        &["NeXT ruler pasteboard type"],
        &["public.data"],
    ),
    (
        "com.apple.cocoa.pasteboard.multiple-text-selection",
        &["Apple multiple text selection pasteboard type"],
        &["public.data"],
    ),
    (
        "com.apple.cocoa.pasteboard.find-panel-search-options",
        &["NSFindPanel search options pasteboard type"],
        &["public.data"],
    ),
    (
        "public.utf8-tab-separated-values-text",
        &["NeXT tabular text pasteboard type"],
        &["public.tab-separated-values-text", "public.utf8-plain-text"],
    ),
    (
        "public.rtf",
        &[
            "NeXT Rich Text Format v1.0 pasteboard type",
            "NSRTFPboardType",
        ],
        &["public.text"],
    ),
    (
        "public.html",
        &["Apple HTML pasteboard type"],
        &["public.text"],
    ),
    (
        "public.tiff",
        &["NeXT TIFF v4.0 pasteboard type", "NSTIFFPboardType"],
        &["public.image"],
    ),
    (
        "com.apple.pict",
        &["Apple PICT pasteboard type", "NSPICTPboardType"],
        &["public.image"],
    ),
    (
        "public.png",
        &["Apple PNG pasteboard type"],
        &["public.image"],
    ),
    (
        "com.apple.flat-rtfd",
        &["NeXT RTFD pasteboard type", "NSRTFDPboardType"],
        &["public.data", "public.composite-content"],
    ),
    (
        "com.apple.webarchive",
        &["Apple Web Archive pasteboard type"],
        &["public.data", "public.composite-content"],
    ),
    (
        "com.apple.ink.inktext",
        &["Apple InkText pasteboard type"],
        &["public.data"],
    ),
    (
        "com.adobe.pdf",
        &["Apple PDF pasteboard type"],
        &["public.data", "public.composite-content"],
    ),
    (
        "com.adobe.encapsulated-postscript",
        &[
            "NeXT Encapsulated PostScript v1.2 pasteboard type",
            "NSPostScriptPboardType",
        ],
        &["com.adobe.postscript"],
    ),
];

pub(crate) const DYNAMIC: &str = "dyn.";

pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::base::string_globals(&[
        ("_kUTTagClassFilenameExtension", FILENAME_EXTENSION),
        ("_kUTTagClassMIMEType", MIME_TYPE),
        ("_kUTTagClassNSPboardType", NSPBOARD_TYPE),
        ("_kUTTagClassOSType", "com.apple.ostype"),
        ("_kUTTagClassDeviceModelCode", "com.apple.device-model-code"),
    ])
}

fn read(string: *const c_void) -> Option<String> {
    // SAFETY: a CoreFoundation string or null, by the callers' contracts.
    let s = unsafe { corefoundation::string::as_string(string as CFTypeRef) }?;
    Some(String::from_utf8_lossy(&s.utf8()).into_owned())
}

fn make(text: &str) -> *const c_void {
    corefoundation::string::from_bytes(text.as_bytes(), false)
}

fn column(tag_class: &str) -> Option<fn(&Row) -> &'static str> {
    match tag_class {
        MIME_TYPE => Some(|t| t.1),
        FILENAME_EXTENSION => Some(|t| t.2),
        _ => None,
    }
}

/// The identifier for `tag`, matched case-insensitively, as MIME types and
/// extensions both are. A MIME type's parameters only narrow it.
pub(crate) fn identifier_for(
    tag_class: &str,
    tag: &str,
    conforming_to: Option<&str>,
) -> Option<String> {
    let class = tag_class.to_ascii_lowercase();
    let tag = if crate::uttype::conforms(&class, "public.case-insensitive-text") {
        tag.to_ascii_lowercase()
    } else {
        tag.to_owned()
    };
    let parent = conforming_to.map(str::to_ascii_lowercase);
    // FIXME (ACCURACY): The complete Launch Services registry and its ranking
    // are not modeled by these built-in declarations.
    let found = column(&class)
        .and_then(|of| {
            TYPES.iter().find(|t| of(t) == tag).or_else(|| {
                let bare = tag.split(';').next().unwrap_or_default().trim();
                TYPES.iter().find(|t| of(t) == bare)
            })
        })
        .map(|row| row.0)
        .or_else(|| {
            (class == NSPBOARD_TYPE)
                .then(|| {
                    NSPBOARD_TYPES
                        .iter()
                        .find(|(_, tags, _)| tags.contains(&tag.as_str()))
                        .map(|row| row.0)
                })
                .flatten()
        })
        .filter(|identifier| {
            parent
                .as_deref()
                .is_none_or(|parent| crate::uttype::conforms(identifier, parent))
        });
    Some(found.map_or_else(
        || dynamic::identifier(&class, &tag, parent.as_deref()),
        str::to_owned,
    ))
}

pub(crate) fn tag_for(identifier: &str, tag_class: &str) -> Option<String> {
    let identifier = identifier.to_ascii_lowercase();
    let class = tag_class;
    if identifier.starts_with(DYNAMIC) {
        return dynamic::tag(&identifier, class);
    }
    if class == NSPBOARD_TYPE {
        return NSPBOARD_TYPES
            .iter()
            .find(|row| row.0 == identifier)
            .and_then(|row| row.1.first())
            .map(|tag| (*tag).to_owned());
    }
    let of = column(class)?;
    TYPES
        .iter()
        .find(|row| row.0 == identifier)
        .map(|row| of(row).to_owned())
}

pub(crate) fn parents(identifier: &str) -> Vec<String> {
    if identifier.starts_with(DYNAMIC) {
        return dynamic::parents(identifier);
    }
    NSPBOARD_TYPES
        .iter()
        .find(|row| row.0 == identifier)
        .map_or_else(Vec::new, |row| {
            row.2.iter().map(|p| (*p).to_owned()).collect()
        })
}

pub(crate) fn declares(identifier: &str) -> bool {
    TYPES.iter().any(|row| row.0 == identifier)
        || NSPBOARD_TYPES.iter().any(|row| row.0 == identifier)
}

/// `CFStringRef UTTypeCreatePreferredIdentifierForTag(CFStringRef inTagClass,
/// CFStringRef inTag, CFStringRef inConformingToUTI)`
///
pub unsafe extern "C" fn UTTypeCreatePreferredIdentifierForTag(
    tag_class: *const c_void,
    tag: *const c_void,
    conforming_to: *const c_void,
) -> *const c_void {
    let (Some(class), Some(tag)) = (read(tag_class), read(tag)) else {
        return std::ptr::null();
    };
    let parent = if conforming_to.is_null() {
        None
    } else if let Some(parent) = read(conforming_to) {
        Some(parent)
    } else {
        return std::ptr::null();
    };
    match identifier_for(&class, &tag, parent.as_deref()) {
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
    match tag_for(&id, &class) {
        Some(tag) => make(&tag),
        None => std::ptr::null(),
    }
}

/// `Boolean UTTypeConformsTo(CFStringRef inUTI, CFStringRef inConformsToUTI)`.
pub unsafe extern "C" fn UTTypeConformsTo(identifier: *const c_void, other: *const c_void) -> u8 {
    match (read(identifier), read(other)) {
        (Some(identifier), Some(other)) => crate::uttype::conforms(&identifier, &other) as u8,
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
    fn exported_conformance_accepts_mixed_case_and_dynamic_types() {
        let entry = crate::symbol("UTTypeConformsTo").expect("C API export");
        let conforms: unsafe extern "C" fn(CFTypeRef, CFTypeRef) -> u8 =
            unsafe { std::mem::transmute(entry as usize) };
        let key = |name: &str| corefoundation::base::interned_name(name) as usize as CFTypeRef;
        let parent = key("PUBLIC.IMAGE");
        let dynamic = identifier_for(
            NSPBOARD_TYPE,
            "custom image pasteboard",
            Some("public.image"),
        )
        .expect("dynamic type");
        unsafe {
            assert_eq!(conforms(key("PUBLIC.PNG"), parent), 1);
            assert_eq!(conforms(key(&dynamic.to_ascii_uppercase()), parent), 1);
            assert_eq!(conforms(key("PUBLIC.PNG"), key("public.text")), 0);
            assert_eq!(conforms(std::ptr::null(), parent), 0);
        }
    }

    #[test]
    fn maps_known_mime_types_both_ways() {
        assert_eq!(
            identifier_for(MIME_TYPE, "image/PNG", None).as_deref(),
            Some("public.png")
        );
        assert_eq!(
            identifier_for(MIME_TYPE, "text/plain;charset=utf-8", None).as_deref(),
            Some("public.utf8-plain-text")
        );
        assert_eq!(
            tag_for("public.png", MIME_TYPE).as_deref(),
            Some("image/png")
        );
        assert_eq!(
            tag_for("public.png", FILENAME_EXTENSION).as_deref(),
            Some("png")
        );
    }

    #[test]
    fn an_unknown_tag_round_trips_through_a_dynamic_identifier() {
        let id = identifier_for(MIME_TYPE, "application/x-terraria", None).unwrap();
        assert!(id.starts_with("dyn."));
        assert_eq!(
            tag_for(&id, MIME_TYPE).as_deref(),
            Some("application/x-terraria")
        );
        assert_eq!(tag_for(&id, FILENAME_EXTENSION), None);
        assert!(
            identifier_for("public.bogus", "x", None)
                .unwrap()
                .starts_with("dyn.a")
        );
    }

    #[test]
    fn pasteboard_dynamic_identifier_matches_launch_services() {
        let identifier = identifier_for(
            NSPBOARD_TYPE,
            "WebURLsWithTitlesPboardType",
            Some("public.data"),
        )
        .unwrap();
        assert_eq!(
            identifier,
            "dyn.ah62d4rv4gu8zs3pcnzme2641rf4guzdmsv0gn64uqm10c6xenv61a3k"
        );
        assert_eq!(
            tag_for(&identifier, NSPBOARD_TYPE).as_deref(),
            Some("WebURLsWithTitlesPboardType")
        );
        assert!(crate::uttype::conforms(&identifier, "public.data"));
        assert!(!crate::uttype::conforms(&identifier, "public.directory"));
        assert_eq!(
            identifier_for(NSPBOARD_TYPE, "ABC", Some("public.folder")).as_deref(),
            Some("dyn.ah62d4vv4gu8ycuwd")
        );
    }

    #[test]
    fn pasteboard_tags_preserve_case_and_escaped_utf8() {
        for tag in ["A:b,c=d\\e\0f", "Grüße日本語", "Mixed.Case"] {
            let identifier = identifier_for(NSPBOARD_TYPE, tag, Some("public.text")).unwrap();
            assert_eq!(tag_for(&identifier, NSPBOARD_TYPE).as_deref(), Some(tag));
            assert!(crate::uttype::conforms(&identifier, "public.text"));
            assert!(crate::uttype::conforms(&identifier, "public.data"));
        }
        assert_eq!(
            identifier_for(
                NSPBOARD_TYPE,
                "Apple PNG pasteboard type",
                Some("public.image")
            )
            .as_deref(),
            Some("public.png")
        );
        assert!(
            identifier_for(NSPBOARD_TYPE, "apple png pasteboard type", None)
                .unwrap()
                .starts_with(DYNAMIC)
        );
    }

    #[test]
    fn case_insensitive_tag_classes_follow_the_declared_hierarchy() {
        let class = "public.case-insensitive-text";
        let identifier = identifier_for(class, "Mixed.Case", None).unwrap();
        assert_eq!(tag_for(&identifier, class).as_deref(), Some("mixed.case"));
        assert_eq!(tag_for(&identifier, "PUBLIC.CASE-INSENSITIVE-TEXT"), None);
    }

    #[test]
    fn conformance_hint_excludes_an_incompatible_declared_type() {
        let identifier = identifier_for(MIME_TYPE, "image/png", Some("public.directory")).unwrap();
        assert!(identifier.starts_with(DYNAMIC));
        assert_eq!(
            tag_for(&identifier, MIME_TYPE).as_deref(),
            Some("image/png")
        );
        assert!(crate::uttype::conforms(&identifier, "public.directory"));
        assert!(!crate::uttype::conforms(&identifier, "public.image"));
    }
}
