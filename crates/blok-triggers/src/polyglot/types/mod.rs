//! Types generated from a node's contract for each polyglot language (BLOK-91), from the same
//! schema walk as `.blok/node.d.ts` ([`Shape`]): each language's emitter turns one [`Model`] into
//! source text. The compiled languages build them next to the handler, so a handler that reads a
//! field its contract does not have fails at build time; `blokctl check` also writes them to
//! `.blok/types/<lang>/` for editors and for the interpreted languages.

mod csharp;
mod dart;
mod docs;
mod go;
mod java;
mod kotlin;
mod swift;

use std::collections::BTreeSet;

use blok_domain::{NodeTypes, Shape};
use serde_json::Value;

use super::PolyLang;

pub(super) use go::entry as go_entry;
pub(super) use java::entry as java_entry;

/// The generated type files of `types` for `lang`: `(file name, source)`. `package` is the
/// package (namespace) they belong to; `None` writes them without one (editor copies).
pub fn type_files(
    lang: PolyLang,
    types: &NodeTypes,
    package: Option<&str>,
) -> Vec<(String, String)> {
    let model = Model::of(types);
    match lang {
        PolyLang::Go => vec![("blok_types.go".to_owned(), go::types(&model, package))],
        PolyLang::Java => java::types(&model, package),
        PolyLang::Kotlin => vec![("BlokTypes.kt".to_owned(), kotlin::types(&model, package))],
        PolyLang::CSharp => vec![("BlokTypes.cs".to_owned(), csharp::types(&model, package))],
        PolyLang::Swift => vec![("BlokTypes.swift".to_owned(), swift::types(&model))],
        PolyLang::Dart => vec![("types.dart".to_owned(), dart::types(&model))],
        PolyLang::Php => vec![("types.php".to_owned(), docs::php(types))],
        PolyLang::Ruby => vec![("types.rbs".to_owned(), docs::ruby(types))],
        PolyLang::Elixir => vec![("types.ex".to_owned(), docs::elixir(types))],
        PolyLang::Rust => Vec::new(),
    }
}

/// The types to build beside `handler` (its source is `source`): none without a contract, or when
/// the source declares the same names (see [`clashes`]).
pub(super) fn for_build<'h>(
    handler: &'h super::PolyHandler,
    source: &str,
) -> Option<&'h NodeTypes> {
    handler
        .types
        .as_deref()
        .filter(|types| !clashes(handler.lang, source, types))
}

/// Whether a handler's own source declares a name its generated types would (it was written
/// before them, with its own `Input`): such a handler builds without them.
pub(super) fn clashes(lang: PolyLang, source: &str, types: &NodeTypes) -> bool {
    if lang == PolyLang::Go {
        return go::declares(source);
    }
    let mut names: Vec<String> = Model::of(types).defs.into_iter().map(|d| d.name).collect();
    names.extend(
        [
            "Connections",
            "ErrorCode",
            "BlokTypes",
            "BlokShape",
            "BlokJSON",
            "NodeFailure",
        ]
        .map(String::from),
    );
    source.lines().any(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.windows(2).any(|pair| {
            matches!(
                pair[0],
                "class" | "record" | "interface" | "enum" | "struct" | "object" | "typealias"
            ) && names.iter().any(|n| {
                pair[1].strip_prefix(n.as_str()).is_some_and(|rest| {
                    !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                })
            })
        })
    })
}

/// `shop/create-order@1` → `shop/create_order_v1`: the folder of a node's types under
/// `.blok/types/<lang>/`.
pub fn types_dir_name(node_id: &str) -> String {
    let (path, version) = node_id.split_once('@').unwrap_or((node_id, "1"));
    let clean = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '/' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("{}_v{}", clean(path), clean(version))
}

/// A field's type, once nested objects have their own named types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ty {
    Any,
    Bool,
    Int,
    Float,
    Str,
    /// An object with no declared properties.
    Map,
    List(Box<Ty>),
    Named(String),
}

#[derive(Debug)]
pub(super) struct Prop {
    /// The JSON key.
    pub key: String,
    pub ty: Ty,
    pub required: bool,
    pub nullable: bool,
}

impl Prop {
    /// Whether the value may be missing or null in the language's type.
    pub fn optional(&self) -> bool {
        !self.required || self.nullable
    }
}

/// One named type: `Input`, `Output` or an object nested in them.
#[derive(Debug)]
pub(super) struct Def {
    pub name: String,
    pub props: Vec<Prop>,
}

/// What every emitter writes: named object types (`Input` and `Output` first, then a row type per
/// named query), the declared error codes and the connection handles (`(handle, optional)`).
#[derive(Debug)]
pub(super) struct Model {
    pub node: String,
    pub defs: Vec<Def>,
    pub errors: Vec<String>,
    pub connections: Vec<(String, bool)>,
    /// `(query name, its row type)`: `orders/get` is `OrdersGetRow`.
    pub rows: Vec<(String, String)>,
}

impl Model {
    pub fn of(types: &NodeTypes) -> Self {
        let mut walk = Walk::default();
        walk.root("Input", &types.input);
        walk.root("Output", &types.output);
        let rows = types
            .rows
            .iter()
            .map(|(query, shape)| {
                let name = walk.unique(&format!("{}Row", pascal(query)));
                walk.root(&name, shape);
                (query.clone(), name)
            })
            .collect();
        Self {
            node: types.id.clone(),
            defs: walk.defs,
            rows,
            errors: types.errors.clone(),
            connections: types
                .connections
                .iter()
                .map(|c| (c.handle.clone(), c.optional))
                .collect(),
        }
    }
}

#[derive(Default)]
struct Walk {
    defs: Vec<Def>,
    names: BTreeSet<String>,
}

impl Walk {
    fn root(&mut self, name: &str, shape: &Shape) {
        self.names.insert(name.to_owned());
        let index = self.defs.len();
        self.defs.push(Def {
            name: name.to_owned(),
            props: Vec::new(),
        });
        if let (Shape::Object(object), _) = shape.without_null() {
            let props = self.props(name, &object.fields);
            if let Some(def) = self.defs.get_mut(index) {
                def.props = props;
            }
        }
    }

    fn props(&mut self, owner: &str, fields: &[blok_domain::FieldShape]) -> Vec<Prop> {
        fields
            .iter()
            .map(|field| {
                let hint = format!("{owner}{}", pascal(&field.name));
                let (ty, nullable) = self.ty(&field.shape, &hint);
                Prop {
                    key: field.name.clone(),
                    ty,
                    required: field.required,
                    nullable,
                }
            })
            .collect()
    }

    /// The type of `shape` and whether it may be null; a nested object becomes the def `hint`.
    fn ty(&mut self, shape: &Shape, hint: &str) -> (Ty, bool) {
        let (inner, nullable) = shape.without_null();
        let ty = match inner {
            Shape::Any | Shape::Null | Shape::Union(_) => Ty::Any,
            Shape::Bool => Ty::Bool,
            Shape::Integer => Ty::Int,
            Shape::Number => Ty::Float,
            Shape::String => Ty::Str,
            Shape::Literals(values) => literal_ty(values),
            Shape::Array(item) => Ty::List(Box::new(self.ty(item, &format!("{hint}Item")).0)),
            Shape::Object(object) if object.fields.is_empty() => Ty::Map,
            Shape::Object(object) => {
                let name = self.unique(hint);
                let index = self.defs.len();
                self.defs.push(Def {
                    name: name.clone(),
                    props: Vec::new(),
                });
                let props = self.props(&name, &object.fields);
                if let Some(def) = self.defs.get_mut(index) {
                    def.props = props;
                }
                Ty::Named(name)
            }
        };
        (ty, nullable)
    }

    fn unique(&mut self, hint: &str) -> String {
        let mut name = hint.to_owned();
        let mut n = 2;
        while !self.names.insert(name.clone()) {
            name = format!("{hint}{n}");
            n += 1;
        }
        name
    }
}

fn literal_ty(values: &[Value]) -> Ty {
    if values.iter().all(Value::is_string) {
        Ty::Str
    } else if values.iter().all(|v| v.is_i64() || v.is_u64()) {
        Ty::Int
    } else if values.iter().all(Value::is_number) {
        Ty::Float
    } else if values.iter().all(Value::is_boolean) {
        Ty::Bool
    } else {
        Ty::Any
    }
}

/// `order_id`, `order-id` → `OrderId`; a leading digit gets an `N`.
pub(super) fn pascal(raw: &str) -> String {
    let mut out = String::new();
    for word in raw.split(|c: char| !c.is_ascii_alphanumeric()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() {
        return "Field".to_owned();
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'N');
    }
    out
}

/// [`pascal`] with a lowercase first letter.
pub(super) fn camel(raw: &str) -> String {
    let p = pascal(raw);
    let mut chars = p.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_ascii_lowercase().to_string() + chars.as_str()
    })
}

/// Field identifiers of one type, each unique and none in `reserved` (a `_` is appended).
pub(super) fn idents(props: &[Prop], case: fn(&str) -> String, reserved: &[&str]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    props
        .iter()
        .map(|prop| {
            let mut name = case(&prop.key);
            if reserved.contains(&name.as_str()) {
                name.push('_');
            }
            let base = name.clone();
            let mut n = 2;
            while !seen.insert(name.clone()) {
                name = format!("{base}{n}");
                n += 1;
            }
            name
        })
        .collect()
}

/// A double-quoted string literal (JSON escaping), valid in every emitted language but Dart,
/// Kotlin and Swift, which also need `$`/`\(` left alone (see the emitters).
pub(super) fn quoted(raw: &str) -> String {
    Value::from(raw).to_string()
}

pub(super) fn header(comment: &str, node: &str) -> String {
    format!("{comment} Generated by blokctl from the contract of {node}: do not edit.\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn required_or_null(key: &str) -> Prop {
        Prop {
            key: key.to_owned(),
            ty: Ty::Str,
            required: true,
            nullable: true,
        }
    }

    pub(super) fn sample() -> NodeTypes {
        let contract: blok_domain::NodeContract = serde_json::from_value(json!({
            "id": "shop/create-order@1",
            "input": {"type": "object", "required": ["customer", "items"], "properties": {
                "customer": {"type": "string"},
                "items": {"type": "array", "items": {"type": "object", "required": ["sku", "qty"],
                    "properties": {"sku": {"type": "string"}, "qty": {"type": "integer"}}}},
                "note": {"type": ["string", "null"]},
                "class": {"enum": ["a", "b"]},
                "meta": {"type": "object"}
            }},
            "output": {"type": "object", "additionalProperties": false, "required": ["id", "total"],
                "properties": {"id": {"type": "string"}, "total": {"type": "number"},
                    "paid": {"type": "boolean"}}},
            "errors": ["out_of_stock", "not_found"],
            "connections": {"stripe": {"provider": "stripe"}, "slack": {"provider": "slack", "optional": true}}
        }))
        .unwrap();
        NodeTypes::of(&contract)
    }

    #[test]
    fn nested_objects_get_named_types_after_their_path() {
        let model = Model::of(&sample());
        let names: Vec<&str> = model.defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Input", "InputItemsItem", "Output"]);
        let items = model.defs[0]
            .props
            .iter()
            .find(|p| p.key == "items")
            .unwrap();
        assert_eq!(
            items.ty,
            Ty::List(Box::new(Ty::Named("InputItemsItem".into())))
        );
        let note = model.defs[0]
            .props
            .iter()
            .find(|p| p.key == "note")
            .unwrap();
        assert_eq!((note.ty.clone(), note.nullable), (Ty::Str, true));
        assert_eq!(
            types_dir_name("shop/create-order@1"),
            "shop/create_order_v1"
        );
        assert_eq!(pascal("order_id"), "OrderId");
        assert_eq!(camel("2fa-code"), "n2faCode");
        assert!(clashes(PolyLang::Java, "final class Input {", &sample()));
        assert!(clashes(
            PolyLang::Kotlin,
            "data class InputItemsItem(val a: Int)",
            &sample()
        ));
        assert!(!clashes(
            PolyLang::Java,
            "final class InputHandler {",
            &sample()
        ));
    }

    #[test]
    fn every_language_but_rust_gets_type_files() {
        for lang in PolyLang::ALL {
            let files = type_files(lang, &sample(), Some("h0"));
            assert_eq!(files.is_empty(), lang == PolyLang::Rust, "{lang:?}");
            for (_, text) in files {
                assert!(text.contains("shop/create-order@1"), "{lang:?}: {text}");
            }
        }
    }

    #[test]
    fn a_node_that_runs_sql_gets_a_row_type_per_query() {
        let contract: blok_domain::NodeContract = serde_json::from_value(json!({
            "id": "orders/total@1", "input": {"type": "object"}, "output": {"type": "object"},
            "effects": ["db.read"]
        }))
        .unwrap();
        let row = Shape::of(
            &json!({"type": "object", "required": ["id", "note"], "properties": {
            "id": {"type": "string"}, "note": {"type": ["string", "null"]}}}),
        );
        let rows = vec![("orders/get".to_owned(), row)];
        let types = NodeTypes::of(&contract).with_rows(&contract, &rows);
        let model = Model::of(&types);
        assert_eq!(
            model.rows,
            [("orders/get".to_owned(), "OrdersGetRow".to_owned())]
        );
        for lang in PolyLang::ALL.into_iter().filter(|l| *l != PolyLang::Rust) {
            let text: String = type_files(lang, &types, Some("h0"))
                .into_iter()
                .map(|(_, t)| t)
                .collect();
            let docs = matches!(lang, PolyLang::Php | PolyLang::Ruby | PolyLang::Elixir);
            assert_eq!(text.contains("OrdersGetRow"), !docs, "{lang:?}: {text}");
        }
        let plain = blok_domain::NodeContract {
            effects: Vec::new(),
            ..contract
        };
        assert_eq!(NodeTypes::of(&plain).with_rows(&plain, &rows).rows, []);
    }
}
