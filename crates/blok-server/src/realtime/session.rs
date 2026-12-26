//! The token a realtime connection signed in with, watched while the connection stays open: once it
//! is revoked (`jwt/revoke@1`: a sign-out, a new password) the connection ends (BLOK-470).

use std::sync::Arc;
use std::time::Duration;

use blok_domain::Principal;
use blok_engine::revoked_token_key;
use blok_http::Authenticator;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::{self, Receiver};
use tokio::time::{Instant, sleep_until};

use super::RealtimeHub;

/// How often a connection looks its token up itself, for a revocation it was not told of: the
/// replica that wrote it died first, or this one had lost its `LISTEN`.
const LOOK_EVERY: Duration = Duration::from_mins(1);
/// Revocations a connection may fall behind before it looks its token up instead.
const BACKLOG: usize = 64;

/// Tells this replica's connections which token was revoked.
#[derive(Debug)]
pub(super) struct Revoked(broadcast::Sender<Arc<str>>);

impl Default for Revoked {
    fn default() -> Self {
        Self(broadcast::channel(BACKLOG).0)
    }
}

impl Revoked {
    /// Answers how many connections heard it.
    pub(super) fn tell(&self, key: &Value) -> usize {
        let key = key.as_str().map(Arc::from);
        key.map_or(0, |key| self.0.send(key).unwrap_or(0))
    }
}

/// One connection's sign-in.
pub(super) struct Session {
    /// `None` for a caller no token signed in: nothing ends it.
    token: Option<Token>,
}

struct Token {
    key: String,
    principal: Principal,
    authenticator: Arc<dyn Authenticator>,
    told: Receiver<Arc<str>>,
    look_at: Instant,
}

impl Session {
    pub(super) fn new(
        hub: &RealtimeHub,
        authenticator: Option<&Arc<dyn Authenticator>>,
        principal: Option<Principal>,
    ) -> Self {
        let signed_in = authenticator.zip(principal.filter(|p| !p.claims.is_empty()));
        let token = signed_in.map(|(authenticator, principal)| Token {
            key: revoked_token_key(&principal.claims),
            principal,
            authenticator: Arc::clone(authenticator),
            told: hub.revoked.0.subscribe(),
            // At once: it may have been revoked between the sign-in and this.
            look_at: Instant::now(),
        });
        Self { token }
    }

    /// Ends once its token is revoked. Nothing is lost when the call is given up on and made again.
    pub(super) async fn ended(&mut self) {
        let Some(token) = &mut self.token else {
            return std::future::pending().await;
        };
        loop {
            tokio::select! {
                told = token.told.recv() => match told {
                    Ok(key) if *key == *token.key => return,
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => token.look_at = Instant::now(),
                    Err(RecvError::Closed) => return std::future::pending().await,
                },
                () = sleep_until(token.look_at) => {
                    if token.authenticator.revoked(&token.principal).await {
                        return;
                    }
                    token.look_at = Instant::now() + LOOK_EVERY;
                }
            }
        }
    }
}
