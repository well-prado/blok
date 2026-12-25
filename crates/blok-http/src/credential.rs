//! `auth.verify` (CORE-48, CORE-49): the app's own credential check. A Bearer token the host's
//! sign-in does not know goes to a node of the app before the run; what it returns is the
//! principal, so `rateLimit` and `idempotency` count by it, and a refused one starts no run.

use blok_domain::{AuthPolicy, BlokError, ErrorCategory, ErrorCause, Principal, Verifier};
use blok_engine::Engine;
use serde_json::{Map, Value, json};

use crate::handler::{HttpRequest, bearer_token};
use crate::limits::{Payer, claim_of};
use crate::signature::header_first;

/// Why a request with a credential has no principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// The node refused it with an error it declares (kept with it): 401, in `optional` mode too.
    Refused(Option<ErrorCause>),
    /// The node could not tell (a crash, a timeout, a database that does not answer): 503.
    Unavailable,
}

/// The credential in the header the policy names (`auth.header`), when the request carries it: it
/// then signs the request in alone, and the host's sign-in is not asked.
pub fn header_credential<'a>(policy: &AuthPolicy, request: &'a HttpRequest) -> Option<&'a str> {
    policy.verify.as_ref()?;
    header_first(&request.headers, policy.header.as_ref()?).map(str::trim)
}

/// What the request signs in with: `auth.header`, or its Bearer token.
pub(crate) fn credential_of<'a>(policy: &AuthPolicy, request: &'a HttpRequest) -> Option<&'a str> {
    header_credential(policy, request).or_else(|| bearer_token(request))
}

/// The principal of the request's credential (`auth.header`, or its Bearer token) by the policy's
/// `verify` node, which gets `remote_ip` (the address `${request.ip}` reads) when it asks for it: `None` without `verify` or without a credential (an anonymous caller).
pub async fn verify_credential(
    policy: &AuthPolicy,
    engine: &Engine,
    request: &HttpRequest,
    remote_ip: Option<&str>,
) -> Result<Option<Principal>, CredentialError> {
    let found = verify_payer(policy, engine, request, remote_ip).await?;
    Ok(found.map(|(principal, _)| principal))
}

/// [`verify_credential`], with whose allowance the caller spends.
pub(crate) async fn verify_payer(
    policy: &AuthPolicy,
    engine: &Engine,
    request: &HttpRequest,
    remote_ip: Option<&str>,
) -> Result<Option<(Principal, Payer)>, CredentialError> {
    let (Some(verifier), Some(credential)) = (&policy.verify, credential_of(policy, request))
    else {
        return Ok(None);
    };
    let Verifier { node, connect, .. } = verifier;
    if credential.is_empty() {
        return Err(CredentialError::Refused(None));
    }
    let mut input = asked(verifier, credential, request);
    if verifier.ip {
        // Never left out: a node that allows some addresses must not take "unknown" for "any".
        let Some(ip) = remote_ip else {
            let log = engine.logger();
            log.error(&format!(
                "auth.verify {node}: the caller's address is not known"
            ));
            return Err(CredentialError::Unavailable);
        };
        input["ip"] = json!(ip);
    }
    let output = match engine.call_guard_with(node, input, connect).await {
        Ok(output) => output,
        Err(err) if refuses(&err) => {
            return Err(CredentialError::Refused(Some(ErrorCause {
                code: err.code,
                message: err.message,
            })));
        }
        Err(err) => {
            let log = engine.logger();
            log.error(&format!("auth.verify {node} failed: {}", err.code));
            return Err(CredentialError::Unavailable);
        }
    };
    let claim = claim_of(&output);
    match serde_json::from_value::<Principal>(output) {
        Ok(principal) if !principal.subject.is_empty() => {
            let payer = Payer::verified(&principal, claim);
            Ok(Some((principal, payer)))
        }
        _ => {
            let log = engine.logger();
            log.error(&format!("auth.verify {node} returned no subject"));
            Err(CredentialError::Unavailable)
        }
    }
}

/// What the node gets: the credential and, when the trigger names some, the request's `headers`
/// by their lowercase names (one the request does not carry is absent).
fn asked(verifier: &Verifier, credential: &str, request: &HttpRequest) -> Value {
    let mut input = json!({ "credential": credential });
    if !verifier.headers.is_empty() {
        let named = |name: &String| {
            let value = header_first(&request.headers, name)?;
            Some((name.to_ascii_lowercase(), json!(value)))
        };
        let headers: Map<String, Value> = verifier.headers.iter().filter_map(named).collect();
        input["headers"] = Value::Object(headers);
    }
    input
}

/// An error about the credential, not about the check itself.
const fn refuses(err: &BlokError) -> bool {
    !err.retryable
        && matches!(
            err.category,
            ErrorCategory::Data
                | ErrorCategory::Validation
                | ErrorCategory::Permission
                | ErrorCategory::NotFound
                | ErrorCategory::Conflict
        )
}
