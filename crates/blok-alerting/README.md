# blok-alerting

Alert rules BLOK evaluates itself (ADR 0047 of BLOK Cloud, CLOUD-16): Prometheus' alerting-rule
state machine, Alertmanager's silences and repeat interval, and delivery through the app's own
`@blok/mail`, `@blok/notifications` and `@blok/webhooks` blocks. No I/O of its own: a query
engine, a store and a notifier plug in through traits.

## The rule file: `alerts/rules.json`

```json
{
  "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/alert-rules.schema.json",
  "defaults": {
    "interval": "15s",
    "repeatInterval": "4h",
    "externalLabels": { "app": "shop" },
    "notify": [
      { "via": "mail", "to": "oncall@example.com" },
      { "via": "notifications", "to": "usr_admin", "channels": ["in_app", "email"] },
      { "via": "webhooks", "url": "https://hooks.example.com/blok", "sendResolved": false }
    ]
  },
  "groups": [
    {
      "name": "durable",
      "interval": "30s",
      "rules": [
        {
          "alert": "BlokJournalLag",
          "expr": "max by (workflow) (blok_durable_run_due_lag_seconds) > 60",
          "for": "2m",
          "keepFiringFor": "1m",
          "severity": "critical",
          "labels": { "team": "payments" },
          "annotations": { "summary": "{{ $labels.workflow }}: a due run waits {{ $value | humanize }} s" }
        }
      ]
    }
  ]
}
```

- `for`: a returned label set is `pending` until it has shown that long, then `firing`.
- `keepFiringFor`: a firing alert stays firing that long after its series stops showing.
- `severity` (`critical`, `warning`, `info`) becomes the `severity` label; `labels` are added
  (values templated); `alertname` is the rule's name; `externalLabels` fill the rest.
- Templates: `{{ $labels.x }}`, `{{ $value }}`, `{{ $externalLabels.x }}` (or `.Labels.x`,
  `.Value`), each optionally piped through `humanize`, `humanize1024`, `humanizePercentage`,
  `humanizeDuration`, `toUpper`, `toLower` or `title`, printed as Prometheus prints them. Anything
  else is refused when the file loads.
- `notify` (rule, else group, else `defaults`): `via` `mail` (`to` an address),
  `notifications` (`to` a user id, optional `channels`) or `webhooks` (`url`); `workflow` routes
  it to another workflow (default `workflows/alerts/notify@1`); `sendResolved` (default true).
- `repeatInterval`: a firing alert is notified again this often (default 4h).

`RuleFile::compile` (or `load_rules`) reports every problem at once, each at its JSON path
(`groups[0].rules[2].for`). `blokctl obs add alerting --backend blok` writes the file with the
fifteen overview rules of ADR 0031.

## How an evaluation goes

Prometheus' rules, per rule and per label set: a new label set is `pending` (at once `firing`
without `for`); `pending` becomes `firing` once `for` has passed; a pending one that stops showing
is dropped (flapping restarts `for`); a firing one that stops showing becomes `inactive`
(resolved), after `keepFiringFor` when set, and is kept 15 minutes. Two samples with one label set
after the rule's labels are an error. A rule whose query fails keeps its alerts and reports
`health: err`. `Evaluator::alerts_series` gives `ALERTS` / `ALERTS_FOR_STATE`.

What is notified, as Alertmanager would: a firing alert when it starts firing and every
`repeatInterval`; its end once, if its firing was notified. An alert held by an active silence is
not notified (shown as `silenced`, with the silences holding it); once the silence ends, it is.
A delivery that fails is tried again at the next evaluation.

## Silences

`{ "id", "matchers": [{ "name", "op": "=" | "!=" | "=~" | "!~", "value" }], "startsAt",
"endsAt", "createdBy", "comment" }` (unix ms). Regexes are anchored; a missing label matches as
`""`; a silence needs an author, a window that ends after it starts and at least one matcher that
does not match `""`. `AlertStore::expire_silence` ends one now; expired silences are deleted after
120 hours.

## Plugging it in

| Trait | What it does | In `blokctl serve` |
|---|---|---|
| `QueryEngine::instant(expr, at_ms)` | the rule's instant vector | `blok-promql` over `blok-tsdb` |
| `AlertStore` | alerts and silences | `blok_store_sql::SqlStore`: `blok_tsdb_alerts`, `blok_tsdb_silences` (host migration 17) |
| `Notifier::notify(&Notification)` | one delivery | `WorkflowNotifier` over a `RunStarter` |

`AlertManager::start(rules, store)` restores stored alerts (so `for` survives a restart);
`AlertManager::tick(now, engine, store, notifier)` evaluates the groups due, delivers and stores;
`AlertManager::next_tick_in(now)` says when to call it again; `reload` swaps a changed rule file.

`WorkflowNotifier` starts the run `alert:<notification id>` of the target's workflow with
`request.body` = `Notification::body()`: `{ id, status, alert, rule, fingerprint, severity,
summary, description, subject, text, labels, annotations, value, startsAt, endsAt, sentAt, via, to,
url, channels }`. The workflow `blokctl obs add alerting --backend blok` writes sends it with
`mail/send-template@1`, `workflows/notifications/notify@1` or `webhooks/deliver@1`, by `via`.
