//! A workflow written as a Rust `async fn` lowered to the workflow graph: the `#[workflow]`
//! macro compiles it into a Rust program, and blokctl reads it from `workflows/**/*.rs` without
//! compiling, so both run the same graph from the same source (ADR 0023).
mod lines;
mod lower;
#[cfg(feature = "ts")]
pub mod script;
#[cfg(feature = "ts")]
mod ts;

use proc_macro2::TokenStream;
use serde_json::{Map, Value, json};
use syn::meta::ParseNestedMeta;
use syn::{FnArg, ItemFn, Lit, LitInt, LitStr};

pub use lines::Lines;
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
    /// Where each entry of `ir` is written in its source file.
    pub lines: Lines,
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
            .field("lines", &self.lines)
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
    timeout: Option<Value>,
    trigger: Map<String, Value>,
    http: Map<String, Value>,
    /// What its runs are about: `tags(order = "${request.body.orderId}")`.
    tags: Map<String, Value>,
    /// `never_store` and `continuous`, written alone.
    flags: Map<String, Value>,
}

/// The flag of a workflow that is written alone.
fn flag(key: &str) -> Option<&'static str> {
    match key {
        "never_store" => Some("neverStore"),
        "continuous" => Some("continuous"),
        _ => None,
    }
}

/// `errors(not_found = 404)`: a status per error code.
fn statuses(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<Map<String, Value>> {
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
    Ok(errors)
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
            let errors = statuses(&meta)?;
            o.http.insert("errors".into(), Value::Object(errors));
            return Ok(());
        }
        if let Some(field) = match key.as_str() {
            "rate_limit" => Some("rateLimit"),
            "idempotency" => Some("idempotency"),
            _ => None,
        } {
            o.http.insert(field.into(), Value::Object(literals(&meta)?));
            return Ok(());
        }
        if key == "tags" {
            o.tags = literals(&meta)?;
            return Ok(());
        }
        if key == "mcp" {
            o.trigger.insert("mcp".into(), Value::Object(mcp(&meta)?));
            return Ok(());
        }
        if let Some(flag) = flag(&key) {
            o.flags.insert(flag.into(), json!(true));
            return Ok(());
        }
        if key == "timeout" {
            o.timeout = Some(time_limit(&meta)?);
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
            _ => return Err(meta.error("a workflow takes id, name, timeout, http, auth (required, optional or public), status, errors, idempotency(..), rate_limit(..), tags(..), never_store, continuous, cron, queue or mcp(..)")),
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;
    Ok(o)
}

/// `timeout = "10m"`, or `timeout(total = "1d", running = "10m")`.
fn time_limit(meta: &ParseNestedMeta) -> syn::Result<Value> {
    if meta.input.peek(syn::token::Paren) {
        return Ok(Value::Object(literals(meta)?));
    }
    Ok(json!(meta.value()?.parse::<LitStr>()?.value()))
}

/// `key(a = "x", b = 1, c = true)` as a JSON object; the engine checks its fields.
fn literals(meta: &ParseNestedMeta) -> syn::Result<Map<String, Value>> {
    let mut out = Map::new();
    meta.parse_nested_meta(|field| {
        let value = match field.value()?.parse::<Lit>()? {
            Lit::Str(s) => json!(s.value()),
            Lit::Int(i) => json!(i.base10_parse::<u64>()?),
            Lit::Bool(b) => json!(b.value),
            other => {
                return Err(syn::Error::new(
                    other.span(),
                    "a value here is text, a whole number, true or false",
                ));
            }
        };
        out.insert(ident(&field.path), value);
        Ok(())
    })?;
    Ok(out)
}

/// `mcp` or `mcp(tool = "..", description = "..", auth = "..", rate_limit(..), idempotent = true)`.
fn mcp(meta: &ParseNestedMeta) -> syn::Result<Map<String, Value>> {
    let mut out = Map::new();
    if !meta.input.peek(syn::token::Paren) {
        return Ok(out);
    }
    meta.parse_nested_meta(|field| {
        let key = ident(&field.path);
        if key == "rate_limit" {
            out.insert("rateLimit".into(), Value::Object(literals(&field)?));
            return Ok(());
        }
        if key == "idempotent" {
            let on: syn::LitBool = field.value()?.parse()?;
            out.insert(key, json!(on.value));
            return Ok(());
        }
        let text = field.value()?.parse::<LitStr>()?.value();
        let value = match key.as_str() {
            "tool" | "description" => json!(text),
            "auth" if ["required", "optional", "public"].contains(&text.as_str()) => json!({ "mode": text }),
            _ => return Err(field.error("mcp takes tool, description, auth (required, optional or public), rate_limit(..) and idempotent")),
        };
        out.insert(key, value);
        Ok(())
    })?;
    Ok(out)
}

fn ident(path: &syn::Path) -> String {
    path.get_ident()
        .map(ToString::to_string)
        .unwrap_or_default()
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
        let msg = "auth, status, errors, idempotency and rate_limit belong to an http route: add `http = \"POST /path\"`";
        return Err(syn::Error::new_spanned(&item.sig.ident, msg));
    }
    let mut ir =
        json!({ "name": o.name.unwrap_or_else(|| fn_name.clone()), "steps": lowered.steps });
    if !o.trigger.is_empty() {
        ir["trigger"] = Value::Object(o.trigger);
    }
    if !o.tags.is_empty() {
        ir["tags"] = Value::Object(o.tags);
    }
    if let Some(timeout) = o.timeout {
        ir["timeout"] = timeout;
    }
    for (flag, on) in o.flags {
        ir[flag] = on;
    }
    if let Some(result) = lowered.result {
        ir["result"] = result;
    }
    Ok(Workflow {
        id: o.id,
        fn_name,
        ir,
        nodes: lowered.nodes,
        lines: lowered.lines,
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

        assert_eq!(found[0].lines, Lines::from([("/steps/0".into(), (6, 6))]));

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
