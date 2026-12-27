#!/usr/bin/env bash
# The start of docs/getting-started.md with the published blokctl, on PATH as the installer left it:
# an app, its route, Studio, a node of the public catalog and the app's tests. Nothing is built.
# Runs on Linux, macOS and Windows (Git Bash), by .github/workflows/install.yml.
set -euo pipefail
export MSYS_NO_PATHCONV=1

work="$(mktemp -d)"
server=""
stop() {
	[ -n "$server" ] || return 0
	if command -v taskkill >/dev/null 2>&1; then
		taskkill /F /T /PID "$(cat "/proc/$server/winpid")" >/dev/null 2>&1 || true
	else
		kill "$server" 2>/dev/null || true
	fi
	wait "$server" 2>/dev/null || true
	server=""
}
trap stop EXIT
trap 'echo "FAILED at line $LINENO"; cat "$work/dev.log" 2>/dev/null || true' ERR

expect() { # expect <text> <curl args...>
	local want="$1" got
	shift
	got="$(curl -sS --retry 30 --retry-all-errors --retry-delay 1 -f "$@")"
	case "$got" in
		*"$want"*) echo "ok   ${*: -1}" ;;
		*) echo "FAIL ${*: -1} answered: $got" && return 1 ;;
	esac
}

blokctl --version
cd "$work"
blokctl init my-app --runtimes runtime.nodejs
cd my-app
blokctl dev >"$work/dev.log" 2>&1 &
server=$!

base=http://127.0.0.1:3000
expect '"status":"ok"' "$base/health"
expect '"greeting":"Hello, world!"' -X POST -H 'content-type: application/json' -d '{"name": "world"}' "$base/hello"
expect '<div id=' "$base/__blok/studio"

blokctl node search place | grep -q open-meteo/search-place@1
blokctl node add open-meteo/search-place@1
blokctl new workflow places/find --node open-meteo/search-place@1 --method GET
expect '"name":"Lisbon"' "$base/places/find?name=Lisbon&limit=1"

blokctl test
blokctl check
blokctl doctor
stop
echo "The start of the guide works with $(blokctl --version)."
