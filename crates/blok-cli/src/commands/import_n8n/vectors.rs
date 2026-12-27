//! n8n's vector stores. A step that writes makes pieces of the items' texts, a vector of each one
//! and a call that keeps them; one that searches makes a vector of the question and asks the store
//! for the nearest texts, which a model may then answer from. The model of the vectors, what reads
//! the texts and what cuts them hang from the store in n8n: here they join its step.
use std::collections::BTreeSet;
use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::ai::{model, model_name};
use super::export::{Node, Workflow};
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Call, Code, Link, Made, Shape};
use super::service::{helpers, picked};
use super::{Files, Translated};
use crate::commands::migrate::next_migration;

const TABLE: &str = "n8n_vectors";
const QUESTION: &str = "={{ $fromAI('input') }}";

/// What a tool that answers from the documents tells its model.
const AS_TOOL: &str = "Use the following pieces of context to answer the users question. \nIf you don't know the answer, just say that you don't know, don't try to make up an answer.\n----------------\n{context}";
/// And a chain that does.
const AS_CHAIN: &str = "You are an assistant for question-answering tasks. Use the following pieces of retrieved context to answer the question.\nIf you don't know the answer, just say that you don't know, don't try to make up an answer.\n----------------\nContext: {context}";

/// n8n's part, the catalog's Node, the model when none is written, and whether the lines of a text
/// become one before it is sent, which the vectors kept until now were made with.
const EMBEDDINGS: &[(&str, &str, &str, bool)] = &[
    (
        "embeddingsOpenAi",
        "openai/embed@1",
        "text-embedding-3-small",
        true,
    ),
    (
        "embeddingsGoogleGemini",
        "gemini/embed@1",
        "gemini-embedding-001",
        true,
    ),
    (
        "embeddingsMistralCloud",
        "mistral/embed@1",
        "mistral-embed",
        true,
    ),
    (
        "embeddingsAzureOpenAi",
        "azure-openai/embed@1",
        "text-embedding-3-small",
        true,
    ),
    ("embeddingsOllama", "ollama/embed@1", "llama3.2", false),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    Supabase,
    Qdrant,
    Pinecone,
    Postgres,
    /// n8n's own memory: a table of the project's database.
    Memory,
}

impl Store {
    fn of(node: &Node) -> Result<Self, String> {
        Ok(match node.kind.as_str() {
            "vectorStoreSupabase" => Self::Supabase,
            "vectorStoreQdrant" => Self::Qdrant,
            "vectorStorePinecone" => Self::Pinecone,
            "vectorStorePGVector" => Self::Postgres,
            "vectorStoreInMemory" => Self::Memory,
            other => return Err(format!("the vector store \"{other}\" has no translation")),
        })
    }

    /// Its name in files/vectors.mjs.
    fn name(self) -> &'static str {
        match self {
            Self::Supabase => "supabase",
            Self::Qdrant => "qdrant",
            Self::Pinecone => "pinecone",
            Self::Postgres => "pgvector",
            Self::Memory => "memory",
        }
    }

    /// The Node that writes, or the one that searches, with its fields.
    fn call(self, writes: bool) -> Call {
        let (node, fields): (&str, &[&str]) = match (self, writes) {
            (Self::Supabase, true) => ("supabase/insert@1", &["table", "rows"]),
            (Self::Supabase, false) => ("supabase/rpc@1", &["function", "args", "repeatable"]),
            (Self::Qdrant, true) => ("qdrant/upsert@1", &["collection", "items"]),
            (Self::Qdrant, false) => (
                "qdrant/query@1",
                &["collection", "vector", "topK", "filter"],
            ),
            (Self::Pinecone, true) => ("pinecone/upsert@1", &["namespace", "items"]),
            (Self::Pinecone, false) => (
                "pinecone/query@1",
                &["namespace", "vector", "topK", "filter"],
            ),
            (Self::Postgres | Self::Memory, true) => ("db/write@1", &["params.rows"]),
            (Self::Postgres | Self::Memory, false) => (
                "db/query@1",
                &["params.vector", "params.topK", "params.filter"],
            ),
        };
        let connect = match self {
            Self::Postgres | Self::Memory => ("db", "postgres"),
            _ => (self.name(), self.name()),
        };
        Call {
            node: node.to_owned(),
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            connect: vec![(connect.0.to_owned(), connect.1.to_owned())],
            ..Call::default()
        }
    }
}

/// A step being put together: its expressions, and the parts that join it.
struct Step<'a> {
    wf: &'a Workflow,
    js: Js,
    given: Vec<String>,
    review: Vec<String>,
    parts: BTreeSet<usize>,
}

/// A store that writes or searches, or a chain that answers from one.
pub(super) fn translate(wf: &Workflow, at: usize) -> Option<Result<Made, String>> {
    let node = &wf.nodes[at];
    if !node.package.contains("langchain") {
        return None;
    }
    match node.kind.as_str() {
        "chainRetrievalQa" => Some(chain(wf, at)),
        kind if kind.starts_with("vectorStore") => Some(match node.word("mode") {
            "insert" => writes(wf, at),
            "load" => {
                let given = |name: &str| Some(node.param(name)).filter(|v| !v.is_null());
                let text = given("prompt").cloned().unwrap_or_default();
                Step::new(wf).search(at, at, &text, given("topK"), None)
            }
            "update" => Err(
                "it writes over the text of one row: supabase/upsert@1, with the vector openai/embed@1 makes, does it"
                    .to_owned(),
            ),
            "" => Err("nobody chose what it does: write texts or search them".to_owned()),
            other => Err(format!("the mode \"{other}\" of a vector store")),
        }),
        _ => None,
    }
}

/// A store, or answers taken from one, as the tool of an agent.
pub(super) fn tool(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let text = json!(QUESTION);
    let limit = Some(node.param("topK")).filter(|v| !v.is_null());
    if node.kind != "toolVectorStore" {
        return Step::new(wf).search(at, at, &text, limit, None);
    }
    let store = part(wf, at, "ai_vectorStore").ok_or("no vector store hangs from it")?;
    let mut step = Step::new(wf);
    step.parts.insert(store);
    let answer = step.answer(at, &json!(AS_TOOL), "(text) => ({ response: text })")?;
    step.search(at, store, &text, limit, Some(answer))
}

/// A question answered from the documents of a store.
fn chain(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let reader =
        part(wf, at, "ai_retriever").ok_or("nothing that finds documents hangs from it")?;
    let kind = wf.nodes[reader].kind.as_str();
    if kind != "retrieverVectorStore" {
        return Err(format!("its documents come from \"{kind}\""));
    }
    let store = part(wf, reader, "ai_vectorStore").ok_or("no vector store hangs from it")?;
    let own = [node.param("text"), node.param("query")];
    let own = own.into_iter().find(|v| !v.is_null());
    let text = match own.filter(|_| node.word("promptType") != "auto") {
        Some(text) => text.clone(),
        None => json!("={{ $json.chatInput }}"),
    };
    let mut step = Step::new(wf);
    step.parts.extend([reader, store]);
    let system = match node.param("options.systemPromptTemplate") {
        Value::Null => &json!(AS_CHAIN),
        given => given,
    };
    let wrapped = if node.version < 1.5 {
        "(text) => ({ response: { text } })"
    } else {
        "(text) => ({ response: text })"
    };
    let answer = step.answer(at, system, wrapped)?;
    let limit = Some(wf.nodes[reader].param("topK")).filter(|v| !v.is_null());
    step.search(at, store, &text, limit, Some(answer))
}

fn part(wf: &Workflow, at: usize, role: &str) -> Option<usize> {
    wf.parts_of(at).get(role)?.first().copied()
}

/// A handler between two calls.
fn between(make: &'static str, args: Vec<Arg>, js: Js) -> Code {
    let mut code = Code::new(make, args, js);
    code.outputs = vec!["items".to_owned()];
    code.others.push(("held", "object"));
    code
}

/// The last handler, whose items are the node's.
fn last(make: &'static str, args: Vec<Arg>) -> Code {
    Code::new(make, args, Js::default())
}

fn after_a_call(mut code: Code) -> Code {
    code.input = Some(vec![("results", "array"), ("sent", "object")]);
    code
}

/// What keeps or reads the vectors in the project's database.
fn on_table(mut code: Code, effect: &'static str) -> Code {
    code.database = Some(effect);
    code.errors = vec![
        "sql_constraint_failed",
        "sql_invalid_value",
        "store_sql_error",
    ];
    code
}

fn link(name: &'static str, call: Call, part: usize, then: Code) -> Link {
    Link {
        name,
        call,
        part: Some(part),
        then: after_a_call(then),
    }
}

/// The question's vector, and the texts nearest it, which `then` reads.
fn lookup(store: Store, at: usize, (embed, by): (Call, usize), mut then: Code) -> Vec<Link> {
    if store == Store::Memory {
        then.args = vec![Arg::Plain(literal(then.make))];
        then.make = "recall";
        return vec![link("vectors", embed, by, on_table(then, "db.read"))];
    }
    let name = vec![Arg::Plain(literal(store.name()))];
    vec![
        link(
            "vectors",
            embed,
            by,
            between("searches", name, Js::default()),
        ),
        link("search", store.call(false), at, then),
    ]
}

/// The step that asks a model, and what its answer becomes.
struct Answer {
    call: Call,
    part: usize,
    wrap: &'static str,
}

// ------------------------------------------------------------------ writing

fn writes(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let store = Store::of(node)?;
    let mut step = Step::new(wf);
    let to = step.place(node, store, true);
    step.given.push(format!("to: {to}"));
    let (embed, by) = step.embedding(at)?;
    let reads = step.loaded(at)?;
    let last = match store {
        Store::Memory => on_table(last("remember", Vec::new()), "db"),
        _ => between(
            "rows",
            vec![Arg::Plain(literal(store.name()))],
            Js::default(),
        ),
    };
    let mut links = Vec::new();
    if reads {
        let call = Call {
            node: "document/extract-text@1".to_owned(),
            fields: vec!["contentBase64".to_owned()],
            ..Call::default()
        };
        links.push(Link {
            name: "read",
            call,
            part: None,
            then: after_a_call(between("chunks", Vec::new(), Js::default())),
        });
    }
    links.push(link("vectors", embed, by, last));
    if store != Store::Memory {
        links.push(link(
            "write",
            store.call(true),
            at,
            self::last("stored", Vec::new()),
        ));
    }
    let query = (store == Store::Postgres)
        .then(|| insert(node))
        .transpose()?;
    let mut made = step.made("documents", links, node);
    if let (true, Shape::Chain { prepare, .. }) = (reads, &mut made.shape) {
        prepare.option("reads", "true");
    }
    Ok(Made { query, ..made })
}

impl<'a> Step<'a> {
    fn new(wf: &'a Workflow) -> Self {
        Self {
            wf,
            js: Js::default(),
            given: Vec::new(),
            review: Vec::new(),
            parts: BTreeSet::new(),
        }
    }

    fn made(mut self, make: &'static str, mut links: Vec<Link>, node: &Node) -> Made {
        let body = wrap("{ ", &self.given, " }");
        self.js.ours(&body, &helpers());
        let nodes: Vec<String> = links.iter().map(|l| l.call.node.clone()).collect();
        for one in &mut links {
            one.call.retries = node.retries;
        }
        let prepare = between(make, vec![Arg::Scoped(body)], self.js);
        let kept = links
            .iter()
            .any(|l| matches!(l.then.make, "remember" | "recall"));
        let mut became = nodes.join(", ");
        if kept {
            became = format!("{became} and the table `{TABLE}` of the project's database");
            self.review.push("n8n kept these texts in its memory, until it was restarted: here they stay, so a workflow that writes the same ones again needs \"Clear Store\" or the rows of that store deleted first".to_owned());
        }
        Made {
            outputs: vec!["items".to_owned()],
            shape: Shape::Chain {
                prepare: Box::new(prepare),
                links,
            },
            became,
            review: self.review,
            parts: self.parts,
            remembers: kept,
            ..Made::default()
        }
    }

    /// The model that makes the vectors of a store: its call, and the part it is.
    fn embedding(&mut self, store: usize) -> Result<(Call, usize), String> {
        let at = part(self.wf, store, "ai_embedding").ok_or("no model of vectors hangs from it")?;
        let node = &self.wf.nodes[at];
        let known = EMBEDDINGS.iter().find(|(kind, ..)| *kind == node.kind);
        let (_, ready, model, flat) = known
            .ok_or_else(|| format!("the model of vectors \"{}\" has no Node here", node.kind))?;
        self.parts.insert(at);
        let model = if node.kind == "embeddingsOpenAi" && node.version < 1.1 {
            "text-embedding-ada-002"
        } else {
            model
        };
        let written = ["modelId", "model", "modelName"]
            .iter()
            .any(|name| !node.param(name).is_null());
        let name = if written {
            model_name(node, &mut self.js, &mut self.review)
        } else {
            literal(model)
        };
        let mut parts = vec![format!("model: {name}")];
        let mut fields = vec!["model".to_owned(), "inputs".to_owned()];
        let size = [node.param("options.dimensions"), node.param("dimensions")];
        if let Some(size) = size.into_iter().find(|v| !v.is_null()) {
            parts.push(format!("dimensions: {}", self.js.value(size)));
            fields.push("dimensions".to_owned());
        }
        if *flat && *node.param("options.stripNewLines") != false {
            parts.push("flat: true".to_owned());
        }
        self.given
            .push(format!("embed: {}", wrap("{ ", &parts, " }")));
        let handle = ready.split('/').next().unwrap_or_default().to_owned();
        let call = Call {
            node: (*ready).to_owned(),
            fields,
            connect: vec![(handle.clone(), handle)],
            ..Call::default()
        };
        Ok((call, at))
    }

    /// The texts of each item. Gives whether some come from files another Node reads.
    fn loaded(&mut self, store: usize) -> Result<bool, String> {
        let at = part(self.wf, store, "ai_document")
            .ok_or("nothing that reads the texts hangs from it")?;
        let node = &self.wf.nodes[at];
        if node.kind != "documentDefaultDataLoader" {
            return Err(format!("its texts come from \"{}\"", node.kind));
        }
        self.parts.insert(at);
        let files = node.word("dataType") == "binary";
        if files {
            self.files(node)?;
        } else {
            let value = match node.word("jsonMode") {
                "expressionData" => self.js.value(node.param("jsonData")),
                _ => "$json".to_owned(),
            };
            self.given.push(format!("value: {value}"));
        }
        let own = node.param("options.metadata.metadataValues");
        if !own.is_null() {
            let own = self.fields(own);
            self.given.push(format!("metadata: {own}"));
        }
        if node.is_on("options.splitPages") {
            self.review
                .push("the pages of a PDF are read as one text, not each on its own".to_owned());
        }
        let split = self.split(at)?;
        self.given.push(format!("split: {split}"));
        Ok(files)
    }

    fn files(&mut self, node: &Node) -> Result<(), String> {
        let list = if node.word("binaryMode") == "specificField" {
            let name = match node.param("binaryDataKey") {
                Value::Null => literal("data"),
                given => self.js.value(given),
            };
            format!("[file($binary, {name})]")
        } else {
            "Object.values($binary)".to_owned()
        };
        self.given.push(format!("files: {list}"));
        let kind = match node.word("loader") {
            "" | "auto" => return Ok(()),
            "pdfLoader" => "pdf",
            "docxLoader" => "docx",
            "csvLoader" => "csv",
            "jsonLoader" => "json",
            "textLoader" => "txt",
            other => return Err(format!("it reads files with \"{other}\"")),
        };
        self.given.push(format!("as: {}", literal(kind)));
        Ok(())
    }

    /// `metadataValues` as an object.
    fn fields(&mut self, list: &Value) -> String {
        let all = list.as_array().into_iter().flatten();
        let of = |one: &Value| {
            let name = key(one["name"].as_str().unwrap_or_default());
            format!("{name}: {}", self.js.value(&one["value"]))
        };
        let all: Vec<String> = all.map(of).collect();
        wrap("{ ", &all, " }")
    }

    /// How the texts are cut.
    fn split(&mut self, loader: usize) -> Result<String, String> {
        let node = &self.wf.nodes[loader];
        let own = part(self.wf, loader, "ai_textSplitter");
        let simple = node.version >= 1.1 && node.word("textSplittingMode") != "custom";
        self.parts.extend(own);
        let Some(at) = own.filter(|_| !simple) else {
            return Ok("{ kind: \"words\", size: 1000, overlap: 200 }".to_owned());
        };
        let by = &self.wf.nodes[at];
        let kind = match by.kind.as_str() {
            "textSplitterCharacterTextSplitter" => "character",
            "textSplitterTokenSplitter" => {
                self.review.push("the size of a piece of text is counted in tokens, here about as many: its pieces end some words before or after n8n's".to_owned());
                "tokens"
            }
            "textSplitterRecursiveCharacterTextSplitter" => match by.word("options.splitCode") {
                "markdown" => "markdown",
                "" => "words",
                other => {
                    self.review
                        .push(format!("the text is cut as text, not as {other}"));
                    "words"
                }
            },
            other => return Err(format!("its texts are cut by \"{other}\"")),
        };
        let mut parts = vec![format!("kind: {}", literal(kind))];
        for (name, field, other) in [("chunkSize", "size", 1000), ("chunkOverlap", "overlap", 0)] {
            let given = by.param(name);
            let nothing =
                given.is_null() || given.as_object().is_some_and(serde_json::Map::is_empty);
            let given = if nothing { &json!(other) } else { given };
            parts.push(format!("{field}: {}", self.js.value(given)));
        }
        if kind == "character" {
            let joint = match by.param("separator") {
                Value::Null => literal("\n\n"),
                given => self.js.value(given),
            };
            parts.push(format!("separator: {joint}"));
        }
        Ok(wrap("{ ", &parts, " }"))
    }

    // -------------------------------------------------------------- the store

    /// Where in the store the texts are.
    fn place(&mut self, node: &Node, store: Store, writes: bool) -> String {
        let mut parts = Vec::new();
        match store {
            Store::Supabase if writes => {
                parts.push(format!("table: {}", self.picked(node, "tableName")));
            }
            Store::Supabase => {
                let name = match node.param("options.queryName") {
                    Value::Null => literal("match_documents"),
                    given => self.js.value(given),
                };
                parts.push(format!("query: {name}"));
            }
            Store::Qdrant => {
                parts.push(format!(
                    "collection: {}",
                    self.picked(node, "qdrantCollection")
                ));
                for (field, option) in [
                    ("content", "contentPayloadKey"),
                    ("metadata", "metadataPayloadKey"),
                ] {
                    let name = match node.param(&format!("options.{option}")) {
                        Value::Null => literal(field),
                        given => self.js.value(given),
                    };
                    parts.push(format!("{field}: {name}"));
                }
                if writes {
                    self.review.push("the collection must be there before: n8n made it at the first text, with the size of the model's vectors".to_owned());
                }
            }
            Store::Pinecone => {
                let index = node.param("pineconeIndex.value").as_str().unwrap_or("");
                self.review.push(format!(
                    "its connection has the address of the index{}: `indexHost`, which Pinecone's console shows",
                    if index.is_empty() || index.starts_with('=') { String::new() } else { format!(" \"{index}\"") }
                ));
                if !node.param("options.pineconeNamespace").is_null() {
                    let name = self.js.value(node.param("options.pineconeNamespace"));
                    parts.push(format!("namespace: {name}"));
                }
                if node.is_on("options.clearNamespace") {
                    self.review.push(
                        "not carried over: it emptied the namespace before writing".to_owned(),
                    );
                }
            }
            Store::Postgres => {
                if writes {
                    self.review.push("the table must be there before, with the extension `vector`: n8n made it at the first text".to_owned());
                }
            }
            Store::Memory => {
                parts.push(format!("store: {}", self.memory(node)));
                if writes && node.is_on("clearStore") {
                    parts.push("clear: true".to_owned());
                }
            }
        }
        wrap("{ ", &parts, " }")
    }

    fn picked(&mut self, node: &Node, name: &str) -> String {
        let given = node.param(name);
        if given["__rl"] == Value::Bool(true) {
            return picked(name, given, &mut self.js, &mut self.review);
        }
        self.js.value(given)
    }

    /// A store in memory is of its workflow, unless it was picked from the list of all of them.
    fn memory(&mut self, node: &Node) -> String {
        if node.param("memoryKey")["__rl"] == Value::Bool(true) {
            return self.picked(node, "memoryKey");
        }
        let given = node.param("memoryKey");
        let name = if given.is_null() {
            &json!("vector_store_key")
        } else {
            given
        };
        let name = self.js.value(name);
        format!("{} + {name}", literal(&format!("{}/", self.wf.slug)))
    }

    // -------------------------------------------------------------- searching

    /// The steps that find the documents nearest a text and, with `answer`, ask a model about them.
    fn search(
        mut self,
        at: usize,
        store_at: usize,
        text: &Value,
        limit: Option<&Value>,
        answer: Option<Answer>,
    ) -> Result<Made, String> {
        let (node, holder) = (&self.wf.nodes[at], &self.wf.nodes[store_at]);
        let store = Store::of(holder)?;
        let text = self.js.value(text);
        let limit = limit.map_or_else(|| "4".to_owned(), |v| self.js.value(v));
        self.given
            .extend([format!("text: {text}"), format!("topK: {limit}")]);
        if *node.param("includeDocumentMetadata") == false {
            self.given.push("metadata: false".to_owned());
        }
        self.filter(holder, store);
        let to = self.place(holder, store, false);
        self.given.push(format!("to: {to}"));
        let (embed, by) = self.embedding(store_at)?;
        let rank = self.rank(holder, store_at)?;
        let next = |from: &str| -> Code {
            let from = vec![Arg::Plain(literal(from))];
            match &answer {
                Some(_) => between("contexts", from, Js::default()),
                None => last("found", from),
            }
        };
        let mut links = Vec::new();
        match rank {
            Some((call, part)) => {
                let name = vec![Arg::Plain(literal(store.name()))];
                let then = between("ranking", name, Js::default());
                links.extend(lookup(store, store_at, (embed, by), then));
                links.push(link("rank", call, part, next("ranked")));
            }
            None => links.extend(lookup(store, store_at, (embed, by), next(store.name()))),
        }
        if let Some(answer) = answer {
            let wrap = vec![Arg::Plain(answer.wrap.to_owned())];
            links.push(link("ask", answer.call, answer.part, last("replies", wrap)));
        }
        let query = (store == Store::Postgres)
            .then(|| select(holder))
            .transpose()?;
        Ok(Made {
            query,
            ..self.made("questions", links, node)
        })
    }

    /// The fields a document must have.
    fn filter(&mut self, node: &Node, store: Store) {
        let own = node.param("options.searchFilterJson");
        let all = node.param("options.metadata.metadataValues");
        if store == Store::Qdrant && !own.is_null() {
            let filter = self.js.value(own);
            self.given.push(format!("filter: {filter}"));
            self.review.push(
                "its filter may only ask for fields that are equal: another one stops the run"
                    .to_owned(),
            );
        } else if all.as_array().is_some_and(|all| !all.is_empty()) {
            let filter = self.fields(all);
            self.given.push(format!("filter: {filter}"));
        }
    }

    /// What puts the documents in a better order.
    fn rank(&mut self, node: &Node, store: usize) -> Result<Option<(Call, usize)>, String> {
        let part = part(self.wf, store, "ai_reranker");
        self.parts.extend(part);
        let part = part.filter(|_| node.is_on("useReranker"));
        let Some(at) = part else { return Ok(None) };
        let by = &self.wf.nodes[at];
        if by.kind != "rerankerCohere" {
            return Err(format!("\"{}\" puts what it finds in order again", by.kind));
        }
        self.parts.insert(at);
        let mut value = |name: &str, other: Value| {
            let given = Some(by.param(name)).filter(|v| !v.is_null());
            self.js.value(given.unwrap_or(&other))
        };
        let model = value("modelName", json!("rerank-v3.5"));
        let most = value("topN", json!(3));
        self.given
            .push(format!("rank: {{ model: {model}, topN: {most} }}"));
        let fields = ["model", "query", "documents", "topN"];
        let call = Call {
            node: "cohere/rerank@1".to_owned(),
            fields: fields.map(str::to_owned).to_vec(),
            connect: vec![("cohere".to_owned(), "cohere".to_owned())],
            ..Call::default()
        };
        Ok(Some((call, at)))
    }

    /// The model that answers from what was found.
    fn answer(
        &mut self,
        of: usize,
        system: &Value,
        wrap_with: &'static str,
    ) -> Result<Answer, String> {
        let at = part(self.wf, of, "ai_languageModel").ok_or("no model hangs from it")?;
        let model = model(&self.wf.nodes[at])?;
        self.parts.insert(at);
        let name = model_name(model.of, &mut self.js, &mut self.review);
        let mut parts = vec![
            format!("system: {}", self.js.value(system)),
            format!("model: {name}"),
        ];
        let mut fields = vec!["model", "messages", "system"];
        let limits = ["maxTokens", "maxOutputTokens", "maxTokensToSample"];
        let mut limits = limits
            .iter()
            .map(|n| model.of.param(&format!("options.{n}")));
        let limit = limits.find(|v| !v.is_null() && **v != -1).cloned();
        // Claude's Node always wants a limit.
        let limit = limit.or_else(|| (model.handle == "anthropic").then(|| json!(4096)));
        let heat = Some(model.of.param("options.temperature").clone()).filter(|v| !v.is_null());
        for (field, value) in [("maxTokens", limit), ("temperature", heat)] {
            if let Some(value) = value {
                parts.push(format!("{field}: {}", self.js.value(&value)));
                fields.push(field);
            }
        }
        self.given
            .push(format!("answer: {}", wrap("{ ", &parts, " }")));
        let handle = model.handle.to_owned();
        Ok(Answer {
            call: Call {
                node: model.node.to_owned(),
                fields: fields.into_iter().map(str::to_owned).collect(),
                connect: vec![(handle.clone(), handle)],
                ..Call::default()
            },
            part: at,
            wrap: wrap_with,
        })
    }
}

// ------------------------------------------------------------------ Postgres

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The table and its columns: id, text, metadata and vector.
fn columns(node: &Node) -> Result<[String; 5], String> {
    if node.is_on("options.collection.values.useCollection") {
        return Err(
            "its texts are in a collection, a table beside the one of the texts".to_owned(),
        );
    }
    let table = match node.param("tableName") {
        Value::Null => "n8n_vectors",
        Value::String(name) if !name.starts_with('=') => name,
        _ => return Err("its table is chosen when the step runs: name it".to_owned()),
    };
    let table: Vec<String> = table.split('.').map(quoted).collect();
    let column = |option: &str, other: &str| {
        let given = node.word(&format!("options.columnNames.values.{option}"));
        quoted(if given.is_empty() { other } else { given })
    };
    Ok([
        table.join("."),
        column("idColumnName", "id"),
        column("contentColumnName", "text"),
        column("metadataColumnName", "metadata"),
        column("vectorColumnName", "embedding"),
    ])
}

fn insert(node: &Node) -> Result<String, String> {
    let [table, id, text, metadata, vector] = columns(node)?;
    Ok(format!(
        "INSERT INTO {table} ({id}, {text}, {metadata}, {vector})\nSELECT CAST(r->>'id' AS uuid), r->>'text', r->'metadata', CAST(r->>'vector' AS vector)\nFROM jsonb_array_elements(CAST(:rows AS jsonb)) AS r\nON CONFLICT ({id}) DO NOTHING"
    ))
}

fn select(node: &Node) -> Result<String, String> {
    let [table, _, text, metadata, vector] = columns(node)?;
    let distance = match node.word("options.distanceStrategy") {
        "euclidean" => "<->",
        "innerProduct" => "<#>",
        _ => "<=>",
    };
    Ok(format!(
        "SELECT {text} AS content, {metadata} AS metadata, {vector} {distance} CAST(:vector AS vector) AS score\nFROM {table}\nWHERE COALESCE({metadata}, '{{}}') @> CAST(:filter AS jsonb)\nORDER BY {vector} {distance} CAST(:vector AS vector)\nLIMIT CAST(:topK AS integer)"
    ))
}

// ------------------------------------------------------------------ n8n's memory

/// The table of what n8n kept in its memory, unless an import before this one made it.
pub(super) fn migrate(files: &Files<'_>, dir: &Path, done: &[Translated]) -> Result<(), BlokError> {
    let remembers = |one: &Translated| one.out.placed.iter().any(|at| one.made[*at].remembers);
    let ends = format!("_{TABLE}.sql");
    let list = std::fs::read_dir(dir.join("migrations"))
        .into_iter()
        .flatten();
    let mut names = list.flatten().map(|f| f.file_name());
    if !done.iter().any(remembers) || names.any(|n| n.to_string_lossy().ends_with(&ends)) {
        return Ok(());
    }
    let name = next_migration(dir, TABLE)?;
    let body = format!(
        "-- The texts n8n kept in its memory (Simple Vector Store), each with its vector: 32-bit numbers in base64.\nCREATE TABLE {TABLE} (\n  id TEXT PRIMARY KEY,\n  store TEXT NOT NULL,\n  content TEXT NOT NULL,\n  metadata TEXT NOT NULL,\n  embedding TEXT NOT NULL\n);\nCREATE INDEX {TABLE}_store ON {TABLE} (store, id);\n"
    );
    files.write(&format!("migrations/{name}.sql"), &body)
}
