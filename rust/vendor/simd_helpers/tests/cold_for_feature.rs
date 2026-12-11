use simd_helpers::cold_for_target_feature;

#[test]
#[cold_for_target_feature("sse2")]
fn single_feature() {}

#[test]
#[cold_for_target_feature("sse2", "avx2")]
fn multiple_features() {}

#[rustfmt::skip]
#[test]
#[cold_for_target_feature("sse2",)]
fn trailing_comma() {}

#[test]
#[cold_for_target_feature("sse2")]
#[cold_for_target_feature("avx2")]
fn stacked_attributes() {}

#[cold_for_target_feature("sse2")]
fn with_arguments_and_return_value(value: u32) -> u32 {
    value + 1
}

#[test]
fn preserves_item_signature() {
    assert_eq!(with_arguments_and_return_value(1), 2);
}
