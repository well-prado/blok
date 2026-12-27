//! The repository a deployed folder came from: github.com's by name, any other server's by address,
//! which the panel looks for among the Git connections of the project's team (CLOUD-630).

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// What a folder's `origin` puts in the request that links its project.
#[derive(Debug, Default, PartialEq)]
pub struct Checkout {
    /// `{repo, branch, root_dir}`, for a repository at github.com.
    pub git: Value,
    /// `{url, branch, root_dir}`, for any other. A field of its own: a panel that does not know it yet
    /// must never look for the same name at github.com.
    pub origin: Value,
}

/// The repository, default branch and folder of a checkout, so the panel links the project to it
/// (Vercel's Git integration): every push to that branch then deploys it.
pub fn checkout(dir: &Path) -> Checkout {
    let Some(remote) = git(dir, &["remote", "get-url", "origin"]) else {
        return Checkout::default();
    };
    let branch = git(
        dir,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .and_then(|b| b.strip_prefix("origin/").map(str::to_owned))
    .filter(|b| !b.is_empty())
    .unwrap_or_else(|| "main".to_owned());
    let root = git(dir, &["rev-parse", "--show-prefix"]).unwrap_or_default();
    let root = root.trim_end_matches('/');
    if let Some(repo) = super::cloud_api::github_repo(&remote) {
        return Checkout {
            git: json!({ "repo": repo, "branch": branch, "root_dir": root }),
            origin: Value::Null,
        };
    }
    let origin = address(&remote).map_or(
        Value::Null,
        |url| json!({ "url": url, "branch": branch, "root_dir": root }),
    );
    Checkout {
        git: Value::Null,
        origin,
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `https://host[:port]/path` or `ssh://host/path` of a remote, without its user, its password (people
/// keep tokens there) and its ssh port. None for github.com, a folder and what is no address.
fn address(remote: &str) -> Option<String> {
    let remote = remote.trim();
    let (scheme, rest) = match remote.split_once("://") {
        Some((scheme @ ("https" | "http"), rest)) => (scheme, rest),
        Some(("ssh" | "git+ssh" | "ssh+git", rest)) => ("ssh", rest),
        Some(_) => return None,
        None => return scp_like(remote),
    };
    let (server, path) = rest.split_once('/')?;
    let server = server.rsplit('@').next()?;
    let server = match (scheme, server.rsplit_once(':')) {
        ("ssh", Some((host, _))) => host,
        _ => server,
    };
    joined(scheme, server, path)
}

/// `git@host:path`. `C:\code\shop` and `../shop` are folders.
fn scp_like(remote: &str) -> Option<String> {
    let (server, path) = remote.split_once(':')?;
    let (_, host) = server.rsplit_once('@')?;
    joined("ssh", host, path.trim_start_matches('/'))
}

fn joined(scheme: &str, server: &str, path: &str) -> Option<String> {
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let host = server.split(':').next()?;
    let known = |c: char| c.is_ascii_alphanumeric() || ".-:".contains(c);
    // An `@` left in the path is a password with a `/` in it, cut in two.
    let ok =
        !host.is_empty() && !path.is_empty() && !path.contains('@') && server.chars().all(known);
    // At github.com only `owner/name` is a repository, and `github_repo` took it.
    (ok && !host.eq_ignore_ascii_case("github.com")).then(|| format!("{scheme}://{server}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_address_of_any_server() {
        for (remote, url) in [
            (
                "https://gitlab.com/acme/web/shop.git",
                "https://gitlab.com/acme/web/shop.git",
            ),
            (
                "git@gitlab.com:acme/shop.git",
                "ssh://gitlab.com/acme/shop.git",
            ),
            (
                "ssh://git@bb.example.com:7999/web/shop.git",
                "ssh://bb.example.com/web/shop.git",
            ),
            (
                "https://bb.example.com:8443/scm/~ana/shop.git/",
                "https://bb.example.com:8443/scm/~ana/shop.git",
            ),
            (
                "git@acme.ghe.com:acme/shop.git",
                "ssh://acme.ghe.com/acme/shop.git",
            ),
        ] {
            assert_eq!(address(remote).as_deref(), Some(url), "{remote}");
        }
    }

    #[test]
    fn never_sends_what_signs_in() {
        for remote in [
            "https://ana:glpat-secret@gitlab.com/acme/shop.git",
            "https://glpat-secret@gitlab.com/acme/shop.git",
            "https://ana:p@glpat-secret@gitlab.com/acme/shop.git",
            "https://gitlab.com/acme/shop.git?private_token=glpat-secret",
            "ssh://ana:glpat-secret@gitlab.com:22/acme/shop.git",
            "glpat-secret@gitlab.com:acme/shop.git",
        ] {
            let url = address(remote).unwrap_or_default();
            assert!(url.ends_with("://gitlab.com/acme/shop.git"), "{url}");
        }
    }

    #[test]
    fn a_folder_and_github_have_no_address() {
        for remote in [
            "/srv/git/shop.git",
            "../shop",
            "C:\\code\\shop",
            "file:///srv/git/shop.git",
            "https://github.com/a/b/c",
            "https://gitlab.com",
            "https:///acme/shop",
            "https://ana:half/secret@gitlab.com/acme/shop.git",
            "",
        ] {
            assert_eq!(address(remote), None, "{remote}");
        }
    }

    #[test]
    fn a_checkout_names_github_or_an_address_never_both() {
        let dir = std::env::temp_dir().join(format!("blok-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("apps/shop");
        std::fs::create_dir_all(&app).unwrap_or_else(|e| panic!("{e}"));
        assert!(git(&dir, &["init", "--quiet"]).is_some());
        assert_eq!(checkout(&app), Checkout::default());
        let remote = "https://ana:secret@gitlab.com/acme/shop.git";
        assert!(git(&dir, &["remote", "add", "origin", remote]).is_some());
        let found = checkout(&app);
        assert_eq!(found.git, Value::Null);
        assert_eq!(
            found.origin,
            json!({ "url": "https://gitlab.com/acme/shop.git", "branch": "main", "root_dir": "apps/shop" })
        );
        let github = "git@github.com:acme/shop.git";
        assert!(git(&dir, &["remote", "set-url", "origin", github]).is_some());
        let found = checkout(&app);
        assert_eq!(
            found.git,
            json!({ "repo": "acme/shop", "branch": "main", "root_dir": "apps/shop" })
        );
        assert_eq!(found.origin, Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
