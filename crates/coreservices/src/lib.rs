#![allow(
    clippy::missing_safety_doc,
    clippy::not_unsafe_ptr_arg_deref,
    non_snake_case
)]

pub mod collator;
pub mod events;
pub mod files;
pub mod icons;
pub mod multiprocessing;
pub mod process;
pub mod resources;
pub mod textencoding;
pub mod uti;
pub mod uttype;

exports::group! {
    collator,
    events,
    files,
    icons,
    multiprocessing,
    process,
    resources,
    textencoding,
    uti,
}

/// The pointer-typed data globals exported through CoreServices.
pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::base::string_globals(&[("_kUTTagClassNSPboardType", uti::NSPBOARD_TYPE)])
}
