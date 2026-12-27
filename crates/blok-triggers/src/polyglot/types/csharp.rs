//! C#: a record per object type (System.Text.Json names each property after its JSON key) with
//! `From(node)`, `Connections` and the error codes. A handler keeps the `JsonObject` signature,
//! decodes with `Input.From(input)` and may return a record: the worker serializes it.

use std::fmt::Write as _;

use super::{Model, Prop, Ty, header, idents, pascal, quoted};

const RESERVED: [&str; 6] = [
    "From",
    "EqualityContract",
    "ToString",
    "GetHashCode",
    "Equals",
    "GetType",
];

pub(in crate::polyglot) fn types(model: &Model, namespace: Option<&str>) -> String {
    let mut out = header("//", &model.node);
    out.push_str("using System.Text.Json;\nusing System.Text.Json.Nodes;\nusing System.Text.Json.Serialization;\n\n");
    if let Some(namespace) = namespace {
        let _ = writeln!(out, "namespace {namespace};\n");
    }
    for def in &model.defs {
        out.push_str(&record(&def.name, &def.props, false));
    }
    let connections: Vec<Prop> = model
        .connections
        .iter()
        .map(|(handle, optional)| Prop {
            key: handle.clone(),
            ty: Ty::Map,
            required: !optional,
            nullable: false,
        })
        .collect();
    out.push_str("/// Each declared connection's fields, by handle: `Connections.From(ctx[\"connections\"])`.\n");
    out.push_str(&record("Connections", &connections, true));
    out.push_str(
        "/// The codes the contract declares in \"errors\".\npublic static class ErrorCode\n{\n",
    );
    for code in &model.errors {
        let _ = writeln!(
            out,
            "    public const string {} = {};",
            pascal(code),
            quoted(code)
        );
    }
    out.push_str("}\n\n/// A business error with a declared code: `throw new NodeFailure(ErrorCode.NotFound, \"..\")`.\npublic sealed class NodeFailure(string code, string message) : Exception(message)\n{\n    public string Code { get; } = code;\n}\n");
    out
}

fn record(name: &str, props: &[Prop], strings: bool) -> String {
    let mut reserved: Vec<&str> = RESERVED.to_vec();
    reserved.push(name);
    let names = idents(props, pascal, &reserved);
    let mut order: Vec<(&Prop, &String)> = props.iter().zip(&names).collect();
    order.sort_by_key(|(p, _)| p.optional());
    let params: Vec<String> = order
        .iter()
        .map(|(prop, ident)| {
            let ty = if strings {
                "Dictionary<string, string>".to_owned()
            } else {
                cs_ty(&prop.ty)
            };
            let key = quoted(&prop.key);
            if prop.optional() {
                let nullable = if ty.ends_with('?') { String::new() } else { "?".to_owned() };
                // A required field is written even when it is null: leaving it out fails the contract.
                let left_out = if prop.required { "" } else { ", JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)" };
                format!("    [property: JsonPropertyName({key}){left_out}] {ty}{nullable} {ident} = null")
            } else {
                format!("    [property: JsonPropertyName({key})] {ty} {ident}")
            }
        })
        .collect();
    format!(
        "public sealed record {name}(\n{})\n{{\n    public static {name} From(JsonNode? node) =>\n        node.Deserialize<{name}>() ?? throw new JsonException(\"{name} is null\");\n}}\n\n",
        params.join(",\n")
    )
}

fn cs_ty(ty: &Ty) -> String {
    match ty {
        Ty::Any => "JsonNode?".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::Int => "long".to_owned(),
        Ty::Float => "double".to_owned(),
        Ty::Str => "string".to_owned(),
        Ty::Map => "JsonObject".to_owned(),
        Ty::List(item) => format!("List<{}>", cs_ty(item)),
        Ty::Named(name) => name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Model,
        tests::{required_or_null, sample},
    };
    use super::*;

    #[test]
    fn a_required_field_that_may_be_null_is_written_as_null() {
        let text = record("Output", &[required_or_null("nickname")], false);
        assert!(
            text.contains("    [property: JsonPropertyName(\"nickname\")] string? Nickname = null"),
            "{text}"
        );
    }

    #[test]
    fn each_object_is_a_record_named_after_its_json_keys() {
        let text = types(&Model::of(&sample()), Some("H0"));
        assert!(text.contains("namespace H0;"));
        assert!(
            text.contains("    [property: JsonPropertyName(\"customer\")] string Customer,"),
            "{text}"
        );
        assert!(
            text.contains(
                "    [property: JsonPropertyName(\"items\")] List<InputItemsItem> Items,"
            ),
            "{text}"
        );
        assert!(
            text.contains("JsonIgnoreCondition.WhenWritingNull)] string? Note = null"),
            "{text}"
        );
        assert!(
            text.contains(
                "JsonIgnoreCondition.WhenWritingNull)] Dictionary<string, string>? Slack = null"
            ),
            "{text}"
        );
        assert!(
            text.contains("    public const string OutOfStock = \"out_of_stock\";"),
            "{text}"
        );
    }
}
