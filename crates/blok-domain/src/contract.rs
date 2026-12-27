//! Core contracts: `NodeContract`, `AuthPolicy`, `Principal`, `ConnectionRequirement`, `Span`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::CapabilityManifestV1;
use crate::ir::OrderedInputs;
use crate::property::NodeProperty;
use crate::schema::JsonSchema;

/// Distinguishes a leaf node from a workflow acting as a composable unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitKind {
    #[default]
    Node,
    Workflow,
}

/// Declarative requirement for a managed external connection (`S10`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRequirement {
    pub provider: String,
    #[serde(default)]
    pub optional: bool,
}

/// Language-neutral contract of a node (`PATTERN.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeContract {
    pub id: String,
    #[serde(default)]
    pub kind: UnitKind,
    /// What people call it, in Studio (`Charge a card`); from its id when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The name of its icon in Studio: a service (`stripe`) or a thing (`mail`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub input: JsonSchema,
    pub output: JsonSchema,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_meanings: BTreeMap<String, String>,
    /// Errors the node raises only when a step gives it one of these inputs, by code:
    /// `{ "unknown_timezone": ["timezone"] }`. `blokctl check` asks a route to map such an error
    /// only for a step that sets one of them. `"onBusy=fail"` is the input with that value, its
    /// schema's default when the step leaves it out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_inputs: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub idempotent: bool,
    /// How many times a durable run retries the step on a passing error: `0` never retries it,
    /// unset retries it up to `RUN_MAX_ATTEMPTS` attempts in all (BLOK-179). An idempotent node
    /// also retries in place this many times on `unexpected`, `timeout` and `worker_lost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// Declared errors that are passing (an outage, a rate limit): a durable run retries the step
    /// on them, with backoff, like `timeout`; every other declared error fails it at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retryable: Vec<String>,
    /// Declared errors that say the call did nothing outside (a 429, a connection never made), on
    /// every path of the handler that raises them: a start that ended with one is not counted in
    /// `ctx.stepStarts`, so a node whose receiver takes no idempotency key sends again (BLOK-259).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nothing_done: Vec<String>,
    /// Declared errors after which the step's `ctx.sql` writes are kept (ADR 0027 §6): a counted
    /// try, a session ended because its token was replayed. Any other error rolls them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keeps_writes: Vec<String>,
    /// The family interface this node provides (ADR 0045): `"email/send@1"`. `blokctl check`
    /// checks the node fits it, and blok.json `"providers"` can point a step that names the
    /// interface at this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implements: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub implemented: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, ConnectionRequirement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_manifest: Option<CapabilityManifestV1>,
    /// What the node's code may reach outside its own folder: shared project modules and
    /// third-party packages. `blokctl check` flags any other import that leaves the folder, so a
    /// node folder can be copied into another project with exactly what it lists.
    #[serde(default, skip_serializing_if = "NodeUses::is_empty")]
    pub uses: NodeUses,
    /// The shape of one piece the node hands `ctx.write` while it works (ADR 0071): a model's text
    /// as it comes. The host lends `ctx.write` only to a node that declares it, and only while a
    /// caller listens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<JsonSchema>,
    /// Claims about every call (ADR 0040), checked by `blokctl test --properties` against
    /// generated inputs: `{ "name", "holds": "sum(output.parts[*]) == input.total" }`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<NodeProperty>,
    /// A machine-checked proof of a model of the node (ADR 0043), checked by `blokctl prove`:
    /// `{ "prover": "lean", "spec": "proofs/Split.lean", "theorems": ["Split.postings_add_up"] }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<NodeProof>,
}

/// A node's proof (ADR 0043): the prover, the spec file in the node's folder, the theorems it
/// must prove, and the axioms beyond the prover's standard ones it may rest on (none by default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeProof {
    pub prover: String,
    pub spec: String,
    pub theorems: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub axioms: Vec<String>,
}

/// The provers `blokctl prove` runs.
pub const PROVERS: &[&str] = &["lean"];

impl NodeProof {
    /// What is wrong with the declaration itself, before any prover runs: an unknown prover, no
    /// theorem, or a spec outside the node's `proofs/` folder.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !PROVERS.contains(&self.prover.as_str()) {
            out.push(format!(
                "prover \"{}\" is not one of {}",
                self.prover,
                PROVERS.join(", ")
            ));
        }
        if self.theorems.is_empty() {
            out.push("it names no theorem".to_owned());
        }
        let inside = self.spec.starts_with("proofs/")
            && !self
                .spec
                .split('/')
                .any(|part| part == ".." || part.is_empty());
        if !inside {
            out.push(format!(
                "spec \"{}\" is not a file under the node's proofs/ folder",
                self.spec
            ));
        }
        out
    }
}

/// The dependencies a node (or a shared module) declares in `"uses"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeUses {
    /// Shared modules by id (`orders/lib@1`): a folder holding a `module.json` with that id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<String>,
    /// Third-party packages (npm, `PyPI`, `RubyGems`) by name, with the version range they need.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packages: BTreeMap<String, String>,
}

impl NodeUses {
    /// True when nothing is declared.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty() && self.packages.is_empty()
    }
}

const fn default_true() -> bool {
    true
}

/// The effect of a node that reads the project database and never writes it: its `ctx.sql` runs
/// read-only, so running it again changes nothing, and a run that only reads needs no journal.
pub const DB_READ: &str = "db.read";
/// The effect of a node whose `ctx.sql` writes may be lost or repeated without harm: the last write
/// wins (`last_used_at`, a view counter's cache). It gets the database as `db` does, but no journal,
/// so a route that only reads and touches never becomes a durable run (CORE-40).
pub const DB_TOUCH: &str = "db.touch";
/// The effect of a node that reads the host's key-value store and never writes it (`ctx.kv` with
/// `get` only, ADR 0050): like `db.read`, it changes nothing.
pub const KV_READ: &str = "kv.read";

/// The effect of a node that listens to a broker for a stream (`trigger.stream.source`, ADR 0061):
/// it gets `ctx.deliver`, runs outside any run, and is never a step.
pub const STREAM_SOURCE: &str = "stream.source";

/// The output field of a source that says when to call it again, in ms since 1970.
pub const NEXT_AT: &str = "nextAt";

impl NodeContract {
    /// Whether running this node can change something that must not be lost or repeated: any
    /// effect but `db.read`, `kv.read` and `db.touch` (and `stream.source`, which is no step).
    pub fn changes_state(&self) -> bool {
        self.effects
            .iter()
            .any(|e| ![DB_READ, KV_READ, DB_TOUCH, STREAM_SOURCE].contains(&e.as_str()))
    }

    /// Whether running this node leaves something behind, in the project or outside it: what
    /// [`Self::changes_state`] says, less the effects that only read an outside service
    /// (`http.read`, `network.read`; ADR 0041). A durable run keeps the answer of one: a retry may
    /// read another.
    pub fn leaves_a_change(&self) -> bool {
        self.changes_state()
            && self.effects.iter().any(|e| {
                ![DB_TOUCH, STREAM_SOURCE].contains(&e.as_str())
                    && e.rsplit_once('.').is_none_or(|(_, kind)| kind != "read")
            })
    }

    /// Whether it listens to a broker for a stream (`stream.source`).
    pub fn is_stream_source(&self) -> bool {
        self.effects.iter().any(|e| e == STREAM_SOURCE)
    }

    /// Whether it asks its service every so often instead of listening: it returns when to be
    /// called again, `nextAt` in its output (BLOK-472). The app may sleep until then.
    pub fn is_polled_source(&self) -> bool {
        let output = serde_json::to_value(&self.output).unwrap_or_default();
        self.is_stream_source() && output["properties"].get(NEXT_AT).is_some()
    }

    /// Whether its `ctx.sql` may write the project database (`db` or `db.touch`).
    pub fn writes_db(&self) -> bool {
        self.effects.iter().any(|e| e == "db" || e == DB_TOUCH)
    }

    /// Whether the host lends it the project database at all.
    pub fn uses_db(&self) -> bool {
        self.writes_db() || self.effects.iter().any(|e| e == DB_READ)
    }

    /// Creates a minimal implemented node contract with sensible defaults.
    pub fn new(id: impl Into<String>, input: JsonSchema, output: JsonSchema) -> Self {
        Self {
            id: id.into(),
            kind: UnitKind::Node,
            title: None,
            icon: None,
            description: String::new(),
            input,
            output,
            errors: Vec::new(),
            error_meanings: BTreeMap::new(),
            error_inputs: BTreeMap::new(),
            effects: Vec::new(),
            idempotent: false,
            retries: None,
            retryable: Vec::new(),
            nothing_done: Vec::new(),
            keeps_writes: Vec::new(),
            implements: None,
            timeout_ms: None,
            implemented: true,
            connections: BTreeMap::new(),
            capability_manifest: None,
            uses: NodeUses::default(),
            writes: None,
            properties: Vec::new(),
            proof: None,
        }
    }

    /// True if this error code is declared in the node's contract.
    pub fn declares_error(&self, code: &str) -> bool {
        self.errors.iter().any(|declared| declared == code)
            || self.error_meanings.contains_key(code)
    }

    /// The errors after which a start of the node leaves nothing behind (`nothingDone`). An
    /// idempotent node retries in place, where only its last try's error is known, so none count.
    pub fn settling_errors(&self) -> &[String] {
        if self.idempotent {
            &[]
        } else {
            &self.nothing_done
        }
    }

    /// Returns all declared error codes in deterministic order.
    pub fn all_error_codes(&self) -> Vec<String> {
        let mut codes: Vec<String> = self.errors.clone();
        for key in self.error_meanings.keys() {
            if !codes.contains(key) {
                codes.push(key.clone());
            }
        }
        codes
    }
}

/// Authenticated caller identity injected at the trigger boundary (never from request body).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Principal {
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Always there in `${auth}`, empty or not, so a step may require it.
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claims: BTreeMap<String, Value>,
}

impl Principal {
    /// Converts the authenticated principal into the JSON object exposed as `${auth.*}`.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn has_any_role(&self, required: &[String]) -> bool {
        required.is_empty() || required.iter().any(|role| self.roles.contains(role))
    }

    pub fn has_all_scopes(&self, required: &[String]) -> bool {
        required.iter().all(|scope| self.scopes.contains(scope))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    Required,
    Optional,
    #[default]
    Public,
}

/// The node of `auth.verify`: its id, or `{ "node", "connect", "headers", "ip" }` when it reads a secret
/// or more of the request than the credential.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "VerifierForm", into = "VerifierForm")]
pub struct Verifier {
    pub node: String,
    /// The node's connections, bound as a step's `connect` binds them.
    pub connect: BTreeMap<String, String>,
    /// The request headers it gets beside the credential, as `headers`.
    pub headers: Vec<String>,
    /// Whether it gets the caller's address beside the credential, as `ip`.
    pub ip: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum VerifierForm {
    Node(String),
    Bound(BoundVerifier),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundVerifier {
    node: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    connect: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ip: bool,
}

impl From<VerifierForm> for Verifier {
    fn from(form: VerifierForm) -> Self {
        match form {
            VerifierForm::Node(node) => Self {
                node,
                ..Self::default()
            },
            VerifierForm::Bound(BoundVerifier {
                node,
                connect,
                headers,
                ip,
            }) => Self {
                node,
                connect,
                headers,
                ip,
            },
        }
    }
}

impl From<Verifier> for VerifierForm {
    fn from(verifier: Verifier) -> Self {
        let Verifier {
            node,
            connect,
            headers,
            ip,
        } = verifier;
        if connect.is_empty() && headers.is_empty() && !ip {
            Self::Node(node)
        } else {
            Self::Bound(BoundVerifier {
                node,
                connect,
                headers,
                ip,
            })
        }
    }
}

/// Declarative authentication and authorization policy attached to an HTTP or MCP trigger.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPolicy {
    #[serde(default)]
    pub mode: AuthMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// The app's own credential check (API keys): a node called with `{ credential }`, the
    /// request's Bearer token, when the host's sign-in does not know it. Its output is the
    /// principal (`subject`, and `tenantId`, `roles`, `scopes`, `claims`), set before the run and
    /// before `rateLimit` and `idempotency`; an error it declares answers 401 with no run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<Verifier>,
    /// The request header the credential of `verify` comes in (`x-api-key`), for clients that do
    /// not send `Authorization`. A request that carries it is signed in by it alone; one without
    /// it signs in as if this were not set. No run stores its value (BLOK-303).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// The rule of blok.json `access` the caller must pass (ADR 0060). Loading the project turns
    /// it into the workflow's first step and empties this; the checker refuses one still here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
}

/// Execution telemetry span emitted for every node or workflow call (`PATTERN.md` step 8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub id: String,
    pub kind: UnitKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub ms: f64,
    pub attempts: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The call's place in its run: the step path a handler's `ctx.stepKey` carries after the
    /// run id (`charge`, `charge:validate`, `fan[1]:begin`). None for the run's own workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The `path` of the sub-workflow step this call runs inside (ADR 0035), so a trace nests it
    /// under that call even when the same workflow is called twice. None at the run's top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    /// Which branch of each `conditions` block around the step was taken, outermost first: `1`,
    /// `0.2`. Two branches may name a step alike, and `path` says the block, not the branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// Whether a step with these `inputs` can fail with `code`, by its node's `errorInputs`;
/// `sql_expect_failed` needs `expect` on any node (ADR 0027).
pub(crate) fn step_raises(
    code: &str,
    error_inputs: &BTreeMap<String, Vec<String>>,
    accepted: Option<&JsonSchema>,
    inputs: &OrderedInputs,
) -> bool {
    let Some(causes) = error_inputs.get(code) else {
        return code != "sql_expect_failed" || inputs.contains_key("expect");
    };
    causes.iter().any(|cause| {
        let Some((input, wanted)) = cause.split_once('=') else {
            return inputs.contains_key(cause);
        };
        let schema = accepted.and_then(|s| s.properties.as_ref()?.get(input));
        let given = inputs
            .iter()
            .find(|(name, _)| *name == input)
            .map(|(_, v)| v);
        match given.or_else(|| schema.and_then(|s| s.default.as_ref())) {
            // A template may read any value.
            Some(Value::String(text)) => text == wanted || text.contains("${"),
            Some(value) => serde_json::from_str::<Value>(wanted).is_ok_and(|w| w == *value),
            None => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    /// BLOK-299: a step that requires the list gets it, though nobody granted anything.
    #[test]
    fn auth_always_has_its_roles_and_scopes() {
        let ana = serde_json::json!({ "subject": "ana" });
        let ana: super::Principal = serde_json::from_value(ana).unwrap();
        let want = serde_json::json!({ "subject": "ana", "roles": [], "scopes": [] });
        assert_eq!(ana.to_json(), want);
    }

    use super::{DB_READ, DB_TOUCH, JsonSchema, KV_READ, NodeContract};

    #[test]
    fn only_db_read_leaves_state_unchanged() {
        let schema = || JsonSchema::object(BTreeMap::new(), vec![]);
        let changes = |effects: &[&str]| {
            let mut contract = NodeContract::new("n/a@1", schema(), schema());
            contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
            contract.changes_state()
        };
        assert!(!changes(&[]));
        assert!(!changes(&[DB_READ]));
        assert!(!changes(&[DB_READ, KV_READ]));
        assert!(!changes(&[DB_READ, DB_TOUCH]));
        assert!(changes(&[DB_TOUCH, "db"]));
        assert!(changes(&["kv"]));
        assert!(changes(&["db"]));
        assert!(changes(&[DB_READ, "http"]));
    }

    // BLOK-356: `blokctl test --properties` asked nodes that only read for a property.
    #[test]
    fn reading_an_outside_service_leaves_no_change() {
        let schema = || JsonSchema::object(BTreeMap::new(), vec![]);
        let leaves = |effects: &[&str]| {
            let mut contract = NodeContract::new("n/a@1", schema(), schema());
            contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
            (contract.leaves_a_change(), contract.changes_state())
        };
        assert_eq!(leaves(&["http.read"]), (false, true));
        assert_eq!(leaves(&["network.read", DB_READ, DB_TOUCH]), (false, true));
        assert_eq!(leaves(&[DB_READ]), (false, false));
        assert_eq!(leaves(&["http.read", "http"]), (true, true));
        assert_eq!(leaves(&["kv"]), (true, true));
        assert_eq!(leaves(&["db"]), (true, true));
    }
}
