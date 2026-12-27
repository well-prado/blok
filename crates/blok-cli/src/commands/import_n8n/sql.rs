//! Postgres and MySQL steps. A Postgres statement becomes a named query of the app, run by
//! `db/query@1` or `db/write@1` on the connection of that database; a MySQL one goes to the
//! catalog's `mysql/query@1` and `mysql/execute@1`. What the original wrote into the text of a
//! statement is a parameter here.
use std::fmt::Write as _;

use serde_json::Value;

use super::export::Node;
use super::js::{Js, Part, literal, split, wrap};
use super::made::{Arg, Call, Code, Made};
use super::service::service;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Postgres,
    MySql,
    SqlServer,
}

/// A statement with its parameters: name and JavaScript.
#[derive(Debug)]
struct Statement {
    kind: Kind,
    text: String,
    values: Vec<(String, String)>,
    /// How many `$1`, `$2` of the original it takes from the list beside the text.
    listed: usize,
}

const AT_RUN_TIME: &str =
    "part of the SQL itself is written when the step runs: write it in a query of its own";

pub(super) fn translate(node: &Node) -> Option<Result<Made, String>> {
    let kind = match node.kind.as_str() {
        "postgres" => Kind::Postgres,
        "mySql" => Kind::MySql,
        "microsoftSql" => Kind::SqlServer,
        _ => return None,
    };
    Some(made(node, kind))
}

fn made(node: &Node, kind: Kind) -> Result<Made, String> {
    let mut js = Js::default();
    let mut out = Statement {
        kind,
        text: String::new(),
        values: Vec::new(),
        listed: 0,
    };
    let mut review = Vec::new();
    let does = match node.word("operation") {
        "" => "insert",
        other => other,
    };
    match does {
        "executeQuery" => {
            out.whole(node.word("query").trim_start_matches('='), &mut js)?;
        }
        "select" => out.select(node, &mut js)?,
        "insert" => {
            out.insert(node, &mut js, &mut review)?;
        }
        "upsert" => out.upsert(node, &mut js, &mut review)?,
        "update" => out.update(node, &mut js, &mut review)?,
        "deleteTable" | "delete" => out.delete(node, &mut js)?,
        other => return Err(format!("the operation \"{other}\" of {}", node.kind)),
    }
    out.together()?;
    if node.word("options.queryBatching") == "transaction" {
        review.push("each statement commits on its own, not all of them together".to_owned());
    }
    Ok(Made {
        review,
        ..out.made(node, does, js)
    })
}

impl Statement {
    /// Adds a parameter and gives how the text names it.
    fn give(&mut self, name: &str, value: String) -> String {
        if self.kind == Kind::MySql {
            self.values.push((String::new(), value));
            return "?".to_owned();
        }
        let plain = name
            .chars()
            .enumerate()
            .all(|(at, c)| c == '_' || c.is_ascii_alphabetic() || (at > 0 && c.is_ascii_digit()));
        let taken = |n: &str| self.values.iter().any(|(known, _)| known == n);
        let name = if plain && !name.is_empty() && !taken(name) {
            name.to_owned()
        } else {
            let mut at = self.values.len() + 1;
            while taken(&format!("p{at}")) {
                at += 1;
            }
            format!("p{at}")
        };
        self.values.push((name.clone(), value));
        self.named(&name)
    }

    fn named(&self, name: &str) -> String {
        let sign = if self.kind == Kind::SqlServer {
            '@'
        } else {
            ':'
        };
        format!("{sign}{name}")
    }

    /// `$1`: the same one every time it is read.
    fn listed(&mut self, at: usize) -> String {
        self.listed = self.listed.max(at);
        let name = format!("a{at}");
        if self.kind != Kind::MySql && self.values.iter().any(|(n, _)| *n == name) {
            return self.named(&name);
        }
        self.give(&name, format!("list[{}]", at.saturating_sub(1)))
    }

    fn quoted(&self, name: &str) -> String {
        match self.kind {
            Kind::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
            Kind::MySql => format!("`{}`", name.replace('`', "``")),
            Kind::SqlServer => format!("[{}]", name.replace(']', "]]")),
        }
    }

    /// The table a node picked, in its schema.
    fn table(&self, node: &Node) -> Result<String, String> {
        let table = fixed(node.param("table"))?;
        if table.is_empty() {
            return Err("no table was chosen".to_owned());
        }
        let schema = fixed(node.param("schema"))?;
        if self.kind == Kind::SqlServer {
            // `dbo.orders`, as the node takes it.
            let parts: Vec<String> = table.split('.').map(|part| self.quoted(part)).collect();
            return Ok(parts.join("."));
        }
        if self.kind == Kind::MySql || matches!(schema.as_str(), "" | "public") {
            return Ok(self.quoted(&table));
        }
        Ok(format!("{}.{}", self.quoted(&schema), self.quoted(&table)))
    }

    // -------------------------------------------------------- a whole statement

    /// The author's own SQL: what an expression writes into it is a parameter.
    fn whole(&mut self, source: &str, js: &mut Js) -> Result<(), String> {
        let mut reader = Reader::default();
        for part in split(source) {
            match part {
                Part::Text(text) => reader.text(self, &text)?,
                Part::Code(code) => {
                    let value = js.value(&Value::String(format!("={{{{{code}}}}}")));
                    reader.value(self, value)?;
                }
            }
        }
        self.text = reader
            .out
            .trim()
            .trim_end_matches(';')
            .trim_end()
            .to_owned();
        if self.text.is_empty() {
            return Err("the statement is empty".to_owned());
        }
        Ok(())
    }

    /// Several statements in one text: a database takes them as one block when none gives rows.
    fn together(&mut self) -> Result<(), String> {
        let statements = statements(&self.text);
        // SQL Server takes a batch of them as it is.
        if statements.len() < 2 || self.kind == Kind::SqlServer {
            return Ok(());
        }
        if self.kind == Kind::MySql || !self.values.is_empty() || statements.iter().any(|s| rows(s))
        {
            return Err("several statements in one step: write a query for each".to_owned());
        }
        self.text = format!("DO $all$ BEGIN\n{};\nEND $all$", self.text);
        Ok(())
    }

    // -------------------------------------------------------- the ready-made operations

    fn select(&mut self, node: &Node, js: &mut Js) -> Result<(), String> {
        let columns = self.columns(node, "*");
        let mut text = format!("SELECT {columns}\nFROM {}", self.table(node)?);
        text.push_str(&self.conditions(node, js)?);
        let sort = node.param("sort.values").as_array().into_iter().flatten();
        let by: Vec<String> = sort
            .map(|one| {
                let down = one["direction"] == "DESC";
                let name = self.quoted(one["column"].as_str().unwrap_or(""));
                format!("{name}{}", if down { " DESC" } else { "" })
            })
            .collect();
        if !by.is_empty() {
            let _ = write!(text, "\nORDER BY {}", by.join(", "));
        }
        if !node.is_on("returnAll") {
            let limit = match node.param("limit") {
                Value::Null => "50".to_owned(),
                Value::Number(n) => n.to_string(),
                other => {
                    let value = js.value(other);
                    self.give("limit", value)
                }
            };
            let _ = write!(text, "\nLIMIT {limit}");
        }
        self.text = text;
        Ok(())
    }

    /// Gives the columns it writes.
    fn insert(
        &mut self,
        node: &Node,
        js: &mut Js,
        review: &mut Vec<String>,
    ) -> Result<Vec<String>, String> {
        let fields = fields(node, js, review)?;
        let written: Vec<String> = fields.iter().map(|(name, _)| name.clone()).collect();
        let names: Vec<String> = fields.iter().map(|(n, _)| self.quoted(n)).collect();
        let values: Vec<String> = fields.into_iter().map(|(n, v)| self.give(&n, v)).collect();
        let skip = node.is_on("options.skipOnConflict");
        let verb = if skip && self.kind == Kind::MySql {
            "INSERT IGNORE INTO"
        } else {
            "INSERT INTO"
        };
        self.text = format!(
            "{verb} {} ({})\nVALUES ({})",
            self.table(node)?,
            names.join(", "),
            values.join(", ")
        );
        if skip && self.kind == Kind::Postgres {
            self.text.push_str("\nON CONFLICT DO NOTHING");
        }
        self.returning(node);
        Ok(written)
    }

    fn upsert(&mut self, node: &Node, js: &mut Js, review: &mut Vec<String>) -> Result<(), String> {
        let keys = keys(node)?;
        let written = self.insert(node, js, review)?;
        let others = written.iter().filter(|name| !keys.contains(name));
        let others: Vec<String> = others.map(|name| self.quoted(name)).collect();
        let set = |from: &dyn Fn(&str) -> String| -> String {
            let all = others.iter().map(|name| format!("{name} = {}", from(name)));
            all.collect::<Vec<_>>().join(", ")
        };
        if self.kind == Kind::MySql {
            let set = set(&|name| format!("VALUES({name})"));
            let _ = write!(self.text, "\nON DUPLICATE KEY UPDATE {set}");
            return Ok(());
        }
        let keys: Vec<String> = keys.iter().map(|k| self.quoted(k)).collect();
        let set = set(&|name| format!("EXCLUDED.{name}"));
        let on = format!("\nON CONFLICT ({}) DO ", keys.join(", "));
        let then = if others.is_empty() {
            "NOTHING".to_owned()
        } else {
            format!("UPDATE SET {set}")
        };
        let end = self.text.rfind("\nRETURNING").unwrap_or(self.text.len());
        self.text.insert_str(end, &format!("{on}{then}"));
        Ok(())
    }

    fn update(&mut self, node: &Node, js: &mut Js, review: &mut Vec<String>) -> Result<(), String> {
        let keys = keys(node)?;
        let (by, set): (Vec<_>, Vec<_>) = fields(node, js, review)?
            .into_iter()
            .partition(|(name, _)| keys.contains(name));
        if by.is_empty() || set.is_empty() {
            return Err("an update with no column to match or none to write".to_owned());
        }
        let mut pair = |(name, value): (String, String)| {
            let given = self.give(&name, value);
            format!("{} = {given}", self.quoted(&name))
        };
        let set: Vec<String> = set.into_iter().map(&mut pair).collect();
        let by: Vec<String> = by.into_iter().map(&mut pair).collect();
        self.text = format!(
            "UPDATE {}\nSET {}\nWHERE {}",
            self.table(node)?,
            set.join(", "),
            by.join(" AND ")
        );
        self.returning(node);
        Ok(())
    }

    fn delete(&mut self, node: &Node, js: &mut Js) -> Result<(), String> {
        let table = self.table(node)?;
        if self.kind == Kind::SqlServer {
            let key = match node.word("deleteKey") {
                "" => "id",
                key => key,
            };
            let code = format!("$json[{}]", literal(key));
            js.ours(&code, &[]);
            let given = self.give(key, code);
            self.text = format!("DELETE FROM {table}\nWHERE {} = {given}", self.quoted(key));
            return Ok(());
        }
        let cascade = if node.is_on("options.cascade") {
            " CASCADE"
        } else {
            ""
        };
        self.text = match node.word("deleteCommand") {
            "delete" => format!("DELETE FROM {table}{}", self.conditions(node, js)?),
            "drop" => format!("DROP TABLE IF EXISTS {table}{cascade}"),
            _ if node.is_on("restartSequences") => {
                format!("TRUNCATE TABLE {table} RESTART IDENTITY{cascade}")
            }
            _ => format!("TRUNCATE TABLE {table}{cascade}"),
        };
        Ok(())
    }

    fn columns(&self, node: &Node, all: &str) -> String {
        let names = node.param("options.outputColumns").as_array();
        let names: Vec<&str> = names
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if names.is_empty() || names.contains(&"*") {
            return all.to_owned();
        }
        let names: Vec<String> = names.into_iter().map(|n| self.quoted(n)).collect();
        names.join(", ")
    }

    fn returning(&mut self, node: &Node) {
        if self.kind == Kind::Postgres {
            let columns = self.columns(node, "*");
            let _ = write!(self.text, "\nRETURNING {columns}");
        }
    }

    fn conditions(&mut self, node: &Node, js: &mut Js) -> Result<String, String> {
        let mut all = Vec::new();
        for one in node.param("where.values").as_array().into_iter().flatten() {
            let column = one["column"].as_str().unwrap_or("");
            let name = self.quoted(column);
            let sign = match one["condition"].as_str().unwrap_or("equal") {
                "equal" => "=",
                known @ ("!=" | "LIKE" | ">" | "<" | ">=" | "<=") => known,
                known @ ("IS NULL" | "IS NOT NULL") => {
                    all.push(format!("{name} {known}"));
                    continue;
                }
                other => return Err(format!("the condition \"{other}\"")),
            };
            let value = js.value(&one["value"]);
            all.push(format!("{name} {sign} {}", self.give(column, value)));
        }
        let with = if node.word("combineConditions") == "OR" {
            " OR "
        } else {
            " AND "
        };
        Ok(if all.is_empty() {
            String::new()
        } else {
            format!("\nWHERE {}", all.join(with))
        })
    }

    // -------------------------------------------------------- the steps

    /// The call of the catalog's Node for MySQL or SQL Server, which names its parameters.
    fn catalog(&self, call: &mut Call, reads: bool) -> String {
        let named = self.kind == Kind::SqlServer;
        let family = if named { "sqlserver" } else { "mysql" };
        call.node = format!("{family}/{}@1", if reads { "query" } else { "execute" });
        call.connect = vec![(family.to_owned(), family.to_owned())];
        call.fields = vec!["sql".to_owned(), "params".to_owned()];
        let of = |(name, value): &(String, String)| {
            if named {
                format!("{name}: {value}")
            } else {
                value.clone()
            }
        };
        let values: Vec<String> = self.values.iter().map(of).collect();
        let (open, close) = if named { ("{ ", " }") } else { ("[", "]") };
        format!(
            "{{ sql: {}, params: {} }}",
            literal(&self.text),
            wrap(open, &values, close)
        )
    }

    fn made(self, node: &Node, does: &str, mut js: Js) -> Made {
        let gives_rows =
            rows(&self.text) || self.kind == Kind::SqlServer && batch_gives_rows(&self.text);
        let list = (self.listed > 0).then(|| {
            js.helpers.insert("sqlValues".to_owned());
            let given = js.value(node.param("options.queryReplacement"));
            format!("  const list = sqlValues({given});\n")
        });
        let reads = rows(&self.text) && only_reads(&self.text);
        let mut call = Call {
            retries: node.retries,
            ..Call::default()
        };
        let mut query = None;
        let given = if self.kind == Kind::Postgres {
            let node = if reads { "db/query@1" } else { "db/write@1" };
            node.clone_into(&mut call.node);
            call.connect = vec![("db".to_owned(), "postgres".to_owned())];
            call.fields = self
                .values
                .iter()
                .map(|(n, _)| format!("params.{n}"))
                .collect();
            query = Some(self.text);
            let of = |(name, value): &(String, String)| format!("{name}: {value}");
            wrap("{ ", &self.values.iter().map(of).collect::<Vec<_>>(), " }")
        } else {
            self.catalog(&mut call, reads)
        };
        let body = format!("{}  return {{ call: {given} }};", list.unwrap_or_default());
        let mut prepare = Code::new("prepare", vec![Arg::Block(body)], js);
        prepare.option("exact", "true");
        let read = match (does, self.kind) {
            ("update", Kind::Postgres) => {
                "(out) => {\n  if (!out.rows.length) throw new Error(\"The row to update does not exist.\");\n  return sqlRows(out);\n}"
            }
            _ => "sqlRows",
        };
        let mut after = Js::default();
        after.helpers.insert("sqlRows".to_owned());
        let mut results = Code::new("results", vec![Arg::Plain(read.to_owned())], after);
        if does == "update" {
            results.errors.push("call_failed");
        }
        if !gives_rows || does != "select" && does != "executeQuery" {
            results.option("otherwise", "{ success: true }");
        }
        Made {
            became: call.node.clone(),
            query,
            ..service(prepare, call, results)
        }
    }
}

// ------------------------------------------------------------------ reading SQL

/// Where in a statement its reader is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum Place {
    #[default]
    Free,
    /// Inside `'..'`: the pieces of it so far.
    Text(Vec<Piece>),
    /// Inside a quoted name, with the character that ends it.
    Name(char),
    Line,
    Comment,
    /// Inside `$tag$ .. $tag$`.
    Block(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Value(String),
}

#[derive(Debug, Default)]
struct Reader {
    out: String,
    place: Place,
    /// A value has just been written: a letter after it would make both one name.
    after_value: bool,
}

/// The words a value may follow without a sign between them.
const BEFORE_VALUES: &[&str] = &[
    "LIMIT", "OFFSET", "THEN", "ELSE", "BETWEEN", "LIKE", "ILIKE", "SELECT", "RETURN",
];

impl Reader {
    fn text(&mut self, to: &mut Statement, text: &str) -> Result<(), String> {
        let is_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '`');
        if std::mem::take(&mut self.after_value)
            && self.place == Place::Free
            && text.starts_with(is_name)
        {
            return Err(AT_RUN_TIME.to_owned());
        }
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            let used = self.one(to, c, rest)?;
            rest = &rest[used..];
        }
        Ok(())
    }

    /// Reads one character, or the few that go together, and says how many bytes that was.
    fn one(&mut self, to: &mut Statement, c: char, rest: &str) -> Result<usize, String> {
        let wide = c.len_utf8();
        match &mut self.place {
            Place::Free => return self.free(to, c, rest),
            Place::Text(pieces) => {
                if rest.starts_with("''") {
                    say(pieces, "''");
                    return Ok(2);
                }
                if c == '\'' {
                    let pieces = std::mem::take(pieces);
                    self.place = Place::Free;
                    self.out.push_str(&joined(&pieces, to.kind));
                } else {
                    say(pieces, &rest[..wide]);
                }
                return Ok(wide);
            }
            Place::Block(tag) => {
                if rest.starts_with(tag.as_str()) {
                    let tag = std::mem::take(tag);
                    self.out.push_str(&tag);
                    self.place = Place::Free;
                    return Ok(tag.len());
                }
            }
            Place::Name(end) if c == *end => self.place = Place::Free,
            Place::Line if c == '\n' => self.place = Place::Free,
            Place::Comment if rest.starts_with("*/") => {
                self.out.push_str("*/");
                self.place = Place::Free;
                return Ok(2);
            }
            Place::Name(_) | Place::Line | Place::Comment => {}
        }
        self.out.push(c);
        Ok(wide)
    }

    fn free(&mut self, to: &mut Statement, c: char, rest: &str) -> Result<usize, String> {
        match c {
            '\'' => {
                self.place = Place::Text(Vec::new());
                return Ok(1);
            }
            '"' | '`' => self.place = Place::Name(c),
            '-' if rest.starts_with("--") => self.place = Place::Line,
            '/' if rest.starts_with("/*") => self.place = Place::Comment,
            '$' => {
                let digits = rest[1..].chars().take_while(char::is_ascii_digit).count();
                if let Ok(at) = rest[1..=digits].parse::<usize>() {
                    let after = &rest[1 + digits..];
                    if after.starts_with(':') && !after.starts_with("::") {
                        return Err(AT_RUN_TIME.to_owned());
                    }
                    let name = to.listed(at);
                    self.out.push_str(&name);
                    return Ok(1 + digits);
                }
                let tag = rest[1..].find('$').map(|end| &rest[..end + 2]);
                let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
                if let Some(tag) = tag.filter(|t| t.trim_matches('$').chars().all(word)) {
                    self.out.push_str(tag);
                    self.place = Place::Block(tag.to_owned());
                    return Ok(tag.len());
                }
            }
            _ => {}
        }
        self.out.push(c);
        Ok(c.len_utf8())
    }

    fn value(&mut self, to: &mut Statement, value: String) -> Result<(), String> {
        match &mut self.place {
            Place::Line | Place::Comment => return Ok(()),
            Place::Name(_) | Place::Block(_) => return Err(AT_RUN_TIME.to_owned()),
            Place::Text(pieces) => {
                let name = to.give("", value);
                pieces.push(Piece::Value(name));
                return Ok(());
            }
            Place::Free => {}
        }
        let before = self.out.trim_end().to_ascii_uppercase();
        let word = before
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        let signed = before.ends_with(['=', '<', '>', '(', ',', '+', '-', '*', '/', '|', '%']);
        let in_list = before.trim_end_matches('(').trim_end().ends_with(" IN");
        if (!signed || in_list) && !BEFORE_VALUES.contains(&word) {
            return Err(AT_RUN_TIME.to_owned());
        }
        let name = to.give("", value);
        self.out.push_str(&name);
        self.after_value = true;
        Ok(())
    }
}

fn say(pieces: &mut Vec<Piece>, text: &str) {
    if let Some(Piece::Text(last)) = pieces.last_mut() {
        last.push_str(text);
    } else {
        pieces.push(Piece::Text(text.to_owned()));
    }
}

/// A text of the original, with the values it had inside.
fn joined(pieces: &[Piece], kind: Kind) -> String {
    match pieces {
        [] => return "''".to_owned(),
        [Piece::Text(only)] => return format!("'{only}'"),
        [Piece::Value(only)] => return only.clone(),
        _ => {}
    }
    let all: Vec<String> = pieces
        .iter()
        .map(|piece| match (piece, kind) {
            (Piece::Text(text), _) => format!("'{text}'"),
            (Piece::Value(name), Kind::Postgres) => format!("CAST({name} AS text)"),
            (Piece::Value(name), Kind::MySql | Kind::SqlServer) => name.clone(),
        })
        .collect();
    if kind != Kind::Postgres {
        return format!("CONCAT({})", all.join(", "));
    }
    format!("({})", all.join(" || "))
}

/// The words of a statement, without its texts, quoted names and comments; `;` and `(` stay.
fn bare(text: &str) -> String {
    let mut reader = Reader::default();
    let mut to = Statement {
        kind: Kind::Postgres,
        text: String::new(),
        values: Vec::new(),
        listed: 0,
    };
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let was_free = reader.place == Place::Free;
        let Ok(used) = reader.one(&mut to, c, rest) else {
            break;
        };
        let is_free = reader.place == Place::Free;
        out.push_str(if was_free && is_free {
            &rest[..used]
        } else {
            " "
        });
        rest = &rest[used..];
    }
    out.to_ascii_uppercase()
}

fn statements(text: &str) -> Vec<String> {
    let all = bare(text);
    let full = all.split(';').filter(|s| !s.trim().is_empty());
    full.map(str::to_owned).collect()
}

fn words(text: &str) -> Vec<String> {
    let all = bare(text);
    let split = all.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
    split.filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// Whether a statement answers with rows.
fn rows(text: &str) -> bool {
    let all = words(text);
    let first = all.first().map_or("", String::as_str);
    matches!(
        first,
        "SELECT" | "VALUES" | "SHOW" | "EXPLAIN" | "TABLE" | "DESCRIBE"
    ) || (first == "WITH" && !all.iter().any(|w| WRITES.contains(&w.as_str())))
        || all.iter().any(|w| w == "RETURNING")
        // SQL Server's way of saying it.
        || all
            .windows(2)
            .any(|two| two[0] == "OUTPUT" && matches!(two[1].as_str(), "INSERTED" | "DELETED"))
}

/// Whether a batch for SQL Server does: one of its statements, or a procedure it calls.
fn batch_gives_rows(text: &str) -> bool {
    statements(text).iter().any(|one| {
        let first = words(one).into_iter().next();
        rows(one) || first.is_some_and(|word| matches!(word.as_str(), "EXEC" | "EXECUTE"))
    })
}

const WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "CREATE", "DROP", "ALTER", "CALL", "INTO",
    "EXEC", "EXECUTE",
];

/// The functions and words a reading statement has before a `(`. Any other function may write.
const PURE: &[&str] = &[
    "ABS",
    "AGE",
    "ALL",
    "AND",
    "ANY",
    "ARRAY",
    "ARRAY_AGG",
    "ARRAY_LENGTH",
    "AS",
    "AVG",
    "BY",
    "CASE",
    "CAST",
    "CEIL",
    "CEILING",
    "COALESCE",
    "CONCAT",
    "CONCAT_WS",
    "CONVERT",
    "COUNT",
    "CURDATE",
    "CURRENT_SETTING",
    "DATE",
    "DATEADD",
    "DATEDIFF",
    "DATENAME",
    "DATE_FORMAT",
    "DATE_PART",
    "DATE_TRUNC",
    "DENSE_RANK",
    "DISTINCT",
    "ELSE",
    "EXISTS",
    "EXTRACT",
    "FILTER",
    "FLOOR",
    "FORMAT",
    "FROM",
    "GETDATE",
    "GETUTCDATE",
    "GREATEST",
    "GROUP_CONCAT",
    "IF",
    "IFNULL",
    "IIF",
    "IN",
    "ISNULL",
    "JOIN",
    "JSONB_AGG",
    "JSONB_ARRAY_LENGTH",
    "JSONB_BUILD_OBJECT",
    "JSON_AGG",
    "JSON_BUILD_OBJECT",
    "LAG",
    "LATERAL",
    "LEAD",
    "LEAST",
    "LEFT",
    "LEN",
    "LENGTH",
    "LOWER",
    "MAX",
    "MD5",
    "MIN",
    "MOD",
    "MONTH",
    "NOT",
    "NOW",
    "NULLIF",
    "ON",
    "OR",
    "OVER",
    "PARTITION",
    "POWER",
    "RANK",
    "REGEXP_REPLACE",
    "REPLACE",
    "RIGHT",
    "ROUND",
    "ROW_NUMBER",
    "ROW_TO_JSON",
    "SELECT",
    "SPLIT_PART",
    "STRING_AGG",
    "SUBSTRING",
    "SUM",
    "THEN",
    "TOP",
    "TO_CHAR",
    "TO_DATE",
    "TO_JSON",
    "TO_JSONB",
    "TO_TIMESTAMP",
    "TRIM",
    "TRY_CAST",
    "TRY_CONVERT",
    "UNION",
    "UNNEST",
    "UPPER",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
    "YEAR",
];

fn only_reads(text: &str) -> bool {
    if words(text).iter().any(|w| WRITES.contains(&w.as_str())) {
        return false;
    }
    let all = bare(text);
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
    let mut calls = all.match_indices('(').filter_map(|(at, _)| {
        let before = all[..at].trim_end();
        let from = before.rfind(|c| !word(c)).map_or(0, |i| i + 1);
        Some(&before[from..]).filter(|name| !name.is_empty())
    });
    // `WITH due AS (`: the name of a part, not of a function, is never right before a `(`.
    calls.all(|name| PURE.contains(&name) || name.chars().all(|c| c.is_ascii_digit()))
}

// ------------------------------------------------------------------ reading a node

/// A name its author wrote, or picked from a list.
fn fixed(value: &Value) -> Result<String, String> {
    let given = value["value"].as_str().or(value.as_str()).unwrap_or("");
    let given = given.trim_start_matches('=').trim();
    if given.contains("{{") {
        return Err("the table is chosen when the step runs: name it".to_owned());
    }
    Ok(given.to_owned())
}

/// The columns that say which row it is.
fn keys(node: &Node) -> Result<Vec<String>, String> {
    let listed = node.param("columns.matchingColumns").as_array();
    let mut all: Vec<String> = listed
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    all.extend(names(node.word("updateKey")));
    let one = node.param("columnToMatchOn");
    if !one.is_null() {
        all.push(fixed(one)?);
    }
    if all.is_empty() {
        return Err("no column says which row it is".to_owned());
    }
    Ok(all)
}

fn names(list: &str) -> Vec<String> {
    let all = list.split(',').map(str::trim).filter(|n| !n.is_empty());
    // `price:numeric`, as the first version wrote a type.
    all.map(|n| n.split(':').next().unwrap_or(n).to_owned())
        .collect()
}

/// The columns it writes, each with its value as JavaScript.
fn fields(
    node: &Node,
    js: &mut Js,
    review: &mut Vec<String>,
) -> Result<Vec<(String, String)>, String> {
    let from_item = |js: &mut Js, name: String| {
        let code = format!("$json[{}]", literal(&name));
        js.ours(&code, &[]);
        (name, code)
    };
    if let Some(listed) = node.param("columns").as_str() {
        let mut all = names(listed);
        all.extend(names(node.word("updateKey")));
        return Ok(all.into_iter().map(|n| from_item(js, n)).collect());
    }
    if node.word("columns.mappingMode") == "autoMapInputData" {
        let schema = node.param("columns.schema").as_array();
        let mut all: Vec<String> = schema
            .into_iter()
            .flatten()
            .filter(|c| c["removed"] != true)
            .filter_map(|c| c["id"].as_str().map(str::to_owned))
            .collect();
        let keys = keys(node).unwrap_or_default();
        all.retain(|name| name != "id" || keys.contains(name));
        if all.is_empty() {
            return Err("the export does not list the table's columns: name them".to_owned());
        }
        review.push(format!(
            "it writes the columns {}: one the item does not have is written as null",
            all.join(", ")
        ));
        return Ok(all.into_iter().map(|n| from_item(js, n)).collect());
    }
    let listed = node.param("valuesToSend.values").as_array();
    let mut listed: Vec<(String, String)> = listed
        .into_iter()
        .flatten()
        .map(|one| {
            let name = one["column"].as_str().unwrap_or("").to_owned();
            (name, js.value(&one["value"]))
        })
        .collect();
    if !listed.is_empty() {
        let key = node.param("valueToMatchOn");
        if !key.is_null() {
            listed.insert(0, (fixed(node.param("columnToMatchOn"))?, js.value(key)));
        }
        return Ok(listed);
    }
    let given = node.param("columns.value").as_object();
    let all: Vec<(String, String)> = given
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.clone(), js.value(value)))
        .collect();
    if all.is_empty() {
        return Err("no column to write".to_owned());
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(sql: &str) -> Result<(String, Vec<String>), String> {
        read_as(Kind::Postgres, sql)
    }

    fn read_as(kind: Kind, sql: &str) -> Result<(String, Vec<String>), String> {
        let mut out = Statement {
            kind,
            text: String::new(),
            values: Vec::new(),
            listed: 0,
        };
        out.whole(sql, &mut Js::default())?;
        out.together()?;
        Ok((out.text, out.values.into_iter().map(|(n, _)| n).collect()))
    }

    #[test]
    fn what_was_written_into_the_text_is_a_parameter() {
        let (sql, names) = read(
            "SELECT * FROM t -- of {{ $json.a }}\nWHERE a = '{{ $json.a }}' AND b LIKE '%{{ $json.b }}%' AND n > {{ $json.n }} AND c = $1::int AND d = $1 LIMIT 5;",
        )
        .unwrap_or_default();
        assert_eq!(
            sql,
            "SELECT * FROM t -- of \nWHERE a = :p1 AND b LIKE ('%' || CAST(:p2 AS text) || '%') AND n > :p3 AND c = :a1::int AND d = :a1 LIMIT 5"
        );
        assert_eq!(names, ["p1", "p2", "p3", "a1"]);
    }

    #[test]
    fn sql_server_names_its_parameters_and_says_what_gives_rows() {
        let (sql, names) = read_as(
            Kind::SqlServer,
            "SELECT TOP 5 * FROM t WHERE a = '{{ $json.a }}' AND b LIKE '%{{ $json.b }}%'; SELECT 1",
        )
        .unwrap_or_default();
        assert_eq!(
            sql,
            "SELECT TOP 5 * FROM t WHERE a = @p1 AND b LIKE CONCAT('%', @p2, '%'); SELECT 1"
        );
        assert_eq!(names, ["p1", "p2"]);
        assert!(rows("INSERT INTO t (a) OUTPUT INSERTED.id VALUES (1)"));
        assert!(!rows("UPDATE t SET output = 1"));
        assert!(only_reads("SELECT ISNULL(a, 0) FROM t"));
        assert!(batch_gives_rows("DECLARE @a int = 1; SELECT @a"));
        assert!(batch_gives_rows("EXEC monthly_report"));
        assert!(!only_reads("SELECT 1; EXEC monthly_report"));
    }

    #[test]
    fn sql_written_at_run_time_is_refused() {
        for sql in [
            "{{ $json.sql }}",
            "SELECT * FROM {{ $json.table }}",
            "SELECT * FROM \"{{ $json.table }}\"",
            "SELECT * FROM t WHERE id IN ({{ $json.ids }})",
            "SELECT * FROM t WHERE {{ $json.where }}",
            "SELECT * FROM t WHERE a = {{ $json.a }}_x",
            "SELECT $1:name FROM t",
            "INSERT INTO t VALUES ('a'); SELECT 1",
        ] {
            assert!(read(sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn several_statements_that_give_nothing_are_one_block() {
        let made = read("CREATE TABLE a (b text DEFAULT ';');\nCREATE INDEX i ON a (b);");
        let (sql, _) = made.unwrap_or_default();
        assert!(sql.starts_with("DO $all$ BEGIN\nCREATE TABLE"), "{sql}");
    }

    #[test]
    fn only_a_statement_known_to_read_runs_read_only() {
        assert!(only_reads(
            "SELECT count(*), 'DELETE' FROM t WHERE a IN (1, 2)"
        ));
        assert!(only_reads("WITH r AS (SELECT 1) SELECT * FROM r"));
        assert!(!only_reads("SELECT ops.log_event($1)"));
        assert!(!only_reads(
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"
        ));
        assert!(rows("INSERT INTO t VALUES (1) RETURNING id"));
        assert!(!rows("INSERT INTO t VALUES (1)"));
        assert!(rows("WITH r AS (SELECT 1) SELECT * FROM r"));
    }
}
