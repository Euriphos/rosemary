//! The default CoreEntitlements validation grammar, with borrowed scalar values.

use alloc::vec::Vec;

const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const UTF8_STRING: u8 = 0x0c;
const ARRAY: u8 = 0x30;
const LEGACY_DICTIONARY: u8 = 0x31;
const VERSIONED_ENTITLEMENTS: u8 = 0x70;
const VERSIONED_DICTIONARY: u8 = 0xb0;
const MAX_DEPTH: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Bool(bool),
    Integer(i64),
    String(&'a [u8]),
    Array(Vec<Value<'a>>),
    Dictionary(Vec<(&'a [u8], Value<'a>)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

#[derive(Clone, Copy)]
struct Element<'a> {
    tag: u8,
    payload: &'a [u8],
}

fn next<'a>(input: &mut &'a [u8]) -> Result<Element<'a>, Malformed> {
    let (&first, mut rest) = input.split_first().ok_or(Malformed)?;
    let mut number = u64::from(first & 0x1f);
    if number == 0x1f {
        number = 0;
        loop {
            let (&byte, tail) = rest.split_first().ok_or(Malformed)?;
            rest = tail;
            number = number
                .checked_mul(128)
                .and_then(|value| value.checked_add(u64::from(byte & 127)))
                .ok_or(Malformed)?;
            if byte & 128 == 0 {
                break;
            }
        }
    }
    if number > 30 {
        return Err(Malformed);
    }
    let tag = (first & 0xe0) | number as u8;
    let (&length, tail) = rest.split_first().ok_or(Malformed)?;
    rest = tail;
    let length = if length & 128 == 0 {
        usize::from(length)
    } else {
        let octets = usize::from(length & 127);
        if octets == 0 || octets > size_of::<usize>() || rest.len() < octets {
            return Err(Malformed);
        }
        let mut length = 0usize;
        for byte in &rest[..octets] {
            length = length
                .checked_mul(256)
                .and_then(|value| value.checked_add(usize::from(*byte)))
                .ok_or(Malformed)?;
        }
        rest = &rest[octets..];
        length
    };
    if length > rest.len() {
        return Err(Malformed);
    }
    let payload = &rest[..length];
    *input = &rest[length..];
    Ok(Element { tag, payload })
}

fn integer(element: Element<'_>) -> Result<i64, Malformed> {
    if element.tag != INTEGER || element.payload.len() > 8 {
        return Err(Malformed);
    }
    let mut value = if element.payload.first().is_some_and(|byte| byte & 128 != 0) {
        -1i64
    } else {
        0
    };
    for byte in element.payload {
        value = (value << 8) | i64::from(*byte);
    }
    Ok(value)
}

fn string(element: Element<'_>) -> Result<&[u8], Malformed> {
    if element.tag != UTF8_STRING || element.payload.contains(&0) {
        return Err(Malformed);
    }
    Ok(element.payload)
}

fn value<'a>(
    element: Element<'a>,
    dictionary_tag: u8,
    depth: usize,
) -> Result<Value<'a>, Malformed> {
    if depth > MAX_DEPTH {
        return Err(Malformed);
    }
    if element.tag == dictionary_tag {
        let mut entries = Vec::new();
        let mut rest = element.payload;
        let mut previous: Option<&[u8]> = None;
        while !rest.is_empty() {
            let pair = next(&mut rest)?;
            if pair.tag != ARRAY {
                return Err(Malformed);
            }
            let mut pair = pair.payload;
            let key = string(next(&mut pair)?)?;
            if key.is_empty() {
                return Err(Malformed);
            }
            if dictionary_tag == VERSIONED_DICTIONARY && previous.is_some_and(|old| old >= key) {
                return Err(Malformed);
            }
            let entry = value(next(&mut pair)?, dictionary_tag, depth + 1)?;
            if !pair.is_empty() {
                return Err(Malformed);
            }
            entries.push((key, entry));
            previous = Some(key);
        }
        return Ok(Value::Dictionary(entries));
    }
    match element.tag {
        BOOLEAN if element.payload.len() == 1 => Ok(Value::Bool(element.payload[0] != 0)),
        INTEGER => integer(element).map(Value::Integer),
        UTF8_STRING => string(element).map(Value::String),
        ARRAY => {
            let mut entries = Vec::new();
            let mut rest = element.payload;
            while !rest.is_empty() {
                entries.push(value(next(&mut rest)?, dictionary_tag, depth + 1)?);
            }
            Ok(Value::Array(entries))
        }
        _ => Err(Malformed),
    }
}

pub fn parse(bytes: &[u8]) -> Result<Value<'_>, Malformed> {
    let mut input = bytes;
    let root = next(&mut input)?;
    // CEValidate validates the first complete root, including legacy trailing bytes.
    if root.tag == LEGACY_DICTIONARY {
        return value(root, LEGACY_DICTIONARY, 0);
    }
    if root.tag != VERSIONED_ENTITLEMENTS {
        return Err(Malformed);
    }
    let mut input = root.payload;
    if integer(next(&mut input)?)? != 1 {
        return Err(Malformed);
    }
    let dictionary = next(&mut input)?;
    if dictionary.tag != VERSIONED_DICTIONARY {
        return Err(Malformed);
    }
    value(dictionary, VERSIONED_DICTIONARY, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn tlv(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut result = vec![tag, 0x82];
        result.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        result.extend_from_slice(payload);
        result
    }

    fn dictionary(keys: &[&[u8]], versioned: bool) -> Vec<u8> {
        let mut pairs = Vec::new();
        for key in keys {
            let mut pair = tlv(UTF8_STRING, key);
            pair.extend_from_slice(&[BOOLEAN, 1, 1]);
            pairs.extend(tlv(ARRAY, &pair));
        }
        if versioned {
            let mut root = vec![INTEGER, 1, 1];
            root.extend(tlv(VERSIONED_DICTIONARY, &pairs));
            tlv(VERSIONED_ENTITLEMENTS, &root)
        } else {
            tlv(LEGACY_DICTIONARY, &pairs)
        }
    }

    #[test]
    fn legacy_keys_may_repeat_but_versioned_keys_must_be_sorted_and_unique() {
        for keys in [
            &[b"b".as_slice(), b"a".as_slice()][..],
            &[b"a".as_slice(), b"a".as_slice()][..],
        ] {
            assert!(parse(&dictionary(keys, false)).is_ok());
            assert_eq!(parse(&dictionary(keys, true)), Err(Malformed));
        }
        assert!(parse(&dictionary(&[b"a", b"aa", b"b"], true)).is_ok());
        for key in [b"".as_slice(), b"a\0".as_slice()] {
            for versioned in [false, true] {
                assert_eq!(parse(&dictionary(&[key], versioned)), Err(Malformed));
            }
        }
    }

    #[test]
    fn scalar_encodings_match_default_coreentitlements_validation() {
        for byte in [0, 1, 0x80, 0xff] {
            assert_eq!(
                value(
                    Element {
                        tag: BOOLEAN,
                        payload: &[byte]
                    },
                    LEGACY_DICTIONARY,
                    0
                ),
                Ok(Value::Bool(byte != 0))
            );
        }
        assert_eq!(
            integer(Element {
                tag: INTEGER,
                payload: &[]
            }),
            Ok(0)
        );
        assert_eq!(
            integer(Element {
                tag: INTEGER,
                payload: &[0xff]
            }),
            Ok(-1)
        );
        assert_eq!(
            integer(Element {
                tag: INTEGER,
                payload: &[0, 0, 1]
            }),
            Ok(1)
        );
        assert_eq!(
            integer(Element {
                tag: INTEGER,
                payload: &[0; 9]
            }),
            Err(Malformed)
        );
        assert_eq!(
            string(Element {
                tag: UTF8_STRING,
                payload: &[0xff]
            }),
            Ok([0xff].as_slice())
        );
        for tag in [0x04, 0x12, 0x17] {
            assert_eq!(
                value(Element { tag, payload: &[] }, LEGACY_DICTIONARY, 0),
                Err(Malformed)
            );
        }
    }

    #[test]
    fn validates_the_first_root_and_permissive_definite_lengths() {
        for bytes in [
            b"\x31\x00".as_slice(),
            b"\x31\x81\x00",
            b"\x31\x82\x00\x00",
            b"\x3f\x11\x00",
            b"\x31\x00\x00",
            b"\x70\x06\x02\x01\x01\xb0\x00\x00",
        ] {
            assert_eq!(parse(bytes), Ok(Value::Dictionary(vec![])));
        }
        for bytes in [
            b"\x31\x80\x00\x00".as_slice(),
            b"\x31\x01",
            b"\x31\xff",
            b"\x70\x05\x02\x01\x02\xb0\x00",
            b"\x31\x02\x30\x00",
        ] {
            assert_eq!(parse(bytes), Err(Malformed));
        }
    }

    #[test]
    fn recursion_limit_counts_values_inside_containers() {
        for count in [12, 13] {
            let mut root = vec![BOOLEAN, 1, 1];
            for _ in 0..count - 1 {
                root = tlv(ARRAY, &root);
            }
            let mut pair = tlv(UTF8_STRING, b"a");
            pair.extend(root);
            let root = tlv(LEGACY_DICTIONARY, &tlv(ARRAY, &pair));
            assert_eq!(parse(&root).is_ok(), count == 12);
        }
    }
}
