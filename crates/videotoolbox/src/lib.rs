pub mod compression;
pub mod constants;
pub mod property;
pub mod types;

pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::bootstrap();
    corefoundation::base::string_globals(compression::KEYS)
}

exports::exports! {
    groups {
        compression,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hardware_encoder_requirement_key_has_apples_text() {
        let (_, cell) = super::data_symbols()
            .into_iter()
            .find(|(name, _)| {
                name == "_kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder"
            })
            .expect("the key is exported");
        let string = unsafe {
            let value = (cell as usize as *const usize).read();
            corefoundation::string::as_string(value as corefoundation::base::CFTypeRef)
                .expect("a CFString")
        };
        assert_eq!(string.utf8(), b"RequireHardwareAcceleratedVideoEncoder");
    }
}
