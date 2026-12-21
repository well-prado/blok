#!/usr/bin/env bash
# Memory of Plane as its makers ship it against its port on BLOK 3 (BLOK-52): the same front, data and
# requests, one system up at a time. Numbers are `docker stats` (a container's working set) in MiB.
#
#   PLANE_APP=<blok-forge>/plane TOOLS=<folder with blokctl and bun> bench/plane-ram/run.sh
#
# Needs docker, bun and jq. SECONDS_OF_LOAD (60) and CLIENTS (16) set the load.
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(mktemp -d)"
LOAD="${SECONDS_OF_LOAD:-60}" CLIENTS="${CLIENTS:-16}"

mib() { # mib <compose project>: "<total> <containers>" and one line per container
	docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' | awk -v p="$1-" '
		index($1, p) == 1 { n = $2 + 0; if ($2 ~ /GiB/) n *= 1024; if ($2 ~ /KiB/) n /= 1024; t += n; c++; sub(p, "", $1); printf "  %-16s %7.0f\n", $1, n > "/dev/stderr" }
		END { printf "%.0f %d\n", t, c }' 2>"$OUT/each"
}
measure() { # measure <official|port> <base url>
	local name="$1" base="$2" peak=0 now load
	docker compose -f "$name.yml" up -d --build --quiet-pull >"$OUT/up.log" 2>&1
	until bun load.ts seed "$name" "$base" "$OUT/$name.json" 2>"$OUT/seed.log"; do sleep 5; done
	sleep 60
	echo "$name at rest (after the seed): $(mib "plane-$name") containers"
	cat "$OUT/each"
	bun load.ts run "$OUT/$name.json" "$LOAD" "$CLIENTS" >"$OUT/load.json" &
	load=$!
	while kill -0 "$load" 2>/dev/null; do
		now="$(mib "plane-$name" | cut -d' ' -f1)"
		if [ "$now" -gt "$peak" ]; then peak="$now" && cp "$OUT/each" "$OUT/peak"; fi
	done
	echo "$name under load (peak): $peak"
	cat "$OUT/peak"
	echo "$name requests: $(cat "$OUT/load.json")"
	docker compose -f "$name.yml" down -v >/dev/null 2>&1
}
measure official http://127.0.0.1:18090
measure port http://127.0.0.1:18091
