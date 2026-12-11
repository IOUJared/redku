use simd_helpers::cold_for_target_arch;

#[test]
#[cold_for_target_arch("x86", "x86_64")]
fn multiple_arches() {}

#[test]
#[cold_for_target_arch("x86_64")]
fn single_arch() {}

#[rustfmt::skip]
#[test]
#[cold_for_target_arch("x86_64",)]
fn trailing_comma() {}

#[test]
#[cold_for_target_arch("aarch64")]
#[cold_for_target_arch("x86_64")]
fn stacked_attributes() {}

#[cold_for_target_arch("x86_64")]
fn with_arguments_and_return_value(value: u32) -> u32 {
    value + 1
}

#[test]
fn preserves_item_signature() {
    assert_eq!(with_arguments_and_return_value(1), 2);
}
