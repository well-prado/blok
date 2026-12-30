//! A workflow written in TypeScript, lowered to the same graph as one written in Rust:
//! `export default workflow({ trigger: http.post("/orders") }, async ({ request, step }) => { .. })`.
//! The subset is the Rust one in TypeScript's words: `await step(node, { .. })`, `if`,
//! `Promise.all([..])`, `for (const x of list)`, `waitFor`, `sleep`, `fail`, `try`/`catch` and
//! `return`. Anything else is refused at its line, telling the author to move it into a node.
use std::collections::{BTreeMap, BTreeSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, BinaryExpression, BinaryOperator, BindingPattern,
    CallExpression, Expression, ForOfStatement, ForStatementLeft, FormalParameters, IfStatement,
    LogicalOperator, ObjectExpression, ObjectPropertyKind, Program, Statement, TemplateLiteral,
    TryStatement, UnaryOperator, VariableDeclaration,
};
use oxc_diagnostics::LabeledSpan;
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use serde_json::{Map, Number, Value, json};

use crate::Workflow;
use crate::lines::{self, Lines};
use crate::lower::{COMPARES, RESERVED};

const ACTIONS: &str =
    "a workflow calls `step`, `waitFor`, `sleep` or `fail`; move this into a node";

struct Refusal {
    at: u32,
    message: String,
}

type Lowered<T> = Result<T, Refusal>;

/// A binding's name and where it is written.
type Name<'n> = (&'n str, Span);

fn place(entry: &mut Value, span: Span) {
    lines::note(entry, span.start, span.end);
}

fn refuse<T>(span: Span, message: impl Into<String>) -> Lowered<T> {
    Err(Refusal {
        at: span.start,
        message: message.into(),
    })
}

/// The TypeScript path blokctl reads as a node id: `shop/create-order@1` is `shop.createOrder`,
/// and `@2` is `shop.createOrderV2`.
pub fn ts_path(node_id: &str) -> String {
    let (name, version) = node_id.split_once('@').unwrap_or((node_id, "1"));
    let path = name.split('/').map(camel).collect::<Vec<_>>().join(".");
    if version == "1" {
        path
    } else {
        format!("{path}V{version}")
    }
}

fn camel(segment: &str) -> String {
    let mut out = String::new();
    let words = segment.split(['-', '_', '.']).filter(|w| !w.is_empty());
    for (index, word) in words.enumerate() {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            if index == 0 {
                out.push(first);
            } else {
                out.extend(first.to_uppercase());
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

/// Lowers the `export default workflow(..)` of a TypeScript file, named `name` unless its options
/// name it; `None` for a file without one, such as a module of shared types. `ids` reads a node
/// path (`shop.createOrder`) as a node id. An error is `line:column: message`.
pub fn typescript(
    source: &str,
    name: &str,
    ids: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Workflow>, String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
    let at = |offset: usize, message: &str| format!("{}: {message}", line_column(source, offset));
    if let Some(error) = parsed.errors.first() {
        let label = error.labels.as_ref().and_then(|labels| labels.first());
        return Err(at(label.map_or(0, LabeledSpan::offset), &error.message));
    }
    let lowered = match default_export(&parsed.program) {
        None => return Ok(None),
        Some(Ok(call)) => lower_workflow(call, name, ids),
        Some(Err(refusal)) => Err(refusal),
    };
    lowered
        .map(|mut workflow| {
            workflow.lines = in_lines(workflow.lines, source);
            Some(workflow)
        })
        .map_err(|r| at(r.at as usize, &r.message))
}

/// The parser knows offsets; a person reads lines.
fn in_lines(offsets: Lines, source: &str) -> Lines {
    let breaks: Vec<usize> = source.match_indices('\n').map(|(at, _)| at).collect();
    let line = |offset: u32| {
        let before = breaks.partition_point(|at| *at < offset as usize);
        u32::try_from(before + 1).unwrap_or(u32::MAX)
    };
    offsets
        .into_iter()
        .map(|(at, (first, last))| (at, (line(first), line(last))))
        .collect()
}

fn line_column(source: &str, offset: usize) -> String {
    let before = source.get(..offset).unwrap_or(source);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!("{line}:{column}")
}

const USAGE: &str = "write `export default workflow({ trigger: http.post(\"/path\") }, async ({ request, step }) => { .. })`";

fn default_export<'p, 'a>(program: &'p Program<'a>) -> Option<Lowered<&'p CallExpression<'a>>> {
    program.body.iter().find_map(|stmt| {
        let Statement::ExportDefaultDeclaration(export) = stmt else {
            return None;
        };
        let call = export
            .declaration
            .as_expression()
            .map(Expression::get_inner_expression);
        Some(match call {
            Some(Expression::CallExpression(call))
                if matches!(&call.callee, Expression::Identifier(f) if f.name == "workflow") =>
            {
                Ok(&**call)
            }
            _ => refuse(export.span, USAGE),
        })
    })
}

fn lower_workflow(
    call: &CallExpression<'_>,
    name: &str,
    ids: &dyn Fn(&str) -> Option<String>,
) -> Lowered<Workflow> {
    let args = expressions(&call.arguments)?;
    let (options, function) = match args.as_slice() {
        [function] => (None, *function),
        [options, function] => (Some(*options), *function),
        _ => return refuse(call.span, USAGE),
    };
    let Expression::ArrowFunctionExpression(arrow) = function.get_inner_expression() else {
        return refuse(function.span(), USAGE);
    };
    if !arrow.r#async || arrow.expression {
        let message = "the workflow is an `async` arrow function with its body in braces";
        return refuse(arrow.span, message);
    }
    let mut lower = Lower {
        names: BTreeMap::new(),
        used: BTreeSet::new(),
        ids,
    };
    lower.params(&arrow.params)?;
    let (mut steps, result) = lower.stmts(&arrow.body.statements, true)?;
    let lines = lines::take(&mut steps);
    let Options {
        id,
        title,
        timeout,
        trigger,
        tags,
        flags,
    } = options.map_or_else(|| Ok(Options::default()), workflow_options)?;
    let mut ir = json!({ "name": title.unwrap_or_else(|| name.to_owned()), "steps": steps });
    if !trigger.is_empty() {
        ir["trigger"] = Value::Object(trigger);
    }
    if let Some(tags) = tags {
        ir["tags"] = tags;
    }
    if let Some(timeout) = timeout {
        ir["timeout"] = timeout;
    }
    for (flag, on) in flags {
        ir[flag] = on;
    }
    if let Some(result) = result {
        ir["result"] = result;
    }
    Ok(Workflow {
        id,
        fn_name: name.to_owned(),
        ir,
        nodes: Vec::new(),
        lines,
    })
}

fn expressions<'e, 'a>(args: &'e [Argument<'a>]) -> Lowered<Vec<&'e Expression<'a>>> {
    args.iter()
        .map(|arg| match arg.as_expression() {
            Some(expr) => Ok(expr),
            None => refuse(arg.span(), "write every argument: a workflow has no `...`"),
        })
        .collect()
}

/// `{ id, name, timeout, trigger, tags }`: the workflow's id, its name, how long a run may take, what
/// starts it and what its runs are about.
#[derive(Default)]
struct Options {
    id: Option<String>,
    title: Option<String>,
    timeout: Option<Value>,
    trigger: Map<String, Value>,
    tags: Option<Value>,
    /// `neverStore` and `continuous`.
    flags: Map<String, Value>,
}

fn workflow_options(expr: &Expression<'_>) -> Lowered<Options> {
    let Expression::ObjectExpression(object) = expr.get_inner_expression() else {
        return refuse(
            expr.span(),
            "the options are an object: `{ trigger: http.post(\"/path\") }`",
        );
    };
    let mut options = Options::default();
    for (key, value) in properties(object)? {
        match key.as_str() {
            "id" => options.id = Some(text(value, "the id")?),
            "name" => options.title = Some(text(value, "the name")?),
            "trigger" => options.trigger = trigger(value)?,
            "timeout" => {
                options.timeout = Some(match value.get_inner_expression() {
                    Expression::ObjectExpression(_) => plain_object(value)?,
                    _ => json!(text(value, "the timeout")?),
                });
            }
            "tags" => options.tags = Some(plain_object(value)?),
            "neverStore" | "continuous" => match value.get_inner_expression() {
                Expression::BooleanLiteral(on) if on.value => {
                    options.flags.insert(key, json!(true));
                }
                Expression::BooleanLiteral(_) => {}
                _ => {
                    return refuse(
                        value.span(),
                        "`neverStore` and `continuous` are true or false",
                    );
                }
            },
            _ => {
                return refuse(
                    value.span(),
                    "a workflow takes id, name, timeout, trigger, tags, neverStore and continuous",
                );
            }
        }
    }
    Ok(options)
}

fn trigger(expr: &Expression<'_>) -> Lowered<Map<String, Value>> {
    let usage = "a trigger is `http.post(\"/path\", { auth, status, errors })`, `cron(\"0 9 * * *\")`, `queue(\"name\")` or `mcp({ tool, description, auth, rateLimit, idempotent })`";
    let Expression::CallExpression(call) = expr.get_inner_expression() else {
        return refuse(expr.span(), usage);
    };
    let args = expressions(&call.arguments)?;
    let mut trigger = Map::new();
    match (&call.callee, args.as_slice()) {
        (Expression::Identifier(f), [schedule]) if f.name == "cron" => {
            let schedule = text(schedule, "the schedule")?;
            trigger.insert("cron".into(), json!({ "schedule": schedule }));
        }
        (Expression::Identifier(f), [queue]) if f.name == "queue" => {
            trigger.insert("queue".into(), json!({ "name": text(queue, "the queue")? }));
        }
        (Expression::Identifier(f), [] | [_]) if f.name == "mcp" => {
            trigger.insert("mcp".into(), mcp(args.first().copied())?);
        }
        (Expression::StaticMemberExpression(m), _) if matches!(&m.object, Expression::Identifier(o) if o.name == "http") =>
        {
            let http = http(m.property.name.as_str(), &args, call.span)?;
            trigger.insert("http".into(), http);
        }
        _ => return refuse(call.span, usage),
    }
    Ok(trigger)
}

fn http(method: &str, args: &[&Expression<'_>], span: Span) -> Lowered<Value> {
    let method = method.to_uppercase();
    let (path, options) = match args {
        [path] => (*path, None),
        [path, options] => (*path, Some(*options)),
        _ => {
            return refuse(
                span,
                "write `http.post(\"/path\", { auth, status, errors })`",
            );
        }
    };
    let route = text(path, "the path")?;
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str())
        || !route.starts_with('/')
    {
        return refuse(span, "write the route as `http.post(\"/checkout\")`");
    }
    let mut http = json!({ "method": method, "path": route });
    let Some(options) = options else {
        return Ok(http);
    };
    let usage = "the route's options are `{ auth, status, errors, idempotency, rateLimit }`";
    let Expression::ObjectExpression(object) = options.get_inner_expression() else {
        return refuse(options.span(), usage);
    };
    for (key, value) in properties(object)? {
        match key.as_str() {
            "auth" => http["auth"] = json!({ "mode": auth_mode(value)? }),
            "status" => http["status"] = json!(status(value)?),
            "idempotency" | "rateLimit" => http[key.as_str()] = plain_object(value)?,
            "errors" => {
                let Expression::ObjectExpression(codes) = value.get_inner_expression() else {
                    return refuse(
                        value.span(),
                        "errors map codes to statuses: `{ not_found: 404 }`",
                    );
                };
                let mut errors = Map::new();
                for (code, status_of) in properties(codes)? {
                    errors.insert(code, json!(status(status_of)?));
                }
                http["errors"] = Value::Object(errors);
            }
            _ => return refuse(value.span(), usage),
        }
    }
    Ok(http)
}

/// `mcp({ tool, description, auth, rateLimit })`: the workflow is a tool for agents (`POST /mcp`).
fn mcp(options: Option<&Expression<'_>>) -> Lowered<Value> {
    let usage = "the tool's options are `{ tool, description, auth, rateLimit, idempotent }`";
    let mut mcp = Map::new();
    let Some(options) = options else {
        return Ok(Value::Object(mcp));
    };
    let Expression::ObjectExpression(object) = options.get_inner_expression() else {
        return refuse(options.span(), usage);
    };
    for (key, value) in properties(object)? {
        let field = match key.as_str() {
            "tool" => json!(text(value, "the tool's name")?),
            "description" => json!(text(value, "the description")?),
            "auth" => json!({ "mode": auth_mode(value)? }),
            "rateLimit" => plain_object(value)?,
            "idempotent" => match literal(value) {
                Some(Value::Bool(on)) => json!(on),
                _ => return refuse(value.span(), "idempotent is true or false"),
            },
            _ => return refuse(value.span(), usage),
        };
        mcp.insert(key, field);
    }
    Ok(Value::Object(mcp))
}

fn auth_mode(expr: &Expression<'_>) -> Lowered<String> {
    let mode = text(expr, "the auth mode")?;
    if ["required", "optional", "public"].contains(&mode.as_str()) {
        return Ok(mode);
    }
    refuse(
        expr.span(),
        "auth is \"required\", \"optional\" or \"public\"",
    )
}

/// `{ limit: 10, per: "1m" }`: an object of literals, as JSON; the engine checks its fields.
fn plain_object(expr: &Expression<'_>) -> Lowered<Value> {
    let Expression::ObjectExpression(object) = expr.get_inner_expression() else {
        return refuse(
            expr.span(),
            "write it as an object: `{ limit: 10, per: \"1m\" }`",
        );
    };
    let mut out = Map::new();
    for (key, value) in properties(object)? {
        let Some(literal) = literal(value) else {
            return refuse(
                value.span(),
                "a value here is text, a number, true or false",
            );
        };
        out.insert(key, literal);
    }
    Ok(Value::Object(out))
}

fn status(expr: &Expression<'_>) -> Lowered<u16> {
    let parsed = match expr.get_inner_expression() {
        Expression::NumericLiteral(n) => n.value.to_string().parse::<u16>().ok(),
        _ => None,
    };
    match parsed {
        Some(code) if (100..=599).contains(&code) => Ok(code),
        _ => refuse(expr.span(), "a status is a number such as 404"),
    }
}

fn text(expr: &Expression<'_>, what: &str) -> Lowered<String> {
    match expr.get_inner_expression() {
        Expression::StringLiteral(s) => Ok(s.value.to_string()),
        other => refuse(other.span(), format!("{what} is a string literal")),
    }
}

fn properties<'o, 'a>(
    object: &'o ObjectExpression<'a>,
) -> Lowered<Vec<(String, &'o Expression<'a>)>> {
    object
        .properties
        .iter()
        .map(|property| match property {
            ObjectPropertyKind::ObjectProperty(p) if !p.computed && !p.method => {
                match p.key.static_name() {
                    Some(key) => Ok((key.into_owned(), &p.value)),
                    None => refuse(p.key.span(), "name the field with one word"),
                }
            }
            other => refuse(
                other.span(),
                "write every field: a workflow has no `...` and no methods",
            ),
        })
        .collect()
}

/// Strips `await`, parentheses and type assertions: they change nothing in the graph.
fn peel<'e, 'a>(mut expr: &'e Expression<'a>) -> &'e Expression<'a> {
    loop {
        expr = match expr.get_inner_expression() {
            Expression::AwaitExpression(e) => &e.argument,
            inner => return inner,
        };
    }
}

fn promise_all<'e, 'a>(expr: &'e Expression<'a>) -> Option<&'e CallExpression<'a>> {
    match peel(expr) {
        Expression::CallExpression(call)
            if call.callee.is_specific_member_access("Promise", "all") =>
        {
            Some(call)
        }
        _ => None,
    }
}

/// A block's statements, or a lone statement (`if (x) fail("no")`) as a block of one.
fn block<'s, 'a>(stmt: &'s Statement<'a>) -> &'s [Statement<'a>] {
    match stmt {
        Statement::BlockStatement(b) => &b.body,
        single => std::slice::from_ref(single),
    }
}

struct Lower<'f> {
    /// A TypeScript name in the body → the workflow scope name it reads (`invoice` → `item`).
    names: BTreeMap<String, String>,
    /// Step and wait names already taken: each is unique in a workflow.
    used: BTreeSet<String>,
    ids: &'f dyn Fn(&str) -> Option<String>,
}

impl Lower<'_> {
    /// `async ({ request, auth, step, waitFor, sleep, fail }) => ..`: `request` and `auth` read
    /// the run's request and caller.
    fn params(&mut self, params: &FormalParameters<'_>) -> Lowered<()> {
        let usage = "the workflow takes `{ request, auth, step, waitFor, sleep, fail }`";
        if params.rest.is_some() || params.items.len() > 1 {
            return refuse(params.span, usage);
        }
        let Some(param) = params.items.first() else {
            return Ok(());
        };
        let BindingPattern::ObjectPattern(object) = &param.pattern else {
            return refuse(param.span, usage);
        };
        if object.rest.is_some() {
            return refuse(object.span, usage);
        }
        for property in &object.properties {
            let key = property.key.static_name().unwrap_or_default();
            let BindingPattern::BindingIdentifier(local) = &property.value else {
                return refuse(property.span, usage);
            };
            match key.as_ref() {
                "request" | "auth" => {
                    self.names.insert(local.name.to_string(), key.into_owned());
                }
                "step" | "waitFor" | "sleep" | "fail" => {}
                _ => return refuse(property.span, usage),
            }
        }
        Ok(())
    }

    /// Lowers statements in order; at the top, the last one may return the result.
    fn stmts(
        &mut self,
        stmts: &[Statement<'_>],
        top: bool,
    ) -> Lowered<(Vec<Value>, Option<Value>)> {
        let mut out = Vec::new();
        for (index, stmt) in stmts.iter().enumerate() {
            if let Some(Value::Object(prev)) = out.last()
                && prev.contains_key("fail")
            {
                return refuse(stmt.span(), "this code never runs: it comes after a `fail`");
            }
            match stmt {
                Statement::ReturnStatement(ret) if top && index + 1 == stmts.len() => {
                    let result = ret.argument.as_ref().map(|a| self.value(a)).transpose()?;
                    return Ok((out, result));
                }
                Statement::ReturnStatement(ret) => {
                    return refuse(ret.span, "a workflow returns once, at its end");
                }
                Statement::VariableDeclaration(d) => out.push(self.declaration(d)?),
                Statement::ExpressionStatement(e) => {
                    out.push(self.expression(&e.expression, None)?);
                }
                Statement::IfStatement(s) => out.push(self.conditions(s)?),
                Statement::ForOfStatement(s) => out.push(self.each(s)?),
                Statement::TryStatement(s) => out.push(self.attempt(s)?),
                Statement::EmptyStatement(_) => {}
                other => {
                    return refuse(other.span(), "a workflow runs steps; move this into a node");
                }
            }
            if let Some(entry) = out.last_mut() {
                place(entry, stmt.span());
            }
        }
        Ok((out, None))
    }

    /// Statements in a block of their own: their TypeScript names stay inside.
    fn nested(
        &mut self,
        stmts: &[Statement<'_>],
        name: Option<(&str, &str)>,
    ) -> Lowered<Vec<Value>> {
        let saved = self.names.clone();
        if let Some((local, scope)) = name {
            self.names.insert(local.to_owned(), scope.to_owned());
        }
        let lowered = self.stmts(stmts, false);
        self.names = saved;
        Ok(lowered?.0)
    }

    fn declaration(&mut self, d: &VariableDeclaration<'_>) -> Lowered<Value> {
        let ([declarator], false) = (&d.declarations[..], d.declare) else {
            return refuse(d.span, "declare one step per `const`");
        };
        let Some(init) = &declarator.init else {
            return refuse(d.span, "a `const` in a workflow holds a step's output");
        };
        match &declarator.id {
            BindingPattern::BindingIdentifier(id) => {
                self.expression(init, Some((id.name.as_str(), id.span)))
            }
            BindingPattern::ArrayPattern(pattern) if pattern.rest.is_none() => {
                let names = pattern
                    .elements
                    .iter()
                    .map(|element| match element.as_ref() {
                        None => Ok(None),
                        Some(BindingPattern::BindingIdentifier(id)) => {
                            Ok(Some((id.name.as_str(), id.span)))
                        }
                        Some(other) => refuse(other.span(), "bind one name per step"),
                    })
                    .collect::<Lowered<Vec<_>>>()?;
                let Some(all) = promise_all(init) else {
                    let message = "bind a list of steps from `await Promise.all([..])`";
                    return refuse(init.span(), message);
                };
                self.parallel(all, Some(&names))
            }
            _ => refuse(
                declarator.span,
                "name the output with one word: `const order = await step(..)`",
            ),
        }
    }

    fn expression(&mut self, expr: &Expression<'_>, name: Option<Name<'_>>) -> Lowered<Value> {
        match promise_all(expr) {
            Some(_) if name.is_some() => refuse(
                expr.span(),
                "bind one name per step: `const [a, b] = await Promise.all([..])`",
            ),
            Some(all) => self.parallel(all, None),
            None => self.action(expr, name),
        }
    }

    /// A step, a wait or a fail.
    fn action(&mut self, expr: &Expression<'_>, name: Option<Name<'_>>) -> Lowered<Value> {
        let Expression::CallExpression(call) = peel(expr) else {
            return refuse(expr.span(), ACTIONS);
        };
        let Expression::Identifier(callee) = &call.callee else {
            return refuse(call.span, ACTIONS);
        };
        let args = expressions(&call.arguments)?;
        match callee.name.as_str() {
            "step" => self.step(call, &args, name),
            "waitFor" => self.wait(call, &args, name, "event"),
            "sleep" => self.wait(call, &args, name, "for"),
            "fail" if name.is_none() && args.len() == 1 => {
                let code = args
                    .first()
                    .map_or(Ok(String::new()), |a| text(a, "the error code"))?;
                Ok(json!({ "fail": code }))
            }
            _ => refuse(call.span, ACTIONS),
        }
    }
}

impl Lower<'_> {
    fn step(
        &mut self,
        call: &CallExpression<'_>,
        args: &[&Expression<'_>],
        name: Option<Name<'_>>,
    ) -> Lowered<Value> {
        let (node, input, options) = match args {
            [node] => (*node, None, None),
            [node, input] => (*node, Some(*input), None),
            [node, input, options] => (*node, Some(*input), Some(*options)),
            _ => return refuse(call.span, "write `step(node, { field: value })`"),
        };
        let key = node_key(node)?;
        let Some(id) = (self.ids)(&key) else {
            let message = format!(
                "`{key}` is not a node of this project: node `shop/create-order@1` is written `shop.createOrder`, and `@2` `shop.createOrderV2`"
            );
            return refuse(node.span(), message);
        };
        let inputs = match input.map(Expression::get_inner_expression) {
            None => Map::new(),
            Some(Expression::ObjectExpression(object)) => self.object(object)?,
            Some(other) => {
                return refuse(
                    other.span(),
                    "a step's input is an object: `{ field: value }`",
                );
            }
        };
        let fallback = key.rsplit('.').next().unwrap_or_default().to_owned();
        let step_name = self.claim(name, &fallback, call.span)?;
        let mut step = json!({ "name": step_name, "node": id });
        if !inputs.is_empty() {
            step["inputs"] = Value::Object(inputs);
        }
        let Some(options) = options else {
            return Ok(step);
        };
        let usage =
            "a step's options are `{ undo: (out) => step(..), retries: 0, neverStore: true }`";
        let Expression::ObjectExpression(object) = options.get_inner_expression() else {
            return refuse(options.span(), usage);
        };
        for (key, value) in properties(object)? {
            match (key.as_str(), value.get_inner_expression()) {
                ("undo", Expression::ArrowFunctionExpression(arrow)) => {
                    step["undo"] = Value::Array(self.closure(arrow, &step_name)?);
                }
                // BLOK-178: the step's `"retries"`, a whole number.
                ("retries", Expression::NumericLiteral(n)) => {
                    let Ok(times) = n.value.to_string().parse::<u32>() else {
                        return refuse(value.span(), usage);
                    };
                    step["retries"] = json!(times);
                }
                ("neverStore", Expression::BooleanLiteral(on)) => {
                    if on.value {
                        step["neverStore"] = json!(true);
                    }
                }
                _ => return refuse(value.span(), usage),
            }
        }
        Ok(step)
    }

    /// `(out) => step(..)`: the parameter reads `scope`.
    fn closure(&mut self, arrow: &ArrowFunctionExpression<'_>, scope: &str) -> Lowered<Vec<Value>> {
        let usage = "the function takes one name: `(out) => ..`";
        let param = match (&arrow.params.items[..], &arrow.params.rest) {
            ([], None) => None,
            ([param], None) => match &param.pattern {
                BindingPattern::BindingIdentifier(id) => Some(id.name.as_str()),
                _ => return refuse(param.span, usage),
            },
            _ => return refuse(arrow.params.span, usage),
        };
        self.nested(&arrow.body.statements, param.map(|p| (p, scope)))
    }

    fn wait(
        &mut self,
        call: &CallExpression<'_>,
        args: &[&Expression<'_>],
        name: Option<Name<'_>>,
        kind: &str,
    ) -> Lowered<Value> {
        let (what, usage) = if kind == "event" {
            (
                "the event's name",
                "write `waitFor(\"paid\", { timeout: \"15m\" })`",
            )
        } else {
            ("how long (\"1d\")", "write `sleep(\"1d\")`")
        };
        let (first, options) = match (args, kind) {
            ([first], _) => (*first, None),
            ([first, options], "event") => (*first, Some(*options)),
            _ => return refuse(call.span, usage),
        };
        let arg = text(first, what)?;
        let mut spec = json!({});
        spec[kind] = Value::String(arg.clone());
        if let Some(options) = options {
            let Expression::ObjectExpression(object) = options.get_inner_expression() else {
                return refuse(options.span(), usage);
            };
            for (key, value) in properties(object)? {
                let what = match key.as_str() {
                    "timeout" => "the timeout",
                    "onTimeout" => "what a timeout does (\"fail\" or \"continue\")",
                    _ => return refuse(value.span(), usage),
                };
                spec[&key] = Value::String(text(value, what)?);
            }
        }
        let fallback = if kind == "event" { arg } else { String::new() };
        let mut wait = json!({ "wait": spec });
        if name.is_some() || !fallback.is_empty() {
            wait["name"] = Value::String(self.claim(name, &fallback, call.span)?);
        }
        Ok(wait)
    }

    /// `const [a, b] = await Promise.all([step(..), step(..)])`: the steps run together.
    fn parallel(
        &mut self,
        call: &CallExpression<'_>,
        names: Option<&[Option<Name<'_>>]>,
    ) -> Lowered<Value> {
        let usage = "write `const [a, b] = await Promise.all([step(..), step(..)])`";
        let args = expressions(&call.arguments)?;
        let [list] = args.as_slice() else {
            return refuse(call.span, usage);
        };
        let Expression::ArrayExpression(list) = list.get_inner_expression() else {
            return refuse(list.span(), usage);
        };
        if names.is_some_and(|names| names.len() != list.elements.len()) {
            return refuse(call.span, "bind one name per step");
        }
        let mut branches = Vec::new();
        for (index, element) in list.elements.iter().enumerate() {
            let Some(expr) = element.as_expression() else {
                return refuse(element.span(), usage);
            };
            let name = names.and_then(|names| names.get(index).copied().flatten());
            let mut branch = self.action(expr, name)?;
            place(&mut branch, expr.span());
            if branch.get("node").is_none() {
                return refuse(expr.span(), "`Promise.all` runs steps");
            }
            branches.push(branch);
        }
        Ok(json!({ "parallel": branches }))
    }
}

impl Lower<'_> {
    /// `if (a.b > 1) { .. } else if (..) { .. } else { .. }` → one `conditions` entry.
    fn conditions(&mut self, first: &IfStatement<'_>) -> Lowered<Value> {
        let mut branches = Vec::new();
        let mut current = first;
        loop {
            let condition = self.condition(&current.test)?;
            let steps = self.nested(block(&current.consequent), None)?;
            branches.push(json!({ "if": condition, "steps": steps }));
            match &current.alternate {
                None => break,
                Some(Statement::IfStatement(next)) => current = next,
                Some(other) => {
                    branches.push(json!({ "else": self.nested(block(other), None)? }));
                    break;
                }
            }
        }
        Ok(json!({ "conditions": branches }))
    }

    /// `for (const x of list) { await step(..) }` → the step runs once per item, one at a time.
    fn each(&mut self, for_of: &ForOfStatement<'_>) -> Lowered<Value> {
        let usage = "write `for (const invoice of list) { await step(..) }`";
        let ForStatementLeft::VariableDeclaration(d) = &for_of.left else {
            return refuse(for_of.left.span(), usage);
        };
        let ([declarator], false) = (&d.declarations[..], for_of.r#await) else {
            return refuse(for_of.span, usage);
        };
        let BindingPattern::BindingIdentifier(item) = &declarator.id else {
            return refuse(declarator.span, usage);
        };
        let list = self.template(&for_of.right)?;
        let mut steps = self.nested(block(&for_of.body), Some((item.name.as_str(), "item")))?;
        let one = "a `for` in a workflow runs one step per item";
        let (Some(mut step), true) = (steps.pop(), steps.is_empty()) else {
            return refuse(for_of.body.span(), one);
        };
        if step.get("node").is_none() {
            return refuse(for_of.body.span(), one);
        }
        step["each"] = Value::String(list);
        step["concurrency"] = json!(1);
        Ok(step)
    }

    /// `try { one step } catch (error) { .. }` → the step's `onError`. The `catch` ends with
    /// `fail("code")` or `throw error`, because the run stops at a failed step, as the code reads.
    fn attempt(&mut self, attempt: &TryStatement<'_>) -> Lowered<Value> {
        if let Some(finally) = &attempt.finalizer {
            return refuse(finally.span, "a workflow has no `finally`");
        }
        let Some(handler) = &attempt.handler else {
            return refuse(attempt.span, "add `catch (error) { .. }`");
        };
        let mut steps = self.nested(&attempt.block.body, None)?;
        let one = "a `try` in a workflow holds one step";
        let (Some(mut step), true) = (steps.pop(), steps.is_empty()) else {
            return refuse(attempt.block.span, one);
        };
        if step.get("node").is_none() {
            return refuse(attempt.block.span, one);
        }
        let param = match handler.param.as_ref().map(|p| &p.pattern) {
            None => None,
            Some(BindingPattern::BindingIdentifier(id)) => Some(id.name.as_str()),
            Some(other) => {
                return refuse(
                    other.span(),
                    "name the error with one word: `catch (error)`",
                );
            }
        };
        let mut body: &[Statement<'_>] = &handler.body.body;
        let mut rethrows = false;
        if let Some((Statement::ThrowStatement(throw), rest)) = body.split_last()
            && matches!(&throw.argument, Expression::Identifier(e) if Some(e.name.as_str()) == param)
        {
            (body, rethrows) = (rest, true);
        }
        let entries = self.nested(body, param.map(|p| (p, "error")))?;
        if !rethrows && entries.last().is_none_or(|e| e.get("fail").is_none()) {
            let message = "a `catch` ends with `fail(\"code\")` or `throw error`: the run stops at a failed step";
            return refuse(handler.span, message);
        }
        step["onError"] = Value::Array(entries);
        Ok(step)
    }
}

impl Lower<'_> {
    /// A condition the engine evaluates: `${a.b}`, `${a.b} == false`, `${a.b} > 1000`, or such
    /// comparisons joined by `&&`, `||` and `!`.
    fn condition(&self, expr: &Expression<'_>) -> Lowered<String> {
        match expr.get_inner_expression() {
            Expression::UnaryExpression(u) if u.operator == UnaryOperator::LogicalNot => {
                match u.argument.get_inner_expression() {
                    inner @ (Expression::BinaryExpression(_)
                    | Expression::LogicalExpression(_)
                    | Expression::UnaryExpression(_)) => {
                        Ok(format!("!({})", self.condition(inner)?))
                    }
                    inner => Ok(format!("{} == false", self.template(inner)?)),
                }
            }
            Expression::LogicalExpression(l) => {
                let Some(op) = logical(l.operator) else {
                    return refuse(l.span, COMPARES);
                };
                let (left, right) = (self.operand(&l.left, op)?, self.operand(&l.right, op)?);
                Ok(format!("{left} {op} {right}"))
            }
            Expression::BinaryExpression(b) => self.comparison(b),
            other => self.template(other),
        }
    }

    /// One side of `&&` or `||`, in parentheses when it joins with the other one.
    fn operand(&self, side: &Expression<'_>, op: &str) -> Lowered<String> {
        let text = self.condition(side)?;
        Ok(match side.get_inner_expression() {
            Expression::LogicalExpression(l) if logical(l.operator) != Some(op) => {
                format!("({text})")
            }
            _ => text,
        })
    }

    fn comparison(&self, b: &BinaryExpression<'_>) -> Lowered<String> {
        let op = match b.operator {
            BinaryOperator::Equality | BinaryOperator::StrictEquality => "==",
            BinaryOperator::Inequality | BinaryOperator::StrictInequality => "!=",
            BinaryOperator::GreaterThan => ">",
            BinaryOperator::GreaterEqualThan => ">=",
            BinaryOperator::LessThan => "<",
            BinaryOperator::LessEqualThan => "<=",
            _ => return refuse(b.span, COMPARES),
        };
        let right = match literal(&b.right) {
            Some(Value::String(text)) if !text.contains('\'') => format!("'{text}'"),
            Some(Value::String(_)) => return refuse(b.right.span(), "this text has a quote"),
            Some(value) => value.to_string(),
            None => self.template(&b.right)?,
        };
        Ok(format!("{} {op} {right}", self.template(&b.left)?))
    }

    /// A read the engine resolves at run time: `${order.total}`.
    fn template(&self, expr: &Expression<'_>) -> Lowered<String> {
        let mut read = String::new();
        for (at, name) in self.path(expr)?.iter().enumerate() {
            let Some(segment) = segment(name) else {
                return refuse(expr.span(), "a workflow cannot read a field with this name");
            };
            if at > 0 && !segment.starts_with('[') {
                read.push('.');
            }
            read.push_str(&segment);
        }
        Ok(format!("${{{read}}}"))
    }

    fn path(&self, expr: &Expression<'_>) -> Lowered<Vec<String>> {
        match expr.get_inner_expression() {
            Expression::StaticMemberExpression(m) if !m.optional => {
                let mut path = self.path(&m.object)?;
                path.push(m.property.name.to_string());
                Ok(path)
            }
            Expression::ComputedMemberExpression(m) if !m.optional => {
                let key = match literal(&m.expression) {
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::String(s)) => s,
                    _ => return refuse(m.expression.span(), "index with a number: `items[0]`"),
                };
                let mut path = self.path(&m.object)?;
                path.push(key);
                Ok(path)
            }
            Expression::Identifier(r) => match self.names.get(r.name.as_str()) {
                Some(root) => Ok(vec![root.clone()]),
                None => refuse(
                    r.span,
                    "this is not a step, a parameter or a loop item of the workflow",
                ),
            },
            other => refuse(
                other.span(),
                "a workflow passes fields of steps and parameters; move this computation into a node",
            ),
        }
    }

    /// The JSON of a step input or of the result: literals, objects, lists, reads and
    /// template strings (`ord-${order.id}`).
    fn value(&self, expr: &Expression<'_>) -> Lowered<Value> {
        if let Some(value) = literal(expr) {
            return Ok(value);
        }
        match expr.get_inner_expression() {
            Expression::ObjectExpression(object) => self.object(object).map(Value::Object),
            Expression::ArrayExpression(list) => list
                .elements
                .iter()
                .map(|element| match element.as_expression() {
                    Some(item) => self.value(item),
                    None => refuse(element.span(), "write every item: a workflow has no `...`"),
                })
                .collect(),
            Expression::TemplateLiteral(t) => self.interpolate(t).map(Value::String),
            Expression::Identifier(r) if r.name == "undefined" => Ok(Value::Null),
            other => self.template(other).map(Value::String),
        }
    }

    fn object(&self, object: &ObjectExpression<'_>) -> Lowered<Map<String, Value>> {
        properties(object)?
            .into_iter()
            .map(|(key, value)| Ok((key, self.value(value)?)))
            .collect()
    }

    fn interpolate(&self, template: &TemplateLiteral<'_>) -> Lowered<String> {
        let mut out = String::new();
        for (index, quasi) in template.quasis.iter().enumerate() {
            let text = quasi
                .value
                .cooked
                .as_ref()
                .unwrap_or(&quasi.value.raw)
                .as_str();
            if text.contains("${") {
                return refuse(quasi.span, "this text has `${`");
            }
            out.push_str(text);
            if let Some(expr) = template.expressions.get(index) {
                out.push_str(&self.template(expr)?);
            }
        }
        Ok(out)
    }

    /// Takes a step or wait name: the binding's, else `fallback` with a number if it is taken.
    fn claim(&mut self, name: Option<Name<'_>>, fallback: &str, at: Span) -> Lowered<String> {
        if let Some((name, span)) = name {
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return refuse(span, "a step name uses letters, digits and `_`");
            }
            if RESERVED.contains(&name) {
                let message =
                    format!("`{name}` means something else in a workflow; pick another name");
                return refuse(span, message);
            }
            if !self.used.insert(name.to_owned()) {
                let message = format!("two steps are named `{name}`; give this one another name");
                return refuse(span, message);
            }
            self.names.insert(name.to_owned(), name.to_owned());
            return Ok(name.to_owned());
        }
        let mut candidate = fallback.to_owned();
        let mut n = 2;
        while RESERVED.contains(&candidate.as_str()) || self.used.contains(&candidate) {
            candidate = format!("{fallback}_{n}");
            n += 1;
        }
        if candidate.is_empty() {
            return refuse(at, "name this step: `const name = ..`");
        }
        self.used.insert(candidate.clone());
        Ok(candidate)
    }
}

fn logical(op: LogicalOperator) -> Option<&'static str> {
    match op {
        LogicalOperator::And => Some("&&"),
        LogicalOperator::Or => Some("||"),
        LogicalOperator::Coalesce => None,
    }
}

/// The node a step names: `shop.createOrder`.
fn node_key(expr: &Expression<'_>) -> Lowered<String> {
    match expr.get_inner_expression() {
        Expression::Identifier(id) => Ok(id.name.to_string()),
        Expression::StaticMemberExpression(m) if !m.optional => {
            Ok(format!("{}.{}", node_key(&m.object)?, m.property.name))
        }
        other => refuse(other.span(), "name the node as `shop.createOrder`"),
    }
}

/// A literal as JSON: text, a number (with its minus), true, false or null.
fn literal(expr: &Expression<'_>) -> Option<Value> {
    match expr.get_inner_expression() {
        Expression::StringLiteral(s) => Some(Value::String(s.value.to_string())),
        Expression::BooleanLiteral(b) => Some(Value::Bool(b.value)),
        Expression::NullLiteral(_) => Some(Value::Null),
        Expression::NumericLiteral(n) => number(n.value),
        Expression::UnaryExpression(u) if u.operator == UnaryOperator::UnaryNegation => {
            match u.argument.get_inner_expression() {
                Expression::NumericLiteral(n) => number(-n.value),
                _ => None,
            }
        }
        _ => None,
    }
}

fn number(value: f64) -> Option<Value> {
    value
        .to_string()
        .parse::<i64>()
        .map(Value::from)
        .ok()
        .or_else(|| Number::from_f64(value).map(Value::Number))
}

/// A name of a path as a template writes it: as it is, or in brackets and quotes when it holds
/// other characters (`req.query["page[size]"]` is `${request.query['page[size]']}`). None for a
/// name no template can hold.
fn segment(name: &str) -> Option<String> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if name.is_empty() || name.contains('}') {
        return None;
    }
    if name.bytes().all(plain) {
        return Some(name.to_owned());
    }
    let quote = ['\'', '"']
        .into_iter()
        .find(|quote| !name.contains(*quote))?;
    Some(format!("[{quote}{name}{quote}]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODES: [&str; 9] = [
        "shop/create-order@1",
        "risk/fraud-check@1",
        "inventory/reserve@1",
        "inventory/release@1",
        "inventory/count@1",
        "payments/hold@1",
        "payments/capture@2",
        "ops/alert@1",
        "run/signal@1",
    ];

    const RUST: &str = r#"
        #[workflow(http = "POST /checkout", auth = "required", errors(payment_failed = 402, empty_order = 422))]
        async fn checkout(request: Request<Body>, auth: Auth) -> Flow<Checkout> {
            let order = step(shop::create_order, NewOrder { items: request.body.items, customer: auth.subject }).await?;
            if order.total > 1000 && (order.express || !order.gift) {
                let fraud = step(risk::fraud_check, FraudCheck { order: order.id }).await?;
            } else if order.total == 0 {
                fail("empty_order");
            }
            let (stock, hold) = parallel!(
                step(inventory::reserve, Reserve { order: order.id }).undo(|s| step(inventory::release, Release { id: s.id })),
                step(payments::hold, Hold { order: order.id, cents: order.total }).retries(0),
            ).await?;
            let paid: Signal<Paid> = wait_for("paid").timeout("15m").await?;
            let capture = step(payments::capture_v2, Capture { hold: hold.id, tx: paid.payload.tx })
                .on_error(|error| {
                    step(ops::alert, Alert { order: order.id, code: error.code });
                    fail("payment_failed")
                })
                .await?;
            for line in order.items {
                step(inventory::count, Count { sku: line.sku }).await?;
            }
            sleep("1d").await?;
            Ok(Checkout { order: order.id, reservation: stock.id, label: "done", total: -1 })
        }
    "#;

    const TS: &str = r#"
        import { workflow, http } from "../../../.blok/workflow";
        import { shop, risk, inventory, payments, ops } from "../../../.blok/workflow";

        export default workflow({
          trigger: http.post("/checkout", { auth: "required", errors: { payment_failed: 402, empty_order: 422 } }),
        }, async ({ request, auth, step, waitFor, sleep, fail }) => {
          const order = await step(shop.createOrder, { items: request.body.items, customer: auth.subject });
          if (order.total > 1000 && (order.express || !order.gift)) {
            const fraud = await step(risk.fraudCheck, { order: order.id });
          } else if (order.total === 0) fail("empty_order");
          const [stock, hold] = await Promise.all([
            step(inventory.reserve, { order: order.id }, { undo: (s) => step(inventory.release, { id: s.id }) }),
            step(payments.hold, { order: order.id, cents: order.total }, { retries: 0 }),
          ]);
          const paid = await waitFor("paid", { timeout: "15m" });
          try {
            const capture = await step(payments.captureV2, { hold: hold.id, tx: paid.payload.tx });
          } catch (error) {
            await step(ops.alert, { order: order.id, code: error.code });
            fail("payment_failed");
          }
          for (const line of order.items) {
            await step(inventory.count, { sku: line.sku });
          }
          await sleep("1d");
          return { order: order.id, reservation: stock.id, label: "done", total: -1 };
        });
    "#;

    fn ids(path: &str) -> Option<String> {
        NODES
            .iter()
            .find(|id| ts_path(id) == path || crate::rust_path(id) == path)
            .map(|id| (*id).to_owned())
    }

    fn lower_ts(source: &str) -> Result<Value, String> {
        typescript(source, "checkout", &ids).map(|wf| wf.map_or(Value::Null, |wf| wf.ir))
    }

    #[test]
    fn a_field_with_other_characters_is_read_in_brackets() -> Result<(), String> {
        let returns = |read: &str| {
            lower_ts(&format!(
                r#"export default workflow({{ trigger: http.get("/runs") }}, async ({{ request }}) => {{ return {{ read: {read} }}; }});"#
            ))
        };
        for (read, template) in [
            (
                r#"request.query["page[size]"]"#,
                "${request.query['page[size]']}",
            ),
            (
                r#"request.query["it's"].at"#,
                r#"${request.query["it's"].at}"#,
            ),
            (r#"request.query["size"]"#, "${request.query.size}"),
        ] {
            assert_eq!(returns(read)?["result"]["read"], template, "{read}");
        }
        let refused = returns(r#"request.query["a}b"]"#).err().unwrap_or_default();
        assert!(refused.contains("a field with this name"), "{refused}");
        Ok(())
    }

    #[test]
    fn a_typescript_workflow_lowers_to_the_graph_of_the_same_rust_workflow() -> Result<(), String> {
        let mut rust = crate::file(RUST).map_err(|e| e.to_string())?.remove(0);
        rust.resolve(ids).map_err(|e| e.to_string())?;
        assert_eq!(lower_ts(TS)?, rust.ir);
        let condition = &rust.ir["steps"][1]["conditions"][0]["if"];
        assert_eq!(
            condition,
            "${order.total} > 1000 && (${order.express} || ${order.gift} == false)"
        );
        // BLOK-178: `.retries(0)` and `{ retries: 0 }` give the step its `"retries"`.
        assert!(
            rust.ir.to_string().contains(r#""retries":0"#),
            "{}",
            rust.ir
        );

        let typed = TS.replace(
            "label: \"done\"",
            "label: `ord-${order.id}`, at: paid.payload.items[0] as string",
        );
        let out = lower_ts(&typed)?;
        assert_eq!(out["result"]["label"], json!("ord-${order.id}"));
        assert_eq!(out["result"]["at"], json!("${paid.payload.items.0}"));
        assert_eq!(
            lower_ts("export interface Body { sku: string }")?,
            Value::Null
        );
        Ok(())
    }

    /// The code from an entry's first line to its last names what the entry does, in both languages.
    #[test]
    fn every_entry_knows_the_lines_it_is_written_on() -> Result<(), String> {
        fn entries(value: &Value, at: &str, out: &mut Vec<(String, String)>) {
            match value {
                Value::Object(map) => {
                    let says = ["node", "name", "fail"];
                    let says = says.iter().find_map(|key| map.get(*key)?.as_str());
                    if at.ends_with(|c: char| c.is_ascii_digit()) && !map.contains_key("if") {
                        out.push((at.to_owned(), says.unwrap_or_default().to_owned()));
                    }
                    for (key, inner) in map.iter().filter(|(key, _)| *key != "inputs") {
                        entries(inner, &format!("{at}/{key}"), out);
                    }
                }
                Value::Array(items) => {
                    for (index, inner) in items.iter().enumerate() {
                        entries(inner, &format!("{at}/{index}"), out);
                    }
                }
                _ => {}
            }
        }
        let rust = crate::file(RUST).map_err(|e| e.to_string())?.remove(0);
        let ts = typescript(TS, "checkout", &|path| ids(path))?.ok_or("no workflow")?;
        for (workflow, source) in [(&rust, RUST), (&ts, TS)] {
            let mut found = Vec::new();
            entries(&workflow.ir["steps"], "/steps", &mut found);
            found.retain(|(at, _)| {
                workflow
                    .ir
                    .pointer(at)
                    .is_some_and(|e| e.get("else").is_none())
            });
            assert_eq!(found.len(), workflow.lines.len(), "{:?}", workflow.lines);
            assert!(!workflow.ir.to_string().contains("@lines"));
            for (at, name) in found {
                let (first, last) = workflow.lines[&at];
                let lines = source.lines().skip(first as usize - 1);
                let code: Vec<&str> = lines.take((last - first + 1) as usize).collect();
                let plain = |text: &str| text.to_lowercase().replace(['_', '-'], "");
                let (code, name) = (plain(&code.join("\n")), plain(&name));
                let name = name.split('@').next().unwrap_or_default();
                let name = name.rsplit(['/', ':']).next().unwrap_or_default();
                assert!(code.contains(name), "{at} {first}..{last}: {code}");
            }
        }
        Ok(())
    }

    #[test]
    fn the_time_a_run_may_take_lowers_alike_in_both_languages() -> Result<(), String> {
        for (rust, ts, ir) in [
            (r#"timeout = "10m""#, r#"timeout: "10m""#, json!("10m")),
            (
                r#"timeout(total = "1d", running = "10m")"#,
                r#"timeout: { total: "1d", running: "10m" }"#,
                json!({ "total": "1d", "running": "10m" }),
            ),
        ] {
            let rust = RUST.replacen("#[workflow(", &format!("#[workflow({rust}, "), 1);
            let ts = TS.replacen("trigger:", &format!("{ts}, trigger:"), 1);
            let mut rust = crate::file(&rust).map_err(|e| e.to_string())?.remove(0);
            rust.resolve(ids).map_err(|e| e.to_string())?;
            assert_eq!(rust.ir["timeout"], ir);
            assert_eq!(lower_ts(&ts)?, rust.ir);
        }
        Ok(())
    }

    #[test]
    fn what_is_not_stored_lowers_alike_in_both_languages() -> Result<(), String> {
        let rust = RUST.replacen("#[workflow(", "#[workflow(never_store, continuous, ", 1);
        let rust = rust.replacen(".retries(0)", ".never_store()", 1);
        let ts = TS.replacen(
            "trigger:",
            "neverStore: true, continuous: true, trigger:",
            1,
        );
        let ts = ts.replacen("retries: 0", "neverStore: true", 1);
        let mut rust = crate::file(&rust).map_err(|e| e.to_string())?.remove(0);
        rust.resolve(ids).map_err(|e| e.to_string())?;
        assert_eq!(rust.ir["neverStore"], true);
        assert_eq!(rust.ir["continuous"], true);
        let steps = rust.ir["steps"].to_string();
        assert!(steps.contains(r#""neverStore":true"#), "{steps}");
        assert_eq!(lower_ts(&ts)?, rust.ir);
        Ok(())
    }

    #[test]
    fn mcp_rate_limit_and_idempotency_lower_alike_in_both_languages() -> Result<(), String> {
        let body =
            "{ step(shop::create_order, NewOrder { items: request.body.items }).await?; Ok(()) }";
        let ts_body = "async ({ request, step }) => { await step(shop.createOrder, { items: request.body.items }); }";
        let cases = [
            (
                r#"mcp(tool = "orders", auth = "optional", rate_limit(limit = 5, per = "1m", by = "ip"), idempotent = true)"#,
                r#"mcp({ tool: "orders", auth: "optional", rateLimit: { limit: 5, per: "1m", by: "ip" }, idempotent: true })"#,
                json!({ "mcp": { "tool": "orders", "auth": { "mode": "optional" }, "idempotent": true,
                                  "rateLimit": { "limit": 5, "per": "1m", "by": "ip" } } }),
            ),
            (
                r#"http = "POST /pay", idempotency(required = true), rate_limit(limit = 10, per = "1m")"#,
                r#"http.post("/pay", { idempotency: { required: true }, rateLimit: { limit: 10, per: "1m" } })"#,
                json!({ "http": { "method": "POST", "path": "/pay", "idempotency": { "required": true },
                                  "rateLimit": { "limit": 10, "per": "1m" } } }),
            ),
            ("mcp", "mcp()", json!({ "mcp": {} })),
        ];
        for (attr, trigger, expected) in cases {
            let rust = format!(
                "#[workflow({attr})]\nasync fn checkout(request: Request<Body>) -> Flow<()> {body}"
            );
            let rust = crate::file(&rust).map_err(|e| format!("{attr}: {e}"))?;
            assert_eq!(rust[0].ir["trigger"], expected, "{attr}");
            let ts = format!("export default workflow({{ trigger: {trigger} }}, {ts_body});");
            assert_eq!(lower_ts(&ts)?["trigger"], expected, "{trigger}");
        }
        let error = crate::file(
            "#[workflow(rate_limit(limit = 1, per = \"1s\"))]\nasync fn f() -> Flow<()> { Ok(()) }",
        )
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
        assert!(error.contains("belong to an http route"), "{error}");
        Ok(())
    }

    #[test]
    fn code_outside_the_subset_is_refused_at_its_line() {
        let cases = [
            (
                "const order = await step(",
                "const now = Date.now();\n          const order = await step(",
                "8:23: a workflow calls `step`",
            ),
            (
                "order.express || !order.gift",
                "order.express ?? order.gift",
                "9:38: a condition compares a field",
            ),
            (
                "shop.createOrder",
                "shop.createOrdr",
                "8:36: `shop.createOrdr` is not a node of this project",
            ),
            (
                "            fail(\"payment_failed\");\n",
                "",
                "19:13: a `catch` ends with `fail(\"code\")` or `throw error`",
            ),
            (
                "await sleep(\"1d\");",
                "while (true) {}",
                "26:11: a workflow runs steps; move this into a node",
            ),
            (
                "const fraud",
                "const request",
                "10:19: `request` means something else in a workflow",
            ),
        ];
        for (from, to, expected) in cases {
            let error = lower_ts(&TS.replacen(from, to, 1))
                .err()
                .unwrap_or_default();
            assert!(error.starts_with(expected), "{from} → {to}: {error}");
        }
    }
}
