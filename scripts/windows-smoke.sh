#!/usr/bin/env bash
# BLOK on Windows, for real: one polyglot app through `blokctl init`, `new node`, `check`, `doctor`,
# `test`, `dev` and `serve` (SQLite, then Postgres when PG_URL is set). Runs in Git Bash on the CI's
# Windows runner (.github/workflows/windows.yml) and on Linux or macOS alike.
#
#   BLOKCTL=<path> LANGS="nodejs bun python3 go" PG_URL=postgres://... scripts/windows-smoke.sh
set -uo pipefail

# Git Bash rewrites an argument like `/nodejs` into a Windows path unless told not to.
export MSYS_NO_PATHCONV=1
BLOKCTL="${BLOKCTL:-blokctl}"
LANGS="${LANGS:-nodejs bun python3}"
PG_URL="${PG_URL:-}"
WORK="$(mktemp -d)"
failed=()
passed=()
server=""

ok() { passed+=("$1"); echo "ok   $1"; }
bad() { failed+=("$1"); echo "FAIL $1"; [ -n "${2:-}" ] && tail -c 4000 "$2"; return 0; }
step() { # step <name> <command...>
	local name="$1" log="$WORK/step.log"
	shift
	if "$@" >"$log" 2>&1; then ok "$name"; else bad "$name" "$log"; fi
}
stop_server() {
	[ -z "$server" ] && return
	if command -v taskkill >/dev/null 2>&1; then
		taskkill /F /T /PID "$(cat "/proc/$server/winpid")" >/dev/null 2>&1
	else
		kill "$server" 2>/dev/null
	fi
	wait "$server" 2>/dev/null
	server=""
}
trap stop_server EXIT

"$BLOKCTL" --version || exit 1
cd "$WORK" || exit 1
step "init" "$BLOKCTL" init shop --runtimes "$(for l in $LANGS; do printf 'runtime.%s,' "$l"; done | sed 's/,$//')"
cd shop || exit 1
for lang in $LANGS; do
	step "new node ($lang)" "$BLOKCTL" new node "win/$lang@1" --runtime "$lang"
	step "new workflow ($lang)" "$BLOKCTL" new workflow "win-$lang" --method POST --path "/$lang" --node "win/$lang@1"
done
"$BLOKCTL" runtime list
step "check" "$BLOKCTL" check
step "doctor" "$BLOKCTL" doctor
for lang in $LANGS; do step "test ($lang)" "$BLOKCTL" test "win/$lang@1"; done

routes() { # routes <label> <port> <curl args...>
	local label="$1" port="$2" code
	shift 2
	for lang in $LANGS; do
		code="$(curl -s -o "$WORK/answer" -w '%{http_code}' --max-time 180 "$@" -X POST "http://127.0.0.1:$port/$lang" -H 'content-type: application/json' -d '{"name":"Ada","message":"hi"}')"
		if [ "$code" = 200 ]; then ok "$label ($lang): $(head -c 160 "$WORK/answer")"; else bad "$label ($lang): $code $(head -c 400 "$WORK/answer")"; fi
	done
}
up() { # up <label> <port> <command...>
	local label="$1" port="$2"
	shift 2
	"$@" >"$WORK/server.log" 2>&1 &
	server=$!
	if curl -s --retry 90 --retry-all-errors --retry-delay 1 "http://127.0.0.1:$port/health" >/dev/null; then ok "$label boots"; else bad "$label boots" "$WORK/server.log"; fi
}
export BLOK_JWT_SECRET="a-long-random-secret-for-this-smoke-test"

up "dev" 3301 "$BLOKCTL" dev --port 3301
routes "dev" 3301
stop_server

up "serve (SQLite)" 3302 "$BLOKCTL" serve --workers --port 3302
routes "serve (SQLite)" 3302
stop_server

if [ -n "$PG_URL" ]; then
	up "serve (Postgres)" 3303 "$BLOKCTL" serve --workers --port 3303 --db "$PG_URL"
	routes "serve (Postgres)" 3303
	stop_server
fi

echo
echo "${#passed[@]} passed, ${#failed[@]} failed"
printf '  FAIL %s\n' "${failed[@]:-none}"
[ "${#failed[@]}" -eq 0 ]
