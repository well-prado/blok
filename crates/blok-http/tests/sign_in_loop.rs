//! BLOK-249: a page and a sign-in page that keep sending the browser to each other stop after a
//! few trips, with a way out for the visitor and the reason in the log.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use blok_engine::{Engine, EngineBuilder, Logger};
use blok_http::jwt::JwtAuthenticator;
use blok_http::{
    AnswerOptions, Authenticator, HeaderValue, HttpAnswer, HttpBinding, HttpRequest, Inertia,
    answer, http_binding, sign_jwt_hs256,
};
use serde_json::json;

const HOST_KEY: &[u8] = b"the-key-the-host-checks-with-0123456789";
const APP_KEY: &[u8] = b"another-key-the-app-signs-with-012345678";

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Logger for Lines {
    fn info(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

/// A browser on one app: its cookies, and the two pages.
struct Browser {
    engine: Engine,
    home: HttpBinding,
    login: HttpBinding,
    options: AnswerOptions,
    log: Arc<Lines>,
    cookies: BTreeMap<String, String>,
}

impl Browser {
    fn new(setup: Inertia) -> Self {
        let page = |path: &str, auth: &str, component: &str| {
            serde_json::from_value(json!({
                "name": "page", "version": "1.0.0",
                "trigger": { "http": { "method": "GET", "path": path, "auth": { "mode": auth } } },
                "steps": [{ "name": "props", "node": "data/map@1", "inputs": { "ok": true } }],
                "result": "${props}", "response": { "page": component }
            }))
            .unwrap()
        };
        let (home, login) = (
            page("/", "required", "Home"),
            page("/login", "public", "Login"),
        );
        let bind = |id: &str, wf| http_binding(id, wf, &BTreeMap::new()).unwrap().unwrap();
        let (bound_home, bound_login) = (bind("home@1", &home), bind("login@1", &login));
        let (engine, _) = EngineBuilder::new()
            .workflow("home@1", home)
            .workflow("login@1", login)
            .build()
            .unwrap();
        let log = Arc::new(Lines::default());
        Self {
            engine,
            home: bound_home,
            login: bound_login,
            options: AnswerOptions {
                log: Arc::clone(&log) as Arc<dyn Logger>,
                authenticate: Some(
                    Arc::new(JwtAuthenticator::new(HOST_KEY)) as Arc<dyn Authenticator>
                ),
                inertia: Some(Arc::new(
                    setup.with_login(Some("/login".to_owned())).unwrap(),
                )),
                ..AnswerOptions::default()
            },
            log,
            cookies: BTreeMap::new(),
        }
    }

    async fn get(&mut self, path: &str) -> HttpAnswer {
        let jar: Vec<String> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let request = HttpRequest {
            method: "GET".to_owned(),
            headers: [("cookie".to_owned(), HeaderValue::Single(jar.join("; ")))].into(),
            ..HttpRequest::default()
        };
        self.options.url = Some(path.to_owned());
        let binding = if path == "/" { &self.home } else { &self.login };
        let ans = answer(binding, &self.engine, &request, &self.options).await;
        for (_, line) in ans.headers.iter().filter(|(k, _)| k == "Set-Cookie") {
            let (name, value) = line.split(';').next().unwrap().split_once('=').unwrap();
            if line.contains("Max-Age=0") {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        ans
    }

    /// What a sign-in page that renews by itself does: a new session, signed with `key`.
    fn renew(&mut self, key: &[u8]) {
        let token = sign_jwt_hs256(key, &json!({ "sub": "usr_1" }));
        self.cookies.insert("blok_session".to_owned(), token);
    }

    /// Goes to `/`, and at each trip to the sign-in page renews and goes back, as the loop did.
    async fn follow(&mut self, key: &[u8]) -> (u32, HttpAnswer) {
        for trips in 0..50 {
            let ans = self.get("/").await;
            if ans.status != 302 {
                return (trips, ans);
            }
            assert_eq!(self.get("/login").await.status, 200);
            self.renew(key);
        }
        panic!("still going back and forth after 50 trips");
    }
}

fn html(ans: &HttpAnswer) -> String {
    String::from_utf8(ans.raw_body.clone().unwrap()).unwrap()
}

#[tokio::test]
async fn a_session_the_host_always_refuses_stops_the_loop_and_says_why() {
    let mut browser = Browser::new(Inertia::default());
    let (trips, ans) = browser.follow(APP_KEY).await;
    assert_eq!((trips, ans.status), (5, 401));
    let page = html(&ans);
    assert!(page.contains("<a href=\"/login\">Sign in</a>"), "{page}");
    let log = browser.log.0.lock().unwrap().join("\n");
    assert!(log.contains("sign-in loop stopped: / and /login"), "{log}");
    assert!(log.contains("neither BLOK_JWT_SECRET nor"), "{log}");
    assert!(!log.contains("eyJ"), "a token is never logged: {log}");
    // The way out works at once: the sign-in page opens, and a good session gets in.
    assert_eq!(browser.get("/login").await.status, 200);
    let (trips, ans) = browser.follow(HOST_KEY).await;
    assert_eq!((trips, ans.status), (1, 200));
}

#[tokio::test]
async fn the_error_page_of_the_app_gets_the_way_out_too() {
    let setup = Inertia::default()
        .with_error_page(Some("Errors/Show".to_owned()))
        .unwrap();
    let (_, ans) = Browser::new(setup).follow(APP_KEY).await;
    let page = html(&ans);
    assert_eq!(ans.status, 401);
    assert!(
        page.contains("sign_in_loop") && page.contains(r#""login":"\/login""#),
        "{page}"
    );
}

#[tokio::test]
async fn the_sign_in_page_knows_a_refused_session_from_an_expired_one() {
    for (key, exp, want) in [
        (APP_KEY, 4_000_000_000_u64, json!({ "session": "refused" })),
        (HOST_KEY, 1_000, json!({ "session": "expired" })),
    ] {
        let mut browser = Browser::new(Inertia::default());
        let token = sign_jwt_hs256(key, &json!({ "sub": "usr_1", "exp": exp }));
        browser.cookies.insert("blok_session".to_owned(), token);
        assert_eq!(browser.get("/").await.status, 302);
        let page = html(&browser.get("/login").await);
        assert!(page.contains(&format!("\"flash\":{want}")), "{page}");
    }
    // No session at all: nothing to say.
    let mut browser = Browser::new(Inertia::default());
    assert_eq!(browser.get("/").await.status, 302);
    let page = html(&browser.get("/login").await);
    assert!(!page.contains("\"session\""), "{page}");
}
