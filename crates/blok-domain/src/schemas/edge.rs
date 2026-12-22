//! The v1 schema of `edge.json` (`blokctl edge --config edge.json`, plan P1-7) and of the
//! `"edge"` section of `blok.json`, which share their certificate, ACME and static parts.

use serde_json::{Value, json};

use super::{closed, document, duration, schema_key, string, strings};

/// The v1 `edge.json` schema.
pub fn edge_v1() -> Value {
    let mut doc = document(
        "edge",
        "BLOK edge configuration (edge.json), schema v1",
        "What blokctl edge serves: its listeners, the apps it routes to by host, their \
         certificates and ACME. The file is watched: a valid edit is swapped in without a \
         restart, an invalid one is refused and the current configuration kept.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("required".to_owned(), json!(["routes"]));
    doc.insert("additionalProperties".to_owned(), json!(false));
    doc.insert(
        "properties".to_owned(),
        json!({
            "$schema": schema_key(),
            "listen": closed(
                "Where the edge listens (host:port each). Absent: https on 0.0.0.0:443 and http on 0.0.0.0:80. Listeners are shared with SO_REUSEPORT, so the next version of the edge starts on the same ports while this one drains.",
                json!({
                    "https": string("The TLS listener, certificates chosen by SNI."),
                    "http": string("The plain listener: redirects to https (308) when there is an https listener, except /.well-known/acme-challenge/; proxies when there is none, and a route with redirectHttp false."),
                    "admin": string("The operator endpoint (GET /status, GET /load, POST /reload): unix:<socket> (relative to this file, opened by its owner only), or host:port on loopback, unless BLOK_EDGE_ADMIN_TOKEN is set (then a bearer token is required).")
                }),
                &[],
            ),
            "routes": { "type": "array", "items": route(), "description": "The apps the edge serves, each by its hostnames. An empty list answers 421 to every host." },
            "certs": certs(),
            "skipBadCerts": { "type": "boolean", "description": "Leaves out a certificate that fails its checks, or whose files are missing, and serves the rest, instead of refusing the file (false when absent). A host left with no certificate is proxied on the http listener, not redirected; of two certificates for one host, the one that expires last is served. GET /status lists what was left out." },
            "acme": acme(),
            "challenges": challenges(),
            "drainTimeout": duration("How long a stopping edge (SIGTERM) lets requests in flight finish: 30s when absent."),
            "responseTimeout": duration("Longest wait for an app to start its answer, then 504: 1m when absent. A body being streamed has no limit. Changes on the next start."),
            "trustedProxies": strings("Addresses of load balancers in front of the edge whose X-Forwarded-For chain is kept.")
        }),
    );
    Value::Object(doc)
}

fn route() -> Value {
    closed(
        "One app: the hostnames it answers and where its requests go.",
        json!({
            "hosts": strings("Hostnames routed to this app (exact names)."),
            "upstreams": strings("The app's listeners as host:port, used in round robin; one that refuses connections is skipped for a while and its request goes to the next. An empty list is an app with nothing running: 503."),
            "static": static_files(),
            "maxRequestBody": max_body(),
            "compress": compress(),
            "redirectHttp": { "type": "boolean", "description": "Whether the plain listener sends this app to https (true when absent). false proxies it, for a host that has no certificate yet." },
            "retryFor": duration("How long a request keeps trying when every upstream refuses the connection, as while an app starts again: one round and then 502 when absent.")
        }),
        &["hosts"],
    )
}

fn challenges() -> Value {
    let challenge = closed(
        "One pending challenge.",
        json!({
            "token": string("The token the CA asks for."),
            "keyAuthorization": string("The answer: the token, a dot and the account key's thumbprint.")
        }),
        &["token", "keyAuthorization"],
    );
    json!({ "type": "array", "items": challenge, "description": "HTTP-01 answers for certificates something else is issuing (BLOK Cloud's control plane), given on the http listener before any route. Not together with acme, which answers its own." })
}

pub(crate) fn static_files() -> Value {
    closed(
        "A folder whose files a GET or HEAD gets before the upstreams (a path naming no file goes upstream; with no upstream, 404). Hidden files are never served.",
        json!({ "dir": string("The folder, relative to the file that names it.") }),
        &["dir"],
    )
}

pub(crate) fn max_body() -> Value {
    json!({ "type": "integer", "minimum": 0, "description": "Largest request body in bytes: a larger one gets 413." })
}

fn compress() -> Value {
    json!({ "type": "boolean", "description": "gzip or brotli by Accept-Encoding for text-like responses of 512 bytes or more, from the folder and from the upstreams (true when absent). Never one already encoded, text/event-stream, a 206 or Cache-Control: no-transform." })
}

pub(crate) fn certs() -> Value {
    let cert = closed(
        "A certificate and its key from files, checked before it is served (key matches, names cover the hosts, valid now, for server authentication, chain complete).",
        json!({
            "cert": string("The PEM chain, leaf first (fullchain.pem), relative to the file that names it."),
            "key": string("The PEM private key; readable by its owner only (0600)."),
            "hosts": strings("The hostnames it is served for: the certificate's own DNS names when absent.")
        }),
        &["cert", "key"],
    );
    json!({ "type": "array", "items": cert, "description": "Certificates from files; the edge reloads them when they change." })
}

pub(crate) fn acme() -> Value {
    closed(
        "Certificates issued and renewed by an ACME CA for the hosts no file certificate covers (HTTP-01 on the http listener).",
        json!({
            "email": string("The account's contact email."),
            "directory": string("The CA's directory URL: Let's Encrypt's production one when absent."),
            "storage": string("Where the account key and issued certificates are kept (written and fsynced before use, keys 0600): .blok/edge/acme when absent, relative to the working directory."),
            "caRoots": string("A PEM file of extra roots trusted for the CA's own HTTPS (a test CA such as Pebble).")
        }),
        &["email"],
    )
}

/// The `"edge"` section of `blok.json`.
pub(crate) fn project_edge() -> Value {
    closed(
        "BLOK's edge in front of this app (plan P1-7): blokctl serve listens on :443 and :80 for these domains, terminates TLS and proxies to the app's own listener on loopback; :80 redirects to https except /.well-known/acme-challenge/. Studio shows it at /__blok/api/edge.",
        json!({
            "domains": strings("The hostnames the app answers. Required unless behindProxy is true."),
            "behindProxy": { "type": "boolean", "description": "The app runs behind a proxy that terminates TLS and sets X-Forwarded-* (BLOK Cloud, a load balancer): the edge listens on serve's own host and port, over plain HTTP, for every host, and the app moves to a free loopback port. Only static, maxRequestBody, compress and drainTimeout go with it." },
            "listen": string("The address the edge listens on (0.0.0.0 when absent)."),
            "httpsPort": { "type": "integer", "minimum": 0, "maximum": 65535, "description": "The TLS port (443 when absent)." },
            "httpPort": { "type": "integer", "minimum": 0, "maximum": 65535, "description": "The plain port that redirects to https (80 when absent)." },
            "certs": certs(),
            "acme": acme(),
            "static": static_files(),
            "maxRequestBody": max_body(),
            "compress": compress(),
            "drainTimeout": duration("How long a stopping edge lets requests in flight finish: 30s when absent.")
        }),
        &[],
    )
}
