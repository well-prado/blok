//! Official modular block catalog (8 ejectable source blocks).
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
    MAIL_SEND_HANDLER, NOTIF_DISPATCH_HANDLER, QUEUE_ENQUEUE_HANDLER, STORAGE_PRESIGN_HANDLER,
    TEAMS_CREATE_HANDLER, WEBHOOK_DELIVER_HANDLER,
};
use crate::block_sql as sql;
use crate::layer2::{BlockFile, BlockTemplate};

/// Built-in modular block catalog (8 official blocks).
pub fn builtin_block_catalog() -> Vec<BlockTemplate> {
    vec![
        auth_block_template("2.4.0"),
        billing_block_template("3.0.0"),
        notifications_block_template("3.0.0"),
        storage_block_template("1.1.0"),
        queue_block_template("2.2.0"),
        mail_block_template("1.1.0"),
        webhooks_block_template("3.0.0"),
        teams_block_template("3.0.0"),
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
    pub const SQL_VERIFY: &str = include_str!("block_tests/sql/verify-credentials.test.json");
    pub const SQL_REFRESH: &str = include_str!("block_tests/sql/refresh.test.json");
    pub const SQL_PROFILE: &str = include_str!("block_tests/sql/profile.test.json");
    pub const SQL_INVOICE: &str =
        include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.test.json");
    pub const SQL_DISPATCH: &str =
        include_str!("../blocks/notifications/nodes/v1/notifications/dispatch/dispatch.test.json");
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
    pub const PRESIGN: &str = include_str!("block_tests/any/presign.test.json");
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

/// The tests of the three `@blok/auth` nodes: (path, project-database test, `memory` test).
fn auth_tests(nodes: &str) -> [(String, &'static str, &'static str); 3] {
    [
        (
            "verify-credentials",
            tests_of::SQL_VERIFY,
            tests_of::MEM_VERIFY,
        ),
        ("refresh", tests_of::SQL_REFRESH, tests_of::MEM_REFRESH),
        ("profile", tests_of::SQL_PROFILE, tests_of::MEM_PROFILE),
    ]
    .map(|(n, sql, mem)| (format!("{nodes}/{n}/{n}.test.json"), sql, mem))
}

/// Splits (path, project-database file, `memory` file) rows into the two file lists.
type Variants<'a> = (Vec<(&'a str, &'a str)>, Vec<(&'a str, &'a str)>);
fn split_variants<'a>(rows: impl Iterator<Item = &'a (String, &'a str, &'a str)>) -> Variants<'a> {
    rows.map(|(p, sql, mem)| ((p.as_str(), *sql), (p.as_str(), *mem)))
        .unzip()
}

fn auth_block_template(version: &str) -> BlockTemplate {
    const NODES: &str = "nodes/v1/auth";
    const FLOWS: &str = "workflows/v1/auth";
    // (path, project-database file, `memory` file): the same paths with both.
    let files = [
        (
            format!("{NODES}/verify-credentials/verify-credentials.contract.json"),
            sql::AUTH_VERIFY_CONTRACT,
            AUTH_VERIFY_CONTRACT,
        ),
        (
            format!("{NODES}/verify-credentials/verify-credentials.mjs"),
            sql::AUTH_VERIFY_HANDLER,
            AUTH_VERIFY_HANDLER,
        ),
        (
            format!("{NODES}/refresh/refresh.contract.json"),
            sql::AUTH_REFRESH_CONTRACT,
            AUTH_REFRESH_CONTRACT,
        ),
        (
            format!("{NODES}/refresh/refresh.mjs"),
            sql::AUTH_REFRESH_HANDLER,
            AUTH_REFRESH_HANDLER,
        ),
        (
            format!("{NODES}/profile/profile.contract.json"),
            sql::AUTH_PROFILE_CONTRACT,
            AUTH_PROFILE_CONTRACT,
        ),
        (
            format!("{NODES}/profile/profile.mjs"),
            sql::AUTH_PROFILE_HANDLER,
            AUTH_PROFILE_HANDLER,
        ),
        (
            format!("{FLOWS}/login/login.json"),
            sql::AUTH_LOGIN_WORKFLOW,
            AUTH_LOGIN_WORKFLOW,
        ),
        (
            format!("{FLOWS}/refresh/refresh.json"),
            sql::AUTH_REFRESH_WORKFLOW,
            AUTH_REFRESH_WORKFLOW,
        ),
        (
            format!("{FLOWS}/me/me.json"),
            sql::AUTH_ME_WORKFLOW,
            AUTH_ME_WORKFLOW,
        ),
    ];
    let tests = auth_tests(NODES);
    let (shared, memory) = split_variants(files.iter().chain(&tests));
    data_block(
        (
            "@blok/auth",
            "auth",
            version,
            "Authentication modular block: login, refresh & /auth/me with declarative AuthPolicy.",
        ),
        &["memory", "sql", "drizzle"],
        &shared,
        &memory,
    )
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

fn notifications_block_template(version: &str) -> BlockTemplate {
    data_block(
        (
            "@blok/notifications",
            "notifications",
            version,
            "Multi-channel notification modular block: email, webhook, and in-app delivery.",
        ),
        &["memory", "sql"],
        &[
            (
                "nodes/v1/notifications/dispatch/dispatch.contract.json",
                sql::NOTIF_DISPATCH_CONTRACT,
            ),
            (
                "nodes/v1/notifications/dispatch/dispatch.mjs",
                sql::NOTIF_DISPATCH_HANDLER,
            ),
            (
                "nodes/v1/notifications/dispatch/dispatch.test.json",
                tests_of::SQL_DISPATCH,
            ),
            (
                "workflows/v1/notifications/send/send.json",
                sql::NOTIF_SEND_WORKFLOW,
            ),
            ("migrations/blok_notifications.sql", sql::NOTIF_MIGRATION),
        ],
        &[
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
            // `memory` keeps its own SQLite file: no migration.
            ("migrations/blok_notifications.sql", ""),
        ],
    )
}

fn storage_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/storage",
        "storage",
        version,
        "Object storage modular block: presigned upload & delete (S3/R2/local).",
        &["s3", "r2", "local"],
        &[
            (
                "nodes/v1/storage/presign/presign.contract.json",
                STORAGE_PRESIGN_CONTRACT,
            ),
            (
                "nodes/v1/storage/presign/presign.mjs",
                STORAGE_PRESIGN_HANDLER,
            ),
            (
                "nodes/v1/storage/presign/presign.test.json",
                tests_of::PRESIGN,
            ),
            (
                "workflows/v1/storage/upload/upload.json",
                STORAGE_UPLOAD_WORKFLOW,
            ),
        ],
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
    block(
        "@blok/mail",
        "mail",
        version,
        "Transactional email modular block: template rendering & delivery.",
        &["resend", "smtp"],
        &[
            ("nodes/v1/mail/send/send.contract.json", MAIL_SEND_CONTRACT),
            ("nodes/v1/mail/send/send.mjs", MAIL_SEND_HANDLER),
            ("nodes/v1/mail/send/send.test.json", tests_of::MAIL),
            ("workflows/v1/mail/send/send.json", MAIL_SEND_WORKFLOW),
        ],
    )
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
  "name": "AuthLogin",
  "description": "Signs in a user using the {{ADAPTER}} auth block.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/login", "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_credentials": 401 } }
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
  "name": "AuthRefresh",
  "description": "Renews a session: a new access token and a new refresh token ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/refresh", "status": 200, "rateLimit": { "limit": 10, "per": "1m", "by": "ip" }, "errors": { "invalid_refresh_token": 401 } }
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
  "name": "AuthMe",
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
  "name": "BillingCheckout",
  "description": "Records an invoice using the {{ADAPTER}} billing block.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/billing/checkout",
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
  "name": "NotificationsSend",
  "description": "Sends a notification ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/notifications/send", "status": 202, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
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

const STORAGE_PRESIGN_CONTRACT: &str = r#"{
  "id": "storage/presign-upload@1",
  "description": "Generates a short-lived presigned upload URL ({{ADAPTER}}), signed with the storage connection secret.",
  "input": {
    "type": "object",
    "properties": { "key": { "type": "string" }, "contentType": { "type": "string" } },
    "required": ["key"]
  },
  "output": {
    "type": "object",
    "properties": { "uploadUrl": { "type": "string" }, "expiresInSec": { "type": "integer" } },
    "required": ["uploadUrl", "expiresInSec"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["network"],
  "connections": { "storage": { "provider": "{{ADAPTER}}" } }
}
"#;

const STORAGE_UPLOAD_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "StoragePresignUpload",
  "description": "Issues a presigned object upload URL ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/storage/presign",
      "status": 200,
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "presign",
      "node": "storage/presign-upload@1",
      "inputs": { "key": "${request.body.key}", "contentType": "${request.body.contentType}" },
      "connect": { "storage": "storage" }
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
  "name": "QueueEnqueue",
  "description": "Pushes a background job to a named queue ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/queues/:queue/jobs",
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

const MAIL_SEND_CONTRACT: &str = r#"{
  "id": "mail/send-template@1",
  "description": "Renders and sends a transactional email via {{ADAPTER}}.",
  "input": {
    "type": "object",
    "properties": { "to": { "type": "string" }, "template": { "type": "string" }, "subject": { "type": "string" } },
    "required": ["to", "template", "subject"]
  },
  "output": {
    "type": "object",
    "properties": { "messageId": { "type": "string" } },
    "required": ["messageId"],
    "additionalProperties": false
  },
  "errors": ["invalid_input"],
  "effects": ["network"],
  "connections": { "mail": { "provider": "{{ADAPTER}}", "optional": true } }
}
"#;

const MAIL_SEND_WORKFLOW: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "MailSend",
  "description": "Sends a transactional email ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/mail/send",
      "status": 202,
      "auth": { "mode": "required", "roles": ["admin"] },
      "errors": { "invalid_input": 400 }
    }
  },
  "steps": [
    {
      "name": "mail",
      "node": "mail/send-template@1",
      "inputs": {
        "to": "${request.body.to}",
        "template": "${request.body.template}",
        "subject": "${request.body.subject}"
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
    "properties": { "url": { "type": "string" }, "event": { "type": "string" }, "payload": {} },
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
  "name": "WebhooksDeliver",
  "description": "Delivers a signed outbound webhook ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/webhooks/deliver", "status": 200, "errors": { "invalid_input": 400 }, "auth": { "mode": "required", "roles": ["admin"] } } },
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
  "name": "TeamsCreate",
  "description": "Creates a team for the authenticated user ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/teams",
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

    /// Every block with every adapter it supports.
    fn variants() -> Vec<(BlockTemplate, String)> {
        builtin_block_catalog()
            .into_iter()
            .flat_map(|b| {
                let adapters = b.supported_adapters.clone();
                adapters.into_iter().map(move |a| (b.clone(), a))
            })
            .collect()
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
                if handler.contains("ctx.sql(") {
                    host_sql_variants += 1;
                    assert_ne!(adapter, "memory", "{contract_path}");
                    assert!(
                        effects.contains(&Value::from("db")),
                        "{contract_path} ({adapter}) uses ctx.sql without effects: [\"db\"]"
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
        // sql + drizzle: auth 3 nodes x2; sql: billing, notifications, webhooks; sql + nats: queue x2;
        // sql + drizzle: teams x2.
        assert_eq!(host_sql_variants, 6 + 3 + 2 + 2);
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
            let login_step = workflow_steps(&auth, adapter)
                .into_iter()
                .find(|s| s["node"] == "auth/verify-credentials@1")
                .unwrap();
            assert_eq!(login_step["inputs"]["allowSignup"], Value::Bool(false));
            let handler = file(&auth, adapter, "verify-credentials.mjs");
            assert!(handler.contains("if (!row && input.allowSignup === true)"));
            assert_eq!(handler.matches("INSERT INTO blok_auth_users").count(), 1);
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
                    let guarded = if path.starts_with("/auth/") {
                        http.get("rateLimit").is_some()
                    } else {
                        http.pointer("/auth/mode") == Some(&serde_json::json!("required"))
                    };
                    assert!(guarded, "{} ({adapter}) {path}", block.name);
                }
            }
        }
    }

    /// The blocks whose `sql` handlers take their tables from an ejected migration (ADR 0042).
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

    /// BLOK-58: no `sql` handler of a migrated block runs DDL; every table it writes comes from
    /// the migration it ejects, which only creates (`IF NOT EXISTS`, so 2.x tables keep their
    /// rows). `memory` ejects no migration: it keeps its own SQLite file.
    #[test]
    fn migrated_blocks_eject_their_tables_and_handlers_run_no_ddl() {
        for (slug, table) in MIGRATED {
            let block = find_builtin_block(slug).unwrap();
            assert!(block.version.starts_with("3."), "{slug} {}", block.version);
            let migration_path = format!("migrations/blok_{slug}.sql");
            for adapter in &block.supported_adapters {
                let files = block.files_for(adapter);
                let migration = files.iter().find(|f| f.relative_path == migration_path);
                if adapter == "memory" {
                    assert!(migration.is_none(), "{slug} memory ejects {migration_path}");
                    continue;
                }
                let migration = migration.unwrap().content.as_str();
                let created = tables_after(migration, "CREATE TABLE IF NOT EXISTS");
                assert!(created.contains(table), "{slug}: {created:?}");
                assert_eq!(
                    migration.matches("CREATE ").count(),
                    migration.matches(" IF NOT EXISTS ").count(),
                    "{slug}: every CREATE is IF NOT EXISTS"
                );
                for verb in ["DROP ", "ALTER ", "DELETE ", "UPDATE ", "INSERT "] {
                    assert!(!migration.contains(verb), "{slug} migration runs {verb}");
                }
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

    /// An app on a 2.x block (no migration) upgrades to 3: the migration is added with the next
    /// free number after the app's own, every other file is unchanged, and a second upgrade
    /// keeps the (maybe applied) migration as it is.
    #[test]
    fn upgrading_a_2x_block_adds_its_migration_after_the_apps_own() {
        for (slug, _) in MIGRATED {
            let dir = std::env::temp_dir()
                .join(format!("blok-upgrade-mig-{slug}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("migrations")).unwrap();
            std::fs::write(dir.join("migrations/0001_app.sql"), "SELECT 1;\n").unwrap();
            let current = find_builtin_block(slug).unwrap();
            let migration_path = format!("migrations/blok_{slug}.sql");
            let mut legacy = current.clone();
            legacy.version = "2.2.0".to_owned();
            legacy.files.retain(|f| f.relative_path != migration_path);
            for files in legacy.adapter_files.values_mut() {
                files.retain(|f| f.relative_path != migration_path);
            }
            add_block(&dir, &legacy, "sql", false).unwrap();
            assert!(
                !dir.join(format!("migrations/0002_blok_{slug}.sql"))
                    .exists()
            );

            let report = upgrade_block(&dir, slug, &current).unwrap();
            assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
            let placed = format!("migrations/0002_blok_{slug}.sql");
            assert!(report.added.contains(&placed), "{:?}", report.added);
            let ejected = std::fs::read_to_string(dir.join(&placed)).unwrap();
            assert_eq!(ejected, file(&current, "sql", &migration_path));

            std::fs::write(dir.join(&placed), "-- applied\n").unwrap();
            upgrade_block(&dir, slug, &current).unwrap();
            let kept = std::fs::read_to_string(dir.join(&placed)).unwrap();
            assert_eq!(
                kept, "-- applied\n",
                "{slug}: an ejected migration is never rewritten"
            );
            let migrations = std::fs::read_dir(dir.join("migrations")).unwrap().count();
            assert_eq!(migrations, 2, "{slug}");
            let _ = std::fs::remove_dir_all(&dir);
        }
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
        legacy.files = current.files_for("memory");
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

        let report = upgrade_block(&dir, "auth", &current).unwrap();
        assert_eq!(
            (report.from_version.as_str(), report.to_version.as_str()),
            ("1.0.0", "2.4.0")
        );
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        let merged = std::fs::read_to_string(&login).unwrap();
        assert!(merged.contains("\"allowSignup\": true"), "{merged}");
        assert!(!merged.contains("blocks-db"), "{merged}");
        let handler = std::fs::read_to_string(
            dir.join("nodes/v1/auth/verify-credentials/verify-credentials.mjs"),
        )
        .unwrap();
        assert!(handler.contains("ctx.sql(") && !handler.contains("sqlite"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
