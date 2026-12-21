//! `#[node(id = "orders/create@1", errors = ["out_of_stock"])] async fn create_order(input: In,
//! ctx: &Ctx) -> Result<Out, NodeError>` becomes a unit struct implementing `blok::Node`; the
//! function stays as `create_order::call`. The contract's schemas come from `In` and `Out`.
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{
    Expr, ExprArray, FnArg, GenericArgument, ItemFn, Lit, LitInt, LitStr, PathArguments,
    ReturnType, Type,
};

#[derive(Default)]
struct Options {
    id: Option<LitStr>,
    errors: Vec<LitStr>,
    effects: Vec<LitStr>,
    retries: Option<u32>,
}

fn texts(list: &ExprArray) -> syn::Result<Vec<LitStr>> {
    list.elems
        .iter()
        .map(|e| match e {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(s), ..
            }) => Ok(s.clone()),
            other => Err(syn::Error::new_spanned(other, "write the names as strings")),
        })
        .collect()
}

fn options(attr: TokenStream) -> syn::Result<Options> {
    let mut o = Options::default();
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("id") {
            o.id = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("errors") {
            o.errors = texts(&meta.value()?.parse()?)?;
        } else if meta.path.is_ident("effects") {
            o.effects = texts(&meta.value()?.parse()?)?;
        } else if meta.path.is_ident("retries") {
            o.retries = Some(meta.value()?.parse::<LitInt>()?.base10_parse()?);
        } else {
            return Err(meta.error("a node takes id, errors, effects and retries"));
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;
    Ok(o)
}

/// `Result<Out, E>` → (`Out`, true); any other type → (that type, false).
fn output(ret: &ReturnType) -> syn::Result<(Type, bool)> {
    let ReturnType::Type(_, ty) = ret else {
        return Err(syn::Error::new_spanned(
            ret,
            "a node returns its output: `-> Result<Out, NodeError>`",
        ));
    };
    if let Type::Path(p) = &**ty
        && let Some(last) = p.path.segments.last()
        && last.ident == "Result"
        && let PathArguments::AngleBracketed(args) = &last.arguments
        && let Some(GenericArgument::Type(out)) = args.args.first()
    {
        return Ok((out.clone(), true));
    }
    Ok(((**ty).clone(), false))
}

/// How `Node::run` calls the function: with or without `ctx`, `.await` and `Ok`.
fn call(ctx: bool, is_async: bool, fallible: bool) -> TokenStream {
    let mut call = if ctx {
        quote!(Self::call(input, ctx))
    } else {
        quote!(Self::call(input))
    };
    if is_async {
        call = quote!(#call.await);
    }
    if fallible {
        quote!(#call.map_err(::core::convert::Into::into))
    } else {
        quote!(::core::result::Result::Ok(#call))
    }
}

pub(crate) fn expand(attr: TokenStream, item: &ItemFn) -> syn::Result<TokenStream> {
    let o = options(attr)?;
    let Some(id) = o.id else {
        return Err(syn::Error::new_spanned(
            &item.sig.ident,
            "give the node an id: `#[node(id = \"orders/create@1\")]`",
        ));
    };
    let mut params = item.sig.inputs.iter();
    let (Some(FnArg::Typed(input)), ctx, None) = (params.next(), params.next(), params.next())
    else {
        return Err(syn::Error::new_spanned(
            &item.sig.inputs,
            "a node takes `input: In` and, if it needs it, `ctx: &Ctx`",
        ));
    };
    let in_ty = &input.ty;
    let (out_ty, fallible) = output(&item.sig.output)?;
    let call = call(ctx.is_some(), item.sig.asyncness.is_some(), fallible);
    let (vis, ident) = (&item.vis, &item.sig.ident);
    let docs: Vec<_> = item
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .collect();
    let mut method = item.clone();
    method.sig.ident = format_ident!("call", span = ident.span());
    method.attrs.retain(|a| !a.path().is_ident("doc"));
    let (errors, effects) = (&o.errors, &o.effects);
    let retries = o.retries.map_or_else(
        || quote!(::core::option::Option::None),
        |n| quote!(::core::option::Option::Some(#n)),
    );
    Ok(quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Debug, Clone, Copy)]
        #vis struct #ident;

        impl #ident {
            /// Runs the node's code directly, as the engine does.
            #method
        }

        impl ::blok::Node for #ident {
            const ID: &'static str = #id;
            type Input = #in_ty;
            type Output = #out_ty;
            fn contract() -> ::blok::__private::NodeContract {
                ::blok::__private::contract::<Self>(&[#(#errors),*], &[#(#effects),*], #retries)
            }
            #[allow(unused_variables)]
            fn run(input: Self::Input, ctx: &::blok::Ctx)
                -> impl ::core::future::Future<Output = ::core::result::Result<Self::Output, ::blok::NodeError>> + ::core::marker::Send
            {
                async move { #call }
            }
        }
    })
}
