//! The legacy pasteboard tag class in LaunchServices' `dyn.a` format.

use super::NSPBOARD_TYPE;

// System pasteboard declarations, with each declaration's preferred tag first.
const DECLARATIONS: &[(&str, &[&str])] = &[
    ("public.vcard", &["Apple VCard pasteboard type"]),
    ("public.utf8-plain-text", &["NSStringPboardType"]),
    (
        "com.apple.cocoa.pasteboard.color",
        &["NSColor pasteboard type"],
    ),
    ("com.apple.cocoa.pasteboard.sound", &["NSSoundPBoardType"]),
    (
        "com.apple.cocoa.pasteboard.character-formatting",
        &["NeXT font pasteboard type"],
    ),
    (
        "com.apple.cocoa.pasteboard.paragraph-formatting",
        &["NeXT ruler pasteboard type"],
    ),
    (
        "com.apple.cocoa.pasteboard.multiple-text-selection",
        &["Apple multiple text selection pasteboard type"],
    ),
    (
        "com.apple.cocoa.pasteboard.find-panel-search-options",
        &["NSFindPanel search options pasteboard type"],
    ),
    (
        "public.utf8-tab-separated-values-text",
        &["NeXT tabular text pasteboard type"],
    ),
    (
        "public.rtf",
        &[
            "NeXT Rich Text Format v1.0 pasteboard type",
            "NSRTFPboardType",
        ],
    ),
    ("public.html", &["Apple HTML pasteboard type"]),
    ("com.adobe.pdf", &["Apple PDF pasteboard type"]),
    (
        "public.tiff",
        &["NeXT TIFF v4.0 pasteboard type", "NSTIFFPboardType"],
    ),
    (
        "com.apple.pict",
        &["Apple PICT pasteboard type", "NSPICTPboardType"],
    ),
    ("public.png", &["Apple PNG pasteboard type"]),
    (
        "com.apple.flat-rtfd",
        &["NeXT RTFD pasteboard type", "NSRTFDPboardType"],
    ),
    (
        "com.apple.webarchive",
        &["Apple Web Archive pasteboard type"],
    ),
    ("com.apple.ink.inktext", &["Apple InkText pasteboard type"]),
];

// These are wire terms, not UTI declarations. Their indices must not change.
const TERMS: &[&str] = &[
    "UTTypeConformsTo",
    "public.filename-extension",
    "com.apple.ostype",
    "public.mime-type",
    NSPBOARD_TYPE,
    "public.url-scheme",
    "public.data",
    "public.text",
    "public.plain-text",
    "public.utf16-plain-text",
    "com.apple.traditional-mac-plain-text",
    "public.image",
    "public.video",
    "public.audio",
    "public.directory",
    "public.folder",
    "com.apple.package",
    "public.url",
    "public.utf16-external-plain-text",
    "public.content",
    "com.apple.device-model-code",
    "public.bluetooth-vendor-product-id",
];
const ALPHABET: &[u8; 32] = b"abcdefghkmnpqrstuvwxyz0123456789";
const PREFIX: &str = "dyn.a";
const PASTEBOARD_KEY: &[u8] = b"4";

pub(super) fn identifier(tag: &str, parent: Option<&str>) -> String {
    // FIXME (ACCURACY): Only system declarations are modeled, not declarations from installed apps.
    let parent = parent.map(str::to_ascii_lowercase);
    if let Some((id, _)) = DECLARATIONS.iter().find(|(id, tags)| {
        tags.contains(&tag)
            && parent
                .as_deref()
                .is_none_or(|parent| crate::uttype::conforms(id, parent))
    }) {
        return (*id).into();
    }
    let mut payload = Vec::new();
    if let Some(parent) = parent {
        payload.extend_from_slice(b"?0=");
        match TERMS.iter().position(|term| *term == parent) {
            Some(term) => payload.extend_from_slice(format!("{term:X}").as_bytes()),
            None => escape(&mut payload, parent.as_bytes()),
        }
        payload.push(b':');
    }
    payload.extend_from_slice(PASTEBOARD_KEY);
    payload.push(b'=');
    escape(&mut payload, tag.as_bytes());

    let mut identifier = String::from(PREFIX);
    let (mut bits, mut len) = (0u16, 0);
    for byte in payload {
        bits = bits << 8 | u16::from(byte);
        len += 8;
        while len >= 5 {
            len -= 5;
            identifier.push(char::from(ALPHABET[usize::from((bits >> len) & 31)]));
        }
    }
    if len != 0 {
        identifier.push(char::from(ALPHABET[usize::from((bits << (5 - len)) & 31)]));
    }
    identifier
}

fn escape(out: &mut Vec<u8>, bytes: &[u8]) {
    for &byte in bytes {
        if matches!(byte, 0 | b',' | b':' | b'=' | b'\\') {
            out.push(b'\\');
        }
        out.push(byte);
    }
}

fn decode(identifier: &str) -> Option<Vec<u8>> {
    // The dynamic prefix is identified case-insensitively; the codec version is not.
    if !identifier.get(..4)?.eq_ignore_ascii_case("dyn.") {
        return None;
    }
    let alphabet = identifier.get(4..)?.strip_prefix('a')?.bytes();
    if !matches!(alphabet.len() % 8, 0 | 2 | 4 | 5 | 7) {
        return None;
    }
    let mut payload = Vec::new();
    let (mut bits, mut len) = (0u16, 0);
    for byte in alphabet {
        let digit = ALPHABET
            .iter()
            .position(|&b| b == byte.to_ascii_lowercase())?;
        bits = bits << 5 | digit as u16;
        len += 5;
        if len >= 8 {
            len -= 8;
            payload.push((bits >> len) as u8);
        }
    }
    Some(payload)
}

fn component(input: &mut &[u8], separators: &[u8]) -> (Vec<u8>, Option<u8>) {
    let mut value = Vec::new();
    while let Some((&byte, rest)) = input.split_first() {
        *input = rest;
        if separators.contains(&byte) {
            return (value, Some(byte));
        }
        if byte == b'\\'
            && let Some((&literal, rest)) = input.split_first()
        {
            value.push(literal);
            *input = rest;
        } else {
            value.push(byte);
        }
    }
    (value, None)
}

struct Field {
    key: Vec<u8>,
    values: Vec<Vec<u8>>,
}

fn fields(identifier: &str) -> Option<Vec<Field>> {
    let bytes = decode(identifier)?;
    let mut remaining = bytes.as_slice();
    let mut fields = Vec::new();
    while !remaining.is_empty() {
        let (key, separator) = component(&mut remaining, b"=");
        if key.is_empty() || separator.is_none() {
            return None;
        }
        let mut values = Vec::new();
        loop {
            let (value, separator) = component(&mut remaining, b",:");
            if !value.is_empty() {
                values.push(value);
            }
            if separator != Some(b',') {
                break;
            }
        }
        fields.push(Field { key, values });
    }
    Some(fields)
}

fn is_pasteboard(key: &[u8]) -> bool {
    key == PASTEBOARD_KEY || key == NSPBOARD_TYPE.as_bytes()
}

pub(super) fn preferred_tag(identifier: &str) -> Option<String> {
    if let Some((_, tags)) = DECLARATIONS
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(identifier))
    {
        return tags.first().map(|tag| (*tag).into());
    }
    let field = fields(identifier)?
        .into_iter()
        .find(|field| is_pasteboard(&field.key))?;
    String::from_utf8(field.values.into_iter().next()?).ok()
}

/// The explicitly encoded parents of a dynamic pasteboard type. A parentless
/// type has no implicit `public.data` or `public.item` ancestor.
pub(crate) fn parents(identifier: &str) -> Option<Vec<String>> {
    let fields = fields(identifier)?;
    if !fields.iter().any(|field| is_pasteboard(&field.key)) {
        return None;
    }
    let expand = |value: Vec<u8>| {
        let value = String::from_utf8(value).ok()?;
        if value.len() <= 2
            && let Some(term) = usize::from_str_radix(&value, 16)
                .ok()
                .and_then(|i| TERMS.get(i))
        {
            return Some((*term).into());
        }
        Some(value)
    };
    Some(
        fields
            .into_iter()
            .filter(|field| field.key == b"?0" || field.key == b"?UTTypeConformsTo")
            .flat_map(|field| field.values)
            .filter_map(expand)
            .collect(),
    )
}
