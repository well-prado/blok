//! Certificate authorities beyond the ones built in (BLOK-380): a company's own, or the one of a
//! simulated provider. They come from the files the rest of the world already names, so a Bun or
//! Node.js handler of the same app and `http/request@1` trust the same services.

use std::sync::LazyLock;

use reqwest::{Certificate, ClientBuilder};

/// Files in PEM, each with one or more authorities. They add to the built-in ones.
const FILES: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"];

static EXTRA: LazyLock<Vec<Certificate>> = LazyLock::new(|| {
    let mut roots = Vec::new();
    for name in FILES {
        let Ok(path) = std::env::var(name) else {
            continue;
        };
        if path.trim().is_empty() {
            continue;
        }
        match read(&path) {
            Ok(found) => roots.extend(found),
            Err(why) => eprintln!("blok: {name} ({path}) adds no certificate authority: {why}"),
        }
    }
    roots
});

/// `builder`, which also trusts the authorities of `NODE_EXTRA_CA_CERTS` and `SSL_CERT_FILE`.
pub fn with_extra_roots(builder: ClientBuilder) -> ClientBuilder {
    trusting(builder, &EXTRA)
}

/// `builder`, which also trusts the authorities in `pem`; `None` when none of it can be read.
pub fn with_authority(builder: ClientBuilder, pem: &str) -> Option<ClientBuilder> {
    let found = usable(Certificate::from_pem_bundle(pem.as_bytes()).ok()?);
    (!found.is_empty()).then(|| trusting(builder, &found))
}

fn trusting(builder: ClientBuilder, roots: &[Certificate]) -> ClientBuilder {
    roots
        .iter()
        .cloned()
        .fold(builder, ClientBuilder::add_root_certificate)
}

fn read(path: &str) -> Result<Vec<Certificate>, String> {
    let pem = std::fs::read(path).map_err(|e| e.to_string())?;
    let found = usable(Certificate::from_pem_bundle(&pem).map_err(|e| e.to_string())?);
    if found.is_empty() {
        return Err("it holds no certificate in PEM that can be read".to_owned());
    }
    Ok(found)
}

/// The certificates a client can be built with: one that cannot would fail the whole client.
fn usable(found: Vec<Certificate>) -> Vec<Certificate> {
    let builds = |roots: &[Certificate]| {
        let bare = reqwest::Client::builder().tls_built_in_root_certs(false);
        trusting(bare, roots).build().is_ok()
    };
    if builds(&found) {
        return found;
    }
    found
        .into_iter()
        .filter(|one| builds(std::slice::from_ref(one)))
        .collect()
}

/// What to add to the words of a failed call when the server's certificate is why.
pub(crate) fn advice(why: &str) -> Option<&'static str> {
    why.contains("UnknownIssuer").then_some(
        "the server's certificate is not trusted: no known authority signed it. Name the file of its authority (PEM) in NODE_EXTRA_CA_CERTS or SSL_CERT_FILE",
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_a_certificate_says_so() {
        let path = std::env::temp_dir().join(format!("blok-no-ca-{}.pem", std::process::id()));
        std::fs::write(&path, "not a certificate").unwrap();
        let why = read(path.to_str().unwrap()).unwrap_err();
        assert!(why.contains("no certificate"), "{why}");
        assert!(read("/nowhere/ca.pem").is_err());
    }
}
