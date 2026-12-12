//! `#[workflow(http = "POST /checkout", auth = "required")] async fn checkout(..) -> Flow<T>`
//! becomes a unit struct implementing `blok::Workflow`: its definition is the lowered graph,
//! and its body is kept, unreachable, for rustc to check the types.
use proc_macro2::TokenStream;
use quote::quote;
use serde_json::{Map, Value, json};
use syn::{FnArg, ItemFn, LitInt, LitStr};

use crate::check::typecheck;
use crate::lower::Lower;

#[derive(Default)]
struct Options {
    id: Option<String>,
    name: Option<String>,
    trigger: Map<String, Value>,
    http: Map<String, Value>,
}

fn options(attr: TokenStream) -> syn::Result<Options> {
    let mut o = Options::default();
    let parser = syn::meta::parser(|meta| {
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        if key == "errors" {
            let mut errors = Map::new();
            meta.parse_nested_meta(|code| {
                let status: LitInt = code.value()?.parse()?;
                let code = code
                    .path
                    .get_ident()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                errors.insert(code, json!(status.base10_parse::<u16>()?));
                Ok(())
            })?;
            o.http.insert("errors".into(), Value::Object(errors));
            return Ok(());
        }
        if key == "status" {
            let status: LitInt = meta.value()?.parse()?;
            o.http
                .insert("status".into(), json!(status.base10_parse::<u16>()?));
            return Ok(());
        }
        let text: LitStr = meta.value()?.parse()?;
        let value = text.value();
        match key.as_str() {
            "id" => o.id = Some(value),
            "name" => o.name = Some(value),
            "http" => http_route(&mut o.http, &value).map_err(|m| syn::Error::new(text.span(), m))?,
            "auth" if ["required", "optional", "public"].contains(&value.as_str()) => {
                o.http.insert("auth".into(), json!({ "mode": value }));
            }
            "cron" => drop(o.trigger.insert("cron".into(), json!({ "schedule": value }))),
            "queue" => drop(o.trigger.insert("queue".into(), json!({ "name": value }))),
            _ => return Err(meta.error("a workflow takes id, name, http, auth (required, optional or public), status, errors, cron or queue")),
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;
    Ok(o)
}

fn http_route(http: &mut Map<String, Value>, route: &str) -> Result<(), String> {
    let (method, path) = route.split_once(' ').unwrap_or_default();
    let method = method.to_uppercase();
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str())
        || !path.starts_with('/')
    {
        return Err("write the route as \"POST /checkout\"".into());
    }
    http.insert("method".into(), json!(method));
    http.insert("path".into(), json!(path));
    Ok(())
}

pub(crate) fn expand(attr: TokenStream, item: &ItemFn) -> syn::Result<TokenStream> {
    let mut o = options(attr)?;
    if item.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            item.sig.fn_token,
            "a workflow is an `async fn`",
        ));
    }
    let mut lower = Lower::default();
    for input in &item.sig.inputs {
        let FnArg::Typed(arg) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "a workflow is a free function",
            ));
        };
        let syn::Pat::Ident(name) = &*arg.pat else {
            return Err(syn::Error::new_spanned(
                &arg.pat,
                "name the parameter with one word",
            ));
        };
        lower.param(&name.ident, &arg.ty)?;
    }
    let lowered = lower.body(&item.block)?;
    let fn_name = item.sig.ident.to_string();
    if o.http.contains_key("method") {
        o.trigger.insert("http".into(), Value::Object(o.http));
    } else if !o.http.is_empty() {
        let msg = "auth, status and errors belong to an http route: add `http = \"POST /path\"`";
        return Err(syn::Error::new_spanned(&item.sig.ident, msg));
    }
    let mut ir =
        json!({ "name": o.name.unwrap_or_else(|| fn_name.clone()), "steps": lowered.steps });
    if !o.trigger.is_empty() {
        ir["trigger"] = Value::Object(o.trigger);
    }
    if let Some(result) = lowered.result {
        ir["result"] = result;
    }
    let ir = ir.to_string();
    let id = o.id.unwrap_or_else(|| format!("workflows/{fn_name}@1"));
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
