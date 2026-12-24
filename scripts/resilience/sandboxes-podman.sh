#!/usr/bin/env bash
# Sandboxes on a real host (CLOUD-273): the agent's own code against Podman and gVisor, with a public
# image that tries to get out. Runs as root on a throwaway machine (a CI runner, a VM): it writes
# /etc/subuid, loads the nftables table `blok_sandbox` and leaves gVisor in /usr/local/lib/blok-gvisor.
# Needs podman, nftables, iproute2, zstd and curl.
#
#   sudo scripts/resilience/sandboxes-podman.sh <sandboxes_podman test binary>
set -euo pipefail
cd "$(dirname "$0")/../.."
test=$(realpath "$1")
# Docker Hub refuses pulls without an account past a limit counted per address, which CI runners share:
# Google's public mirror of it serves the same image, and Docker Hub stays as the second try.
image=mirror.gcr.io/library/node:22-alpine
trap 'nft delete table inet blok_sandbox 2>/dev/null || true' EXIT

crates/blok-cloud-core/install-gvisor.sh /usr/local/lib/blok-gvisor
if ! podman pull --quiet "$image"; then
  image=docker.io/library/node:22-alpine
  podman pull --quiet "$image"
fi
BLOK_TEST_SANDBOX_IMAGE=$image BLOK_TEST_SANDBOX_INTERNET=1 \
  "$test" --ignored --nocapture --test-threads=1
