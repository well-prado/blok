#!/usr/bin/env bash
# Plane as its makers ship it against its port on BLOK 3 (BLOK-52, FORGE-56): the same front, data and
# requests, one system up at a time. Needs only Docker with Compose, and git:
#
#   bench/plane-ram/run.sh
#
# The official API runs once for each number of gunicorn workers in WORKERS: its default, one per CPU,
# and the 2 x CPU + 1 gunicorn's documentation suggests. Numbers are `docker stats` in MiB.
# SECONDS_OF_LOAD (60) and CLIENTS (16) set the load; PLANE_APP measures a port of your own.
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(mktemp -d)"
CPUS="$(docker info --format '{{.NCPU}}')"
LOAD="${SECONDS_OF_LOAD:-60}" CLIENTS="${CLIENTS:-16}"
WORKERS="${WORKERS:-1 $CPUS $((CPUS * 2 + 1))}"
if [ -z "${PLANE_APP:-}" ]; then
	PLANE_APP="$OUT/plane-on-blok"
	git clone -q --depth 1 https://github.com/well-prado/plane-on-blok "$PLANE_APP"
fi
mkdir -p "$PLANE_APP"/{schemas,templates} # an older port has none, and the image copies them
BLOK_VERSION="${BLOK_VERSION:-$(sed -n 's/.*"blok": *"\([^"]*\)".*/\1/p' "$PLANE_APP/blok.json" | head -1)}"
export PLANE_APP BLOK_VERSION

up() { # up <official|port>
	docker compose -f "$1.yml" up -d --build --quiet-pull >"$OUT/up.log" 2>&1 || { cat "$OUT/up.log" >&2 && return 1; }
}
load() { # load <container whose network to join> <arguments of load.ts>
	docker run --rm --name bench-load --network "container:$1" -v "$PWD:/bench:ro" -v "$OUT:/out" \
		oven/bun:1.3-slim bun /bench/load.ts "${@:2}"
}
mib() { # mib <official|port>: "<total> <containers>", and one line per container in $OUT/each
	docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' | awk -v p="plane-$1-" '
		index($1, p) == 1 { n = $2 + 0; if ($2 ~ /GiB/) n *= 1024; if ($2 ~ /KiB/) n /= 1024; t += n; c++; sub(p, "", $1); printf "  %-16s %7.0f\n", $1, n > "/dev/stderr" }
		END { printf "%.0f %d\n", t, c }' 2>"$OUT/each"
}
measure() { # measure <official|port> <container the clients reach> <label>
	local name="$1" door="$2" label="$3" peak=0 now pid
	sleep 60
	echo "== $label"
	echo "at rest: $(mib "$name") containers"
	cat "$OUT/each"
	load "$door" run "/out/$name.json" "$LOAD" "$CLIENTS" >"$OUT/load.json" &
	pid=$!
	while kill -0 "$pid" 2>/dev/null; do
		now="$(mib "$name" | cut -d' ' -f1)"
		if [ "$now" -gt "$peak" ]; then peak="$now" && cp "$OUT/each" "$OUT/peak"; fi
	done
	echo "peak under load: $peak"
	cat "$OUT/peak"
	echo "requests: $(cat "$OUT/load.json")"
}
seed() { # seed <official|port> <container> <base url>
	local tries=0
	until load "$2" seed "$1" "$3" "/out/$1.json" 2>"$OUT/seed.log"; do
		tries=$((tries + 1))
		if [ "$tries" -gt 120 ]; then cat "$OUT/seed.log" >&2 && return 1; fi
		sleep 5
	done
}
trap 'docker compose -f official.yml down -v >/dev/null 2>&1; docker compose -f port.yml down -v >/dev/null 2>&1' EXIT

echo "$CPUS CPUs, $CLIENTS clients for ${LOAD}s, BLOK $BLOK_VERSION"
if [ -n "$WORKERS" ]; then
	GUNICORN_WORKERS=1 up official
	seed official plane-official-proxy-1 http://127.0.0.1
	for workers in $WORKERS; do
		GUNICORN_WORKERS="$workers" up official
		measure official plane-official-proxy-1 "Official Plane, $workers gunicorn worker(s)"
	done
	docker compose -f official.yml down -v >/dev/null 2>&1
fi
up port
seed port plane-port-plane-1 http://127.0.0.1:8080
measure port plane-port-plane-1 "Plane on BLOK 3"
