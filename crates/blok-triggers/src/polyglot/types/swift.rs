//! Swift: a `Codable` struct per object type with `from(_:)` and `toMap()`, `Connections` and the
//! error codes. A handler keeps the `[String: Any]` signature and decodes with
//! `try Input.from(input)`; any value the contract leaves open is a `BlokJSON`.

use std::fmt::Write as _;

use super::{Def, Model, Prop, Ty, camel, header, idents, quoted};

const RESERVED: [&str; 32] = [
    "associatedtype",
    "class",
    "deinit",
    "enum",
    "extension",
    "fileprivate",
    "func",
    "import",
    "init",
    "inout",
    "internal",
    "let",
    "open",
    "operator",
    "private",
    "protocol",
    "public",
    "rethrows",
    "static",
    "struct",
    "subscript",
    "typealias",
    "var",
    "break",
    "case",
    "continue",
    "default",
    "defer",
    "do",
    "else",
    "self",
    "toMap",
];

pub(in crate::polyglot) fn types(model: &Model) -> String {
    let mut out = header("//", &model.node);
    out.push_str("import Foundation\n\n");
    for def in &model.defs {
        out.push_str(&structure(def));
    }
    let connections = Def {
        name: "Connections".to_owned(),
        props: model
            .connections
            .iter()
            .map(|(handle, optional)| Prop {
                key: handle.clone(),
                ty: Ty::List(Box::new(Ty::Any)),
                required: !optional,
                nullable: false,
            })
            .collect(),
    };
    out.push_str("/// Each declared connection's fields, by handle: `try Connections.from(ctx[\"connections\"] ?? [:])`.\n");
    out.push_str(&structure(&connections).replace("[BlokJSON]", "[String: String]"));
    out.push_str("/// The codes the contract declares in \"errors\".\npublic enum ErrorCode {\n");
    for code in &model.errors {
        let _ = writeln!(
            out,
            "    public static let {} = {}",
            camel(code),
            quoted(code)
        );
    }
    out.push_str("}\n\n");
    out.push_str(SUPPORT);
    out
}

fn structure(def: &Def) -> String {
    let names = idents(&def.props, camel, &RESERVED);
    let mut fields = String::new();
    let mut keys = String::new();
    let mut encodes = String::new();
    for (prop, name) in def.props.iter().zip(&names) {
        let optional = if prop.optional() { "?" } else { "" };
        let _ = writeln!(
            fields,
            "    public var {name}: {}{optional}",
            swift_ty(&prop.ty)
        );
        let encode = if prop.optional() && !prop.required {
            "encodeIfPresent"
        } else {
            "encode"
        };
        let _ = writeln!(
            encodes,
            "        try fields.{encode}(self.{name}, forKey: .{name})"
        );
        let _ = writeln!(keys, "        case {name} = {}", quoted(&prop.key));
    }
    let coding = if def.props.is_empty() {
        String::new()
    } else {
        format!("\n    enum CodingKeys: String, CodingKey {{\n{keys}    }}\n")
    };
    // Swift leaves a nil out; a required field that may be null has to be written.
    let encoding = if def.props.iter().any(|p| p.required && p.nullable) {
        format!(
            "\n    public func encode(to encoder: Encoder) throws {{\n        var fields = encoder.container(keyedBy: CodingKeys.self)\n{encodes}    }}\n"
        )
    } else {
        String::new()
    };
    format!(
        "public struct {name}: Codable {{\n{fields}{coding}{encoding}\n    public static func from(_ value: Any) throws -> {name} {{\n        try BlokTypes.decode({name}.self, value)\n    }}\n\n    public func toMap() throws -> Any {{\n        try BlokTypes.encode(self)\n    }}\n}}\n\n",
        name = def.name
    )
}

fn swift_ty(ty: &Ty) -> String {
    match ty {
        Ty::Any => "BlokJSON".to_owned(),
        Ty::Bool => "Bool".to_owned(),
        Ty::Int => "Int64".to_owned(),
        Ty::Float => "Double".to_owned(),
        Ty::Str => "String".to_owned(),
        Ty::Map => "[String: BlokJSON]".to_owned(),
        Ty::List(item) => format!("[{}]", swift_ty(item)),
        Ty::Named(name) => name.clone(),
    }
}

const SUPPORT: &str = r"/// A JSON value the contract leaves open.
public enum BlokJSON: Codable, Equatable {
    case null
    case bool(Bool)
    case number(Double)
    /// A whole number a Double would round (past 2^53).
    case integer(Int64)
    case string(String)
    case array([BlokJSON])
    case object([String: BlokJSON])

    public init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() {
            self = .null
        } else if let b = try? c.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? c.decode(Int64.self), i.magnitude > 9_007_199_254_740_992 {
            self = .integer(i)
        } else if let n = try? c.decode(Double.self) {
            self = .number(n)
        } else if let s = try? c.decode(String.self) {
            self = .string(s)
        } else if let a = try? c.decode([BlokJSON].self) {
            self = .array(a)
        } else {
            self = .object(try c.decode([String: BlokJSON].self))
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let b): try c.encode(b)
        case .number(let n): try c.encode(n)
        case .integer(let i): try c.encode(i)
        case .string(let s): try c.encode(s)
        case .array(let a): try c.encode(a)
        case .object(let o): try c.encode(o)
        }
    }
}

/// Conversions between the worker's JSON values and the generated types.
enum BlokTypes {
    static func decode<T: Decodable>(_ type: T.Type, _ value: Any) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: value, options: [.fragmentsAllowed])
        return try JSONDecoder().decode(type, from: data)
    }

    static func encode<T: Encodable>(_ value: T) throws -> Any {
        let data = try JSONEncoder().encode(value)
        return try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
    }
}
";

#[cfg(test)]
mod tests {
    use super::super::{
        Model,
        tests::{required_or_null, sample},
    };
    use super::*;

    #[test]
    fn a_required_field_that_may_be_null_is_written_as_null() {
        let note = || Prop {
            required: false,
            ..required_or_null("note")
        };
        let def = |props| Def {
            name: "Output".to_owned(),
            props,
        };
        assert!(!structure(&def(vec![note()])).contains("func encode("));
        let text = structure(&def(vec![required_or_null("nickname"), note()]));
        assert!(
            text.contains("try fields.encode(self.nickname, forKey: .nickname)"),
            "{text}"
        );
        assert!(
            text.contains("try fields.encodeIfPresent(self.note, forKey: .note)"),
            "{text}"
        );
    }

    #[test]
    fn each_object_is_a_codable_struct_keyed_by_its_json_names() {
        let text = types(&Model::of(&sample()));
        assert!(text.contains("public struct Input: Codable {"), "{text}");
        assert!(text.contains("    public var customer: String\n"), "{text}");
        assert!(text.contains("    public var note: String?\n"), "{text}");
        assert!(
            text.contains("    public var items: [InputItemsItem]\n"),
            "{text}"
        );
        assert!(
            text.contains("    public var meta: [String: BlokJSON]?\n"),
            "{text}"
        );
        assert!(text.contains("        case class_ = \"class\""), "{text}");
        assert!(
            text.contains("    public var slack: [String: String]?\n"),
            "{text}"
        );
        assert!(
            text.contains("    public static let outOfStock = \"out_of_stock\""),
            "{text}"
        );
    }
}
