#!/usr/bin/env bash
# Edge parity target adapter: Caddy (the reference). See ../README.md for the adapter contract.
#   caddy.sh start   render $WORK/Caddyfile from Caddyfile.tmpl and start caddy in the background
#   caddy.sh stop    stop it
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${CADDY:-}" ]]; then
  CADDY="$(command -v caddy || echo "${BLOK_EDGE_TOOLS:-$HOME/.cache/blok-edge-tools}/bin/caddy")"
fi

case "${1:-}" in
  start)
    if [[ "$TLS_MODE" == "acme" ]]; then
      CADDY_GLOBAL_TLS="renew_interval ${RENEW_CHECK_INTERVAL}
	cert_issuer acme {
		dir ${ACME_DIRECTORY}
		trusted_roots ${ACME_CA_ROOT}
		email ${ACME_EMAIL}
	}"
      CADDY_SITE_TLS=""
    else
      CADDY_GLOBAL_TLS="auto_https disable_certs"
      CADDY_SITE_TLS="tls ${TLS_CERT} ${TLS_KEY}"
    fi
    export CADDY_GLOBAL_TLS CADDY_SITE_TLS
    python3 -I "$HERE/../lib/render.py" "${CADDY_TEMPLATE:-$HERE/Caddyfile.tmpl}" "$WORK/Caddyfile"
    "$CADDY" fmt --overwrite "$WORK/Caddyfile" >/dev/null 2>&1 || true
    XDG_DATA_HOME="$WORK/caddy-xdg" XDG_CONFIG_HOME="$WORK/caddy-xdg" \
      nohup "$CADDY" run --config "$WORK/Caddyfile" --adapter caddyfile >"$WORK/target.log" 2>&1 &
    echo $! >"$WORK/target.pid"
    ;;
  stop)
    if [[ -f "$WORK/target.pid" ]]; then
      kill "$(cat "$WORK/target.pid")" 2>/dev/null || true
      rm -f "$WORK/target.pid"
    fi
    ;;
  version)
    "$CADDY" version
    ;;
  *)
    echo "usage: caddy.sh start|stop|version" >&2
    exit 2
    ;;
esac
