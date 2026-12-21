//! Java: a record per object type with `from(map)` and `toMap()`, `Connections`, the error codes
//! as the `ErrorCode` enum (`throw ErrorCode.NOT_FOUND.fail("..")`), and the worker's entry, which
//! runs `execute` typed (`static Output execute(Input input, Map<String, Object> ctx)`) or on maps.

use std::fmt::Write as _;

use super::{Def, Model, Ty, camel, header, idents, quoted};

/// Record components that would clash with `Object` or the generated methods.
const RESERVED: [&str; 62] = [
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "void",
    "volatile",
    "while",
    "true",
    "false",
    "null",
    "var",
    "record",
    "yield",
    "toMap",
    "hashCode",
    "toString",
    "getClass",
    "equals",
    "clone",
];

pub(in crate::polyglot) fn types(model: &Model, package: Option<&str>) -> Vec<(String, String)> {
    let head = |imports: &str| {
        let mut out = header("//", &model.node);
        if let Some(package) = package {
            let _ = writeln!(out, "package {package};");
        }
        let _ = writeln!(out, "\n{imports}");
        out
    };
    let imports =
        "import java.util.LinkedHashMap;\nimport java.util.List;\nimport java.util.Map;\n";
    let mut files: Vec<(String, String)> = model
        .defs
        .iter()
        .map(|def| (format!("{}.java", def.name), head(imports) + &record(def)))
        .collect();
    files.push((
        "Connections.java".into(),
        head(imports) + &connections(model),
    ));
    files.push(("ErrorCode.java".into(), head("") + &errors(model)));
    files.push(("BlokTypes.java".into(), head(imports) + SUPPORT));
    files
}

fn record(def: &Def) -> String {
    let names = idents(&def.props, camel, &RESERVED);
    let components: Vec<String> = def
        .props
        .iter()
        .zip(&names)
        .map(|(p, n)| format!("{} {n}", java_ty(&p.ty)))
        .collect();
    let args: Vec<String> = def
        .props
        .iter()
        .map(|p| from_expr(&p.ty, &format!("m.get({})", quoted(&p.key)), 0))
        .collect();
    let mut out = format!(
        "public record {}({}) implements BlokTypes.Shape {{\n",
        def.name,
        components.join(", ")
    );
    let _ = writeln!(
        out,
        "    public static {0} from(Object raw) {{\n        if (raw == null) return null;\n        Map<String, Object> m = BlokTypes.map(raw);\n        return new {0}({1});\n    }}\n",
        def.name,
        args.join(", ")
    );
    out.push_str("    public Map<String, Object> toMap() {\n        Map<String, Object> m = new LinkedHashMap<>();\n");
    for (prop, name) in def.props.iter().zip(&names) {
        let _ = writeln!(
            out,
            "        BlokTypes.put(m, {}, {name}, {});",
            quoted(&prop.key),
            prop.required
        );
    }
    out.push_str("        return m;\n    }\n}\n");
    out
}

fn java_ty(ty: &Ty) -> String {
    match ty {
        Ty::Any => "Object".to_owned(),
        Ty::Bool => "Boolean".to_owned(),
        Ty::Int => "Long".to_owned(),
        Ty::Float => "Double".to_owned(),
        Ty::Str => "String".to_owned(),
        Ty::Map => "Map<String, Object>".to_owned(),
        Ty::List(item) => format!("List<{}>", java_ty(item)),
        Ty::Named(name) => name.clone(),
    }
}

fn from_expr(ty: &Ty, value: &str, depth: usize) -> String {
    match ty {
        Ty::Any => value.to_owned(),
        Ty::Bool => format!("BlokTypes.bool({value})"),
        Ty::Int => format!("BlokTypes.integer({value})"),
        Ty::Float => format!("BlokTypes.number({value})"),
        Ty::Str => format!("BlokTypes.str({value})"),
        Ty::Map => format!("BlokTypes.map({value})"),
        Ty::Named(name) => format!("{name}.from({value})"),
        Ty::List(item) => {
            let v = format!("v{depth}");
            let each = from_expr(item, &v, depth + 1);
            format!("BlokTypes.list({value}, {v} -> {each})")
        }
    }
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
    let components: Vec<String> = names
        .iter()
        .map(|n| format!("Map<String, String> {n}"))
        .collect();
    let args: Vec<String> = props
        .iter()
        .map(|p| format!("BlokTypes.strings(m.get({}))", quoted(&p.key)))
        .collect();
    format!(
        "/** Each declared connection's fields, by handle: `Connections.from(ctx.get(\"connections\"))`. */\npublic record Connections({}) {{\n    public static Connections from(Object raw) {{\n        Map<String, Object> m = raw == null ? Map.of() : BlokTypes.map(raw);\n        return new Connections({});\n    }}\n}}\n",
        components.join(", "),
        args.join(", ")
    )
}

fn errors(model: &Model) -> String {
    let constants: Vec<String> = model
        .errors
        .iter()
        .map(|code| format!("    {}({})", constant(code), quoted(code)))
        .collect();
    format!(
        "/** The codes the contract declares in \"errors\": `throw ErrorCode.NOT_FOUND.fail(\"..\")`. */\npublic enum ErrorCode {{\n{};\n\n    public final String code;\n\n    ErrorCode(String code) {{\n        this.code = code;\n    }}\n\n    public BlokTypes.Failure fail(String message) {{\n        return new BlokTypes.Failure(code, message);\n    }}\n}}\n",
        constants.join(",\n")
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

const SUPPORT: &str = r#"/** Conversions between the worker's JSON values and the generated records. */
final class BlokTypes {
    private BlokTypes() {}

    /** A generated record. */
    public interface Shape {
        Map<String, Object> toMap();
    }

    /** A business error with a declared code. */
    public static final class Failure extends RuntimeException {
        private final String code;

        Failure(String code, String message) {
            super(message);
            this.code = code;
        }

        public String getCode() {
            return code;
        }
    }

    static String str(Object v) {
        return v == null ? null : v.toString();
    }

    static Long integer(Object v) {
        return v == null ? null : ((Number) v).longValue();
    }

    static Double number(Object v) {
        return v == null ? null : ((Number) v).doubleValue();
    }

    static Boolean bool(Object v) {
        return (Boolean) v;
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> map(Object v) {
        return (Map<String, Object>) v;
    }

    @SuppressWarnings("unchecked")
    static Map<String, String> strings(Object v) {
        return (Map<String, String>) v;
    }

    static <T> List<T> list(Object v, java.util.function.Function<Object, T> each) {
        if (v == null) return null;
        List<T> out = new java.util.ArrayList<>();
        for (Object item : (List<?>) v) out.add(each.apply(item));
        return out;
    }

    static Object out(Object v) {
        if (v instanceof Shape s) return s.toMap();
        if (v instanceof List<?> l) {
            List<Object> out = new java.util.ArrayList<>();
            for (Object item : l) out.add(out(item));
            return out;
        }
        return v;
    }

    static void put(Map<String, Object> m, String key, Object v, boolean required) {
        if (v != null || required) m.put(key, out(v));
    }
}
"#;

/// The worker's entry for one handler class: `execute` on maps calls the handler's `execute`,
/// typed or not (`typed` only when the generated types are in the package).
pub(in crate::polyglot) fn entry(package: &str, class: &str, typed: bool) -> String {
    let typed_adapter = if typed {
        "    interface Typed<C, O> {\n        O apply(Input input, C ctx) throws Exception;\n    }\n\n    @SuppressWarnings(\"unchecked\")\n    static <C, O> Untyped<Object> adapt(Typed<C, O> fn) {\n        return (in, ctx) -> BlokTypes.out(fn.apply(Input.from(in), (C) ctx));\n    }\n\n"
    } else {
        ""
    };
    format!(
        "// Generated by blokctl: do not edit.\npackage {package};\n\nimport java.util.Map;\n\npublic final class BlokEntry {{\n    interface Untyped<C> {{\n        Object apply(Map<String, Object> input, C ctx) throws Exception;\n    }}\n\n    @SuppressWarnings(\"unchecked\")\n    static <C> Untyped<Object> adapt(Untyped<C> fn) {{\n        return (in, ctx) -> fn.apply(in, (C) ctx);\n    }}\n\n{typed_adapter}    private static final Untyped<Object> HANDLER = adapt({class}::execute);\n\n    @SuppressWarnings(\"unchecked\")\n    public static Object execute(Object input, Object ctx) throws Exception {{\n        return HANDLER.apply((Map<String, Object>) input, ctx);\n    }}\n}}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Model, tests::sample};
    use super::*;

    #[test]
    fn each_object_is_a_record_with_from_and_to_map() {
        let model = Model::of(&sample());
        let files = types(&model, Some("h0"));
        let file = |name: &str| &files.iter().find(|(n, _)| n == name).unwrap().1;
        let input = file("Input.java");
        assert!(input.contains("package h0;"));
        assert!(input.contains("public record Input(String class_, String customer, List<InputItemsItem> items, Map<String, Object> meta, String note)"), "{input}");
        assert!(
            input.contains("BlokTypes.list(m.get(\"items\"), v0 -> InputItemsItem.from(v0))"),
            "{input}"
        );
        assert!(
            file("ErrorCode.java")
                .contains("    OUT_OF_STOCK(\"out_of_stock\"),\n    NOT_FOUND(\"not_found\");")
        );
        assert!(file("Connections.java").contains(
            "public record Connections(Map<String, String> slack, Map<String, String> stripe)"
        ));
        assert!(entry("h0", "Greet", true).contains("adapt(Greet::execute)"));
    }
}
