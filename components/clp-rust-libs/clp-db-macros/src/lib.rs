//! The derive macros of the `clp-db` crate.

use proc_macro::TokenStream;
use quote::quote;
use syn::Attribute;
use syn::Data;
use syn::DataStruct;
use syn::DeriveInput;
use syn::Field;
use syn::Fields;
use syn::FieldsNamed;
use syn::LitStr;
use syn::Token;
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse_macro_input;
use syn::token::Paren;

/// Derives `clp_db::SelectList` for a struct that also derives `sqlx::FromRow`.
///
/// The generated `SELECT_LIST` is the comma-separated list of the struct's columns, in field order,
/// each quoted with backticks, and with any backtick in it doubled. A field's column is the value
/// of its `#[sqlx(rename = "...")]`, or else its identifier, without the `r#` prefix of a raw
/// identifier.
///
/// The `sqlx` attributes that don't change which columns `sqlx::FromRow` decodes, such as
/// `#[sqlx(try_from = "...")]`, `#[sqlx(default)]` and `#[sqlx(json)]`, are ignored.
///
/// The derive fails to compile on:
///
/// * Anything other than a struct with named fields.
/// * A field with `#[sqlx(flatten)]` or `#[sqlx(skip)]`.
/// * A struct with `#[sqlx(rename_all = "...")]`.
#[proc_macro_derive(SelectList, attributes(sqlx))]
pub fn derive_select_list(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_select_list(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Expands the `SelectList` derive of the given struct.
///
/// # Returns
///
/// The `clp_db::SelectList` impl of the struct on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`syn::Error`] returned from [`syn::Error::new_spanned`] if the input isn't a struct with
///   named fields.
///
/// ## Forwarded from calls
///
/// * [`reject_unsupported_struct_attributes`]'s errors.
/// * [`column_name`]'s errors.
fn expand_select_list(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let Data::Struct(DataStruct {
        fields: Fields::Named(FieldsNamed { named, .. }),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`SelectList` can only be derived for structs with named fields",
        ));
    };

    reject_unsupported_struct_attributes(&input.attrs)?;
    let select_list = named
        .iter()
        .map(|field| Ok(format!("`{}`", column_name(field)?.replace('`', "``"))))
        .collect::<syn::Result<Vec<_>>>()?
        .join(", ");

    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::clp_db::SelectList for #ident #ty_generics #where_clause {
            const SELECT_LIST: &'static str = #select_list;
        }
    })
}

/// Checks that none of the given struct attributes is a `sqlx` attribute this derive doesn't
/// support.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`syn::Error`] if an attribute is `#[sqlx(rename_all = "...")]`.
///
/// ## Forwarded from calls
///
/// * [`syn::Attribute::parse_nested_meta`]'s errors.
/// * [`skip_nested_meta_arguments`]'s errors.
fn reject_unsupported_struct_attributes(attrs: &[Attribute]) -> syn::Result<()> {
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("sqlx")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename_all") {
                return Err(unsupported_attribute_error(attr, "rename_all"));
            }
            skip_nested_meta_arguments(&meta)
        })?;
    }
    Ok(())
}

/// Determines the column that `sqlx::FromRow` decodes the given named field from.
///
/// # Returns
///
/// The value of the field's `#[sqlx(rename = "...")]` if any, or else the field's identifier
/// without the `r#` prefix of a raw identifier, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`syn::Error`] if the field has `#[sqlx(flatten)]` or `#[sqlx(skip)]`.
///
/// ## Forwarded from calls
///
/// * [`syn::Attribute::parse_nested_meta`]'s errors.
/// * [`syn::meta::ParseNestedMeta::value`]'s errors.
/// * [`syn::parse::ParseBuffer::parse`]'s errors.
/// * [`skip_nested_meta_arguments`]'s errors.
///
/// # Panics
///
/// Panics if the field has no identifier, which a named field always has.
fn column_name(field: &Field) -> syn::Result<String> {
    let mut rename = None;
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("sqlx"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                rename = Some(meta.value()?.parse::<LitStr>()?.value());
                return Ok(());
            }
            for unsupported in ["flatten", "skip"] {
                if meta.path.is_ident(unsupported) {
                    return Err(unsupported_attribute_error(attr, unsupported));
                }
            }
            skip_nested_meta_arguments(&meta)
        })?;
    }

    Ok(rename.unwrap_or_else(|| {
        field
            .ident
            .as_ref()
            .expect("a named field has an identifier")
            .unraw()
            .to_string()
    }))
}

/// Consumes the arguments of a nested `sqlx` attribute that this derive ignores, so that parsing
/// can continue with the next nested attribute.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`syn::meta::ParseNestedMeta::value`]'s errors.
/// * [`syn::parse::ParseBuffer::parse`]'s errors.
fn skip_nested_meta_arguments(meta: &ParseNestedMeta) -> syn::Result<()> {
    if meta.input.peek(Token![=]) {
        meta.value()?.parse::<LitStr>()?;
    } else if meta.input.peek(Paren) {
        meta.input.parse::<proc_macro2::Group>()?;
    }
    Ok(())
}

/// Creates the error that the given `sqlx` attribute, named `name`, isn't supported by this derive.
///
/// # Returns
///
/// The error, spanning the attribute.
fn unsupported_attribute_error(attr: &Attribute, name: &str) -> syn::Error {
    syn::Error::new_spanned(
        attr,
        format!("`SelectList` doesn't support `#[sqlx({name})]`"),
    )
}
