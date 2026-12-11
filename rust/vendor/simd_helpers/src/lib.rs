//! Helpers to write more compact SIMD code.
//!
//! Two attribute macros are provided:
//!
//! - [`cold_for_target_arch`] — mark a function cold on selected architectures
//! - [`cold_for_target_feature`] — mark a function cold when selected target
//!   features are enabled

extern crate proc_macro;

use proc_macro::{Literal, TokenStream, TokenTree};

/// Mark a function as `#[cold]` on the listed target architectures only.
///
/// The attribute takes a comma-separated list of string literals, each of
/// which must be a valid [`target_arch`](https://doc.rust-lang.org/reference/conditional-compilation.html#target_arch)
/// value.
///
/// # Example
///
/// ```
/// use simd_helpers::cold_for_target_arch;
///
/// // Use the portable fallback everywhere except x86, where a hand-written
/// // assembly implementation is available.
/// #[cold_for_target_arch("x86", "x86_64")]
/// fn fallback_simple_impl() {}
/// ```
#[proc_macro_attribute]
pub fn cold_for_target_arch(attr: TokenStream, item: TokenStream) -> TokenStream {
    cold_for("target_arch", "cold_for_target_arch", attr, item)
}

/// Mark a function as `#[cold]` when the listed target features are enabled.
///
/// The attribute takes a comma-separated list of string literals, each of
/// which must be a valid [`target_feature`](https://doc.rust-lang.org/reference/conditional-compilation.html#target_feature)
/// name. The check is performed against the features enabled for the crate's
/// compilation target, so it is useful for dispatching between a portable
/// fallback and architecture-specific intrinsics.
///
/// # Example
///
/// ```
/// use simd_helpers::cold_for_target_feature;
///
/// #[cold_for_target_feature("sse2", "avx2")]
/// fn fallback_simple_impl() {}
/// ```
#[proc_macro_attribute]
pub fn cold_for_target_feature(attr: TokenStream, item: TokenStream) -> TokenStream {
    cold_for("target_feature", "cold_for_target_feature", attr, item)
}

/// Emit a `cfg_attr` per value, followed by the original item.
fn cold_for(cfg_key: &str, macro_name: &str, attr: TokenStream, item: TokenStream) -> TokenStream {
    let values = parse_string_list(attr, macro_name);

    let mut out = TokenStream::new();
    for value in values {
        let lit = Literal::string(&value);
        let generated: TokenStream = format!("#[cfg_attr({} = {}, cold)]", cfg_key, lit)
            .parse()
            .expect("generated `cfg_attr` must be valid Rust");
        out.extend(generated);
    }
    out.extend(item);
    out
}

/// Parse a comma-separated list of string literals into attribute values.
///
/// This is deliberately implemented with `proc_macro` alone so the crate has
/// no dependencies and a low minimum supported Rust version.
fn parse_string_list(attr: TokenStream, macro_name: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut tokens = attr.into_iter().peekable();

    while let Some(token) = tokens.next() {
        let literal = match token {
            TokenTree::Literal(literal) => literal,
            other => panic!(
                "`{}` expects a ','-separated list of string literals, found `{}`",
                macro_name, other
            ),
        };

        let repr = literal.to_string();
        let value = repr
            .strip_prefix('"')
            .and_then(|repr| repr.strip_suffix('"'))
            .unwrap_or_else(|| panic!("expected a string literal, found `{}`", repr));

        if value.is_empty() {
            panic!("attribute value must not be empty");
        }
        values.push(value.to_owned());

        match tokens.peek() {
            Some(TokenTree::Punct(punct)) if punct.as_char() == ',' => {
                // Consume the separator; a trailing comma is also accepted.
                tokens.next();
            }
            Some(other) => panic!(
                "`{}` expected ',' between values, found `{}`",
                macro_name, other
            ),
            None => {}
        }
    }

    if values.is_empty() {
        panic!("`{}` expects at least one value", macro_name);
    }

    values
}
