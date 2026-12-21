//! The interpreted languages have no build to fail, so their types are for the editor and the
//! static checker: PHPStan/Psalm array shapes, RBS for Ruby (Steep), and typespecs with a field
//! list for Elixir.

use std::fmt::Write as _;

use blok_domain::{NodeTypes, ObjectShape, Shape};
use serde_json::Value;

use super::{header, pascal, quoted, types_dir_name};

fn module_name(types: &NodeTypes) -> String {
    pascal(&types_dir_name(&types.id))
}

fn union(parts: impl Iterator<Item = String>) -> String {
    let mut parts: Vec<String> = parts.collect();
    parts.dedup();
    if parts.is_empty() {
        return String::new();
    }
    parts.join("|")
}

fn bare_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(in crate::polyglot) fn php(types: &NodeTypes) -> String {
    let mut out = format!("<?php\n{}", header("//", &types.id));
    let name = module_name(types);
    let _ = write!(
        out,
        "\nnamespace Blok\\Types;\n\n/**\n * The types of {id}, for PHPStan or Psalm: `@phpstan-import-type Input from \\Blok\\Types\\{name}`.\n *\n * @phpstan-type Input {input}\n * @phpstan-type Output {output}\n * @phpstan-type ErrorCode {errors}\n * @phpstan-type Connections {connections}\n */\nfinal class {name}\n{{\n}}\n",
        id = types.id,
        input = php_ty(&types.input),
        output = php_ty(&types.output),
        errors = php_errors(&types.errors),
        connections = php_connections(types)
    );
    out
}

fn php_ty(shape: &Shape) -> String {
    match shape {
        Shape::Any => "mixed".to_owned(),
        Shape::Null => "null".to_owned(),
        Shape::Bool => "bool".to_owned(),
        Shape::Integer => "int".to_owned(),
        Shape::Number => "float|int".to_owned(),
        Shape::String => "string".to_owned(),
        Shape::Literals(values) => {
            let parts = union(values.iter().map(php_literal));
            if parts.is_empty() {
                "mixed".to_owned()
            } else {
                parts
            }
        }
        Shape::Array(item) => format!("list<{}>", php_ty(item)),
        Shape::Object(object) => php_object(object),
        Shape::Union(options) => {
            let parts = union(options.iter().map(php_ty));
            if parts.is_empty() {
                "mixed".to_owned()
            } else {
                parts
            }
        }
    }
}

fn php_string(raw: &str) -> String {
    format!("'{}'", raw.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn php_literal(value: &Value) -> String {
    match value {
        Value::String(s) => php_string(s),
        other => other.to_string(),
    }
}

fn php_object(object: &ObjectShape) -> String {
    if object.fields.is_empty() {
        return "array<string, mixed>".to_owned();
    }
    let fields: Vec<String> = object
        .fields
        .iter()
        .map(|f| {
            let key = if bare_key(&f.name) {
                f.name.clone()
            } else {
                php_string(&f.name)
            };
            let optional = if f.required { "" } else { "?" };
            format!("{key}{optional}: {}", php_ty(&f.shape))
        })
        .collect();
    format!("array{{{}}}", fields.join(", "))
}

fn php_errors(errors: &[String]) -> String {
    if errors.is_empty() {
        return "never".to_owned();
    }
    errors
        .iter()
        .map(|e| php_string(e))
        .collect::<Vec<_>>()
        .join("|")
}

fn php_connections(types: &NodeTypes) -> String {
    if types.connections.is_empty() {
        return "array<string, array<string, string>>".to_owned();
    }
    let fields: Vec<String> = types
        .connections
        .iter()
        .map(|c| {
            let optional = if c.optional { "?" } else { "" };
            format!("{}{optional}: array<string, string>", php_string(&c.handle))
        })
        .collect();
    format!("array{{{}}}", fields.join(", "))
}

pub(in crate::polyglot) fn ruby(types: &NodeTypes) -> String {
    let mut out = header("#", &types.id);
    let errors = if types.errors.is_empty() {
        "bot".to_owned()
    } else {
        types
            .errors
            .iter()
            .map(|e| quoted(e))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let connections: Vec<String> = types
        .connections
        .iter()
        .map(|c| {
            let optional = if c.optional { "?" } else { "" };
            format!("{} => Hash[String, String]{optional}", quoted(&c.handle))
        })
        .collect();
    let connections = if connections.is_empty() {
        "Hash[String, Hash[String, String]]".to_owned()
    } else {
        format!("{{ {} }}", connections.join(", "))
    };
    let _ = write!(
        out,
        "# For Steep: `def execute: (Blok::Types::{name}::input, Hash[String, untyped]) -> Blok::Types::{name}::output`.\nmodule Blok\n  module Types\n    module {name}\n      type input = {input}\n      type output = {output}\n      type error_code = {errors}\n      type connections = {connections}\n    end\n  end\nend\n",
        name = module_name(types),
        input = rbs_ty(&types.input),
        output = rbs_ty(&types.output),
    );
    out
}

/// RBS has no optional key in a record with string keys: a field that may be missing is nilable.
fn rbs_field(field: &blok_domain::FieldShape) -> String {
    let ty = rbs_ty(&field.shape);
    if field.required || ty == "untyped" || ty.ends_with('?') {
        ty
    } else if ty.contains(' ') && !ty.starts_with('(') {
        format!("({ty})?")
    } else {
        format!("{ty}?")
    }
}

fn rbs_ty(shape: &Shape) -> String {
    match shape {
        Shape::Null => "nil".to_owned(),
        Shape::Bool => "bool".to_owned(),
        Shape::Integer => "Integer".to_owned(),
        Shape::Number => "Numeric".to_owned(),
        Shape::String => "String".to_owned(),
        Shape::Literals(values) if !values.is_empty() => values
            .iter()
            .map(|v| {
                if v.is_null() {
                    "nil".to_owned()
                } else {
                    v.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" | "),
        Shape::Array(item) => format!("Array[{}]", rbs_ty(item)),
        Shape::Object(object) if !object.fields.is_empty() => {
            let fields: Vec<String> = object
                .fields
                .iter()
                .map(|f| format!("{} => {}", quoted(&f.name), rbs_field(f)))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        Shape::Object(_) => "Hash[String, untyped]".to_owned(),
        Shape::Union(options) if !options.is_empty() => {
            format!(
                "({})",
                options.iter().map(rbs_ty).collect::<Vec<_>>().join(" | ")
            )
        }
        Shape::Any | Shape::Literals(_) | Shape::Union(_) => "untyped".to_owned(),
    }
}

pub(in crate::polyglot) fn elixir(types: &NodeTypes) -> String {
    let mut out = header("#", &types.id);
    let mut doc = String::new();
    for (title, shape) in [("input", &types.input), ("output", &types.output)] {
        let _ = writeln!(doc, "  The {title} (string keys):\n");
        if let (Shape::Object(object), _) = shape.without_null() {
            for f in &object.fields {
                let need = if f.required { "required" } else { "optional" };
                let _ = writeln!(
                    doc,
                    "    * {} ({need}): {}",
                    quoted(&f.name),
                    ex_ty(&f.shape)
                );
            }
        }
        doc.push('\n');
    }
    let errors: Vec<String> = types.errors.iter().map(|e| quoted(e)).collect();
    let handles: Vec<String> = types
        .connections
        .iter()
        .map(|c| quoted(&c.handle))
        .collect();
    let _ = write!(
        out,
        "defmodule Blok.Types.{name} do\n  @moduledoc \"\"\"\n  The types of {id}.\n\n{doc}  \"\"\"\n\n  @type input :: %{{optional(String.t()) => term()}}\n  @type output :: %{{optional(String.t()) => term()}}\n  @typedoc \"One of: {errors_doc}\"\n  @type error_code :: String.t()\n  @typedoc \"Each connection's fields, by handle: {handles_doc}\"\n  @type connections :: %{{optional(String.t()) => %{{optional(String.t()) => String.t()}}}}\n\n  @doc \"The codes the contract declares in `errors`.\"\n  def error_codes, do: [{errors}]\nend\n",
        name = module_name(types),
        id = types.id,
        errors_doc = errors.join(", ").replace('"', "'"),
        handles_doc = handles.join(", ").replace('"', "'"),
        errors = errors.join(", "),
    );
    out
}

fn ex_ty(shape: &Shape) -> String {
    match shape {
        Shape::Any => "term()".to_owned(),
        Shape::Null => "nil".to_owned(),
        Shape::Bool => "boolean()".to_owned(),
        Shape::Integer => "integer()".to_owned(),
        Shape::Number => "number()".to_owned(),
        Shape::String => "String.t()".to_owned(),
        Shape::Literals(values) => values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" | "),
        Shape::Array(item) => format!("list({})", ex_ty(item)),
        Shape::Object(_) => "map()".to_owned(),
        Shape::Union(options) => options.iter().map(ex_ty).collect::<Vec<_>>().join(" | "),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    #[test]
    fn php_ruby_and_elixir_get_their_checkers_types() {
        let php = php(&sample());
        assert!(php.contains("final class ShopCreateOrderV1"), "{php}");
        assert!(php.contains("customer: string"), "{php}");
        assert!(
            php.contains("items: list<array{qty: int, sku: string}>"),
            "{php}"
        );
        assert!(php.contains("note?: string|null"), "{php}");
        assert!(
            php.contains("@phpstan-type ErrorCode 'out_of_stock'|'not_found'"),
            "{php}"
        );
        let rbs = ruby(&sample());
        assert!(rbs.contains("\"customer\" => String"), "{rbs}");
        assert!(rbs.contains("\"note\" => (String | nil)?"), "{rbs}");
        assert!(
            rbs.contains("type error_code = \"out_of_stock\" | \"not_found\""),
            "{rbs}"
        );
        let ex = elixir(&sample());
        assert!(
            ex.contains("defmodule Blok.Types.ShopCreateOrderV1 do"),
            "{ex}"
        );
        assert!(
            ex.contains("    * \"items\" (required): list(map())"),
            "{ex}"
        );
        assert!(
            ex.contains("def error_codes, do: [\"out_of_stock\", \"not_found\"]"),
            "{ex}"
        );
    }
}
