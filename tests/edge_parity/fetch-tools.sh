#!/usr/bin/env bash
# Download the third-party binaries the edge parity suite and benchmark use, checked against
# pinned digests: Caddy (the reference edge) and oha (the load generator), linux amd64.
#
#   tests/edge_parity/fetch-tools.sh            # into ~/.cache/blok-edge-tools/bin
#   export PATH="$HOME/.cache/blok-edge-tools/bin:$PATH"
#
# Bumping a version: change it here with the new digest (Caddy publishes caddy_<v>_checksums.txt
# in its release; oha publishes no checksum file, so its digest is pinned on first download).
set -euo pipefail

CADDY_VERSION="2.11.9"
CADDY_SHA512="0e85544340290a16ce4bfb76fe7d65e9de1bf3a6e67f5ccfff30b30d27ea4c73e078077b7bf3e58ae60b6b12e44327705287059c775bca5782e8ee85ea7edd75"
OHA_VERSION="1.17.0"
OHA_SHA256="85c6eb98066b8c8bd513b2dd96fafd8f9863249ea653606bae1ca2e3a75c43d2"

DEST="${BLOK_EDGE_TOOLS:-$HOME/.cache/blok-edge-tools}"
if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
  echo "fetch-tools.sh pins linux amd64 binaries; install caddy and oha yourself on $(uname -s)-$(uname -m)" >&2
  exit 2
fi
mkdir -p "$DEST/bin"
DL="$(mktemp -d)"
trap 'rm -rf "$DL"' EXIT

if [[ ! -x "$DEST/bin/caddy" ]] || ! "$DEST/bin/caddy" version | grep -q "^v$CADDY_VERSION "; then
  curl -fsSL -o "$DL/caddy.tar.gz" \
    "https://github.com/caddyserver/caddy/releases/download/v$CADDY_VERSION/caddy_${CADDY_VERSION}_linux_amd64.tar.gz"
  echo "$CADDY_SHA512  $DL/caddy.tar.gz" | sha512sum -c --quiet
  mkdir "$DL/caddy" && tar -xzf "$DL/caddy.tar.gz" -C "$DL/caddy" caddy
  install -m 0755 "$DL/caddy/caddy" "$DEST/bin/caddy"
fi

if [[ ! -x "$DEST/bin/oha" ]] || ! "$DEST/bin/oha" --version | grep -q " $OHA_VERSION$"; then
  curl -fsSL -o "$DL/oha" "https://github.com/hatoo/oha/releases/download/v$OHA_VERSION/oha-linux-amd64"
  echo "$OHA_SHA256  $DL/oha" | sha256sum -c --quiet
  install -m 0755 "$DL/oha" "$DEST/bin/oha"
fi

"$DEST/bin/caddy" version
"$DEST/bin/oha" --version
echo "tools in $DEST/bin"
