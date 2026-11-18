const ALPHABET: &[u8; 32] = b"abcdefghkmnpqrstuvwxyz0123456789";

const BUILTINS: &[&str] = &[
    "UTTypeConformsTo",
    "public.filename-extension",
    "com.apple.ostype",
    "public.mime-type",
    "com.apple.nspboard-type",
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

fn abbreviate(term: &str) -> String {
    BUILTINS
        .iter()
        .position(|builtin| *builtin == term)
        .map_or_else(|| term.to_owned(), |index| format!("{index:X}"))
}

fn escape(output: &mut Vec<u8>, bytes: &[u8]) {
    for &byte in bytes {
        if matches!(byte, 0 | b',' | b':' | b'=' | b'\\') {
            output.push(b'\\');
        }
        output.push(byte);
    }
}

pub(super) fn identifier(tag_class: &str, tag: &str, parent: Option<&str>) -> String {
    let mut payload = Vec::new();
    if let Some(parent) = parent {
        payload.extend_from_slice(b"?0=");
        escape(&mut payload, abbreviate(parent).as_bytes());
        payload.push(b':');
    }
    escape(&mut payload, abbreviate(tag_class).as_bytes());
    payload.push(b'=');
    escape(&mut payload, tag.as_bytes());
    let mut result = String::from("dyn.a");
    let mut bits = 0u32;
    let mut count = 0;
    for byte in payload {
        bits = (bits << 8) | u32::from(byte);
        count += 8;
        while count >= 5 {
            count -= 5;
            result.push(ALPHABET[((bits >> count) & 31) as usize] as char);
        }
    }
    if count != 0 {
        result.push(ALPHABET[((bits << (5 - count)) & 31) as usize] as char);
    }
    result
}

fn decode(identifier: &str) -> Option<Vec<u8>> {
    let encoded = identifier.strip_prefix("dyn.a")?.as_bytes();
    // FIXME (ACCURACY): Incomplete native groups can expose uninitialized bytes;
    // reject them until the public identifier-validation path is modeled.
    if !matches!(encoded.len() % 8, 0 | 2 | 4 | 5 | 7) {
        return None;
    }
    let mut result = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for byte in encoded {
        let value = ALPHABET
            .iter()
            .position(|candidate| *candidate == byte.to_ascii_lowercase())?;
        bits = (bits << 5) | value as u32;
        count += 5;
        if count >= 8 {
            count -= 8;
            result.push((bits >> count) as u8);
        }
    }
    Some(result)
}

fn expand(term: Vec<u8>) -> Vec<u8> {
    if term.is_empty() || term.len() > 2 {
        return term;
    }
    let mut bytes = term.iter().copied().skip_while(u8::is_ascii_whitespace);
    let first = bytes.next();
    let negative = first == Some(b'-');
    let digits: Vec<_> = match first {
        Some(b'+' | b'-') => bytes.collect(),
        Some(first) => std::iter::once(first).chain(bytes).collect(),
        None => Vec::new(),
    };
    // Native strtoul accepts a prefix and maps no digits to builtin zero.
    let index = digits
        .into_iter()
        .map_while(|byte| (byte as char).to_digit(16))
        .fold(0, |value, digit| value * 16 + digit);
    if negative && index != 0 {
        return term;
    }
    BUILTINS
        .get(index as usize)
        .map_or(term, |builtin| builtin.as_bytes().to_vec())
}

fn component(bytes: &[u8], index: &mut usize, delimiters: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    while let Some(&byte) = bytes.get(*index) {
        if delimiters.contains(&byte) {
            break;
        }
        *index += 1;
        if byte == b'\\' && *index < bytes.len() {
            result.push(bytes[*index]);
            *index += 1;
        } else {
            result.push(byte);
        }
    }
    result
}

struct Field {
    key: Vec<u8>,
    values: Vec<Vec<u8>>,
    parent: bool,
}

fn fields(identifier: &str) -> Option<Vec<Field>> {
    let bytes = decode(identifier)?;
    let mut index = 0;
    let mut fields = Vec::new();
    while index < bytes.len() {
        let mut key = component(&bytes, &mut index, b"=");
        if key.is_empty() || bytes.get(index) != Some(&b'=') {
            return None;
        }
        index += 1;
        let parent = key.first() == Some(&b'?');
        if parent {
            key.remove(0);
        }
        let mut values = Vec::new();
        loop {
            let value = component(&bytes, &mut index, b",:");
            if !value.is_empty() {
                values.push(if parent { expand(value) } else { value });
            }
            let delimiter = bytes.get(index).copied();
            index += usize::from(delimiter.is_some());
            if delimiter != Some(b',') {
                break;
            }
        }
        fields.push(Field {
            key: expand(key),
            values,
            parent,
        });
    }
    Some(fields)
}

pub(super) fn tag(identifier: &str, tag_class: &str) -> Option<String> {
    fields(identifier)?
        .into_iter()
        .find(|field| !field.parent && field.key == tag_class.as_bytes())?
        .values
        .into_iter()
        .next()
        .and_then(|value| String::from_utf8(value).ok())
}

pub(super) fn parents(identifier: &str) -> Vec<String> {
    fields(identifier)
        .unwrap_or_default()
        .into_iter()
        .filter(|field| field.parent && field.key == b"UTTypeConformsTo")
        .flat_map(|field| field.values)
        .filter_map(|value| String::from_utf8(value).ok())
        .collect()
}
