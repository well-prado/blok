#!/bin/sh
# Makes a project with an older blokctl release and stores it as a fixture that every CI run
# opens with the current blokctl (crates/blok-cli/tests/old_projects_e2e.rs, BLOK-19).
#
#   scripts/old-project-fixture.sh <tag> <blueprint|init> ["<blokctl args>" ...]
#
#   scripts/old-project-fixture.sh v3.0.0-beta.9 api
#   scripts/old-project-fixture.sh v3.0.0-beta.1 init \
#     "new node demo/shout@1 --runtime runtime.python3" \
#     "new workflow shout --method POST --path /shout --node demo/shout@1" \
#     "add block @blok/auth --db sql"
#
# It installs that release's blokctl with install.sh (SHA-256 checked), runs
# `blokctl new <app> --blueprint <blueprint>` (or `blokctl init <app>`), then each extra
# command inside the app, and copies the files git would track into
# crates/blok-cli/tests/fixtures/old-projects/<tag>/project. fixture.json records how it was
# made; add the routes the test calls to its "probes" before committing.
set -eu

[ $# -ge 2 ] || {
  sed -n '5,10p' "$0" >&2
  exit 2
}
tag=$1
how=$2
shift 2
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/crates/blok-cli/tests/fixtures/old-projects/$tag"
[ ! -e "$out" ] || {
  echo "$out exists: a fixture is never regenerated, add one for the new release" >&2
  exit 1
}
app=$(echo "app-$tag" | tr -c 'a-z0-9\n' '-')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

BLOK_VERSION=$tag BLOK_INSTALL_DIR="$work/bin" sh "$root/install.sh" >&2
blokctl="$work/bin/blokctl"
cd "$work"
if [ "$how" = init ]; then
  "$blokctl" init "$app" --runtimes runtime.nodejs,runtime.python3
  made="blokctl init $app --runtimes runtime.nodejs,runtime.python3"
else
  "$blokctl" new "$app" --blueprint "$how"
  made="blokctl new $app --blueprint $how"
fi
cd "$app"
commands="\"$made\""
for cmd in "$@"; do
  # shellcheck disable=SC2086 # each argument is one blokctl command line
  "$blokctl" $cmd
  commands="$commands, \"blokctl $cmd\""
done

git init -q .
git add -A
mkdir -p "$out/project"
git ls-files -z | xargs -0 -I{} sh -c 'mkdir -p "$1/$(dirname "$2")" && cp "$2" "$1/$2"' _ "$out/project" {}
cat >"$out/fixture.json" <<EOF
{
  "blokctl": "$("$blokctl" --version)",
  "made": [$commands],
  "probes": []
}
EOF
echo "Wrote $out: add its routes to \"probes\" in fixture.json, then run"
echo "  cargo test -p blok-cli --test old_projects_e2e"
