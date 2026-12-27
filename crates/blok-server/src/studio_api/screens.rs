//! Studio's screens at `/__blok/studio` (BLOK-433): the files packed in the binary, or a build in a
//! folder (`--studio-dir`). They hold nothing of the app, so they are served without a sign-in:
//! the page asks for it.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use super::StudioState;
use super::static_ui::{
    cache_control_for, etag_of, if_none_match, mime_for_path, resolve_contained_file,
    sanitize_rel_path,
};
use super::v1::files::{files, may_act};

/// Where the screens answer.
pub const HOME: &str = "/__blok/studio";

/// The policy of a page that only `framer` may put in a frame. Every script, style, font and picture
/// comes with the page. Styles may be inline: the canvas places its blocks with them.
pub(crate) fn framed_by(framer: &str) -> Result<HeaderValue, header::InvalidHeaderValue> {
    HeaderValue::from_str(&format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; \
         base-uri 'self'; form-action 'self'; frame-ancestors {framer}"
    ))
}

const NO_SCREENS: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
    <title>BLOK Studio</title></head><body><h1>This blokctl was built without Studio's screens</h1>\
    <p>Install a <a href=\"https://github.com/well-prado/blok/releases\">released blokctl</a>, which \
    brings them, or build them in <code>apps/studio</code> with <code>bun run build</code> and start \
    again with <code>--studio-dir apps/studio/dist</code>.</p>\
    <p>The API answers at <a href=\"/__blok/api/v1\"><code>/__blok/api/v1</code></a>.</p></body></html>";

/// The screens' files packed in the binary: their names from the root, with `/`, and their gzip.
pub type Packed = &'static [(&'static str, &'static [u8])];

#[derive(Debug, Clone)]
pub enum Screens {
    Packed(Packed),
    Folder(PathBuf),
}

impl Default for Screens {
    fn default() -> Self {
        Self::Packed(&[])
    }
}

/// A file as it is sent.
struct Found {
    bytes: Body,
    etag: String,
    gzip: bool,
}

impl Screens {
    async fn find(&self, rel: &Path, takes_gzip: bool) -> Option<Found> {
        match self {
            Self::Packed(files) => {
                let name = rel.to_str()?.replace('\\', "/");
                let (_, packed) = files.iter().find(|(file, _)| *file == name)?;
                let etag = etag_of(packed);
                let bytes = if takes_gzip {
                    Body::from(*packed)
                } else {
                    Body::from(unpack(packed)?)
                };
                Some(Found {
                    bytes,
                    etag,
                    gzip: takes_gzip,
                })
            }
            Self::Folder(dir) => {
                let path = resolve_contained_file(dir.clone(), rel.to_path_buf()).await?;
                let read = tokio::task::spawn_blocking(move || std::fs::read(path));
                let bytes = read.await.ok()?.ok()?;
                Some(Found {
                    etag: etag_of(&bytes),
                    bytes: Body::from(bytes),
                    gzip: false,
                })
            }
        }
    }
}

impl Screens {
    /// The file at `path`, under the rules of `policy`.
    pub(crate) async fn answer(
        &self,
        path: &str,
        headers: &HeaderMap,
        policy: &HeaderValue,
    ) -> Response {
        let rel = path.strip_prefix(HOME).unwrap_or_default();
        let Some(rel) = sanitize_rel_path(rel.trim_start_matches('/')) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let gzip = takes_gzip(headers);
        let index = Path::new("index.html");
        if !rel.as_os_str().is_empty() {
            if let Some(found) = self.find(&rel, gzip).await {
                return send(&rel, found, headers, policy);
            }
            if rel.starts_with("assets") {
                return StatusCode::NOT_FOUND.into_response();
            }
        }
        match self.find(index, gzip).await {
            Some(found) => send(index, found, headers, policy),
            None => page(NO_SCREENS),
        }
    }
}

fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut gzip = flate2::read::GzDecoder::new(packed);
    gzip.read_to_end(&mut bytes).ok().map(|_| bytes)
}

pub fn router() -> Router<StudioState> {
    let home = || async { Redirect::temporary(HOME) };
    Router::new()
        .route("/__blok", get(home))
        .route("/__blok/", get(home))
        .route(HOME, get(serve))
        .route("/__blok/studio/", get(serve))
        .route("/__blok/studio/*path", get(serve))
        .route("/__blok/open", post(ticket))
        .route("/__blok/open/:ticket", get(open))
}

/// A ticket for a browser this machine is about to open.
async fn ticket(State(state): State<StudioState>, headers: HeaderMap) -> Response {
    let made = may_act(&state, &headers).and_then(|()| Ok(files(&state)?.ticket()?));
    match made {
        Ok(ticket) => Json(json!({ "ticket": ticket })).into_response(),
        Err(refused) => refused.into_response(),
    }
}

/// Studio with its key, for whoever brings a ticket; without one, or with a used one, Studio as
/// anybody sees it. The key goes behind the `#`, which no server is sent.
async fn open(State(state): State<StudioState>, UrlPath(ticket): UrlPath<String>) -> Response {
    let key = state.files.as_ref().and_then(|files| files.redeem(&ticket));
    let to = key.map_or_else(|| HOME.to_owned(), |key| format!("{HOME}#key={key}"));
    ([(header::CACHE_CONTROL, "no-store")], Redirect::to(&to)).into_response()
}

/// The file at that path. A path with no file is a page of Studio's own, which its script draws:
/// it gets `index.html`, except under `assets/`, where a missing file is a 404. The path is taken as
/// it was sent: no file of a build needs an encoded name.
async fn serve(State(state): State<StudioState>, uri: Uri, headers: HeaderMap) -> Response {
    match framed_by("'self'") {
        Ok(policy) => state.screens.answer(uri.path(), &headers, &policy).await,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn page(html: &'static str) -> Response {
    let kind = [(header::CONTENT_TYPE, "text/html; charset=utf-8")];
    (StatusCode::NOT_FOUND, kind, html).into_response()
}

fn send(file: &Path, found: Found, asked: &HeaderMap, policy: &HeaderValue) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, cache_control_for(file));
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if let Ok(etag) = HeaderValue::from_str(&found.etag) {
        headers.insert(header::ETAG, etag);
    }
    // Also with a 304, whose headers take the place of the ones the browser kept.
    headers.insert(header::CONTENT_SECURITY_POLICY, policy.clone());
    if if_none_match(asked, &found.etag) {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let kind = HeaderValue::from_static(mime_for_path(file));
    headers.insert(header::CONTENT_TYPE, kind);
    if found.gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    let fixed = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    for (name, value) in fixed {
        headers.insert(name, HeaderValue::from_static(value));
    }
    (headers, found.bytes).into_response()
}

/// Whether the client takes gzip: `gzip` in `Accept-Encoding`, not with `q=0`.
fn takes_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|coding| {
            let (name, weight) = coding.split_once(';').unwrap_or((coding, ""));
            let refused = weight.trim().strip_prefix("q=").map(str::trim);
            let refused = refused.and_then(|q| q.parse::<f32>().ok());
            name.trim().eq_ignore_ascii_case("gzip") && refused.is_none_or(|q| q > 0.0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_goes_only_to_who_takes_it() {
        let asks = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
            takes_gzip(&headers)
        };
        assert!(asks("gzip, deflate, br") && asks("br;q=1.0, gzip;q=0.8"));
        assert!(!asks("br") && !asks("gzip;q=0") && !takes_gzip(&HeaderMap::new()));
    }
}
