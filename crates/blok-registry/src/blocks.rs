//! Official modular block catalog (13 ejectable source blocks).
//!
//! Each block ejects clean, 100% editable JSON workflows + node contracts passing `blokctl check`
//! and `OpenAPI` 3.1 generation out of the box.
//!
//! The data blocks (auth, billing, notifications, queue, webhooks, teams) keep their rows in the
//! project database through `ctx.sql` (`block_sql`, ADR 0020) with every adapter except `memory`,
//! which keeps its original files: a SQLite file under `.blok/` opened by the handler itself.

use std::collections::BTreeMap;

use blok_domain::{RUNTIME_BUN, RUNTIME_NODEJS};

use crate::block_handlers::{
    AUTH_PROFILE_HANDLER, AUTH_REFRESH_HANDLER, AUTH_VERIFY_HANDLER, BILLING_INVOICE_HANDLER,
    MAIL_SEND_HANDLER, NOTIF_DISPATCH_HANDLER, QUEUE_ENQUEUE_HANDLER, TEAMS_CREATE_HANDLER,
    WEBHOOK_DELIVER_HANDLER,
};
use crate::block_sql as sql;
use crate::layer2::{BlockFile, BlockTemplate};

/// Built-in modular block catalog (14 official blocks).
pub fn builtin_block_catalog() -> Vec<BlockTemplate> {
    vec![
        auth_block_template("3.8.0"),
        billing_block_template("3.0.1"),
        notifications_block_template("4.0.2"),
        storage_block_template("1.2.1"),
        queue_block_template("2.2.1"),
        mail_block_template("1.5.0"),
        webhooks_block_template("3.1.2"),
        teams_block_template("3.0.1"),
        ledger_block_template("1.1.1"),
        audit_block_template("1.1.1"),
        flags_block_template("1.0.1"),
        privacy_block_template("1.1.1"),
        approvals_block_template("1.1.0"),
        crate::block_agent::template("1.0.0"),
    ]
}

/// Looks up a built-in modular block by full name (`@blok/auth`) or slug (`auth`).
pub fn find_builtin_block(query: &str) -> Option<BlockTemplate> {
    let q = query.trim();
    builtin_block_catalog()
        .into_iter()
        .find(|b| b.name == q || b.slug == q)
}

/// The tests each ejected node carries beside its contract (`<name>.test.json`, run by
/// `blokctl test`): the project-database ones also check the rows a node writes.
mod tests_of {
    pub const SQL_INVOICE: &str =
        include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.test.json");
    pub const SQL_ENQUEUE: &str =
        include_str!("../blocks/queue/nodes/v1/queue/enqueue/enqueue.test.json");
    pub const SQL_DELIVER: &str =
        include_str!("../blocks/webhooks/nodes/v1/webhooks/deliver/deliver.test.json");
    pub const SQL_TEAMS: &str =
        include_str!("../blocks/teams/nodes/v1/teams/create/create.test.json");
    pub const MEM_VERIFY: &str = include_str!("block_tests/memory/verify-credentials.test.json");
    pub const MEM_REFRESH: &str = include_str!("block_tests/memory/refresh.test.json");
    pub const MEM_PROFILE: &str = include_str!("block_tests/memory/profile.test.json");
    pub const MEM_INVOICE: &str = include_str!("block_tests/memory/record-invoice.test.json");
    pub const MEM_DISPATCH: &str = include_str!("block_tests/memory/dispatch.test.json");
    pub const MEM_ENQUEUE: &str = include_str!("block_tests/memory/enqueue.test.json");
    pub const MEM_DELIVER: &str = include_str!("block_tests/memory/deliver.test.json");
    pub const MEM_TEAMS: &str = include_str!("block_tests/memory/create.test.json");
    pub const MAIL: &str = include_str!("block_tests/any/send.test.json");
}

fn to_files(files: &[(&str, &str)]) -> Vec<BlockFile> {
    files
        .iter()
        .map(|(p, c)| BlockFile {
            relative_path: (*p).to_owned(),
            content: (*c).to_owned(),
        })
        .collect()
}

fn block(
    name: &str,
    slug: &str,
    version: &str,
    description: &str,
    adapters: &[&str],
    files: &[(&str, &str)],
) -> BlockTemplate {
    BlockTemplate {
        name: name.to_owned(),
        slug: slug.to_owned(),
        version: version.to_owned(),
        description: description.to_owned(),
        supported_adapters: adapters.iter().map(|s| (*s).to_owned()).collect(),
        // Handlers are portable `.mjs` modules: they run on Node.js 22+ or Bun.
        required_runtimes: vec![RUNTIME_NODEJS.to_owned(), RUNTIME_BUN.to_owned()],
        files: to_files(files),
        adapter_files: BTreeMap::new(),
        feature_files: BTreeMap::new(),
    }
}

/// A data block: `files` keep their rows in the project database (`ctx.sql`); the `memory`
/// adapter ejects `memory` instead, files at the same paths.
fn data_block(
    (name, slug, version, description): (&str, &str, &str, &str),
    adapters: &[&str],
    files: &[(&str, &str)],
    memory: &[(&str, &str)],
) -> BlockTemplate {
    let mut template = block(name, slug, version, description, adapters, files);
    template
        .adapter_files
        .insert("memory".to_owned(), to_files(memory));
    template
}

/// The `@blok/storage` sources as an app gets them (`blocks/storage/`): `(path, content)`.
macro_rules! storage_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../blocks/storage/", $path)))),*]
    };
}

/// The `@blok/auth` sources as an app gets them (`blocks/auth/`, ADR 0044): `(path, content)`.
macro_rules! auth_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../blocks/auth/", $path)))),*]
    };
}

/// What `@blok/auth` ejects with the `sql` and `drizzle` adapters: rows in the project database
/// (`ctx.sql`), tables from its migrations. The optional modes' files are listed in
/// `block_features` (`--with code,magic-link,api-keys,totp,oidc,social,passkeys,provider,tenants`).
const AUTH_FILES: &[(&str, &str)] = auth_files![
    "migrations/blok_auth.sql",
    "migrations/blok_auth_3.sql",
    "migrations/blok_auth_3_1.sql",
    "migrations/blok_auth_3_2.sql",
    "migrations/blok_auth_3_3.sql",
    "migrations/blok_auth_3_4.sql",
    "migrations/blok_auth_3_5.sql",
    "nodes/v1/auth/lib/module.json",
    "nodes/v1/auth/lib/lib.mjs",
    "nodes/v1/auth/lib/tenancy.mjs",
    "nodes/v1/auth/verify-credentials/verify-credentials.contract.json",
    "nodes/v1/auth/verify-credentials/verify-credentials.mjs",
    "nodes/v1/auth/verify-credentials/verify-credentials.test.json",
    "nodes/v2/auth/verify-credentials/verify-credentials.contract.json",
    "nodes/v2/auth/verify-credentials/verify-credentials.mjs",
    "nodes/v2/auth/verify-credentials/verify-credentials.test.json",
    "nodes/v1/auth/refresh/refresh.contract.json",
    "nodes/v1/auth/refresh/refresh.mjs",
    "nodes/v1/auth/refresh/refresh.test.json",
    "nodes/v1/auth/profile/profile.contract.json",
    "nodes/v1/auth/profile/profile.mjs",
    "nodes/v1/auth/profile/profile.test.json",
    "nodes/v1/auth/issue-session/issue-session.contract.json",
    "nodes/v1/auth/issue-session/issue-session.mjs",
    "nodes/v1/auth/issue-session/issue-session.test.json",
    "workflows/v1/auth/login/login.json",
    "workflows/v1/auth/refresh/refresh.json",
    "workflows/v1/auth/me/me.json",
    // --with code
    "nodes/v1/auth/request-code/request-code.contract.json",
    "nodes/v1/auth/request-code/request-code.mjs",
    "nodes/v1/auth/request-code/request-code.test.json",
    "nodes/v1/auth/verify-code/verify-code.contract.json",
    "nodes/v1/auth/verify-code/verify-code.mjs",
    "nodes/v1/auth/verify-code/verify-code.test.json",
    "workflows/v1/auth/code-request/code-request.json",
    "workflows/v1/auth/code-verify/code-verify.json",
    "workflows/v1/auth/deliver-code/deliver-code.json",
    "templates/auth/login-code.txt",
    // --with magic-link
    "nodes/v1/auth/magic-link/magic-link.contract.json",
    "nodes/v1/auth/magic-link/magic-link.mjs",
    "nodes/v1/auth/magic-link/magic-link.test.json",
    "nodes/v1/auth/magic-link-verify/magic-link-verify.contract.json",
    "nodes/v1/auth/magic-link-verify/magic-link-verify.mjs",
    "nodes/v1/auth/magic-link-verify/magic-link-verify.test.json",
    "workflows/v1/auth/magic-link/magic-link.json",
    "workflows/v1/auth/magic-link-verify/magic-link-verify.json",
    "workflows/v1/auth/deliver-link/deliver-link.json",
    "templates/auth/magic-link.txt",
    // --with api-keys
    "nodes/v1/auth/api-key-create/api-key-create.contract.json",
    "nodes/v1/auth/api-key-create/api-key-create.mjs",
    "nodes/v1/auth/api-key-create/api-key-create.test.json",
    "nodes/v1/auth/api-key-verify/api-key-verify.contract.json",
    "nodes/v1/auth/api-key-verify/api-key-verify.mjs",
    "nodes/v1/auth/api-key-verify/api-key-verify.test.json",
    "nodes/v1/auth/api-key-revoke/api-key-revoke.contract.json",
    "nodes/v1/auth/api-key-revoke/api-key-revoke.mjs",
    "nodes/v1/auth/api-key-revoke/api-key-revoke.test.json",
    "workflows/v1/auth/api-key-create/api-key-create.json",
    "workflows/v1/auth/api-key-revoke/api-key-revoke.json",
    "workflows/v1/auth/api-keys/api-keys.json",
    "queries/auth/api-keys.sql",
    // --with totp
    "nodes/v1/auth/totp-enroll/totp-enroll.contract.json",
    "nodes/v1/auth/totp-enroll/totp-enroll.mjs",
    "nodes/v1/auth/totp-enroll/totp-enroll.test.json",
    "nodes/v1/auth/totp-challenge/totp-challenge.contract.json",
    "nodes/v1/auth/totp-challenge/totp-challenge.mjs",
    "nodes/v1/auth/totp-challenge/totp-challenge.test.json",
    "workflows/v1/auth/totp-enroll/totp-enroll.json",
    "workflows/v1/auth/totp-confirm/totp-confirm.json",
    "nodes/v1/auth/totp-disable/totp-disable.contract.json",
    "nodes/v1/auth/totp-disable/totp-disable.mjs",
    "nodes/v1/auth/totp-disable/totp-disable.test.json",
    "nodes/v1/auth/totp-recovery-codes/totp-recovery-codes.contract.json",
    "nodes/v1/auth/totp-recovery-codes/totp-recovery-codes.mjs",
    "nodes/v1/auth/totp-recovery-codes/totp-recovery-codes.test.json",
    "workflows/v1/auth/totp-disable/totp-disable.json",
    "workflows/v1/auth/totp-recovery-codes/totp-recovery-codes.json",
    "nodes/v1/auth/oidc-start/oidc-start.contract.json",
    "nodes/v1/auth/oidc-start/oidc-start.mjs",
    "nodes/v1/auth/oidc-start/oidc-start.test.json",
    "nodes/v1/auth/oidc-exchange/oidc-exchange.contract.json",
    "nodes/v1/auth/oidc-exchange/oidc-exchange.mjs",
    "nodes/v1/auth/oidc-exchange/oidc-exchange.test.json",
    "nodes/v1/auth/oidc-link/oidc-link.contract.json",
    "nodes/v1/auth/oidc-link/oidc-link.mjs",
    "nodes/v1/auth/oidc-link/oidc-link.test.json",
    "workflows/v1/auth/oidc-start/oidc-start.json",
    "workflows/v1/auth/oidc-callback/oidc-callback.json",
    "nodes/v1/auth/mfa-pending/mfa-pending.contract.json",
    "nodes/v1/auth/mfa-pending/mfa-pending.mjs",
    "nodes/v1/auth/mfa-pending/mfa-pending.test.json",
    "nodes/v1/auth/mfa-verify/mfa-verify.contract.json",
    "nodes/v1/auth/mfa-verify/mfa-verify.mjs",
    "nodes/v1/auth/mfa-verify/mfa-verify.test.json",
    "workflows/v1/auth/mfa-verify/mfa-verify.json",
    // --with passkeys
    "nodes/v1/auth/lib/webauthn.mjs",
    "nodes/v1/auth/passkey-register-options/passkey-register-options.contract.json",
    "nodes/v1/auth/passkey-register-options/passkey-register-options.mjs",
    "nodes/v1/auth/passkey-register-options/passkey-register-options.test.json",
    "nodes/v1/auth/passkey-register/passkey-register.contract.json",
    "nodes/v1/auth/passkey-register/passkey-register.mjs",
    "nodes/v1/auth/passkey-register/passkey-register.test.json",
    "nodes/v1/auth/passkey-login-options/passkey-login-options.contract.json",
    "nodes/v1/auth/passkey-login-options/passkey-login-options.mjs",
    "nodes/v1/auth/passkey-login-options/passkey-login-options.test.json",
    "nodes/v1/auth/passkey-verify/passkey-verify.contract.json",
    "nodes/v1/auth/passkey-verify/passkey-verify.mjs",
    "nodes/v1/auth/passkey-verify/passkey-verify.test.json",
    "workflows/v1/auth/passkey-register-options/passkey-register-options.json",
    "workflows/v1/auth/passkey-register/passkey-register.json",
    "workflows/v1/auth/passkey-login-options/passkey-login-options.json",
    "workflows/v1/auth/passkey-login/passkey-login.json",
    "workflows/v1/auth/passkeys/passkeys.json",
    "workflows/v1/auth/passkey-delete/passkey-delete.json",
    "queries/auth/passkeys.sql",
    "queries/auth/passkey-delete.sql",
    // --with provider (an OpenID Connect provider for other apps, ADR 0054 of BLOK Cloud)
    "nodes/v1/auth/lib/oauth.mjs",
    "nodes/v1/auth/oauth-discovery/oauth-discovery.contract.json",
    "nodes/v1/auth/oauth-discovery/oauth-discovery.mjs",
    "nodes/v1/auth/oauth-discovery/oauth-discovery.test.json",
    "nodes/v1/auth/oauth-jwks/oauth-jwks.contract.json",
    "nodes/v1/auth/oauth-jwks/oauth-jwks.mjs",
    "nodes/v1/auth/oauth-jwks/oauth-jwks.test.json",
    "nodes/v1/auth/oauth-authorize/oauth-authorize.contract.json",
    "nodes/v1/auth/oauth-authorize/oauth-authorize.mjs",
    "nodes/v1/auth/oauth-authorize/oauth-authorize.test.json",
    "nodes/v1/auth/oauth-token/oauth-token.contract.json",
    "nodes/v1/auth/oauth-token/oauth-token.mjs",
    "nodes/v1/auth/oauth-token/oauth-token.test.json",
    "nodes/v1/auth/oauth-userinfo/oauth-userinfo.contract.json",
    "nodes/v1/auth/oauth-userinfo/oauth-userinfo.mjs",
    "nodes/v1/auth/oauth-userinfo/oauth-userinfo.test.json",
    "nodes/v1/auth/oauth-device-start/oauth-device-start.contract.json",
    "nodes/v1/auth/oauth-device-start/oauth-device-start.mjs",
    "nodes/v1/auth/oauth-device-start/oauth-device-start.test.json",
    "nodes/v1/auth/oauth-device-approve/oauth-device-approve.contract.json",
    "nodes/v1/auth/oauth-device-approve/oauth-device-approve.mjs",
    "nodes/v1/auth/oauth-device-approve/oauth-device-approve.test.json",
    "nodes/v1/auth/oauth-logout/oauth-logout.contract.json",
    "nodes/v1/auth/oauth-logout/oauth-logout.mjs",
    "nodes/v1/auth/oauth-logout/oauth-logout.test.json",
    "nodes/v1/auth/oauth-revoke/oauth-revoke.contract.json",
    "nodes/v1/auth/oauth-revoke/oauth-revoke.mjs",
    "nodes/v1/auth/oauth-revoke/oauth-revoke.test.json",
    "nodes/v1/auth/oauth-client-add/oauth-client-add.contract.json",
    "nodes/v1/auth/oauth-client-add/oauth-client-add.mjs",
    "nodes/v1/auth/oauth-client-add/oauth-client-add.test.json",
    "nodes/v1/auth/oauth-rotate-keys/oauth-rotate-keys.contract.json",
    "nodes/v1/auth/oauth-rotate-keys/oauth-rotate-keys.mjs",
    "nodes/v1/auth/oauth-rotate-keys/oauth-rotate-keys.test.json",
    "workflows/v1/auth/oauth-discovery/oauth-discovery.json",
    "workflows/v1/auth/oauth-jwks/oauth-jwks.json",
    "workflows/v1/auth/oauth-authorize/oauth-authorize.json",
    "workflows/v1/auth/oauth-token/oauth-token.json",
    "workflows/v1/auth/oauth-userinfo/oauth-userinfo.json",
    "workflows/v1/auth/oauth-device-authorization/oauth-device-authorization.json",
    "workflows/v1/auth/oauth-device/oauth-device.json",
    "workflows/v1/auth/oauth-device-approve/oauth-device-approve.json",
    "workflows/v1/auth/oauth-logout/oauth-logout.json",
    "workflows/v1/auth/oauth-revoke/oauth-revoke.json",
    "workflows/v1/auth/oauth-client-add/oauth-client-add.json",
    "workflows/v1/auth/oauth-rotate-keys/oauth-rotate-keys.json",
    // --with social (Google, GitHub and Apple, CLOUD-661)
    "migrations/blok_auth_social.sql",
    "nodes/v1/auth/lib/social.mjs",
    "nodes/v1/auth/social-start/social-start.contract.json",
    "nodes/v1/auth/social-start/social-start.mjs",
    "nodes/v1/auth/social-start/social-start.test.json",
    "nodes/v1/auth/social-exchange/social-exchange.contract.json",
    "nodes/v1/auth/social-exchange/social-exchange.mjs",
    "nodes/v1/auth/social-exchange/social-exchange.test.json",
    "nodes/v1/auth/social-link/social-link.contract.json",
    "nodes/v1/auth/social-link/social-link.mjs",
    "nodes/v1/auth/social-link/social-link.test.json",
    "nodes/v1/auth/social-pending/social-pending.contract.json",
    "nodes/v1/auth/social-pending/social-pending.mjs",
    "nodes/v1/auth/social-pending/social-pending.test.json",
    "nodes/v1/auth/social-confirm/social-confirm.contract.json",
    "nodes/v1/auth/social-confirm/social-confirm.mjs",
    "nodes/v1/auth/social-confirm/social-confirm.test.json",
    "nodes/v1/auth/social-totp/social-totp.contract.json",
    "nodes/v1/auth/social-totp/social-totp.mjs",
    "nodes/v1/auth/social-totp/social-totp.test.json",
    "nodes/v1/auth/social-cookie/social-cookie.contract.json",
    "nodes/v1/auth/social-cookie/social-cookie.mjs",
    "nodes/v1/auth/social-cookie/social-cookie.test.json",
    "nodes/v1/auth/social-go/social-go.contract.json",
    "nodes/v1/auth/social-go/social-go.mjs",
    "nodes/v1/auth/social-go/social-go.test.json",
    "nodes/v1/auth/social-providers/social-providers.contract.json",
    "nodes/v1/auth/social-providers/social-providers.mjs",
    "nodes/v1/auth/social-providers/social-providers.test.json",
    "workflows/v1/auth/social-page/social-page.json",
    "workflows/v1/auth/social-start/social-start.json",
    "workflows/v1/auth/social-callback/social-callback.json",
    "workflows/v1/auth/social-return/social-return.json",
    "workflows/v1/auth/social-email/social-email.json",
    "workflows/v1/auth/social-code-page/social-code-page.json",
    "workflows/v1/auth/social-confirm/social-confirm.json",
    "workflows/v1/auth/social-totp/social-totp.json",
    "templates/auth/social.html",
    "templates/auth/social-code.html",
    // --with tenants (each tenant has its own users); its other files are AUTH_TENANT_FILES
    "migrations/blok_auth_tenants.sql",
    "migrations/blok_auth_tenants_unique.postgres.sql",
    "migrations/blok_auth_tenants_unique.sqlite.sql",
    "queries/auth/tenant.sql",
    "queries/auth/tenant-user.sql",
];

/// What `--with tenants` puts in place of (or beside) the files of the parts a project has: the
/// same nodes and routes, each saying which tenant it works with (`blocks/auth/tenants/`).
macro_rules! auth_tenant_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../blocks/auth/tenants/", $path)))),*]
    };
}

const AUTH_TENANT_FILES: &[(&str, &str)] = auth_tenant_files![
    "nodes/v1/auth/api-key-verify/api-key-verify.contract.json",
    "nodes/v1/auth/api-key-verify/api-key-verify.test.json",
    "nodes/v1/auth/issue-session/issue-session.contract.json",
    "nodes/v1/auth/issue-session/issue-session.test.json",
    "nodes/v1/auth/lib/tenancy.mjs",
    "nodes/v1/auth/magic-link-verify/magic-link-verify.contract.json",
    "nodes/v1/auth/magic-link-verify/magic-link-verify.test.json",
    "nodes/v1/auth/magic-link/magic-link.contract.json",
    "nodes/v1/auth/magic-link/magic-link.test.json",
    "nodes/v1/auth/mfa-pending/mfa-pending.contract.json",
    "nodes/v1/auth/mfa-pending/mfa-pending.test.json",
    "nodes/v1/auth/mfa-verify/mfa-verify.contract.json",
    "nodes/v1/auth/mfa-verify/mfa-verify.test.json",
    "nodes/v1/auth/oidc-exchange/oidc-exchange.contract.json",
    "nodes/v1/auth/oidc-exchange/oidc-exchange.test.json",
    "nodes/v1/auth/oidc-link/oidc-link.contract.json",
    "nodes/v1/auth/oidc-link/oidc-link.test.json",
    "nodes/v1/auth/oidc-start/oidc-start.contract.json",
    "nodes/v1/auth/oidc-start/oidc-start.test.json",
    "nodes/v1/auth/refresh/refresh.contract.json",
    "nodes/v1/auth/refresh/refresh.test.json",
    "nodes/v1/auth/request-code/request-code.contract.json",
    "nodes/v1/auth/request-code/request-code.test.json",
    "nodes/v1/auth/verify-code/verify-code.contract.json",
    "nodes/v1/auth/verify-code/verify-code.test.json",
    "nodes/v1/auth/verify-credentials/verify-credentials.contract.json",
    "nodes/v1/auth/verify-credentials/verify-credentials.test.json",
    "nodes/v2/auth/verify-credentials/verify-credentials.contract.json",
    "nodes/v2/auth/verify-credentials/verify-credentials.test.json",
    "workflows/v1/auth/api-key-create/api-key-create.json",
    "workflows/v1/auth/api-key-revoke/api-key-revoke.json",
    "workflows/v1/auth/api-keys/api-keys.json",
    "workflows/v1/auth/code-request/code-request.json",
    "workflows/v1/auth/code-verify/code-verify.json",
    "workflows/v1/auth/code-verify/code-verify.test.json",
    "workflows/v1/auth/deliver-code/deliver-code.json",
    "workflows/v1/auth/deliver-link/deliver-link.json",
    "workflows/v1/auth/login/login.json",
    "workflows/v1/auth/login/login.test.json",
    "workflows/v1/auth/magic-link-verify/magic-link-verify.json",
    "workflows/v1/auth/magic-link-verify/magic-link-verify.test.json",
    "workflows/v1/auth/magic-link/magic-link.json",
    "workflows/v1/auth/me/me.json",
    "workflows/v1/auth/me/me.test.json",
    "workflows/v1/auth/mfa-verify/mfa-verify.json",
    "workflows/v1/auth/mfa-verify/mfa-verify.test.json",
    "workflows/v1/auth/oidc-callback/oidc-callback.json",
    "workflows/v1/auth/oidc-start/oidc-start.json",
    "workflows/v1/auth/passkey-delete/passkey-delete.json",
    "workflows/v1/auth/passkey-login-options/passkey-login-options.json",
    "workflows/v1/auth/passkey-login/passkey-login.json",
    "workflows/v1/auth/passkey-register-options/passkey-register-options.json",
    "workflows/v1/auth/passkey-register/passkey-register.json",
    "workflows/v1/auth/passkeys/passkeys.json",
    "workflows/v1/auth/refresh/refresh.json",
    "workflows/v1/auth/refresh/refresh.test.json",
    "workflows/v1/auth/totp-confirm/totp-confirm.json",
    "workflows/v1/auth/totp-disable/totp-disable.json",
    "workflows/v1/auth/totp-enroll/totp-enroll.json",
    "workflows/v1/auth/totp-recovery-codes/totp-recovery-codes.json",
];

/// The `memory` adapter's files: handlers that open their own SQLite file (`.blok/blocks.sqlite`).
fn auth_memory_files() -> Vec<(&'static str, &'static str)> {
    let mut files: Vec<(&str, &str)> = vec![
        (
            "nodes/v1/auth/verify-credentials/verify-credentials.contract.json",
            AUTH_VERIFY_CONTRACT,
        ),
        (
            "nodes/v1/auth/verify-credentials/verify-credentials.mjs",
            AUTH_VERIFY_HANDLER,
        ),
        (
            "nodes/v1/auth/verify-credentials/verify-credentials.test.json",
            tests_of::MEM_VERIFY,
        ),
        (
            "nodes/v1/auth/refresh/refresh.contract.json",
            AUTH_REFRESH_CONTRACT,
        ),
        ("nodes/v1/auth/refresh/refresh.mjs", AUTH_REFRESH_HANDLER),
        (
            "nodes/v1/auth/refresh/refresh.test.json",
            tests_of::MEM_REFRESH,
        ),
        (
            "nodes/v1/auth/profile/profile.contract.json",
            AUTH_PROFILE_CONTRACT,
        ),
        ("nodes/v1/auth/profile/profile.mjs", AUTH_PROFILE_HANDLER),
        (
            "nodes/v1/auth/profile/profile.test.json",
            tests_of::MEM_PROFILE,
        ),
        ("workflows/v1/auth/login/login.json", AUTH_LOGIN_WORKFLOW),
        (
            "workflows/v1/auth/refresh/refresh.json",
            AUTH_REFRESH_WORKFLOW,
        ),
        ("workflows/v1/auth/me/me.json", AUTH_ME_WORKFLOW),
    ];
    let memory: &[(&str, &str)] = auth_files![
        "memory/nodes/v1/auth/issue-session/issue-session.contract.json",
        "memory/nodes/v1/auth/issue-session/issue-session.mjs",
        "memory/nodes/v1/auth/issue-session/issue-session.test.json",
    ];
    files.extend(
        memory
            .iter()
            .map(|(p, c)| (p.trim_start_matches("memory/"), *c)),
    );
    files.extend(AUTH_MEMORY_EMPTY.iter().map(|p| (*p, "")));
    files
}

/// Files the `sql` adapter ejects that `memory` leaves empty: it has no two-factor sign-in (its
/// login calls auth/verify-credentials@1) and keeps its own SQLite file (no migration).
const AUTH_MEMORY_EMPTY: &[&str] = &[
    "nodes/v2/auth/verify-credentials/verify-credentials.contract.json",
    "nodes/v2/auth/verify-credentials/verify-credentials.mjs",
    "nodes/v2/auth/verify-credentials/verify-credentials.test.json",
    "migrations/blok_auth.sql",
    "migrations/blok_auth_3.sql",
    "migrations/blok_auth_3_1.sql",
    "migrations/blok_auth_3_2.sql",
    "migrations/blok_auth_3_3.sql",
    "migrations/blok_auth_3_4.sql",
    "migrations/blok_auth_3_5.sql",
];

fn auth_block_template(version: &str) -> BlockTemplate {
    let mut template = data_block(
        (
            "@blok/auth",
            "auth",
            version,
            "Authentication modular block: login, refresh, /auth/me and auth/issue-session@1; --with code,magic-link,api-keys,totp,oidc,social,passkeys adds those sign-in modes (social: Google, GitHub and Apple); --with provider makes the app an OpenID Connect provider for other apps (SSO); --with tenants gives each tenant (reseller, store, company) its own users.",
        ),
        &["memory", "sql", "drizzle"],
        AUTH_FILES,
        &auth_memory_files(),
    );
    template
        .feature_files
        .insert("tenants".to_owned(), to_files(AUTH_TENANT_FILES));
    template
}

fn billing_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/billing",
            "billing",
            version,
            "Billing & checkout modular block: invoices & payment webhook receiver.",
        ),
        &["memory", "sql"],
        &[
            (
                "nodes/v1/billing/record-invoice/record-invoice.contract.json",
                sql::BILLING_INVOICE_CONTRACT,
            ),
            (
                "nodes/v1/billing/record-invoice/record-invoice.mjs",
                sql::BILLING_INVOICE_HANDLER,
            ),
            (
                "nodes/v1/billing/record-invoice/record-invoice.test.json",
                tests_of::SQL_INVOICE,
            ),
            (
                "workflows/v1/billing/checkout/checkout.json",
                sql::BILLING_CHECKOUT_WORKFLOW,
            ),
            ("migrations/blok_billing.sql", sql::BILLING_MIGRATION),
        ],
        &[
            (
                "nodes/v1/billing/record-invoice/record-invoice.contract.json",
                BILLING_INVOICE_CONTRACT,
            ),
            (
                "nodes/v1/billing/record-invoice/record-invoice.mjs",
                BILLING_INVOICE_HANDLER,
            ),
            (
                "nodes/v1/billing/record-invoice/record-invoice.test.json",
                tests_of::MEM_INVOICE,
            ),
            (
                "workflows/v1/billing/checkout/checkout.json",
                BILLING_CHECKOUT_WORKFLOW,
            ),
            // `memory` keeps its own SQLite file: no migration.
            ("migrations/blok_billing.sql", ""),
        ],
    )
}

/// The `@blok/notifications` sources as an app gets them (`blocks/notifications/`): `(path, content)`.
macro_rules! notif_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../blocks/notifications/", $path)))),*]
    };
}

/// What `@blok/notifications` 4 ejects with `sql`: the 3.x dispatcher and route (kept for apps
/// that call them), sending by preferences, the inbox and the per-channel delivery workflows.
const NOTIF_FILES: &[(&str, &str)] = notif_files![
    "migrations/blok_notifications.sql",
    "migrations/blok_notifications_2.sql",
    "nodes/v1/notifications/dispatch/dispatch.contract.json",
    "nodes/v1/notifications/dispatch/dispatch.mjs",
    "nodes/v1/notifications/dispatch/dispatch.test.json",
    "nodes/v1/notifications/lib/module.json",
    "nodes/v1/notifications/lib/lib.mjs",
    "nodes/v1/notifications/send/send.contract.json",
    "nodes/v1/notifications/send/send.mjs",
    "nodes/v1/notifications/send/send.test.json",
    "nodes/v1/notifications/preferences/preferences.contract.json",
    "nodes/v1/notifications/preferences/preferences.mjs",
    "nodes/v1/notifications/preferences/preferences.test.json",
    "nodes/v1/notifications/inbox/inbox.contract.json",
    "nodes/v1/notifications/inbox/inbox.mjs",
    "nodes/v1/notifications/inbox/inbox.test.json",
    "nodes/v1/notifications/record-delivery/record-delivery.contract.json",
    "nodes/v1/notifications/record-delivery/record-delivery.mjs",
    "nodes/v1/notifications/record-delivery/record-delivery.test.json",
    "workflows/v1/notifications/send/send.json",
    "workflows/v1/notifications/notify/notify.json",
    "workflows/v1/notifications/deliver-email/deliver-email.json",
    "workflows/v1/notifications/deliver-sms/deliver-sms.json",
    "workflows/v1/notifications/deliver-push/deliver-push.json",
    "workflows/v1/notifications/deliver-chat/deliver-chat.json",
    "workflows/v1/notifications/inbox/inbox.json",
    "workflows/v1/notifications/read/read.json",
    "workflows/v1/notifications/preferences/preferences.json",
    "workflows/v1/notifications/preferences-set/preferences-set.json",
    "workflows/v1/notifications/defaults-set/defaults-set.json",
    "templates/notifications/email.txt",
    "templates/notifications/sms.txt",
    "templates/notifications/push.txt",
    "templates/notifications/chat.txt",
];

/// The `memory` adapter keeps the 3.x files (a SQLite file of its own, the dispatcher and its
/// route): every file only the project database can serve is left out.
fn notifications_memory_files() -> Vec<(&'static str, &'static str)> {
    let memory: [(&str, &str); 4] = [
        (
            "nodes/v1/notifications/dispatch/dispatch.contract.json",
            NOTIF_DISPATCH_CONTRACT,
        ),
        (
            "nodes/v1/notifications/dispatch/dispatch.mjs",
            NOTIF_DISPATCH_HANDLER,
        ),
        (
            "nodes/v1/notifications/dispatch/dispatch.test.json",
            tests_of::MEM_DISPATCH,
        ),
        (
            "workflows/v1/notifications/send/send.json",
            NOTIF_SEND_WORKFLOW,
        ),
    ];
    NOTIF_FILES
        .iter()
        .map(|(path, _)| {
            let kept = memory.iter().find(|(p, _)| p == path);
            (*path, kept.map_or("", |(_, content)| *content))
        })
        .collect()
}

fn notifications_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/notifications",
            "notifications",
            version,
            "Notifications by user preference: notifications/send@1 picks the channels each user accepted per type (in-app, e-mail, SMS, push, chat), the in-app inbox, preferences and app defaults; the app wires each channel's provider in workflows/notifications/deliver-<channel>@1.",
        ),
        &["memory", "sql"],
        NOTIF_FILES,
        &notifications_memory_files(),
    )
}

fn storage_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/storage",
        "storage",
        version,
        "Object storage modular block: presigned upload & delete (S3/R2 with AWS Signature V4, local for tests).",
        &["s3", "r2", "local"],
        storage_files!(
            "nodes/v1/storage/lib/module.json",
            "nodes/v1/storage/lib/sigv4.mjs",
            "nodes/v1/storage/presign/presign.contract.json",
            "nodes/v1/storage/presign/presign.mjs",
            "nodes/v1/storage/presign/presign.test.json",
            "nodes/v1/storage/delete/delete.contract.json",
            "nodes/v1/storage/delete/delete.mjs",
            "nodes/v1/storage/delete/delete.test.json",
            "workflows/v1/storage/upload/upload.json",
            "workflows/v1/storage/delete/delete.json",
        ),
    )
}

fn queue_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/queue",
            "queue",
            version,
            "Background queue modular block: durable job enqueue & retry.",
        ),
        &["memory", "sql", "nats"],
        &[
            (
                "nodes/v1/queue/enqueue/enqueue.contract.json",
                sql::QUEUE_ENQUEUE_CONTRACT,
            ),
            (
                "nodes/v1/queue/enqueue/enqueue.mjs",
                sql::QUEUE_ENQUEUE_HANDLER,
            ),
            (
                "nodes/v1/queue/enqueue/enqueue.test.json",
                tests_of::SQL_ENQUEUE,
            ),
            (
                "workflows/v1/queue/enqueue/enqueue.json",
                sql::QUEUE_ENQUEUE_WORKFLOW,
            ),
        ],
        &[
            (
                "nodes/v1/queue/enqueue/enqueue.contract.json",
                QUEUE_ENQUEUE_CONTRACT,
            ),
            ("nodes/v1/queue/enqueue/enqueue.mjs", QUEUE_ENQUEUE_HANDLER),
            (
                "nodes/v1/queue/enqueue/enqueue.test.json",
                tests_of::MEM_ENQUEUE,
            ),
            (
                "workflows/v1/queue/enqueue/enqueue.json",
                QUEUE_ENQUEUE_WORKFLOW,
            ),
        ],
    )
}

fn mail_block_template(version: &str) -> BlockTemplate {
    let mut template = block(
        "@blok/mail",
        "mail",
        version,
        "Transactional email modular block: template rendering & delivery.",
        &["resend", "smtp"],
        &[
            ("nodes/v1/mail/send/send.contract.json", MAIL_SEND_CONTRACT),
            ("nodes/v1/mail/send/send.mjs", MAIL_SEND_HANDLER),
            (MAIL_SMTP_PATH, MAIL_SMTP_CLIENT),
            ("nodes/v1/mail/send/send.test.json", tests_of::MAIL),
            (
                "nodes/v2/mail/send/send.contract.json",
                MAIL_SEND_CONTRACT_V2,
            ),
            (
                "nodes/v2/mail/send/send.mjs",
                include_str!("../blocks/mail/nodes/v2/mail/send/send.mjs"),
            ),
            (MAIL_SMTP_PATH_V2, MAIL_SMTP_CLIENT),
            (
                "nodes/v2/mail/send/send.test.json",
                include_str!("../blocks/mail/nodes/v2/mail/send/send.test.json"),
            ),
            ("workflows/v1/mail/send/send.json", MAIL_SEND_WORKFLOW),
        ],
    );
    // Only the `smtp` adapter needs the SMTP client. A Resend that did not answer may have sent the
    // mail (its idempotency key makes the retry safe); one that answered 429 did not.
    let over_http = MAIL_SEND_CONTRACT_V2.replace(
        r#""nothingDone": ["upstream_unavailable"]"#,
        r#""nothingDone": ["rate_limited"]"#,
    );
    template.adapter_files.insert(
        "resend".to_owned(),
        to_files(&[
            (MAIL_SMTP_PATH, ""),
            (MAIL_SMTP_PATH_V2, ""),
            ("nodes/v2/mail/send/send.contract.json", &over_http),
        ]),
    );
    template
}

fn webhooks_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/webhooks",
            "webhooks",
            version,
            "Signed outbound & verified inbound webhooks modular block with HMAC protection.",
        ),
        &["memory", "sql"],
        &[
            (
                "nodes/v1/webhooks/deliver/deliver.contract.json",
                sql::WEBHOOK_DELIVER_CONTRACT,
            ),
            (
                "nodes/v1/webhooks/deliver/deliver.mjs",
                sql::WEBHOOK_DELIVER_HANDLER,
            ),
            (
                "nodes/v1/webhooks/deliver/deliver.test.json",
                tests_of::SQL_DELIVER,
            ),
            (
                "workflows/v1/webhooks/deliver/deliver.json",
                sql::WEBHOOK_DELIVER_WORKFLOW,
            ),
            ("migrations/blok_webhooks.sql", sql::WEBHOOK_MIGRATION),
        ],
        &[
            (
                "nodes/v1/webhooks/deliver/deliver.contract.json",
                WEBHOOK_DELIVER_CONTRACT,
            ),
            (
                "nodes/v1/webhooks/deliver/deliver.mjs",
                WEBHOOK_DELIVER_HANDLER,
            ),
            (
                "nodes/v1/webhooks/deliver/deliver.test.json",
                tests_of::MEM_DELIVER,
            ),
            (
                "workflows/v1/webhooks/deliver/deliver.json",
                WEBHOOK_DELIVER_WORKFLOW,
            ),
            // `memory` keeps its own SQLite file: no migration.
            ("migrations/blok_webhooks.sql", ""),
        ],
    )
}

fn teams_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/teams",
            "teams",
            version,
            "Multi-tenant teams & RBAC modular block using ${auth.*}.",
        ),
        &["memory", "sql", "drizzle"],
        &[
            (
                "nodes/v1/teams/create/create.contract.json",
                sql::TEAMS_CREATE_CONTRACT,
            ),
            (
                "nodes/v1/teams/create/create.mjs",
                sql::TEAMS_CREATE_HANDLER,
            ),
            (
                "nodes/v1/teams/create/create.test.json",
                tests_of::SQL_TEAMS,
            ),
            (
                "workflows/v1/teams/create/create.json",
                sql::TEAMS_CREATE_WORKFLOW,
            ),
            ("migrations/blok_teams.sql", sql::TEAMS_MIGRATION),
        ],
        &[
            (
                "nodes/v1/teams/create/create.contract.json",
                TEAMS_CREATE_CONTRACT,
            ),
            ("nodes/v1/teams/create/create.mjs", TEAMS_CREATE_HANDLER),
            (
                "nodes/v1/teams/create/create.test.json",
                tests_of::MEM_TEAMS,
            ),
            (
                "workflows/v1/teams/create/create.json",
                TEAMS_CREATE_WORKFLOW,
            ),
            // `memory` keeps its own SQLite file: no migration.
            ("migrations/blok_teams.sql", ""),
        ],
    )
}

/// `@blok/ledger` (ADR 0044 §3): its ejected tree lives as real files under `blocks/ledger/`.
macro_rules! ledger_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../blocks/ledger/", $path)))),*]
    };
}

/// A double-entry ledger in the project database: balanced postings, derived balances, holds.
fn ledger_block_template(version: &str) -> BlockTemplate {
    const FILES: &[(&str, &str)] = ledger_files![
        "migrations/blok_ledger.sql",
        "nodes/v1/ledger/post/post.contract.json",
        "nodes/v1/ledger/post/post.mjs",
        "nodes/v1/ledger/post/post.test.json",
        "nodes/v1/ledger/balance/balance.contract.json",
        "nodes/v1/ledger/balance/balance.mjs",
        "nodes/v1/ledger/balance/balance.test.json",
        "nodes/v1/ledger/hold/hold.contract.json",
        "nodes/v1/ledger/hold/hold.mjs",
        "nodes/v1/ledger/hold/hold.test.json",
        "nodes/v1/ledger/release/release.contract.json",
        "nodes/v1/ledger/release/release.mjs",
        "nodes/v1/ledger/release/release.test.json",
        "nodes/v1/ledger/entries/entries.contract.json",
        "nodes/v1/ledger/entries/entries.mjs",
        "nodes/v1/ledger/entries/entries.test.json",
        "workflows/v1/ledger/post-transaction/post-transaction.json",
        "workflows/v1/ledger/balance/balance.json",
        "workflows/v1/ledger/my-balance/my-balance.json",
        "workflows/v1/ledger/entries/entries.json",
        "workflows/v1/ledger/hold/hold.json",
        "workflows/v1/ledger/release/release.json",
        "workflows/v1/ledger/capture/capture.json",
        "workflows/v1/ledger/expire-holds/expire-holds.json",
        "queries/ledger/expire-holds.sql",
    ];
    block(
        "@blok/ledger",
        "ledger",
        version,
        "Double-entry ledger modular block: balanced idempotent postings, derived balances, holds (wallets, credits, marketplaces).",
        &["sql", "drizzle"],
        FILES,
    )
}

/// `@blok/audit` (ADR 0044): an append-only, hash-chained audit trail. Its sources are the files
/// under `blocks/audit/`, the tree the app gets; its table is a migration, never DDL in a handler.
fn audit_block_template(version: &str) -> BlockTemplate {
    macro_rules! audit_files {
        ($($path:literal),* $(,)?) => {
            [$(($path, include_str!(concat!("../blocks/audit/", $path)))),*]
        };
    }
    let files = audit_files![
        "migrations/blok_audit.sql",
        "migrations/blok_audit_2.sql",
        "migrations/blok_audit_append_only.postgres.sql",
        "lib/audit/module.json",
        "lib/audit/chain.mjs",
        "nodes/v1/audit/append/append.contract.json",
        "nodes/v1/audit/append/append.mjs",
        "nodes/v1/audit/append/append.test.json",
        "nodes/v1/audit/seal/seal.contract.json",
        "nodes/v1/audit/seal/seal.mjs",
        "nodes/v1/audit/seal/seal.test.json",
        "nodes/v1/audit/verify/verify.contract.json",
        "nodes/v1/audit/verify/verify.mjs",
        "nodes/v1/audit/verify/verify.test.json",
        "nodes/v1/audit/query/query.contract.json",
        "nodes/v1/audit/query/query.mjs",
        "nodes/v1/audit/query/query.test.json",
        "workflows/v1/audit/events/events.json",
        "workflows/v1/audit/verify/verify.json",
        "workflows/v1/audit/seal/seal.json",
        "nodes/v1/audit/ship/ship.contract.json",
        "nodes/v1/audit/ship/ship.mjs",
        "nodes/v1/audit/ship/ship.test.json",
        "workflows/v1/audit/ship/ship.json",
    ];
    block(
        "@blok/audit",
        "audit",
        version,
        "Append-only, hash-chained audit trail: who changed what, sealed by cron, verified on demand; --with ship sends the seals out of the database.",
        &["sql", "drizzle"],
        &files,
    )
}

/// `@blok/flags` (ADR 0044): feature flags in the project database, per subject, team, attribute
/// and stable percentage. Its sources are the files under `blocks/flags/`, the tree the app gets.
fn flags_block_template(version: &str) -> BlockTemplate {
    macro_rules! flags_file {
        ($path:literal) => {
            ($path, include_str!(concat!("../blocks/flags/", $path)))
        };
    }
    block(
        "@blok/flags",
        "flags",
        version,
        "Feature flags in the project database: rules per user, team or attribute and a stable percentage rollout.",
        &["sql", "drizzle"],
        &[
            flags_file!("migrations/blok_flags.sql"),
            flags_file!("nodes/v1/flags/evaluate/evaluate.contract.json"),
            flags_file!("nodes/v1/flags/evaluate/evaluate.mjs"),
            flags_file!("nodes/v1/flags/evaluate/evaluate.test.json"),
            flags_file!("nodes/v1/flags/set/set.contract.json"),
            flags_file!("nodes/v1/flags/set/set.mjs"),
            flags_file!("nodes/v1/flags/set/set.test.json"),
            flags_file!("nodes/v1/flags/list/list.contract.json"),
            flags_file!("nodes/v1/flags/list/list.mjs"),
            flags_file!("nodes/v1/flags/list/list.test.json"),
            flags_file!("workflows/v1/flags/evaluate/evaluate.json"),
            flags_file!("workflows/v1/flags/set/set.json"),
            flags_file!("workflows/v1/flags/list/list.json"),
        ],
    )
}

/// `@blok/privacy` (BLOK-85): LGPD/GDPR data-subject rights. Consents are insert-only history;
/// export and erasure follow the app's privacy map, the table `blok_privacy_map` its own
/// migrations fill (identifiers only from there, checked and quoted; values bound). Its erase and
/// export workflows append to `@blok/audit`.
fn privacy_block_template(version: &str) -> BlockTemplate {
    macro_rules! privacy_files {
        ($($path:literal),* $(,)?) => {
            [$(($path, include_str!(concat!("../blocks/privacy/", $path)))),*]
        };
    }
    let files = privacy_files![
        "migrations/blok_privacy.sql",
        "lib/privacy/module.json",
        "lib/privacy/map.mjs",
        "nodes/v1/privacy/consent-record/consent-record.contract.json",
        "nodes/v1/privacy/consent-record/consent-record.mjs",
        "nodes/v1/privacy/consent-record/consent-record.test.json",
        "nodes/v1/privacy/export/export.contract.json",
        "nodes/v1/privacy/export/export.mjs",
        "nodes/v1/privacy/export/export.test.json",
        "nodes/v1/privacy/erase/erase.contract.json",
        "nodes/v1/privacy/erase/erase.mjs",
        "nodes/v1/privacy/erase/erase.test.json",
        "workflows/v1/privacy/consent/consent.json",
        "workflows/v1/privacy/export/export.json",
        "workflows/v1/privacy/export-subject/export-subject.json",
        "workflows/v1/privacy/erase/erase.json",
        "workflows/v1/privacy/consents/consents.json",
        "queries/privacy/current-consents.sql",
    ];
    block(
        "@blok/privacy",
        "privacy",
        version,
        "LGPD/GDPR data-subject rights: consent history, export and erasure (delete, anonymize or keep) from the app's privacy map, each erasure receipted and audited (needs @blok/audit).",
        &["sql", "drizzle"],
        &files,
    )
}

fn approvals_block_template(version: &str) -> BlockTemplate {
    macro_rules! approvals_files {
        ($($path:literal),* $(,)?) => {
            [$(($path, include_str!(concat!("../blocks/approvals/", $path)))),*]
        };
    }
    let files = approvals_files![
        "migrations/blok_approvals.sql",
        "nodes/v1/approvals/close/close.contract.json",
        "nodes/v1/approvals/close/close.mjs",
        "nodes/v1/approvals/close/close.test.json",
        "nodes/v1/approvals/decide/decide.contract.json",
        "nodes/v1/approvals/decide/decide.mjs",
        "nodes/v1/approvals/decide/decide.test.json",
        "nodes/v1/approvals/lib/lib.mjs",
        "nodes/v1/approvals/lib/module.json",
        "nodes/v1/approvals/open/open.contract.json",
        "nodes/v1/approvals/open/open.mjs",
        "nodes/v1/approvals/open/open.test.json",
        "nodes/v1/approvals/record/record.contract.json",
        "nodes/v1/approvals/record/record.mjs",
        "nodes/v1/approvals/record/record.test.json",
        "nodes/v1/approvals/view/view.contract.json",
        "nodes/v1/approvals/view/view.mjs",
        "nodes/v1/approvals/view/view.test.json",
        "queries/approvals/history.sql",
        "queries/approvals/pending.sql",
        "queries/approvals/withdraw.sql",
        "templates/approvals/email.html",
        "templates/approvals/page.html",
        "workflows/v1/approvals/answer/answer.json",
        "workflows/v1/approvals/ask/ask.json",
        "workflows/v1/approvals/decide/decide.json",
        "workflows/v1/approvals/deliver-email/deliver-email.json",
        "workflows/v1/approvals/history/history.json",
        "workflows/v1/approvals/page/page.json",
        "workflows/v1/approvals/pending/pending.json",
        "workflows/v1/approvals/press/press.json",
    ];
    block(
        "@blok/approvals",
        "approvals",
        version,
        "A person's answer as a workflow step: approve or refuse, a text or a form, by e-mail link, in the app, or by Slack, Telegram and WhatsApp buttons (catalog recipes), with a time limit, a reminder, a second round of people and an exportable trail (needs @blok/mail).",
        &["sql", "drizzle"],
        &files,
    )
}

const AUTH_VERIFY_CONTRACT: &str = r#"{
  "id": "auth/verify-credentials@1",
  "description": "Verifies email/password credentials against the {{ADAPTER}} user store. Unknown emails are refused unless the step passes allowSignup: true. Returns a 15-minute access token and a single-use refresh token (auth/refresh@1) for a 30-day session. Signs HS256 tokens with the jwt connection: `blokctl serve` binds it to its BLOK_JWT_SECRET unless the project binds its own. Without it (`blokctl dev`) it returns a dev: token, which only `blokctl dev` accepts.",
  "input": {
    "type": "object",
    "properties": {
      "email": { "type": "string" },
      "password": { "type": "string" },
      "allowSignup": { "type": "boolean" }
    },
    "required": ["email", "password"]
  },
  "output": {
    "type": "object",
    "properties": {
      "userId": { "type": "string" },
      "token": { "type": "string" },
      "expiresIn": { "type": "integer" },
      "refreshToken": { "type": "string" }
    },
    "required": ["userId", "token", "expiresIn", "refreshToken"],
    "additionalProperties": false
  },
  "errors": ["invalid_credentials"],
  "effects": ["db"],
  "connections": {
    "jwt": { "provider": "jwt", "optional": true },
    "db": { "provider": "sqlite", "optional": true }
  }
}
"#;

const AUTH_REFRESH_CONTRACT: &str = r#"{
  "id": "auth/refresh@1",
  "description": "Exchanges a refresh token for a new access token and a new refresh token ({{ADAPTER}} store). Each refresh token works once; presenting a spent one ends its whole session. A session lasts 30 days from sign-in.",
  "input": {
    "type": "object",
    "properties": { "refreshToken": { "type": "string" } },
    "required": ["refreshToken"]
  },
  "output": {
    "type": "object",
    "properties": {
      "userId": { "type": "string" },
      "token": { "type": "string" },
      "expiresIn": { "type": "integer" },
      "refreshToken": { "type": "string" }
    },
    "required": ["userId", "token", "expiresIn", "refreshToken"],
    "additionalProperties": false
  },
  "errors": ["invalid_refresh_token"],
  "effects": ["db"],
  "connections": {
    "jwt": { "provider": "jwt", "optional": true },
    "db": { "provider": "sqlite", "optional": true }
  }
}
"#;

const AUTH_PROFILE_CONTRACT: &str = r#"{
  "id": "auth/profile@1",
  "description": "Loads the authenticated user profile from the {{ADAPTER}} store.",
  "input": {
    "type": "object",
    "properties": { "subject": { "type": "string" } },
    "required": ["subject"]
  },
  "output": {
    "type": "object",
    "properties": { "subject": { "type": "string" }, "adapter": { "type": "string" } },
    "required": ["subject", "adapter"],
    "additionalProperties": false
  },
  "errors": ["unknown_user"],
  "effects": ["db"],
  "connections": { "db": { "provider": "sqlite", "optional": true } }
}
"#;

const AUTH_LOGIN_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "auth/login",
  "description": "Signs in a user using the {{ADAPTER}} auth block.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/login", "body": { "type": "object", "properties": { "email": { "type": "string", "format": "email" }, "password": { "type": "string" }, "totpCode": { "type": ["string", "null"] } }, "required": ["email", "password"] }, "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_credentials": 401 } }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/verify-credentials@1",
      "inputs": {
        "email": "${request.body.email}",
        "password": "${request.body.password}",
        "allowSignup": false
      },
      "connect": { "jwt": "jwt", "db": "blocks-db" }
    }
  ]
}
"#;

const AUTH_REFRESH_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "auth/refresh",
  "description": "Renews a session: a new access token and a new refresh token ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/refresh", "body": { "type": "object", "properties": { "refreshToken": { "type": "string" } }, "required": ["refreshToken"] }, "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_refresh_token": 401 } }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/refresh@1",
      "inputs": { "refreshToken": "${request.body.refreshToken}" },
      "connect": { "jwt": "jwt", "db": "blocks-db" }
    }
  ]
}
"#;

const AUTH_ME_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "auth/me",
  "description": "Returns the currently authenticated principal ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "GET", "path": "/auth/me", "auth": { "mode": "required" }, "errors": { "unknown_user": 401 } }
  },
  "steps": [
    {
      "name": "me",
      "node": "auth/profile@1",
      "inputs": { "subject": "${auth.subject}" },
      "connect": { "db": "blocks-db" }
    }
  ]
}
"#;

const BILLING_INVOICE_CONTRACT: &str = r#"{
  "id": "billing/record-invoice@1",
  "description": "Persists an invoice in the {{ADAPTER}} store.",
  "input": {
    "type": "object",
    "properties": { "amount": { "type": "integer" }, "currency": { "type": "string" } },
    "required": ["amount"]
  },
  "output": {
    "type": "object",
    "properties": { "invoiceId": { "type": "string" } },
    "required": ["invoiceId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"],
  "connections": { "db": { "provider": "sqlite", "optional": true } }
}
"#;

const BILLING_CHECKOUT_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "billing/checkout",
  "description": "Records an invoice using the {{ADAPTER}} billing block.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/billing/checkout",
      "body": { "type": "object", "properties": { "amount": { "type": "integer" } }, "required": ["amount"] },
      "status": 201,
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "invoice",
      "node": "billing/record-invoice@1",
      "inputs": { "amount": "${request.body.amount}", "currency": "USD" },
      "connect": { "db": "blocks-db" }
    }
  ]
}
"#;

const NOTIF_DISPATCH_CONTRACT: &str = r#"{
  "id": "notifications/dispatch@1",
  "description": "Dispatches a multi-channel notification ({{ADAPTER}}).",
  "input": {
    "type": "object",
    "properties": { "recipient": { "type": "string" }, "message": { "type": "string" } },
    "required": ["recipient", "message"]
  },
  "output": {
    "type": "object",
    "properties": { "delivered": { "type": "boolean" } },
    "required": ["delivered"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["network"],
  "connections": { "db": { "provider": "sqlite", "optional": true } }
}
"#;

const NOTIF_SEND_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "notifications/send",
  "description": "Sends a notification ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/notifications/send", "body": { "type": "object", "properties": { "recipient": { "type": "string" }, "message": { "type": "string" } }, "required": ["recipient", "message"] }, "status": 202, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
  "steps": [
    {
      "name": "send",
      "node": "notifications/dispatch@1",
      "inputs": { "recipient": "${request.body.recipient}", "message": "${request.body.message}" },
      "connect": { "db": "blocks-db" }
    }
  ]
}
"#;

const QUEUE_ENQUEUE_CONTRACT: &str = r#"{
  "id": "queue/enqueue-job@1",
  "description": "Enqueues a durable background job on the {{ADAPTER}} broker.",
  "input": {
    "type": "object",
    "properties": { "queue": { "type": "string" }, "payload": {} },
    "required": ["queue", "payload"]
  },
  "output": {
    "type": "object",
    "properties": { "jobId": { "type": "string" } },
    "required": ["jobId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"],
  "connections": { "db": { "provider": "sqlite", "optional": true } }
}
"#;

const QUEUE_ENQUEUE_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "queue/enqueue",
  "description": "Pushes a background job to a named queue ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/queues/:queue/jobs",
      "body": { "description": "The payload of the job: any JSON." },
      "status": 202,
      "auth": { "mode": "required", "roles": ["admin"] },
      "idempotency": { "required": true },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "job",
      "node": "queue/enqueue-job@1",
      "inputs": { "queue": "${request.params.queue}", "payload": "${request.body}" },
      "connect": { "db": "dispatch-db" }
    }
  ]
}
"#;

const MAIL_SMTP_PATH: &str = "nodes/v1/mail/send/smtp.mjs";
const MAIL_SMTP_PATH_V2: &str = "nodes/v2/mail/send/smtp.mjs";
/// `mail/send-template@2` says why a mail failed and whether it may be sent again (BLOK-388).
const MAIL_SEND_CONTRACT_V2: &str =
    include_str!("../blocks/mail/nodes/v2/mail/send/send.contract.json");
const MAIL_SMTP_CLIENT: &str = include_str!("../blocks/mail/nodes/v1/mail/send/smtp.mjs");

const MAIL_SEND_CONTRACT: &str = r#"{
  "id": "mail/send-template@1",
  "description": "Renders and sends a transactional email via {{ADAPTER}}.",
  "input": {
    "type": "object",
    "properties": {
      "to": { "type": "string" },
      "template": { "type": "string", "description": "The mail's kind; its body too when html and text are absent." },
      "subject": { "type": "string" },
      "html": { "type": "string", "description": "The body as HTML (render/template@1 writes one)." },
      "text": { "type": "string", "description": "The body as plain text, alone or beside html." },
      "replyTo": { "type": "string" },
      "idempotencyKey": { "type": "string", "description": "The provider sends one key once; the step's own key when absent." }
    },
    "required": ["to", "template", "subject"]
  },
  "output": {
    "type": "object",
    "properties": { "messageId": { "type": "string" } },
    "required": ["messageId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input", "mail_not_configured"],
  "errorMeanings": { "mail_not_configured": "Under serve the mail connection is empty (no apiKey for resend, no host for smtp): nothing was sent." },
  "effects": ["network"],
  "connections": { "mail": { "provider": "{{ADAPTER}}", "optional": true } }
}
"#;

const MAIL_SEND_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "mail/send",
  "description": "Sends a transactional email ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/mail/send",
      "body": { "type": "object", "properties": { "to": { "type": "string" }, "template": { "type": "string" }, "subject": { "type": "string" }, "html": { "type": "string" }, "text": { "type": "string" }, "replyTo": { "type": "string" } }, "required": ["to", "template", "subject"] },
      "status": 202,
      "auth": { "mode": "required", "roles": ["admin"] },
      "errors": { "invalid_input": 400, "mail_not_configured": 503, "unauthorized": 502, "provider_rejected": 502, "quota_exceeded": 503, "rate_limited": 503, "upstream_unavailable": 503, "maybe_sent": 502 }
    }
  },
  "steps": [
    {
      "name": "mail",
      "node": "mail/send-template@2",
      "inputs": {
        "to": "${request.body.to}",
        "template": "${request.body.template}",
        "subject": "${request.body.subject}",
        "html": "${request.body.html}",
        "text": "${request.body.text}",
        "replyTo": "${request.body.replyTo}"
      },
      "connect": { "mail": "mail" }
    }
  ]
}
"#;

const WEBHOOK_DELIVER_CONTRACT: &str = r#"{
  "id": "webhooks/deliver@1",
  "description": "Signs and delivers an outbound webhook event ({{ADAPTER}}).",
  "input": {
    "type": "object",
    "properties": {
      "url": { "type": "string" },
      "event": { "type": "string" },
      "payload": {},
      "secret": { "type": ["string", "null"], "description": "This endpoint's own signing secret, which its receiver verifies with (scheme \"blok\"); the webhooks connection's secret signs when it is null or absent." }
    },
    "required": ["url", "event", "payload"]
  },
  "output": {
    "type": "object",
    "properties": { "deliveryId": { "type": "string" }, "status": { "type": "integer" } },
    "required": ["deliveryId", "status"],
    "additionalProperties": false
  },
  "idempotent": true,
  "retries": 3,
  "errors": ["invalid_input"],
  "effects": ["network"],
  "connections": {
    "webhooks": { "provider": "webhooks" },
    "db": { "provider": "sqlite", "optional": true }
  }
}
"#;

const WEBHOOK_DELIVER_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "webhooks/deliver",
  "description": "Delivers a signed outbound webhook ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/webhooks/deliver", "body": { "type": "object", "properties": { "url": { "type": "string" }, "event": { "type": "string" }, "payload": {} }, "required": ["url", "event", "payload"] }, "status": 200, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
  "steps": [
    {
      "name": "deliver",
      "node": "webhooks/deliver@1",
      "inputs": {
        "url": "${request.body.url}",
        "event": "${request.body.event}",
        "payload": "${request.body.payload}"
      },
      "connect": { "webhooks": "webhooks", "db": "blocks-db" }
    }
  ]
}
"#;

const TEAMS_CREATE_CONTRACT: &str = r#"{
  "id": "teams/create@1",
  "description": "Creates a tenant-scoped team owned by the authenticated principal ({{ADAPTER}}).",
  "input": {
    "type": "object",
    "properties": { "ownerId": { "type": "string" }, "name": { "type": "string", "pattern": "\\S" } },
    "required": ["ownerId", "name"]
  },
  "output": {
    "type": "object",
    "properties": { "teamId": { "type": "string" }, "name": { "type": "string" } },
    "required": ["teamId", "name"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["db"],
  "connections": { "db": { "provider": "sqlite", "optional": true } }
}
"#;

const TEAMS_CREATE_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "teams/create",
  "description": "Creates a team for the authenticated user ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/teams",
      "body": { "type": "object", "properties": { "name": { "type": "string", "pattern": "\\S" } }, "required": ["name"] },
      "status": 201,
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "team",
      "node": "teams/create@1",
      "inputs": { "ownerId": "${auth.subject}", "name": "${request.body.name}" },
      "connect": { "db": "blocks-db" }
    }
  ]
}
"#;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::Value;

    use super::{builtin_block_catalog, find_builtin_block};
    use crate::layer2::{BlockTemplate, add_block, upgrade_block};

    /// Handles a handler reads through `ctx?.connections?.<handle>`.
    fn handles_read_by(handler: &str) -> BTreeSet<String> {
        handler
            .split("connections?.")
            .skip(1)
            .filter_map(|rest| {
                let handle: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                (!handle.is_empty()).then_some(handle)
            })
            .collect()
    }

    /// Every block with every adapter it supports, with every optional feature that adapter takes
    /// (`tenants` goes with neither `provider` nor `social`, so `auth` comes once without it and once
    /// without them).
    fn variants() -> Vec<(BlockTemplate, String)> {
        let mut out = Vec::new();
        for block in builtin_block_catalog() {
            for adapter in &block.supported_adapters {
                for without in [&["tenants"][..], &["provider", "social"]] {
                    let all: Vec<String> = crate::block_features::block_features(&block.slug)
                        .iter()
                        .filter(|f| adapter != "memory" && !without.contains(&f.name))
                        .map(|f| f.name.to_owned())
                        .collect();
                    let selected =
                        crate::block_features::with_features(&block, adapter, &all).unwrap();
                    out.push((selected, adapter.clone()));
                    if block.slug != "auth" || adapter == "memory" {
                        break;
                    }
                }
            }
        }
        out
    }

    /// The `(path, content)` ejected with `adapter`, rendered, for paths ending in `suffix`.
    fn rendered(block: &BlockTemplate, adapter: &str, suffix: &str) -> Vec<(String, String)> {
        block
            .files_for(adapter)
            .into_iter()
            .filter(|f| f.relative_path.ends_with(suffix))
            .map(|f| (f.relative_path, f.content.replace("{{ADAPTER}}", adapter)))
            .collect()
    }

    fn file(block: &BlockTemplate, adapter: &str, path: &str) -> String {
        rendered(block, adapter, path).remove(0).1
    }

    fn workflow_steps(block: &BlockTemplate, adapter: &str) -> Vec<Value> {
        rendered(block, adapter, ".json")
            .into_iter()
            .filter(|(path, _)| path.starts_with("workflows/"))
            .flat_map(|(_, raw)| {
                let wf: Value = serde_json::from_str(&raw).unwrap();
                wf["steps"].as_array().cloned().unwrap_or_default()
            })
            .collect()
    }

    fn declared_connections(contract: &Value) -> BTreeMap<String, Value> {
        contract["connections"]
            .as_object()
            .map(|m| m.clone().into_iter().collect())
            .unwrap_or_default()
    }

    #[test]
    fn every_connection_a_block_handler_reads_is_declared_and_bound() {
        for (block, adapter) in variants() {
            let steps = workflow_steps(&block, &adapter);
            for (contract_path, raw) in rendered(&block, &adapter, ".contract.json") {
                let contract: Value = serde_json::from_str(&raw).unwrap();
                let declared = declared_connections(&contract);
                let handler_path = contract_path.replace(".contract.json", ".mjs");
                for handle in handles_read_by(&file(&block, &adapter, &handler_path)) {
                    assert!(
                        declared.contains_key(&handle),
                        "{handler_path} ({adapter}) reads ctx.connections.{handle}, undeclared in {contract_path}"
                    );
                }
                let node_id = contract["id"].as_str().unwrap();
                for step in steps.iter().filter(|s| s["node"] == node_id) {
                    for handle in declared.keys() {
                        assert!(
                            step["connect"][handle].is_string(),
                            "{} ({adapter}) step {} does not bind connection \"{handle}\"",
                            block.name,
                            step["name"]
                        );
                    }
                    for (bound, _) in step["connect"].as_object().into_iter().flatten() {
                        assert!(
                            declared.contains_key(bound),
                            "{} ({adapter}) step {} binds undeclared connection \"{bound}\"",
                            block.name,
                            step["name"]
                        );
                    }
                }
            }
        }
    }

    /// ADR 0020: every adapter but `memory` keeps a data block's rows in the project database
    /// through `ctx.sql`, never in a file of its own, and declares the `db` effect that lends it.
    #[test]
    fn data_blocks_keep_their_rows_in_the_project_database_except_with_memory() {
        let mut host_sql_variants = 0;
        for (block, adapter) in variants() {
            for (contract_path, raw) in rendered(&block, &adapter, ".contract.json") {
                let contract: Value = serde_json::from_str(&raw).unwrap();
                let handler = file(
                    &block,
                    &adapter,
                    &contract_path.replace(".contract.json", ".mjs"),
                );
                let effects = contract["effects"].as_array().cloned().unwrap_or_default();
                // A handler reaches `ctx.sql` itself or through the auth module (`openSession`, ...).
                // One that never names `ctx` cannot.
                let via_module = adapter != "memory"
                    && handler.contains("../lib/lib.mjs")
                    && handler.contains("ctx");
                if handler.contains("ctx.sql(") || via_module {
                    host_sql_variants += 1;
                    assert_ne!(adapter, "memory", "{contract_path}");
                    assert!(
                        effects.contains(&Value::from("db"))
                            || effects.contains(&Value::from("db.read")),
                        "{contract_path} ({adapter}) uses ctx.sql without effects: [\"db\"] or [\"db.read\"]"
                    );
                    assert!(!declared_connections(&contract).contains_key("db"));
                }
                let data_block = block.adapter_files.contains_key("memory");
                if data_block && adapter != "memory" {
                    for local_storage in ["sqlite", "node:fs"] {
                        assert!(
                            !handler.contains(local_storage),
                            "{contract_path} ({adapter}) still uses {local_storage}"
                        );
                    }
                }
            }
        }
        // sql + drizzle: auth 40 nodes x2 (10 of them the OpenID Connect provider's, 6 of social), and
        // the other 24 again x2 with tenants; sql: billing, webhooks; notifications 5 nodes;
        // sql + nats: queue x2; sql + drizzle: teams x2; ledger 5 nodes x2; audit 5 nodes x2;
        // flags 3 nodes x2; privacy 3 nodes x2; approvals 5 nodes x2; agent 9 nodes x12.
        assert_eq!(
            host_sql_variants,
            80 + 48 + 2 + 5 + 2 + 2 + 10 + 10 + 6 + 6 + 10 + 108
        );
    }

    #[test]
    fn adapter_files_only_replace_files_the_block_has() {
        for block in builtin_block_catalog() {
            for (adapter, files) in &block.adapter_files {
                assert!(block.supported_adapters.contains(adapter), "{}", block.name);
                for f in files {
                    assert!(
                        block
                            .files
                            .iter()
                            .any(|b| b.relative_path == f.relative_path),
                        "{} {adapter}: {} replaces nothing",
                        block.name,
                        f.relative_path
                    );
                }
            }
        }
    }

    #[test]
    fn required_runtimes_can_run_every_block_handler() {
        use blok_domain::{RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3};

        for (block, adapter) in variants() {
            assert!(!block.required_runtimes.is_empty(), "{}", block.name);
            for file in block
                .files_for(&adapter)
                .iter()
                .filter(|f| f.relative_path.starts_with("nodes/"))
            {
                if file.relative_path.ends_with(".contract.json")
                    || file.relative_path.ends_with(".test.json")
                    || file.relative_path.ends_with("/module.json")
                {
                    continue;
                }
                let Some((_, ext)) = file.relative_path.rsplit_once('.') else {
                    panic!("{} has no extension", file.relative_path);
                };
                let runners: &[&str] = match ext {
                    "mjs" | "js" | "ts" => &[RUNTIME_NODEJS, RUNTIME_BUN],
                    "py" => &[RUNTIME_PYTHON3],
                    other => panic!("{}: unexpected handler extension .{other}", block.name),
                };
                for runtime in &block.required_runtimes {
                    assert!(
                        runners.contains(&runtime.as_str()),
                        "{} declares {runtime}, which cannot run {}",
                        block.name,
                        file.relative_path
                    );
                }
            }
        }
    }

    #[test]
    fn auth_login_refuses_unknown_users_unless_signup_is_enabled() {
        let auth = find_builtin_block("@blok/auth").unwrap();
        for adapter in &auth.supported_adapters {
            // Sign-in asks for the second factor (@2) where there is one; `memory` has none.
            let login_node = if adapter == "memory" {
                "auth/verify-credentials@1"
            } else {
                "auth/verify-credentials@2"
            };
            let login_step = workflow_steps(&auth, adapter)
                .into_iter()
                .find(|s| s["node"] == login_node)
                .unwrap();
            assert_eq!(login_step["inputs"]["allowSignup"], Value::Bool(false));
            let handler = file(
                &auth,
                adapter,
                "v1/auth/verify-credentials/verify-credentials.mjs",
            );
            let lib = file(&auth, adapter, "lib/lib.mjs");
            let signs_up = "if (!row && input.allowSignup === true)";
            assert!(handler.contains(signs_up) || lib.contains(signs_up));
            let inserts = |code: &str| code.matches("INSERT INTO blok_auth_users").count();
            // `memory` inserts itself; the project-database adapters through the module's createUser.
            assert_eq!(
                inserts(&handler) + inserts(&lib) * usize::from(adapter != "memory"),
                1
            );
        }
    }

    #[test]
    fn signing_blocks_require_their_secret_connection() {
        for (block_name, handle, handler_name) in [
            ("@blok/storage", "storage", "presign/presign.mjs"),
            ("@blok/webhooks", "webhooks", "deliver/deliver.mjs"),
        ] {
            let block = find_builtin_block(block_name).unwrap();
            for adapter in &block.supported_adapters {
                let (_, raw) = rendered(&block, adapter, ".contract.json").remove(0);
                let contract: Value = serde_json::from_str(&raw).unwrap();
                assert_ne!(
                    contract["connections"][handle]["optional"],
                    Value::Bool(true),
                    "{block_name} must fail closed without its {handle} connection"
                );
                assert!(
                    !file(&block, adapter, handler_name)
                        .contains(&format!("connections?.{handle}?.secret ||")),
                    "{block_name} falls back to a hardcoded signing secret"
                );
            }
        }
    }

    /// No block ejects a route that acts for anyone who calls it: sending mail, notifications or
    /// signed webhooks, issuing upload URLs or invoices needs a signed-in caller (an admin for
    /// the first three), and the sign-in routes are rate limited.
    #[test]
    fn every_ejected_write_route_is_guarded() {
        for block in builtin_block_catalog() {
            for adapter in
                std::iter::once("memory").chain(block.adapter_files.keys().map(String::as_str))
            {
                for file in block.files_for(adapter) {
                    if !file.relative_path.starts_with("workflows/") {
                        continue;
                    }
                    let wf: serde_json::Value = serde_json::from_str(&file.content).unwrap();
                    let Some(http) = wf.pointer("/trigger/http") else {
                        continue;
                    };
                    if http["method"] == "GET" {
                        continue;
                    }
                    let path = http["path"].as_str().unwrap_or_default();
                    // Sign-in and OAuth endpoints (a client authenticates in the request) and the
                    // page an approver's secret link opens are rate limited; every other write
                    // needs a signed-in caller.
                    let own_proof = path.starts_with("/auth/")
                        || path.starts_with("/oauth/")
                        || path == "/approvals/:id";
                    let guarded = if own_proof {
                        http.get("rateLimit").is_some()
                    } else {
                        http.pointer("/auth/mode") == Some(&serde_json::json!("required"))
                    };
                    assert!(guarded, "{} ({adapter}) {path}", block.name);
                }
            }
        }
    }

    /// The blocks whose `sql` handlers take their tables from an ejected migration (ADR 0044).
    /// `@blok/auth` joins once its handlers stop creating their own.
    const MIGRATED: [(&str, &str); 4] = [
        ("billing", "blok_invoices"),
        ("notifications", "blok_notifications"),
        ("webhooks", "blok_webhook_deliveries"),
        ("teams", "blok_teams"),
    ];

    /// Table names after `keyword` (`INSERT INTO`, `CREATE TABLE IF NOT EXISTS`) in `text`.
    fn tables_after(text: &str, keyword: &str) -> BTreeSet<String> {
        text.split(keyword)
            .skip(1)
            .filter_map(|rest| {
                let name: String = rest
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                (!name.is_empty()).then_some(name)
            })
            .collect()
    }

    /// The migrations a block ejects with `adapter`, in order (`blok_<slug>.sql`, then later ones).
    fn block_migrations(block: &BlockTemplate, adapter: &str) -> Vec<(String, String)> {
        block
            .files_for(adapter)
            .into_iter()
            .filter(|f| f.relative_path.starts_with("migrations/blok_"))
            .map(|f| (f.relative_path, f.content))
            .collect()
    }

    /// BLOK-58: no `sql` handler of a migrated block runs DDL; every table it writes comes from
    /// the migration it ejects, which only creates (`IF NOT EXISTS`, so 2.x tables keep their
    /// rows). `memory` ejects no migration: it keeps its own SQLite file.
    #[test]
    fn migrated_blocks_eject_their_tables_and_handlers_run_no_ddl() {
        for (slug, table) in MIGRATED {
            let block = find_builtin_block(slug).unwrap();
            let major: u32 = block.version.split('.').next().unwrap().parse().unwrap();
            assert!(major >= 3, "{slug} {}", block.version);
            let migration_path = format!("migrations/blok_{slug}.sql");
            for adapter in &block.supported_adapters {
                let migrations = block_migrations(&block, adapter);
                if adapter == "memory" {
                    assert!(migrations.is_empty(), "{slug} memory ejects {migrations:?}");
                    continue;
                }
                assert_eq!(migrations[0].0, migration_path, "{slug}");
                let mut created = BTreeSet::new();
                for (path, migration) in &migrations {
                    created.extend(tables_after(migration, "CREATE TABLE IF NOT EXISTS"));
                    assert_eq!(
                        migration.matches("CREATE ").count(),
                        migration.matches(" IF NOT EXISTS ").count(),
                        "{path}: every CREATE is IF NOT EXISTS"
                    );
                    for verb in ["DROP ", "ALTER ", "DELETE ", "UPDATE ", "INSERT "] {
                        assert!(!migration.contains(verb), "{path} runs {verb}");
                    }
                }
                assert!(created.contains(table), "{slug}: {created:?}");
                for (path, handler) in rendered(&block, adapter, ".mjs") {
                    for ddl in ["CREATE ", "ALTER ", "DROP ", "ensureSchema"] {
                        assert!(!handler.contains(ddl), "{path} ({adapter}) runs {ddl}");
                    }
                    let written = tables_after(&handler, "INSERT INTO");
                    assert!(
                        written.is_subset(&created),
                        "{path}: {written:?} {created:?}"
                    );
                }
            }
        }
    }

    /// An app on a 2.x block (no migration) upgrades: every migration of the block is added, in
    /// order, with the next free numbers after the app's own, every other file is unchanged, and
    /// a second upgrade keeps the (maybe applied) migrations as they are.
    #[test]
    fn upgrading_a_2x_block_adds_its_migration_after_the_apps_own() {
        for (slug, _) in MIGRATED {
            let dir = std::env::temp_dir()
                .join(format!("blok-upgrade-mig-{slug}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("migrations")).unwrap();
            std::fs::write(dir.join("migrations/0001_app.sql"), "SELECT 1;\n").unwrap();
            let current = find_builtin_block(slug).unwrap();
            let shipped = block_migrations(&current, "sql");
            let mut legacy = current.clone();
            legacy.version = "2.2.0".to_owned();
            legacy
                .files
                .retain(|f| !f.relative_path.starts_with("migrations/blok_"));
            for files in legacy.adapter_files.values_mut() {
                files.retain(|f| !f.relative_path.starts_with("migrations/blok_"));
            }
            add_block(&dir, &legacy, "sql", false).unwrap();
            assert!(
                !dir.join(format!("migrations/0002_blok_{slug}.sql"))
                    .exists()
            );

            let report = upgrade_block(&dir, slug, &current).unwrap();
            assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
            let mut placed = Vec::new();
            for (n, (path, content)) in shipped.iter().enumerate() {
                let name = path.trim_start_matches("migrations/");
                let at = format!("migrations/{:04}_{name}", n + 2);
                assert!(report.added.contains(&at), "{at} {:?}", report.added);
                let ejected = std::fs::read_to_string(dir.join(&at)).unwrap();
                assert_eq!(&ejected, content, "{at}");
                std::fs::write(dir.join(&at), "-- applied\n").unwrap();
                placed.push(at);
            }
            upgrade_block(&dir, slug, &current).unwrap();
            for at in &placed {
                let kept = std::fs::read_to_string(dir.join(at)).unwrap();
                assert_eq!(
                    kept, "-- applied\n",
                    "{at}: an ejected migration is never rewritten"
                );
            }
            let migrations = std::fs::read_dir(dir.join("migrations")).unwrap().count();
            assert_eq!(migrations, 1 + shipped.len(), "{slug}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// `@blok/notifications` 3.0.0 to 4: the 3.x dispatcher, its route and its migration stay as
    /// they were (an app calling `POST /notifications/send` keeps working), the new tables come in
    /// a second migration numbered after the first, and `memory` keeps only the 3.x files.
    #[test]
    fn notifications_4_upgrades_3_without_touching_its_files() {
        const V3: [&str; 5] = [
            "migrations/blok_notifications.sql",
            "nodes/v1/notifications/dispatch/dispatch.contract.json",
            "nodes/v1/notifications/dispatch/dispatch.mjs",
            "nodes/v1/notifications/dispatch/dispatch.test.json",
            "workflows/v1/notifications/send/send.json",
        ];
        let dir = std::env::temp_dir().join(format!("blok-notif-3to4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(dir.join("migrations/0001_app.sql"), "SELECT 1;\n").unwrap();
        let current = find_builtin_block("@blok/notifications").unwrap();
        assert_eq!(current.version, "4.0.2");
        let mut v3 = current.clone();
        v3.version = "3.0.0".to_owned();
        v3.files.retain(|f| V3.contains(&f.relative_path.as_str()));
        for files in v3.adapter_files.values_mut() {
            files.retain(|f| V3.contains(&f.relative_path.as_str()));
        }
        add_block(&dir, &v3, "sql", false).unwrap();
        let before: Vec<String> = ["migrations/0002_blok_notifications.sql", V3[2], V3[4]]
            .iter()
            .map(|p| std::fs::read_to_string(dir.join(p)).unwrap())
            .collect();

        let report = upgrade_block(&dir, "notifications", &current).unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        assert!(
            report
                .added
                .contains(&"migrations/0003_blok_notifications_2.sql".to_owned()),
            "{:?}",
            report.added
        );
        for path in [
            "nodes/v1/notifications/send/send.mjs",
            "nodes/v1/notifications/inbox/inbox.contract.json",
            "workflows/v1/notifications/notify/notify.json",
            "templates/notifications/email.txt",
        ] {
            assert!(
                report.added.contains(&path.to_owned()),
                "{path} {:?}",
                report.added
            );
        }
        let after: Vec<String> = ["migrations/0002_blok_notifications.sql", V3[2], V3[4]]
            .iter()
            .map(|p| std::fs::read_to_string(dir.join(p)).unwrap())
            .collect();
        assert_eq!(before, after, "a 3.x file changed on upgrade");

        let memory: Vec<String> = current
            .files_for("memory")
            .into_iter()
            .map(|f| f.relative_path)
            .collect();
        assert_eq!(memory, V3[1..].to_vec(), "memory ejects the 3.x files only");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `@blok/ledger` ejects its tables as a numbered migration, every node with its test file and
    /// properties, and no handler runs DDL (ADR 0044 §1, §3).
    #[test]
    fn ledger_ejects_its_migration_nodes_tests_and_properties() {
        let dir = std::env::temp_dir().join(format!("blok-ledger-eject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(dir.join("migrations/0003_orders.sql"), "SELECT 1;").unwrap();
        let ledger = find_builtin_block("@blok/ledger").unwrap();
        assert_eq!(ledger.version, "1.1.1");
        let report = add_block(&dir, &ledger, "sql", false).unwrap();
        assert!(
            report
                .written_files
                .contains(&"migrations/0004_blok_ledger.sql".to_owned()),
            "{:?}",
            report.written_files
        );
        let migration =
            std::fs::read_to_string(dir.join("migrations/0004_blok_ledger.sql")).unwrap();
        for table in ["transactions", "entries", "accounts", "holds"] {
            assert!(migration.contains(&format!("CREATE TABLE IF NOT EXISTS blok_ledger_{table}")));
        }
        let contracts = rendered(&ledger, "sql", ".contract.json");
        assert_eq!(contracts.len(), 5);
        for (path, raw) in contracts {
            let contract: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                contract["output"]["additionalProperties"],
                Value::Bool(false),
                "{path}"
            );
            assert!(
                !contract["properties"].as_array().unwrap().is_empty(),
                "{path}"
            );
            let test_path = path.replace(".contract.json", ".test.json");
            let tests: Value = serde_json::from_str(&file(&ledger, "sql", &test_path)).unwrap();
            assert_eq!(tests["node"], contract["id"], "{test_path}");
            let handler = file(&ledger, "sql", &path.replace(".contract.json", ".mjs"));
            for ddl in ["CREATE TABLE", "CREATE INDEX", "ALTER TABLE", "DROP "] {
                assert!(!handler.contains(ddl), "{path} runs {ddl}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every ledger route that moves money is admin-only, idempotent and rate limited (ADR 0028).
    #[test]
    fn ledger_money_routes_require_an_idempotency_key_and_a_rate_limit() {
        let ledger = find_builtin_block("@blok/ledger").unwrap();
        let mut writes = 0;
        for (path, raw) in rendered(&ledger, "sql", ".json") {
            if !path.starts_with("workflows/") {
                continue;
            }
            let wf: Value = serde_json::from_str(&raw).unwrap();
            if wf["trigger"]["cron"].is_object() {
                continue;
            }
            let http = &wf["trigger"]["http"];
            assert_eq!(http["auth"]["mode"], "required", "{path}");
            if http["method"] == "GET" {
                continue;
            }
            writes += 1;
            assert_eq!(
                http["auth"]["roles"],
                serde_json::json!(["admin"]),
                "{path}"
            );
            assert_eq!(http["idempotency"]["required"], Value::Bool(true), "{path}");
            assert!(http["rateLimit"]["limit"].is_u64(), "{path}");
        }
        assert_eq!(writes, 4);
    }

    /// Expired holds are released by a cron sweep: the built-in db/write@1 on a guarded query,
    /// never a node or a route of its own (BLOK-164).
    #[test]
    fn ledger_sweeps_expired_holds_on_a_cron() {
        let ledger = find_builtin_block("@blok/ledger").unwrap();
        let wf: Value = serde_json::from_str(&file(
            &ledger,
            "sql",
            "workflows/v1/ledger/expire-holds/expire-holds.json",
        ))
        .unwrap();
        assert!(wf["trigger"]["cron"]["schedule"].is_string());
        assert_eq!(wf["steps"][1]["node"], "db/write@1");
        let query = file(&ledger, "sql", "queries/ledger/expire-holds.sql");
        assert!(query.contains("WHERE status = 'open'"));
        assert!(query.contains("expires_at <= :now"));
    }

    /// `@blok/flags` ejects its table as a numbered migration after the app's own, and no handler
    /// runs DDL (ADR 0044); every node carries its test file and its workflow guards its routes.
    #[test]
    fn flags_block_ejects_with_its_migration_and_no_ddl_in_handlers() {
        let dir = std::env::temp_dir().join(format!("blok-flags-eject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/0001_app.sql"),
            "CREATE TABLE a (id TEXT);",
        )
        .unwrap();
        let flags = find_builtin_block("@blok/flags").unwrap();
        assert_eq!(flags.version, "1.0.1");
        for adapter in &flags.supported_adapters {
            for (path, content) in rendered(&flags, adapter, ".mjs") {
                let upper = content.to_uppercase();
                for ddl in ["CREATE TABLE", "ALTER TABLE", "DROP TABLE", "CREATE INDEX"] {
                    assert!(!upper.contains(ddl), "{path} ({adapter}) runs {ddl}");
                }
                let test = path.replace(".mjs", ".test.json");
                let raw = file(&flags, adapter, &test);
                let parsed: Value = serde_json::from_str(&raw).unwrap();
                assert!(
                    parsed["cases"].as_array().is_some_and(|c| !c.is_empty()),
                    "{test}"
                );
            }
        }
        let report = add_block(&dir, &flags, "sql", false).unwrap();
        let migration = "migrations/0002_blok_flags.sql";
        assert!(
            report.written_files.contains(&migration.to_owned()),
            "{:?}",
            report.written_files
        );
        let sql = std::fs::read_to_string(dir.join(migration)).unwrap();
        assert!(sql.contains("CREATE TABLE IF NOT EXISTS blok_flags"));
        let set = std::fs::read_to_string(dir.join("workflows/v1/flags/set/set.json")).unwrap();
        let set: Value = serde_json::from_str(&set).unwrap();
        assert_eq!(
            set["trigger"]["http"]["auth"]["roles"],
            serde_json::json!(["admin"])
        );
        let contract =
            std::fs::read_to_string(dir.join("nodes/v1/flags/evaluate/evaluate.contract.json"))
                .unwrap();
        assert!(contract.contains("(sql adapter)") && !contract.contains("{{ADAPTER}}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A project that ejected a data block with `--db sql` before ADR 0020 got the handlers that
    /// open a SQLite file (today's `memory` files). `upgrade_block` moves it to `ctx.sql` and keeps
    /// the project's own edit.
    #[test]
    fn upgrade_moves_a_pre_adr_0020_sql_block_to_the_project_database() {
        let dir = std::env::temp_dir().join(format!("blok-upgrade-sql-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let current = find_builtin_block("@blok/auth").unwrap();
        let mut legacy = current.clone();
        legacy.version = "1.0.0".to_owned();
        // The files 1.x had: three nodes and three workflows, no migrations.
        legacy.files = current
            .files_for("memory")
            .into_iter()
            .filter(|f| {
                [
                    "verify-credentials/",
                    "/refresh/",
                    "profile/",
                    "login/",
                    "/me/",
                ]
                .iter()
                .any(|n| f.relative_path.contains(n))
            })
            .collect();
        legacy.adapter_files.clear();
        add_block(&dir, &legacy, "sql", false).unwrap();

        let login = dir.join("workflows/v1/auth/login/login.json");
        let ejected = std::fs::read_to_string(&login).unwrap();
        assert!(ejected.contains("\"db\": \"blocks-db\""));
        std::fs::write(
            &login,
            ejected.replace("\"allowSignup\": false", "\"allowSignup\": true"),
        )
        .unwrap();

        // As `blokctl upgrade block` does: the features the project has (none), never new ones.
        let current = crate::block_features::with_features(&current, "sql", &[]).unwrap();
        let report = upgrade_block(&dir, "auth", &current).unwrap();
        assert!(
            report.added.iter().any(|p| p.ends_with("_blok_auth.sql")),
            "{:?}",
            report.added
        );
        assert!(!report.added.iter().any(|p| p.contains("request-code")));
        assert_eq!(
            (report.from_version.as_str(), report.to_version.as_str()),
            ("1.0.0", "3.8.0")
        );
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        let merged = std::fs::read_to_string(&login).unwrap();
        assert!(merged.contains("\"allowSignup\": true"), "{merged}");
        assert!(!merged.contains("blocks-db"), "{merged}");
        let handler = std::fs::read_to_string(
            dir.join("nodes/v1/auth/verify-credentials/verify-credentials.mjs"),
        )
        .unwrap();
        assert!(handler.contains("../lib/lib.mjs") && !handler.contains("sqlite"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `@blok/audit` ejects its table as a numbered migration after the app's own, its shared chain
    /// module, a test beside every contract, and handlers that never run DDL (ADR 0044).
    #[test]
    fn audit_ejects_its_migration_module_and_tests() {
        let dir = std::env::temp_dir().join(format!("blok-audit-eject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/0001_orders.sql"),
            "CREATE TABLE o (id TEXT);",
        )
        .unwrap();
        let audit = find_builtin_block("@blok/audit").unwrap();
        assert_eq!(audit.version, "1.1.1");
        let audit = crate::with_features(&audit, "sql", &["ship".to_owned()]).unwrap();
        let report = add_block(&dir, &audit, "sql", false).unwrap();
        let written = &report.written_files;
        for (n, name) in [
            (2, "blok_audit.sql"),
            (3, "blok_audit_2.sql"),
            (4, "blok_audit_append_only.postgres.sql"),
        ] {
            let path = format!("migrations/{n:04}_{name}");
            assert!(written.contains(&path), "{path}: {written:?}");
        }
        let revoke = std::fs::read_to_string(
            dir.join("migrations/0004_blok_audit_append_only.postgres.sql"),
        )
        .unwrap();
        assert!(revoke.contains("REVOKE UPDATE, DELETE, TRUNCATE ON blok_audit_events"));
        let migration =
            std::fs::read_to_string(dir.join("migrations/0002_blok_audit.sql")).unwrap();
        for table in ["blok_audit_events", "blok_audit_seals"] {
            assert!(migration.contains(&format!("CREATE TABLE IF NOT EXISTS {table}")));
        }
        assert!(migration.contains("ON blok_audit_events (stream, seq)"));
        assert!(dir.join("lib/audit/chain.mjs").is_file());
        for node in ["append", "seal", "verify", "query", "ship"] {
            let folder = dir.join(format!("nodes/v1/audit/{node}"));
            assert!(folder.join(format!("{node}.test.json")).is_file(), "{node}");
            let handler = std::fs::read_to_string(folder.join(format!("{node}.mjs"))).unwrap();
            assert!(
                !handler.to_uppercase().contains("CREATE TABLE"),
                "{node} runs DDL"
            );
            let contract: Value = serde_json::from_str(
                &std::fs::read_to_string(folder.join(format!("{node}.contract.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(
                contract["output"]["additionalProperties"],
                Value::Bool(false)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `@blok/privacy` ejects its tables as a numbered migration (with the map row of its own
    /// consent table), the map module, a test and properties beside every contract, handlers that
    /// never run DDL, and erase/export workflows that append to `@blok/audit` (BLOK-85).
    #[test]
    fn privacy_ejects_its_migration_map_module_and_audited_workflows() {
        let dir = std::env::temp_dir().join(format!("blok-privacy-eject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(dir.join("migrations/0001_users.sql"), "SELECT 1;").unwrap();
        let privacy = find_builtin_block("@blok/privacy").unwrap();
        assert_eq!(privacy.version, "1.1.1");
        let report = add_block(&dir, &privacy, "sql", false).unwrap();
        let path = "migrations/0002_blok_privacy.sql";
        assert!(
            report.written_files.contains(&path.to_owned()),
            "{:?}",
            report.written_files
        );
        let migration = std::fs::read_to_string(dir.join(path)).unwrap();
        let created = tables_after(&migration, "CREATE TABLE IF NOT EXISTS");
        for table in [
            "blok_privacy_consents",
            "blok_privacy_map",
            "blok_privacy_requests",
        ] {
            assert!(created.contains(table), "{created:?}");
        }
        assert!(migration.contains("ON CONFLICT (table_name, subject_column) DO NOTHING"));
        assert!(dir.join("lib/privacy/map.mjs").is_file());
        for node in ["consent-record", "export", "erase"] {
            let folder = dir.join(format!("nodes/v1/privacy/{node}"));
            assert!(folder.join(format!("{node}.test.json")).is_file(), "{node}");
            let handler = std::fs::read_to_string(folder.join(format!("{node}.mjs"))).unwrap();
            for ddl in ["CREATE ", "ALTER ", "DROP "] {
                assert!(!handler.contains(ddl), "{node} runs {ddl}");
            }
            let contract: Value = serde_json::from_str(
                &std::fs::read_to_string(folder.join(format!("{node}.contract.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(
                contract["output"]["additionalProperties"],
                Value::Bool(false)
            );
            assert_ne!(
                contract["properties"].as_array().map_or(0, Vec::len),
                0,
                "{node}"
            );
        }
        for wf in ["erase", "export", "export-subject"] {
            let raw =
                std::fs::read_to_string(dir.join(format!("workflows/v1/privacy/{wf}/{wf}.json")))
                    .unwrap();
            let wf_json: Value = serde_json::from_str(&raw).unwrap();
            let nodes: Vec<&Value> = wf_json["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| &s["node"])
                .collect();
            assert!(nodes.contains(&&Value::from("audit/append@1")), "{wf}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
