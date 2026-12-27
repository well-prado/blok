//! Delivery. The crate never sends anything itself: each notification goes to a [`Notifier`].
//! [`WorkflowNotifier`] is the BLOK one: it starts a run of the app's notify workflow
//! (`workflows/alerts/notify@1` by default) through a [`RunStarter`], and that workflow sends it
//! with the `@blok/mail`, `@blok/notifications` or `@blok/webhooks` block's nodes.

use std::fmt::Write as _;

use async_trait::async_trait;
use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::evaluator::MISSING;
use crate::labels::{Labels, fingerprint};

/// The block a notification goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// `@blok/mail` (`mail/send-template@1`): `to` is an e-mail address.
    Mail,
    /// `@blok/notifications` (`workflows/notifications/notify@1`): `to` is the user id; the
    /// user's preferences pick the channels (in-app inbox, e-mail, SMS, push, chat).
    Notifications,
    /// `@blok/webhooks` (`webhooks/deliver@1`): a signed POST to `url`.
    Webhooks,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mail => "mail",
            Self::Notifications => "notifications",
            Self::Webhooks => "webhooks",
        }
    }
}

/// The channels `@blok/notifications` knows.
pub const NOTIFICATION_CHANNELS: &[&str] = &["in_app", "email", "sms", "push", "chat"];

/// Where a rule's alerts are delivered: `{ "via": "mail", "to": "oncall@example.com" }`,
/// `{ "via": "notifications", "to": "<user id>", "channels": ["in_app", "email"] }` or
/// `{ "via": "webhooks", "url": "https://hooks.example.com/alerts" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyTarget {
    pub via: Via,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<String>>,
    /// The workflow that delivers it (default `workflows/alerts/notify@1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Whether the alert's end is notified too (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_resolved: Option<bool>,
}

impl NotifyTarget {
    /// The target checked, with its workflow filled in.
    pub fn resolve(&self, default_workflow: &str) -> Result<Self, String> {
        let present = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
        match self.via {
            Via::Mail if !self.to.as_deref().is_some_and(|t| t.contains('@')) => {
                return Err("via mail needs `to`, an e-mail address".to_owned());
            }
            Via::Notifications if !present(&self.to) => {
                return Err("via notifications needs `to`, the user id to notify".to_owned());
            }
            Via::Webhooks
                if !self
                    .url
                    .as_deref()
                    .is_some_and(|u| u.starts_with("https://") || u.starts_with("http://")) =>
            {
                return Err("via webhooks needs `url`, an http(s) address".to_owned());
            }
            Via::Mail | Via::Notifications if self.url.is_some() => {
                return Err(format!("via {} takes `to`, not `url`", self.via.as_str()));
            }
            Via::Webhooks if self.to.is_some() => {
                return Err("via webhooks takes `url`, not `to`".to_owned());
            }
            _ => {}
        }
        self.check_channels()?;
        let workflow = self
            .workflow
            .clone()
            .unwrap_or_else(|| default_workflow.to_owned());
        if !workflow.starts_with("workflows/") || !workflow.contains('@') {
            return Err(format!(
                "workflow \"{workflow}\" is not a workflow id (workflows/<name>@<version>)"
            ));
        }
        Ok(Self {
            workflow: Some(workflow),
            ..self.clone()
        })
    }

    fn check_channels(&self) -> Result<(), String> {
        let Some(channels) = &self.channels else {
            return Ok(());
        };
        if self.via != Via::Notifications {
            return Err("`channels` is for via notifications".to_owned());
        }
        match channels
            .iter()
            .find(|c| !NOTIFICATION_CHANNELS.contains(&c.as_str()))
        {
            Some(bad) => Err(format!(
                "channel \"{bad}\" is not one of {}",
                NOTIFICATION_CHANNELS.join(", ")
            )),
            None => Ok(()),
        }
    }

    /// The workflow that delivers to this target.
    pub fn workflow_id(&self) -> &str {
        self.workflow
            .as_deref()
            .unwrap_or(crate::rules::DEFAULT_NOTIFY_WORKFLOW)
    }

    pub fn sends_resolved(&self) -> bool {
        self.send_resolved.unwrap_or(true)
    }
}

/// Whether a notification says an alert fires or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationStatus {
    Firing,
    Resolved,
}

impl NotificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Firing => "firing",
            Self::Resolved => "resolved",
        }
    }
}

/// One alert, to one target, at one instant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    /// Unique per send (rule, labels, status, instant, target): the delivery's idempotency key.
    pub id: String,
    pub status: NotificationStatus,
    pub alert: String,
    pub rule: String,
    pub fingerprint: String,
    pub labels: Labels,
    pub annotations: Labels,
    pub value: Option<f64>,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub sent_at: i64,
    pub target: NotifyTarget,
}

impl Notification {
    /// The id a notification of this send gets.
    pub fn make_id(
        rule: &str,
        fp: &str,
        status: NotificationStatus,
        at_ms: i64,
        target: usize,
    ) -> String {
        let key: Labels = [
            ("rule", rule.to_owned()),
            ("fingerprint", fp.to_owned()),
            ("status", status.as_str().to_owned()),
            ("at", at_ms.to_string()),
            ("target", target.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        fingerprint(&key)
    }

    /// `summary` annotation, else the alert's name.
    pub fn summary(&self) -> String {
        self.annotations
            .get("summary")
            .cloned()
            .unwrap_or_else(|| self.alert.clone())
    }

    /// `[FIRING] BlokJournalDown: The durable journal does not answer`.
    pub fn subject(&self) -> String {
        format!(
            "[{}] {}: {}",
            self.status.as_str().to_uppercase(),
            self.alert,
            self.summary()
        )
    }

    /// A plain-text message: subject, description, labels.
    pub fn text(&self) -> String {
        let mut text = self.subject();
        if let Some(description) = self.annotations.get("description") {
            text.push_str("\n\n");
            text.push_str(description);
        }
        if let Some(missing) = self.annotations.get(MISSING) {
            let _ = write!(text, "\n\nNot counted: {missing}.");
        }
        text.push_str("\n\nLabels:");
        for (name, value) in &self.labels {
            let _ = write!(text, "\n  {name} = {value}");
        }
        text
    }

    /// The notify workflow's `request.body`.
    pub fn body(&self) -> Value {
        json!({
            "id": self.id,
            "status": self.status.as_str(),
            "alert": self.alert,
            "rule": self.rule,
            "fingerprint": self.fingerprint,
            "severity": self.labels.get("severity"),
            "summary": self.summary(),
            "description": self.annotations.get("description").cloned().unwrap_or_default(),
            "subject": self.subject(),
            "text": self.text(),
            "labels": self.labels,
            "annotations": self.annotations,
            "value": self.value.filter(|v| v.is_finite()),
            "startsAt": self.starts_at,
            "endsAt": self.ends_at,
            "sentAt": self.sent_at,
            "via": self.target.via.as_str(),
            "to": self.target.to,
            "url": self.target.url,
            "channels": self.target.channels,
        })
    }
}

/// Receives each notification the evaluator decides to send.
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn notify(&self, notification: &Notification) -> Result<(), BlokError>;
}

/// Starts a run of an app's workflow: `blokctl serve` implements it over the run journal (a
/// durable run with `request.body` = `body`, claimed by its workers).
#[async_trait]
pub trait RunStarter: Send + Sync {
    /// Starts `workflow` as the run `run_id` unless that run exists (a retried delivery starts
    /// no second run).
    async fn start_run(&self, workflow: &str, run_id: &str, body: Value) -> Result<(), BlokError>;
}

/// The [`Notifier`] that delivers through the app's own notify workflow.
#[derive(Debug)]
pub struct WorkflowNotifier<S> {
    starter: S,
}

impl<S: RunStarter> WorkflowNotifier<S> {
    pub fn new(starter: S) -> Self {
        Self { starter }
    }

    /// The run id of a notification's delivery.
    pub fn run_id(notification: &Notification) -> String {
        format!("alert:{}", notification.id)
    }
}

#[async_trait]
impl<S: RunStarter> Notifier for WorkflowNotifier<S> {
    async fn notify(&self, notification: &Notification) -> Result<(), BlokError> {
        self.starter
            .start_run(
                notification.target.workflow_id(),
                &Self::run_id(notification),
                notification.body(),
            )
            .await
    }
}
