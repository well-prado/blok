//! The `sql` adapter of the official blocks (ADR 0020): handlers keep their rows in the project
//! database through `ctx.sql` (the server's own `DATABASE_URL`, `.blok/dev.sqlite` in dev), so
//! replicas share them and a new container keeps them. No driver, no `db` connection: contracts
//! declare `effects: ["db"]`, which is what lends `ctx.sql` to the node.
//!
//! Tables use portable `TEXT`/`BIGINT` columns and `$1, $2, …` placeholders (SQLite and Postgres).
//! A block's tables come from the migrations it ejects (`migrations/blok_<slug>.sql`, numbered at
//! `add block`; ADR 0042): no `sql` handler runs DDL. The auth block's files are embedded in
//! `blocks.rs` from `blocks/auth/`.

pub(crate) const BILLING_MIGRATION: &str =
    include_str!("../blocks/billing/migrations/blok_billing.sql");
pub(crate) const NOTIF_MIGRATION: &str =
    include_str!("../blocks/notifications/migrations/blok_notifications.sql");
pub(crate) const WEBHOOK_MIGRATION: &str =
    include_str!("../blocks/webhooks/migrations/blok_webhooks.sql");
pub(crate) const TEAMS_MIGRATION: &str = include_str!("../blocks/teams/migrations/blok_teams.sql");
pub(crate) const BILLING_INVOICE_HANDLER: &str =
    include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.mjs");
pub(crate) const BILLING_INVOICE_CONTRACT: &str =
    include_str!("../blocks/billing/nodes/v1/billing/record-invoice/record-invoice.contract.json");
pub(crate) const BILLING_CHECKOUT_WORKFLOW: &str =
    include_str!("../blocks/billing/workflows/v1/billing/checkout/checkout.json");
pub(crate) const NOTIF_DISPATCH_HANDLER: &str =
    include_str!("../blocks/notifications/nodes/v1/notifications/dispatch/dispatch.mjs");
pub(crate) const NOTIF_DISPATCH_CONTRACT: &str =
    include_str!("../blocks/notifications/nodes/v1/notifications/dispatch/dispatch.contract.json");
pub(crate) const NOTIF_SEND_WORKFLOW: &str =
    include_str!("../blocks/notifications/workflows/v1/notifications/send/send.json");
pub(crate) const QUEUE_ENQUEUE_HANDLER: &str =
    include_str!("../blocks/queue/nodes/v1/queue/enqueue/enqueue.mjs");
pub(crate) const QUEUE_ENQUEUE_CONTRACT: &str =
    include_str!("../blocks/queue/nodes/v1/queue/enqueue/enqueue.contract.json");
pub(crate) const QUEUE_ENQUEUE_WORKFLOW: &str =
    include_str!("../blocks/queue/workflows/v1/queue/enqueue/enqueue.json");
pub(crate) const WEBHOOK_DELIVER_HANDLER: &str =
    include_str!("../blocks/webhooks/nodes/v1/webhooks/deliver/deliver.mjs");
pub(crate) const WEBHOOK_DELIVER_CONTRACT: &str =
    include_str!("../blocks/webhooks/nodes/v1/webhooks/deliver/deliver.contract.json");
pub(crate) const WEBHOOK_DELIVER_WORKFLOW: &str =
    include_str!("../blocks/webhooks/workflows/v1/webhooks/deliver/deliver.json");
pub(crate) const TEAMS_CREATE_HANDLER: &str =
    include_str!("../blocks/teams/nodes/v1/teams/create/create.mjs");
pub(crate) const TEAMS_CREATE_CONTRACT: &str =
    include_str!("../blocks/teams/nodes/v1/teams/create/create.contract.json");
pub(crate) const TEAMS_CREATE_WORKFLOW: &str =
    include_str!("../blocks/teams/workflows/v1/teams/create/create.json");
