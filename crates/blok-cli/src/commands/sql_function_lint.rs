//! `blokctl check`: names the `LANGUAGE sql` functions of the migrations that Postgres before 18
//! plans again on every call (BLOK-358). Such a function costs nothing when Postgres can put its
//! body in the place of the call (inline it), and a plan per call when it cannot, which on a route
//! asked often is most of the database's CPU. The rules are those of Postgres' own
//! `inline_function` and `inline_set_returning_function`, as far as the text alone tells them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

/// Names listed for one reason; the rest is a count.
const LISTED: usize = 8;

/// Why Postgres cannot inline a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kept {
    Definer,
    Setting,
    Several,
    Writes,
    VolatileSet,
    StrictSet,
    Reads,
}

impl Kept {
    const fn text(self) -> &'static str {
        match self {
            Self::Definer => "SECURITY DEFINER",
            Self::Setting => "has a SET",
            Self::Several => "more than one statement",
            Self::Writes => "writes",
            Self::VolatileSet => {
                "returns a set and is VOLATILE (one that only reads can be STABLE, and is then inlined in a FROM)"
            }
            Self::StrictSet => "returns a set and is STRICT",
            Self::Reads => "gives one value or row it reads with a FROM or a subquery",
        }
    }
}

/// One function of the migrations, its comments and strings blanked.
struct Function {
    language: String,
    /// What stands around the body: arguments, what it returns, its options.
    options: String,
    body: String,
}

#[allow(clippy::expect_used)]
fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex is valid")
}

static FUNCTION: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?i)\b(?:(create)\s+(?:or\s+replace\s+)?|drop\s+)function\s+(?:if\s+exists\s+)?([\w."]+)"#,
    )
});
static BODY: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\bas\s+(\$\w*\$)"));
static LANGUAGE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\blanguage\s+(\w+)"));
static RETURNS_SET: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\breturns\s+(?:setof|table)\b"));
static SETTING: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\bset\s+[\w.]+\s*(?:=|to\b|from\b)"));
static WRITE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:insert\s+into|delete\s+from|merge\s+into|update\s+(?:only\s+)?[\w.]+\s+(?:as\s+)?(?:\w+\s+)?set)\b",
    )
});
static CALL: LazyLock<Regex> = LazyLock::new(|| regex(r"([A-Za-z_]\w*)\s*\("));

/// The section `blokctl check` prints, empty when no query calls such a function.
pub(crate) fn report(project_dir: &Path) -> (String, Vec<String>) {
    let Ok(files) = crate::commands::migrate::load(project_dir) else {
        return Default::default();
    };
    let mut queries = Vec::new();
    read_queries(&project_dir.join("queries"), &mut queries);
    let found = findings(files.iter().map(|f| f.sql.as_str()), &queries);
    render(&found)
}

fn read_queries(dir: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            read_queries(&path, out);
        } else if path.extension().is_some_and(|e| e == "sql") {
            out.extend(std::fs::read_to_string(&path));
        }
    }
}

/// The heading, and a line for each reason.
fn render(found: &BTreeMap<Kept, Vec<String>>) -> (String, Vec<String>) {
    let total: usize = found.values().map(Vec::len).sum();
    let head = format!(
        "\nSQL functions: {total} that the queries call are planned again on every call by Postgres before 18, which cannot inline them. Where they are called often, write them in LANGUAGE plpgsql, which keeps its plans (docs/guides/database.md).\n"
    );
    let line = |(why, names): (&Kept, &Vec<String>)| {
        let shown = names.iter().take(LISTED).cloned().collect::<Vec<_>>();
        let more = match names.len().saturating_sub(LISTED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        format!("{}: {}{more}", why.text(), shown.join(", "))
    };
    (head, found.iter().map(line).collect())
}

/// The `LANGUAGE sql` functions, as the last migration left them, that a query calls (itself or
/// through another function) and Postgres cannot inline, by the reason.
fn findings<'a>(
    migrations: impl Iterator<Item = &'a str>,
    queries: &[String],
) -> BTreeMap<Kept, Vec<String>> {
    let mut functions: BTreeMap<String, Vec<Function>> = BTreeMap::new();
    for sql in migrations {
        read_functions(&blanked(sql), &mut functions);
    }
    let mut called = BTreeSet::new();
    let mut next: Vec<String> = queries.iter().flat_map(|q| calls(&blanked(q))).collect();
    while let Some(name) = next.pop() {
        let Some(overloads) = functions.get(&name) else {
            continue;
        };
        if called.insert(name) {
            next.extend(overloads.iter().flat_map(|f| calls(&f.body)));
        }
    }
    let mut found: BTreeMap<Kept, Vec<String>> = BTreeMap::new();
    for name in called {
        if let Some(why) = functions[&name].iter().find_map(kept) {
            found.entry(why).or_default().push(name);
        }
    }
    found
}

fn calls(sql: &str) -> Vec<String> {
    CALL.captures_iter(sql)
        .map(|c| c[1].to_ascii_lowercase())
        .collect()
}

/// Reads the functions of one migration over those before it: a later one of the same arguments
/// takes the place of the first, and a dropped one is gone.
/// shortcut: a body in single quotes or in SQL's own `BEGIN ATOMIC` is not read.
fn read_functions(sql: &str, functions: &mut BTreeMap<String, Vec<Function>>) {
    let mut from = 0;
    while let Some(head) = FUNCTION.captures_at(sql, from) {
        let (Some(whole), Some(name)) = (head.get(0), head.get(2)) else {
            return;
        };
        let name = name.as_str().replace('"', "").to_ascii_lowercase();
        let name = name.rsplit('.').next().unwrap_or_default().to_owned();
        from = whole.end();
        if head.get(1).is_none() {
            functions.remove(&name);
            continue;
        }
        // The next statement's body is not this one's.
        let limit = FUNCTION.find_at(sql, from).map_or(sql.len(), |m| m.start());
        let Some(body) = BODY.captures_at(sql, from).and_then(|c| c.get(1)) else {
            return;
        };
        if body.start() > limit {
            continue;
        }
        let Some(length) = sql[body.end()..].find(body.as_str()) else {
            return;
        };
        let end = body.end() + length + body.len();
        let tail = sql[end..].find(';').map_or(sql.len(), |at| end + at);
        let options = format!("{} {}", &sql[from..body.start()], &sql[end..tail]);
        let language = LANGUAGE
            .captures(&options)
            .map_or_else(String::new, |c| c[1].to_ascii_lowercase());
        let function = Function {
            language,
            body: sql[body.end()..body.end() + length].to_owned(),
            options,
        };
        let overloads = functions.entry(name).or_default();
        let args = arguments(&function.options);
        overloads.retain(|old| arguments(&old.options) != args);
        overloads.push(function);
        from = tail;
    }
}

/// The text of the arguments, up to the parenthesis that closes them.
fn arguments(options: &str) -> String {
    let mut depth = 0;
    let end = options.char_indices().find_map(|(at, c)| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        (c == ')' && depth == 0).then_some(at)
    });
    let args = &options[..end.unwrap_or(options.len())];
    let words: Vec<&str> = args.split_whitespace().collect();
    words.join(" ").to_ascii_lowercase()
}

fn kept(function: &Function) -> Option<Kept> {
    if function.language != "sql" {
        return None;
    }
    let options = function.options.to_ascii_lowercase();
    let words: BTreeSet<&str> = options.split_whitespace().collect();
    let body = &function.body;
    let statements = body.split(';').filter(|s| !s.trim().is_empty()).count();
    let set = RETURNS_SET.is_match(&options);
    let reasons = [
        (words.contains("definer"), Kept::Definer),
        (SETTING.is_match(&options), Kept::Setting),
        (statements > 1, Kept::Several),
        (WRITE.is_match(body), Kept::Writes),
        (
            set && !(words.contains("stable") || words.contains("immutable")),
            Kept::VolatileSet,
        ),
        (set && words.contains("strict"), Kept::StrictSet),
        (!set && reads(body), Kept::Reads),
    ];
    reasons.into_iter().find_map(|(is, why)| is.then_some(why))
}

/// Whether a one-statement body has a `FROM` of its own or a subquery (the `FROM` of
/// `extract(.. FROM ..)` is inside parentheses, that of `IS DISTINCT FROM` follows `DISTINCT`).
fn reads(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    let mut depth = 0;
    let top: String = body
        .chars()
        .map(|c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            if depth > 0 || c == ')' { ' ' } else { c }
        })
        .collect();
    let words: Vec<&str> = top.split_whitespace().collect();
    let from = words
        .windows(2)
        .any(|pair| pair[1] == "from" && pair[0] != "distinct");
    let selects = body
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| *word == "select")
        .count();
    from || selects > 1
}

/// The SQL with its comments and single-quoted strings blanked, dollar-quoted bodies kept: what
/// they hold is SQL to read here.
fn blanked(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(at) = rest.find(['-', '/', '\'']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = match rest.get(..2) {
            Some("--") => rest.find('\n'),
            Some("/*") => rest.find("*/").map(|end| end + 2),
            _ if rest.starts_with('\'') => rest[1..].find('\'').map(|end| end + 2),
            _ => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
                continue;
            }
        };
        out.push(' ');
        rest = &rest[end.unwrap_or(rest.len())..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// Each checked on Postgres 16 with `EXPLAIN VERBOSE`: whether the call is still in the plan.
    const FUNCTIONS: &[(&str, Option<Kept>)] = &[
        (
            "(a int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT a + 1 $$",
            None,
        ),
        (
            "(a int) RETURNS int LANGUAGE sql AS $$ SELECT a + 1; $$",
            None,
        ),
        (
            "(a int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT a + 1 $$",
            None,
        ),
        (
            "(a t, b t) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$ SELECT a.v IS DISTINCT FROM b.v $$",
            None,
        ),
        (
            "(a date) RETURNS numeric LANGUAGE sql IMMUTABLE AS $$ SELECT extract(epoch FROM a) $$",
            None,
        ),
        (
            "(a int) RETURNS SETOF t LANGUAGE sql STABLE AS $$ SELECT * FROM t WHERE id = a $$",
            None,
        ),
        (
            "(a int) RETURNS TABLE (v int) AS $f$ SELECT v FROM t WHERE id = a $f$ LANGUAGE sql STABLE",
            None,
        ),
        (
            "(a int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT v FROM t WHERE id = a); END $$",
            None,
        ),
        (
            "(a int) RETURNS int LANGUAGE sql SET work_mem = '4MB' AS $$ SELECT a + 1 $$",
            Some(Kept::Setting),
        ),
        (
            "(a int) RETURNS int LANGUAGE sql SECURITY DEFINER AS $$ SELECT a + 1 $$",
            Some(Kept::Definer),
        ),
        (
            "(a int) RETURNS int LANGUAGE sql AS $$ SELECT 1; SELECT a $$",
            Some(Kept::Several),
        ),
        (
            "(a int) RETURNS SETOF t LANGUAGE sql AS $$ UPDATE t SET v = v WHERE id = a RETURNING * $$",
            Some(Kept::Writes),
        ),
        (
            "(a int) RETURNS SETOF t LANGUAGE sql AS $$ SELECT * FROM t WHERE id = a $$",
            Some(Kept::VolatileSet),
        ),
        (
            "(a int) RETURNS SETOF t LANGUAGE sql STABLE STRICT AS $$ SELECT * FROM t WHERE id = a $$",
            Some(Kept::StrictSet),
        ),
        (
            "(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT v FROM t WHERE id = a $$",
            Some(Kept::Reads),
        ),
        (
            "(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT coalesce((SELECT v FROM t WHERE id = a), 0) $$",
            Some(Kept::Reads),
        ),
    ];

    #[test]
    fn a_function_is_named_when_postgres_cannot_inline_it() {
        for (function, want) in FUNCTIONS {
            let found = findings(
                [format!("CREATE FUNCTION app.F{function};").as_str()].into_iter(),
                &["SELECT f(:a)".to_owned()],
            );
            assert_eq!(found.keys().next().copied(), *want, "{function}");
        }
    }

    #[test]
    fn only_what_the_queries_reach_and_the_last_migration_left_counts() {
        let first = "
            -- CREATE FUNCTION told(a int) RETURNS int LANGUAGE sql AS $$ SELECT v FROM t $$;
            CREATE FUNCTION inner_one(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT v FROM t WHERE id = a $$;
            CREATE FUNCTION outer_one(a int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN inner_one(a); END $$;
            CREATE FUNCTION moved(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT v FROM t WHERE id = a $$;
            CREATE FUNCTION gone(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT v FROM t WHERE id = a $$;
            CREATE FUNCTION unused(a int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT v FROM t WHERE id = a $$;";
        let second = "
            CREATE OR REPLACE FUNCTION moved(a  int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$;
            DROP FUNCTION IF EXISTS gone(int);";
        let queries = [
            "SELECT outer_one(:a), moved(:a), gone(:a), told(:a) -- unused(:a)".to_owned(),
            "SELECT 'unused(1)', count(*) FROM t".to_owned(),
        ];
        let found = findings([first, second].into_iter(), &queries);
        assert_eq!(
            found,
            BTreeMap::from([(Kept::Reads, vec!["inner_one".to_owned()])])
        );
        assert_eq!(render(&BTreeMap::new()).1, Vec::<String>::new());
        let many = BTreeMap::from([(Kept::Writes, (0..10).map(|n| format!("f{n}")).collect())]);
        let names = "writes: f0, f1, f2, f3, f4, f5, f6, f7 and 2 more";
        assert!(render(&many).1[0].ends_with(names));
    }
}
