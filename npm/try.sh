#!/bin/sh
# Installs the packages npm/pack.mjs wrote, as npm would, and opens a project's Studio with them,
# twice: a browser finds the page, and nothing is left once the command ends. Says how long each took.
#
#   sh npm/try.sh <packages folder> <platform, e.g. linux-x64>
set -eu

packages=$(cd "$1" && pwd)
work=$(mktemp -d)
studio=""
# Windows has no signal to send: the console's Ctrl-C is what reaches both there.
end() {
  if command -v taskkill >/dev/null 2>&1; then
    MSYS_NO_PATHCONV=1 taskkill /F /T /PID "$(cat "/proc/$studio/winpid")" >/dev/null 2>&1 || true
  else
    kill -TERM "$studio" 2>/dev/null || true
  fi
  wait "$studio" 2>/dev/null || true
  studio=""
}
stop() {
  [ -z "$studio" ] || end
  rm -rf "$work"
}
now() { node -p 'Date.now()'; }
trap stop EXIT

fail() {
  echo "npm try: $1" >&2
  cat "$work/log" >&2 2>/dev/null || true
  exit 1
}

cd "$work"
for package in "blokctl-$2" blokctl; do
  npm pack "$packages/$package" --pack-destination "$work" >/dev/null 2>&1
done
npm init -y >/dev/null
began=$(now)
npm install --no-audit --no-fund ./blokjs-blokctl-"$2"-*.tgz ./blokctl-[0-9]*.tgz >/dev/null 2>&1 || fail "npm install"
echo "npm try: installed in $(($(now) - began)) ms"
blokctl="$work/node_modules/.bin/blokctl"

mkdir empty
if (cd empty && "$blokctl" studio >"$work/log" 2>&1); then fail "it opened a folder with no project"; fi
grep -q "has no blok.json" log || fail "it does not say how to make a project"

"$blokctl" init app >/dev/null
cd app
for time in first second; do
  began=$(now)
  BROWSER=none "$blokctl" studio >"$work/log" 2>&1 &
  studio=$!
  waited=0
  until grep -q "Studio: " "$work/log"; do
    waited=$((waited + 1))
    [ "$waited" -lt 600 ] || fail "it did not start"
    kill -0 "$studio" 2>/dev/null || fail "it ended by itself"
    sleep 0.1
  done
  echo "npm try: opened in $(($(now) - began)) ms, the $time time"
  link=$(sed -n 's/.*Studio: *\(http[^#]*\)#key=.*/\1/p' "$work/log")
  curl -fsS --noproxy '*' "$link" >"$work/page" && grep -q 'id="root"' "$work/page" || fail "$link is not the Studio's page"
  script=$(sed -n 's/.*<script[^>]* src="\([^"]*\)".*/\1/p' "$work/page" | head -n 1)
  curl -fsS --noproxy '*' -o /dev/null "${link%%/__blok/*}$script" || fail "the page's own script, $script, is not there"
  end
  if curl -fsS --noproxy '*' "$link" >/dev/null 2>&1; then fail "the app went on after its command ended"; fi
done
echo "npm try: ok"
