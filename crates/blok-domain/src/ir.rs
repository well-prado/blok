//! Canonical Workflow Intermediate Representation (`PATTERN.md` + Wave 1 extensions).

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::contract::AuthPolicy;
use crate::http_guard::{HttpIdempotency, HttpRateLimit};
use crate::response::HttpResponse;
use crate::schema::JsonSchema;

/// Insertion-order-preserving map for JSON step inputs (zero extra dependencies).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OrderedInputs(Vec<(String, Value)>);

impl OrderedInputs {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }

    pub fn insert(&mut self, key: impl Into<String>, value: Value) {
        let key = key.into();
        if let Some((_, existing)) = self.0.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
        } else {
            self.0.push((key, value));
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.0.iter().map(|(k, v)| (k, v))
    }
}

impl<const N: usize> From<[(String, Value); N]> for OrderedInputs {
    fn from(items: [(String, Value); N]) -> Self {
        Self(items.into_iter().collect())
    }
}

impl Serialize for OrderedInputs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for OrderedInputs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = OrderedInputs;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object of step inputs")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut out = OrderedInputs::new();
                while let Some((k, v)) = access.next_entry::<String, Value>()? {
                    out.insert(k, v);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(OrderedVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignatureScheme {
    Standard,
    Stripe,
    Github,
    Hmac,
    /// The sender puts the shared secret itself in `header` (Asaas, and most Brazilian PSPs): it is
    /// compared in constant time and signs nothing, so the run still reads the event again at its source.
    Token,
    /// Another BLOK app's `@blok/webhooks` delivery: `x-blok-signature: t=<ts>,v1=<hex>`, an
    /// HMAC-SHA256 of `<ts>.<body>` (Stripe's format under BLOK's header), keyed by `x-blok-delivery`.
    Blok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignatureEncoding {
    #[default]
    Hex,
    Base64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureConfig {
    pub scheme: SignatureScheme,
    /// In a workflow file, the env var name; in a resolved `HttpBinding`, the resolved secret value.
    pub secret: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<SignatureEncoding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl fmt::Debug for SignatureConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignatureConfig")
            .field("scheme", &self.scheme)
            .field("secret", &"[REDACTED]")
            .field("header", &self.header)
            .field("encoding", &self.encoding)
            .field("prefix", &self.prefix)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpTrigger {
    pub method: HttpMethod,
    pub path: String,
    /// The one content type a body may have: another answers 415 `unsupported_media_type`, and a
    /// JSON body is checked as it came, a page's form included (BLOK-345).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accept: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub errors: BTreeMap<String, u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<SignatureConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthPolicy>,
    /// Replays the first answer to a retry with the same `Idempotency-Key` (ADR 0028).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<HttpIdempotency>,
    /// At most so many requests per caller, on each replica (ADR 0028).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<HttpRateLimit>,
    /// The query string's schema: a request it refuses answers 400 `invalid_request` before the
    /// workflow runs, and its `default`s fill the parameters the request left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<JsonSchema>,
    /// The request body's schema: a body it refuses answers 422 `invalid_request` with an error
    /// per field before the workflow runs (a page app's form goes back with them as
    /// `errors.<field>`), and its `default`s fill the fields the body left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonSchema>,
    /// Other routes that run this same workflow (an API's `/v1` next to its own path, `PUT` next
    /// to `PATCH`). They share everything else of the trigger, its rate limit's count and its
    /// idempotency keys included: one operation with several addresses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<HttpAlias>,
    /// Reads an NDJSON body line by line while it arrives, never holding it whole (ADR 0062).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<crate::http_lines::HttpLines>,
    /// Takes messages with their length in front and answers each one while the body is still
    /// open (ADR 0067).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<crate::http_frames::HttpFrames>,
    /// A longer body answers 413 `payload_too_large` (10 MiB when absent, no limit with `lines`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body_bytes: Option<u64>,
    /// A request with no body, or with the JSON `null`, answers 422 `invalid_request`: without it
    /// both are read as `{}`, which a schema with no `required` field takes (BLOK-360).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_body: bool,
    /// Takes a write from a page of any site, with whatever cookies came along, and hides from the
    /// run all a browser sends by itself (BLOK-477): a SAML provider's answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_any_site: bool,
    /// Runs the workflow again each time a channel speaks, and streams what it finds or answers
    /// once there is something (ADR 0064).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<crate::http_live::HttpLive>,
    /// Sends the pieces its steps' nodes write while they work, as they come (ADR 0071).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<crate::http_stream::HttpStream>,
    /// The shape of this route's errors on the wire (`{ error, message }` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_body: Option<crate::http_error_body::ErrorBody>,
    /// Hands a request the host refused before the workflow ran to another one (BLOK-386).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<crate::http_refused::HttpRefused>,
    /// Which other sites' pages may call the route from the browser (ADR 0065).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<crate::http_cors::HttpCors>,
    /// Serves a page on GET that asks for the `body` (ADR 0080).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Box<crate::http_form::HttpForm>>,
    /// Whether limits of blok.json `rateLimits` count every route of the trigger: set as the
    /// project loads, never written in a workflow.
    #[serde(skip)]
    pub named_limit: bool,
}

impl HttpTrigger {
    /// Every route the workflow answers: the trigger's own, then its aliases.
    pub fn routes(&self) -> impl Iterator<Item = (HttpMethod, &str)> {
        let aliases = self.aliases.iter().map(|alias| {
            let path = alias.path.as_deref().unwrap_or(&self.path);
            (alias.method.unwrap_or(self.method), path)
        });
        std::iter::once((self.method, self.path.as_str())).chain(aliases)
    }

    /// The paths where `form` serves its page: each route's own, on GET.
    pub fn form_pages(&self) -> impl Iterator<Item = (HttpMethod, &str)> {
        let has = self.form.is_some();
        self.routes()
            .filter(move |_| has)
            .map(|(_, path)| (HttpMethod::Get, path))
    }
}

/// One more route of an http trigger: what it leaves out is the trigger's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpAlias {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<HttpMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronTrigger {
    pub schedule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueTrigger {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    /// Runs a job gets before it fails for good (3 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Queue model 2 (ADR 0051): priority, TTL, backoff and dead letters for this queue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dead_letter: bool,
    /// Fair claims (ADR 0063): turns between groups, lanes and keys, under the limits
    /// `queue/limit@1` sets. It implies `deadLetter`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fair: bool,
}

/// `trigger.stream` (CLOUD-8): one run per record of a stream, in order per partition, for one
/// consumer group; the group's offset moves past a record only once its run succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamTrigger {
    pub name: String,
    /// The consumer group: each group reads every record once, at its own offsets.
    pub group: String,
    /// Partitions of the stream (1 when unset); a stream only ever gains partitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partitions: Option<u32>,
    /// Where a group with no offset yet starts: `earliest` (default) or `latest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<StreamStart>,
    /// How long, or how much, the stream keeps; swept by `serve --workers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<StreamRetention>,
    /// Keep only the newest record of each key (records without a key are kept).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact: bool,
    /// Runs a failing record gets before it moves to the stream [`Self::dead_stream`] and the
    /// group goes on (an error that is not retryable moves it at once). Unset: it is retried,
    /// ever more slowly, and the records after it wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Where the stream's records come from, when a broker holds them (ADR 0061).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<StreamSource>,
}

/// `trigger.stream.source` (ADR 0061): a node that listens to a broker (`RabbitMQ`, Kafka, MQTT)
/// and hands each message to the stream; `serve --workers` keeps one running per stream, over
/// every replica.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StreamSource {
    /// A node whose contract declares the effect `stream.source`.
    pub node: String,
    /// Its input: plain values, since no request exists to read.
    #[serde(default = "no_inputs", skip_serializing_if = "is_no_inputs")]
    pub inputs: Value,
    /// Contract handle to saved connection, as in a step's `connect`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connect: BTreeMap<String, String>,
}

fn no_inputs() -> Value {
    Value::Object(serde_json::Map::new())
}

fn is_no_inputs(inputs: &Value) -> bool {
    inputs.as_object().is_some_and(serde_json::Map::is_empty)
}

/// The most partitions a stream may have.
pub const MAX_STREAM_PARTITIONS: u32 = 256;

impl StreamTrigger {
    /// The partitions the trigger asks for (1 when unset).
    pub fn partition_count(&self) -> u32 {
        self.partitions.unwrap_or(1).clamp(1, MAX_STREAM_PARTITIONS)
    }

    /// Where the records this trigger gives up on go (`maxAttempts`).
    pub fn dead_stream(&self) -> String {
        format!("{}.dead", self.name)
    }

    /// `retention.maxAge` in milliseconds, when it is set and parses.
    pub fn max_age_ms(&self) -> Option<u64> {
        let age = self.retention.as_ref()?.max_age.as_deref()?;
        parse_duration_ms(age).ok()
    }

    /// What `blokctl check` refuses in this trigger.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let named = |s: &str| {
            !s.trim().is_empty()
                && s.len() <= 200
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        if !named(&self.name) {
            problems.push(format!(
                "\"{}\" cannot be a stream name. Use letters, digits, \"-\", \"_\" and \".\".",
                self.name
            ));
        }
        if !named(&self.group) {
            problems.push(format!(
                "\"{}\" cannot be a consumer group. Use letters, digits, \"-\", \"_\" and \".\".",
                self.group
            ));
        }
        if self
            .partitions
            .is_some_and(|p| p == 0 || p > MAX_STREAM_PARTITIONS)
        {
            problems.push(format!(
                "A stream has 1 to {MAX_STREAM_PARTITIONS} partitions."
            ));
        }
        if self.max_attempts == Some(0) {
            problems.push("A stream's maxAttempts is at least 1.".to_owned());
        }
        let age = self.retention.as_ref().and_then(|r| r.max_age.as_deref());
        if let Some(Err(why)) = age.map(parse_duration_ms) {
            problems.push(format!("The stream's retention.maxAge: {why}"));
        }
        problems
    }
}

/// Where a new consumer group starts reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamStart {
    Earliest,
    Latest,
}

/// `trigger.stream.retention`: records older than `maxAge`, and the oldest records of a
/// partition past `maxBytes` of values, are deleted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StreamRetention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTrigger {
    /// The server that has the tool, by its name in blok.json `mcp.servers`: only that server lists
    /// and calls it. Absent, `POST /mcp` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The tool's name for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthPolicy>,
    /// Calls per caller to this tool, as on an http route (ADR 0028).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<HttpRateLimit>,
    /// The same caller with the same arguments gets the same run (its answer, never a second
    /// charge) for as long as the journal keeps it. A tool that moves money sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idempotent: bool,
    /// What a client may tell the person before the call.
    #[serde(default, skip_serializing_if = "crate::mcp::ToolAnnotations::is_empty")]
    pub annotations: crate::mcp::ToolAnnotations,
    /// The arguments' schema, shown to the agent as written: arguments it refuses never start a
    /// run, and its `default`s fill what the call left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonSchema>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trigger {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cron: Option<CronTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<crate::ChannelTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<crate::RunsTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<crate::ReleaseTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Box<McpTrigger>>,
}

/// What a step's failure, once it is final, becomes instead of the run's: a value the steps after
/// it read. The step itself then reads as one its `if` skipped, and its `onError` still runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catch {
    /// The name the error has after the step (`${refused.code}`); null when the step succeeded.
    #[serde(rename = "as")]
    pub name: String,
    /// The error codes taken so; any other one still fails the run. All of them when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codes: Option<Vec<String>>,
    /// With `each`, takes each item's failure and goes on with the others: the step's output has a
    /// null where an item failed, and the name is the list of their errors, with their `index`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub items: bool,
}

impl Catch {
    /// Whether an error with this code is taken as data.
    #[must_use]
    pub fn takes(&self, code: &str) -> bool {
        self.codes
            .as_ref()
            .is_none_or(|codes| codes.iter().any(|c| c == code))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub name: String,
    pub node: String,
    /// Turned off (BLOK-448): every run goes past it as past one its `if` leaves out, and nothing
    /// may read what it would return.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    #[serde(default, skip_serializing_if = "OrderedInputs::is_empty")]
    pub inputs: OrderedInputs,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connect: BTreeMap<String, String>,
    /// Contract handle to fields a row holds encrypted, laid over those `connect` binds (ADR 0068).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sealed: BTreeMap<String, crate::Sealed>,
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub each: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    /// On an `each`, stops before the next item once this holds: a loop (BLOK-419). It reads
    /// `${item}` and, under the step's own name, what the item just answered; an item starts only
    /// when the one before it ended, a wait inside it included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// How many times a durable run, a queue's job or a stream's record retries this step's
    /// retryable error (BLOK-377), instead of its node's contract `retries` (else 4) or the
    /// trigger's `maxAttempts`. `0` fails the run
    /// on the step's first error, so an http route answers that error at once, not 202.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// How long after the run reaches this step it should have finished (`"15m"`); a durable run
    /// past it records `deadline_missed` once, and the step's late end `deadline_resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_error: Option<Vec<Entry>>,
    /// Takes the step's failure as data and goes on (BLOK-378).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch: Option<Box<Catch>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo: Option<Vec<Entry>>,
    /// What this step's node returns here, narrower than its contract's `output` (a generic node:
    /// a query's rows, a mapped object). References to the step are checked against it, and the
    /// node's output is validated against it after the contract's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Box<JsonSchema>>,
    /// Sends the pieces its node writes (`ctx.write`) to the caller of a route with `stream`, as
    /// they come (ADR 0071).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<Box<crate::http_stream::StepStream>>,
    /// The host stores no value of this step: its output, its error's text, its lines (ADR 0083).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_store: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Branch {
    If {
        #[serde(rename = "if")]
        condition: String,
        steps: Vec<Entry>,
    },
    Else {
        #[serde(rename = "else")]
        steps: Vec<Entry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailEntry {
    pub fail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The form field the error belongs to: a page app's failed form shows the message under it
    /// (`errors.<field>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitEntry {
    /// The wait's key in the run's journal; unnamed waits use their position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub wait: WaitSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitSpec {
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// How long an `event` wait waits before `on_timeout` says what happens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(default, skip_serializing_if = "OnTimeout::is_fail")]
    pub on_timeout: OnTimeout,
}

/// What an `event` wait does when its `timeout` passes with no signal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnTimeout {
    /// The run fails with `wait_timeout`.
    #[default]
    Fail,
    /// The run goes on, and the wait's output has `timedOut: true`.
    Continue,
}

impl OnTimeout {
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde calls it with a reference.
    fn is_fail(&self) -> bool {
        *self == Self::Fail
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionEntry {
    pub transaction: String,
    pub steps: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Entry {
    Conditions { conditions: Vec<Branch> },
    Parallel { parallel: Vec<Entry> },
    Fail(FailEntry),
    Wait(WaitEntry),
    Transaction(TransactionEntry),
    Step(Step),
}

/// Canonical Blok workflow definition (data-only DAG, zero embedded code).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Trigger>,
    /// What a workflow no trigger starts takes as its `request.body`: a step, `run/start@1` or an
    /// agent that uses it as a tool gives it (BLOK-419).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Box<JsonSchema>>,
    /// What its runs are about, by name (`{ "order": "${request.body.orderId}" }`): a run is found
    /// by them (BLOK-423).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub steps: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// The headers and cookies an http route answers with besides its `result`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<HttpResponse>,
    /// How long a whole run may take; past it the run fails with `run_timeout` (BLOK-421).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<crate::run_timeout::RunTimeout>,
    /// The host stores no value of a run: not its request, its answer nor what its steps return
    /// (ADR 0083). Such a run acts at most once: a crash does not resume it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_store: bool,
    /// It runs over and over, so its runs keep no journal and the passes that find nothing new
    /// are in the history once a minute (ADR 0083).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continuous: bool,
}

impl Workflow {
    /// The request headers its triggers take a credential in (`auth.header`).
    pub fn credential_headers(&self) -> impl Iterator<Item = &String> {
        let trigger = self.trigger.as_ref();
        let http = trigger.and_then(|t| t.http.as_ref()?.auth.as_ref()?.header.as_ref());
        let mcp = trigger.and_then(|t| t.mcp.as_ref()?.auth.as_ref()?.header.as_ref());
        http.into_iter().chain(mcp)
    }
}

/// Derives the canonical workflow unit id: `workflows/<file-name>@<major>`.
pub fn workflow_id(file_stem: &str, workflow: &Workflow) -> String {
    let major = workflow
        .version
        .as_deref()
        .unwrap_or("1")
        .split('.')
        .next()
        .unwrap_or("1");
    format!("workflows/{file_stem}@{major}")
}

/// Derives the MCP tool name for a workflow (`trigger.mcp.tool` or `<file_stem>` with underscores).
pub fn tool_name(id: &str, workflow: &Workflow) -> String {
    if let Some(name) = workflow
        .trigger
        .as_ref()
        .and_then(|t| t.mcp.as_ref())
        .and_then(|m| m.tool.as_ref())
    {
        return name.clone();
    }
    let after_slash = id.split_once('/').map_or(id, |(_, rest)| rest);
    let base = after_slash.split('@').next().unwrap_or(after_slash);
    base.replace('-', "_")
}

/// The JSON Schema of what a workflow takes as its `request.body`: the one its `mcp` or `http`
/// trigger declares, its own `input`, else the fields its steps read (`shape`).
pub fn tool_input(workflow: &Workflow, shape: Option<&crate::WorkflowShape>) -> Value {
    let trigger = workflow.trigger.as_ref();
    let of_mcp = trigger.and_then(|t| t.mcp.as_ref()?.body.as_ref());
    let of_http = || trigger.and_then(|t| t.http.as_ref()?.body.as_ref());
    let own = || workflow.input.as_deref();
    let read = || shape?.request.properties.as_ref()?.get("body");
    let mut schema = of_mcp
        .or_else(of_http)
        .or_else(own)
        .or_else(read)
        .and_then(|body| serde_json::to_value(body).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if schema["type"].is_null() {
        schema["type"] = serde_json::json!("object");
    }
    schema
}

/// Parses human duration strings (`500ms`, `30s`, `5m`, `2h`, `1d`) into milliseconds.
pub fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Duration cannot be empty.".to_owned());
    }
    let (digits, mult): (&str, u64) = if let Some(n) = trimmed.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = trimmed.strip_suffix('s') {
        (n, 1_000)
    } else if let Some(n) = trimmed.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = trimmed.strip_suffix('h') {
        (n, 3_600_000)
    } else if let Some(n) = trimmed.strip_suffix('d') {
        (n, 86_400_000)
    } else {
        return Err(format!(
            "Unsupported duration \"{trimmed}\": expected suffix ms, s, m, h, or d."
        ));
    };
    let amount: u64 = digits
        .trim()
        .parse()
        .map_err(|_| format!("Invalid duration number in \"{trimmed}\"."))?;
    amount
        .checked_mul(mult)
        .ok_or_else(|| format!("Duration \"{trimmed}\" overflows u64 milliseconds."))
}

/// Parses an RFC 3339 timestamp into Unix epoch milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Result<u64, String> {
    let dt = chrono::DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|err| format!("Invalid RFC 3339 timestamp \"{raw}\": {err}"))?;
    u64::try_from(dt.timestamp_millis())
        .map_err(|_| format!("Timestamp \"{raw}\" precedes the Unix epoch."))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod stream_trigger_tests {
    use super::*;

    fn stream(v: Value) -> StreamTrigger {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_stream_trigger_reads_and_checks_its_fields() {
        let t = stream(serde_json::json!({
            "name": "orders", "group": "billing", "partitions": 4, "from": "latest",
            "retention": { "maxAge": "7d", "maxBytes": 1000 }, "compact": true
        }));
        assert_eq!(t.partition_count(), 4);
        assert_eq!(t.from, Some(StreamStart::Latest));
        assert_eq!(t.max_age_ms(), Some(7 * 86_400_000));
        assert!(t.problems().is_empty(), "{:?}", t.problems());
        let bad = stream(serde_json::json!({
            "name": "a b", "group": "", "partitions": 0, "retention": { "maxAge": "soon" },
            "maxAttempts": 0
        }));
        assert_eq!(bad.problems().len(), 5, "{:?}", bad.problems());
        assert_eq!(
            stream(serde_json::json!({ "name": "s", "group": "g" })).partition_count(),
            1
        );
    }
}
