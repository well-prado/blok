//! The nodes n8n has of its own (Edit Fields, IF, Merge, Code, ..), each as one handler.
use serde_json::Value;

use super::export::Node;
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Code, ITEMS, Made, Shape};

pub(super) type Translated = Result<Made, String>;

/// Translates a node this file knows; `None` for the others.
pub(super) fn translate(node: &Node) -> Option<Translated> {
    let made = match node.kind.as_str() {
        "noOp" => Ok(skip("nothing to do")),
        "executionData" => Ok(skip("left out: BLOK's Studio finds a run by its input")),
        "set" => Ok(set(node)),
        "if" | "filter" => branch(node),
        "switch" => switch(node),
        "merge" => merge(node),
        "splitInBatches" => Ok(batches(node)),
        "splitOut" | "aggregate" | "sort" | "limit" | "removeDuplicates" | "summarize" => {
            list(node, node.kind.as_str())
        }
        "itemLists" => match node.word("operation") {
            "" | "splitOutItems" => list(node, "splitOut"),
            "concatenateItems" => list(node, "aggregate"),
            other => list(node, other),
        },
        "code" | "function" | "functionItem" => Ok(code(node)),
        "wait" => wait(node),
        "stopAndError" => Ok(stop(node)),
        "respondToWebhook" => respond(node),
        "crypto" => crypto(node),
        "html" if matches!(node.word("operation"), "" | "generateHtmlTemplate") => Ok(html(node)),
        "convertToFile" if node.word("operation") != "xlsx" => to_file(node),
        "extractFromFile" => from_file(node)?,
        _ => return None,
    };
    Some(made)
}

fn skip(became: &str) -> Made {
    Made {
        became: became.to_owned(),
        ..Made::default()
    }
}

fn step(code: Code, outputs: &[&str]) -> Made {
    let mut code = code;
    code.outputs = outputs.iter().map(|s| (*s).to_owned()).collect();
    Made {
        outputs: code.outputs.clone(),
        shape: Shape::Step(Box::new(code)),
        ..Made::default()
    }
}

pub(super) fn one(make: &'static str, args: Vec<Arg>, js: Js) -> Made {
    step(Code::new(make, args, js), &["items"])
}

pub(super) fn object(fields: &[(&str, String)]) -> String {
    let parts: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("{}: {v}", key(k)))
        .collect();
    wrap("{ ", &parts, " }")
}

fn entries<'a>(node: &'a Node, path: &str) -> &'a [Value] {
    node.param(path).as_array().map_or(&[], Vec::as_slice)
}

// ------------------------------------------------------------------ Edit Fields

fn set(node: &Node) -> Made {
    let mut js = Js::default();
    let body = if node.word("mode") == "raw" {
        raw_object(node.param("jsonOutput"), &mut js)
    } else {
        let fields: Vec<String> = fields_of(node)
            .into_iter()
            .map(|(name, kind, value)| {
                let parts = [js.value(name), literal(&kind), js.value(value)];
                format!("[{}]", parts.join(", "))
            })
            .collect();
        wrap("[", &fields, "]")
    };
    let how = object(&kept(node));
    one("set", vec![Arg::Plain(how), Arg::Scoped(body)], js)
}

/// A whole object: written as one when it is JSON already.
fn raw_object(value: &Value, js: &mut Js) -> String {
    let fixed = value
        .as_str()
        .filter(|s| !s.starts_with('='))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    js.value(fixed.as_ref().unwrap_or(value))
}

/// The fields it writes, in any version of the node: name, type and value.
fn fields_of(node: &Node) -> Vec<(&Value, String, &Value)> {
    let newest = entries(node, "assignments.assignments");
    if !newest.is_empty() {
        let kind = |f: &Value| f["type"].as_str().unwrap_or("string").to_owned();
        return newest
            .iter()
            .map(|f| (&f["name"], kind(f), &f["value"]))
            .collect();
    }
    let middle = entries(node, "fields.values");
    if !middle.is_empty() {
        let of = |f: &'_ Value| f["type"].as_str().unwrap_or("stringValue").to_owned();
        return middle
            .iter()
            .map(|f| {
                let kind = of(f);
                let name = kind.trim_end_matches("Value").to_owned();
                (&f["name"], name, &f[kind.as_str()])
            })
            .collect();
    }
    ["string", "number", "boolean"]
        .into_iter()
        .flat_map(|kind| {
            let list = entries(node, "values")
                .iter()
                .chain(node.param("values")[kind].as_array().into_iter().flatten());
            list.map(move |f| (&f["name"], kind.to_owned(), &f["value"]))
        })
        .collect()
}

/// Which fields of the item stay.
fn kept(node: &Node) -> Vec<(&'static str, String)> {
    let include = node.word("include");
    let every = if node.version < 3.0 {
        !node.is_on("keepOnlySet")
    } else if node.version < 3.3 {
        include != "none"
    } else {
        node.is_on("includeOtherFields")
    };
    let mut how = Vec::new();
    match (every, include) {
        (false, _) => {}
        (true, "selected") => {
            how.push(("keep", "\"selected\"".to_owned()));
            how.push(("fields", literal(node.word("includeFields"))));
        }
        (true, "except") => {
            how.push(("keep", "\"except\"".to_owned()));
            how.push(("fields", literal(node.word("excludeFields"))));
        }
        (true, _) => how.push(("keep", "\"all\"".to_owned())),
    }
    if node.param("options.dotNotation") == &Value::Bool(false) {
        how.push(("dots", "false".to_owned()));
    }
    how
}

// ------------------------------------------------------------------ IF, Filter, Switch

/// One rule: `{ any, tests }`.
fn rule(conditions: &Value, any: bool, js: &mut Js) -> Result<String, String> {
    let mut tests = Vec::new();
    if let Some(list) = conditions["conditions"].as_array() {
        for c in list {
            let kind = c["operator"]["type"].as_str().unwrap_or("string");
            let name = c["operator"]["operation"].as_str().unwrap_or("equals");
            tests.push(test(&c["leftValue"], kind, name, &c["rightValue"], js));
        }
    } else if let Some(kinds) = conditions.as_object() {
        for (kind, list) in kinds {
            for c in list.as_array().into_iter().flatten() {
                let given = c["operation"].as_str().unwrap_or(match kind.as_str() {
                    "number" => "smaller",
                    "dateTime" => "after",
                    _ => "equal",
                });
                let name = old_test(given).ok_or(format!("the condition \"{given}\""))?;
                tests.push(test(&c["value1"], kind, name, &c["value2"], js));
            }
        }
    }
    let any = any || conditions["combinator"] == "or";
    let tests = format!("tests: {}", wrap("[", &tests, "]"));
    let parts = if any {
        vec!["any: true".to_owned(), tests]
    } else {
        vec![tests]
    };
    Ok(wrap("{ ", &parts, " }"))
}

fn test(left: &Value, kind: &str, name: &str, right: &Value, js: &mut Js) -> String {
    let mut parts = vec![js.value(left), literal(kind), literal(name)];
    let alone = matches!(
        name,
        "exists" | "notExists" | "empty" | "notEmpty" | "true" | "false"
    );
    if !alone && !right.is_null() {
        parts.push(js.value(right));
    }
    format!("[{}]", parts.join(", "))
}

/// The names the first versions of IF, Filter and Switch gave to a condition.
fn old_test(name: &str) -> Option<&'static str> {
    Some(match name {
        "equal" => "equals",
        "notEqual" => "notEquals",
        "contains" => "contains",
        "notContains" => "notContains",
        "startsWith" => "startsWith",
        "notStartsWith" => "notStartsWith",
        "endsWith" => "endsWith",
        "notEndsWith" => "notEndsWith",
        "regex" => "regex",
        "notRegex" => "notRegex",
        "isEmpty" => "empty",
        "isNotEmpty" => "notEmpty",
        "smaller" => "lt",
        "smallerEqual" => "lte",
        "larger" => "gt",
        "largerEqual" => "gte",
        "after" => "after",
        "before" => "before",
        _ => return None,
    })
}

fn ignores_case(node: &Node, conditions: &Value) -> bool {
    conditions["options"]["caseSensitive"] == Value::Bool(false) || node.is_on("options.ignoreCase")
}

fn case_option(ignore: bool) -> Vec<(&'static str, String)> {
    if ignore {
        vec![("ignoreCase", "true".to_owned())]
    } else {
        Vec::new()
    }
}

fn branch(node: &Node) -> Translated {
    let mut js = Js::default();
    let conditions = node.param("conditions");
    let any = node.word("combineOperation") == "any" || node.word("combineConditions") == "OR";
    let body = rule(conditions, any, &mut js)?;
    let how = object(&case_option(ignores_case(node, conditions)));
    let code = Code::new("branch", vec![Arg::Plain(how), Arg::Scoped(body)], js);
    Ok(if node.kind == "if" {
        step(code, &["yes", "no"])
    } else {
        step(code, &["items"])
    })
}

fn switch(node: &Node) -> Translated {
    if node.word("mode") == "expression" {
        let count = ["numberOutputs", "outputsAmount"].map(|p| super::export::place(node.param(p)));
        let count = count.into_iter().find(|n| *n > 0).unwrap_or(4);
        let mut js = Js::default();
        let body = js.value(node.param("output"));
        return Ok(outs("{}".to_owned(), body, js, count));
    }
    let mut js = Js::default();
    let newest = entries(node, "rules.values");
    let (rules, count, mut how) = if newest.is_empty() && node.version < 3.0 {
        old_rules(node, &mut js)?
    } else {
        let mut rules = Vec::new();
        for one in newest {
            rules.push(rule(&one["conditions"], false, &mut js)?);
        }
        let first = newest.first().map_or(&Value::Null, |r| &r["conditions"]);
        let how = case_option(ignores_case(node, first));
        let count = rules.len();
        (rules, count, how)
    };
    if node.is_on("options.allMatchingOutputs") {
        how.push(("every", "true".to_owned()));
    }
    let other = match node.param("options.fallbackOutput") {
        Value::Null => node.param("fallbackOutput"),
        value => value,
    };
    let mut count = count;
    if other == "extra" {
        how.push(("otherwise", count.to_string()));
        count += 1;
    } else if let Some(output) = number(other).filter(|n| *n >= 0) {
        how.push(("otherwise", output.to_string()));
    }
    Ok(outs(object(&how), wrap("[", &rules, "]"), js, count))
}

fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

type Rules = (Vec<String>, usize, Vec<(&'static str, String)>);

/// Switch before version 3: one value, tested by each rule.
fn old_rules(node: &Node, js: &mut Js) -> Result<Rules, String> {
    let kind = match node.word("dataType") {
        "" => "number",
        kind => kind,
    };
    let default = if kind == "number" { "smaller" } else { "equal" };
    let list = entries(node, "rules.rules");
    let (mut rules, mut to) = (Vec::new(), Vec::new());
    for (place, one) in (0_i64..).zip(list) {
        let given = one["operation"].as_str().unwrap_or(default);
        let name = old_test(given).ok_or(format!("the condition \"{given}\""))?;
        let test = test(node.param("value1"), kind, name, &one["value2"], js);
        rules.push(format!("{{ tests: [{test}] }}"));
        let own = if node.version < 2.0 { 0 } else { place };
        to.push(number(&one["output"]).unwrap_or(own).to_string());
    }
    if node.version < 2.0 {
        let to = format!("[{}]", to.join(", "));
        return Ok((rules, 4, vec![("to", to)]));
    }
    let count = rules.len();
    Ok((rules, count, Vec::new()))
}

fn outs(how: String, body: String, js: Js, count: usize) -> Made {
    let names: Vec<String> = (0..count.max(1)).map(|n| format!("out{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let code = Code::new("route", vec![Arg::Plain(how), Arg::Scoped(body)], js);
    step(code, &names)
}

// ------------------------------------------------------------------ Merge

fn merge(node: &Node) -> Translated {
    let how = if node.version < 2.0 {
        old_merge(node)?
    } else {
        new_merge(node)?
    };
    let mut code = Code::new("merge", vec![Arg::Plain(object(&how))], Js::default());
    code.many_inputs = true;
    Ok(step(code, &["items"]))
}

fn quoted(text: &str) -> String {
    literal(text)
}

fn old_merge(node: &Node) -> Result<Vec<(&'static str, String)>, String> {
    let fields = || {
        let pair = [node.word("propertyName1"), node.word("propertyName2")].map(quoted);
        ("fields", format!("[[{}]]", pair.join(", ")))
    };
    Ok(match node.word("mode") {
        "" | "append" => vec![("by", quoted("append"))],
        "mergeByIndex" => {
            let mut how = vec![("by", quoted("position"))];
            if node.word("join") != "inner" {
                how.push(("unpaired", "true".to_owned()));
            }
            how
        }
        "mergeByKey" => vec![
            ("by", quoted("fields")),
            fields(),
            ("keep", quoted("enrichInput1")),
            ("first", "true".to_owned()),
        ],
        "keepKeyMatches" => vec![
            ("by", quoted("fields")),
            fields(),
            ("output", "0".to_owned()),
        ],
        "removeKeyMatches" => vec![
            ("by", quoted("fields")),
            fields(),
            ("keep", quoted("keepNonMatches")),
            ("output", "0".to_owned()),
        ],
        "multiplex" => vec![("by", quoted("every"))],
        "passThrough" => vec![
            ("by", quoted("input")),
            (
                "use",
                usize::from(node.word("output") == "input2").to_string(),
            ),
        ],
        "wait" => vec![("by", quoted("input")), ("empty", "true".to_owned())],
        other => return Err(format!("the way \"{other}\" of merging")),
    })
}

fn new_merge(node: &Node) -> Result<Vec<(&'static str, String)>, String> {
    let by = match (node.word("combineBy"), node.word("combinationMode")) {
        ("combineByPosition", _) | (_, "mergeByPosition") => "position",
        ("combineAll", _) | (_, "multiplex") => "every",
        _ => "fields",
    };
    let by = match node.word("mode") {
        "" | "append" => "append",
        "combine" => by,
        "chooseBranch" => "input",
        other => return Err(format!("the way \"{other}\" of merging")),
    };
    let mut how = vec![("by", quoted(by))];
    if by == "input" {
        let given = node.param("useDataOfInput");
        match node.word("output") {
            "empty" => how.push(("empty", "true".to_owned())),
            output => {
                let named = output.strip_prefix("input").and_then(|n| n.parse().ok());
                let used = number(given).or(named).unwrap_or(1).max(1) - 1;
                how.push(("use", used.to_string()));
            }
        }
        return Ok(how);
    }
    if by == "fields" {
        match_fields(node, &mut how)?;
    }
    clash(node, &mut how);
    Ok(how)
}

fn match_fields(node: &Node, how: &mut Vec<(&'static str, String)>) -> Result<(), String> {
    let one = |f: &Value, name: &str| f[name].as_str().unwrap_or_default().trim().to_owned();
    let mut pairs: Vec<(String, String)> = entries(node, "mergeByFields.values")
        .iter()
        .map(|f| (one(f, "field1"), one(f, "field2")))
        .collect();
    let simple = node.word("fieldsToMatchString");
    if pairs.is_empty() && !simple.is_empty() {
        pairs = simple
            .split(',')
            .map(|f| (f.trim().to_owned(), f.trim().to_owned()))
            .collect();
    }
    if pairs.is_empty()
        || pairs
            .iter()
            .any(|(a, b)| a.starts_with('=') || b.starts_with('='))
    {
        return Err("a merge by fields that does not name them".to_owned());
    }
    let pairs: Vec<String> = pairs
        .iter()
        .map(|(a, b)| format!("[{}, {}]", quoted(a), quoted(b)))
        .collect();
    how.push(("fields", format!("[{}]", pairs.join(", "))));
    let keep = node.word("joinMode");
    if !matches!(keep, "" | "keepMatches") {
        how.push(("keep", quoted(keep)));
    }
    match node.word("outputDataFrom") {
        "input1" => how.push(("output", "0".to_owned())),
        "input2" => how.push(("output", "1".to_owned())),
        _ => {}
    }
    if node.is_on("options.fuzzyCompare") {
        how.push(("loose", "true".to_owned()));
    }
    if node.word("options.multipleMatches") == "first" {
        how.push(("first", "true".to_owned()));
    }
    Ok(())
}

fn clash(node: &Node, how: &mut Vec<(&'static str, String)>) {
    match node.word("options.clashHandling.values.resolveClash") {
        "preferInput1" => how.push(("prefer", "0".to_owned())),
        "preferLast" | "preferInput2" => how.push(("prefer", "1".to_owned())),
        "addSuffix" => how.push(("suffix", "true".to_owned())),
        _ => {}
    }
    if node.word("options.clashHandling.values.mergeMode") == "shallowMerge" {
        how.push(("whole", "true".to_owned()));
    }
    if node.is_on("options.clashHandling.values.overrideEmpty") {
        how.push(("keepFilled", "true".to_owned()));
    }
    if node.is_on("options.includeUnpaired") {
        how.push(("unpaired", "true".to_owned()));
    }
}

// ------------------------------------------------------------------ lists

/// How an expression counts the items that arrive.
const EVERYTHING: &[&str] = &["$input.all().length", "$items().length", "items.length"];

fn batches(node: &Node) -> Made {
    let mut js = Js::default();
    let size = match node.param("batchSize") {
        Value::Null if node.version < 3.0 => "10".to_owned(),
        Value::Null => "1".to_owned(),
        // `{{ $input.all().length }}` and the like: one batch with everything.
        Value::String(s) if EVERYTHING.iter().any(|all| s.contains(all)) => "Infinity".to_owned(),
        Value::String(s) if s.starts_with('=') => js.value(node.param("batchSize")),
        other => number(other).unwrap_or(1).max(1).to_string(),
    };
    let outputs = if node.version < 3.0 {
        ["loop", "done"]
    } else {
        ["done", "loop"]
    };
    let mut made = Made {
        shape: Shape::Loop { size },
        outputs: outputs.map(str::to_owned).to_vec(),
        ..Made::default()
    };
    if !js.steps.is_empty() || !js.scope.is_empty() || !js.pending.is_empty() {
        made.missing
            .push("the size of a batch comes from an expression".to_owned());
    }
    if node.param("options.reset") != &Value::Null
        && node.param("options.reset") != &Value::Bool(false)
    {
        made.missing.push(
            "a loop that starts again with \"reset\": write it as a workflow that queues its next page"
                .to_owned(),
        );
    }
    made
}

fn list(node: &Node, kind: &str) -> Translated {
    let mut js = Js::default();
    let mut v = |path: &str| js.value(node.param(path));
    let (make, body) = match kind {
        "splitOut" => (
            "splitOut",
            object(&[
                ("field", v("fieldToSplitOut")),
                ("as", v("options.destinationFieldName")),
                ("include", v("include")),
                ("others", v("fieldsToInclude")),
            ]),
        ),
        "limit" => {
            let max = match node.param("maxItems") {
                Value::Null => "1".to_owned(),
                _ => v("maxItems"),
            };
            let last = (node.word("keep") == "lastItems").to_string();
            ("limit", object(&[("max", max), ("last", last)]))
        }
        "sort" => return sort(node),
        "removeDuplicates" => {
            let excluded = node.word("compare") == "allFieldsExcept";
            let path = if excluded {
                "fieldsToExclude"
            } else {
                "fieldsToCompare"
            };
            (
                "distinct",
                object(&[("compare", v("compare")), ("fields", v(path))]),
            )
        }
        "summarize" => ("summarize", totals(node, &mut js)),
        "aggregate" => ("aggregate", aggregate(node, &mut js)),
        other => return Err(format!("the operation \"{other}\" on lists")),
    };
    Ok(one(make, vec![Arg::Scoped(body)], js))
}

fn sort(node: &Node) -> Translated {
    if !matches!(node.word("type"), "" | "simple") {
        return Err(format!("sorting by \"{}\"", node.word("type")));
    }
    let mut js = Js::default();
    let fields: Vec<String> = entries(node, "sortFieldsUi.sortField")
        .iter()
        .map(|f| {
            format!(
                "[{}, {}]",
                js.value(&f["fieldName"]),
                f["order"] == "descending"
            )
        })
        .collect();
    let body = wrap("[", &fields, "]");
    Ok(one("sort", vec![Arg::Scoped(body)], js))
}

fn totals(node: &Node, js: &mut Js) -> String {
    let values: Vec<String> = entries(node, "fieldsToSummarize.values")
        .iter()
        .map(|f| {
            let total = f["aggregation"].as_str().unwrap_or("count");
            let mut parts = vec![("field", js.value(&f["field"])), ("total", literal(total))];
            if f["includeEmpty"] == Value::Bool(true) {
                parts.push(("empty", "true".to_owned()));
            }
            let mark = match f["separateBy"].as_str() {
                Some("other") => f["customSeparator"].as_str(),
                other => other,
            };
            if let Some(mark) = mark {
                parts.push(("with", literal(mark)));
            }
            object(&parts)
        })
        .collect();
    let by = js.value(node.param("fieldsToSplitBy"));
    let mut all = vec![("by", by), ("values", wrap("[", &values, "]"))];
    if node.word("options.outputFormat") == "singleItem" {
        all.push(("oneItem", "true".to_owned()));
    }
    object(&all)
}

fn aggregate(node: &Node, js: &mut Js) -> String {
    if node.word("aggregate") == "aggregateAllItemData" {
        let excluded = node.word("include") == "allFieldsExcept";
        let path = if excluded {
            "fieldsToExclude"
        } else {
            "fieldsToInclude"
        };
        return object(&[
            ("whole", "true".to_owned()),
            ("as", js.value(node.param("destinationFieldName"))),
            ("include", js.value(node.param("include"))),
            ("fields", js.value(node.param(path))),
        ]);
    }
    let lists: Vec<String> = entries(node, "fieldsToAggregate.fieldToAggregate")
        .iter()
        .map(|f| {
            let mut parts = vec![("field", js.value(&f["fieldToAggregate"]))];
            if f["renameField"] == Value::Bool(true) {
                parts.push(("as", js.value(&f["outputFieldName"])));
            }
            object(&parts)
        })
        .collect();
    let on = |path: &str| node.is_on(path).to_string();
    object(&[
        ("lists", wrap("[", &lists, "]")),
        ("flat", on("options.mergeLists")),
        ("keepMissing", on("options.keepMissing")),
    ])
}

// ------------------------------------------------------------------ Code, Wait, Stop

fn code(node: &Node) -> Made {
    let python = node.word("language").starts_with("python");
    if python {
        return super::python::translate(node);
    }
    let mut js = Js::default();
    let old = node.kind != "code";
    let source = node.word(if old { "functionCode" } else { "jsCode" });
    let each = node.kind == "functionItem" || node.word("mode") == "runOnceForEachItem";
    let mut body = js.body(source);
    if node.kind == "functionItem" {
        js.scope.remove("item");
        js.scope.insert("$json".to_owned());
        body = format!("const item = $json;\n{body}");
    }
    let mut code = Code::new(
        "code",
        vec![Arg::Plain(each.to_string()), Arg::Block(body)],
        js,
    );
    code.option("failure", "\"code_failed\"");
    code.errors.push("code_failed");
    let mut made = step(code, &["items"]);
    made.review
        .push("a person's own code: read it once".to_owned());
    made
}

const SHORT_WAIT_MS: f64 = 65_000.0;

fn wait(node: &Node) -> Translated {
    let resume = node.word("resume");
    let mut js = Js::default();
    if resume == "specificTime" {
        let body = js.value(node.param("dateTime"));
        return Ok(long_wait(body, js));
    }
    let (amount, unit) = if node.version < 1.1 {
        (1.0, "hours")
    } else {
        (5.0, "seconds")
    };
    let unit = match node.word("unit") {
        "" => unit,
        unit => unit,
    };
    let ms = match unit {
        "seconds" => 1_000.0,
        "minutes" => 60_000.0,
        "hours" => 3_600_000.0,
        "days" => 86_400_000.0,
        other => return Err(format!("a wait in \"{other}\"")),
    };
    let given = node.param("amount");
    let fixed = match given {
        Value::Null => Some(amount),
        Value::String(s) if s.starts_with('=') => None,
        Value::String(s) => s.trim().parse().ok(),
        other => other.as_f64(),
    };
    match fixed {
        Some(n) if n * ms <= SHORT_WAIT_MS => {
            Ok(one("pause", vec![Arg::Plain((n * ms).to_string())], js))
        }
        Some(n) => Ok(long_wait(format!("now + {}", n * ms), js)),
        None => {
            let amount = js.value(given);
            Ok(long_wait(format!("now + Number({amount}) * {ms}"), js))
        }
    }
}

/// A wait the run sleeps through: the workflow waits until the time this step gives.
fn long_wait(body: String, js: Js) -> Made {
    let mut code = Code::new("until", vec![Arg::Scoped(body)], js);
    code.others.push(("until", "string"));
    let mut made = step(code, &["items"]);
    if let Shape::Step(code) = std::mem::take(&mut made.shape) {
        made.shape = Shape::Wait(code);
    }
    made
}

fn stop(node: &Node) -> Made {
    let mut js = Js::default();
    let path = if node.word("errorType") == "errorObject" {
        "errorObject"
    } else {
        "errorMessage"
    };
    let body = js.value(node.param(path));
    let mut code = Code::new("stop", vec![Arg::Scoped(body)], js);
    code.errors.push("stopped");
    step(code, &["items"])
}

// ------------------------------------------------------------------ answers and files

fn respond(node: &Node) -> Translated {
    let mut js = Js::default();
    let status = match node.param("options.responseCode") {
        Value::Null => None,
        value => Some(js.value(value)),
    };
    let mut headers: Vec<String> = entries(node, "options.responseHeaders.entries")
        .iter()
        .filter_map(|h| {
            Some(format!(
                "{}: {}",
                key(h["name"].as_str()?),
                js.value(&h["value"])
            ))
        })
        .collect();
    let body = js.value(node.param("responseBody"));
    let mut normal = "200";
    let answer = match node.word("respondWith") {
        "" | "firstIncomingItem" => {
            js.scope.insert("items".to_owned());
            ("body", "items[0]?.json ?? {}".to_owned())
        }
        "allIncomingItems" => {
            js.scope.insert("items".to_owned());
            ("body", "items.map((i) => i.json)".to_owned())
        }
        "json" => {
            js.helpers.insert("json".to_owned());
            ("body", format!("json({body}, \"The answer\")"))
        }
        "text" => {
            js.helpers.insert("written".to_owned());
            ("rawText", format!("written({body})"))
        }
        "noData" => ("rawText", "\"\"".to_owned()),
        "redirect" => {
            normal = "307";
            headers.push(format!("location: {}", js.value(node.param("redirectURL"))));
            ("rawText", "\"\"".to_owned())
        }
        "binary" => ("rawBase64", file_answer(node, &mut js, &mut headers)),
        other => return Err(format!("an answer of the kind \"{other}\"")),
    };
    let status = status.unwrap_or_else(|| normal.to_owned());
    let body = object(&[
        ("status", status),
        ("headers", wrap("{ ", &headers, " }")),
        answer,
    ]);
    let mut code = Code::new("respond", vec![Arg::Scoped(body)], js);
    code.others.push(("answer", "array"));
    Ok(step(code, &["items"]))
}

/// The file a route answers with, whose type is a header unless the node sets one.
fn file_answer(node: &Node, js: &mut Js, headers: &mut Vec<String>) -> String {
    js.scope.insert("items".to_owned());
    js.helpers.insert("file".to_owned());
    let name = match (node.word("responseDataSource"), node.word("inputFieldName")) {
        ("set", "") => "\"data\"".to_owned(),
        ("set", name) => js.value(&Value::String(name.to_owned())),
        _ => "Object.keys(items[0]?.binary ?? {})[0] ?? \"data\"".to_owned(),
    };
    let file = format!("file(items[0]?.binary, {name})");
    let own_type = entries(node, "options.responseHeaders.entries")
        .iter()
        .any(|h| {
            let name = h["name"].as_str();
            name.is_some_and(|n| n.eq_ignore_ascii_case("content-type"))
        });
    if !own_type {
        headers.insert(0, format!("\"content-type\": {file}.mimeType"));
    }
    format!("{file}.data")
}

fn extend(body: String, js: Js) -> Made {
    one("extend", vec![Arg::Scoped(body)], js)
}

fn html(node: &Node) -> Made {
    let mut js = Js::default();
    // The page is a template even when its text is not marked as an expression.
    let page = match node.word("html") {
        text if text.starts_with('=') => js.value(node.param("html")),
        text => js.value(&Value::String(format!("={text}"))),
    };
    // Its item is the page alone, without the fields that arrived.
    let body = format!("[[\"html\", \"string\", {page}]]");
    one(
        "set",
        vec![Arg::Plain("{}".to_owned()), Arg::Scoped(body)],
        js,
    )
}

fn crypto(node: &Node) -> Translated {
    let mut js = Js::default();
    let name = match node.word("dataPropertyName") {
        "" => "data",
        name => name,
    };
    let or = |path: &str, otherwise: &str| match node.word(path) {
        "" => literal(otherwise),
        word => literal(word),
    };
    let how = format!("{}, {}", or("type", "MD5"), or("encoding", "hex"));
    let secret = node.word("secret").to_owned();
    let value = match node.word("action") {
        "" | "hash" => {
            js.helpers.insert("digest".to_owned());
            let given = digested(node, &mut js);
            format!("digest({given}, {how})")
        }
        // A secret that comes with the item: the customer's, read from a table.
        "hmac" if secret.starts_with('=') && node.version < 2.0 => {
            js.helpers.insert("signed".to_owned());
            let given = digested(node, &mut js);
            let secret = js.value(node.param("secret"));
            format!("signed({given}, {secret}, {how})")
        }
        "generate" if matches!(node.word("encodingType"), "" | "uuid") => {
            "crypto.randomUUID()".to_owned()
        }
        "hmac" => {
            return Err(
                "it signs with a secret: use the built-in crypto/hmac@1, with the secret in a connection"
                    .to_owned(),
            );
        }
        other => return Err(format!("the action \"{other}\"")),
    };
    Ok(extend(
        format!("{{ json: {{ {}: {value} }} }}", key(name)),
        js,
    ))
}

/// What a hash is made of: a text, or the file the item carries.
fn digested(node: &Node, js: &mut Js) -> String {
    if node.is_on("binaryData") {
        js.helpers.insert("file".to_owned());
        js.scope.insert("$binary".to_owned());
        let name = match node.word("binaryPropertyName") {
            "" => "data",
            name => name,
        };
        return format!(
            "Buffer.from(file($binary, {}).data, \"base64\")",
            literal(name)
        );
    }
    js.helpers.insert("written".to_owned());
    let given = js.value(node.param("value"));
    format!("written({given})")
}

pub(super) fn to_file(node: &Node) -> Translated {
    let kind = match node.word("operation") {
        "" | "csv" | "toFile" => "csv",
        "toJson" => "json",
        "toText" => "text",
        "toBinary" => "binary",
        other => return Err(format!("a file of the kind \"{other}\"")),
    };
    let mut js = Js::default();
    let of = |path: &str| literal(node.word(path));
    let mut how = vec![("kind", literal(kind))];
    if kind == "json" && node.word("mode") == "each" {
        how.push(("each", "true".to_owned()));
    }
    if matches!(kind, "text" | "binary") {
        how.push(("field", of("sourceProperty")));
    }
    let name = match node.word("binaryPropertyName") {
        "" => "data",
        name => name,
    };
    how.push(("as", literal(name)));
    if node.kind == "spreadsheetFile" {
        how.push(("name", literal("spreadsheet")));
    }
    let mut given = vec![("name", js.value(node.param("options.fileName")))];
    if kind == "binary" {
        given.push(("type", js.value(node.param("options.mimeType"))));
    }
    let args = vec![Arg::Plain(object(&how)), Arg::Scoped(object(&given))];
    Ok(one("toFile", args, js))
}

/// The kinds of file a handler reads by itself; the others are ready Nodes.
fn from_file(node: &Node) -> Option<Translated> {
    let read = match node.word("operation") {
        "text" | "xml" => "fileText($binary, NAME)",
        "fromJson" => "json(fileText($binary, NAME), \"The file\")",
        "binaryToPropery" | "binaryToProperty" => "file($binary, NAME).data",
        _ => return None,
    };
    let or = |path: &str| match node.word(path) {
        "" => "data".to_owned(),
        name => name.to_owned(),
    };
    let source = read.replace("NAME", &literal(&or("binaryPropertyName")));
    let mut js = Js::default();
    js.ours(&source, ITEMS);
    let body = format!("{{ json: {{ {}: {source} }} }}", key(&or("destinationKey")));
    let mut made = extend(body, js);
    // The file's content alone, unless the node keeps what arrived.
    let keeps = match node.word("options.keepSource") {
        "" => "none",
        keeps => keeps,
    };
    for code in made.codes_mut() {
        code.option("keeps", literal(keeps));
    }
    Some(Ok(made))
}
