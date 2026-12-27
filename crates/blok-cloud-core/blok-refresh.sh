#!/bin/sh
# Restarts the edge and the agent of a BLOK host when an update replaced a library, or the blokctl, they
# run on (CLOUD-588). A second edge serves the same ports meanwhile, so none is ever closed. Each host of
# a team has its own five minutes of the day, by its mesh address: they never restart together.
# The control plane installs this text (blok-cloud lib/hosts/refresh.ts): change both together.
#
#   blok-refresh          when it is needed and it is this host's turn (blok-refresh.timer)
#   blok-refresh --now    when it is needed
set -u
edge=blok-edge.service
next=blok-edge-next.service
agent=blok-agent.service

pid() { systemctl show --property MainPID --value "$1"; }
stale() {
  p=$(pid "$1")
  [ "${p:-0}" -gt 0 ] && grep -Eq '(\.so[^/]*|/blokctl) \(deleted\)$' "/proc/$p/maps"
}
serving() {
  p=$(pid "$1")
  [ "${p:-0}" -gt 0 ] && ss -Hltnp 'sport = :80' | grep -q "pid=$p,"
}
serves_soon() {
  for _ in $(seq 60); do
    serving "$1" && return 0
    sleep 1
  done
  echo "$1 does not serve after 60 s" >&2
  return 1
}

# 07:05 UTC for the first host, after the hour in which Ubuntu and Debian install updates.
my_turn() {
  n=$(sed -n 's/.*"meshAddress": *"[0-9]*\.[0-9]*\.\([0-9]*\)\.\([0-9]*\).*/\1 \2/p' /var/lib/blok-agent/identity.json)
  [ -n "$n" ] || return 1
  n=$((${n% *} * 256 + ${n#* }))
  [ $(($(date +%s) / 300 % 288)) -eq $(((n + 84) % 288)) ]
}

# The second edge starts first and stops last. When one of the two does not come up, the other stays.
swap_edge() {
  if ! serving $edge && ! serving $next; then
    systemctl restart $edge
    return
  fi
  # A connection half open on the edge that stops goes to the one that stays.
  sysctl -qw net.ipv4.tcp_migrate_req=1 || true
  systemctl start $next
  serves_soon $next || { systemctl stop $next; return 1; }
  systemctl restart $edge
  serves_soon $edge || return 1
  systemctl stop $next
}

# A restart of the agent ends the build, or the copy of an image, it is doing.
busy() {
  xargs -r ps -o args= -p < /sys/fs/cgroup/system.slice/$agent/cgroup.procs 2>/dev/null |
    grep -Eq '^(podman (build|save|load)|git) |deploy init'
}

swap=no
if systemctl is-active --quiet $next || stale $edge; then swap=yes; fi
if [ $swap = no ] && ! stale $agent; then exit 0; fi
[ "${1:-}" = --now ] || my_turn || exit 0

if [ $swap = yes ]; then
  swap_edge || exit 1
  echo "the edge runs on the updated libraries"
fi
if stale $agent; then
  if busy; then
    echo "the agent is building or copying an image: it restarts on the next turn"
    exit 0
  fi
  systemctl restart $agent
  echo "the agent runs on the updated libraries"
fi
