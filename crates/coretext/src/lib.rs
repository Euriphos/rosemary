#![allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::not_unsafe_ptr_arg_deref
)]

use std::ffi::c_void;
use std::sync::Arc;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::collections::{self, Number};
use foundation::geometry::{NSPoint, NSRect, NSSize};

use chrome::fonts::{self, FaceInfo, LoadedFace};

mod face;
pub use face::CTFontCopyCharacterSet;
mod font_object;
mod localized_name;
use font_object::Kind;

const FONT_NAME_ATTRIBUTE: &str = "NSFontNameAttribute";
const FONT_DISPLAY_NAME_ATTRIBUTE: &str = "NSFontVisibleNameAttribute";
const FONT_FAMILY_NAME_ATTRIBUTE: &str = "NSFontFamilyAttribute";
const FONT_STYLE_NAME_ATTRIBUTE: &str = "NSFontFaceAttribute";
const FONT_SIZE_ATTRIBUTE: &str = "NSFontSizeAttribute";
const FONT_TRAITS_ATTRIBUTE: &str = "NSCTFontTraitsAttribute";
const FONT_URL_ATTRIBUTE: &str = "NSCTFontFileURLAttribute";
const FONT_CASCADE_LIST_ATTRIBUTE: &str = "NSCTFontCascadeListAttribute";
const FONT_LANGUAGES_ATTRIBUTE: &str = "NSCTFontLanguagesAttribute";
const FONT_FORMAT_ATTRIBUTE: &str = "NSCTFontFormatAttribute";
const FONT_FEATURE_SETTINGS_ATTRIBUTE: &str = "NSCTFontFeatureSettingsAttribute";
const FONT_VARIATION_ATTRIBUTE: &str = "NSCTFontVariationAttribute";
const FONT_VARIATION_AXES_ATTRIBUTE: &str = "NSCTFontVariationAxesAttribute";
const FONT_COLLECTION_REMOVE_DUPLICATES_OPTION: &str = "NSCTFontCollectionRemoveDuplicatesOption";

const SYMBOLIC_TRAIT_KEY: &str = "NSCTFontSymbolicTrait";
const WEIGHT_TRAIT_KEY: &str = "NSCTFontWeightTrait";
const WIDTH_TRAIT_KEY: &str = "NSCTFontProportionTrait";
const SLANT_TRAIT_KEY: &str = "NSCTFontSlantTrait";

const COPYRIGHT_NAME_KEY: &str = "CTFontCopyrightName";
const FAMILY_NAME_KEY: &str = "CTFontFamilyName";
const SUBFAMILY_NAME_KEY: &str = "CTFontSubFamilyName";
const UNIQUE_NAME_KEY: &str = "CTFontUniqueName";
const FULL_NAME_KEY: &str = "CTFontFullName";
const VERSION_NAME_KEY: &str = "CTFontVersionName";
const POSTSCRIPT_NAME_KEY: &str = "CTFontPostScriptName";

const ATTRIBUTE_GLOBALS: &[(&str, &str)] = &[
    (
        "_kCTFontManagerRegisteredFontsChangedNotification",
        "CTFontManagerFontChangedNotification",
    ),
    ("_kCTFontCopyrightNameKey", COPYRIGHT_NAME_KEY),
    ("_kCTFontFamilyNameKey", FAMILY_NAME_KEY),
    ("_kCTFontSubFamilyNameKey", SUBFAMILY_NAME_KEY),
    ("_kCTFontStyleNameKey", SUBFAMILY_NAME_KEY),
    ("_kCTFontFullNameKey", FULL_NAME_KEY),
    ("_kCTFontVersionNameKey", VERSION_NAME_KEY),
    // The attributed-string and descriptor keys are shared with AppKit's where
    // both exist, which is how one dictionary serves both frameworks.
    ("_kCTFontAttributeName", "NSFont"),
    ("_kCTFontCascadeListAttribute", FONT_CASCADE_LIST_ATTRIBUTE),
    (
        "_kCTFontCollectionRemoveDuplicatesOption",
        FONT_COLLECTION_REMOVE_DUPLICATES_OPTION,
    ),
    ("_kCTFontDisplayNameAttribute", FONT_DISPLAY_NAME_ATTRIBUTE),
    ("_kCTFontFamilyNameAttribute", FONT_FAMILY_NAME_ATTRIBUTE),
    (
        "_kCTFontFeatureSelectorIdentifierKey",
        "CTFeatureSelectorIdentifier",
    ),
    (
        "_kCTFontFeatureSettingsAttribute",
        FONT_FEATURE_SETTINGS_ATTRIBUTE,
    ),
    (
        "_kCTFontFeatureTypeIdentifierKey",
        "CTFeatureTypeIdentifier",
    ),
    ("_kCTFontFormatAttribute", FONT_FORMAT_ATTRIBUTE),
    ("_kCTFontLanguagesAttribute", FONT_LANGUAGES_ATTRIBUTE),
    ("_kCTFontNameAttribute", FONT_NAME_ATTRIBUTE),
    ("_kCTFontPostScriptNameKey", POSTSCRIPT_NAME_KEY),
    ("_kCTFontSizeAttribute", FONT_SIZE_ATTRIBUTE),
    ("_kCTFontSlantTrait", SLANT_TRAIT_KEY),
    ("_kCTFontStyleNameAttribute", FONT_STYLE_NAME_ATTRIBUTE),
    ("_kCTFontSymbolicTrait", SYMBOLIC_TRAIT_KEY),
    ("_kCTFontTraitsAttribute", FONT_TRAITS_ATTRIBUTE),
    ("_kCTFontURLAttribute", FONT_URL_ATTRIBUTE),
    ("_kCTFontVariationAttribute", FONT_VARIATION_ATTRIBUTE),
    (
        "_kCTFontVariationAxesAttribute",
        FONT_VARIATION_AXES_ATTRIBUTE,
    ),
    (
        "_kCTFontVariationAxisIdentifierKey",
        VARIATION_AXIS_IDENTIFIER,
    ),
    (
        "_kCTFontVariationAxisMinimumValueKey",
        VARIATION_AXIS_MINIMUM,
    ),
    (
        "_kCTFontVariationAxisMaximumValueKey",
        VARIATION_AXIS_MAXIMUM,
    ),
    (
        "_kCTFontVariationAxisDefaultValueKey",
        VARIATION_AXIS_DEFAULT,
    ),
    ("_kCTFontVariationAxisNameKey", VARIATION_AXIS_NAME),
    ("_kCTFontVariationAxisHiddenKey", VARIATION_AXIS_HIDDEN),
    ("_kCTFontUniqueNameKey", UNIQUE_NAME_KEY),
    ("_kCTFontWeightTrait", WEIGHT_TRAIT_KEY),
    ("_kCTFontWidthTrait", WIDTH_TRAIT_KEY),
    ("_kCTForegroundColorAttributeName", "CTForegroundColor"),
    (
        "_kCTForegroundColorFromContextAttributeName",
        "CTForegroundColorFromContext",
    ),
    ("_kCTKernAttributeName", "NSKern"),
    ("_kCTLigatureAttributeName", "NSLigature"),
    ("_kCTParagraphStyleAttributeName", "NSParagraphStyle"),
    ("_kCTUnderlineStyleAttributeName", "NSUnderline"),
    ("_kCTUnderlineColorAttributeName", "CTUnderlineColor"),
    ("_kCTStrokeWidthAttributeName", "NSStrokeWidth"),
    ("_kCTStrokeColorAttributeName", "CTStrokeColor"),
    ("_kCTSuperscriptAttributeName", "NSSuperScript"),
    ("_kCTGlyphInfoAttributeName", "NSGlyphInfo"),
    ("_kCTLanguageAttributeName", "NSLanguage"),
    (
        "_kCTTypesetterOptionForcedEmbeddingLevel",
        "CTTypesetterOptionForcedEmbeddingLevel",
    ),
    ("_kCTVerticalFormsAttributeName", "CTVerticalForms"),
];

/// Where a resolved font's face lives. Private to this runtime, so a guest
/// copying attributes between descriptors carries them along unexamined.
const PATH_KEY: &str = "RosemaryFontFilePath";
const INDEX_KEY: &str = "RosemaryFontFileIndex";
const UI_FONT_KEY: &str = "RosemarySystemUIFont";
const COLLECTION_REMOVE_DUPLICATES_KEY: &str = "RosemaryFontCollectionRemoveDuplicates";

/// A size CoreText uses for a font created with none.
const DEFAULT_SIZE: f64 = 12.0;

const VARIATION_AXIS_IDENTIFIER: &str = "NSCTVariationAxisIdentifier";
const VARIATION_AXIS_MINIMUM: &str = "NSCTVariationAxisMinimumValue";
const VARIATION_AXIS_MAXIMUM: &str = "NSCTVariationAxisMaximumValue";
const VARIATION_AXIS_DEFAULT: &str = "NSCTVariationAxisDefaultValue";
const VARIATION_AXIS_NAME: &str = "NSCTVariationAxisName";
const VARIATION_AXIS_HIDDEN: &str = "NSCTVariationAxisHidden";

/// `CTFontSymbolicTraits` flags.
const ITALIC_TRAIT: u32 = 1 << 0;
const BOLD_TRAIT: u32 = 1 << 1;
const EXPANDED_TRAIT: u32 = 1 << 5;
const CONDENSED_TRAIT: u32 = 1 << 6;
const MONOSPACE_TRAIT: u32 = 1 << 10;
const COLOR_GLYPHS_TRAIT: u32 = 1 << 13;

fn key(text: &'static str) -> CFTypeRef {
    foundation::notification::name_object(text) as CFTypeRef
}

fn type_policy() -> Policy {
    Policy::from_type_callbacks()
}

fn new_dictionary(pairs: &[(CFTypeRef, CFTypeRef)]) -> CFTypeRef {
    collections::new_dictionary(pairs, Policy::from_key_callbacks(), type_policy(), false)
}

fn release(object: CFTypeRef) {
    if !object.is_null() {
        // SAFETY: a reference the caller owns.
        unsafe { corefoundation::api::CFRelease(object) };
    }
}

pub fn get(dictionary: CFTypeRef, name: &'static str) -> CFTypeRef {
    // SAFETY: the input and interned key are live framework objects.
    unsafe { attribute(dictionary, key(name)) }
}

unsafe fn attribute(object: CFTypeRef, key: CFTypeRef) -> CFTypeRef {
    unsafe { collections::dictionary(font_object::attributes(object)) }
        .and_then(|dictionary| dictionary.get(key))
        .unwrap_or(std::ptr::null())
}

fn get_string(dictionary: CFTypeRef, name: &'static str) -> Option<String> {
    let value = get(dictionary, name);
    if value.is_null() {
        return None;
    }
    // SAFETY: font attributes named as strings hold strings.
    let bytes = unsafe { foundation::string::bytes(value as _) };
    String::from_utf8(bytes).ok()
}

fn get_number(dictionary: CFTypeRef, name: &'static str) -> Option<f64> {
    let value = get(dictionary, name);
    // SAFETY: null or an object this runtime allocated.
    unsafe { collections::number(value) }.map(|number| number.as_f64())
}

fn string(text: &str) -> CFTypeRef {
    foundation::string::from_str(text) as CFTypeRef
}

/// CoreText's weight trait, from -1 to 1, as an OpenType weight class.
fn weight_class(weight: f64) -> u16 {
    const STOPS: [(f64, u16); 9] = [
        (-0.8, 100),
        (-0.6, 200),
        (-0.4, 300),
        (0.0, 400),
        (0.23, 500),
        (0.3, 600),
        (0.4, 700),
        (0.56, 800),
        (0.62, 900),
    ];
    STOPS
        .iter()
        .min_by(|a, b| (a.0 - weight).abs().total_cmp(&(b.0 - weight).abs()))
        .map_or(400, |stop| stop.1)
}

/// The inverse of [`weight_class`].
fn weight_trait(class: u16) -> f64 {
    match class {
        0..=150 => -0.8,
        151..=250 => -0.6,
        251..=350 => -0.4,
        351..=450 => 0.0,
        451..=550 => 0.23,
        551..=650 => 0.3,
        651..=750 => 0.4,
        751..=850 => 0.56,
        _ => 0.62,
    }
}

/// CoreText's `kWidthScale` table (`0..=10`, normal = `5`) widened to `f64`.
fn width_trait(class: u16) -> f64 {
    const SCALE: [f32; 11] = [-0.5, -0.4, -0.3, -0.2, -0.1, 0.0, 0.1, 0.2, 0.3, 0.4, 0.5];
    SCALE
        .get(usize::from(class))
        .map_or(0.0, |&value| f64::from(value))
}

fn has_color_glyph_tables(face: &LoadedFace) -> bool {
    let raw = face.face().raw_face();
    [b"sbix", b"CBDT", b"SVG "]
        .iter()
        .any(|tag| raw.table(owned_ttf_parser::Tag::from_bytes(tag)).is_some())
}

fn symbolic_traits(info: &FaceInfo, color_glyphs: bool) -> u32 {
    let mut traits = 0;
    if info.italic {
        traits |= ITALIC_TRAIT;
    }
    if info.weight >= 600 {
        traits |= BOLD_TRAIT;
    }
    let width = width_trait(info.width);
    if width > 0.15 {
        traits |= EXPANDED_TRAIT;
    } else if width < -0.15 {
        traits |= CONDENSED_TRAIT;
    }
    if info.monospace {
        traits |= MONOSPACE_TRAIT;
    }
    if color_glyphs {
        traits |= COLOR_GLYPHS_TRAIT;
    }
    traits
}

/// Language codes for the scripts a face has glyphs for, which is what Qt
/// decides a family's writing systems from.
fn languages(face: &LoadedFace) -> Vec<&'static str> {
    const SAMPLES: [(char, &str); 12] = [
        ('a', "en"),
        ('\u{0431}', "ru"),
        ('\u{03b1}', "el"),
        ('\u{05d0}', "he"),
        ('\u{0639}', "ar"),
        ('\u{0e01}', "th"),
        ('\u{0915}', "hi"),
        ('\u{4e2d}', "zh-Hans"),
        ('\u{7e41}', "zh-Hant"),
        ('\u{3042}', "ja"),
        ('\u{d55c}', "ko"),
        ('\u{1ea1}', "vi"),
    ];
    SAMPLES
        .iter()
        .filter(|(sample, _)| face.face().glyph_index(*sample).is_some())
        .map(|(_, language)| *language)
        .collect()
}

/// A font representing the resolved face at `size`.
pub fn face_attributes(info: &FaceInfo, size: f64) -> CFTypeRef {
    font_object::create(Kind::Font, face_dictionary(info, size))
}

fn face_dictionary(info: &FaceInfo, size: f64) -> CFTypeRef {
    let mut owned = Vec::new();
    let mut own = |object: CFTypeRef| {
        owned.push(object);
        object
    };
    let loaded_face = fonts::load(&info.path, info.index);
    let color_glyphs = loaded_face.as_deref().is_some_and(has_color_glyph_tables);
    let weight = own(collections::new_number(Number::Float(weight_trait(
        info.weight,
    ))));
    let width = own(collections::new_number(Number::Float(width_trait(
        info.width,
    ))));
    let slant = own(collections::new_number(Number::Float(match info.italic {
        true => 0.07,
        false => 0.0,
    })));
    let symbolic = own(collections::new_number(Number::Integer(i64::from(
        symbolic_traits(info, color_glyphs),
    ))));
    let traits = own(new_dictionary(&[
        (key(WEIGHT_TRAIT_KEY), weight),
        (key(WIDTH_TRAIT_KEY), width),
        (key(SLANT_TRAIT_KEY), slant),
        (key(SYMBOLIC_TRAIT_KEY), symbolic),
    ]));
    let postscript = match info.postscript.is_empty() {
        true => format!(
            "{}-{}",
            info.family.replace(' ', ""),
            info.style.replace(' ', "")
        ),
        false => info.postscript.clone(),
    };
    let display_name = match info.style.eq_ignore_ascii_case("regular") || info.style.is_empty() {
        true => info.family.clone(),
        false => format!("{} {}", info.family, info.style),
    };
    let language_list: Vec<CFTypeRef> = loaded_face
        .map(|face| languages(&face).into_iter().map(string).collect())
        .unwrap_or_default();
    let languages = own(collections::new_array(&language_list, type_policy(), false));
    for language in language_list {
        release(language);
    }
    let pairs = [
        (key(FONT_FAMILY_NAME_ATTRIBUTE), own(string(&info.family))),
        (key(FONT_STYLE_NAME_ATTRIBUTE), own(string(&info.style))),
        (key(FONT_NAME_ATTRIBUTE), own(string(&postscript))),
        (key(FONT_DISPLAY_NAME_ATTRIBUTE), own(string(&display_name))),
        (
            key(FONT_SIZE_ATTRIBUTE),
            own(collections::new_number(Number::Float(size))),
        ),
        (key(FONT_TRAITS_ATTRIBUTE), traits),
        (key(FONT_LANGUAGES_ATTRIBUTE), languages),
        (
            key(FONT_URL_ATTRIBUTE),
            own(corefoundation::url::new_file_url(&info.path, false)),
        ),
        (key(PATH_KEY), own(string(&info.path))),
        (
            key(INDEX_KEY),
            own(collections::new_number(Number::Integer(i64::from(
                info.index,
            )))),
        ),
    ];
    let font = new_dictionary(&pairs);
    for object in owned {
        release(object);
    }
    font
}

/// The face a descriptor names: its own file where it has been resolved, and
/// otherwise the best match for its family, weight and slant.
fn resolve(descriptor: CFTypeRef) -> Option<FaceInfo> {
    if let Some(path) = get_string(descriptor, PATH_KEY) {
        let index = get_number(descriptor, INDEX_KEY).unwrap_or(0.0) as u32;
        let family = get_string(descriptor, FONT_FAMILY_NAME_ATTRIBUTE).unwrap_or_default();
        let style = get_string(descriptor, FONT_STYLE_NAME_ATTRIBUTE).unwrap_or_default();
        if let Some(found) = fonts::all_faces()
            .into_iter()
            .find(|face| face.path == path && face.index == index)
        {
            return Some(found);
        }
        return Some(FaceInfo {
            family,
            style,
            postscript: String::new(),
            path,
            index,
            weight: 400,
            width: 5,
            italic: false,
            monospace: false,
        });
    }
    let traits = get(descriptor, FONT_TRAITS_ATTRIBUTE);
    let weight = get_number(traits, WEIGHT_TRAIT_KEY).map_or(400, weight_class);
    let symbolic = get_number(traits, SYMBOLIC_TRAIT_KEY).unwrap_or(0.0) as u32;
    let slant = get_number(traits, SLANT_TRAIT_KEY).unwrap_or(0.0);
    let weight = match symbolic & BOLD_TRAIT != 0 {
        true => weight.max(700),
        false => weight,
    };
    let italic = symbolic & ITALIC_TRAIT != 0 || slant > 0.0;
    let family = get_string(descriptor, FONT_FAMILY_NAME_ATTRIBUTE)
        .or_else(|| get_string(descriptor, FONT_NAME_ATTRIBUTE))
        .unwrap_or_default();
    let style = get_string(descriptor, FONT_STYLE_NAME_ATTRIBUTE);
    if let Some(style) = style
        && let Some(face) = fonts::all_faces().into_iter().find(|face| {
            face.family.eq_ignore_ascii_case(&family) && face.style.eq_ignore_ascii_case(&style)
        })
    {
        return Some(face);
    }
    fonts::resolve(&family, weight, italic)
}

/// A font for `descriptor` at `size`, keeping every attribute the descriptor
/// had that the face does not replace.
fn make_font(descriptor: CFTypeRef, size: f64) -> CFTypeRef {
    let size = match size > 0.0 {
        true => size,
        false => get_number(descriptor, FONT_SIZE_ATTRIBUTE)
            .filter(|size| *size > 0.0)
            .unwrap_or(DEFAULT_SIZE),
    };
    let Some(info) = resolve(descriptor) else {
        // No face at all: the descriptor with its size, so that the font
        // still answers its names.
        let size = collections::new_number(Number::Float(size));
        let overrides = new_dictionary(&[(key(FONT_SIZE_ATTRIBUTE), size)]);
        let font = merged_attributes(descriptor, overrides);
        release(overrides);
        release(size);
        return font_object::create(Kind::Font, font);
    };
    let resolved = face_dictionary(&info, size);
    let font = merged_attributes(descriptor, resolved);
    release(resolved);
    font_object::create(Kind::Font, font)
}

/// Copy `base`'s attributes with `overrides` layered on top.
fn merged_attributes(base: CFTypeRef, overrides: CFTypeRef) -> CFTypeRef {
    let mut pairs = Vec::new();
    for object in [base, overrides] {
        // SAFETY: null or a live framework object.
        if let Some(contents) = unsafe { collections::dictionary(font_object::attributes(object)) }
        {
            pairs.extend(contents.entries().iter().copied());
        }
    }
    new_dictionary(&pairs)
}

pub fn loaded(font: CFTypeRef) -> Option<Arc<LoadedFace>> {
    let path = get_string(font, PATH_KEY)?;
    let index = get_number(font, INDEX_KEY).unwrap_or(0.0) as u32;
    fonts::load(&path, index)
}

pub fn font_size(font: CFTypeRef) -> f64 {
    get_number(font, FONT_SIZE_ATTRIBUTE).unwrap_or(0.0)
}

/// The resolved OpenType weight class of a font, regular when unresolved.
pub fn font_weight_class(font: CFTypeRef) -> u16 {
    let traits = get(font, FONT_TRAITS_ATTRIBUTE);
    get_number(traits, WEIGHT_TRAIT_KEY).map_or(400, weight_class)
}

/// The face a font draws with and its size in points, for text AppKit draws
/// itself.
pub fn face_of(font: CFTypeRef) -> Option<(Arc<LoadedFace>, f64)> {
    if font.is_null() {
        return None;
    }
    Some((loaded(font)?, font_size(font)))
}

/// Points per font unit.
pub fn scale(font: CFTypeRef, face: &LoadedFace) -> f64 {
    font_size(font) / f64::from(face.face().units_per_em().max(1))
}

pub unsafe extern "C" fn CTFontCreateUIFontForLanguage(
    kind: u32,
    size: f64,
    _language: CFTypeRef,
) -> CFTypeRef {
    ui_font(kind, size, 0.0)
}

/// The system UI font closest to CoreText's normalized weight trait.
///
/// This is the path AppKit's `+[NSFont systemFontOfSize:weight:]` uses in this
/// runtime. A zero weight is regular, matching the unweighted CoreText call.
pub fn ui_font(kind: u32, size: f64, weight: f64) -> CFTypeRef {
    // `kCTFontUIFontUserFixedPitch` is 1; every other kind is proportional.
    let family = fonts::default_family(kind == 1).unwrap_or_else(|| "Sans".to_string());
    let name = string(&family);
    let weight = collections::new_number(Number::Float(weight));
    let traits = new_dictionary(&[(key(WEIGHT_TRAIT_KEY), weight)]);
    let descriptor = new_dictionary(&[
        (key(FONT_FAMILY_NAME_ATTRIBUTE), name),
        (key(FONT_TRAITS_ATTRIBUTE), traits),
        (key(UI_FONT_KEY), collections::boolean(true)),
    ]);
    let font = make_font(descriptor, if size > 0.0 { size } else { 13.0 });
    release(descriptor);
    release(traits);
    release(weight);
    release(name);
    font
}

pub unsafe extern "C" fn CTFontCreateWithName(
    name: CFTypeRef,
    size: f64,
    _matrix: *const c_void,
) -> CFTypeRef {
    if name.is_null() {
        return std::ptr::null();
    }
    let descriptor = new_dictionary(&[
        (key(FONT_NAME_ATTRIBUTE), name),
        (key(FONT_FAMILY_NAME_ATTRIBUTE), name),
    ]);
    let font = make_font(descriptor, size);
    release(descriptor);
    font
}

pub unsafe extern "C" fn CTFontCopyFontDescriptor(font: CFTypeRef) -> CFTypeRef {
    let attributes = font_object::attributes(font);
    if unsafe { collections::dictionary(attributes) }.is_none() {
        return std::ptr::null();
    }
    font_object::create(Kind::Descriptor, unsafe {
        corefoundation::api::CFRetain(attributes)
    })
}

/// A graphics font uses the same face as its CoreText font.
pub unsafe extern "C" fn CTFontCopyGraphicsFont(
    font: CFTypeRef,
    attributes: *mut CFTypeRef,
) -> CFTypeRef {
    if font.is_null() {
        return std::ptr::null();
    }
    if !attributes.is_null() {
        // SAFETY: the caller supplied the documented optional output pointer.
        unsafe { attributes.write(CTFontCopyFontDescriptor(font)) };
    }
    unsafe { corefoundation::api::CFRetain(font) }
}

fn copy_string_attribute(font: CFTypeRef, name: &'static str) -> CFTypeRef {
    let value = get(font, name);
    match value.is_null() {
        true => std::ptr::null(),
        // SAFETY: a live attribute value.
        false => unsafe { corefoundation::api::CFRetain(value) },
    }
}

pub unsafe extern "C" fn CTFontCopyName(font: CFTypeRef, name_key: CFTypeRef) -> CFTypeRef {
    if let Some(name) = face::copy_name(font, name_key) {
        return name;
    }
    // A face without the record, or a font with no face: the names the font
    // was described with.
    // On macOS 15 both `_kCTFontSubFamilyNameKey` and `_kCTFontStyleNameKey`
    // hold `"CTFontSubFamilyName"`.
    let wanted = [
        (FAMILY_NAME_KEY, FONT_FAMILY_NAME_ATTRIBUTE),
        (SUBFAMILY_NAME_KEY, FONT_STYLE_NAME_ATTRIBUTE),
        (POSTSCRIPT_NAME_KEY, FONT_NAME_ATTRIBUTE),
        (UNIQUE_NAME_KEY, FONT_NAME_ATTRIBUTE),
        (FULL_NAME_KEY, FONT_DISPLAY_NAME_ATTRIBUTE),
    ];
    for (name, attribute) in wanted {
        // SAFETY: both are strings, or `name_key` is null.
        if !name_key.is_null() && unsafe { corefoundation::api::CFEqual(name_key, key(name)) } != 0
        {
            return copy_string_attribute(font, attribute);
        }
    }
    std::ptr::null()
}

pub unsafe extern "C" fn CTFontCopyFamilyName(font: CFTypeRef) -> CFTypeRef {
    copy_string_attribute(font, FONT_FAMILY_NAME_ATTRIBUTE)
}

pub unsafe extern "C" fn CTFontCopyFullName(font: CFTypeRef) -> CFTypeRef {
    unsafe { CTFontCopyName(font, key(FULL_NAME_KEY)) }
}

pub unsafe extern "C" fn CTFontCopyLocalizedName(
    font: CFTypeRef,
    name_key: CFTypeRef,
    actual_language: *mut CFTypeRef,
) -> CFTypeRef {
    use owned_ttf_parser::name_id;
    if font.is_null() || name_key.is_null() {
        return std::ptr::null();
    }
    let ids: &[u16] = match unsafe { foundation::string::bytes(name_key.cast_mut()) }.as_slice() {
        name if name == FAMILY_NAME_KEY.as_bytes() => {
            &[name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]
        }
        name if name == SUBFAMILY_NAME_KEY.as_bytes() => {
            &[name_id::TYPOGRAPHIC_SUBFAMILY, name_id::SUBFAMILY]
        }
        name if name == POSTSCRIPT_NAME_KEY.as_bytes() => &[name_id::POST_SCRIPT_NAME],
        name if name == UNIQUE_NAME_KEY.as_bytes() => &[name_id::UNIQUE_ID],
        name if name == FULL_NAME_KEY.as_bytes() => &[name_id::FULL_NAME],
        name if name == COPYRIGHT_NAME_KEY.as_bytes() => &[name_id::COPYRIGHT_NOTICE],
        name if name == VERSION_NAME_KEY.as_bytes() => &[name_id::VERSION],
        _ => &[],
    };
    let localized = loaded(font).and_then(|face| {
        localized_name::select(
            face.face(),
            ids,
            &foundation::locale::preferred_language_tag(),
        )
    });
    unsafe {
        copy_localized_value(localized, actual_language, || {
            CTFontCopyName(font, name_key)
        })
    }
}

pub unsafe extern "C" fn CTFontDescriptorCopyLocalizedAttribute(
    descriptor: CFTypeRef,
    attribute: CFTypeRef,
    language: *mut CFTypeRef,
) -> CFTypeRef {
    use owned_ttf_parser::name_id;
    if descriptor.is_null() || attribute.is_null() {
        return std::ptr::null();
    }
    let ids: &[u16] = match unsafe { foundation::string::bytes(attribute.cast_mut()) }.as_slice() {
        name if name == FONT_NAME_ATTRIBUTE.as_bytes() => &[name_id::POST_SCRIPT_NAME],
        name if name == FONT_DISPLAY_NAME_ATTRIBUTE.as_bytes() => &[name_id::FULL_NAME],
        name if name == FONT_FAMILY_NAME_ATTRIBUTE.as_bytes() => {
            &[name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]
        }
        name if name == FONT_STYLE_NAME_ATTRIBUTE.as_bytes() => {
            &[name_id::TYPOGRAPHIC_SUBFAMILY, name_id::SUBFAMILY]
        }
        _ => &[],
    };
    let localized = if ids.is_empty() {
        None
    } else {
        loaded(descriptor)
            .or_else(|| {
                let info = resolve(descriptor)?;
                fonts::load(&info.path, info.index)
            })
            .and_then(|face| {
                localized_name::select(
                    face.face(),
                    ids,
                    &foundation::locale::preferred_language_tag(),
                )
            })
    };
    unsafe {
        copy_localized_value(localized, language, || {
            CTFontDescriptorCopyAttribute(descriptor, attribute)
        })
    }
}

unsafe fn copy_localized_value(
    localized: Option<(String, Option<String>)>,
    language: *mut CFTypeRef,
    fallback: impl FnOnce() -> CFTypeRef,
) -> CFTypeRef {
    let actual = localized
        .as_ref()
        .and_then(|(_, language)| language.as_deref());
    if !language.is_null() {
        // SAFETY: optional caller-provided output, following the copy rule.
        unsafe { language.write(actual.map_or(std::ptr::null(), string)) };
    }
    localized.map_or_else(fallback, |(value, _)| string(&value))
}

pub unsafe extern "C" fn CTFontCopyPostScriptName(font: CFTypeRef) -> CFTypeRef {
    copy_string_attribute(font, FONT_NAME_ATTRIBUTE)
}

pub unsafe extern "C" fn CTFontGetTypeID() -> usize {
    corefoundation::base::type_id(Kind::Font.class())
}

pub unsafe extern "C" fn CTFontDescriptorGetTypeID() -> usize {
    corefoundation::base::type_id(Kind::Descriptor.class())
}

/// Install the toll-free bridged classes before AppKit registers their methods.
pub fn install_font_classes() {
    Kind::Font.class();
    Kind::Descriptor.class();
}

/// The immutable attributes backing a font descriptor, borrowed.
pub fn descriptor_attributes(descriptor: CFTypeRef) -> CFTypeRef {
    font_object::attributes(descriptor)
}

pub unsafe extern "C" fn CTFontDescriptorIsSystemUIFont(descriptor: CFTypeRef) -> bool {
    let flag = get(descriptor, UI_FONT_KEY);
    !flag.is_null() && flag == collections::boolean(true)
}

pub unsafe extern "C" fn CTFontGetSymbolicTraits(font: CFTypeRef) -> u32 {
    let traits = get(font, FONT_TRAITS_ATTRIBUTE);
    get_number(traits, SYMBOLIC_TRAIT_KEY).unwrap_or(0.0) as u32
}

pub unsafe extern "C" fn CTFontGetUnitsPerEm(font: CFTypeRef) -> u32 {
    loaded(font).map_or(1000, |face| u32::from(face.face().units_per_em()))
}

pub unsafe extern "C" fn CTFontGetSize(font: CFTypeRef) -> f64 {
    font_size(font)
}

fn metric(
    font: CFTypeRef,
    read: impl Fn(&owned_ttf_parser::Face<'_>) -> f64,
    fallback: f64,
) -> f64 {
    match loaded(font) {
        Some(face) => read(face.face()) * scale(font, &face),
        None => font_size(font) * fallback,
    }
}

pub unsafe extern "C" fn CTFontGetAscent(font: CFTypeRef) -> f64 {
    metric(font, |face| f64::from(face.ascender()), 0.8)
}

pub unsafe extern "C" fn CTFontGetDescent(font: CFTypeRef) -> f64 {
    metric(font, |face| -f64::from(face.descender()), 0.2)
}

pub unsafe extern "C" fn CTFontGetLeading(font: CFTypeRef) -> f64 {
    metric(font, |face| f64::from(face.line_gap()), 0.0)
}

pub unsafe extern "C" fn CTFontGetCapHeight(font: CFTypeRef) -> f64 {
    metric(
        font,
        |face| f64::from(face.capital_height().unwrap_or(face.ascender() * 7 / 10)),
        0.7,
    )
}

pub unsafe extern "C" fn CTFontGetXHeight(font: CFTypeRef) -> f64 {
    metric(
        font,
        |face| f64::from(face.x_height().unwrap_or(face.ascender() / 2)),
        0.5,
    )
}

pub unsafe extern "C" fn CTFontGetSlantAngle(font: CFTypeRef) -> f64 {
    loaded(font).map_or(0.0, |face| f64::from(face.face().italic_angle()))
}

pub unsafe extern "C" fn CTFontGetUnderlinePosition(font: CFTypeRef) -> f64 {
    metric(
        font,
        |face| f64::from(face.underline_metrics().map_or(-100, |m| m.position)),
        -0.1,
    )
}

pub unsafe extern "C" fn CTFontGetUnderlineThickness(font: CFTypeRef) -> f64 {
    metric(
        font,
        |face| f64::from(face.underline_metrics().map_or(50, |m| m.thickness)),
        0.05,
    )
}

fn rect(left: f64, bottom: f64, right: f64, top: f64) -> NSRect {
    NSRect {
        origin: NSPoint { x: left, y: bottom },
        size: NSSize {
            width: right - left,
            height: top - bottom,
        },
    }
}

pub unsafe extern "C" fn CTFontGetBoundingBox(font: CFTypeRef) -> NSRect {
    match loaded(font) {
        Some(face) => {
            let s = scale(font, &face);
            let b = face.face().global_bounding_box();
            rect(
                f64::from(b.x_min) * s,
                f64::from(b.y_min) * s,
                f64::from(b.x_max) * s,
                f64::from(b.y_max) * s,
            )
        }
        None => {
            let size = font_size(font);
            rect(0.0, size * -0.2, size * 0.6, size * 0.8)
        }
    }
}

pub unsafe extern "C" fn CTFontGetBoundingRectsForGlyphs(
    font: CFTypeRef,
    _orientation: u32,
    glyphs: *const u16,
    bounds: *mut NSRect,
    count: isize,
) -> NSRect {
    let count = count.max(0) as usize;
    let face = loaded(font);
    let mut union: Option<NSRect> = None;
    for at in 0..count {
        let glyph_rect = match (&face, glyphs.is_null()) {
            (Some(face), false) => {
                let s = scale(font, face);
                // SAFETY: the caller supplies `count` glyphs.
                let glyph = unsafe { *glyphs.add(at) };
                face.face()
                    .glyph_bounding_box(owned_ttf_parser::GlyphId(glyph))
                    .map_or(NSRect::default(), |b| {
                        rect(
                            f64::from(b.x_min) * s,
                            f64::from(b.y_min) * s,
                            f64::from(b.x_max) * s,
                            f64::from(b.y_max) * s,
                        )
                    })
            }
            _ => unsafe { CTFontGetBoundingBox(font) },
        };
        if !bounds.is_null() {
            // SAFETY: the caller supplies `count` writable rectangles.
            unsafe { bounds.add(at).write(glyph_rect) };
        }
        union = Some(match union {
            None => glyph_rect,
            Some(u) => rect(
                u.origin.x.min(glyph_rect.origin.x),
                u.origin.y.min(glyph_rect.origin.y),
                (u.origin.x + u.size.width).max(glyph_rect.origin.x + glyph_rect.size.width),
                (u.origin.y + u.size.height).max(glyph_rect.origin.y + glyph_rect.size.height),
            ),
        });
    }
    union.unwrap_or_default()
}

pub unsafe extern "C" fn CTFontGetAdvancesForGlyphs(
    font: CFTypeRef,
    _orientation: u32,
    glyphs: *const u16,
    advances: *mut NSSize,
    count: isize,
) -> f64 {
    let count = count.max(0) as usize;
    let face = loaded(font);
    let mut total = 0.0;
    for at in 0..count {
        let width = match (&face, glyphs.is_null()) {
            (Some(face), false) => {
                // SAFETY: the caller supplies `count` glyphs.
                let glyph = unsafe { *glyphs.add(at) };
                let units = face
                    .face()
                    .glyph_hor_advance(owned_ttf_parser::GlyphId(glyph))
                    .unwrap_or(0);
                f64::from(units) * scale(font, face)
            }
            _ => font_size(font) * 0.6,
        };
        if !advances.is_null() {
            // SAFETY: the caller supplies `count` writable advances.
            unsafe { advances.add(at).write(NSSize { width, height: 0.0 }) };
        }
        total += width;
    }
    total
}

/// Glyphs for UTF-16 characters: a surrogate pair's glyph goes at its first
/// unit and zero at its second, and the answer is whether every character
/// had one.
pub unsafe extern "C" fn CTFontGetGlyphsForCharacters(
    font: CFTypeRef,
    characters: *const u16,
    glyphs: *mut u16,
    count: isize,
) -> u8 {
    let Ok(count) = usize::try_from(count) else {
        return 0;
    };
    if count == 0 {
        return 1;
    }
    if characters.is_null() || glyphs.is_null() {
        return 0;
    }
    // SAFETY: the caller supplies `count` readable characters and writable glyphs.
    let (units, out) = unsafe {
        (
            std::slice::from_raw_parts(characters, count),
            std::slice::from_raw_parts_mut(glyphs, count),
        )
    };
    let Some(face) = loaded(font) else {
        out.copy_from_slice(units);
        return 1;
    };
    let mut complete = true;
    let mut at = 0;
    while at < count {
        let unit = units[at];
        let (character, width) = match (unit, units.get(at + 1)) {
            (0xd800..=0xdbff, Some(&low @ 0xdc00..=0xdfff)) => (
                char::from_u32(
                    0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00),
                ),
                2,
            ),
            _ => (char::from_u32(u32::from(unit)), 1),
        };
        let glyph = character
            .and_then(|character| face.face().glyph_index(character))
            .map_or(0, |glyph| glyph.0);
        complete &= glyph != 0;
        out[at] = glyph;
        if width == 2 {
            out[at + 1] = 0;
        }
        at += width;
    }
    u8::from(complete)
}

pub unsafe extern "C" fn CTFontDescriptorCopyAttribute(
    descriptor: CFTypeRef,
    attribute: CFTypeRef,
) -> CFTypeRef {
    if descriptor.is_null() || attribute.is_null() {
        return std::ptr::null();
    }
    let value = unsafe { self::attribute(descriptor, attribute) };
    if value.is_null() {
        value
    } else {
        unsafe { corefoundation::api::CFRetain(value) }
    }
}

pub unsafe extern "C" fn CTFontCopyAttribute(font: CFTypeRef, attribute: CFTypeRef) -> CFTypeRef {
    unsafe { CTFontDescriptorCopyAttribute(font, attribute) }
}

pub unsafe extern "C" fn CTFontCopyTraits(font: CFTypeRef) -> CFTypeRef {
    let traits = get(font, FONT_TRAITS_ATTRIBUTE);
    match traits.is_null() {
        true => new_dictionary(&[]),
        // SAFETY: a live attribute value.
        false => unsafe { corefoundation::api::CFRetain(traits) },
    }
}

/// Store a snapshot of the given attributes.
pub unsafe extern "C" fn CTFontDescriptorCreateWithAttributes(attributes: CFTypeRef) -> CFTypeRef {
    if unsafe { collections::dictionary(attributes) }.is_none() {
        return std::ptr::null();
    }
    font_object::create(
        Kind::Descriptor,
        merged_attributes(attributes, std::ptr::null()),
    )
}

pub unsafe extern "C" fn CTFontDescriptorCreateMatchingFontDescriptor(
    descriptor: CFTypeRef,
    _mandatory_attributes: CFTypeRef,
) -> CFTypeRef {
    if descriptor.is_null() {
        return std::ptr::null();
    }
    let info = resolve(descriptor);
    match info {
        Some(info) => {
            let size = get_number(descriptor, FONT_SIZE_ATTRIBUTE).unwrap_or(0.0);
            let resolved = face_dictionary(&info, size);
            let merged = merged_attributes(descriptor, resolved);
            release(resolved);
            font_object::create(Kind::Descriptor, merged)
        }
        None => unsafe { CTFontCopyFontDescriptor(descriptor) },
    }
}

/// Every face of the descriptor's family, which is how Qt populates a family;
/// null for a family no font has.
pub unsafe extern "C" fn CTFontDescriptorCreateMatchingFontDescriptors(
    descriptor: CFTypeRef,
    _mandatory_attributes: CFTypeRef,
) -> CFTypeRef {
    if descriptor.is_null() {
        return std::ptr::null();
    }
    if get(descriptor, PATH_KEY).is_null()
        && let Some(family) = get_string(descriptor, FONT_FAMILY_NAME_ATTRIBUTE)
    {
        let style = get_string(descriptor, FONT_STYLE_NAME_ATTRIBUTE);
        let faces: Vec<CFTypeRef> = fonts::all_faces()
            .iter()
            .filter(|face| face.family.eq_ignore_ascii_case(&family))
            .filter(|face| {
                style
                    .as_ref()
                    .is_none_or(|style| face.style.eq_ignore_ascii_case(style))
            })
            .map(|face| font_object::create(Kind::Descriptor, face_dictionary(face, 0.0)))
            .collect();
        if faces.is_empty() {
            return std::ptr::null();
        }
        let array = collections::new_array(&faces, type_policy(), false);
        faces.into_iter().for_each(release);
        return array;
    }
    let matching =
        unsafe { CTFontDescriptorCreateMatchingFontDescriptor(descriptor, std::ptr::null()) };
    let array = collections::new_array(&[matching], type_policy(), false);
    release(matching);
    array
}

pub unsafe extern "C" fn CTFontDescriptorCreateCopyWithAttributes(
    original: CFTypeRef,
    attributes: CFTypeRef,
) -> CFTypeRef {
    if original.is_null() {
        return std::ptr::null();
    }
    font_object::create(Kind::Descriptor, merged_attributes(original, attributes))
}

pub unsafe extern "C" fn CTFontDescriptorCreateWithNameAndSize(
    name: CFTypeRef,
    size: f64,
) -> CFTypeRef {
    if name.is_null() {
        return std::ptr::null();
    }
    let size = collections::new_number(Number::Float(size));
    let descriptor = new_dictionary(&[
        (key(FONT_NAME_ATTRIBUTE), name),
        (key(FONT_SIZE_ATTRIBUTE), size),
    ]);
    release(size);
    font_object::create(Kind::Descriptor, descriptor)
}

pub unsafe extern "C" fn CTFontCreateWithFontDescriptor(
    descriptor: CFTypeRef,
    size: f64,
    _matrix: *const c_void,
) -> CFTypeRef {
    if descriptor.is_null() {
        return std::ptr::null();
    }
    make_font(descriptor, size)
}

/// `CTFontCreateCopyWithSymbolicTraits(CTFontRef, CGFloat size, const
/// CGAffineTransform *, CTFontSymbolicTraits value, CTFontSymbolicTraits
/// mask)`: the face of the same family with the masked traits changed, or
/// null when the family has none, as CoreText answers.
pub unsafe extern "C" fn CTFontCreateCopyWithSymbolicTraits(
    font: CFTypeRef,
    size: f64,
    _matrix: *const c_void,
    value: u32,
    mask: u32,
) -> CFTypeRef {
    if font.is_null() {
        return std::ptr::null();
    }
    let traits = get(font, FONT_TRAITS_ATTRIBUTE);
    let old = get_number(traits, SYMBOLIC_TRAIT_KEY).unwrap_or(0.0) as u32;
    let wanted = (old & !mask) | (value & mask);
    let family = get_string(font, FONT_FAMILY_NAME_ATTRIBUTE).unwrap_or_default();
    let family = string(&family);
    let symbolic = collections::new_number(Number::Integer(i64::from(wanted)));
    let traits = new_dictionary(&[(key(SYMBOLIC_TRAIT_KEY), symbolic)]);
    let descriptor = new_dictionary(&[
        (key(FONT_FAMILY_NAME_ATTRIBUTE), family),
        (key(FONT_TRAITS_ATTRIBUTE), traits),
    ]);
    let size = match size > 0.0 {
        true => size,
        false => font_size(font),
    };
    let found = resolve(descriptor).filter(|face| {
        (wanted & BOLD_TRAIT == 0 || face.weight >= 600)
            && (wanted & ITALIC_TRAIT == 0 || face.italic)
    });
    let made = match found {
        Some(_) => make_font(descriptor, size),
        None => std::ptr::null(),
    };
    for object in [descriptor, traits, symbolic, family] {
        release(object);
    }
    made
}

pub unsafe extern "C" fn CTFontCreateCopyWithAttributes(
    font: CFTypeRef,
    size: f64,
    _matrix: *const c_void,
    attributes: CFTypeRef,
) -> CFTypeRef {
    if font.is_null() {
        return std::ptr::null();
    }
    let merged = merged_attributes(font, attributes);
    let size = match size > 0.0 {
        true => size,
        false => font_size(font),
    };
    let result = make_font(merged, size);
    release(merged);
    result
}

/// A graphics font uses the same face as its CTFont.
pub unsafe extern "C" fn CTFontCreateWithGraphicsFont(
    graphics_font: CFTypeRef,
    size: f64,
    _matrix: *const c_void,
    attributes: CFTypeRef,
) -> CFTypeRef {
    unsafe { CTFontCreateCopyWithAttributes(graphics_font, size, std::ptr::null(), attributes) }
}

/// kCTVersionNumber10_15.
pub unsafe extern "C" fn CTGetCoreTextVersion() -> u32 {
    0x000C_0000
}

/// The raw bytes of one of the face's tables, which Qt's HarfBuzz shapes with.
pub unsafe extern "C" fn CTFontCopyTable(font: CFTypeRef, table: u32, _options: u32) -> CFTypeRef {
    let Some(face) = loaded(font) else {
        return std::ptr::null();
    };
    let tag = owned_ttf_parser::Tag::from_bytes(&table.to_be_bytes());
    match face.face().raw_face().table(tag) {
        Some(bytes) => collections::new_data(bytes.to_vec()),
        None => std::ptr::null(),
    }
}

/// Every sfnt table tag in `font` as raw `uintptr_t` `CTFontTableTag` elements
/// in a `CFArray` with null callbacks, matching `TBaseFont::CopyAvailableTables`
/// (`CGFontCopyTableTags`).
pub unsafe extern "C" fn CTFontCopyAvailableTables(font: CFTypeRef, _options: u32) -> CFTypeRef {
    let Some(face) = loaded(font) else {
        return std::ptr::null();
    };
    let tags: Vec<CFTypeRef> = face
        .face()
        .raw_face()
        .table_records
        .into_iter()
        .map(|record| record.tag.0 as usize as CFTypeRef)
        .collect();
    if tags.is_empty() {
        return std::ptr::null();
    }
    collections::new_array(&tags, Policy::NONE, false)
}

/// Non-default variation coordinates of `font`, or null for a non-variable face,
/// matching `TBaseFont::CopyVariation` and `CreateVariationDictFromGraphicsFont`.
pub unsafe extern "C" fn CTFontCopyVariation(font: CFTypeRef) -> CFTypeRef {
    let explicit = unsafe { CTFontCopyAttribute(font, key(FONT_VARIATION_ATTRIBUTE)) };
    if !explicit.is_null() {
        return explicit;
    }
    let Some(face) = loaded(font) else {
        return std::ptr::null();
    };
    let axes: Vec<_> = face.face().variation_axes().into_iter().collect();
    if axes.is_empty() {
        return std::ptr::null();
    }
    let index = get_number(font, INDEX_KEY).unwrap_or(0.0) as u32;
    let instance_coords = fonts::instance_variations(face.face(), index);
    let mut owned = Vec::new();
    let mut pairs = Vec::new();
    for axis in axes {
        let raw = instance_coords
            .iter()
            .find(|&&(tag, _)| tag == axis.tag.0)
            .map_or(axis.def_value, |&(_, value)| value);
        let rounded = ((f64::from(raw) * 10000.0).round() / 10000.0)
            .clamp(f64::from(axis.min_value), f64::from(axis.max_value));
        if (rounded - f64::from(axis.def_value)).abs() > f64::EPSILON {
            let tag_num = collections::new_number(Number::Integer(i64::from(axis.tag.0)));
            let val_num = collections::new_number(Number::Float(rounded));
            owned.push(tag_num);
            owned.push(val_num);
            pairs.push((tag_num, val_num));
        }
    }
    let dict = new_dictionary(&pairs);
    for obj in owned {
        release(obj);
    }
    dict
}

pub unsafe extern "C" fn CTFontCollectionCreateFromAvailableFonts(options: CFTypeRef) -> CFTypeRef {
    let remove_duplicates = !options.is_null() && {
        let flag = get(options, FONT_COLLECTION_REMOVE_DUPLICATES_OPTION);
        !flag.is_null()
            && (flag == collections::boolean(true)
                || unsafe { collections::number(flag) }.is_some_and(|n| n.as_i64() != 0))
    };
    new_dictionary(&[(
        key(COLLECTION_REMOVE_DUPLICATES_KEY),
        collections::boolean(remove_duplicates),
    )])
}

pub unsafe extern "C" fn CTFontCollectionCreateMatchingFontDescriptors(
    collection: CFTypeRef,
) -> CFTypeRef {
    if collection.is_null() || unsafe { collections::dictionary(collection) }.is_none() {
        return std::ptr::null();
    }
    let remove_duplicates =
        get(collection, COLLECTION_REMOVE_DUPLICATES_KEY) == collections::boolean(true);
    let mut faces = fonts::all_faces();
    if remove_duplicates {
        let mut seen = std::collections::HashSet::new();
        faces.retain(|face| {
            let id = match face.postscript.is_empty() {
                true => format!(
                    "{}|{}",
                    face.family.to_lowercase(),
                    face.style.to_lowercase()
                ),
                false => face.postscript.to_lowercase(),
            };
            seen.insert(id)
        });
    }
    descriptors_for(&faces)
}

/// `CTFontCreateForString(CTFontRef, CFStringRef, CFRange)`: returns `current_font`
/// retained when it covers `range`, or a fallback font at the same point size.
pub unsafe extern "C" fn CTFontCreateForString(
    current_font: CFTypeRef,
    string_ref: CFTypeRef,
    range_location: isize,
    range_length: isize,
) -> CFTypeRef {
    if current_font.is_null() || string_ref.is_null() {
        return std::ptr::null();
    }
    let total = unsafe { corefoundation::api::CFStringGetLength(string_ref) };
    if range_location < 0 || range_length < 0 || range_location.saturating_add(range_length) > total
    {
        return std::ptr::null();
    }
    if range_length == 0 {
        return unsafe { corefoundation::api::CFRetain(current_font) };
    }
    let mut units = vec![0u16; range_length as usize];
    unsafe {
        corefoundation::api::CFStringGetCharacters(
            string_ref,
            range_location,
            range_length,
            units.as_mut_ptr(),
        );
    }
    let chars: Vec<char> = char::decode_utf16(units).flatten().collect();
    let current = loaded(current_font);
    let Some(&missing) = chars.iter().find(|&&ch| {
        current
            .as_ref()
            .is_none_or(|face| face.face().glyph_index(ch).is_none())
    }) else {
        return unsafe { corefoundation::api::CFRetain(current_font) };
    };
    let size = font_size(current_font);
    let size = if size > 0.0 { size } else { DEFAULT_SIZE };
    let all = fonts::all_faces();
    let family = get_string(current_font, FONT_FAMILY_NAME_ATTRIBUTE);
    if let Some(info) = all.iter().find(|face| {
        Some(&face.family) == family.as_ref()
            && fonts::load(&face.path, face.index)
                .is_some_and(|loaded| loaded.face().glyph_index(missing).is_some())
    }) {
        return face_attributes(info, size);
    }
    for preferred in [
        "Noto Sans CJK SC",
        "Noto Sans",
        "DejaVu Sans",
        "Noto Color Emoji",
    ] {
        if let Some(info) = all.iter().find(|face| {
            face.family == preferred
                && fonts::load(&face.path, face.index)
                    .is_some_and(|loaded| loaded.face().glyph_index(missing).is_some())
        }) {
            return face_attributes(info, size);
        }
    }
    if let Some(info) = all.iter().find(|face| {
        fonts::load(&face.path, face.index)
            .is_some_and(|loaded| loaded.face().glyph_index(missing).is_some())
    }) {
        return face_attributes(info, size);
    }
    unsafe { corefoundation::api::CFRetain(current_font) }
}

/// One dictionary per axis of the face's `fvar` table, or null for a face that
/// is not a variable font.
pub unsafe extern "C" fn CTFontCopyVariationAxes(font: CFTypeRef) -> CFTypeRef {
    let Some(face) = loaded(font) else {
        return std::ptr::null();
    };
    let face = face.face();
    let axes: Vec<CFTypeRef> = face
        .variation_axes()
        .into_iter()
        .map(|axis| {
            let name = face
                .names()
                .into_iter()
                .filter(|name| name.name_id == axis.name_id && name.is_unicode())
                .find_map(|name| name.to_string())
                .unwrap_or_default();
            let values = [
                (
                    VARIATION_AXIS_IDENTIFIER,
                    collections::new_number(Number::Integer(i64::from(axis.tag.0))),
                ),
                (
                    VARIATION_AXIS_MINIMUM,
                    collections::new_number(Number::Float(f64::from(axis.min_value))),
                ),
                (
                    VARIATION_AXIS_MAXIMUM,
                    collections::new_number(Number::Float(f64::from(axis.max_value))),
                ),
                (
                    VARIATION_AXIS_DEFAULT,
                    collections::new_number(Number::Float(f64::from(axis.def_value))),
                ),
                (VARIATION_AXIS_NAME, string(&name)),
                // Retained so the one release below covers every value.
                (VARIATION_AXIS_HIDDEN, unsafe {
                    corefoundation::api::CFRetain(collections::boolean(axis.hidden))
                }),
            ];
            let pairs: Vec<_> = values
                .iter()
                .map(|&(name, value)| (key(name), value))
                .collect();
            let axis = new_dictionary(&pairs);
            values.into_iter().for_each(|(_, value)| release(value));
            axis
        })
        .collect();
    if axes.is_empty() {
        return std::ptr::null();
    }
    let array = collections::new_array(&axes, type_policy(), false);
    axes.into_iter().for_each(release);
    array
}

/// Fallback families after the default one, for characters it lacks.
pub unsafe extern "C" fn CTFontCopyDefaultCascadeListForLanguages(
    _font: CFTypeRef,
    _languages: CFTypeRef,
) -> CFTypeRef {
    let mut families: Vec<String> = fonts::default_family(false).into_iter().collect();
    for wanted in [
        "Noto Sans CJK SC",
        "Noto Sans",
        "DejaVu Sans",
        "Noto Color Emoji",
    ] {
        if fonts::all_faces().iter().any(|face| face.family == wanted)
            && !families.iter().any(|family| family == wanted)
        {
            families.push(wanted.to_string());
        }
    }
    let descriptors: Vec<CFTypeRef> = families
        .iter()
        .map(|family| {
            let name = string(family);
            let descriptor = new_dictionary(&[(key(FONT_FAMILY_NAME_ATTRIBUTE), name)]);
            release(name);
            font_object::create(Kind::Descriptor, descriptor)
        })
        .collect();
    let array = collections::new_array(&descriptors, type_policy(), false);
    descriptors.into_iter().for_each(release);
    array
}

pub unsafe extern "C" fn CTFontManagerCopyAvailableFontFamilyNames() -> CFTypeRef {
    let mut families: Vec<String> = fonts::all_faces()
        .into_iter()
        .map(|face| face.family)
        .collect();
    families.sort();
    families.dedup();
    let names: Vec<CFTypeRef> = families.iter().map(|family| string(family)).collect();
    let array = collections::new_array(&names, type_policy(), false);
    names.into_iter().for_each(release);
    array
}

/// `CFArrayRef CTFontManagerCopyAvailablePostScriptNames(void)`.
///
/// AppKit's `-[NSFontManager availableFonts]` caches this array.  CoreText
/// returns each available face's PostScript name once, in case-insensitive
/// display order.
pub unsafe extern "C" fn CTFontManagerCopyAvailablePostScriptNames() -> CFTypeRef {
    let mut names: Vec<String> = fonts::all_faces()
        .into_iter()
        .map(|face| face.postscript)
        .collect();
    names.sort_unstable_by_key(|name| name.to_lowercase());
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    let strings: Vec<CFTypeRef> = names.iter().map(|name| string(name)).collect();
    let array = collections::new_array(&strings, type_policy(), false);
    for string in strings {
        release(string);
    }
    array
}

pub(crate) fn descriptors_for(faces: &[FaceInfo]) -> CFTypeRef {
    if faces.is_empty() {
        return std::ptr::null();
    }
    let descriptors: Vec<CFTypeRef> = faces
        .iter()
        .map(|face| font_object::create(Kind::Descriptor, face_dictionary(face, 0.0)))
        .collect();
    let array = collections::new_array(&descriptors, type_policy(), false);
    descriptors.into_iter().for_each(release);
    array
}

/// Register the faces in a font file and describe them.
pub unsafe extern "C" fn CTFontManagerCreateFontDescriptorsFromURL(url: CFTypeRef) -> CFTypeRef {
    let Some(path) = (unsafe { corefoundation::url::as_url(url) }).and_then(|url| url.file_path())
    else {
        return std::ptr::null();
    };
    // Translated once, here: `register_file` keeps the path in each `FaceInfo`
    // and `fonts::load` reads it again later.
    let path = prefix::ns::host_path(&path);
    descriptors_for(&fonts::register_file(&path.to_string_lossy()))
}

/// Write a font held in memory where the face database can read it, named by
/// its contents so the same font is written once. The path, or `None` when it
/// cannot be written.
pub fn spill_font(bytes: &[u8]) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let directory = std::env::temp_dir().join("rosemary-fonts");
    let _ = std::fs::create_dir_all(&directory);
    let path = directory.join(format!("{:016x}.ttf", hasher.finish()));
    if !path.exists() && std::fs::write(&path, bytes).is_err() {
        return None;
    }
    Some(path.to_string_lossy().into_owned())
}

/// The file and face index a font draws with.
pub fn face_location(font: CFTypeRef) -> Option<(String, u32)> {
    let path = get_string(font, PATH_KEY)?;
    let index = get_number(font, INDEX_KEY).unwrap_or(0.0) as u32;
    Some((path, index))
}

/// As [`CTFontManagerCreateFontDescriptorsFromURL`], for font bytes in memory,
/// which are written to a file so that they load like every other face.
pub unsafe extern "C" fn CTFontManagerCreateFontDescriptorFromData(data: CFTypeRef) -> CFTypeRef {
    // SAFETY: null or an object this runtime allocated.
    let Some(bytes) = (unsafe { collections::data(data) }) else {
        return std::ptr::null();
    };
    let Some(path) = spill_font(bytes) else {
        return std::ptr::null();
    };
    let faces = fonts::register_file(&path);
    let Some(first) = faces.first() else {
        return std::ptr::null();
    };
    font_object::create(Kind::Descriptor, face_dictionary(first, 0.0))
}

exports::exports! {
    functions {
        "CTFontGetTypeID" => CTFontGetTypeID,
        "CTFontDescriptorGetTypeID" => CTFontDescriptorGetTypeID,
        "CTFontDescriptorIsSystemUIFont" => CTFontDescriptorIsSystemUIFont,
        "CTFontCreateUIFontForLanguage" => CTFontCreateUIFontForLanguage,
        "CTFontCreateWithName" => CTFontCreateWithName,
        "CTFontCreateForString" => CTFontCreateForString,
        "CTFontCopyFontDescriptor" => CTFontCopyFontDescriptor,
        "CTFontCopyGraphicsFont" => CTFontCopyGraphicsFont,
        "CTFontCopyName" => CTFontCopyName,
        "CTFontCopyFamilyName" => CTFontCopyFamilyName,
        "CTFontCopyFullName" => CTFontCopyFullName,
        "CTFontCopyLocalizedName" => CTFontCopyLocalizedName,
        "CTFontCopyPostScriptName" => CTFontCopyPostScriptName,
        "CTFontGetSymbolicTraits" => CTFontGetSymbolicTraits,
        "CTFontGetUnitsPerEm" => CTFontGetUnitsPerEm,
        "CTFontGetSize" => CTFontGetSize,
        "CTFontGetAscent" => CTFontGetAscent,
        "CTFontGetDescent" => CTFontGetDescent,
        "CTFontGetLeading" => CTFontGetLeading,
        "CTFontGetCapHeight" => CTFontGetCapHeight,
        "CTFontGetXHeight" => CTFontGetXHeight,
        "CTFontGetSlantAngle" => CTFontGetSlantAngle,
        "CTFontGetUnderlinePosition" => CTFontGetUnderlinePosition,
        "CTFontGetUnderlineThickness" => CTFontGetUnderlineThickness,
        "CTFontGetBoundingBox" => CTFontGetBoundingBox,
        "CTFontGetBoundingRectsForGlyphs" => CTFontGetBoundingRectsForGlyphs,
        "CTFontGetAdvancesForGlyphs" => CTFontGetAdvancesForGlyphs,
        "CTFontGetGlyphsForCharacters" => CTFontGetGlyphsForCharacters,
        "CTFontDescriptorCopyAttribute" => CTFontDescriptorCopyAttribute,
        "CTFontDescriptorCopyLocalizedAttribute" => CTFontDescriptorCopyLocalizedAttribute,
        "CTFontCopyAttribute" => CTFontCopyAttribute,
        "CTFontCopyTraits" => CTFontCopyTraits,
        "CTFontDescriptorCreateWithAttributes" => CTFontDescriptorCreateWithAttributes,
        "CTFontDescriptorCreateMatchingFontDescriptor" => CTFontDescriptorCreateMatchingFontDescriptor,
        "CTFontCreateWithFontDescriptor" => CTFontCreateWithFontDescriptor,
        "CTFontCopyAvailableTables" => CTFontCopyAvailableTables,
        "CTFontCopyCharacterSet" => CTFontCopyCharacterSet,
        "CTFontCopyTable" => CTFontCopyTable,
        "CTFontCopyVariation" => CTFontCopyVariation,
        "CTFontCopyVariationAxes" => CTFontCopyVariationAxes,
        "CTFontCopyDefaultCascadeListForLanguages" => CTFontCopyDefaultCascadeListForLanguages,
        "CTFontCollectionCreateFromAvailableFonts" => CTFontCollectionCreateFromAvailableFonts,
        "CTFontCollectionCreateMatchingFontDescriptors" => CTFontCollectionCreateMatchingFontDescriptors,
        "CTFontManagerCopyAvailableFontFamilyNames" => CTFontManagerCopyAvailableFontFamilyNames,
        "CTFontManagerCopyAvailablePostScriptNames" => CTFontManagerCopyAvailablePostScriptNames,
        "CTFontManagerCreateFontDescriptorsFromURL" => CTFontManagerCreateFontDescriptorsFromURL,
        "CTFontManagerCreateFontDescriptorFromData" => CTFontManagerCreateFontDescriptorFromData,
        "CTFontDescriptorCreateCopyWithAttributes" => CTFontDescriptorCreateCopyWithAttributes,
        "CTFontDescriptorCreateWithNameAndSize" => CTFontDescriptorCreateWithNameAndSize,
        "CTFontDescriptorCreateMatchingFontDescriptors" => CTFontDescriptorCreateMatchingFontDescriptors,
        "CTFontCreateCopyWithAttributes" => CTFontCreateCopyWithAttributes,
        "CTFontCreateCopyWithSymbolicTraits" => CTFontCreateCopyWithSymbolicTraits,
        "CTFontCreateWithGraphicsFont" => CTFontCreateWithGraphicsFont,
        "CTGetCoreTextVersion" => CTGetCoreTextVersion,
    }
}

pub fn data_symbols() -> Vec<(String, u64)> {
    let names: Vec<(&str, &str)> = face::NAME_KEYS
        .iter()
        .filter(|(symbol, _, _)| !ATTRIBUTE_GLOBALS.iter().any(|(known, _)| known == symbol))
        .map(|(symbol, value, _)| (*symbol, *value))
        .collect();
    let mut symbols = corefoundation::base::string_globals(ATTRIBUTE_GLOBALS);
    symbols.extend(corefoundation::base::string_globals(&names));
    symbols
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's default sans-serif font, or `None` on a host with no
    /// fontconfig, where these tests have nothing to read.
    fn default_font(size: f64) -> Option<CFTypeRef> {
        foundation::bootstrap();
        fonts::default_family(false)?;
        // SAFETY: a null language is documented.
        let font = unsafe { CTFontCreateUIFontForLanguage(0, size, std::ptr::null()) };
        loaded(font).is_some().then_some(font)
    }

    #[test]
    fn font_registry_notification_exports_apples_name() {
        let symbols = data_symbols();
        let (_, cell) = symbols
            .iter()
            .find(|(name, _)| name == "_kCTFontManagerRegisteredFontsChangedNotification")
            .expect("published");
        // SAFETY: the exported data symbol is a live cell holding a CFString.
        let object = unsafe { *(*cell as *const CFTypeRef) };
        assert_eq!(
            unsafe { foundation::string::bytes(object.cast_mut().cast()) },
            b"CTFontManagerFontChangedNotification"
        );
    }

    #[test]
    fn available_postscript_names_are_unique_and_sorted() {
        // SAFETY: no arguments and a retained array result.
        let array = unsafe { CTFontManagerCopyAvailablePostScriptNames() };
        let count = unsafe { corefoundation::api::CFArrayGetCount(array) };
        let names: Vec<String> = (0..count)
            .map(|index| {
                let value = unsafe { corefoundation::api::CFArrayGetValueAtIndex(array, index) };
                String::from_utf8_lossy(&unsafe {
                    foundation::string::bytes(value.cast_mut().cast())
                })
                .into_owned()
            })
            .collect();
        assert!(
            names
                .windows(2)
                .all(|pair| { pair[0].to_lowercase() < pair[1].to_lowercase() })
        );
        assert_eq!(
            names.len(),
            names
                .iter()
                .map(|name| name.to_lowercase())
                .collect::<std::collections::HashSet<_>>()
                .len()
        );
        unsafe { corefoundation::api::CFRelease(array) };
    }

    #[test]
    fn weight_traits_round_trip_through_weight_classes() {
        for class in [100, 300, 400, 500, 600, 700, 900] {
            assert_eq!(weight_class(weight_trait(class)), class);
        }
    }

    #[test]
    fn a_font_reads_its_metrics_from_its_face() {
        let Some(font) = default_font(20.0) else {
            return;
        };
        // SAFETY: a live font.
        unsafe {
            assert_eq!(CTFontGetSize(font), 20.0);
            let ascent = CTFontGetAscent(font);
            let descent = CTFontGetDescent(font);
            assert!(ascent > 10.0 && ascent < 30.0, "ascent {ascent}");
            assert!(descent > 0.0 && descent < 10.0, "descent {descent}");
            let descriptor = CTFontCopyFontDescriptor(font);
            assert!(CTFontDescriptorIsSystemUIFont(descriptor));
            let ty = corefoundation::api::CFGetTypeID;
            assert_eq!(ty(font), CTFontGetTypeID());
            assert_eq!(ty(descriptor), CTFontDescriptorGetTypeID());
            assert_ne!(ty(font), ty(descriptor));
            assert_ne!(ty(font), corefoundation::api::CFDictionaryGetTypeID());
            release(descriptor);

            let tables = CTFontCopyAvailableTables(font, 0);
            assert!(!tables.is_null());
            let table_count = corefoundation::api::CFArrayGetCount(tables);
            assert!(table_count > 0);
            let head_tag = u32::from_be_bytes(*b"head") as usize as CFTypeRef;
            let has_head = (0..table_count)
                .any(|at| corefoundation::api::CFArrayGetValueAtIndex(tables, at) == head_tag);
            assert!(has_head);
            release(tables);

            let charset = CTFontCopyCharacterSet(font);
            assert!(!charset.is_null());
            assert_eq!(
                foundation::characterset::CFCharacterSetIsLongCharacterMember(
                    charset.cast_mut().cast(),
                    u32::from(b'A')
                ),
                1
            );
            release(charset);

            let mut lang = std::ptr::null();
            let loc_family = CTFontCopyLocalizedName(font, key(FAMILY_NAME_KEY), &raw mut lang);
            assert!(!loc_family.is_null());
            release(loc_family);
            release(lang);

            let sample = string("Hello");
            let for_str = CTFontCreateForString(font, sample, 0, 5);
            assert!(!for_str.is_null());
            release(for_str);
            release(sample);

            let collection = CTFontCollectionCreateFromAvailableFonts(std::ptr::null());
            let matching = CTFontCollectionCreateMatchingFontDescriptors(collection);
            assert!(!matching.is_null());
            assert!(corefoundation::api::CFArrayGetCount(matching) > 0);
            release(matching);
            release(collection);

            let head = CTFontCopyTable(font, u32::from_be_bytes(*b"head"), 0);
            assert!(!head.is_null());
            release(head);
            release(font);
        }
    }

    #[test]
    fn width_trait_and_attribute_globals_match_macos_coretext() {
        let symbols = data_symbols();
        for (symbol, expected) in [
            ("_kCTFontWidthTrait", b"NSCTFontProportionTrait".as_slice()),
            ("_kCTFontWeightTrait", b"NSCTFontWeightTrait".as_slice()),
            ("_kCTFontSlantTrait", b"NSCTFontSlantTrait".as_slice()),
            ("_kCTFontSymbolicTrait", b"NSCTFontSymbolicTrait".as_slice()),
            (
                "_kCTFontTraitsAttribute",
                b"NSCTFontTraitsAttribute".as_slice(),
            ),
            (
                "_kCTFontDisplayNameAttribute",
                b"NSFontVisibleNameAttribute".as_slice(),
            ),
            (
                "_kCTFontCollectionRemoveDuplicatesOption",
                b"NSCTFontCollectionRemoveDuplicatesOption".as_slice(),
            ),
        ] {
            let (_, cell) = symbols
                .iter()
                .find(|(name, _)| name == symbol)
                .unwrap_or_else(|| panic!("missing {symbol}"));
            let object = unsafe { *(*cell as *const CFTypeRef) };
            assert_eq!(
                unsafe { foundation::string::bytes(object.cast_mut().cast()) },
                expected
            );
        }

        assert_eq!(width_trait(1), f64::from(-0.4f32));
        assert_eq!(width_trait(5), 0.0);
        assert_eq!(width_trait(9), f64::from(0.4f32));
        assert_eq!(width_trait(11), 0.0);

        let mut face = FaceInfo {
            family: "Test".into(),
            style: "Condensed".into(),
            postscript: "Test-Condensed".into(),
            path: "/nonexistent/Test-Condensed.ttf".into(),
            index: 0,
            weight: 400,
            width: 3,
            italic: false,
            monospace: false,
        };
        let attrs = face_attributes(&face, 14.0);
        let traits = unsafe { CTFontCopyTraits(attrs) };
        assert_eq!(
            get_number(traits, WIDTH_TRAIT_KEY),
            Some(f64::from(-0.2f32))
        );
        assert_eq!(
            unsafe { CTFontGetSymbolicTraits(attrs) } & CONDENSED_TRAIT,
            CONDENSED_TRAIT
        );
        release(traits);
        release(attrs);

        face.width = 7;
        assert_eq!(
            symbolic_traits(&face, false) & EXPANDED_TRAIT,
            EXPANDED_TRAIT
        );
    }

    #[test]
    fn descriptor_copy_overrides_original_attributes() {
        foundation::bootstrap();
        let name = string("Fira Mono");
        // SAFETY: all arguments are live Core Foundation objects.
        unsafe {
            let original = CTFontDescriptorCreateWithNameAndSize(name, 12.0);
            let size = collections::new_number(Number::Float(20.0));
            let overrides = new_dictionary(&[(key(FONT_SIZE_ATTRIBUTE), size)]);
            let copy = CTFontDescriptorCreateCopyWithAttributes(original, overrides);
            assert_eq!(CTFontGetSize(copy), 20.0);
            assert_eq!(CTFontGetSize(original), 12.0);
            for object in [copy, overrides, size, original, name] {
                release(object);
            }
        }
    }
}
