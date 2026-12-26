//! Refuses revoked tokens (`jwt/revoke@1`): wraps the app's [`Authenticator`] and looks each
//! signed-in token up in `ctx.kv`, whose per-process cache answers a token seen before without a
//! query and is dropped on every replica when a token is revoked (ADR 0050).

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, Principal};
use blok_engine::{KvOp, KvStore, revoked_token_key};
use serde_json::Value;

use crate::handler::{Authenticator, HttpRequest};

pub struct RevocationCheck {
    inner: Arc<dyn Authenticator>,
    kv: Arc<dyn KvStore>,
}

impl std::fmt::Debug for RevocationCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevocationCheck").finish_non_exhaustive()
    }
}

impl RevocationCheck {
    pub fn new(inner: Arc<dyn Authenticator>, kv: Arc<dyn KvStore>) -> Self {
        Self { inner, kv }
    }

    async fn marked(&self, principal: &Principal) -> Result<bool, BlokError> {
        // A principal without claims came from no token (`dev:<subject>`).
        if principal.claims.is_empty() {
            return Ok(false);
        }
        let key = revoked_token_key(&principal.claims);
        let mark = self.kv.call(KvOp::Get { key, fresh: false }).await?;
        Ok(mark != Value::Null)
    }
}

#[async_trait]
impl Authenticator for RevocationCheck {
    /// Fails closed: a token that cannot be looked up signs no one in.
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        self.try_authenticate(req).await.ok().flatten()
    }

    async fn try_authenticate(&self, req: &HttpRequest) -> Result<Option<Principal>, BlokError> {
        let Some(principal) = self.inner.try_authenticate(req).await? else {
            return Ok(None);
        };
        Ok((!self.marked(&principal).await?).then_some(principal))
    }

    async fn revoked(&self, principal: &Principal) -> bool {
        self.marked(principal).await.unwrap_or(false)
    }

    async fn refusal(&self, req: &HttpRequest) -> Option<&'static str> {
        match self.inner.refusal(req).await {
            // A token good by itself was turned away here.
            None if self.inner.authenticate(req).await.is_some() => Some("revoked"),
            why => why,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use blok_domain::ErrorCategory;
    use serde_json::json;

    use super::*;
    use crate::handler::HeaderValue;
    use crate::jwt::{JwtAuthenticator, sign_jwt_hs256};

    const SECRET: &[u8] = b"a-secret-of-at-least-32-bytes-long";

    #[derive(Default)]
    struct Marks {
        keys: Mutex<BTreeSet<String>>,
        down: bool,
    }

    #[async_trait]
    impl KvStore for Marks {
        async fn call(&self, op: KvOp) -> Result<Value, BlokError> {
            if self.down {
                let category = ErrorCategory::Dependency;
                return Err(BlokError::new("kv_unavailable", "down", "kv", category));
            }
            let KvOp::Get { key, .. } = op else {
                return Ok(Value::Null);
            };
            let held = self.keys.lock().unwrap().contains(&key);
            Ok(if held { json!(true) } else { Value::Null })
        }
    }

    fn bearer(token: &str) -> HttpRequest {
        let mut req = HttpRequest::default();
        req.headers.insert(
            "authorization".into(),
            HeaderValue::Single(format!("Bearer {token}")),
        );
        req
    }

    fn check(marks: Marks) -> RevocationCheck {
        RevocationCheck::new(Arc::new(JwtAuthenticator::new(SECRET)), Arc::new(marks))
    }

    #[tokio::test]
    async fn only_the_revoked_token_is_refused() {
        for extra in [json!({ "jti": "t1" }), json!({ "kind": "api" })] {
            let mut claims = json!({ "sub": "ada", "exp": 4_000_000_000_u64 });
            let more = extra.as_object().unwrap().clone();
            claims.as_object_mut().unwrap().extend(more);
            let marks = Marks::default();
            let key = revoked_token_key(&serde_json::from_value(claims.clone()).unwrap());
            marks.keys.lock().unwrap().insert(key);
            let auth = check(marks);
            let revoked = sign_jwt_hs256(SECRET, &claims);
            let caller = auth.inner.authenticate(&bearer(&revoked)).await.unwrap();
            assert!(auth.revoked(&caller).await);
            assert!(auth.authenticate(&bearer(&revoked)).await.is_none());
            let other = sign_jwt_hs256(SECRET, &json!({ "sub": "ada", "jti": "t2" }));
            let caller = auth.authenticate(&bearer(&other)).await.unwrap();
            assert!(!auth.revoked(&caller).await);
        }
    }

    #[tokio::test]
    async fn a_store_that_is_down_signs_no_one_in() {
        let down = Marks {
            down: true,
            ..Marks::default()
        };
        let auth = check(down);
        let token = sign_jwt_hs256(SECRET, &json!({ "sub": "ada" }));
        assert!(auth.try_authenticate(&bearer(&token)).await.is_err());
        assert!(auth.authenticate(&bearer(&token)).await.is_none());
        let caller = auth.inner.authenticate(&bearer(&token)).await.unwrap();
        assert!(!auth.revoked(&caller).await, "who is in stays in");
        assert!(
            auth.try_authenticate(&bearer("junk"))
                .await
                .unwrap()
                .is_none()
        );
    }
}
