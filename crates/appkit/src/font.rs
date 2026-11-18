use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

static SHARED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// `+[NSFontManager sharedFontManager]`.
unsafe extern "C" fn shared_font_manager(class: Id, _sel: Sel) -> Id {
    *SHARED.get_or_init(|| {
        // SAFETY: the receiver is the NSFontManager class declared by AppKit.
        let manager = unsafe {
            objc::object::create_instance(
                objc::class::from_ptr(class as *const objc::class::Class).expect("a class"),
                0,
            )
        };
        // AppKit owns the process-wide singleton.
        objc::arc::retain(manager);
        manager as usize
    }) as Id
}

/// `-[NSFontManager fontMenu:]`'s menu, retained.
static FONT_MENU: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `-[NSFontManager setFontMenu:]`. Kept for `-fontMenu:`; the items in it
/// are the application's, and send their own actions.
unsafe extern "C" fn set_font_menu(_receiver: Id, _sel: Sel, menu: Id) {
    objc::arc::retain(menu);
    let old = FONT_MENU.swap(menu as usize, std::sync::atomic::Ordering::AcqRel);
    objc::arc::release(old as Id);
}

/// `-[NSFontManager fontMenu:]`. The flag asks for one to be made; none is.
unsafe extern "C" fn font_menu(_receiver: Id, _sel: Sel, _create: u8) -> Id {
    FONT_MENU.load(std::sync::atomic::Ordering::Acquire) as Id
}

/// `-[NSFontManager localizedNameForFamily:face:]`.
///
/// The fallback family exposed by CoreText has no separate localized names.
unsafe extern "C" fn localized_name(_receiver: Id, _sel: Sel, family: Id, face: Id) -> Id {
    if family.is_null() { face } else { family }
}

/// `-[NSFontManager fontWithFamily:traits:weight:size:]`.
unsafe extern "C" fn font_with_family(
    _receiver: Id,
    _sel: Sel,
    family: Id,
    traits: usize,
    weight: isize,
    size: f64,
) -> Id {
    let size = if size > 0.0 { size } else { 12.0 };
    if family.is_null() {
        // SAFETY: the system-font constructor's declared arguments.
        return unsafe { system_font_of_size(std::ptr::null_mut(), _sel, size) };
    }
    // SAFETY: `family` is an NSString as required by the selector.
    let wanted =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(family) }).into_owned();
    let mut ot_weight = opentype_weight(weight);
    if traits & 2 != 0 {
        ot_weight = ot_weight.max(700);
    }
    let italic = traits & 1 != 0;
    if let Some(face) = crate::fonts::resolve(&wanted, ot_weight, italic) {
        return unsafe { autorelease(coretext::face_attributes(&face, size)) };
    }
    unsafe { system_font_of_size(std::ptr::null_mut(), _sel, size) }
}

/// `+[NSFont fontWithName:size:]`.
///
/// `NSFont` is toll-free bridged to `CTFont`, so the font is the Core Text one.
unsafe extern "C" fn font_with_name(_class: Id, _sel: Sel, name: Id, size: f64) -> Id {
    // SAFETY: null or a string, as the selector requires.
    let font = unsafe { coretext::CTFontCreateWithName(name as *const _, size, std::ptr::null()) };
    // SAFETY: a fresh object, or null.
    unsafe { autorelease(font) }
}

/// `+systemFontOfSize:`, and its bold twin, which is the same face here: the
/// fallback family is the only one there is to pick from.
unsafe extern "C" fn system_font_of_size(_class: Id, _sel: Sel, size: f64) -> Id {
    // SAFETY: `kCTFontUIFontSystem` with no language.
    let font = unsafe { coretext::CTFontCreateUIFontForLanguage(2, size, std::ptr::null()) };
    // SAFETY: a fresh object, or null.
    unsafe { autorelease(font) }
}

/// `+[NSFont systemFontOfSize:weight:]`.
unsafe extern "C" fn system_font_of_size_weight(
    _class: Id,
    _sel: Sel,
    size: f64,
    weight: f64,
) -> Id {
    // CoreText's normalized weight scale is the same CGFloat scale NSFontWeight
    // uses. The returned font is a Create result and this class constructor is
    // autoreleased.
    unsafe { autorelease(coretext::ui_font(2, size, weight)) }
}

/// `+userFixedPitchFontOfSize:`, the monospaced `kCTFontUIFontUserFixedPitch`.
unsafe extern "C" fn user_fixed_pitch_font_of_size(_class: Id, _sel: Sel, size: f64) -> Id {
    // SAFETY: `kCTFontUIFontUserFixedPitch` with no language.
    let font = unsafe { coretext::CTFontCreateUIFontForLanguage(1, size, std::ptr::null()) };
    // SAFETY: a fresh object, or null.
    unsafe { autorelease(font) }
}

/// `+monospacedSystemFontOfSize:weight:`; the weight picks nothing here, as
/// there is one face per family.
unsafe extern "C" fn monospaced_system_font_of_size(
    class: Id,
    sel: Sel,
    size: f64,
    _weight: f64,
) -> Id {
    // SAFETY: the same arguments the one-size form takes.
    unsafe { user_fixed_pitch_font_of_size(class, sel, size) }
}

unsafe extern "C" fn system_font_size(_class: Id, _sel: Sel) -> f64 {
    13.0
}

/// `+[NSFont systemFontSizeForControlSize:]`, in points.
///
/// The legacy small and mini controls have their own metrics; regular and
/// unhandled sizes use the standard system font size.
unsafe extern "C" fn system_font_size_for_control_size(
    class: Id,
    sel: Sel,
    control_size: usize,
) -> f64 {
    match control_size {
        1 => 11.0,
        2 => 9.0,
        // SAFETY: the class-method receiver and selector have the same types.
        _ => unsafe { system_font_size(class, sel) },
    }
}

/// `+smallSystemFontSize`, the small control size's.
unsafe extern "C" fn small_system_font_size(_class: Id, _sel: Sel) -> f64 {
    11.0
}

/// `+labelFontSize`.
unsafe extern "C" fn label_font_size(_class: Id, _sel: Sel) -> f64 {
    10.0
}

/// The UI font at `size`, or at `default` when the caller passes zero or less -
/// which is how every `...FontOfSize:` asks for its role's standard size.
fn ui_font(size: f64, default: f64) -> Id {
    let size = if size > 0.0 { size } else { default };
    // SAFETY: `kCTFontUIFontSystem` with no language.
    let font = unsafe { coretext::CTFontCreateUIFontForLanguage(2, size, std::ptr::null()) };
    // SAFETY: a fresh object, or null.
    unsafe { autorelease(font) }
}

unsafe extern "C" fn control_content_font_of_size(_class: Id, _sel: Sel, size: f64) -> Id {
    ui_font(size, 13.0)
}

unsafe extern "C" fn menu_bar_font_of_size(_class: Id, _sel: Sel, size: f64) -> Id {
    ui_font(size, 14.0)
}

unsafe extern "C" fn tool_tips_font_of_size(_class: Id, _sel: Sel, size: f64) -> Id {
    ui_font(size, 11.0)
}

/// `-[NSFont fontDescriptor]` returns its corresponding CTFontDescriptor.
unsafe extern "C" fn font_descriptor(receiver: Id, _sel: Sel) -> Id {
    unsafe { autorelease(coretext::CTFontCopyFontDescriptor(receiver.cast())) }
}

/// `-[NSFont printerFont]` and `-[NSFont screenFont]`.
///
/// Every font object this runtime creates is already a scalable OpenType
/// outline font, so its corresponding printer and screen font are the same
/// borrowed object.
unsafe extern "C" fn printer_font(receiver: Id, _sel: Sel) -> Id {
    receiver
}

/// `-[NSFont coveredCharacterSet]`, matching `UIFoundation`'s `CTFontCopyCharacterSet`.
unsafe extern "C" fn covered_character_set(receiver: Id, _sel: Sel) -> Id {
    unsafe { autorelease(coretext::CTFontCopyCharacterSet(receiver as *const _)) }
}

/// `+[NSFont findFontLike:forString:withRange:inLanguage:]`.
unsafe extern "C" fn find_font_like_for_string(
    class: Id,
    sel: Sel,
    base_font: Id,
    string: Id,
    range: foundation::geometry::NSRange,
    _language: Id,
) -> Id {
    let base = match base_font.is_null() {
        true => unsafe { system_font_of_size(class, sel, 0.0) },
        false => base_font,
    };
    let found = unsafe {
        coretext::CTFontCreateForString(
            base as *const _,
            string as *const _,
            range.location as isize,
            range.length as isize,
        )
    };
    unsafe { autorelease(found) }
}

/// `+[NSFont findFontLike:forCharacter:inLanguage:]`.
unsafe extern "C" fn find_font_like_for_character(
    class: Id,
    sel: Sel,
    base_font: Id,
    character: u32,
    _language: Id,
) -> Id {
    let base = match base_font.is_null() {
        true => unsafe { system_font_of_size(class, sel, 0.0) },
        false => base_font,
    };
    let Some(ch) = char::from_u32(character) else {
        return base;
    };
    let mut buf = [0u8; 4];
    let text = foundation::string::from_str(ch.encode_utf8(&mut buf));
    let found = unsafe {
        coretext::CTFontCreateForString(base as *const _, text as *const _, 0, ch.len_utf16() as _)
    };
    objc::arc::release(text);
    unsafe { autorelease(found) }
}

/// `-[NSFont textTransform]`: per macOS 15 `-[__NSSharedFontInstanceInfo
/// _textTransform]` (`UIFoundation`), fonts whose CoreText matrix is identity
/// answer the identity `NSAffineTransform`.
unsafe extern "C" fn text_transform(_receiver: Id, _sel: Sel) -> Id {
    crate::transform::identity()
}

/// `-[NSFontDescriptor symbolicTraits]`, `CTFontSymbolicTraits` bits.
unsafe extern "C" fn symbolic_traits(receiver: Id, _sel: Sel) -> u32 {
    // SAFETY: a font or descriptor dictionary this runtime made.
    unsafe { coretext::CTFontGetSymbolicTraits(receiver as *const _) }
}

/// `-[NSFontManager availableFontFamilies]`: every family the face database
/// holds, each once, sorted as AppKit's is.
unsafe extern "C" fn available_font_families(_receiver: Id, _sel: Sel) -> Id {
    let mut families: Vec<String> = crate::fonts::all_faces()
        .into_iter()
        .map(|face| face.family)
        .collect();
    families.sort_unstable_by_key(|f| f.to_lowercase());
    families.dedup();
    let strings: Vec<Id> = families
        .iter()
        .map(|f| foundation::string::from_str(f))
        .collect();
    autoreleased_array(&strings)
}

/// `-[NSFontManager availableFonts]`: the cached PostScript-name array CoreText
/// supplies, returned at +0 as AppKit's property is.
unsafe extern "C" fn available_fonts(_receiver: Id, _sel: Sel) -> Id {
    static FONTS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let array = *FONTS.get_or_init(|| {
        // SAFETY: the CoreText copy function takes no arguments and returns +1.
        unsafe { coretext::CTFontManagerCopyAvailablePostScriptNames() as usize }
    }) as corefoundation::base::CFTypeRef;
    // The cache owns its original reference. The autoreleased retain is the
    // borrowed property result for this call, matching native AppKit's cache.
    unsafe { corefoundation::api::CFAutorelease(corefoundation::api::CFRetain(array)) as Id }
}

/// `-[NSFontManager availableMembersOfFontFamily:]`: one
/// `@[postScriptName, faceName, weight, traits]` per face, regular first.
///
/// The weight is AppKit's 0-15 scale (5 regular, 9 bold) and the traits are
/// `NSFontTraitMask` bits.
unsafe extern "C" fn available_members_of_font_family(_receiver: Id, _sel: Sel, family: Id) -> Id {
    /// `NSFontTraitMask` bits matching `CTFontSymbolicTraits`' low 16 bits.
    const ITALIC: i64 = 1;
    const BOLD: i64 = 2;
    const EXPANDED: i64 = 0x20;
    const CONDENSED: i64 = 0x40;
    const FIXED_PITCH: i64 = 0x400;
    if family.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an NSString, as the selector requires.
    let wanted =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(family) }).into_owned();
    let Some(resolved) = crate::fonts::macos_system_family(&wanted) else {
        return std::ptr::null_mut();
    };
    let mut faces: Vec<_> = crate::fonts::all_faces()
        .into_iter()
        .filter(|face| face.family.eq_ignore_ascii_case(&resolved))
        .collect();
    if faces.is_empty() {
        return std::ptr::null_mut();
    }
    faces.sort_by_key(|face| (face.italic, face.weight.abs_diff(400)));
    faces.dedup_by(|a, b| a.postscript == b.postscript);
    let members: Vec<Id> = faces
        .iter()
        .map(|face| {
            let traits = (if face.italic { ITALIC } else { 0 })
                | (if face.weight >= 600 { BOLD } else { 0 })
                | (if face.width >= 7 && face.width <= 10 {
                    EXPANDED
                } else if face.width <= 3 {
                    CONDENSED
                } else {
                    0
                })
                | (if face.monospace { FIXED_PITCH } else { 0 });
            let row = [
                foundation::string::from_str(&face.postscript),
                foundation::string::from_str(&face.style),
                number(appkit_weight(face.weight)),
                number(traits),
            ];
            let array = autoreleased_array(&row);
            objc::arc::retain(array)
        })
        .collect();
    // Each member's retain above is the reference this hands over.
    autoreleased_array(&members)
}

/// An OpenType weight class on AppKit's 0-15 scale, by the table AppKit itself
/// uses to go the other way: 100 is 2, 400 is 5, 700 is 9, 900 is 11.
fn appkit_weight(weight: u16) -> i64 {
    match weight {
        0..=149 => 2,
        150..=249 => 3,
        250..=349 => 4,
        350..=449 => 5,
        450..=549 => 6,
        550..=649 => 8,
        650..=749 => 9,
        750..=849 => 10,
        _ => 11,
    }
}

fn opentype_weight(appkit: isize) -> u16 {
    match appkit {
        ..=2 => 100,
        3 => 200,
        4 => 300,
        5 => 400,
        6 => 500,
        7..=8 => 600,
        9 => 700,
        10 => 800,
        _ => 900,
    }
}

/// `-[NSFontManager weightOfFont:]`, on AppKit's legacy 0...15 scale.
unsafe extern "C" fn weight_of_font(_receiver: Id, _sel: Sel, font: Id) -> isize {
    appkit_weight(coretext::font_weight_class(font.cast())) as isize
}

/// `-[NSFontManager traitsOfFont:]`, matching `AppKit`'s low-16-bit `CTFontGetSymbolicTraits`.
unsafe extern "C" fn traits_of_font(_receiver: Id, _sel: Sel, font: Id) -> usize {
    usize::from(unsafe { coretext::CTFontGetSymbolicTraits(font.cast()) } as u16)
}

/// `-[NSFontManager convertFont:toHaveTrait:]`.
///
/// Native AppKit returns `font` unchanged when no member of the family carries
/// the requested trait.
unsafe extern "C" fn convert_font_to_have_trait(
    receiver: Id,
    _sel: Sel,
    font: Id,
    trait_mask: usize,
) -> Id {
    if font.is_null() {
        return std::ptr::null_mut();
    }
    let mut current = font;
    let unbold_or_unitalic = ((trait_mask >> 1) & 2) | ((trait_mask >> 24) & 1);
    if unbold_or_unitalic != 0 {
        current = unsafe {
            convert_font_to_not_have_trait(
                receiver,
                objc::sel::get("convertFont:toNotHaveTrait:"),
                current,
                unbold_or_unitalic,
            )
        };
    }
    let add = (trait_mask & 0xffff & !0x4) as u32;
    if add == 0 {
        return current;
    }
    let existing = unsafe { coretext::CTFontGetSymbolicTraits(current.cast()) };
    if existing & add == add {
        return current;
    }
    let converted = unsafe {
        coretext::CTFontCreateCopyWithSymbolicTraits(
            current.cast(),
            0.0,
            std::ptr::null(),
            add,
            add,
        )
    };
    if converted.is_null() {
        current
    } else {
        unsafe { autorelease(converted) }
    }
}

/// `-[NSFontManager convertFont:toNotHaveTrait:]`.
unsafe extern "C" fn convert_font_to_not_have_trait(
    _receiver: Id,
    _sel: Sel,
    font: Id,
    trait_mask: usize,
) -> Id {
    if font.is_null() {
        return std::ptr::null_mut();
    }
    let clear = (trait_mask & 0xffff) as u32;
    if clear == 0 {
        return font;
    }
    let existing = unsafe { coretext::CTFontGetSymbolicTraits(font.cast()) };
    if existing & clear == 0 {
        return font;
    }
    let converted = unsafe {
        coretext::CTFontCreateCopyWithSymbolicTraits(font.cast(), 0.0, std::ptr::null(), 0, clear)
    };
    if converted.is_null() {
        font
    } else {
        unsafe { autorelease(converted) }
    }
}

fn number(value: i64) -> Id {
    corefoundation::collections::new_number(corefoundation::collections::Number::Integer(value))
        as Id
}

/// An autoreleased `NSArray` of `objects`, taking over the reference each holds.
fn autoreleased_array(objects: &[Id]) -> Id {
    let values: Vec<corefoundation::base::CFTypeRef> = objects.iter().map(|o| *o as _).collect();
    let array = corefoundation::collections::new_array(
        &values,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for object in objects {
        objc::arc::release(*object);
    }
    // SAFETY: a fresh array this call owns.
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

unsafe fn autorelease(font: *const std::ffi::c_void) -> Id {
    if font.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { corefoundation::api::CFAutorelease(font) as Id }
}

/// The `NSFont` instance accessors share CoreText's representation.
unsafe fn autoreleased(string: *const std::ffi::c_void) -> Id {
    unsafe { autorelease(string) }
}

unsafe extern "C" fn font_family_name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a font this runtime made; the copy is +1.
    unsafe { autoreleased(coretext::CTFontCopyFamilyName(receiver as *const _)) }
}

unsafe extern "C" fn font_name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: as above.
    unsafe { autoreleased(coretext::CTFontCopyPostScriptName(receiver as *const _)) }
}

unsafe extern "C" fn font_point_size(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetSize(receiver as *const _) }
}

/// `NSFont`'s metrics, which are CoreText's with AppKit's sign for the
/// descender: below the baseline is negative.
unsafe extern "C" fn ascender(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: a font dictionary this runtime made.
    unsafe { coretext::CTFontGetAscent(receiver as *const _) }
}

unsafe extern "C" fn descender(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    -unsafe { coretext::CTFontGetDescent(receiver as *const _) }
}

unsafe extern "C" fn leading(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetLeading(receiver as *const _) }
}

unsafe extern "C" fn cap_height(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetCapHeight(receiver as *const _) }
}

unsafe extern "C" fn x_height(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetXHeight(receiver as *const _) }
}

unsafe extern "C" fn underline_position(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetUnderlinePosition(receiver as *const _) }
}

unsafe extern "C" fn underline_thickness(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetUnderlineThickness(receiver as *const _) }
}

unsafe extern "C" fn italic_angle(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: as above.
    unsafe { coretext::CTFontGetSlantAngle(receiver as *const _) }
}

/// `-[NSFontDescriptor fontDescriptorByAddingAttributes:]`.
unsafe extern "C" fn descriptor_adding(receiver: Id, _sel: Sel, attributes: Id) -> Id {
    // SAFETY: a descriptor and an attribute dictionary.
    let made = unsafe {
        coretext::CTFontDescriptorCreateCopyWithAttributes(
            receiver as *const _,
            attributes as *const _,
        )
    };
    objc::arc::autorelease(made as Id)
}

/// `+[NSFont fontWithDescriptor:size:]`.
unsafe extern "C" fn font_with_descriptor(_class: Id, _sel: Sel, descriptor: Id, size: f64) -> Id {
    // SAFETY: a descriptor dictionary; no matrix.
    let made = unsafe {
        coretext::CTFontCreateWithFontDescriptor(descriptor as *const _, size, std::ptr::null())
    };
    objc::arc::autorelease(made as Id)
}

/// `+[NSFontDescriptor fontDescriptorWithFontAttributes:]`.
unsafe extern "C" fn descriptor_with_attributes(_class: Id, _sel: Sel, attributes: Id) -> Id {
    // SAFETY: an attribute dictionary.
    let made = unsafe { coretext::CTFontDescriptorCreateWithAttributes(attributes as *const _) };
    objc::arc::autorelease(made as Id)
}

unsafe extern "C" fn descriptor_attributes(receiver: Id, _sel: Sel) -> Id {
    coretext::descriptor_attributes(receiver.cast()).cast_mut()
}

unsafe extern "C" fn descriptor_value(receiver: Id, _sel: Sel, attribute: Id) -> Id {
    unsafe {
        autorelease(coretext::CTFontDescriptorCopyAttribute(
            receiver.cast(),
            attribute.cast(),
        ))
    }
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSFont").expect("declared before its methods");
    methods!(class, {
        "familyName" => font_family_name, c"@16@0:8";
        "fontName" => font_name, c"@16@0:8";
        "displayName" => font_family_name, c"@16@0:8";
        "pointSize" => font_point_size, c"d16@0:8";
        "ascender" => ascender, c"d16@0:8";
        "descender" => descender, c"d16@0:8";
        "leading" => leading, c"d16@0:8";
        "capHeight" => cap_height, c"d16@0:8";
        "xHeight" => x_height, c"d16@0:8";
        "underlinePosition" => underline_position, c"d16@0:8";
        "underlineThickness" => underline_thickness, c"d16@0:8";
        "italicAngle" => italic_angle, c"d16@0:8";
        "fontDescriptor" => font_descriptor, c"@16@0:8";
        "printerFont" => printer_font, c"@16@0:8";
        "screenFont" => printer_font, c"@16@0:8";
        "coveredCharacterSet" => covered_character_set, c"@16@0:8";
        "textTransform" => text_transform, c"@16@0:8";
        "symbolicTraits" => symbolic_traits, c"I16@0:8";
    });

    class_methods!(class, {
        "fontWithName:size:" => font_with_name, c"@32@0:8@16d24";
        "fontWithDescriptor:size:" => font_with_descriptor, c"@32@0:8@16d24";
        "findFontLike:forString:withRange:inLanguage:" => find_font_like_for_string,
            c"@56@0:8@16@24{_NSRange=QQ}32@48";
        "findFontLike:forCharacter:inLanguage:" => find_font_like_for_character,
            c"@36@0:8@16I24@32";
        "systemFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "systemFontOfSize:weight:" => system_font_of_size_weight, c"@32@0:8d16d24";
        "boldSystemFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "userFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "messageFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "menuFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "labelFontOfSize:" => system_font_of_size, c"@24@0:8d16";
        "monospacedSystemFontOfSize:weight:" => monospaced_system_font_of_size, c"@32@0:8d16d24";
        "userFixedPitchFontOfSize:" => user_fixed_pitch_font_of_size, c"@24@0:8d16";
        "systemFontSize" => system_font_size, c"d16@0:8";
        "systemFontSizeForControlSize:" => system_font_size_for_control_size, c"d24@0:8Q16";
        "smallSystemFontSize" => small_system_font_size, c"d16@0:8";
        "labelFontSize" => label_font_size, c"d16@0:8";
        "controlContentFontOfSize:" => control_content_font_of_size, c"@24@0:8d16";
        "menuBarFontOfSize:" => menu_bar_font_of_size, c"@24@0:8d16";
        "toolTipsFontOfSize:" => tool_tips_font_of_size, c"@24@0:8d16";
    });

    let descriptor = objc::class::lookup(c"NSFontDescriptor").expect("declared before its methods");
    methods!(descriptor, {
        "fontAttributes" => descriptor_attributes, c"@16@0:8";
        "objectForKey:" => descriptor_value, c"@24@0:8@16";
        "fontDescriptorByAddingAttributes:" => descriptor_adding, c"@24@0:8@16";
        "pointSize" => font_point_size, c"d16@0:8";
        "symbolicTraits" => symbolic_traits, c"I16@0:8";
    });
    class_methods!(descriptor, {
        "fontDescriptorWithFontAttributes:" => descriptor_with_attributes, c"@24@0:8@16";
    });

    let class = objc::class::lookup(c"NSFontManager").expect("declared before its methods");
    class_methods!(class, {
        "sharedFontManager" => shared_font_manager, c"@16@0:8";
    });
    methods!(class, {
        "localizedNameForFamily:face:" => localized_name, c"@32@0:8@16@24";
        "setFontMenu:" => set_font_menu, c"v24@0:8@16";
        "fontMenu:" => font_menu, c"@20@0:8c16";
        "fontWithFamily:traits:weight:size:" => font_with_family, c"@48@0:8@16Q24q32d40";
        "availableFontFamilies" => available_font_families, c"@16@0:8";
        "availableFonts" => available_fonts, c"@16@0:8";
        "availableMembersOfFontFamily:" => available_members_of_font_family, c"@24@0:8@16";
        "weightOfFont:" => weight_of_font, c"q24@0:8@16";
        "traitsOfFont:" => traits_of_font, c"Q24@0:8@16";
        "convertFont:toHaveTrait:" => convert_font_to_have_trait, c"@32@0:8@16Q24";
        "convertFont:toNotHaveTrait:" => convert_font_to_not_have_trait, c"@32@0:8@16Q24";
        "setSelectedFont:isMultiple:" => set_selected_font, c"v28@0:8@16c24";
        "selectedFont" => crate::props::get_object, c"@16@0:8";
        "isMultiple" => crate::props::get_bool, c"c16@0:8";
    });
}

/// `-setSelectedFont:isMultiple:`, kept for `-selectedFont` and `-isMultiple`.
/// There is no font panel to show it in.
unsafe extern "C" fn set_selected_font(receiver: Id, _sel: Sel, font: Id, multiple: u8) {
    // SAFETY: the property setters, under the getters' keys.
    unsafe {
        crate::props::set_retained(receiver, objc::sel::get("setSelectedFont:"), font);
        crate::props::set_bool(receiver, objc::sel::get("setMultiple:"), multiple);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_font_manager_is_stable() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSFontManager").unwrap();
        let class = objc::class::ptr(class).cast();
        // SAFETY: direct calls with the Objective-C signature installed above.
        let first = unsafe { shared_font_manager(class, objc::sel::get("sharedFontManager")) };
        let second = unsafe { shared_font_manager(class, objc::sel::get("sharedFontManager")) };
        assert!(!first.is_null());
        assert_eq!(first, second);
    }

    #[test]
    fn localized_font_name_uses_the_family() {
        crate::bootstrap();
        let family = foundation::string::from_str("Sans") as Id;
        let face = foundation::string::from_str("Regular") as Id;
        // SAFETY: direct call with the Objective-C signature installed above.
        let result = unsafe {
            localized_name(
                std::ptr::null_mut(),
                objc::sel::get("localizedNameForFamily:face:"),
                family,
                face,
            )
        };
        assert_eq!(result, family);
        unsafe {
            corefoundation::api::CFRelease(family.cast());
            corefoundation::api::CFRelease(face.cast());
        }
    }

    #[test]
    fn available_fonts_is_the_stable_coretext_postscript_name_cache() {
        crate::bootstrap();
        let manager = unsafe {
            shared_font_manager(
                objc::class::ptr(objc::class::lookup(c"NSFontManager").unwrap()).cast(),
                objc::sel::get("sharedFontManager"),
            )
        };
        let first = unsafe { available_fonts(manager, objc::sel::get("availableFonts")) };
        let second = unsafe { available_fonts(manager, objc::sel::get("availableFonts")) };
        assert_eq!(first, second);
        assert!(unsafe { corefoundation::api::CFArrayGetCount(first.cast()) } >= 0);
    }

    #[test]
    fn system_font_size_for_control_size_uses_the_class_message_abi() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSFont").unwrap();
        let selector = objc::sel::get("systemFontSizeForControlSize:");
        let method = class
            .metaclass()
            .method(selector)
            .expect("NSFont must implement +systemFontSizeForControlSize:");
        // SAFETY: the registered method owns its NUL-terminated type encoding.
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(method.types()) },
            c"d24@0:8Q16"
        );
        let receiver = objc::class::ptr(class).cast();
        // SAFETY: these are the installed class-method signatures. Dispatching
        // through objc_msgSend also checks the unsigned NSControlSize argument
        // and floating-point return ABI used by a guest application.
        unsafe {
            let size: unsafe extern "C" fn(Id, Sel, usize) -> f64 =
                std::mem::transmute(objc::msg::entry());
            let standard: unsafe extern "C" fn(Id, Sel) -> f64 =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(size(receiver, selector, 0), 13.0);
            assert_eq!(size(receiver, selector, 1), 11.0);
            assert_eq!(size(receiver, selector, 2), 9.0);
            let fallback = standard(receiver, objc::sel::get("systemFontSize"));
            assert_eq!(size(receiver, selector, 99), fallback);
            assert_eq!(size(receiver, selector, usize::MAX), fallback);
        }
    }

    #[test]
    fn weighted_system_font_uses_the_two_double_class_message_abi() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSFont").unwrap();
        let selector = objc::sel::get("systemFontOfSize:weight:");
        let method = class
            .metaclass()
            .method(selector)
            .expect("weighted system font installed");
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(method.types()) },
            c"@32@0:8d16d24"
        );
        let font = unsafe {
            system_font_of_size_weight(objc::class::ptr(class).cast(), selector, 17.0, 0.4)
        };
        assert!(!font.is_null());
        assert_eq!(coretext::font_size(font.cast()), 17.0);
        let manager = unsafe {
            shared_font_manager(
                objc::class::ptr(objc::class::lookup(c"NSFontManager").unwrap()).cast(),
                objc::sel::get("sharedFontManager"),
            )
        };
        assert_eq!(
            unsafe { weight_of_font(manager, objc::sel::get("weightOfFont:"), font) },
            appkit_weight(coretext::font_weight_class(font.cast())) as isize
        );
    }

    #[test]
    fn scalable_runtime_font_is_its_own_printer_font() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSFont").unwrap();
        let font = unsafe {
            system_font_of_size(
                objc::class::ptr(class).cast(),
                objc::sel::get("systemFontOfSize:"),
                13.0,
            )
        };
        assert_eq!(
            unsafe { printer_font(font, objc::sel::get("printerFont")) },
            font
        );
        let send_id: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        assert_eq!(unsafe { send_id(font, objc::sel::get("screenFont")) }, font);
    }

    #[test]
    fn macos_base_families_resolve_members_while_unknown_families_stay_nil() {
        crate::bootstrap();
        if crate::fonts::default_family(false).is_none() {
            return;
        }
        let manager = unsafe {
            shared_font_manager(
                objc::class::ptr(objc::class::lookup(c"NSFontManager").unwrap()).cast(),
                objc::sel::get("sharedFontManager"),
            )
        };
        for builtin in ["Times", "Lucida Grande", "Helvetica", "Courier"] {
            let name = foundation::string::from_str(builtin);
            let members = unsafe {
                available_members_of_font_family(
                    manager,
                    objc::sel::get("availableMembersOfFontFamily:"),
                    name,
                )
            };
            assert!(!members.is_null(), "{builtin} must resolve to host members");
            assert!(unsafe { corefoundation::api::CFArrayGetCount(members.cast()) } > 0);
            objc::arc::release(name);
        }
        let unknown = foundation::string::from_str("RosemaryNonexistentCustomWebFont");
        let missing = unsafe {
            available_members_of_font_family(
                manager,
                objc::sel::get("availableMembersOfFontFamily:"),
                unknown,
            )
        };
        assert!(missing.is_null());
        objc::arc::release(unknown);

        let class = objc::class::lookup(c"NSFont").unwrap();
        let font = unsafe {
            system_font_of_size(
                objc::class::ptr(class).cast(),
                objc::sel::get("systemFontOfSize:"),
                14.0,
            )
        };
        let converted = unsafe {
            convert_font_to_have_trait(manager, objc::sel::get("convertFont:toHaveTrait:"), font, 2)
        };
        assert!(!converted.is_null());
        let fallback = unsafe {
            find_font_like_for_character(
                objc::class::ptr(class).cast(),
                objc::sel::get("findFontLike:forCharacter:inLanguage:"),
                font,
                u32::from(b'F'),
                std::ptr::null_mut(),
            )
        };
        assert!(!fallback.is_null());
    }
}
