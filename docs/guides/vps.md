# One server: systemd, Postgres and backups

The simplest production there is: one Linux machine from any provider, Postgres on
it, the app under `systemd`, and a backup every night that you have restored at least
once. It fits a small team well past its first customers. When one machine is no
longer enough, see [Deploy](deploy.md).

You need Debian 12, Ubuntu 24.04 or newer with `sudo`, and about 1 GB of memory.
Every step runs on the server, in order.

## 1. Postgres

```bash guide-test
sudo apt-get update -qq
sudo apt-get install -y -qq postgresql curl jq
sudo systemctl enable --now postgresql
sudo useradd --system --create-home --home-dir /srv/shop --shell /usr/sbin/nologin shop
sudo -u postgres createuser shop
sudo -u postgres createdb --owner shop shop
```

The app connects through Postgres's local socket as the system user `shop`, so there
is no database password to keep, and Postgres listens to nobody outside the machine.

## 2. blokctl

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
```

```bash guide-test
sudo install -m 755 "$(command -v blokctl)" /usr/local/bin/blokctl
```

## 3. The app

Any BLOK app works: copy its folder (without `.blok/`) to `/srv/shop/app`. This one
keeps notes, with nodes that come with BLOK:

```bash guide-test
blokctl init app --runtimes runtime.nodejs && cd app
rm -rf nodes/v1/greet workflows/v1/hello
```

```sql file=migrations/0001_notes.sql
CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT NOT NULL);
```

```sql file=queries/create-note.sql
INSERT INTO notes (id, title) VALUES (:id, :title) RETURNING id, title
```

```sql file=queries/list-notes.sql
SELECT id, title FROM notes ORDER BY title
```

```json file=workflows/v1/create-note/create-note.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "create-note",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST", "path": "/notes", "status": 201,
      "auth": { "mode": "required" },
      "body": { "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"], "additionalProperties": false },
      "errors": { "sql_constraint_failed": 409, "sql_expect_failed": 409, "random_unavailable": 503 }
    }
  },
  "steps": [
    { "name": "id", "node": "id/uuid@1", "inputs": {} },
    { "name": "note", "node": "db/write@1", "inputs": { "query": "create-note", "params": { "id": "${id.id}", "title": "${request.body.title}" }, "expect": 1 } }
  ],
  "result": "${note.rows.0}"
}
```

```json file=workflows/v1/list-notes/list-notes.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "list-notes",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/notes" } },
  "steps": [{ "name": "notes", "node": "db/query@1", "inputs": { "query": "list-notes" } }],
  "result": { "notes": "${notes.rows}" }
}
```

```bash guide-test
blokctl check
sudo rsync -a --delete --exclude .blok --exclude .git ./ /srv/shop/app/
sudo chown -R shop: /srv/shop/app
```

## 4. Secrets

One file, readable by root only. `systemd` hands its values to the app:

```bash guide-test
sudo install -d -m 755 /etc/blok
sudo install -m 600 /dev/null /etc/blok/shop.env
sudo tee /etc/blok/shop.env >/dev/null <<EOF
DATABASE_URL=postgres:///shop?host=/var/run/postgresql&user=shop
BLOK_JWT_SECRET=$(openssl rand -hex 32)
EOF
```

An app with connections (mail, a payment provider) gets them as one JSON line in
`BLOK_CONNECTIONS_JSON`, in the same file. Keep a copy of this file somewhere safe: it
is not in the database backup, and without it a restored server cannot verify tokens.

## 5. The service

Keep these files in the app, under `deploy/`, so they are versioned with it:

```ini file=deploy/blok-shop.service
[Unit]
Description=shop (BLOK)
After=network-online.target postgresql.service
Wants=network-online.target

[Service]
User=shop
WorkingDirectory=/srv/shop/app
EnvironmentFile=/etc/blok/shop.env
ExecStart=/usr/local/bin/blokctl serve --workers --host 127.0.0.1 --port 8080
Restart=always
RestartSec=2
# serve answers SIGTERM by finishing the requests in flight
TimeoutStopSec=40
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/srv/shop
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
```

```bash guide-test
sudo install -m 644 deploy/blok-shop.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now blok-shop
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:8080/ready
```

`serve` applied the migration at boot. `enable` starts the app again after a reboot, and
`Restart=always` after a crash. Its logs are in `journalctl -u blok-shop -f`.

### HTTPS

Point your domain at the server, open ports 80 and 443, and add BLOK's own
[edge](edge.md) to `blok.json`. It gets the certificate and renews it:

```json
"edge": { "domains": ["shop.example.com"], "acme": { "email": "ops@example.com" } }
```

The edge listens on ports below 1024, which the unit has to allow with one more line in
`[Service]`: `AmbientCapabilities=CAP_NET_BIND_SERVICE`.

## 6. A backup every night

```bash file=deploy/blok-backup
#!/bin/bash
# Dumps the shop database, checks that the dump can be read, and keeps 14 days.
set -euo pipefail
umask 077
file="/var/backups/shop/shop-$(date -u +%Y%m%dT%H%M%SZ).dump"
pg_dump --format=custom --file="$file.partial" shop
pg_restore --list "$file.partial" >/dev/null
mv "$file.partial" "$file"
find /var/backups/shop -name 'shop-*.dump' -mtime +14 -delete
# Copy it off this machine here, for example:
#   rclone copy "$file" backups:shop/
```

```ini file=deploy/blok-backup.service
[Unit]
Description=Back up the shop database

[Service]
Type=oneshot
User=postgres
ExecStart=/usr/local/bin/blok-backup
```

```ini file=deploy/blok-backup.timer
[Unit]
Description=Back up the shop database every night

[Timer]
OnCalendar=*-*-* 03:15:00
Persistent=true

[Install]
WantedBy=timers.target
```

```bash guide-test
sudo install -m 755 deploy/blok-backup /usr/local/bin/
sudo install -d -o postgres -g postgres -m 700 /var/backups/shop
sudo install -m 644 deploy/blok-backup.service deploy/blok-backup.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now blok-backup.timer
```

The dump holds the app's tables and BLOK's own (queued jobs, durable runs), so a restored
app also resumes what it had pending. `Persistent=true` runs a missed backup when the
machine comes back.

A backup on the same disk goes with the disk. Fill in the copy at the end of the script
before you count on it.

## 7. Restore it once, now

Write a note and take a backup:

```bash guide-test
SECRET=$(sudo sed -n 's/^BLOK_JWT_SECRET=//p' /etc/blok/shop.env)
b64() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
JWT=$(printf '{"alg":"HS256","typ":"JWT"}' | b64).$(printf '{"sub":"ops","exp":%s}' "$(($(date +%s) + 600))" | b64)
TOKEN=$JWT.$(printf %s "$JWT" | openssl dgst -sha256 -hmac "$SECRET" -binary | b64)
curl -fsS -X POST http://127.0.0.1:8080/notes -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"title":"Keep me"}'
sudo systemctl start blok-backup
sudo ls -lh /var/backups/shop
```

Now lose the data, and see it gone:

```bash guide-test
sudo -u postgres psql -d shop -c 'DROP TABLE notes'
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8080/notes)" = 500
```

Restore into a new database first, so a bad dump never costs you the one you have. Only
when it is complete, swap the names:

```bash guide-test
DUMP=$(sudo sh -c 'ls -t /var/backups/shop/*.dump | head -1')
sudo -u postgres createdb --owner shop shop_restored
sudo -u postgres pg_restore --exit-on-error --dbname shop_restored "$DUMP"
sudo -u postgres psql -d shop_restored -c 'SELECT count(*) FROM notes'

sudo systemctl stop blok-shop
sudo -u postgres psql -c 'ALTER DATABASE shop RENAME TO shop_broken' \
  -c 'ALTER DATABASE shop_restored RENAME TO shop'
sudo systemctl start blok-shop
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:8080/ready
curl -fsS http://127.0.0.1:8080/notes | jq -e '.notes | map(.title) == ["Keep me"]'
```

Drop `shop_broken` when you no longer need it. Repeat this restore after a change to the
backup, and every few months: a backup nobody restored is a guess.

On a new machine the restore is the same: steps 1 to 6, with your saved
`/etc/blok/shop.env`, then `pg_restore` of the copy you keep elsewhere.

## 8. A new version

Copy the new folder over the old one and restart. `serve` finishes the requests in
flight, applies new migrations and comes back, which takes a second or two:

```bash guide-test
sudo rsync -a --delete --exclude .blok --exclude .git ./ /srv/shop/app/
sudo chown -R shop: /srv/shop/app
sudo systemctl start blok-backup
sudo systemctl restart blok-shop
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:8080/ready
```

The app also survives a crash:

```bash guide-test
sudo systemctl kill --signal=KILL blok-shop
sleep 3
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:8080/ready
systemctl is-active blok-shop blok-backup.timer
```

## 9. Studio, if you want it

`blokctl deploy init --target systemd --studio` writes the unit of [Studio](studio.md#studio-in-a-process-of-its-own) beside the app's. It is a
process of its own that you start and stop, and it answers only on this machine:

```bash guide-test
blokctl deploy init --target systemd --studio --domain shop.example.com
sudo install -m 644 deploy/systemd/blok-app-studio.service /etc/systemd/system/blok-shop-studio.service
sudo sed -i 's|User=app|User=shop|; s|/srv/app/|/srv/shop/|; s|/etc/blok/app.env|/etc/blok/shop.env|' /etc/systemd/system/blok-shop-studio.service
sudo systemctl daemon-reload
sudo -u shop bash -c 'cd /srv/shop/app && blokctl studio keys add --name Ana --db "postgres:///shop?host=/var/run/postgresql&user=shop"' > ana.txt
sudo systemctl start blok-shop-studio
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:4000/ready
curl -sf http://127.0.0.1:4000/__blok/api/v1/runs -H "authorization: Bearer $(head -1 ana.txt)"
sudo systemctl stop blok-shop-studio
```

The `sed` is there because this guide's `blok.json` is named `app`. From your computer, open it with
`ssh -L 4000:127.0.0.1:4000 <server>` and `http://127.0.0.1:4000`.

To give it an address, `studio.shop.example.com`, install `deploy/systemd/edge.json` as `/etc/blok/edge.json` and start `blok-edge.service`: one
[edge](edge.md) for the app and for Studio, with a certificate each. Take `"edge"` out of `blok.json` first, since two edges cannot share the ports.

What each key may do, and how to cancel one: [Studio on a server](studio.md#on-a-server).

## Mistakes to avoid

- **A backup only on the server.** Copy each dump to another provider or account.
- **Forgetting `/etc/blok/shop.env`.** The database backup does not hold your secrets.
- **Running `serve` without `--workers`.** Queues, crons and retries would never run.
- **Opening port 8080 to the internet.** The app listens on `127.0.0.1`; the edge faces out.
