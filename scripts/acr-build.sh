#!/usr/bin/env bash
# Build an image from this repository in Azure Container Registry (ACR Tasks) from a clean
# context: the files git tracks at a commit, never the working tree.
#
# Why (CLOUD-78): `az acr build` walks every folder of the context before applying
# .dockerignore (Docker lets a later `!rule` bring a child back), so it opens target/
# (tens of GB) and fails with "[Errno 2] No such file or directory: ./target/release/deps/..."
# while cargo writes there; it also sweeps in agent worktrees. A `git archive` has none of that.
#
# Usage: scripts/acr-build.sh <registry> <image:tag> [dockerfile] [git ref]
#   scripts/acr-build.sh crblokcloudcus blokctl:3.0.0-beta.11 dockerfiles/Dockerfile.blokctl HEAD
# Extra `az acr build` flags go in AZ_ACR_BUILD_ARGS (e.g. "--platform linux/arm64").
set -euo pipefail

if [[ $# -lt 2 ]]; then
  sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi
registry=$1
image=$2
dockerfile=${3:-dockerfiles/Dockerfile.blokctl}
ref=${4:-HEAD}

root=$(git rev-parse --show-toplevel)
git -C "$root" cat-file -e "$ref:$dockerfile" 2>/dev/null || {
  echo "acr-build: $dockerfile is not tracked at $ref" >&2
  exit 2
}
context=$(mktemp -d "${TMPDIR:-/tmp}/blok-acr-build.XXXXXX")
trap 'rm -rf "$context"' EXIT

git -C "$root" archive --format=tar "$ref" | tar -x -C "$context"
echo "acr-build: context $(du -sh "$context" | cut -f1) from $(git -C "$root" rev-parse --short "$ref")"

# shellcheck disable=SC2086 # AZ_ACR_BUILD_ARGS is a list of flags on purpose
az acr build --registry "$registry" --image "$image" --file "$dockerfile" ${AZ_ACR_BUILD_ARGS:-} "$context"
