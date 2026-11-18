use owned_ttf_parser::name::Name;
use owned_ttf_parser::{Face, PlatformId, Tag};

/// Read language-tag records in an OpenType version 1 name table.
fn language_tag(table: &[u8], id: u16) -> Option<String> {
    let read = |at| Some(u16::from_be_bytes(table.get(at..at + 2)?.try_into().ok()?) as usize);
    if read(0)? != 1 {
        return None;
    }
    let tags = 6 + read(2)? * 12;
    let index = usize::from(id.checked_sub(0x8000)?);
    if index >= read(tags)? {
        return None;
    }
    let record = tags + 2 + 4 * index;
    let length = read(record)?;
    let start = read(4)? + read(record + 2)?;
    if length % 2 != 0 {
        return None;
    }
    let units: Vec<_> = table
        .get(start..start + length)?
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    String::from_utf16(&units)
        .ok()
        .filter(|tag| !tag.is_empty())
}

fn language(record: &Name<'_>, table: &[u8]) -> Option<String> {
    if record.language_id >= 0x8000 {
        return language_tag(table, record.language_id);
    }
    match record.platform_id {
        PlatformId::Windows => foundation::locale::locale_for_windows_lcid(record.language_id),
        PlatformId::Macintosh if record.language_id == 0 => Some("en".into()),
        _ => None,
    }
}

fn decode(record: &Name<'_>) -> Option<String> {
    if record.platform_id == PlatformId::Macintosh && record.encoding_id == 0 {
        return char::decode_utf16(record.name.iter().filter_map(|byte| {
            corefoundation::eightbit::decode(*byte, corefoundation::string::encoding::MAC_ROMAN)
        }))
        .collect::<Result<String, _>>()
        .ok();
    }
    record.to_string()
}

fn primary(tag: &str) -> &str {
    tag.split('-').next().unwrap_or(tag)
}

fn rank(language: Option<&str>, preferred: &str) -> usize {
    match language {
        Some(language) if language.eq_ignore_ascii_case(preferred) => 0,
        Some(language) if primary(language).eq_ignore_ascii_case(primary(preferred)) => 1,
        Some(language) if primary(language).eq_ignore_ascii_case("en") => 2,
        Some(_) => 3,
        None => 4,
    }
}

pub(super) fn select(
    face: &Face<'_>,
    ids: &[u16],
    preferred: &str,
) -> Option<(String, Option<String>)> {
    let table = face.raw_face().table(Tag::from_bytes(b"name"))?;
    select_records(face.names().into_iter(), table, ids, preferred)
}

fn select_records<'a>(
    records: impl Iterator<Item = Name<'a>>,
    table: &[u8],
    ids: &[u16],
    preferred: &str,
) -> Option<(String, Option<String>)> {
    records
        .filter_map(|record| {
            let preference = ids.iter().position(|&id| id == record.name_id)?;
            let value = decode(&record).filter(|value| !value.is_empty())?;
            let language = language(&record, table);
            let score = (rank(language.as_deref(), preferred), preference);
            Some((score, value, language))
        })
        .min_by_key(|(score, _, _)| *score)
        .map(|(_, value, language)| (value, language))
}

#[cfg(test)]
mod tests {
    use super::*;
    use owned_ttf_parser::name_id;

    #[test]
    fn the_selected_name_reports_its_own_language() {
        let english = Name {
            platform_id: PlatformId::Windows,
            encoding_id: 1,
            language_id: 0x0409,
            name_id: name_id::FAMILY,
            name: b"\0F\0a\0m\0i\0l\0y",
        };
        let french = Name {
            language_id: 0x040c,
            name: b"\0F\0a\0m\0i\0l\0l\0e",
            ..english
        };
        for (preferred, expected, tag) in [
            ("fr-CA", "Famille", "fr-FR"),
            ("en-US", "Family", "en-US"),
            ("ja", "Family", "en-US"),
        ] {
            assert_eq!(
                select_records(
                    [english, french].into_iter(),
                    &[],
                    &[name_id::FAMILY],
                    preferred
                ),
                Some((expected.into(), Some(tag.into())))
            );
        }
    }
}
