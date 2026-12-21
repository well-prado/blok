//! Optional parts of a block (`blokctl add block @blok/auth --with code,totp`, ADR 0044).
//!
//! A feature names the files of a block that are ejected only when asked for: routes a fresh app
//! should not expose before it wires them (a sign-in code needs a delivery step). The rest of the
//! block is always ejected. `upgrade block` keeps the features a project already has: a feature
//! counts as installed when the block's manifest lists any of its files.

use blok_domain::{BlokError, ErrorCategory};

use crate::layer2::{BlockFile, BlockTemplate};

/// One optional part of a block: its name and the path prefixes of its files.
#[derive(Debug, Clone, Copy)]
pub struct BlockFeature {
    pub name: &'static str,
    pub description: &'static str,
    pub paths: &'static [&'static str],
}

const AUTH_FEATURES: &[BlockFeature] = &[
    BlockFeature {
        name: "code",
        description: "login by a code sent by e-mail: POST /auth/code, POST /auth/code/verify",
        paths: &[
            "nodes/v1/auth/request-code/",
            "nodes/v1/auth/verify-code/",
            "workflows/v1/auth/code-request/",
            "workflows/v1/auth/code-verify/",
            "workflows/v1/auth/deliver-code/",
            "templates/auth/login-code.txt",
        ],
    },
    BlockFeature {
        name: "magic-link",
        description: "sign-in links: POST /auth/magic-link, POST /auth/magic-link/verify",
        paths: &[
            "nodes/v1/auth/magic-link/",
            "nodes/v1/auth/magic-link-verify/",
            "workflows/v1/auth/magic-link/",
            "workflows/v1/auth/magic-link-verify/",
            "workflows/v1/auth/deliver-link/",
            "templates/auth/magic-link.txt",
        ],
    },
    BlockFeature {
        name: "api-keys",
        description: "API keys: POST /auth/api-keys, GET /auth/api-keys, DELETE /auth/api-keys/:keyId, auth/api-key-verify@1",
        paths: &[
            "nodes/v1/auth/api-key-create/",
            "nodes/v1/auth/api-key-verify/",
            "nodes/v1/auth/api-key-revoke/",
            "workflows/v1/auth/api-key-create/",
            "workflows/v1/auth/api-key-revoke/",
            "workflows/v1/auth/api-keys/",
            "queries/auth/api-keys.sql",
        ],
    },
    BlockFeature {
        name: "totp",
        description: "two-factor sign-in with an authenticator app: POST /auth/totp/enroll, POST /auth/totp/confirm",
        paths: &[
            "nodes/v1/auth/totp-enroll/",
            "nodes/v1/auth/totp-challenge/",
            "workflows/v1/auth/totp-enroll/",
            "workflows/v1/auth/totp-confirm/",
        ],
    },
    BlockFeature {
        name: "oauth",
        description: "sign-in with an OAuth 2 / OpenID Connect provider (the oidc connection): GET /auth/oauth/start, POST /auth/oauth/callback",
        paths: &[
            "nodes/v1/auth/lib/oauth.mjs",
            "nodes/v1/auth/oauth-start/",
            "nodes/v1/auth/oauth-exchange/",
            "nodes/v1/auth/oauth-link/",
            "workflows/v1/auth/oauth-start/",
            "workflows/v1/auth/oauth-callback/",
        ],
    },
    BlockFeature {
        name: "passkeys",
        description: "passkeys (WebAuthn): POST /auth/passkeys/register/options, POST /auth/passkeys/register, POST /auth/passkeys/login/options, POST /auth/passkeys/login, GET /auth/passkeys, DELETE /auth/passkeys/:credentialId",
        paths: &[
            "nodes/v1/auth/lib/webauthn.mjs",
            "nodes/v1/auth/passkey-",
            "workflows/v1/auth/passkey-",
            "workflows/v1/auth/passkeys/",
            "queries/auth/passkeys.sql",
            "queries/auth/passkey-delete.sql",
        ],
    },
];

/// The optional parts of the block `slug` (none for most blocks).
pub fn block_features(slug: &str) -> &'static [BlockFeature] {
    match slug {
        "auth" => AUTH_FEATURES,
        _ => &[],
    }
}

fn feature_of(features: &[BlockFeature], path: &str) -> Option<&'static str> {
    features
        .iter()
        .find(|f| f.paths.iter().any(|p| path.starts_with(p)))
        .map(|f| f.name)
}

/// `template` with only the optional parts named in `with` (each name checked). The features
/// need the project database, so the `memory` adapter takes none.
pub fn with_features(
    template: &BlockTemplate,
    adapter: &str,
    with: &[String],
) -> Result<BlockTemplate, BlokError> {
    let features = block_features(&template.slug);
    for name in with {
        if !features.iter().any(|f| f.name == name) {
            let known: Vec<&str> = features.iter().map(|f| f.name).collect();
            return Err(BlokError::new(
                "unknown_block_feature",
                format!(
                    "{} has no feature \"{name}\".{}",
                    template.name,
                    if known.is_empty() {
                        String::new()
                    } else {
                        format!(" Features: {}.", known.join(", "))
                    }
                ),
                "registry.layer2",
                ErrorCategory::Validation,
            ));
        }
    }
    if adapter == "memory" && !with.is_empty() {
        return Err(BlokError::invalid_input(
            format!(
                "{}'s optional features keep their rows in the project database: add it with --db sql.",
                template.name
            ),
            "registry.layer2",
        ));
    }
    let keep = |file: &BlockFile| {
        feature_of(features, &file.relative_path).is_none_or(|f| with.iter().any(|w| w == f))
    };
    let mut selected = template.clone();
    selected.files.retain(keep);
    for files in selected.adapter_files.values_mut() {
        files.retain(keep);
    }
    Ok(selected)
}

/// The features of `slug` a project has: those with a file among `installed` (manifest paths).
pub fn installed_features<'a>(
    slug: &str,
    installed: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    let features = block_features(slug);
    let mut names: Vec<String> = Vec::new();
    for path in installed {
        if let Some(name) = feature_of(features, path)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::{block_features, installed_features, with_features};
    use crate::blocks::find_builtin_block;

    fn paths(with: &[&str]) -> Vec<String> {
        let auth = find_builtin_block("auth").unwrap();
        let with: Vec<String> = with.iter().map(|s| (*s).to_owned()).collect();
        with_features(&auth, "sql", &with)
            .unwrap()
            .files_for("sql")
            .into_iter()
            .map(|f| f.relative_path)
            .collect()
    }

    #[test]
    fn auth_ejects_its_modes_only_when_asked() {
        let base = paths(&[]);
        assert!(base.iter().any(|p| p.contains("issue-session/")));
        assert!(base.iter().any(|p| p == "migrations/blok_auth_3.sql"));
        assert!(
            !base
                .iter()
                .any(|p| p.contains("request-code") || p.contains("totp"))
        );
        let with = paths(&["code", "totp"]);
        assert!(with.iter().any(|p| p.contains("request-code/")));
        assert!(with.iter().any(|p| p.contains("totp-confirm/")));
        assert!(
            !with
                .iter()
                .any(|p| p.contains("api-key") || p.contains("magic-link"))
        );
        assert_eq!(installed_features("auth", &with), vec!["code", "totp"]);
        assert_eq!(installed_features("auth", &base), Vec::<String>::new());
    }

    #[test]
    fn oauth_and_passkeys_bring_their_module_files_and_routes_only_when_asked() {
        let base = paths(&["code"]);
        for absent in ["lib/oauth.mjs", "lib/webauthn.mjs", "oauth-", "passkey"] {
            assert!(
                !base.iter().any(|p| p.contains(absent)),
                "{absent} is ejected without its feature"
            );
        }
        assert!(base.iter().any(|p| p == "migrations/blok_auth_4.sql"));
        let oauth = paths(&["oauth"]);
        assert!(oauth.iter().any(|p| p == "nodes/v1/auth/lib/oauth.mjs"));
        assert!(oauth.iter().any(|p| p.contains("oauth-callback/")));
        assert!(!oauth.iter().any(|p| p.contains("passkey")));
        let passkeys = paths(&["passkeys"]);
        assert!(
            passkeys
                .iter()
                .any(|p| p == "nodes/v1/auth/lib/webauthn.mjs")
        );
        assert!(passkeys.iter().any(|p| p == "queries/auth/passkeys.sql"));
        assert!(!passkeys.iter().any(|p| p.contains("oauth")));
        assert_eq!(
            installed_features("auth", &paths(&["passkeys", "oauth"])),
            vec!["oauth", "passkeys"]
        );
    }

    #[test]
    fn every_auth_file_belongs_to_the_base_or_one_feature_and_every_feature_has_files() {
        let auth = find_builtin_block("auth").unwrap();
        for feature in block_features("auth") {
            for prefix in feature.paths {
                assert!(
                    auth.files
                        .iter()
                        .any(|f| f.relative_path.starts_with(prefix)),
                    "{}: {prefix} matches no file",
                    feature.name
                );
            }
        }
        let all: Vec<String> = block_features("auth")
            .iter()
            .map(|f| f.name.to_owned())
            .collect();
        assert_eq!(
            paths(&[]).len() + 10 + 10 + 13 + 8 + 12 + 21,
            paths(&all.iter().map(String::as_str).collect::<Vec<_>>()).len()
        );
    }

    #[test]
    fn unknown_features_and_features_on_memory_are_refused() {
        let auth = find_builtin_block("auth").unwrap();
        let err = with_features(&auth, "sql", &["sso".to_owned()]).unwrap_err();
        assert_eq!(err.code, "unknown_block_feature");
        assert!(with_features(&auth, "memory", &["code".to_owned()]).is_err());
        let billing = find_builtin_block("billing").unwrap();
        assert!(with_features(&billing, "sql", &["code".to_owned()]).is_err());
    }
}
