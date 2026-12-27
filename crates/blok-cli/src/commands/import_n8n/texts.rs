//! The nodes that turn a text into another: Markdown, XML, an HTML table, a CSV file, and dates.
use serde_json::Value;

use super::export::Node;
use super::js::{Js, literal};
use super::made::{Arg, Made};
use super::own::{Translated, object, one, to_file};

/// Translates a node this file knows; `None` for the others.
pub(super) fn translate(node: &Node) -> Option<Translated> {
    let made = match node.kind.as_str() {
        "markdown" if matches!(node.word("mode"), "" | "htmlToMarkdown") => markdown(node),
        "xml" if node.word("mode") == "jsonToxml" => to_xml(node),
        "xml" => from_xml(node),
        "html" if node.word("operation") == "convertToHtmlTable" => html_table(node),
        "spreadsheetFile"
            if node.word("operation") == "toFile" && node.word("fileFormat") == "csv" =>
        {
            return Some(to_file(node));
        }
        "dateTime" if node.version < 2.0 => old_date(node),
        "dateTime" => new_date(node),
        _ => return None,
    };
    Some(Ok(made))
}

/// The options of a node that were filled in, as one object.
fn options(node: &Node, js: &mut Js) -> String {
    match node.param("options") {
        given @ Value::Object(all) if !all.is_empty() => format!(", {}", js.value(given)),
        _ => String::new(),
    }
}

fn named<'a>(node: &'a Node, path: &str, otherwise: &'a str) -> Value {
    let name = match node.word(path) {
        "" => otherwise,
        name => name,
    };
    Value::String(name.to_owned())
}

/// A field beside those that arrived; `keep` empty leaves them out.
fn field(node: &Node, keep: &str, name: &Value, value: &str, mut js: Js) -> Made {
    let mut how = Vec::new();
    if !keep.is_empty() {
        how.push(("keep", literal(keep)));
    }
    // From version 2 on the date's name is one name, dots and all.
    if node.kind == "dateTime" && node.version >= 2.0 {
        how.push(("dots", "false".to_owned()));
    }
    let name = js.value(name);
    let body = format!("[[{name}, \"any\", {value}]]");
    one("set", vec![Arg::Plain(object(&how)), Arg::Scoped(body)], js)
}

fn markdown(node: &Node) -> Made {
    let mut js = Js::default();
    js.helpers.insert("markdownOf".to_owned());
    let mut value = js.value(node.param("html"));
    let ignore = node.param("options.ignore");
    if ignore.as_str().is_some_and(|t| !t.is_empty()) {
        value = format!("{value}, {}", js.value(ignore));
    }
    let name = named(node, "destinationKey", "data");
    field(node, "all", &name, &format!("markdownOf({value})"), js)
}

fn from_xml(node: &Node) -> Made {
    let mut js = Js::default();
    js.helpers.extend(["fromXml", "get"].map(str::to_owned));
    js.scope.insert("$json".to_owned());
    let name = js.value(&named(node, "dataPropertyName", "data"));
    let body = format!("fromXml(get($json, {name}){})", options(node, &mut js));
    one(
        "set",
        vec![Arg::Plain("{}".to_owned()), Arg::Scoped(body)],
        js,
    )
}

fn to_xml(node: &Node) -> Made {
    let mut js = Js::default();
    js.helpers.insert("toXml".to_owned());
    js.scope.insert("$json".to_owned());
    let name = named(node, "dataPropertyName", "data");
    let value = format!("toXml($json{})", options(node, &mut js));
    field(node, "", &name, &value, js)
}

fn html_table(node: &Node) -> Made {
    let mut js = Js::default();
    js.helpers.insert("htmlTable".to_owned());
    js.scope.insert("arrived".to_owned());
    let of = [
        ("capitalize", "capitalize"),
        ("caption", "caption"),
        ("table", "tableAttributes"),
        ("header", "headerAttributes"),
        ("row", "rowAttributes"),
        ("cell", "cellAttributes"),
    ];
    let mut how: Vec<(&str, String)> = Vec::new();
    for (name, option) in of {
        let given = node.param(&format!("options.{option}"));
        if !given.is_null() {
            how.push((name, js.value(given)));
        }
    }
    if node.is_on("options.customStyling") {
        how.push(("styled", "false".to_owned()));
    }
    let how = if how.is_empty() {
        String::new()
    } else {
        format!(", {}", object(&how))
    };
    let value = format!("htmlTable(arrived.map((i) => i.json){how})");
    let mut made = field(node, "", &Value::String("table".to_owned()), &value, js);
    for code in made.codes_mut() {
        code.option("once", "true");
    }
    made
}

/// The parameters of a date, those that were filled in, under the names files/texts.mjs gives them.
fn asked(node: &Node, js: &mut Js, of: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (name, path) in of {
        let given = node.param(path);
        if !given.is_null() && given.as_str() != Some("") {
            out.push((*name, js.value(given)));
        }
    }
    out
}

fn luxon(js: &mut Js, helper: &str) {
    js.helpers.insert(helper.to_owned());
    js.dates.insert("DateTime".to_owned());
    js.uses_dates = true;
}

fn old_date(node: &Node) -> Made {
    let mut js = Js::default();
    luxon(&mut js, "oldDate");
    let given = asked(
        node,
        &mut js,
        &[
            ("value", "value"),
            ("action", "action"),
            ("operation", "operation"),
            ("duration", "duration"),
            ("unit", "timeUnit"),
            ("format", "toFormat"),
            ("from", "options.fromFormat"),
            ("fromZone", "options.fromTimezone"),
            ("toZone", "options.toTimezone"),
        ],
    );
    let name = named(node, "dataPropertyName", "data");
    let value = format!("oldDate(DateTime, {})", object(&given));
    field(node, "all", &name, &value, js)
}

fn new_date(node: &Node) -> Made {
    let mut js = Js::default();
    luxon(&mut js, "newDate");
    let custom = node.word("format") == "custom";
    let (value, usual): (&str, &str) = match node.word("operation") {
        "" | "getCurrentDate" => ("", "currentDate"),
        "addToDate" | "subtractFromDate" => ("magnitude", "newDate"),
        "formatDate" => ("date", "formattedDate"),
        "roundDate" => ("date", "roundedDate"),
        "getTimeBetweenDates" => ("", "timeDifference"),
        _ => ("date", "datePart"),
    };
    let up = node.word("mode") == "roundUp";
    let unit = match node.word("operation") {
        "roundDate" if up => "to",
        "roundDate" => "toNearest",
        _ => "timeUnit",
    };
    let format = if custom { "customFormat" } else { "format" };
    let mut of = vec![
        ("operation", "operation"),
        ("value", value),
        ("duration", "duration"),
        ("unit", unit),
        ("time", "includeTime"),
        ("format", format),
        ("start", "startDate"),
        ("end", "endDate"),
        ("units", "units"),
        ("iso", "options.isoString"),
        ("part", "part"),
        ("from", "options.fromFormat"),
    ];
    // Formatting says only whether to use the workflow's own zone; the current date names one.
    let named_zone = node.param("options.timezone").is_string();
    of.push((
        if named_zone { "zone" } else { "inZone" },
        "options.timezone",
    ));
    of.retain(|(_, path)| !path.is_empty());
    let mut given = asked(node, &mut js, &of);
    if up {
        given.push(("up", "true".to_owned()));
    }
    let keep = if node.is_on("options.includeInputFields") {
        "all"
    } else {
        ""
    };
    let name = named(node, "outputFieldName", usual);
    let value = format!("newDate(DateTime, {})", object(&given));
    field(node, keep, &name, &value, js)
}
