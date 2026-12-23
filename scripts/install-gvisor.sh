#!/usr/bin/env bash
# Installs the gVisor release BLOK's hosts use (CLOUD-263) into the folder given, checked against
# its SHA-512. Does nothing when that release is there already. Needs curl, tar and zstd.
#
#   scripts/install-gvisor.sh [/usr/local/lib/blok-gvisor]
set -euo pipefail
to=${1:-/usr/local/lib/blok-gvisor}
release=20261223.0
case $(uname -m) in
  x86_64)
    arch=x86_64
    sum=5b30863844c9e71f69877e3b89d3530bce56577fc76ae2bec4dbebba1fb5542e4e4fff3b229705fb79485c21b1d064c5f73ce41a6fcf65ac1105b326a508cdc0
    ;;
  aarch64 | arm64)
    arch=aarch64
    sum=1b9fb84dd8983c2fba940ce87b2094f9669c3a9c90a34f1ecc039a1c6b1cae3df6c570ff3cf4113741a1fab59b7e30c53067d50d1815a5dd51c9c2f558815c78
    ;;
  *) echo "gVisor has no build for $(uname -m)" >&2; exit 1 ;;
esac
if [ -x "$to/runsc" ] && "$to/runsc" --version | grep -q "release-$release"; then
  exit 0
fi
new=$(mktemp -d "$to.XXXXXX")
trap 'rm -rf "$new"' EXIT
base=https://storage.googleapis.com/gvisor/releases/release
curl -fsSL --retry 3 -o "$new/gvisor.tar.zstd" "$base/$release/$arch/gvisor.tar.zstd"
echo "$sum  $new/gvisor.tar.zstd" | sha512sum --check --quiet
mkdir "$new/files"
zstd -dc "$new/gvisor.tar.zstd" | tar -x --no-same-owner -C "$new/files"
chmod 755 "$new/files"
rm -rf "$to"
mv "$new/files" "$to"
"$to/runsc" --version | head -1
