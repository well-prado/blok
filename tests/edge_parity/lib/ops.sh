# shellcheck shell=bash
# Operation checks for BLOK's edge (CLOUD-49, plan P1-10), sourced by run.sh after the parity
# checks, with the certificates Pebble just renewed. They follow docs/runbooks/edge.md command by
# command, on the real `blokctl edge` process.

OPS_HOSTS=("$HOST_APP" "$HOST_WS" "$HOST_SSE" "$HOST_STATIC")

edge_pid() { cat "$WORK/target.pid"; }

start_same_config() { # starts `blokctl edge` on the config as it is on disk, never rendered again
  RUST_LOG="${RUST_LOG:-info}" nohup "$BLOKCTL" edge --config "$WORK/edge.json" >>"$WORK/target.log" 2>&1 &
  echo $! >"$WORK/target.pid"
}

wait_gone() { # pid, seconds
  local until=$((SECONDS + $2))
  while kill -0 "$1" 2>/dev/null; do ((SECONDS < until)) || return 1; sleep 0.1; done
}

serials() { local h; for h in "${OPS_HOSTS[@]}"; do cert_serial "$h"; done; }

all_serve() { # serials: one per host, or there is nothing to compare with
  [[ "$(grep -c . <<<"$1")" == "${#OPS_HOSTS[@]}" ]] || { echo "not every host had a certificate to begin with"; return 1; }
}

wait_serials() { # expected serials: every host serves the certificate it had
  local until=$((SECONDS + 10))
  while [[ "$(serials)" != "$1" ]]; do ((SECONDS < until)) || return 1; sleep 0.2; done
}

t_upgrade_no_downtime() {
  local old load out
  old="$(edge_pid)"
  python3 -I "$HERE/lib/client.py" load "$HOST_APP" "$HTTPS_PORT" "$CA" 6 >"$WORK/load.out" 2>&1 &
  load=$!
  sleep 1.5
  start_same_config
  sleep 1.5
  kill -0 "$(edge_pid)" 2>/dev/null || { kill "$load"; echo "the second edge did not start"; return 1; }
  kill -TERM "$old"
  wait_gone "$old" 35 || { echo "the old edge did not exit after SIGTERM"; return 1; }
  wait "$load" || { tail -n1 "$WORK/load.out"; return 1; }
  out="$(tail -n1 "$WORK/load.out")"
  echo "$out while pid $old drained and pid $(edge_pid) took over"
}

t_kill9_keeps_certificates() {
  local before old
  before="$(serials)"
  all_serve "$before" || return 1
  docker pause "$PEBBLE_NAME" >/dev/null || return 1
  old="$(edge_pid)"
  kill -9 "$old"
  wait_gone "$old" 5
  start_same_config
  if ! wait_serials "$before"; then
    docker unpause "$PEBBLE_NAME" >/dev/null
    echo "after kill -9 the hosts serve other certificates, or none"
    return 1
  fi
  docker unpause "$PEBBLE_NAME" >/dev/null
  echo "4 hosts serve the same certificates after kill -9, with the CA down"
}

t_backup_restore() {
  local before old status=0
  before="$(serials)"
  all_serve "$before" || return 1
  # docs/runbooks/edge.md, Backup.
  tar -C "$WORK" -czpf "$WORK/edge-backup.tar.gz" edge.json edge-certs || return 1
  # The host is lost: no process, no configuration, no certificates, and the CA does not answer.
  docker pause "$PEBBLE_NAME" >/dev/null || return 1
  old="$(edge_pid)"
  kill -9 "$old"
  wait_gone "$old" 5
  mkdir "$WORK/lost"
  mv "$WORK/edge.json" "$WORK/edge-certs" "$WORK/lost/"
  # docs/runbooks/edge.md, Restore.
  tar -C "$WORK" -xzpf "$WORK/edge-backup.tar.gz" || status=1
  "$BLOKCTL" edge --config "$WORK/edge.json" --check >/dev/null || status=1
  start_same_config
  wait_serials "$before" || status=1
  docker unpause "$PEBBLE_NAME" >/dev/null
  ((status == 0)) || { echo "the restored edge does not serve the certificates of the backup"; return 1; }
  if find "$WORK/edge-certs" -type f ! -perm 600 | grep -q .; then echo "a restored key is not 0600"; return 1; fi
  echo "4 hosts serve the certificates of the backup, with the CA down and keys 0600"
}
