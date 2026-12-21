//! Dart: a class per object type with `fromJson` and `toJson`, `Connections` and the error codes,
//! in `.blok/types/dart/<node>/types.dart`, which the handler imports by its relative path (the
//! worker compiles each handler from where it is). A handler keeps the map signature and decodes
//! with `Input.fromJson(input)`.

use std::fmt::Write as _;

use super::{Def, Model, Prop, Ty, camel, header, idents};

const RESERVED: [&str; 34] = [
    "assert", "break", "case", "catch", "class", "const", "continue", "default", "do", "else",
    "enum", "extends", "false", "final", "finally", "for", "if", "in", "is", "new", "null",
    "rethrow", "return", "super", "switch", "this", "throw", "true", "try", "var", "void", "while",
    "with", "toJson",
];

/// A Dart string literal: JSON escaping plus `$`.
fn lit(raw: &str) -> String {
    super::quoted(raw).replace('$', "\\$")
}

pub(in crate::polyglot) fn types(model: &Model) -> String {
    let mut out = header("//", &model.node);
    out.push('\n');
    for def in &model.defs {
        out.push_str(&class(def));
    }
    out.push_str(&connections(model));
    out.push_str(
        "/// The codes the contract declares in \"errors\".\nclass ErrorCode {\n  ErrorCode._();\n",
    );
    for code in &model.errors {
        let _ = writeln!(out, "  static const {} = {};", camel(code), lit(code));
    }
    out.push_str("}\n");
    out
}

fn class(def: &Def) -> String {
    let names = idents(&def.props, camel, &RESERVED);
    let mut fields = String::new();
    let mut params = Vec::new();
    let mut args = Vec::new();
    let mut entries = Vec::new();
    for (prop, name) in def.props.iter().zip(&names) {
        let optional = prop.optional() || prop.ty == Ty::Any;
        let q = if optional && prop.ty != Ty::Any {
            "?"
        } else {
            ""
        };
        let _ = writeln!(fields, "  final {}{q} {name};", dart_ty(&prop.ty));
        params.push(if optional {
            format!("this.{name}")
        } else {
            format!("required this.{name}")
        });
        let key = lit(&prop.key);
        let value = format!("json[{key}]");
        let conv = from_expr(&prop.ty, &value, 0);
        args.push(if optional && prop.ty != Ty::Any {
            format!("{name}: {value} == null ? null : {conv}")
        } else {
            format!("{name}: {conv}")
        });
        entries.push(if prop.required || prop.ty == Ty::Any {
            format!("{key}: {}", to_expr(&prop.ty, name, optional, 0))
        } else {
            format!(
                "if ({name} != null) {key}: {}",
                to_expr(&prop.ty, name, true, 0)
            )
        });
    }
    let ctor = if params.is_empty() {
        format!("  const {}();\n", def.name)
    } else {
        format!("  const {}({{{}}});\n", def.name, params.join(", "))
    };
    format!(
        "class {name} {{\n{fields}\n{ctor}\n  factory {name}.fromJson(Map<String, dynamic> json) => {name}({args});\n\n  Map<String, Object?> toJson() => {{{entries}}};\n}}\n\n",
        name = def.name,
        args = args.join(", "),
        entries = entries.join(", ")
    )
}

fn dart_ty(ty: &Ty) -> String {
    match ty {
        Ty::Any => "Object?".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::Int => "int".to_owned(),
        Ty::Float => "double".to_owned(),
        Ty::Str => "String".to_owned(),
        Ty::Map => "Map<String, dynamic>".to_owned(),
        Ty::List(item) => format!("List<{}>", dart_ty(item)),
        Ty::Named(name) => name.clone(),
    }
}

fn from_expr(ty: &Ty, value: &str, depth: usize) -> String {
    match ty {
        Ty::Any => value.to_owned(),
        Ty::Bool => format!("{value} as bool"),
        Ty::Int => format!("({value} as num).toInt()"),
        Ty::Float => format!("({value} as num).toDouble()"),
        Ty::Str => format!("{value} as String"),
        Ty::Map => format!("Map<String, dynamic>.from({value} as Map)"),
        Ty::Named(name) => format!("{name}.fromJson(Map<String, dynamic>.from({value} as Map))"),
        Ty::List(item) => {
            let v = format!("v{depth}");
            let each = from_expr(item, &v, depth + 1);
            format!("({value} as List).map(({v}) => {each}).toList()")
        }
    }
}

/// The JSON value of a field; `nullable` when the Dart type may hold null.
fn to_expr(ty: &Ty, value: &str, nullable: bool, depth: usize) -> String {
    let bang = if nullable { "?" } else { "" };
    match ty {
        Ty::Named(_) => format!("{value}{bang}.toJson()"),
        Ty::List(item) if needs_conversion(item) => {
            let v = format!("v{depth}");
            let each = to_expr(item, &v, false, depth + 1);
            format!("{value}{bang}.map(({v}) => {each}).toList()")
        }
        _ => value.to_owned(),
    }
}

fn needs_conversion(ty: &Ty) -> bool {
    match ty {
        Ty::Named(_) => true,
        Ty::List(item) => needs_conversion(item),
        _ => false,
    }
}

fn connections(model: &Model) -> String {
    let props: Vec<Prop> = model
        .connections
        .iter()
        .map(|(handle, optional)| Prop {
            key: handle.clone(),
            ty: Ty::Map,
            required: !optional,
            nullable: false,
        })
        .collect();
    let names = idents(&props, camel, &RESERVED);
    let mut fields = String::new();
    let mut params = Vec::new();
    let mut args = Vec::new();
    for (prop, name) in props.iter().zip(&names) {
        let key = lit(&prop.key);
        let conv = format!("Map<String, String>.from(json[{key}] as Map)");
        if prop.required {
            let _ = writeln!(fields, "  final Map<String, String> {name};");
            params.push(format!("required this.{name}"));
            args.push(format!("{name}: {conv}"));
        } else {
            let _ = writeln!(fields, "  final Map<String, String>? {name};");
            params.push(format!("this.{name}"));
            args.push(format!("{name}: json[{key}] == null ? null : {conv}"));
        }
    }
    let ctor = if params.is_empty() {
        "  const Connections();\n".to_owned()
    } else {
        format!("  const Connections({{{}}});\n", params.join(", "))
    };
    format!(
        "/// Each declared connection's fields, by handle: `Connections.fromJson(ctx['connections'])`.\nclass Connections {{\n{fields}\n{ctor}\n  factory Connections.fromJson(Map<String, dynamic> json) => Connections({});\n}}\n\n",
        args.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Model, tests::sample};
    use super::*;

    #[test]
    fn each_object_is_a_class_with_from_json_and_to_json() {
        let text = types(&Model::of(&sample()));
        assert!(text.contains("class Input {"), "{text}");
        assert!(text.contains("  final String customer;"), "{text}");
        assert!(text.contains("  final String? note;"), "{text}");
        assert!(text.contains("  final String? class_;"), "{text}");
        assert!(text.contains("items: (json[\"items\"] as List).map((v0) => InputItemsItem.fromJson(Map<String, dynamic>.from(v0 as Map))).toList()"), "{text}");
        assert!(
            text.contains("\"items\": items.map((v0) => v0.toJson()).toList()"),
            "{text}"
        );
        assert!(text.contains("if (note != null) \"note\": note"), "{text}");
        assert!(
            text.contains("  static const outOfStock = \"out_of_stock\";"),
            "{text}"
        );
    }
}
