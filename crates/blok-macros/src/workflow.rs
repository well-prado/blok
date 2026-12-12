//! `#[workflow(http = "POST /checkout", auth = "required")] async fn checkout(..) -> Flow<T>`
//! becomes a unit struct implementing `blok::Workflow`: its definition is the graph `blok-lower`
//! lowers the body to, and its body is kept, unreachable, for rustc to check the types.
use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemFn;

use crate::check::typecheck;

pub(crate) fn expand(attr: TokenStream, item: &ItemFn) -> syn::Result<TokenStream> {
    let lowered = blok_lower::workflow(attr, item)?;
    let ir = lowered.ir.to_string();
    let id = lowered
        .id
        .unwrap_or_else(|| format!("workflows/{}@1", lowered.fn_name));
    let (keys, paths): (Vec<_>, Vec<_>) = lowered.nodes.into_iter().unzip();
    let (vis, ident) = (&item.vis, &item.sig.ident);
    let docs = item.attrs.iter().filter(|a| a.path().is_ident("doc"));
    let check = typecheck(item);
    Ok(quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Debug, Clone, Copy)]
        #vis struct #ident;

        impl ::blok::Workflow for #ident {
            const ID: &'static str = #id;
            fn definition() -> ::core::result::Result<::blok::__private::WorkflowIr, ::blok::BlokError> {
                ::blok::__private::workflow_from(#ir, &[#((#keys, <#paths as ::blok::Node>::ID)),*])
            }
        }

        #check
    })
}
