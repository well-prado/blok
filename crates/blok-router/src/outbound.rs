//! The request as an upstream gets it, kept so that it can go to another upstream when one refuses
//! the connection.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use http::header::{HOST, HeaderMap, HeaderValue};
use http::uri::PathAndQuery;
use http::{Method, Request, Uri, Version};
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Frame, Incoming, SizeHint};

use crate::headers::{Forwarded, restore_upgrade, set_forwarded, strip_hop_by_hop};
use crate::proxy::{BoxError, ProxyBody};
use crate::table::{RouteOptions, Upstream};

/// Origin-form target, HTTP/1.1, no hop-by-hop headers.
#[derive(Debug)]
pub(crate) struct Outbound {
    method: Method,
    path: PathAndQuery,
    headers: HeaderMap,
    body: SharedBody,
}

impl Outbound {
    pub(crate) fn new(
        req: Request<Incoming>,
        options: &RouteOptions,
        fwd: &Forwarded<'_>,
        upgrade: Option<HeaderValue>,
    ) -> Result<Self, http::Error> {
        let (parts, body) = req.into_parts();
        let mut headers = parts.headers;
        strip_hop_by_hop(&mut headers);
        if let Some(value) = upgrade {
            restore_upgrade(&mut headers, value);
        }
        if !headers.contains_key(HOST) {
            headers.insert(HOST, HeaderValue::from_str(fwd.host)?);
        }
        set_forwarded(&mut headers, fwd);
        let body = match options.max_request_body {
            Some(max) => Limited::new(body, usize::try_from(max).unwrap_or(usize::MAX)).boxed(),
            None => body.map_err(BoxError::from).boxed(),
        };
        let path = parts.uri.path_and_query().cloned();
        Ok(Self {
            method: parts.method,
            path: path.unwrap_or_else(|| PathAndQuery::from_static("/")),
            headers,
            body: SharedBody(Arc::new(Mutex::new(body))),
        })
    }

    /// The request for `upstream`. With `again`, what a second call needs is kept; the body is the
    /// same one, so that call is only right while no upstream has read from it.
    pub(crate) fn request(
        &mut self,
        upstream: &Upstream,
        again: bool,
    ) -> Result<Request<ProxyBody>, http::Error> {
        let uri = Uri::builder()
            .scheme("http")
            .authority(upstream.authority().clone())
            .path_and_query(self.path.clone())
            .build()?;
        let mut request = Request::new(self.body.clone().boxed());
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = uri;
        *request.version_mut() = Version::HTTP_11;
        *request.headers_mut() = if again {
            self.headers.clone()
        } else {
            std::mem::take(&mut self.headers)
        };
        Ok(request)
    }
}

/// A body handed to one upstream at a time: the client drops the request it could not send, and the
/// body is still here.
#[derive(Debug, Clone)]
struct SharedBody(Arc<Mutex<ProxyBody>>);

impl SharedBody {
    fn with<T>(&self, f: impl FnOnce(&mut ProxyBody) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Body for SharedBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        self.with(|body| Pin::new(body).poll_frame(cx))
    }

    fn is_end_stream(&self) -> bool {
        self.with(|body| body.is_end_stream())
    }

    fn size_hint(&self) -> SizeHint {
        self.with(|body| body.size_hint())
    }
}
