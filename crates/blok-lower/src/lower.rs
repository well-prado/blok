//! Lowers a `#[workflow]` body to the workflow IR (the JSON a workflow file holds): each `step`
//! becomes a step, `if` a condition, `parallel!` a parallel block, `for` an `each`, `wait_for`
//! and `sleep` waits, `fail` a fail, and the returned value the result. Anything else is refused
//! at its own span, so the error points at the line to move into a node.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Number, Value, json};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    BinOp, Block, Expr, ExprBinary, ExprCall, ExprClosure, ExprForLoop, ExprIf, ExprLit, Ident,
    Lit, Local, Macro, Member, Pat, Stmt, Token, UnOp,
};

use crate::lines::{self, Lines};

/// Names the engine gives meaning to; a step or wait cannot take them.
pub(crate) const RESERVED: &[&str] = &["request", "env", "prev", "item", "error", "auth"];

pub(crate) const COMPARES: &str = "a condition compares a field with a value (`==`, `!=`, `>`, `>=`, `<`, `<=`), joined by `&&`, `||` and `!`";

/// The workflow a body lowers to, and the node paths its steps name.
pub(crate) struct Lowered {
    pub(crate) steps: Vec<Value>,
    pub(crate) result: Option<Value>,
    /// Each node path once, as written: resolved later to the node's id.
    pub(crate) nodes: Vec<(String, syn::Path)>,
    pub(crate) lines: Lines,
}

#[derive(Default)]
pub(crate) struct Lower {
    /// A Rust name in the body → the workflow scope name it reads (`invoice` → `item`).
    names: BTreeMap<String, String>,
    /// Step and wait names already taken: each is unique in a workflow.
    used: BTreeSet<String>,
    nodes: Vec<(String, syn::Path)>,
}

fn error<T>(span: &impl Spanned, message: &str) -> syn::Result<T> {
    Err(syn::Error::new(span.span(), message))
}

fn place(entry: &mut Value, written: &impl Spanned) {
    let span = written.span();
    let line = |at: usize| u32::try_from(at).unwrap_or(u32::MAX);
    lines::note(entry, line(span.start().line), line(span.end().line));
}

pub fn unraw(ident: &Ident) -> String {
    let text = ident.to_string();
    text.strip_prefix("r#")
        .map_or(text.clone(), ToOwned::to_owned)
}

/// Strips `?`, `.await` and parentheses: they change nothing in the graph.
fn peel(mut expr: &Expr) -> &Expr {
    loop {
        expr = match expr {
            Expr::Try(e) => &e.expr,
            Expr::Await(e) => &e.base,
            Expr::Paren(e) => &e.expr,
            _ => return expr,
        };
    }
}

fn is_macro(mac: &Macro, name: &str) -> bool {
    mac.path.segments.last().is_some_and(|s| s.ident == name)
}

fn callee(call: &ExprCall) -> Option<String> {
    match &*call.func {
        Expr::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

fn text_arg(call: &ExprCall, index: usize, what: &str) -> syn::Result<String> {
    match call.args.iter().nth(index) {
        Some(Expr::Lit(ExprLit {
            lit: Lit::Str(s), ..
        })) => Ok(s.value()),
        Some(other) => error(other, &format!("{what} is a string literal")),
        None => error(call, &format!("give {what}")),
    }
}

impl Lower {
    /// Binds the workflow's parameters: a `Request<..>` reads `request`, an `Auth` reads `auth`.
    pub(crate) fn param(&mut self, ident: &Ident, ty: &syn::Type) -> syn::Result<()> {
        let kind = match ty {
            syn::Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
            _ => None,
        };
        let scope = match kind.as_deref() {
            Some("Request") => "request",
            Some("Auth") => "auth",
            _ => {
                return error(
                    ty,
                    "a workflow takes `request: Request<Body>` and `auth: Auth`",
                );
            }
        };
        self.names.insert(unraw(ident), scope.to_owned());
        Ok(())
    }

    pub(crate) fn body(mut self, block: &Block) -> syn::Result<Lowered> {
        let (mut steps, result) = self.stmts(&block.stmts, true)?;
        let lines = lines::take(&mut steps);
        Ok(Lowered {
            steps,
            result,
            lines,
            nodes: self.nodes,
        })
    }

    /// Lowers statements in order; at the top, the last one may return the result.
    fn stmts(&mut self, stmts: &[Stmt], top: bool) -> syn::Result<(Vec<Value>, Option<Value>)> {
        let mut out = Vec::new();
        for (index, stmt) in stmts.iter().enumerate() {
            let last = index + 1 == stmts.len();
            if let Some(ret) = top.then(|| returned(stmt, last)).flatten() {
                return Ok((out, self.result(ret)?));
            }
            if let Some(Value::Object(prev)) = out.last()
                && prev.contains_key("fail")
            {
                return error(stmt, "this code never runs: it comes after a `fail`");
            }
            match stmt {
                Stmt::Local(local) => self.local(local, &mut out)?,
                Stmt::Expr(expr, _) => self.expr_stmt(expr, &mut out)?,
                Stmt::Macro(m) if is_macro(&m.mac, "parallel") => {
                    out.push(self.parallel(&m.mac, None)?);
                }
                other => return error(other, "a workflow runs steps; move this into a node"),
            }
            if let Some(entry) = out.last_mut() {
                place(entry, stmt);
            }
        }
        Ok((out, None))
    }

    fn result(&mut self, expr: &Expr) -> syn::Result<Option<Value>> {
        match expr {
            Expr::Tuple(t) if t.elems.is_empty() => Ok(None),
            other => self.value(other).map(Some),
        }
    }

    /// A body in a block of its own (`if`, `for`, a closure): its Rust names stay inside.
    fn nested(&mut self, stmts: &[Stmt]) -> syn::Result<Vec<Value>> {
        let saved = self.names.clone();
        let lowered = self.stmts(stmts, false);
        self.names = saved;
        Ok(lowered?.0)
    }
}

/// The value a workflow returns: `Ok(x)` last, or `return Ok(x);` last.
fn returned(stmt: &Stmt, last: bool) -> Option<&Expr> {
    let expr = match stmt {
        Stmt::Expr(Expr::Return(r), _) => r.expr.as_deref()?,
        Stmt::Expr(e, None) if last => e,
        _ => return None,
    };
    match expr {
        Expr::Call(call) if callee(call).as_deref() == Some("Ok") && call.args.len() == 1 => {
            call.args.first()
        }
        _ => None,
    }
}

impl Lower {
    fn local(&mut self, local: &Local, out: &mut Vec<Value>) -> syn::Result<()> {
        let Some(init) = &local.init else {
            return error(local, "a `let` in a workflow holds a step's output");
        };
        if let Some((_, diverge)) = &init.diverge {
            return error(diverge, "a workflow has no `let .. else`");
        }
        let pat = match &local.pat {
            Pat::Type(typed) => &*typed.pat,
            other => other,
        };
        match peel(&init.expr) {
            Expr::Macro(m) if is_macro(&m.mac, "parallel") => {
                out.push(self.parallel(&m.mac, Some(pat))?);
            }
            expr => out.push(self.action(expr, binding(pat)?)?),
        }
        Ok(())
    }

    fn expr_stmt(&mut self, expr: &Expr, out: &mut Vec<Value>) -> syn::Result<()> {
        match peel(expr) {
            Expr::If(e) => out.push(self.conditions(e)?),
            Expr::ForLoop(f) => out.push(self.each(f)?),
            Expr::Macro(m) if is_macro(&m.mac, "parallel") => {
                out.push(self.parallel(&m.mac, None)?);
            }
            Expr::Return(r) => return error(r, "a workflow returns once, at its end"),
            other => out.push(self.action(other, None)?),
        }
        Ok(())
    }

    /// A step, a wait or a fail, with what is chained after it (`.undo`, `.on_error`, `.timeout`).
    fn action(&mut self, expr: &Expr, name: Option<&Ident>) -> syn::Result<Value> {
        let mut chain = Vec::new();
        let mut base = peel(expr);
        while let Expr::MethodCall(m) = base {
            chain.push(m);
            base = peel(&m.receiver);
        }
        let Expr::Call(call) = base else {
            return error(
                expr,
                "a workflow calls `step`, `wait_for`, `sleep` or `fail`; move this into a node",
            );
        };
        match callee(call).as_deref() {
            Some("step") => self.step(call, name, &chain),
            Some("wait_for") => self.wait(call, name, &chain, "event"),
            Some("sleep") => self.wait(call, name, &chain, "for"),
            Some("fail") if name.is_none() && chain.is_empty() => {
                Ok(json!({ "fail": text_arg(call, 0, "the error code")? }))
            }
            _ => error(
                expr,
                "a workflow calls `step`, `wait_for`, `sleep` or `fail`; move this into a node",
            ),
        }
    }
}

/// `.retries(n)`: a whole number the step's retries are capped at (BLOK-178).
fn retries_arg(link: &syn::ExprMethodCall) -> syn::Result<u32> {
    let usage = "`.retries(n)` takes a whole number: `.retries(0)`";
    match link.args.first().map(peel) {
        Some(Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(n),
            ..
        })) if link.args.len() == 1 => n.base10_parse::<u32>(),
        _ => error(link, usage),
    }
}

/// The name a `let` gives: `let order = ..` names the step `order`; `let _ = ..` leaves it free.
fn binding(pat: &Pat) -> syn::Result<Option<&Ident>> {
    match pat {
        Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none() => Ok(Some(&p.ident)),
        Pat::Wild(_) => Ok(None),
        other => error(
            other,
            "name the output with one word: `let order = step(..)`",
        ),
    }
}

impl Lower {
    fn step(
        &mut self,
        call: &ExprCall,
        name: Option<&Ident>,
        chain: &[&syn::ExprMethodCall],
    ) -> syn::Result<Value> {
        let mut args = call.args.iter();
        let (Some(Expr::Path(node)), Some(input), None) = (args.next(), args.next(), args.next())
        else {
            return error(call, "write `step(node, Input { field: value })`");
        };
        let path = &node.path;
        let key = path_text(path)?;
        if !self.nodes.iter().any(|(k, _)| k == &key) {
            self.nodes.push((key.clone(), path.clone()));
        }
        let inputs = self.inputs(input)?;
        let fallback = path
            .segments
            .last()
            .map_or(String::new(), |s| unraw(&s.ident));
        let step_name = self.claim(name, &fallback, call)?;
        let mut step = json!({ "name": step_name, "node": key });
        if !inputs.is_empty() {
            step["inputs"] = Value::Object(inputs);
        }
        for link in chain.iter().rev() {
            if link.method == "retries" {
                step["retries"] = json!(retries_arg(link)?);
                continue;
            }
            if link.method == "never_store" && link.args.is_empty() {
                step["neverStore"] = json!(true);
                continue;
            }
            let Some(Expr::Closure(closure)) = link.args.first().filter(|_| link.args.len() == 1)
            else {
                return error(
                    link,
                    "`.undo` and `.on_error` take a closure: `|out| step(..)`",
                );
            };
            let (field, scope) = match link.method.to_string().as_str() {
                "undo" => ("undo", step_name.clone()),
                "on_error" => ("onError", "error".to_owned()),
                _ => {
                    return error(
                        &link.method,
                        "a step takes `.undo(..)`, `.on_error(..)`, `.retries(n)` and `.never_store()`",
                    );
                }
            };
            step[field] = Value::Array(self.closure(closure, &scope)?);
        }
        Ok(step)
    }

    /// A step's input: a struct literal, whose fields are the step's inputs.
    fn inputs(&mut self, input: &Expr) -> syn::Result<Map<String, Value>> {
        match input {
            Expr::Struct(_) => match self.value(input)? {
                Value::Object(map) => Ok(map),
                _ => error(input, "a step's input is a struct"),
            },
            Expr::Tuple(t) if t.elems.is_empty() => Ok(Map::new()),
            other => error(
                other,
                "a step's input is a struct literal: `Input { field: value }`",
            ),
        }
    }

    /// `.undo(|out| ..)` and `.on_error(|error| ..)`: the parameter reads `scope`.
    fn closure(&mut self, closure: &ExprClosure, scope: &str) -> syn::Result<Vec<Value>> {
        let saved = self.names.clone();
        let mut params = closure.inputs.iter();
        match (params.next(), params.next()) {
            (None | Some(Pat::Wild(_)), None) => {}
            (Some(Pat::Ident(p)), None) => {
                self.names.insert(unraw(&p.ident), scope.to_owned());
            }
            _ => return error(&closure.inputs, "the closure takes one name: `|out| ..`"),
        }
        let lowered = match &*closure.body {
            Expr::Block(b) => self.stmts(&b.block.stmts, false).map(|(steps, _)| steps),
            other => {
                let mut out = Vec::new();
                self.expr_stmt(other, &mut out).map(|()| {
                    for entry in &mut out {
                        place(entry, other);
                    }
                    out
                })
            }
        };
        self.names = saved;
        lowered
    }

    fn wait(
        &mut self,
        call: &ExprCall,
        name: Option<&Ident>,
        chain: &[&syn::ExprMethodCall],
        kind: &str,
    ) -> syn::Result<Value> {
        let what = if kind == "event" {
            "the event's name"
        } else {
            "how long (\"1d\")"
        };
        let arg = text_arg(call, 0, what)?;
        let mut spec = json!({});
        spec[kind] = Value::String(arg.clone());
        for link in chain {
            let timeout = (kind == "event" && link.method == "timeout" && link.args.len() == 1)
                .then(|| link.args.first())
                .flatten();
            let Some(Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            })) = timeout
            else {
                return error(link, "a wait for an event takes `.timeout(\"15m\")`");
            };
            spec["timeout"] = Value::String(s.value());
        }
        let fallback = if kind == "event" { arg } else { String::new() };
        let mut wait = json!({ "wait": spec });
        if name.is_some() || !fallback.is_empty() {
            wait["name"] = Value::String(self.claim(name, &fallback, call)?);
        }
        Ok(wait)
    }

    /// `let (a, b) = parallel!(step(..), step(..))`: the steps run together.
    fn parallel(&mut self, mac: &Macro, pat: Option<&Pat>) -> syn::Result<Value> {
        let args = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)?;
        let names: Vec<Option<&Ident>> = match pat {
            None | Some(Pat::Wild(_)) => vec![None; args.len()],
            Some(Pat::Tuple(t)) if t.elems.len() == args.len() => {
                t.elems.iter().map(binding).collect::<syn::Result<_>>()?
            }
            Some(other) => {
                return error(
                    other,
                    "bind one name per step: `let (a, b) = parallel!(..)`",
                );
            }
        };
        let mut branches = Vec::new();
        for (arg, name) in args.iter().zip(names) {
            let mut branch = self.action(arg, name)?;
            place(&mut branch, arg);
            if branch.get("node").is_none() {
                return error(arg, "`parallel!` runs steps");
            }
            branches.push(branch);
        }
        Ok(json!({ "parallel": branches }))
    }

    /// `if a.b > 1 { .. } else if .. { .. } else { .. }` → one `conditions` entry.
    fn conditions(&mut self, first: &ExprIf) -> syn::Result<Value> {
        let mut branches = Vec::new();
        let mut current = first;
        loop {
            let condition = self.condition(&current.cond)?;
            let steps = self.nested(&current.then_branch.stmts)?;
            branches.push(json!({ "if": condition, "steps": steps }));
            match current.else_branch.as_ref().map(|(_, e)| &**e) {
                None => break,
                Some(Expr::If(next)) => current = next,
                Some(Expr::Block(b)) => {
                    branches.push(json!({ "else": self.nested(&b.block.stmts)? }));
                    break;
                }
                Some(other) => return error(other, "write `else { .. }` or `else if .. { .. }`"),
            }
        }
        Ok(json!({ "conditions": branches }))
    }

    /// `for x in list { step(..) }` → the step runs once per item, one at a time.
    fn each(&mut self, for_loop: &ExprForLoop) -> syn::Result<Value> {
        let list = self.template(&for_loop.expr)?;
        let saved = self.names.clone();
        match &*for_loop.pat {
            Pat::Ident(p) => {
                self.names.insert(unraw(&p.ident), "item".to_owned());
            }
            Pat::Wild(_) => {}
            other => return error(other, "name the item with one word: `for invoice in ..`"),
        }
        let lowered = self.stmts(&for_loop.body.stmts, false);
        self.names = saved;
        let mut steps = lowered?.0;
        let (Some(mut step), true) = (steps.pop(), steps.is_empty()) else {
            return error(
                &for_loop.body,
                "a `for` in a workflow runs one step per item",
            );
        };
        if step.get("node").is_none() {
            return error(
                &for_loop.body,
                "a `for` in a workflow runs one step per item",
            );
        }
        step["each"] = Value::String(list);
        step["concurrency"] = json!(1);
        Ok(step)
    }
}

impl Lower {
    /// A condition the engine evaluates: `${a.b}`, `${a.b} == false`, `${a.b} > 1000`, or such
    /// comparisons joined by `&&`, `||` and `!`.
    fn condition(&self, expr: &Expr) -> syn::Result<String> {
        match expr {
            Expr::Paren(p) => self.condition(&p.expr),
            Expr::Unary(u) if matches!(u.op, UnOp::Not(_)) => match unparen(&u.expr) {
                inner @ (Expr::Binary(_) | Expr::Unary(_)) => {
                    Ok(format!("!({})", self.condition(inner)?))
                }
                inner => Ok(format!("{} == false", self.template(inner)?)),
            },
            Expr::Binary(b) => match logical(&b.op) {
                Some(op) => {
                    let (left, right) = (self.operand(&b.left, op)?, self.operand(&b.right, op)?);
                    Ok(format!("{left} {op} {right}"))
                }
                None => self.comparison(b),
            },
            other => self.template(other),
        }
    }

    /// One side of `&&` or `||`, in parentheses when it joins with the other one.
    fn operand(&self, side: &Expr, op: &str) -> syn::Result<String> {
        let text = self.condition(side)?;
        Ok(match unparen(side) {
            Expr::Binary(b) if logical(&b.op).is_some_and(|other| other != op) => {
                format!("({text})")
            }
            _ => text,
        })
    }

    fn comparison(&self, b: &ExprBinary) -> syn::Result<String> {
        let op = match b.op {
            BinOp::Eq(_) => "==",
            BinOp::Ne(_) => "!=",
            BinOp::Gt(_) => ">",
            BinOp::Ge(_) => ">=",
            BinOp::Lt(_) => "<",
            BinOp::Le(_) => "<=",
            _ => return error(b, COMPARES),
        };
        let right = match literal(&b.right) {
            Some(Value::String(text)) if !text.contains('\'') => format!("'{text}'"),
            Some(Value::String(_)) => return error(&b.right, "this text has a quote"),
            Some(value) => value.to_string(),
            None => self.template(&b.right)?,
        };
        Ok(format!("{} {op} {right}", self.template(&b.left)?))
    }

    /// A read the engine resolves at run time: `${order.total}`.
    fn template(&self, expr: &Expr) -> syn::Result<String> {
        Ok(format!("${{{}}}", self.path(expr)?.join(".")))
    }

    fn path(&self, expr: &Expr) -> syn::Result<Vec<String>> {
        match expr {
            Expr::Paren(p) => self.path(&p.expr),
            Expr::Field(f) => {
                let mut path = self.path(&f.base)?;
                path.push(match &f.member {
                    Member::Named(ident) => unraw(ident),
                    Member::Unnamed(index) => index.index.to_string(),
                });
                Ok(path)
            }
            Expr::Path(p) if p.qself.is_none() => {
                let root = p.path.get_ident().and_then(|i| self.names.get(&unraw(i)));
                match root {
                    Some(root) => Ok(vec![root.clone()]),
                    None => error(
                        p,
                        "this is not a step, a parameter or a loop item of the workflow",
                    ),
                }
            }
            other => error(
                other,
                "a workflow passes fields of steps and parameters; move this computation into a node",
            ),
        }
    }

    /// The JSON of a step input or of the result: literals, structs, lists and reads.
    fn value(&mut self, expr: &Expr) -> syn::Result<Value> {
        if let Some(value) = literal(expr) {
            return Ok(value);
        }
        match expr {
            Expr::Paren(p) => self.value(&p.expr),
            Expr::Struct(s) => {
                if let Some(rest) = &s.rest {
                    return error(rest, "write every field: a workflow has no `..`");
                }
                let mut map = Map::new();
                for field in &s.fields {
                    let Member::Named(key) = &field.member else {
                        return error(&field.member, "a step input has named fields");
                    };
                    map.insert(unraw(key), self.value(&field.expr)?);
                }
                Ok(Value::Object(map))
            }
            Expr::Array(a) => a.elems.iter().map(|e| self.value(e)).collect(),
            Expr::Macro(m) if is_macro(&m.mac, "vec") => {
                let items = m
                    .mac
                    .parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)?;
                items.iter().map(|e| self.value(e)).collect()
            }
            Expr::Path(p) if p.path.is_ident("None") => Ok(Value::Null),
            Expr::Call(c)
                if matches!(callee(c).as_deref(), Some("Some" | "from")) && c.args.len() == 1 =>
            {
                c.args
                    .first()
                    .map_or(Ok(Value::Null), |arg| self.value(arg))
            }
            Expr::MethodCall(m)
                if m.args.is_empty()
                    && ["to_string", "to_owned", "into", "clone"]
                        .iter()
                        .any(|n| m.method == n) =>
            {
                self.value(&m.receiver)
            }
            other => self.template(other).map(Value::String),
        }
    }

    /// Takes a step or wait name: the binding's, else `fallback` with a number if it is taken.
    fn claim(
        &mut self,
        ident: Option<&Ident>,
        fallback: &str,
        at: &impl Spanned,
    ) -> syn::Result<String> {
        if let Some(ident) = ident {
            let name = unraw(ident);
            if RESERVED.contains(&name.as_str()) {
                return error(
                    ident,
                    &format!("`{name}` means something else in a workflow; pick another name"),
                );
            }
            if !self.used.insert(name.clone()) {
                return error(
                    ident,
                    &format!("two steps are named `{name}`; give this one another name"),
                );
            }
            self.names.insert(name.clone(), name.clone());
            return Ok(name);
        }
        let mut name = fallback.to_owned();
        let mut n = 2;
        while RESERVED.contains(&name.as_str()) || self.used.contains(&name) {
            name = format!("{fallback}_{n}");
            n += 1;
        }
        if name.is_empty() {
            return error(at, "name this step: `let name = ..`");
        }
        self.used.insert(name.clone());
        Ok(name)
    }
}

/// A literal as JSON: text, a number (with its minus), true or false.
fn literal(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::Lit(ExprLit { lit, .. }) => match lit {
            Lit::Str(s) => Some(Value::String(s.value())),
            Lit::Char(c) => Some(Value::String(c.value().to_string())),
            Lit::Bool(b) => Some(Value::Bool(b.value)),
            Lit::Int(i) => i.base10_parse::<i64>().ok().map(Value::from),
            Lit::Float(f) => f
                .base10_parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map(Value::Number),
            _ => None,
        },
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => match literal(&u.expr)? {
            Value::Number(n) => n.as_i64().map(|i| Value::from(-i)).or_else(|| {
                n.as_f64()
                    .and_then(|f| Number::from_f64(-f))
                    .map(Value::Number)
            }),
            _ => None,
        },
        _ => None,
    }
}

/// The node path as written, `risk::fraud_check`: the key later resolved to the node's id.
fn path_text(path: &syn::Path) -> syn::Result<String> {
    let mut parts = Vec::new();
    for segment in &path.segments {
        if !segment.arguments.is_none() {
            return error(segment, "name the node without generics");
        }
        parts.push(segment.ident.to_string());
    }
    let joined = parts.join("::");
    Ok(if path.leading_colon.is_some() {
        format!("::{joined}")
    } else {
        joined
    })
}

fn unparen(mut expr: &Expr) -> &Expr {
    while let Expr::Paren(p) = expr {
        expr = &p.expr;
    }
    expr
}

fn logical(op: &BinOp) -> Option<&'static str> {
    match op {
        BinOp::And(_) => Some("&&"),
        BinOp::Or(_) => Some("||"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn lower(body: &Block) -> syn::Result<Lowered> {
        let mut lower = Lower::default();
        lower.param(&parse_quote!(request), &parse_quote!(Request<In>))?;
        lower.body(body)
    }

    #[test]
    fn a_loop_a_sleep_and_conditions_lower_to_the_graph() -> syn::Result<()> {
        let out = lower(&parse_quote!({
            let due = step(
                list_due,
                Days {
                    days: 3,
                    who: request.body.who,
                },
            )
            .await?;
            for invoice in due.items {
                step(
                    send_reminder,
                    Remind {
                        to: invoice.email,
                        n: -2,
                        rate: 1.5,
                        vip: true,
                    },
                )
                .await?;
            }
            sleep("1d").await?;
            if !due.empty {
                fail("nothing_due");
            } else if due.count >= 10 {
                step(notify, Note { text: "many" }).await?;
            }
            Ok(Summary {
                reminded: due.count,
            })
        }))?;
        let expected = json!([
            { "name": "due", "node": "list_due", "inputs": { "days": 3, "who": "${request.body.who}" } },
            { "name": "send_reminder", "node": "send_reminder", "each": "${due.items}", "concurrency": 1,
              "inputs": { "n": -2, "rate": 1.5, "to": "${item.email}", "vip": true } },
            { "wait": { "for": "1d" } },
            { "conditions": [
                { "if": "${due.empty} == false", "steps": [{ "fail": "nothing_due" }] },
                { "if": "${due.count} >= 10", "steps": [
                    { "name": "notify", "node": "notify", "inputs": { "text": "many" } }] }
            ] }
        ]);
        assert_eq!(Value::Array(out.steps), expected);
        assert_eq!(out.result, Some(json!({ "reminded": "${due.count}" })));
        let nodes: Vec<_> = out.nodes.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(nodes, ["list_due", "send_reminder", "notify"]);
        Ok(())
    }

    fn refused() -> [(Block, &'static str); 7] {
        [
            (
                parse_quote!({
                    let now = Instant::now();
                    Ok(())
                }),
                "a workflow calls `step`",
            ),
            (
                parse_quote!({
                    let a = step(x, I {}).await?;
                    let a = step(y, I {}).await?;
                    Ok(())
                }),
                "two steps are named `a`",
            ),
            (
                parse_quote!({
                    let a = step(x, I {}).await?;
                    if a.n + a.m {
                        fail("x");
                    }
                    Ok(())
                }),
                "joined by `&&`, `||` and `!`",
            ),
            (
                parse_quote!({
                    let a = step(x, I { n: len(1) }).await?;
                    Ok(())
                }),
                "move this computation into a node",
            ),
            (
                parse_quote!({
                    fail("x");
                    step(y, I {}).await?;
                    Ok(())
                }),
                "never runs",
            ),
            (
                parse_quote!({
                    let error = step(x, I {}).await?;
                    Ok(())
                }),
                "means something else",
            ),
            (
                parse_quote!({
                    let a = step(x, I { v: other.f }).await?;
                    Ok(())
                }),
                "not a step, a parameter",
            ),
        ]
    }

    #[test]
    fn code_outside_the_subset_is_refused() {
        let cases = refused();
        for (body, says) in cases {
            let refusal = lower(&body)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(
                refusal.contains(says),
                "expected \"{says}\", got \"{refusal}\""
            );
        }
    }
}
