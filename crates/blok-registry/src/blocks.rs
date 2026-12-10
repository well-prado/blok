//! Laravel-inspired official LEGO block catalog (8 modular ejectable blocks).
//!
//! Each block ejects clean, 100% editable JSON workflows + node contracts passing `blokctl check`
//! and `OpenAPI` 3.1 generation out of the box.

use blok_domain::RUNTIME_WASI;

use crate::layer2::{BlockFile, BlockTemplate};

/// Built-in Laravel-inspired LEGO block catalog (8 official blocks).
pub fn builtin_block_catalog() -> Vec<BlockTemplate> {
    vec![
        auth_block_template("1.0.0"),
        billing_block_template("1.0.0"),
        notifications_block_template("1.0.0"),
        storage_block_template("1.0.0"),
        queue_block_template("1.0.0"),
        mail_block_template("1.0.0"),
        webhooks_block_template("1.0.0"),
        teams_block_template("1.0.0"),
    ]
}

/// Looks up a built-in LEGO block by full name (`@blok/auth`) or slug (`auth`).
pub fn find_builtin_block(query: &str) -> Option<BlockTemplate> {
    let q = query.trim();
    builtin_block_catalog()
        .into_iter()
        .find(|b| b.name == q || b.slug == q)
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
        required_runtimes: vec![RUNTIME_WASI.to_owned()],
        files: files
            .iter()
            .map(|(p, c)| BlockFile {
                relative_path: (*p).to_owned(),
                content: (*c).to_owned(),
            })
            .collect(),
    }
}

fn auth_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/auth",
        "auth",
        version,
        "Authentication LEGO block (Laravel Sanctum/Breeze): login & /auth/me with AuthPolicy.",
        &["memory", "sql", "drizzle"],
        &[
            (
                "nodes/auth/verify-credentials.contract.json",
                AUTH_VERIFY_CONTRACT,
            ),
            ("nodes/auth/verify-credentials.mjs", AUTH_VERIFY_HANDLER),
            ("nodes/auth/profile.contract.json", AUTH_PROFILE_CONTRACT),
            ("nodes/auth/profile.mjs", AUTH_PROFILE_HANDLER),
            ("workflows/auth-login.json", AUTH_LOGIN_WORKFLOW),
            ("workflows/auth-me.json", AUTH_ME_WORKFLOW),
        ],
    )
}

fn billing_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/billing",
        "billing",
        version,
        "Billing & checkout LEGO block (Laravel Cashier): invoices & Stripe webhook receiver.",
        &["memory", "sql"],
        &[
            (
                "nodes/billing/record-invoice.contract.json",
                BILLING_INVOICE_CONTRACT,
            ),
            ("nodes/billing/record-invoice.mjs", BILLING_INVOICE_HANDLER),
            ("workflows/billing-checkout.json", BILLING_CHECKOUT_WORKFLOW),
        ],
    )
}

fn notifications_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/notifications",
        "notifications",
        version,
        "Multi-channel notification LEGO block (Laravel Notifications): email/webhook/in-app.",
        &["memory", "sql"],
        &[
            (
                "nodes/notifications/dispatch.contract.json",
                NOTIF_DISPATCH_CONTRACT,
            ),
            ("nodes/notifications/dispatch.mjs", NOTIF_DISPATCH_HANDLER),
            ("workflows/notifications-send.json", NOTIF_SEND_WORKFLOW),
        ],
    )
}

fn storage_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/storage",
        "storage",
        version,
        "Object storage LEGO block (Laravel Filesystem): presigned upload & delete (S3/R2/local).",
        &["s3", "r2", "local"],
        &[
            (
                "nodes/storage/presign.contract.json",
                STORAGE_PRESIGN_CONTRACT,
            ),
            ("nodes/storage/presign.mjs", STORAGE_PRESIGN_HANDLER),
            ("workflows/storage-upload.json", STORAGE_UPLOAD_WORKFLOW),
        ],
    )
}

fn queue_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/queue",
        "queue",
        version,
        "Background queue LEGO block (Laravel Horizon): durable job enqueue & retry.",
        &["memory", "sql", "nats"],
        &[
            ("nodes/queue/enqueue.contract.json", QUEUE_ENQUEUE_CONTRACT),
            ("nodes/queue/enqueue.mjs", QUEUE_ENQUEUE_HANDLER),
            ("workflows/queue-enqueue.json", QUEUE_ENQUEUE_WORKFLOW),
        ],
    )
}

fn mail_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/mail",
        "mail",
        version,
        "Transactional email LEGO block (Laravel Mail): template rendering & delivery.",
        &["resend", "smtp"],
        &[
            ("nodes/mail/send.contract.json", MAIL_SEND_CONTRACT),
            ("nodes/mail/send.mjs", MAIL_SEND_HANDLER),
            ("workflows/mail-send.json", MAIL_SEND_WORKFLOW),
        ],
    )
}

fn webhooks_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/webhooks",
        "webhooks",
        version,
        "Signed outbound & verified inbound webhooks LEGO block with HMAC protection.",
        &["memory", "sql"],
        &[
            (
                "nodes/webhooks/deliver.contract.json",
                WEBHOOK_DELIVER_CONTRACT,
            ),
            ("nodes/webhooks/deliver.mjs", WEBHOOK_DELIVER_HANDLER),
            ("workflows/webhooks-deliver.json", WEBHOOK_DELIVER_WORKFLOW),
        ],
    )
}

fn teams_block_template(version: &str) -> BlockTemplate {
    block(
        "@blok/teams",
        "teams",
        version,
        "Multi-tenant teams & RBAC LEGO block (Laravel Jetstream Teams) using ${auth.*}.",
        &["memory", "sql", "drizzle"],
        &[
            ("nodes/teams/create.contract.json", TEAMS_CREATE_CONTRACT),
            ("nodes/teams/create.mjs", TEAMS_CREATE_HANDLER),
            ("workflows/teams-create.json", TEAMS_CREATE_WORKFLOW),
        ],
    )
}

const AUTH_VERIFY_CONTRACT: &str = r#"{
  "id": "auth/verify-credentials@1",
  "description": "Verifies email/password credentials against the {{ADAPTER}} user store.",
  "input": {
    "type": "object",
    "properties": { "email": { "type": "string" }, "password": { "type": "string" } },
    "required": ["email", "password"]
  },
  "output": {
    "type": "object",
    "properties": { "userId": { "type": "string" }, "token": { "type": "string" } },
    "required": ["userId", "token"],
    "additionalProperties": false
  },
  "errors": ["invalid_credentials"],
  "effects": ["db"]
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
  "effects": ["db"]
}
"#;

const AUTH_LOGIN_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "AuthLogin",
  "description": "Signs in a user using the {{ADAPTER}} auth block.",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/auth/login", "status": 200, "errors": { "invalid_credentials": 401 } }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/verify-credentials@1",
      "inputs": { "email": "${request.body.email}", "password": "${request.body.password}" }
    }
  ]
}
"#;

const AUTH_ME_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "AuthMe",
  "description": "Returns the currently authenticated principal ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "GET", "path": "/auth/me", "auth": { "mode": "required" } }
  },
  "steps": [
    { "name": "me", "node": "auth/profile@1", "inputs": { "subject": "${auth.subject}" } }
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
  "effects": ["db"]
}
"#;

const BILLING_CHECKOUT_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "BillingCheckout",
  "description": "Records an invoice using the {{ADAPTER}} billing block.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/billing/checkout", "status": 201 } },
  "steps": [
    {
      "name": "invoice",
      "node": "billing/record-invoice@1",
      "inputs": { "amount": "${request.body.amount}", "currency": "USD" }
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
  "effects": ["network"]
}
"#;

const NOTIF_SEND_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "NotificationsSend",
  "description": "Sends a notification ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/notifications/send", "status": 202 } },
  "steps": [
    {
      "name": "send",
      "node": "notifications/dispatch@1",
      "inputs": { "recipient": "${request.body.recipient}", "message": "${request.body.message}" }
    }
  ]
}
"#;

const STORAGE_PRESIGN_CONTRACT: &str = r#"{
  "id": "storage/presign-upload@1",
  "description": "Generates a short-lived presigned upload URL ({{ADAPTER}}).",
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
  "effects": ["network"]
}
"#;

const STORAGE_UPLOAD_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "StoragePresignUpload",
  "description": "Issues a presigned object upload URL ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/storage/presign", "status": 200 } },
  "steps": [
    {
      "name": "presign",
      "node": "storage/presign-upload@1",
      "inputs": { "key": "${request.body.key}", "contentType": "${request.body.contentType}" }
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
  "effects": ["db"]
}
"#;

const QUEUE_ENQUEUE_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "QueueEnqueue",
  "description": "Pushes a background job to a named queue ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/queues/:queue/jobs", "status": 202 } },
  "steps": [
    {
      "name": "job",
      "node": "queue/enqueue-job@1",
      "inputs": { "queue": "${request.params.queue}", "payload": "${request.body}" }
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
  "effects": ["network"]
}
"#;

const MAIL_SEND_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "MailSend",
  "description": "Sends a transactional email ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/mail/send", "status": 202 } },
  "steps": [
    {
      "name": "mail",
      "node": "mail/send-template@1",
      "inputs": {
        "to": "${request.body.to}",
        "template": "${request.body.template}",
        "subject": "${request.body.subject}"
      }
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
  "effects": ["network"]
}
"#;

const WEBHOOK_DELIVER_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "WebhooksDeliver",
  "description": "Delivers a signed outbound webhook ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/webhooks/deliver", "status": 200 } },
  "steps": [
    {
      "name": "deliver",
      "node": "webhooks/deliver@1",
      "inputs": {
        "url": "${request.body.url}",
        "event": "${request.body.event}",
        "payload": "${request.body.payload}"
      }
    }
  ]
}
"#;

const TEAMS_CREATE_CONTRACT: &str = r#"{
  "id": "teams/create@1",
  "description": "Creates a tenant-scoped team owned by the authenticated principal ({{ADAPTER}}).",
  "input": {
    "type": "object",
    "properties": { "ownerId": { "type": "string" }, "name": { "type": "string" } },
    "required": ["ownerId", "name"]
  },
  "output": {
    "type": "object",
    "properties": { "teamId": { "type": "string" }, "name": { "type": "string" } },
    "required": ["teamId", "name"],
    "additionalProperties": false
  },
  "effects": ["db"]
}
"#;

const TEAMS_CREATE_WORKFLOW: &str = r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "TeamsCreate",
  "description": "Creates a team for the authenticated user ({{ADAPTER}}).",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/teams", "status": 201, "auth": { "mode": "required" } }
  },
  "steps": [
    {
      "name": "team",
      "node": "teams/create@1",
      "inputs": { "ownerId": "${auth.subject}", "name": "${request.body.name}" }
    }
  ]
}
"#;

const AUTH_VERIFY_HANDLER: &str = r#"// Starter handler for @blok/auth (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  if (!input.email || !input.password || input.password.length < 4) {
    const err = new Error("Invalid email or password.");
    err.code = "invalid_credentials";
    throw err;
  }
  const userId = `usr_${Buffer.from(input.email).toString("hex").slice(0, 12)}`;
  return { userId, token: `dev:${userId}` };
}
"#;

const AUTH_PROFILE_HANDLER: &str = r#"// Starter handler for @blok/auth profile (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return { subject: input.subject, adapter: "{{ADAPTER}}" };
}
"#;

const BILLING_INVOICE_HANDLER: &str = r"// Starter handler for @blok/billing (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return { invoiceId: `inv_{{ADAPTER}}_${input.amount}_${Date.now()}` };
}
";

const NOTIF_DISPATCH_HANDLER: &str = r"// Starter handler for @blok/notifications (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(_input) {
  return { delivered: true };
}
";

const STORAGE_PRESIGN_HANDLER: &str = r"// Starter handler for @blok/storage (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return {
    uploadUrl: `https://storage.local/{{ADAPTER}}/${encodeURIComponent(input.key)}?sig=dev`,
    expiresInSec: 900,
  };
}
";

const QUEUE_ENQUEUE_HANDLER: &str = r"// Starter handler for @blok/queue (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return { jobId: `job_${input.queue}_${Date.now()}` };
}
";

const MAIL_SEND_HANDLER: &str = r"// Starter handler for @blok/mail (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return { messageId: `msg_{{ADAPTER}}_${input.template}_${Date.now()}` };
}
";

const WEBHOOK_DELIVER_HANDLER: &str = r"// Starter handler for @blok/webhooks (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  return { deliveryId: `whd_${input.event}_${Date.now()}`, status: 200 };
}
";

const TEAMS_CREATE_HANDLER: &str = r#"// Starter handler for @blok/teams (adapter: {{ADAPTER}}). Customize freely!
export default async function execute(input) {
  const slug = input.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  return { teamId: `team_${slug || "org"}_${Date.now()}`, name: input.name };
}
"#;
