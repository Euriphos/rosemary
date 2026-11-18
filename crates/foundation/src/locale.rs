use objc::object::Id;
use objc::sel::Sel;
use std::ffi::{CStr, CString, c_char, c_void};

use crate::define::{class_methods, methods};

/// The locale name this process runs under, as `language_REGION`.
fn posix() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
        .unwrap_or_default()
}

/// A locale name split into an ISO 639 language and an ISO 3166 country.
///
/// The encoding suffix and the `@modifier` are dropped: `en_US.UTF-8` and
/// `en_US` name the same language and the same country, and nothing here asks
/// anything else. A name with no country - or none at all, which is what the
/// `C` locale and an unset environment amount to - is `en_US`, because a
/// program uses this to pick a localisation and there has to be one.
fn split(name: &str) -> (String, String) {
    let base = name.split(['.', '@']).next().unwrap_or_default();
    let mut parts = base.split(['_', '-']);
    let language = parts.next().filter(|p| !p.is_empty()).unwrap_or("en");
    let country = parts.next().filter(|p| !p.is_empty()).unwrap_or("US");
    (language.to_ascii_lowercase(), country.to_ascii_uppercase())
}

pub(crate) fn language() -> String {
    split(&posix()).0
}

fn country() -> String {
    split(&posix()).1
}

/// The ISO 3166 country this locale names, for a caller deriving a fact about
/// the place rather than reading a preference.
pub(crate) fn country_code() -> String {
    country()
}

/// The ISO 3166 country a specific `NSLocale` instance names.
pub(crate) fn country_of(object: Id) -> String {
    unsafe { locale_of(object) }
        .country
        .clone()
        .unwrap_or_default()
}

/// Whether this locale's language is English.
///
/// The question `crate::formatter` asks before publishing an English month name:
/// a caller told "September" for a French locale has been given a wrong answer it
/// cannot detect, where one told nothing falls back to its own CLDR tables. See
/// that module's note.
pub(crate) fn is_english() -> bool {
    language() == "en"
}

/// The preferred guest locale as a BCP 47 language tag.
pub fn preferred_language_tag() -> String {
    format!("{}-{}", language(), country())
}

/// The identifiers this runtime can answer for.
///
/// FIXME (ACCURACY): Apple lists every locale ICU has data for. There is no
/// locale database here, so this is the current locale and the system one.
fn available_identifiers() -> Vec<String> {
    let mut names = vec![identifier()];
    if names[0] != "en_US" {
        names.push("en_US".to_string());
    }
    names
}

/// The language tags a bundle should be localized for, most preferred first.
pub(crate) fn preferred_tags() -> Vec<String> {
    vec![preferred_language_tag()]
}

/// `language_REGION`, the identifier `-localeIdentifier` answers with.
fn identifier() -> String {
    format!("{}_{}", language(), country())
}

/// What one locale object names.
struct Locale {
    /// As it was given, which is what `-localeIdentifier` answers.
    identifier: String,
    language: String,
    country: Option<String>,
}

impl Locale {
    /// The environment's, which is the current locale.
    fn current() -> Self {
        Self {
            identifier: identifier(),
            language: language(),
            country: Some(country()),
        }
    }

    /// The locale an identifier such as `en_US_POSIX`, `zh-Hant-TW` or `fr`
    /// names: a language, then an optional four-letter script, then an
    /// optional region. Keywords after `@` and variants are not components
    /// this answers.
    fn named(identifier: &str) -> Self {
        let base = identifier.split('@').next().unwrap_or_default();
        let mut parts = base.split(['_', '-']).filter(|p| !p.is_empty()).peekable();
        let language = parts.next().unwrap_or_default().to_ascii_lowercase();
        if parts
            .peek()
            .is_some_and(|p| p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            parts.next();
        }
        let country = parts
            .next()
            .filter(|p| {
                (p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(str::to_ascii_uppercase);
        Self {
            identifier: identifier.to_string(),
            language,
            country,
        }
    }

    /// Every country but three uses the metric system.
    // FIXME (ACCURACY): a locale with no region is taken as metric, where
    // Apple first infers the likely region from the language.
    fn uses_metric(&self) -> bool {
        !matches!(self.country.as_deref(), Some("US" | "LR" | "MM"))
    }

    /// The value of one component, or `None` for a key there is no value for.
    ///
    /// The separators, the currency and the calendar are deliberately absent:
    /// they are locale *data*, which lives in CLDR, and this tree carries none
    /// of it. A decimal separator invented as `.` would be wrong for every
    /// locale that uses `,` and a caller could not tell - where a nil is the
    /// documented answer for a component a locale has no value for.
    fn component(&self, key: &[u8]) -> Option<String> {
        Some(match key {
            b"kCFLocaleIdentifier" => self.identifier.clone(),
            b"kCFLocaleLanguageCode" => self.language.clone(),
            b"kCFLocaleCountryCode" => self.country.clone()?,
            b"kCFLocaleMeasurementSystem" => match self.uses_metric() {
                true => "Metric".to_string(),
                false => "U.S.".to_string(),
            },
            _ => return None,
        })
    }
}

fn locale_class() -> &'static objc::class::Class {
    objc::class::lookup(c"NSLocale").expect("NSLocale is registered")
}

/// The locale `receiver` names, or the current one for something that is not
/// a locale this crate made.
///
/// # Safety
///
/// `receiver` must be null or an object this runtime allocated.
unsafe fn locale_of<'a>(receiver: Id) -> &'a Locale {
    // SAFETY: the caller's guarantee; the shared locale is always one.
    unsafe { crate::boxed::contents::<Locale>(receiver, locale_class()) }
        .map(|l| &*l)
        .unwrap_or_else(|| unsafe {
            crate::boxed::contents::<Locale>(shared(), locale_class()).expect("a locale")
        })
}

/// A new locale for `identifier`, owned by the caller.
fn new_named(identifier: Id) -> Id {
    // SAFETY: a string, which the callers have checked is not nil.
    let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(identifier) }).into_owned();
    crate::boxed::make(locale_class(), Locale::named(&text))
}

/// The current locale, which every spelling of "the locale" returns.
///
/// The current locale, the system locale and the autoupdating one are the same
/// object here: Apple's differ by whether the user's preferences are applied on
/// top of the raw ones, and this host has no preferences database - the
/// environment is the only answer it has, so there is nothing for them to
/// disagree about.
static CURRENT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

fn shared() -> Id {
    *CURRENT.get_or_init(|| {
        crate::bootstrap();
        let locale = crate::boxed::make(locale_class(), Locale::current());
        // Retained forever: a singleton a guest can release is one it can make
        // dangle by releasing what it never owned.
        objc::arc::make_immortal(locale);
        locale as usize
    }) as Id
}

unsafe extern "C" fn current_locale(_class: Id, _sel: Sel) -> Id {
    shared()
}

/// `+preferredLanguages`, which is the one language this process has.
///
/// One element rather than a guessed-at fallback chain: a program walks the
/// list looking for a localisation it has, and an invented second entry would
/// send it to a language the user never asked for.
unsafe extern "C" fn preferred_languages(_class: Id, _sel: Sel) -> Id {
    // SAFETY: a fresh object this call owns.
    unsafe { corefoundation::api::CFAutorelease(preferred_languages_array()) as Id }
}

type GetIsoLanguages = unsafe extern "C" fn() -> *const *const c_char;
type GetCharacterOrientation = unsafe extern "C" fn(*const c_char, *mut i32) -> i32;

/// Look up a C entry point in the bundled or host `libicuuc`.
///
/// ICU renames exported C symbols with its major version on Linux.  Rosemary's
/// bundle carries a versioned `libicuuc`, so both the soname and symbol suffix
/// are discovered once instead of baking the current package's major into the
/// Foundation API.
fn icu_symbol(symbol_base: &str) -> Option<usize> {
    static HANDLE: std::sync::OnceLock<Option<(usize, Option<u32>)>> = std::sync::OnceLock::new();
    let &(handle, suffix) = HANDLE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            let mut sonames = vec!["/usr/lib/libicucore.A.dylib".to_string()];
            #[cfg(not(target_os = "macos"))]
            let mut sonames = vec!["libicuuc.so".to_string()];
            sonames.extend((40..=160).rev().map(|major| format!("libicuuc.so.{major}")));
            for soname in sonames {
                let Ok(soname) = CString::new(soname) else {
                    continue;
                };
                // SAFETY: a NUL-terminated soname, and successful handles are kept
                // open for the process because cached functions point into it.
                let handle =
                    unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                if handle.is_null() {
                    continue;
                }
                let unversioned = c"uloc_getISOLanguages";
                // SAFETY: a live library handle and a NUL-terminated symbol.
                if !unsafe { libc::dlsym(handle, unversioned.as_ptr()) }.is_null() {
                    return Some((handle as usize, None));
                }
                for major in (40..=160).rev() {
                    let Ok(name) = CString::new(format!("uloc_getISOLanguages_{major}")) else {
                        continue;
                    };
                    // SAFETY: as above.
                    if !unsafe { libc::dlsym(handle, name.as_ptr()) }.is_null() {
                        return Some((handle as usize, Some(major)));
                    }
                }
                // SAFETY: no cached address points into this unsuccessful handle.
                unsafe { libc::dlclose(handle) };
            }
            None
        })
        .as_ref()?;
    let name = match suffix {
        Some(major) => CString::new(format!("{symbol_base}_{major}")).ok()?,
        None => CString::new(symbol_base).ok()?,
    };
    // SAFETY: `handle` stays open for the lifetime of the process.
    let found = unsafe { libc::dlsym(handle as *mut c_void, name.as_ptr()) };
    (!found.is_null()).then_some(found as usize)
}

/// The host ICU entry Apple Foundation uses for this same list.
fn iso_language_entry() -> Option<GetIsoLanguages> {
    static ENTRY: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let address = *ENTRY.get_or_init(|| icu_symbol("uloc_getISOLanguages"));
    // SAFETY: the resolver only stores this function's exact ICU entry.
    address.map(|address| unsafe {
        std::mem::transmute::<*mut c_void, GetIsoLanguages>(address as *mut c_void)
    })
}

fn character_orientation_entry() -> Option<GetCharacterOrientation> {
    static ENTRY: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let address = *ENTRY.get_or_init(|| icu_symbol("uloc_getCharacterOrientation"));
    // SAFETY: the resolver only stores `uloc_getCharacterOrientation`.
    address.map(|address| unsafe {
        std::mem::transmute::<*mut c_void, GetCharacterOrientation>(address as *mut c_void)
    })
}

/// Resolve an OpenType Windows name record's language through ICU.
pub fn locale_for_windows_lcid(lcid: u16) -> Option<String> {
    type GetLocale = unsafe extern "C" fn(u32, *mut c_char, i32, *mut i32) -> i32;
    static ENTRY: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let address = (*ENTRY.get_or_init(|| icu_symbol("uloc_getLocaleForLCID")))?;
    // SAFETY: the resolver stored this exact ICU entry point.
    let get: GetLocale = unsafe { std::mem::transmute(address) };
    let mut buffer = [0u8; 128];
    let mut error = 0;
    let length = unsafe {
        get(
            u32::from(lcid),
            buffer.as_mut_ptr().cast(),
            buffer.len() as i32,
            &mut error,
        )
    };
    if error > 0 || length <= 0 {
        return None;
    }
    let identifier = std::str::from_utf8(buffer.get(..length as usize)?).ok()?;
    Some(identifier.replace('_', "-"))
}

/// `NSLocaleLanguageDirection` / `CFLocaleLanguageDirection`.
mod language_direction {
    pub const UNKNOWN: usize = 0;
    pub const LEFT_TO_RIGHT: usize = 1;
    pub const RIGHT_TO_LEFT: usize = 2;
    /// Maximum ICU `ULayoutType` value mapped to `1..=4` in Foundation
    /// (`Locale.Language.characterDirection.getter`: `ULOC_LAYOUT_BTT == 3`).
    pub const MAX_ICU_LAYOUT: u32 = 3;
}

/// Canonicalize a locale or language string to BCP 47 form, matching
/// `CFLocaleCreateCanonicalLanguageIdentifierFromString`.
fn canonical_language_identifier(raw: &str) -> String {
    let (before_at, keyword_part) = match raw.split_once('@') {
        Some((head, tail)) => (head, Some(tail.replace(' ', ""))),
        None => (raw, None),
    };
    let base = before_at.split('.').next().unwrap_or_default().trim();
    if base.is_empty() {
        return String::new();
    }
    let normalized = match base {
        "aa_SAAHO" => "ssy".to_string(),
        "no_BOKMAL" => "nb".to_string(),
        "no_NYNORSK" => "nn".to_string(),
        _ => {
            let parts: Vec<&str> = base
                .split(['_', '-'])
                .filter(|part| !part.is_empty())
                .collect();
            let mut out = String::new();
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    out.push('-');
                }
                if index == 0 {
                    out.push_str(&part.to_ascii_lowercase());
                } else if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
                    let mut chars = part.chars();
                    if let Some(first) = chars.next() {
                        out.push(first.to_ascii_uppercase());
                        out.push_str(&chars.as_str().to_ascii_lowercase());
                    }
                } else if (part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()))
                    || (part.len() == 3 && part.chars().all(|c| c.is_ascii_digit()))
                {
                    out.push_str(&part.to_ascii_uppercase());
                } else {
                    out.push_str(part);
                }
            }
            out
        }
    };
    match keyword_part {
        Some(kw) if !kw.is_empty() => format!("{normalized}@{kw}"),
        _ => normalized,
    }
}

/// Character direction for `iso_lang_code`, matching Apple Foundation's
/// `uloc_getCharacterOrientation` + 1 mapping (`0x2677a0`).
fn character_direction_for_language(iso_lang_code: &str) -> usize {
    let trimmed = iso_lang_code.trim();
    if trimmed.is_empty() {
        return language_direction::UNKNOWN;
    }
    if let Some(entry) = character_orientation_entry()
        && let Ok(c_str) = CString::new(trimmed.replace('-', "_"))
    {
        let mut status: i32 = 0;
        // SAFETY: `c_str` is a NUL-terminated locale ID and `status` is writable.
        let layout = unsafe { entry(c_str.as_ptr(), &mut status) };
        if status <= 0 && layout >= 0 && (layout as u32) <= language_direction::MAX_ICU_LAYOUT {
            return (layout as usize) + 1;
        }
        return language_direction::UNKNOWN;
    }
    const RTL_LANGUAGES: &[&str] = &[
        "ar", "arc", "ckb", "dv", "fa", "he", "iw", "khw", "ks", "nqo", "ps", "sd", "syc", "syr",
        "ug", "ur", "yi", "ji",
    ];
    let primary = trimmed
        .split(['_', '-', '.', '@'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match RTL_LANGUAGES.contains(&primary.as_str()) {
        true => language_direction::RIGHT_TO_LEFT,
        false => language_direction::LEFT_TO_RIGHT,
    }
}

unsafe extern "C" fn canonical_language_identifier_from_string(
    _class: Id,
    _sel: Sel,
    string: Id,
) -> Id {
    if string.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `string` is a live `NSString`.
    let raw = String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned();
    autoreleased(&canonical_language_identifier(&raw))
}

unsafe extern "C" fn character_direction_for_language_objc(
    _class: Id,
    _sel: Sel,
    iso_lang: Id,
) -> usize {
    if iso_lang.is_null() {
        return language_direction::UNKNOWN;
    }
    // SAFETY: `iso_lang` is a live `NSString`.
    let raw = String::from_utf8_lossy(&unsafe { crate::string::bytes(iso_lang) }).into_owned();
    character_direction_for_language(&raw)
}

fn iso_language_strings() -> Option<Vec<String>> {
    let entry = iso_language_entry()?;
    // SAFETY: the ICU function takes no arguments and returns a static,
    // null-terminated table of static C strings.
    let table = unsafe { entry() };
    if table.is_null() {
        return None;
    }
    let mut languages = Vec::new();
    for index in 0..4096 {
        // SAFETY: ICU promises a null-terminated pointer table.  The generous
        // bound keeps a corrupted provider from walking arbitrary memory.
        let language = unsafe { *table.add(index) };
        if language.is_null() {
            return Some(languages);
        }
        // SAFETY: each table entry is a NUL-terminated ICU language code.
        languages.push(
            unsafe { CStr::from_ptr(language) }
                .to_string_lossy()
                .into_owned(),
        );
    }
    None
}

/// The cached NSArray built from ICU's null-terminated ISO language table.
///
/// Apple implements `+[NSLocale ISOLanguageCodes]` by forwarding to the
/// Foundation `_isoLanguageCodes` cache, whose initializer performs this same
/// ICU walk.  The array is immortal because this is a borrowed class-method
/// result rather than a Create/Copy result.
fn iso_language_codes_array() -> Id {
    static CODES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CODES.get_or_init(|| {
        let languages = iso_language_strings().unwrap_or_else(|| {
            objc::fail!("+[NSLocale ISOLanguageCodes]: bundled ICU has no uloc_getISOLanguages")
        });
        let strings: Vec<corefoundation::base::CFTypeRef> = languages
            .iter()
            .map(|language| crate::string::from_str(language) as corefoundation::base::CFTypeRef)
            .collect();
        let array = corefoundation::collections::new_array(
            &strings,
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        for string in strings {
            // SAFETY: fresh strings now retained by the array.
            unsafe { corefoundation::api::CFRelease(string) };
        }
        objc::arc::make_immortal(array as Id);
        array as usize
    }) as Id
}

unsafe extern "C" fn iso_language_codes(_class: Id, _sel: Sel) -> Id {
    iso_language_codes_array()
}

/// The array [`preferred_languages`] answers, with one reference the caller owns.
fn preferred_languages_array() -> corefoundation::base::CFTypeRef {
    let tag = crate::string::from_str(&preferred_language_tag());
    let array = corefoundation::collections::new_array(
        &[tag as corefoundation::base::CFTypeRef],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: a fresh object this call owns, now held by the array.
    unsafe { corefoundation::api::CFRelease(tag as corefoundation::base::CFTypeRef) };
    array
}

/// `+localeWithLocaleIdentifier:`.
unsafe extern "C" fn locale_with_identifier(_class: Id, _sel: Sel, identifier: Id) -> Id {
    if identifier.is_null() {
        return std::ptr::null_mut();
    }
    objc::arc::autorelease(new_named(identifier))
}

/// `-initWithLocaleIdentifier:`.
unsafe extern "C" fn init_with_identifier(receiver: Id, _sel: Sel, identifier: Id) -> Id {
    if identifier.is_null() {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    }
    // SAFETY: a string.
    let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(identifier) }).into_owned();
    // SAFETY: an `NSLocale` from `+alloc`.
    unsafe { crate::boxed::fill(receiver, Locale::named(&text)) };
    receiver
}

/// Two locales are equal when they name the same identifier.
unsafe extern "C" fn locale_is_equal(receiver: Id, _sel: Sel, other: Id) -> bool {
    if receiver == other {
        return true;
    }
    // SAFETY: both are live objects, or `other` is nil.
    if other.is_null() || !unsafe { corefoundation::base::is_kind_of(other as _, locale_class()) } {
        return false;
    }
    // SAFETY: both are locales.
    unsafe { locale_of(receiver).identifier == locale_of(other).identifier }
}

unsafe extern "C" fn locale_hash(receiver: Id, _sel: Sel) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // SAFETY: a locale.
    unsafe { locale_of(receiver) }.identifier.hash(&mut hasher);
    hasher.finish() as usize
}

/// Immutable, so a copy is the same object.
unsafe extern "C" fn locale_copy_with_zone(receiver: Id, _sel: Sel, _zone: *const ()) -> Id {
    objc::arc::retain(receiver)
}

/// The locale components, by the key the constants below name.
///
/// A key this does not know answers nil, which is what Apple's locale does for
/// a component it has no value for.
unsafe extern "C" fn object_for_key(receiver: Id, _sel: Sel, key: Id) -> Id {
    // SAFETY: a locale.
    let locale = unsafe { locale_of(receiver) };
    // SAFETY: an `NSString`, or nil.
    let key = unsafe { crate::string::bytes(key) };
    // `kCFLocaleUsesMetricSystem` is a `CFBoolean`, not a string, so it is
    // answered before the ones that are.
    if key.as_slice() == b"kCFLocaleUsesMetricSystem" {
        return corefoundation::collections::boolean(locale.uses_metric()) as Id;
    }
    match locale.component(key.as_slice()) {
        Some(value) => autoreleased(&value),
        None => std::ptr::null_mut(),
    }
}

/// `-displayNameForKey:value:`.
// FIXME (ACCURACY): nil for every key, where macOS names identifiers,
// languages and regions; display names are CLDR data this tree does not carry.
unsafe extern "C" fn display_name_for_key(_receiver: Id, _sel: Sel, _key: Id, _value: Id) -> Id {
    std::ptr::null_mut()
}

unsafe extern "C" fn locale_identifier(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a locale.
    autoreleased(&unsafe { locale_of(receiver) }.identifier)
}

unsafe extern "C" fn language_code(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a locale.
    autoreleased(&unsafe { locale_of(receiver) }.language)
}

/// `-countryCode`, and `-regionCode`, its newer spelling.
unsafe extern "C" fn country_code_property(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a locale.
    match &unsafe { locale_of(receiver) }.country {
        Some(country) => autoreleased(country),
        None => std::ptr::null_mut(),
    }
}

/// `-scriptCode` and `-variantCode`: the environment's locale name carries
/// neither, and nil is a locale's answer for a component it has no value for.
unsafe extern "C" fn absent_component(_receiver: Id, _sel: Sel) -> Id {
    std::ptr::null_mut()
}

unsafe extern "C" fn uses_metric_system(receiver: Id, _sel: Sel) -> bool {
    // SAFETY: a locale.
    unsafe { locale_of(receiver) }.uses_metric()
}

fn autoreleased(text: &str) -> Id {
    let string = crate::string::from_str(text);
    // SAFETY: a fresh object.
    unsafe { corefoundation::api::CFAutorelease(string as corefoundation::base::CFTypeRef) as Id }
}

/// The `NSString *` globals naming a locale component, and their documented
/// values - which are the CoreFoundation spellings, because Foundation's
/// constants *are* CoreFoundation's.
///
/// Published whether or not [`component`] answers for them, and that is the
/// point: an unresolved *data* import binds to zero, so a guest asking for the
/// currency code with a key nothing defines passes address zero rather than
/// getting the nil this answers.
pub const KEYS: &[(&str, &str)] = &[
    ("_NSLocaleIdentifier", "kCFLocaleIdentifier"),
    ("_NSLocaleLanguageCode", "kCFLocaleLanguageCode"),
    ("_NSLocaleCountryCode", "kCFLocaleCountryCode"),
    ("_NSLocaleScriptCode", "kCFLocaleScriptCode"),
    ("_NSLocaleVariantCode", "kCFLocaleVariantCode"),
    ("_NSLocaleUsesMetricSystem", "kCFLocaleUsesMetricSystem"),
    ("_NSLocaleMeasurementSystem", "kCFLocaleMeasurementSystem"),
    ("_NSLocaleDecimalSeparator", "kCFLocaleDecimalSeparator"),
    ("_NSLocaleGroupingSeparator", "kCFLocaleGroupingSeparator"),
    ("_NSLocaleCurrencySymbol", "kCFLocaleCurrencySymbol"),
    ("_NSLocaleCurrencyCode", "kCFLocaleCurrencyCode"),
    ("_NSLocaleCalendarIdentifier", "kCFLocaleCalendarIdentifier"),
    (
        "_NSLocaleCollationIdentifier",
        "kCFLocaleCollationIdentifier",
    ),
    // The quotation delimiters, published so the symbol resolves. `component`
    // answers nil for them, which is the point: which quotation marks a language
    // uses is CLDR data this tree does not carry, and a caller told nothing falls
    // back to its own - see `crate::formatter`.
    (
        "_kCFLocaleQuotationBeginDelimiterKey",
        "kCFLocaleQuotationBeginDelimiterKey",
    ),
    (
        "_kCFLocaleQuotationEndDelimiterKey",
        "kCFLocaleQuotationEndDelimiterKey",
    ),
    (
        "_kCFLocaleAlternateQuotationBeginDelimiterKey",
        "kCFLocaleAlternateQuotationBeginDelimiterKey",
    ),
    (
        "_kCFLocaleAlternateQuotationEndDelimiterKey",
        "kCFLocaleAlternateQuotationEndDelimiterKey",
    ),
    ("_kCFLocaleIdentifier", "kCFLocaleIdentifier"),
    ("_kCFLocaleLanguageCode", "kCFLocaleLanguageCode"),
    ("_kCFLocaleCountryCode", "kCFLocaleCountryCode"),
    ("_kCFLocaleScriptCode", "kCFLocaleScriptCode"),
    ("_kCFLocaleVariantCode", "kCFLocaleVariantCode"),
    ("_kCFLocaleUsesMetricSystem", "kCFLocaleUsesMetricSystem"),
    ("_kCFLocaleMeasurementSystem", "kCFLocaleMeasurementSystem"),
    ("_kCFLocaleDecimalSeparator", "kCFLocaleDecimalSeparator"),
    ("_kCFLocaleGroupingSeparator", "kCFLocaleGroupingSeparator"),
    ("_kCFLocaleCurrencySymbol", "kCFLocaleCurrencySymbol"),
    ("_kCFLocaleCurrencyCode", "kCFLocaleCurrencyCode"),
    (
        "_kCFLocaleCalendarIdentifier",
        "kCFLocaleCalendarIdentifier",
    ),
    (
        "_kCFLocaleCollationIdentifier",
        "kCFLocaleCollationIdentifier",
    ),
];

/// The CoreFoundation spellings, which name the same locale as the class above.
pub mod cf {
    // The C spellings are the interface; renaming them would only hide it.
    #![allow(non_snake_case)]

    use objc::object::Id;

    /// `CFLocaleRef CFLocaleCopyCurrent(void)`.
    ///
    /// A `Copy`, so the caller owns a reference and will release it - which is
    /// the only difference between this and [`CFLocaleGetSystem`] here.
    unsafe extern "C" fn CFLocaleCopyCurrent() -> Id {
        let locale = super::shared();
        objc::arc::retain(locale);
        locale
    }

    /// `CFStringRef CFLocaleGetIdentifier(CFLocaleRef)`.
    ///
    /// A `Get`, so the string has to outlive the call without the caller holding
    /// a reference: it is interned rather than made fresh.
    unsafe extern "C" fn CFLocaleGetIdentifier(locale: Id) -> Id {
        // SAFETY: a locale.
        interned(&unsafe { super::locale_of(locale) }.identifier)
    }

    /// `CFTypeRef CFLocaleGetValue(CFLocaleRef, CFLocaleKey key)`.
    ///
    /// The same components `-objectForKey:` answers, by the same key text - a
    /// guest that reads `kCFLocaleLanguageCode` and one that reads
    /// `NSLocaleLanguageCode` are naming one string, so they cannot disagree.
    /// A `Get` again, so the value is interned.
    unsafe extern "C" fn CFLocaleGetValue(locale: Id, key: Id) -> Id {
        // SAFETY: a locale.
        let locale = unsafe { super::locale_of(locale) };
        // SAFETY: an `NSString`, or nil.
        let key = unsafe { crate::string::bytes(key) };
        if key.as_slice() == b"kCFLocaleUsesMetricSystem" {
            return corefoundation::collections::boolean(locale.uses_metric()) as Id;
        }
        match locale.component(key.as_slice()) {
            Some(value) => interned(&value),
            None => std::ptr::null_mut(),
        }
    }

    /// A string that outlives the call, one object per distinct text.
    ///
    /// Retained forever, which is what a `Get` requires and what makes handing
    /// the same object out twice safe: a guest that released one would make
    /// every later read of it dangle.
    fn interned(text: &str) -> Id {
        static POOL: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, object)) = pool.iter().find(|(t, _)| t == text) {
            return *object as Id;
        }
        let object = crate::string::from_str(text);
        objc::arc::make_immortal(object);
        pool.push((text.to_string(), object as usize));
        object
    }

    /// `CFLocaleRef CFLocaleGetSystem(void)`.
    ///
    /// A `Get`, so the caller does not own it and will not release it - which
    /// the singleton already is: retained forever, and handed out without a
    /// reference. It is the same object `+[NSLocale systemLocale]` answers, for
    /// the reason [`super::CURRENT`] records.
    unsafe extern "C" fn CFLocaleGetSystem() -> Id {
        super::shared()
    }

    /// `CFLocaleRef CFLocaleCreate(CFAllocatorRef, CFStringRef identifier)`.
    unsafe extern "C" fn CFLocaleCreate(_allocator: Id, identifier: Id) -> Id {
        if identifier.is_null() {
            return std::ptr::null_mut();
        }
        super::new_named(identifier)
    }

    /// `CFArrayRef CFLocaleCopyPreferredLanguages(void)`.
    unsafe extern "C" fn CFLocaleCopyPreferredLanguages() -> Id {
        super::preferred_languages_array() as Id
    }

    /// `CFArrayRef CFLocaleCopyAvailableLocaleIdentifiers(void)`.
    unsafe extern "C" fn CFLocaleCopyAvailableLocaleIdentifiers() -> Id {
        let strings = super::available_identifiers()
            .iter()
            .map(|name| crate::string::from_str(name) as corefoundation::base::CFTypeRef)
            .collect::<Vec<_>>();
        let array = corefoundation::collections::new_array(
            &strings,
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        for string in strings {
            // The array retained each string and now owns it.
            // SAFETY: each is the live object made above.
            unsafe { corefoundation::api::CFRelease(string) };
        }
        array as Id
    }

    /// `CFLocaleIdentifier CFLocaleCreateCanonicalLanguageIdentifierFromString(
    /// CFAllocatorRef, CFStringRef)`
    unsafe extern "C" fn CFLocaleCreateCanonicalLanguageIdentifierFromString(
        _allocator: Id,
        locale_identifier: Id,
    ) -> Id {
        if locale_identifier.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: `locale_identifier` is a live `CFString`.
        let raw = String::from_utf8_lossy(&unsafe { crate::string::bytes(locale_identifier) })
            .into_owned();
        crate::string::from_str(&super::canonical_language_identifier(&raw))
    }

    /// `CFLocaleLanguageDirection CFLocaleGetLanguageCharacterDirection(CFStringRef)`
    unsafe extern "C" fn CFLocaleGetLanguageCharacterDirection(iso_lang_code: Id) -> usize {
        if iso_lang_code.is_null() {
            return super::language_direction::UNKNOWN;
        }
        // SAFETY: `iso_lang_code` is a live `CFString`.
        let raw =
            String::from_utf8_lossy(&unsafe { crate::string::bytes(iso_lang_code) }).into_owned();
        super::character_direction_for_language(&raw)
    }

    exports::exports! {
        functions {
            "CFLocaleCopyAvailableLocaleIdentifiers" => CFLocaleCopyAvailableLocaleIdentifiers,
            "CFLocaleCreate" => CFLocaleCreate,
            "CFLocaleCopyPreferredLanguages" => CFLocaleCopyPreferredLanguages,
            "CFLocaleGetSystem" => CFLocaleGetSystem,
            "CFLocaleCopyCurrent" => CFLocaleCopyCurrent,
            "CFLocaleGetIdentifier" => CFLocaleGetIdentifier,
            "CFLocaleGetValue" => CFLocaleGetValue,
            "CFLocaleCreateCanonicalLanguageIdentifierFromString" => CFLocaleCreateCanonicalLanguageIdentifierFromString,
            "CFLocaleGetLanguageCharacterDirection" => CFLocaleGetLanguageCharacterDirection,
        }
    }
}

pub(crate) fn install() {
    let class = crate::boxed::register::<Locale>(c"NSLocale", None);
    class_methods!(class, {
        "localeWithLocaleIdentifier:" => locale_with_identifier, c"@24@0:8@16";
        "currentLocale" => current_locale, c"@16@0:8";
        "autoupdatingCurrentLocale" => current_locale, c"@16@0:8";
        "systemLocale" => current_locale, c"@16@0:8";
        "preferredLanguages" => preferred_languages, c"@16@0:8";
        "ISOLanguageCodes" => iso_language_codes, c"@16@0:8";
        "_isoLanguageCodes" => iso_language_codes, c"@16@0:8";
        "canonicalLanguageIdentifierFromString:" => canonical_language_identifier_from_string, c"@24@0:8@16";
        "_canonicalLanguageIdentifierFromString:" => canonical_language_identifier_from_string, c"@24@0:8@16";
        "characterDirectionForLanguage:" => character_direction_for_language_objc, c"Q24@0:8@16";
        "_characterDirectionForLanguage:" => character_direction_for_language_objc, c"Q24@0:8@16";
    });
    methods!(class, {
        "initWithLocaleIdentifier:" => init_with_identifier, c"@24@0:8@16";
        "isEqual:" => locale_is_equal, c"B24@0:8@16";
        "hash" => locale_hash, c"Q16@0:8";
        "copyWithZone:" => locale_copy_with_zone, c"@24@0:8^v16";
        "objectForKey:" => object_for_key, c"@24@0:8@16";
        "localeIdentifier" => locale_identifier, c"@16@0:8";
        "languageCode" => language_code, c"@16@0:8";
        "countryCode" => country_code_property, c"@16@0:8";
        "regionCode" => country_code_property, c"@16@0:8";
        "scriptCode" => absent_component, c"@16@0:8";
        "variantCode" => absent_component, c"@16@0:8";
        "usesMetricSystem" => uses_metric_system, c"B16@0:8";
        "displayNameForKey:value:" => display_name_for_key, c"@32@0:8@16@24";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Get` hands back the same object every time and does not hand over a
    /// reference with it - so the one thing that must be true is that it is the
    /// singleton, and not a fresh locale the caller would be expected to free.
    #[test]
    fn the_system_locale_is_the_one_locale() {
        crate::bootstrap();
        let address = cf::symbol("CFLocaleGetSystem").expect("the name has to resolve");
        // SAFETY: the address of `CFLocaleGetSystem`, which takes no argument
        // and returns an object.
        let system: unsafe extern "C" fn() -> Id = unsafe { std::mem::transmute(address as usize) };
        let (first, second) = unsafe { (system(), system()) };
        assert!(!first.is_null());
        assert_eq!(first, second, "a Get answers with one object");
        assert_eq!(
            first,
            shared(),
            "and it is the locale every other call gets"
        );
    }

    #[test]
    fn an_identifier_factory_makes_a_distinct_locale_with_its_components() {
        crate::bootstrap();
        let identifier = crate::string::from_str("fr_CA");
        let object = new_named(identifier);
        unsafe { corefoundation::api::CFRelease(identifier as _) };
        assert!(!object.is_null());
        assert_ne!(object, shared());
        assert_eq!(
            unsafe { crate::string::bytes(locale_identifier(object, std::ptr::null())) },
            b"fr_CA"
        );

        let ask = |key: &str| {
            let key = crate::string::from_str(key);
            let value = unsafe { object_for_key(object, std::ptr::null(), key) };
            unsafe { corefoundation::api::CFRelease(key as _) };
            value
        };
        assert_eq!(
            unsafe { crate::string::bytes(ask("kCFLocaleLanguageCode")) },
            b"fr"
        );
        assert_eq!(
            unsafe { crate::string::bytes(ask("kCFLocaleCountryCode")) },
            b"CA"
        );
        assert_eq!(
            ask("kCFLocaleUsesMetricSystem"),
            corefoundation::collections::boolean(true) as Id
        );
        unsafe { corefoundation::api::CFRelease(object as _) };
    }

    /// The components a caller reads through the CoreFoundation spelling are
    /// the ones the class answers, and a component this host has no data for is
    /// nil rather than an invented one.
    #[test]
    fn the_locale_answers_the_components_it_can_derive() {
        crate::bootstrap();
        let address = cf::symbol("CFLocaleGetValue").expect("the name has to resolve");
        // SAFETY: the address of `CFLocaleGetValue`, which takes a locale and a
        // key and returns an object.
        let value: unsafe extern "C" fn(Id, Id) -> Id =
            unsafe { std::mem::transmute(address as usize) };
        let ask = |key: &str| {
            let key = crate::string::from_str(key);
            // SAFETY: a live locale and a string this test made.
            unsafe { value(shared(), key) }
        };
        let text = |object: Id| {
            // SAFETY: an `NSString` this runtime made, or nil.
            String::from_utf8(unsafe { crate::string::bytes(object) }).expect("utf-8")
        };
        assert_eq!(text(ask("kCFLocaleIdentifier")), identifier());
        assert_eq!(text(ask("kCFLocaleLanguageCode")), language());
        assert_eq!(text(ask("kCFLocaleCountryCode")), country());
        assert!(
            ask("kCFLocaleCurrencyCode").is_null(),
            "a currency is locale data this tree does not carry"
        );
        // A `Get`, so the same object each time rather than one per call.
        assert_eq!(ask("kCFLocaleIdentifier"), ask("kCFLocaleIdentifier"));
    }

    /// Whether the country measures in metres is a fact about the country, and
    /// the answer is a boolean object rather than a string.
    /// Whether the country measures in metres is a fact about the country, and
    /// the two answers derived from it cannot disagree.
    #[test]
    fn the_measurement_system_follows_the_country() {
        let locale = Locale::current();
        let system = locale
            .component(b"kCFLocaleMeasurementSystem")
            .expect("every country has one");
        assert_eq!(system == "Metric", locale.uses_metric());
        assert_eq!(system == "U.S.", country() == "US");
        assert!(
            locale.component(b"kCFLocaleDecimalSeparator").is_none(),
            "a separator is locale data this tree does not carry"
        );
    }

    #[test]
    fn a_named_locale_answers_its_own_components() {
        let posix = Locale::named("en_US_POSIX");
        assert_eq!(posix.identifier, "en_US_POSIX");
        assert_eq!(posix.language, "en");
        assert_eq!(posix.country.as_deref(), Some("US"));
        assert!(!posix.uses_metric());
        let scripted = Locale::named("zh-Hant-TW");
        assert_eq!(scripted.language, "zh");
        assert_eq!(scripted.country.as_deref(), Some("TW"));
        assert_eq!(Locale::named("fr").country, None);
    }

    #[test]
    fn a_posix_name_splits_into_a_language_and_a_country() {
        assert_eq!(split("fr_CA.UTF-8"), ("fr".into(), "CA".into()));
        assert_eq!(split("en_GB@euro"), ("en".into(), "GB".into()));
        assert_eq!(split("de"), ("de".into(), "US".into()));
        assert_eq!(split(""), ("en".into(), "US".into()));
    }

    #[test]
    fn iso_language_codes_come_from_icus_null_terminated_table() {
        let expected = iso_language_strings().expect("the bundled ICU exports its ISO languages");
        assert!(expected.len() > 500);
        assert!(expected.iter().all(|language| language.is_ascii()));
        assert_eq!(
            expected.len(),
            expected
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
        );

        crate::bootstrap();
        let array = iso_language_codes_array();
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetCount(array as _) },
            expected.len() as isize
        );
        for (index, expected) in expected.iter().enumerate() {
            let value =
                unsafe { corefoundation::api::CFArrayGetValueAtIndex(array as _, index as isize) }
                    as Id;
            assert_eq!(unsafe { crate::string::bytes(value) }, expected.as_bytes());
        }
        assert_eq!(
            array,
            iso_language_codes_array(),
            "the Foundation cache is stable"
        );
    }

    #[test]
    fn canonical_language_and_character_direction_follow_icu_orientation() {
        assert_eq!(canonical_language_identifier("en_GB.UTF-8"), "en-GB");
        assert_eq!(canonical_language_identifier("zh_Hans_CN"), "zh-Hans-CN");
        assert_eq!(
            character_direction_for_language("en-GB"),
            language_direction::LEFT_TO_RIGHT
        );
        assert_eq!(
            character_direction_for_language("ar"),
            language_direction::RIGHT_TO_LEFT
        );
        assert_eq!(
            character_direction_for_language("he"),
            language_direction::RIGHT_TO_LEFT
        );
        assert_eq!(
            character_direction_for_language(""),
            language_direction::UNKNOWN
        );
    }
}
