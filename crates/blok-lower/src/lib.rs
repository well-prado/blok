//! A workflow written as a Rust `async fn` lowered to the workflow graph: the `#[workflow]`
//! macro compiles it into a Rust program, and blokctl reads it from `workflows/**/*.rs` without
//! compiling, so both run the same graph from the same source (ADR 0023).
mod lower;
#[cfg(feature = "ts")]
mod ts;

use proc_macro2::TokenStream;
use serde_json::{Map, Value, json};
use syn::{FnArg, ItemFn, LitInt, LitStr};

pub use lower::unraw;
#[cfg(feature = "ts")]
pub use ts::{ts_path, typescript};

/// One lowered `#[workflow]`: its graph, with each step's `node` still the Rust path written
/// there (`shop::create_order`) until [`Workflow::resolve`] or the macro names its node id.
pub struct Workflow {
    /// The `id = ".."` option; without it, the id comes from the function or file name.
    pub id: Option<String>,
    pub fn_name: String,
    pub ir: Value,
    /// Each node path once, as written.
    pub nodes: Vec<(String, syn::Path)>,
}

/// The Rust path blokctl reads as a node id: `shop/create-order@1` is `shop::create_order`, and
/// `@2` is `shop::create_order_v2`.
pub fn rust_path(node_id: &str) -> String {
    let (name, version) = node_id.split_once('@').unwrap_or((node_id, "1"));
    let path = name.replace(['-', '.'], "_").replace('/', "::");
    if version == "1" {
        path
    } else {
        format!("{path}_v{version}")
    }
}

impl std::fmt::Debug for Workflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let nodes: Vec<&str> = self.nodes.iter().map(|(key, _)| key.as_str()).collect();
        f.debug_struct("Workflow")
            .field("id", &self.id)
            .field("fn_name", &self.fn_name)
            .field("ir", &self.ir)
            .field("nodes", &nodes)
            .finish()
    }
}

impl Workflow {
    /// Replaces each node path with the id `ids` gives it; a path it has no id for is an error
    /// at that path.
    pub fn resolve(&mut self, ids: impl Fn(&str) -> Option<String>) -> syn::Result<()> {
        let mut resolved = Vec::new();
        for (key, path) in &self.nodes {
            let Some(id) = ids(key) else {
                let message = format!(
                    "`{key}` is not a node of this project: node `shop/create-order@1` is written `shop::create_order`, and `@2` `shop::create_order_v2`"
                );
                return Err(syn::Error::new_spanned(path, message));
            };
            resolved.push((key.clone(), id));
        }
        replace_nodes(&mut self.ir, &resolved);
        Ok(())
    }
}

fn replace_nodes(value: &mut Value, ids: &[(String, String)]) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(node)) = map.get_mut("node")
                && let Some((_, id)) = ids.iter().find(|(path, _)| path == node)
            {
                id.clone_into(node);
            }
            map.values_mut().for_each(|v| replace_nodes(v, ids));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| replace_nodes(v, ids)),
        _ => {}
    }
}

/// `line:column: message`, for an error in a file read from disk.
pub fn located(error: &syn::Error) -> String {
    let start = error.span().start();
    format!("{}:{}: {error}", start.line, start.column + 1)
}

/// Every `#[workflow]` function of a Rust source file, in order.
pub fn file(source: &str) -> syn::Result<Vec<Workflow>> {
    let file = syn::parse_file(source)?;
    let mut found = Vec::new();
    for item in &file.items {
        let syn::Item::Fn(function) = item else {
            continue;
        };
        let attr = function.attrs.iter().find(|a| {
            a.path()
                .segments
                .last()
                .is_some_and(|s| s.ident == "workflow")
        });
        if let Some(attr) = attr {
            let options = match &attr.meta {
                syn::Meta::List(list) => list.tokens.clone(),
                _ => TokenStream::new(),
            };
            found.push(workflow(options, function)?);
        }
    }
    Ok(found)
}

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

/// Lowers one `#[workflow(..)]` function: `attr` holds the tokens inside the parentheses.
pub fn workflow(attr: TokenStream, item: &ItemFn) -> syn::Result<Workflow> {
    let mut o = options(attr)?;
    if item.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            item.sig.fn_token,
            "a workflow is an `async fn`",
        ));
    }
    let mut lower = lower::Lower::default();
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
    Ok(Workflow {
        id: o.id,
        fn_name,
        ir,
        nodes: lowered.nodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_file_lowers_and_resolves_its_nodes() -> syn::Result<()> {
        let source = r#"
            use blok::prelude::*;

            #[workflow(http = "POST /orders", auth = "required")]
            async fn create(request: Request<NewOrder>) -> Flow<Order> {
                let order = step(shop::create_order_v2, NewOrder { sku: request.body.sku }).await?;
                Ok(order)
            }
        "#;
        let mut found = file(source)?;
        assert_eq!(found.len(), 1);
        let ids = |path: &str| {
            (path == rust_path("shop/create-order@2")).then(|| "shop/create-order@2".to_owned())
        };
        found[0].resolve(ids)?;
        assert_eq!(
            found[0].ir["steps"][0]["node"],
            json!("shop/create-order@2")
        );
        assert_eq!(
            found[0].ir["trigger"]["http"]["auth"]["mode"],
            json!("required")
        );

        let unknown = file(&source.replace("create_order_v2", "create_ordr"))?
            .remove(0)
            .resolve(ids);
        let error = unknown
            .err()
            .map(|e| (e.span().start().line, e.to_string()));
        assert!(error.is_some_and(
            |(line, text)| line == 6 && text.starts_with("`shop::create_ordr` is not a node")
        ));
        Ok(())
    }
}
