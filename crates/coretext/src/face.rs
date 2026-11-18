//! What a font's face says about itself: its tables, characters and names.

use crate::{key, loaded, string};
use corefoundation::base::CFTypeRef;

/// The name keys, as `kCTFont...NameKey` spell them, and the `name` table
/// record each reads.
pub(crate) const NAME_KEYS: &[(&str, &str, u16)] = &[
    ("_kCTFontCopyrightNameKey", crate::COPYRIGHT_NAME_KEY, 0),
    ("_kCTFontFamilyNameKey", crate::FAMILY_NAME_KEY, 1),
    ("_kCTFontSubFamilyNameKey", crate::SUBFAMILY_NAME_KEY, 2),
    ("_kCTFontStyleNameKey", crate::SUBFAMILY_NAME_KEY, 2),
    ("_kCTFontUniqueNameKey", crate::UNIQUE_NAME_KEY, 3),
    ("_kCTFontFullNameKey", crate::FULL_NAME_KEY, 4),
    ("_kCTFontVersionNameKey", crate::VERSION_NAME_KEY, 5),
    ("_kCTFontPostScriptNameKey", crate::POSTSCRIPT_NAME_KEY, 6),
    ("_kCTFontTrademarkNameKey", "CTFontTrademarkNameKey", 7),
    (
        "_kCTFontManufacturerNameKey",
        "CTFontManufacturerNameKey",
        8,
    ),
    ("_kCTFontDesignerNameKey", "CTFontDesignerNameKey", 9),
    ("_kCTFontDescriptionNameKey", "CTFontDescriptionNameKey", 10),
    ("_kCTFontVendorURLNameKey", "CTFontVendorURLNameKey", 11),
    ("_kCTFontDesignerURLNameKey", "CTFontDesignerURLNameKey", 12),
    ("_kCTFontLicenseNameKey", "CTFontLicenseNameKey", 13),
    ("_kCTFontLicenseURLNameKey", "CTFontLicenseURLNameKey", 14),
    ("_kCTFontSampleTextNameKey", "CTFontSampleTextNameKey", 19),
    (
        "_kCTFontPostScriptCIDNameKey",
        "CTFontPostScriptCIDNameKey",
        20,
    ),
];

/// The `name` record `key` reads, or `None` for a key that is not a name key.
fn name_id(name_key: CFTypeRef) -> Option<u16> {
    if name_key.is_null() {
        return None;
    }
    NAME_KEYS
        .iter()
        // SAFETY: both are strings.
        .find(|(_, value, _)| unsafe { corefoundation::api::CFEqual(name_key, key(value)) } != 0)
        .map(|(_, _, id)| *id)
}

/// Record `id` of `font`'s `name` table, US English first.
pub(crate) fn name_record(font: CFTypeRef, id: u16) -> Option<String> {
    let face = loaded(font)?;
    let names = face.face().names();
    let readable = || {
        names
            .into_iter()
            .filter(|name| name.name_id == id && name.is_unicode())
    };
    readable()
        .find(|name| name.language() == owned_ttf_parser::Language::English_UnitedStates)
        .or_else(|| readable().next())
        .and_then(|name| name.to_string())
}

/// A name of `font`, from its `name` table where it has the record.
pub(crate) fn copy_name(font: CFTypeRef, name_key: CFTypeRef) -> Option<CFTypeRef> {
    let id = name_id(name_key)?;
    name_record(font, id).map(|name| string(&name))
}

/// `CFCharacterSetRef CTFontCopyCharacterSet(CTFontRef)`: every character the
/// face's Unicode character maps give a glyph.
pub unsafe extern "C" fn CTFontCopyCharacterSet(font: CFTypeRef) -> CFTypeRef {
    let Some(face) = loaded(font) else {
        return std::ptr::null();
    };
    let mut characters = Vec::new();
    if let Some(cmap) = face.face().tables().cmap {
        for subtable in cmap.subtables {
            if !subtable.is_unicode() {
                continue;
            }
            subtable.codepoints(|c| {
                if subtable.glyph_index(c).is_some_and(|glyph| glyph.0 != 0) {
                    characters.push(c);
                }
            });
        }
    }
    characters.sort_unstable();
    characters.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for c in characters {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == c => *last = c,
            _ => ranges.push((c, c)),
        }
    }
    foundation::characterset::create_with_ranges(ranges) as CFTypeRef
}
