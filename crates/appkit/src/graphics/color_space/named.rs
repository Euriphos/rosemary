// Apple's factory registry uses exact CFString keys, including its legacy aliases.
const NAMES: &[&str] = &[
    "kCGColorSpaceDeviceGray",
    "kCGColorSpaceDeviceRGB",
    "kCGColorSpaceDeviceCMYK",
    "kCGColorSpaceUncalibratedGray",
    "kCGColorSpaceUncalibratedRGB",
    "kCGColorSpaceUncalibratedCMYK",
    "kCGColorSpaceGenericGray",
    "kCGColorSpaceGenericRGB",
    "kCGColorSpaceGenericCMYK",
    "kCGColorSpaceDisplayP3",
    "kCGColorSpaceExtendedDisplayP3",
    "kCGColorSpaceLinearDisplayP3",
    "kCGColorSpaceExtendedLinearDisplayP3",
    "kCGColorSpaceDisplayP3_PQ",
    "kCGColorSpaceDisplayP3_HLG",
    "kCGColorSpaceDisplayP3_709OETF",
    "kCGColorSpaceGenericGrayGamma2_2",
    "kCGColorSpaceAdobeRGB1998",
    "kCGColorSpaceSRGB",
    "kCGColorSpaceGenericLab",
    "kCGColorSpaceGenericRGBLinear",
    "kCGColorSpaceGenericXYZ",
    "kCGColorSpaceACESCGLinear",
    "kCGColorSpaceITUR_709",
    "kCGColorSpaceITUR_709_PQ",
    "kCGColorSpaceITUR_709_HLG",
    "kCGColorSpaceITUR_2020",
    "kCGColorSpaceITUR_2020_sRGBGamma",
    "kCGColorSpaceLinearITUR_2020",
    "kCGColorSpaceExtendedITUR_2020",
    "kCGColorSpaceExtendedLinearITUR_2020",
    "kCGColorSpaceITUR_2100_PQ",
    "kCGColorSpaceITUR_2100_HLG",
    "kCGColorSpaceROMMRGB",
    "kCGColorSpaceDCIP3",
    "kCGColorSpaceExtendedSRGB",
    "kCGColorSpaceLinearSRGB",
    "kCGColorSpaceExtendedLinearSRGB",
    "kCGColorSpaceExtendedGray",
    "kCGColorSpaceLinearGray",
    "kCGColorSpaceExtendedLinearGray",
    "kCGColorSpacePerceptualStandardRGB",
    "kCGColorSpaceCoreMedia709",
    "kCGColorSpaceColoredPattern",
    "kCGColorSpaceDisplayRGB",
    "kCGColorSpaceUserGray",
    "kCGColorSpaceUserRGB",
    "kCGColorSpaceUserCMYK",
    "kCGColorSpaceGenericHDR",
];

pub(super) fn canonical(name: &str) -> Option<&'static str> {
    let name = match name {
        "kCGColorSpaceITUR_2020_PQ_EOTF" | "kCGColorSpaceITUR_2020_PQ" => {
            "kCGColorSpaceITUR_2100_PQ"
        }
        "kCGColorSpaceITUR_2020_HLG" => "kCGColorSpaceITUR_2100_HLG",
        "kCGColorSpaceDisplayP3_PQ_EOTF" => "kCGColorSpaceDisplayP3_PQ",
        name => name,
    };
    NAMES.iter().copied().find(|candidate| *candidate == name)
}
