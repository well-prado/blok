//! Kotlin: a data class per object type with `from(map)` and `toMap()`, `Connections` and the
//! error codes. A handler keeps the map signature and decodes with `Input.from(input)`.

use std::fmt::Write as _;

use super::{Def, Model, Ty, camel, header, idents};

const RESERVED: [&str; 31] = [
    "as",
    "break",
    "class",
    "continue",
    "do",
    "else",
    "false",
    "for",
    "fun",
    "if",
    "in",
    "interface",
    "is",
    "null",
    "object",
    "package",
    "return",
    "super",
    "this",
    "throw",
    "true",
    "try",
    "typealias",
    "typeof",
    "val",
    "var",
    "when",
    "while",
    "toMap",
    "hashCode",
    "toString",
];

/// A Kotlin string literal: JSON escaping plus `$`.
fn lit(raw: &str) -> String {
    super::quoted(raw).replace('$', "\\$")
}

pub(in crate::polyglot) fn types(model: &Model, package: Option<&str>) -> String {
    let mut out = header("//", &model.node);
    if let Some(package) = package {
        let _ = writeln!(out, "package {package}");
    }
    out.push('\n');
    for def in &model.defs {
        out.push_str(&data_class(def));
    }
    out.push_str(&connections(model));
    out.push_str("/** The codes the contract declares in \"errors\". */\nobject ErrorCode {\n");
    for code in &model.errors {
        let _ = writeln!(out, "    const val {} = {}", constant(code), lit(code));
    }
    out.push_str("}\n\n");
    out.push_str(SUPPORT);
    out
}

fn data_class(def: &Def) -> String {
    let names = idents(&def.props, camel, &RESERVED);
    let mut params = Vec::new();
    let mut args = Vec::new();
    let mut puts = String::new();
    for (prop, name) in def.props.iter().zip(&names) {
        let value = format!("m[{}]", lit(&prop.key));
        let (ty, conv) = if prop.optional() || prop.ty == Ty::Any {
            (
                format!("{}? = null", kt_ty(&prop.ty)),
                from_expr(&prop.ty, &value, 0),
            )
        } else {
            (kt_ty(&prop.ty), required(&prop.ty, &value, 0))
        };
        params.push(format!("    val {name}: {ty}"));
        args.push(conv);
        let put = format!("put({}, BlokTypes.out({name}))", lit(&prop.key));
        if prop.required {
            let _ = writeln!(puts, "        {put}");
        } else {
            let _ = writeln!(puts, "        if ({name} != null) {put}");
        }
    }
    // Kotlin refuses a data class with no constructor parameter.
    let kind = if params.is_empty() {
        "class"
    } else {
        "data class"
    };
    format!(
        "{kind} {name}(\n{params}\n) : BlokShape {{\n    override fun toMap(): Map<String, Any?> = buildMap {{\n{puts}    }}\n\n    companion object {{\n        fun from(raw: Any?): {name} {{\n            val m = BlokTypes.map(raw) ?: emptyMap()\n            return {name}({args})\n        }}\n    }}\n}}\n\n",
        name = def.name,
        params = params.join(",\n"),
        args = args.join(", ")
    )
}

fn kt_ty(ty: &Ty) -> String {
    match ty {
        Ty::Any => "Any".to_owned(),
        Ty::Bool => "Boolean".to_owned(),
        Ty::Int => "Long".to_owned(),
        Ty::Float => "Double".to_owned(),
        Ty::Str => "String".to_owned(),
        Ty::Map => "Map<String, Any?>".to_owned(),
        Ty::List(item) if **item == Ty::Any => "List<Any?>".to_owned(),
        Ty::List(item) => format!("List<{}>", kt_ty(item)),
        Ty::Named(name) => name.clone(),
    }
}

/// A conversion to the nullable type.
fn from_expr(ty: &Ty, value: &str, depth: usize) -> String {
    match ty {
        Ty::Any => value.to_owned(),
        Ty::Bool => format!("({value} as Boolean?)"),
        Ty::Int => format!("BlokTypes.long({value})"),
        Ty::Float => format!("BlokTypes.double({value})"),
        Ty::Str => format!("({value}?.toString())"),
        Ty::Map => format!("BlokTypes.map({value})"),
        Ty::Named(name) => format!("({value}?.let {{ {name}.from(it) }})"),
        Ty::List(item) => {
            let v = format!("v{depth}");
            let each = if **item == Ty::Any {
                v.clone()
            } else {
                required(item, &v, depth + 1)
            };
            format!("(({value}) as List<*>?)?.map {{ {v} -> {each} }}")
        }
    }
}

/// A conversion to the non-null type: the worker validated the input against the contract.
fn required(ty: &Ty, value: &str, depth: usize) -> String {
    if *ty == Ty::Any {
        return value.to_owned();
    }
    format!("{}!!", from_expr(ty, value, depth))
}

fn connections(model: &Model) -> String {
    let props: Vec<super::Prop> = model
        .connections
        .iter()
        .map(|(handle, optional)| super::Prop {
            key: handle.clone(),
            ty: Ty::Map,
            required: !optional,
            nullable: false,
        })
        .collect();
    let names = idents(&props, camel, &RESERVED);
    let params: Vec<String> = props
        .iter()
        .zip(&names)
        .map(|(p, n)| {
            let optional = if p.required { "" } else { "? = null" };
            format!("    val {n}: Map<String, String>{optional}")
        })
        .collect();
    let args: Vec<String> = props
        .iter()
        .map(|p| {
            let bang = if p.required { "!!" } else { "" };
            format!("BlokTypes.strings(m[{}]){bang}", lit(&p.key))
        })
        .collect();
    let kind = if params.is_empty() {
        "class"
    } else {
        "data class"
    };
    format!(
        "/** Each declared connection's fields, by handle: `Connections.from(ctx[\"connections\"])`. */\n{kind} Connections(\n{}\n) {{\n    companion object {{\n        fun from(raw: Any?): Connections {{\n            val m = BlokTypes.map(raw) ?: emptyMap()\n            return Connections({})\n        }}\n    }}\n}}\n\n",
        params.join(",\n"),
        args.join(", ")
    )
}

fn constant(code: &str) -> String {
    let mut name: String = code
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, 'E');
    }
    name
}

const SUPPORT: &str = r#"/** A generated type. */
interface BlokShape {
    fun toMap(): Map<String, Any?>
}

/** Conversions between the worker's JSON values and the generated types. */
object BlokTypes {
    fun long(v: Any?): Long? = (v as Number?)?.toLong()

    fun double(v: Any?): Double? = (v as Number?)?.toDouble()

    @Suppress("UNCHECKED_CAST")
    fun map(v: Any?): Map<String, Any?>? = v as Map<String, Any?>?

    @Suppress("UNCHECKED_CAST")
    fun strings(v: Any?): Map<String, String>? = v as Map<String, String>?

    fun out(v: Any?): Any? = when (v) {
        is BlokShape -> v.toMap()
        is List<*> -> v.map { out(it) }
        else -> v
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::super::{Model, tests::sample};
    use super::*;

    #[test]
    fn each_object_is_a_data_class_with_from_and_to_map() {
        let text = types(&Model::of(&sample()), Some("h0"));
        assert!(text.contains("package h0\n"));
        assert!(text.contains("    val customer: String,"), "{text}");
        assert!(text.contains("    val note: String? = null"), "{text}");
        assert!(text.contains("    val class_: String? = null"), "{text}");
        assert!(
            text.contains("    val items: List<InputItemsItem>"),
            "{text}"
        );
        assert!(
            text.contains("map { v0 -> (v0?.let { InputItemsItem.from(it) })!! }"),
            "{text}"
        );
        assert!(
            text.contains("    const val OUT_OF_STOCK = \"out_of_stock\""),
            "{text}"
        );
        assert!(
            text.contains("    val slack: Map<String, String>? = null"),
            "{text}"
        );
    }
}
