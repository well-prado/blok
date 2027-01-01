//! Optional parts of a block (`blokctl add block @blok/auth --with code,totp`, ADR 0044).
//!
//! A feature names the files of a block that are ejected only when asked for: routes a fresh app
//! should not expose before it wires them (a sign-in code needs a delivery step). The rest of the
//! block is always ejected; a file two features share comes with either. `upgrade block` keeps
//! the features a project already has: a feature counts as installed when the block's manifest
//! lists a file of its own.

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
        description: "login by a code sent by e-mail: POST /auth/code, POST /auth/code/verify (POST /auth/mfa/verify for a user with TOTP on)",
        paths: &[
            "nodes/v1/auth/request-code/",
            "nodes/v1/auth/verify-code/",
            "workflows/v1/auth/code-request/",
            "workflows/v1/auth/code-verify/",
            "workflows/v1/auth/deliver-code/",
            "templates/auth/login-code.txt",
            // The second-factor hold, shared with magic-link, oidc and passkeys: a user with TOTP
            // on finishes a code sign-in at POST /auth/mfa/verify.
            "nodes/v1/auth/mfa-pending/",
            "nodes/v1/auth/mfa-verify/",
            "workflows/v1/auth/mfa-verify/",
        ],
    },
    BlockFeature {
        name: "magic-link",
        description: "sign-in links: POST /auth/magic-link, POST /auth/magic-link/verify (POST /auth/mfa/verify for a user with TOTP on)",
        paths: &[
            "nodes/v1/auth/magic-link/",
            "nodes/v1/auth/magic-link-verify/",
            "workflows/v1/auth/magic-link/",
            "workflows/v1/auth/magic-link-verify/",
            "workflows/v1/auth/deliver-link/",
            "templates/auth/magic-link.txt",
            // The second-factor hold, shared with code, oidc and passkeys.
            "nodes/v1/auth/mfa-pending/",
            "nodes/v1/auth/mfa-verify/",
            "workflows/v1/auth/mfa-verify/",
        ],
    },
    BlockFeature {
        name: "api-keys",
        description: "API keys: POST /auth/api-keys, GET /auth/api-keys, DELETE /auth/api-keys/:keyId, auth/api-key-verify@1",
        paths: &[
            "workflows/v1/auth/api-keys/",
            "queries/auth/api-keys.sql",
            "nodes/v1/auth/api-key-create/",
            "nodes/v1/auth/api-key-verify/",
            "nodes/v1/auth/api-key-revoke/",
            "workflows/v1/auth/api-key-create/",
            "workflows/v1/auth/api-key-revoke/",
        ],
    },
    BlockFeature {
        name: "totp",
        description: "two-factor sign-in with an authenticator app and recovery codes: POST /auth/totp/enroll, /auth/totp/confirm, /auth/totp/disable, /auth/totp/recovery-codes",
        paths: &[
            "nodes/v1/auth/totp-disable/",
            "nodes/v1/auth/totp-recovery-codes/",
            "workflows/v1/auth/totp-disable/",
            "workflows/v1/auth/totp-recovery-codes/",
            "nodes/v1/auth/totp-enroll/",
            "nodes/v1/auth/totp-challenge/",
            "workflows/v1/auth/totp-enroll/",
            "workflows/v1/auth/totp-confirm/",
        ],
    },
    BlockFeature {
        name: "oidc",
        description: "sign-in with OpenID Connect providers (Google, Microsoft, Auth0, Keycloak): GET /auth/oidc/start[?provider=], GET /auth/oidc/callback, POST /auth/mfa/verify for a user with TOTP on (connection oidc)",
        paths: &[
            "nodes/v1/auth/oidc-start/",
            "nodes/v1/auth/oidc-exchange/",
            "nodes/v1/auth/oidc-link/",
            "workflows/v1/auth/oidc-start/",
            "workflows/v1/auth/oidc-callback/",
            "nodes/v1/auth/mfa-pending/",
            "nodes/v1/auth/mfa-verify/",
            "workflows/v1/auth/mfa-verify/",
        ],
    },
    BlockFeature {
        name: "social",
        description: "sign-in with Google, GitHub and Apple, side by side: GET /auth/social (a page with their buttons), GET /auth/social/<google|github|apple>/start and /callback, a code by e-mail when the provider does not answer for the address (connection social; not together with tenants)",
        paths: &[
            "migrations/blok_auth_social",
            "nodes/v1/auth/lib/social.mjs",
            "nodes/v1/auth/social-",
            "workflows/v1/auth/social-",
            "templates/auth/social",
            // The code that proves an e-mail, shared with code: its delivery is the app's.
            "nodes/v1/auth/request-code/",
            "nodes/v1/auth/verify-code/",
            "workflows/v1/auth/deliver-code/",
            "templates/auth/login-code.txt",
        ],
    },
    BlockFeature {
        name: "passkeys",
        description: "passkeys (WebAuthn): POST /auth/passkeys/register/options, POST /auth/passkeys/register, POST /auth/passkeys/login/options, POST /auth/passkeys/login (POST /auth/mfa/verify for a user with TOTP on), GET /auth/passkeys, DELETE /auth/passkeys/:credentialId",
        paths: &[
            "nodes/v1/auth/lib/webauthn.mjs",
            "nodes/v1/auth/passkey-",
            // The second-factor hold, shared with code, magic-link and oidc: a user with TOTP on signs in by passkey
            // through POST /auth/mfa/verify.
            "nodes/v1/auth/mfa-pending/",
            "nodes/v1/auth/mfa-verify/",
            "workflows/v1/auth/mfa-verify/",
            "workflows/v1/auth/passkey-",
            "workflows/v1/auth/passkeys/",
            "queries/auth/passkeys.sql",
            "queries/auth/passkey-delete.sql",
        ],
    },
    BlockFeature {
        name: "provider",
        description: "an OpenID Connect provider for your other apps (single sign-on, ADR 0054): GET /.well-known/openid-configuration, /oauth/jwks.json, /oauth/authorize, POST /oauth/token (code with PKCE S256, refresh, device code), POST /oauth/device_authorization, GET|POST /oauth/device, GET /oauth/userinfo, /oauth/logout, POST /oauth/revoke, a daily key rotation; clients added with workflows/auth/oauth-client-add@1 (connection oauth)",
        paths: &[
            "nodes/v1/auth/lib/oauth.mjs",
            "nodes/v1/auth/oauth-",
            "workflows/v1/auth/oauth-",
        ],
    },
    BlockFeature {
        name: "tenants",
        description: "each tenant (a reseller, a store, a company) has users of its own: the same e-mail in two of them is two accounts, and a session, code, link or key of one opens nothing in another; the tenant is the site that was called (table blok_auth_tenant_hosts), checked by the access rules it adds to blok.json, which every route of the app then names (docs/guides/auth-tenants.md); not together with provider or social",
        paths: &["migrations/blok_auth_tenants", "queries/auth/tenant"],
    },
];

/// The access rules (blok.json `access`, ADR 0060) the routes of a feature name.
const AUTH_TENANT_ACCESS: &str = include_str!("../blocks/auth/tenants/access.json");

/// The blok.json `access` rules the features `with` of the block `slug` need, as a JSON object.
pub fn feature_access(slug: &str, with: &[String]) -> Option<&'static str> {
    (slug == "auth" && with.iter().any(|w| w == "tenants")).then_some(AUTH_TENANT_ACCESS)
}

/// The workflows of the features `with` whose finding of `blokctl check` is meant, with its rule: they
/// go in blok.json `verifyAllow`. The sign-in with Google, GitHub or Apple stores none of its values, so one
/// a crash cuts short is not resumed: the person presses the button again.
pub fn feature_verify_allow(
    slug: &str,
    with: &[String],
) -> &'static [(&'static str, &'static str)] {
    if slug == "auth" && with.iter().any(|w| w == "social") {
        &[
            ("workflows/auth/social-callback@1", "not-resumed"),
            ("workflows/auth/social-confirm@1", "not-resumed"),
            ("workflows/auth/social-email@1", "not-resumed"),
        ]
    } else {
        &[]
    }
}

const AUDIT_FEATURES: &[BlockFeature] = &[BlockFeature {
    name: "ship",
    description: "sends each seal out of the database every 5 minutes, to an HTTP endpoint or an S3 bucket (connection seal-store)",
    paths: &["nodes/v1/audit/ship/", "workflows/v1/audit/ship/"],
}];

/// The optional parts of the block `slug` (none for most blocks).
pub fn block_features(slug: &str) -> &'static [BlockFeature] {
    match slug {
        "auth" => AUTH_FEATURES,
        "audit" => AUDIT_FEATURES,
        _ => &[],
    }
}

/// The features whose files include `path`: none for a file of the base, several for a file two
/// features share (the second-factor hold of code, magic-link, oidc and passkeys).
fn features_of(features: &[BlockFeature], path: &str) -> Vec<&'static str> {
    features
        .iter()
        .filter(|f| f.paths.iter().any(|p| path.starts_with(p)))
        .map(|f| f.name)
        .collect()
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
    refuse_together(template, with)?;
    let keep = |file: &BlockFile| {
        let owners = features_of(features, &file.relative_path);
        owners.is_empty() || owners.iter().any(|f| with.iter().any(|w| w == f))
    };
    let mut selected = template.clone();
    selected.files.retain(keep);
    for files in selected.adapter_files.values_mut() {
        files.retain(keep);
    }
    for own in with.iter().filter_map(|w| template.feature_files.get(w)) {
        for file in own.iter().filter(|f| keep(f)) {
            let path = &file.relative_path;
            match selected.files.iter_mut().find(|f| f.relative_path == *path) {
                Some(there) => there.content.clone_from(&file.content),
                None => selected.files.push(file.clone()),
            }
        }
    }
    Ok(selected)
}

/// `provider` signs users in to other apps, and nothing in its tokens says which tenant a user
/// belongs to: an app that goes by the e-mail would take one tenant's user for another's.
fn refuse_together(template: &BlockTemplate, with: &[String]) -> Result<(), BlokError> {
    let has = |name: &str| with.iter().any(|w| w == name);
    if template.slug == "auth" && has("provider") && has("tenants") {
        return Err(BlokError::invalid_input(
            "@blok/auth takes --with provider or --with tenants, not both: the tokens the provider gives other apps do not say the user's tenant.",
            "registry.layer2",
        ));
    }
    if template.slug == "auth" && has("social") && has("tenants") {
        return Err(BlokError::invalid_input(
            "@blok/auth takes --with social or --with tenants, not both yet: a Google, GitHub or Apple account would be one user in the whole app. With tenants, use --with oidc.",
            "registry.layer2",
        ));
    }
    Ok(())
}

/// The features of `slug` a project has: those with a file of their own (one no other feature
/// shares) among `installed` (manifest paths).
pub fn installed_features<'a>(
    slug: &str,
    installed: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    let features = block_features(slug);
    let mut names: Vec<String> = Vec::new();
    for path in installed {
        if let [name] = features_of(features, path)[..]
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::{block_features, feature_verify_allow, installed_features, with_features};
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
        // A code or a link of a user with TOTP on is held for POST /auth/mfa/verify (BLOK-210).
        for feature in ["code", "magic-link"] {
            let alone = paths(&[feature]);
            assert!(
                alone
                    .iter()
                    .any(|p| p.contains("workflows/v1/auth/mfa-verify/"))
            );
            assert!(
                alone
                    .iter()
                    .any(|p| p.contains("nodes/v1/auth/mfa-pending/"))
            );
            assert_eq!(installed_features("auth", &alone), vec![feature]);
        }
    }

    #[test]
    fn passkeys_bring_their_module_file_and_routes_only_when_asked() {
        let base = paths(&["code", "oidc"]);
        for absent in ["lib/webauthn.mjs", "passkey"] {
            assert!(
                !base.iter().any(|p| p.contains(absent)),
                "{absent} is ejected without its feature"
            );
        }
        assert!(base.iter().any(|p| p == "migrations/blok_auth_3_3.sql"));
        assert!(base.iter().any(|p| p == "nodes/v1/auth/lib/lib.mjs"));
        let passkeys = paths(&["passkeys"]);
        assert!(
            passkeys
                .iter()
                .any(|p| p == "nodes/v1/auth/lib/webauthn.mjs")
        );
        assert!(passkeys.iter().any(|p| p == "queries/auth/passkeys.sql"));
        assert!(passkeys.iter().any(|p| p.contains("passkey-login/")));
        assert!(passkeys.iter().any(|p| p.contains("mfa-verify/")));
        assert!(!passkeys.iter().any(|p| p.contains("oidc")));
        assert_eq!(installed_features("auth", &passkeys), vec!["passkeys"]);
        assert_eq!(installed_features("auth", &paths(&["oidc"])), vec!["oidc"]);
        assert_eq!(
            installed_features("auth", &paths(&["passkeys", "oidc"])),
            vec!["oidc", "passkeys"]
        );
    }

    #[test]
    fn social_brings_its_routes_and_the_code_it_sends_only_when_asked() {
        let base = paths(&["code", "oidc", "totp"]);
        assert!(!base.iter().any(|p| p.contains("social")));
        let social = paths(&["social"]);
        for needed in [
            "migrations/blok_auth_social.sql",
            "nodes/v1/auth/lib/social.mjs",
            "nodes/v1/auth/social-link/social-link.mjs",
            "nodes/v1/auth/request-code/request-code.mjs",
            "nodes/v1/auth/verify-code/verify-code.mjs",
            "workflows/v1/auth/deliver-code/deliver-code.json",
            "workflows/v1/auth/social-callback/social-callback.json",
            "workflows/v1/auth/social-return/social-return.json",
            "templates/auth/login-code.txt",
            "templates/auth/social.html",
            "templates/auth/social-code.html",
            "nodes/v1/auth/social-totp/social-totp.mjs",
        ] {
            assert!(social.iter().any(|p| p == needed), "{needed} missing");
        }
        // The routes of login by code are that feature's own, and an upgrade does not add them.
        assert!(!social.iter().any(|p| p.contains("code-request")));
        assert_eq!(installed_features("auth", &social), vec!["social"]);
        // What `check` says of its workflows is accepted, and each of them is there.
        for (workflow, _) in feature_verify_allow("auth", &["social".to_owned()]) {
            let name = workflow
                .trim_start_matches("workflows/auth/")
                .trim_end_matches("@1");
            let file = format!("workflows/v1/auth/{name}/{name}.json");
            assert!(social.contains(&file), "{file} missing");
        }
        assert_eq!(feature_verify_allow("auth", &["code".to_owned()]), []);
        assert_eq!(installed_features("auth", &paths(&["code"])), vec!["code"]);
        let auth = find_builtin_block("auth").unwrap();
        let both = ["social".to_owned(), "tenants".to_owned()];
        assert!(with_features(&auth, "sql", &both).is_err());
    }

    #[test]
    fn the_provider_routes_eject_only_with_the_provider_feature() {
        let base = paths(&["oidc"]);
        assert!(!base.iter().any(|p| p.contains("oauth")));
        assert!(base.iter().any(|p| p == "migrations/blok_auth_3_4.sql"));
        let provider = paths(&["provider"]);
        for needed in [
            "nodes/v1/auth/lib/oauth.mjs",
            "workflows/v1/auth/oauth-authorize/oauth-authorize.json",
            "workflows/v1/auth/oauth-token/oauth-token.json",
            "workflows/v1/auth/oauth-discovery/oauth-discovery.json",
            "workflows/v1/auth/oauth-rotate-keys/oauth-rotate-keys.json",
            "nodes/v1/auth/oauth-token/oauth-token.test.json",
        ] {
            assert!(provider.iter().any(|p| p == needed), "{needed} missing");
        }
        assert!(!provider.iter().any(|p| p.contains("oidc-start")));
        assert_eq!(installed_features("auth", &provider), vec!["provider"]);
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
            .filter(|f| f.name != "tenants")
            .map(|f| f.name.to_owned())
            .collect();
        assert_eq!(
            paths(&[]).len() + 10 + 10 + 13 + 16 + 18 + 21 + 46 + 38,
            paths(&all.iter().map(String::as_str).collect::<Vec<_>>()).len()
        );
    }

    #[test]
    fn unknown_features_and_features_on_memory_are_refused() {
        let auth = find_builtin_block("auth").unwrap();
        let err = with_features(&auth, "sql", &["oauth".to_owned()]).unwrap_err();
        assert_eq!(err.code, "unknown_block_feature");
        assert!(with_features(&auth, "memory", &["code".to_owned()]).is_err());
        let billing = find_builtin_block("billing").unwrap();
        assert!(with_features(&billing, "sql", &["code".to_owned()]).is_err());
    }
}
