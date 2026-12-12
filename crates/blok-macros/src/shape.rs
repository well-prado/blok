//! `#[derive(Shape)]`: a struct's closed JSON schema, from its fields as written. `Option`
//! fields are not required. Field names are the JSON names, so `serde(rename..)` is refused.
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::{Data, DeriveInput, Fields, Type};

use crate::lower::unraw;

fn is_option(ty: &Type) -> bool {
    matches!(ty, Type::Path(p) if p.qself.is_none() && p.path.segments.last().is_some_and(|s| s.ident == "Option"))
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    fn renamed(attrs: &[syn::Attribute]) -> Option<&syn::Attribute> {
        attrs.iter().find(|a| {
            a.path().is_ident("serde") && a.to_token_stream().to_string().contains("rename")
        })
    }
    let named = match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(fields) => Some(fields),
            _ => None,
        },
        _ => None,
    };
    let Some(fields) = named.filter(|_| input.generics.params.is_empty()) else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "Shape takes a struct with named fields and no generics",
        ));
    };
    let mut rows = Vec::new();
    for field in &fields.named {
        if let Some(attr) = renamed(&input.attrs).or_else(|| renamed(&field.attrs)) {
            return Err(syn::Error::new_spanned(
                attr,
                "Shape uses the field names as written: rename the field instead",
            ));
        }
        let name = field.ident.as_ref().map(unraw).unwrap_or_default();
        let (ty, optional) = (&field.ty, is_option(&field.ty));
        rows.push(quote!((#name, <#ty as ::blok::Shape>::schema(), #optional)));
    }
    let ident = &input.ident;
    Ok(quote! {
        impl ::blok::Shape for #ident {
            fn schema() -> ::blok::__private::JsonSchema {
                ::blok::__private::object(::std::vec![#(#rows),*])
            }
        }
    })
}
