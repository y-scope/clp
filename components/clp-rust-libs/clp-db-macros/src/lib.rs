//! The derive macros of the `clp-db` crate.

mod select_list;

use proc_macro::TokenStream;
use syn::DeriveInput;
use syn::parse_macro_input;

/// Derives `clp_db::SelectList` for a struct that also derives `sqlx::FromRow`.
///
/// The generated `SELECT_LIST` is the comma-separated list of the struct's columns, in field order,
/// each quoted with backticks, and with any backtick in it doubled. A field's column is the value
/// of its `#[sqlx(rename = "...")]`, or else its identifier, without the `r#` prefix of a raw
/// identifier.
///
/// A struct without fields fails to compile, since its `SELECT` list would be empty.
///
/// The `sqlx` attributes that don't change which columns `sqlx::FromRow` decodes, such as
/// `#[sqlx(try_from = "...")]`, `#[sqlx(default)]` and `#[sqlx(json)]`, are ignored.
///
/// # Limitations
///
/// The derive fails to compile on:
///
/// * Anything other than a struct with named fields.
/// * A field with `#[sqlx(flatten)]` or `#[sqlx(skip)]`.
/// * A struct with `#[sqlx(rename_all = "...")]`.
#[proc_macro_derive(SelectList, attributes(sqlx))]
pub fn derive_select_list(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    select_list::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
