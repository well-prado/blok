//! Where a provider sends a person back after they connected an account (BLOK-414). It has no
//! session of its own: the `state` BLOK made, good once and for ten minutes, says which sign-in
//! it ends. The page it answers holds no token and runs no script.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::studio_api::v1::connections::{Choosing, ConnectionsPanel, SignedIn};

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
                choose: None,
            }
        }
    };
    let status = if ended.result.is_ok() {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    if let (Ok(()), Some(path), None) = (&ended.result, &ended.return_to, &ended.choose) {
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

/// A button for each option. A form with GET: under `no-referrer` a POST would come from no
/// origin, which a page app refuses; the state in the address is worth nothing after it.
fn buttons(choosing: &Choosing) -> String {
    let mut out = format!(
        "<form action=\"{CALLBACK_PATH}\"><input type=\"hidden\" name=\"state\" value=\"{}\">",
        escape(&choosing.state)
    );
    for (place, label) in choosing.options.iter().enumerate() {
        let label = escape(label);
        let _ = write!(
            out,
            "<button name=\"choice\" value=\"{place}\">{label}</button>"
        );
    }
    out.push_str("</form>");
    out
}

fn page(ended: &SignedIn, portuguese: bool) -> String {
    let name = escape(ended.name.as_deref().unwrap_or(""));
    if let Some(choosing) = &ended.choose {
        let (lang, title, text) = if portuguese {
            ("pt-BR", "Escolha qual conectar", "Vai para a conta")
        } else {
            ("en", "Choose which one to connect", "It goes to account")
        };
        let text = format!("{text} {name}.</p>{}<p>", buttons(choosing));
        return html(lang, title, &text);
    }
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
    html(lang, &title, &text)
}

fn html(lang: &str, title: &str, text: &str) -> String {
    format!(
        "<!doctype html><html lang=\"{lang}\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title><style>body{{font:16px/1.5 system-ui,sans-serif;max-width:32rem;margin:20vh auto;padding:0 1.5rem;color-scheme:light dark}}h1{{font-size:1.25rem}}button{{display:block;width:100%;margin:.5rem 0;padding:.75rem 1rem;font:inherit;text-align:left;border:1px solid;border-radius:.5rem;background:none;color:inherit;cursor:pointer}}</style><h1>{title}</h1><p>{text}</p></html>\n"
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
            choose: None,
        };
        let html = page(&ended, false);
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn what_is_left_to_pick_is_a_button_each() {
        let ended = SignedIn {
            name: Some("page".to_owned()),
            result: Ok(()),
            return_to: None,
            choose: Some(Choosing {
                state: "s1".to_owned(),
                options: vec!["Padaria <Sol>".to_owned(), "Loja".to_owned()],
            }),
        };
        let html = page(&ended, true);
        assert!(html.contains("name=\"state\" value=\"s1\""));
        assert!(html.contains("value=\"0\">Padaria &lt;Sol&gt;</button>"));
        assert!(html.contains("value=\"1\">Loja</button>") && !html.contains("conectada"));
    }
}
