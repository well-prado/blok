# Runbook: BLOK's edge

For whoever operates `blokctl edge` (several apps) or `blokctl serve` with an `"edge"` section (one
app). What each key means is in the [guide](../guides/edge.md); this page is what to do. The upgrade,
the `kill -9` and the backup and restore below run as written in `tests/edge_parity/run.sh edge`.

The examples keep everything in `/etc/blok-edge`:

```
/etc/blok-edge/edge.json          the configuration
/etc/blok-edge/certs/             certificates you bring (keys 0600)
/etc/blok-edge/acme/              acme.storage: the ACME account key and the issued certificates
```

Write `"acme": { "storage": "/etc/blok-edge/acme" }` as an absolute path: a relative one starts at the
folder the process runs in, not at the file's, so another working directory would look like an empty
store and order every certificate again.

## 1. Run it

```ini
# /etc/systemd/system/blok-edge@.service
[Unit]
Description=BLOK edge (%i)
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/opt/blok/%i/blokctl edge --config /etc/blok-edge/edge.json
WorkingDirectory=/etc/blok-edge
User=blok-edge
AmbientCapabilities=CAP_NET_BIND_SERVICE
KillSignal=SIGTERM
TimeoutStopSec=45
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
```

The instance name is the version (`blok-edge@3.0.0`, with its binary in `/opt/blok/3.0.0/`), so two
versions can run side by side during an upgrade. `TimeoutStopSec` must be longer than `drainTimeout`
(30 s by default), or systemd cuts the drain short.

**Verify:** `curl -s http://127.0.0.1:9180/health` (with `"admin": "127.0.0.1:9180"` in `listen`), and
`/status` shows every upstream `reachable`.

## 2. Change the configuration

```sh
blokctl edge --config /etc/blok-edge/edge.next.json --check
mv /etc/blok-edge/edge.next.json /etc/blok-edge/edge.json
```

Write the new file beside the old one and rename it, so the edge never reads half a file. It is picked
up within a second. `listen` and `trustedProxies` only change on a start: use the upgrade below with the
same version under another instance name.

**Verify:** `curl -s http://127.0.0.1:9180/status | jq '{loadedAt, lastError}'` has a new `loadedAt`
and `lastError` null. When it is not null, the file was refused and the old configuration is serving.

## 3. Upgrade without downtime

```sh
sudo systemctl start blok-edge@3.1.0      # same ports: SO_REUSEPORT
curl -s http://127.0.0.1:9180/health && systemctl is-active blok-edge@3.1.0
sudo systemctl stop blok-edge@3.0.0       # SIGTERM: drains, then exits
sudo systemctl enable blok-edge@3.1.0 && sudo systemctl disable blok-edge@3.0.0
```

Both must run as the same user: the kernel shares a port only between processes of one user. An
SSE stream of the old edge is cut when `drainTimeout` passes, and a WebSocket as soon as the old process
exits, since the drain waits for requests and not for WebSockets; their clients reconnect to the new one.

**Roll back:** the same steps with the versions swapped.

**Verify:** `ss -ltnp 'sport = :443'` lists only the new process.

## 4. It died (`kill -9`, out of memory, power)

Start it again; systemd already did. Certificates and the account key are written to a temporary file,
fsynced and renamed before the edge uses them, so what was served before is served after, without
asking the CA.

**Verify:** the certificate is the one from before, not a new order:

```sh
openssl s_client -connect 127.0.0.1:443 -servername shop.example.com </dev/null 2>/dev/null \
  | openssl x509 -noout -serial -enddate
```

## 5. Backup

Everything the edge needs is in the folder. Take it after a new certificate or a configuration change,
or once a day:

```sh
sudo tar -C /etc/blok-edge -czpf edge-backup.tar.gz edge.json certs acme
```

It can run while the edge serves: each certificate file is replaced whole, never written in place.
**The archive holds private keys**: encrypt it (`age -r <recipient>`) before it leaves the host. Folders
of `static` files are not in it; they belong to the deploy of their app.

## 6. Restore, on this host or another

```sh
sudo mkdir -p /etc/blok-edge
sudo tar -C /etc/blok-edge -xzpf edge-backup.tar.gz      # -p keeps the keys 0600
sudo chown -R blok-edge: /etc/blok-edge
blokctl edge --config /etc/blok-edge/edge.json --check
sudo systemctl start blok-edge@3.1.0
```

Then point the DNS at the new host. The restored certificates serve at once, even with the CA down.
One that expired since the backup is ordered again as soon as the names resolve to this host.

**No backup:** start with the configuration alone. The edge makes a new ACME account and orders every
certificate; Let's Encrypt allows a limited number of new certificates per domain per week, so do not
repeat it in a loop.

**Verify:** the `openssl` line of section 4 for each host, and `uncoveredHosts` in `/status` holds only
hosts ACME serves.

## 7. A certificate does not renew

`/status` lists each ACME certificate with its expiry, next renewal and last error; `RUST_LOG=info`
logs every attempt. Renewal starts at two thirds of the lifetime and retries with backoff, so there are
weeks to act.

| Last error says | Look at |
| --- | --- |
| connection refused, timeout | The CA calls port 80 from outside: firewall, `listen.http`, another process on `:80`. |
| unauthorized, wrong key authorization | The name resolves to another host, or a proxy in front answers `/.well-known/acme-challenge/` itself. |
| rate limited | Wait for the time it gives. Use Let's Encrypt's staging `directory` while testing. |
| CAA | The domain's CAA record does not allow the CA. |

In a hurry, bring a certificate: put it in `certs/` and list it in `"certs"`. File certificates take the
place of ACME for the hosts they cover, without a restart.

## 8. Back to Caddy

The edge keeps nothing Caddy needs. Stop it, start Caddy with one site per route
(`reverse_proxy <upstreams>`, or `root` with `file_server` for a `static` folder, and `encode gzip`),
and Caddy orders its own certificates. `tests/edge_parity/targets/Caddyfile.tmpl` is the same scenario
written for both.
