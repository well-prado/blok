#!/usr/bin/env bash
# Apps that sleep on a real host (CLOUD-263): the agent's Quadlet units under systemd, Podman and
# gVisor, `blokctl edge` in front and Postgres outside the sandbox. Runs as root on a throwaway
# machine (a CI runner, a VM): it writes /etc/containers/systemd, /etc/subuid and
# /var/lib/blok-agent, and leaves the gVisor it installs in /usr/local/lib/blok-gvisor.
# Needs systemd with cgroups v2, podman, zstd, curl, bun and a Postgres server (initdb).
#
#   sudo -E env PATH="$PATH" scripts/resilience/sleep-podman.sh <blokctl> <resilience_sleep test binary>
set -euo pipefail
cd "$(dirname "$0")/../.."
blokctl=$(realpath "$1")
test=$(realpath "$2")
work=$(mktemp -d)
chmod 755 "$work"
gvisor=/usr/local/lib/blok-gvisor
port=25471 # below 32768: Linux lends the ports from there on to outgoing connections

pg_bin=$(ls -d /usr/lib/postgresql/*/bin | sort -V | tail -1)
as_pg() { setpriv --reuid=postgres --regid=postgres --clear-groups env LC_ALL=C "$@"; }
finish() {
  systemctl stop blok-ins_shop.service 2>/dev/null || true
  rm -rf /etc/containers/systemd/blok-ins_shop.container /var/lib/blok-agent/frozen/ins_shop
  as_pg "$pg_bin/pg_ctl" -D "$work/pg/data" -m immediate stop >/dev/null 2>&1 || true
  rm -rf "$work"
  systemctl start podman-auto-update.timer 2>/dev/null || true
}
trap finish EXIT

if pgrep -f "blokctl edge --config" >/dev/null; then
  echo "An edge runs already: it would share the test's ports, and take some of its requests." >&2
  exit 1
fi
# Its prune deletes an image still without a name, as `podman import` makes one before it names it.
systemctl stop podman-auto-update.timer podman-auto-update.service 2>/dev/null || true
crates/blok-cloud-core/install-gvisor.sh "$gvisor"

# The app's image: blokctl, bun, their libraries and the project of the resilience tests.
root=$work/root
mkdir -p "$root"/{usr/bin,usr/lib,usr/lib64,tmp,etc,proc,dev,sys,app}
for d in bin lib lib64; do ln -s "usr/$d" "$root/$d"; done
bun=$(realpath "$(command -v bun)")
for bin in "$blokctl" "$bun"; do
  ldd "$bin" | grep -o '/[^ ]*' | while read -r lib; do
    to=$root/usr/${lib#/}
    to=${to/\/usr\/usr\//\/usr\/}
    mkdir -p "$(dirname "$to")" && cp -L "$lib" "$to"
  done
done
cp "$blokctl" "$root/usr/bin/blokctl"
cp "$bun" "$root/usr/bin/bun"
(cd "$root/app" && "$blokctl" init . --runtimes runtime.bun >/dev/null)
cp -r crates/blok-cli/tests/fixtures/resilience/* "$root/app/"
rm -rf "$root/app/.blok/build"
tar -C "$root" -c . | podman import --quiet \
  --change 'CMD ["/usr/bin/blokctl","--cwd","/app","serve","--host","0.0.0.0","--workers"]' \
  --change 'ENV PATH=/usr/bin' --change 'ENV HOME=/tmp' - localhost/apps/blok-sleep:1

install -d -o postgres "$work/pg"
as_pg "$pg_bin/initdb" -D "$work/pg/data" -U blok --auth=trust -E UTF8 --locale=C >/dev/null
echo "host all all 10.91.0.0/16 trust" >>"$work/pg/data/pg_hba.conf"
as_pg "$pg_bin/pg_ctl" -D "$work/pg/data" -l "$work/pg/log" -w start \
  -o "-p $port -c listen_addresses=* -c unix_socket_directories=''" >/dev/null

# The image just imported is still in memory only. The kernel writes it out 30 s later, in the middle of
# the measured wakes, and the wakes of those seconds took 1 to 2 s (BLOK-554): have it done before.
sync

# The gateway of the test's app (port 3190), which is this machine.
export BLOK_SLEEP_PG="postgres://blok@10.91.49.217:$port/postgres"
BLOK_RESILIENCE_BIN=$blokctl "$test" on_podman_and_gvisor --ignored --nocapture --test-threads=1
