//! Where a provider sends a person back after they connected an account (BLOK-414). It has no
//! session of its own: the `state` BLOK made, good once and for ten minutes, says which sign-in
//! it ends. The page it answers holds no token and runs no script.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::studio_api::v1::connections::{ConnectionsPanel, SignedIn};

/// Outside `/__blok`, which a front may refuse to visitors.
pub const CALLBACK_PATH: &str = "/.well-known/blok/oauth/callback";

pub fn router(panel: Arc<dyn ConnectionsPanel>) -> Router {
    Router::new()
        .route(CALLBACK_PATH, get(callback))
        .with_state(panel)
}

async fn callback(
    State(panel): State<Arc<dyn ConnectionsPanel>>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let portuguese = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("pt"));
    let ended = match panel.callback(&query).await {
        Ok(ended) => ended,
        Err(err) => {
            // The database is away: nothing of it is the visitor's business.
            eprintln!("blok: a sign-in could not be ended: {}", err.message);
            SignedIn {
                name: None,
                result: Err("The app could not finish it now. Start it again.".to_owned()),
                return_to: None,
            }
        }
    };
    let status = if ended.result.is_ok() {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    if let (Ok(()), Some(path)) = (&ended.result, &ended.return_to) {
        let headers = [
            (header::LOCATION, path.clone()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
        ];
        return (StatusCode::SEE_OTHER, headers).into_response();
    }
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
        // The address holds the code: it goes to no other page.
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ];
    (status, headers, page(&ended, portuguese)).into_response()
}

fn escape(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
        out
    })
}

fn page(ended: &SignedIn, portuguese: bool) -> String {
    let name = escape(ended.name.as_deref().unwrap_or(""));
    let (lang, title, text) = match (&ended.result, portuguese) {
        (Ok(()), true) => (
            "pt-BR",
            format!("Conta {name} conectada"),
            "Pode fechar esta janela.".to_owned(),
        ),
        (Ok(()), false) => (
            "en",
            format!("Account {name} connected"),
            "You can close this window.".to_owned(),
        ),
        (Err(why), true) => ("pt-BR", format!("Conta {name} não conectada"), escape(why)),
        (Err(why), false) => ("en", format!("Account {name} not connected"), escape(why)),
    };
    format!(
        "<!doctype html><html lang=\"{lang}\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title><style>body{{font:16px/1.5 system-ui,sans-serif;max-width:32rem;margin:20vh auto;padding:0 1.5rem;color-scheme:light dark}}h1{{font-size:1.25rem}}</style><h1>{title}</h1><p>{text}</p></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_provider_says_is_text_on_the_page() {
        let ended = SignedIn {
            name: Some("gmail".to_owned()),
            result: Err("<script>alert(1)</script>".to_owned()),
            return_to: None,
        };
        let html = page(&ended, false);
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;script&gt;"));
    }
}
