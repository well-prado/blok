//! What a piece of JavaScript reads, without running it: the names it takes from outside, the
//! steps it names with `$('Step')` and its method calls. `blokctl import n8n` turns a person's
//! own expressions into Node handlers with it.
use std::collections::BTreeSet;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, BindingIdentifier, CallExpression, Expression, IdentifierReference, ImportExpression,
    StaticMemberExpression, StringLiteral,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

/// The method call `object.name(..)`, by its byte offsets in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    pub name: String,
    /// The object, when it is a plain name (`Math`).
    pub on: Option<String>,
    pub object: (usize, usize),
    /// The offset after the method's name: its parenthesis comes next.
    pub args: usize,
    pub has_args: bool,
}

/// What a script reads.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Script {
    /// Names it uses, its own included.
    pub reads: BTreeSet<String>,
    /// Names it declares, anywhere.
    pub declares: BTreeSet<String>,
    /// The steps it names: `$('Step')`, `$node["Step"]`, `$items("Step")`.
    pub steps: BTreeSet<String>,
    /// It names a step by a value only known when it runs.
    pub any_step: bool,
    /// The fields read right off a name: `$env.API_URL` is `("$env", "API_URL")`.
    pub fields: BTreeSet<(String, String)>,
    /// Text constants, a field in brackets included.
    pub texts: BTreeSet<String>,
    pub methods: Vec<Method>,
}

/// Reads one expression.
pub fn expression(source: &str) -> Result<Script, String> {
    read("(", source, "\n)", true)
}

/// Reads the body of an async function.
pub fn function_body(source: &str) -> Result<Script, String> {
    read("async function run() {\n", source, "\n}", false)
}

fn read(before: &str, source: &str, after: &str, single: bool) -> Result<Script, String> {
    let whole = format!("{before}{source}{after}");
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &whole, SourceType::mjs()).parse();
    if let Some(error) = parsed.errors.first() {
        return Err(error.message.to_string());
    }
    if single && parsed.program.body.len() != 1 {
        return Err("is not one expression".to_owned());
    }
    let mut reader = Reader {
        skip: before.len(),
        ..Reader::default()
    };
    reader.visit_program(&parsed.program);
    Ok(reader.script)
}

#[derive(Default)]
struct Reader {
    skip: usize,
    script: Script,
}

impl Reader {
    fn at(&self, offset: u32) -> usize {
        (offset as usize).saturating_sub(self.skip)
    }

    fn step(&mut self, value: Option<&Expression<'_>>) {
        match value {
            Some(Expression::StringLiteral(name)) => {
                self.script.steps.insert(name.value.to_string());
            }
            _ => self.script.any_step = true,
        }
    }

    fn call(&mut self, call: &CallExpression<'_>) {
        match &call.callee {
            Expression::Identifier(f) if f.name == "$" || f.name == "$items" => {
                let first = call.arguments.first();
                if first.is_some() || f.name == "$" {
                    self.step(first.and_then(Argument::as_expression));
                }
            }
            Expression::StaticMemberExpression(member) => {
                let object = member.object.span();
                let on = match &member.object {
                    Expression::Identifier(name) => Some(name.name.to_string()),
                    _ => None,
                };
                let first = call.arguments.first().map(GetSpan::span);
                self.script.methods.push(Method {
                    name: member.property.name.to_string(),
                    on,
                    object: (self.at(object.start), self.at(object.end)),
                    args: self.at(member.property.span.end),
                    has_args: first.is_some(),
                });
            }
            _ => {}
        }
    }
}

/// `$node`, or the `$node` of one item: `$item(0).$node`.
fn names_steps(object: &Expression<'_>) -> bool {
    match object {
        Expression::Identifier(name) => name.name == "$node",
        Expression::StaticMemberExpression(member) => member.property.name == "$node",
        _ => false,
    }
}

impl<'a> Visit<'a> for Reader {
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.script.reads.insert(it.name.to_string());
    }

    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        self.script.declares.insert(it.name.to_string());
    }

    fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
        self.script.texts.insert(it.value.to_string());
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.script.reads.insert("import".to_owned());
        walk::walk_import_expression(self, it);
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if names_steps(&it.object) {
            self.script.steps.insert(it.property.name.to_string());
        }
        if let Expression::Identifier(object) = &it.object {
            let field = it.property.name.to_string();
            self.script.fields.insert((object.name.to_string(), field));
        }
        self.script.texts.insert(it.property.name.to_string());
        walk::walk_static_member_expression(self, it);
    }

    fn visit_computed_member_expression(
        &mut self,
        it: &oxc_ast::ast::ComputedMemberExpression<'a>,
    ) {
        if names_steps(&it.object) {
            self.step(Some(&it.expression));
        }
        if let Expression::Identifier(object) = &it.object {
            if let Expression::StringLiteral(field) = &it.expression {
                let pair = (object.name.to_string(), field.value.to_string());
                self.script.fields.insert(pair);
            }
        }
        walk::walk_computed_member_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        self.call(it);
        walk::walk_call_expression(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expression_says_what_it_reads() {
        let s = expression("$('Web hook').item.json.name.trim() + $json.a + list.map(x => x.b)")
            .unwrap();
        assert!(s.steps.contains("Web hook"));
        assert!(!s.any_step);
        let outside: Vec<&String> = s.reads.difference(&s.declares).collect();
        assert_eq!(outside, ["$", "$json", "list"]);
        assert!(s.fields.contains(&("$json".to_owned(), "a".to_owned())));
        assert!(s.methods.iter().any(|m| m.name == "trim"));
    }

    #[test]
    fn the_steps_of_one_item_are_found() {
        let s = expression("$item(\"0\").$node[\"Web hook\"].json.a + $item(1).$node.Set.json.b")
            .unwrap();
        assert!(s.steps.contains("Web hook") && s.steps.contains("Set"));
        assert!(!s.any_step);
    }

    #[test]
    fn a_method_is_found_by_its_offsets() {
        let source = "$json.name . toTitleCase ( )";
        let m = &expression(source).unwrap().methods[0];
        assert_eq!(&source[m.object.0..m.object.1], "$json.name");
        assert_eq!(source[m.args..].trim(), "( )");
        assert!(!m.has_args);
    }

    #[test]
    fn what_is_not_one_expression_is_refused() {
        assert!(expression("$json.a }} and {{ $json.b").is_err());
        assert!(expression("a; b").is_err());
        assert!(function_body("return $input.all()").is_ok());
        assert!(function_body("const = 1").is_err());
    }
}
