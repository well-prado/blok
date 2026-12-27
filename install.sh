#!/bin/sh
# Installs blokctl from the GitHub releases and checks its SHA-256 before installing.
#
#   curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
#
# BLOK_VERSION=v3.0.0-beta.44 pins a release; BLOK_INSTALL_DIR sets the folder (default ~/.local/bin).
set -eu

REPO="well-prado/blok"
DIR="${BLOK_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
  echo "blok install: $*" >&2
  exit 1
}

fetch() { # fetch <url> <file>
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    fail "needs curl or wget"
  fi
}

target() {
  arch=$(uname -m)
  case "$arch" in
    x86_64 | amd64) arch=x86_64 ;;
    arm64 | aarch64) arch=aarch64 ;;
    *) fail "no blokctl binary for CPU $arch" ;;
  esac
  case "$(uname -s)" in
    Darwin)
      # A shell under Rosetta reports x86_64 on Apple Silicon: install the native binary.
      [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ] && arch=aarch64
      echo "$arch-apple-darwin"
      ;;
    Linux)
      ldd --version 2>&1 | grep -qi musl && fail "no blokctl binary for musl Linux (Alpine) yet; use a glibc image such as debian:12-slim"
      echo "$arch-unknown-linux-gnu"
      ;;
    *) fail "no blokctl binary for $(uname -s); on Windows, run in PowerShell: irm https://raw.githubusercontent.com/$REPO/main/install.ps1 | iex" ;;
  esac
}

url_for() { # url_for <asset>
  if [ -n "${BLOK_VERSION:-}" ]; then
    echo "https://github.com/$REPO/releases/download/$BLOK_VERSION/$1"
    return
  fi
  fetch "https://api.github.com/repos/$REPO/releases?per_page=30" "$tmp/releases.json" ||
    fail "could not list the releases (GitHub API rate limit?); set BLOK_VERSION, e.g. BLOK_VERSION=v3.0.0-beta.44"
  # shortcut: the newest release that ships this binary wins, betas included; prefer stable releases once 3.0.0 ships.
  grep -o "\"browser_download_url\": *\"[^\"]*/$1\"" "$tmp/releases.json" | head -n 1 | sed 's/.*"\(https[^"]*\)"$/\1/'
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1
}

t=$(target)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

url=$(url_for "blokctl-$t")
[ -n "$url" ] || fail "no release ships blokctl-$t yet"
echo "Downloading $url"
fetch "$url" "$tmp/blokctl" || fail "download failed: $url"
fetch "$url.sha256" "$tmp/blokctl.sha256" || fail "download failed: $url.sha256"

want=$(cut -d ' ' -f 1 <"$tmp/blokctl.sha256")
got=$(sha256 "$tmp/blokctl")
[ -n "$want" ] && [ "$got" = "$want" ] || fail "SHA-256 mismatch for blokctl-$t (expected $want, got $got); nothing was installed"

mkdir -p "$DIR"
chmod +x "$tmp/blokctl"
mv "$tmp/blokctl" "$DIR/blokctl"
version=$("$DIR/blokctl" --version) || fail "installed $DIR/blokctl, but it does not run on this system (see the error above)"
echo "Installed $version at $DIR/blokctl"
case ":$PATH:" in
  *":$DIR:"*) ;;
  *) echo "Add it to your PATH: export PATH=\"$DIR:\$PATH\"" ;;
esac
