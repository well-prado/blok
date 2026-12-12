#!/usr/bin/env bash
# Stop the echo workers started by start.sh, by the PIDs it saved in .run/.
# A PID is only signalled when its command line still names that worker, so a
# stale PID file can never hit an unrelated process.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUN="$HERE/.run"

stop_one() {
	local name="$1" marker="$2"
	local pidfile="$RUN/$name.pid"
	[ -s "$pidfile" ] || { echo "[stop] $name: no pid file"; return 0; }
	local pid
	pid="$(cat "$pidfile")"
	if ! kill -0 "$pid" 2>/dev/null; then
		echo "[stop] $name: pid $pid not running"
		: >"$pidfile"
		return 0
	fi
	if ! ps -p "$pid" -o command= | grep -q -- "$marker"; then
		echo "[stop] $name: pid $pid is not the worker ($marker), leaving it alone" >&2
		: >"$pidfile"
		return 0
	fi
	kill -TERM "$pid" 2>/dev/null
	for _ in $(seq 1 50); do
		kill -0 "$pid" 2>/dev/null || break
		sleep 0.1
	done
	if kill -0 "$pid" 2>/dev/null; then
		kill -KILL "$pid" 2>/dev/null
		echo "[stop] $name: pid $pid killed (SIGKILL)"
	else
		echo "[stop] $name: pid $pid stopped"
	fi
	: >"$pidfile"
}

stop_one go "workers/go/dist/echo-worker"
stop_one python3 "sdks/python3/bin/serve.py"
stop_one rust "workers/rust/dist/release/echo-worker"
