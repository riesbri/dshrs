#!/usr/bin/env bash
# Builds the release archive for one target into dist/ (default: the host).
# release.yml runs this; run it locally to inspect exactly what ships.
set -euo pipefail
cd "$(dirname "$0")/.."

target="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
manifest=distribution/compatibility.json
version=$(jq -r .frontend_version "$manifest")
jq -e --arg target "$target" '.supported_platforms | index($target)' "$manifest" >/dev/null ||
  { echo "Unsupported target: $target" >&2; exit 1; }

cargo build --locked --release --all-features --target "$target"
binary="target/$target/release/dshrs"
[[ "$("$binary" --version)" == "dshrs $version" ]] ||
  { echo "$binary does not report version $version from $manifest" >&2; exit 1; }

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -m 755 "$binary" "$stage/dshrs"
install -m 644 "$manifest" LICENSE NOTICE "$stage/"
scripts/third-party-licenses.py "$target" >"$stage/THIRD-PARTY-LICENSES"

mkdir -p dist
archive="dshrs-$version-$target.tar.gz"
# Named files only: nothing else in the checkout can end up in a release.
COPYFILE_DISABLE=1 tar -C "$stage" -czf "dist/$archive" \
  dshrs compatibility.json LICENSE NOTICE THIRD-PARTY-LICENSES
(cd dist && shasum -a 256 "$archive" >"$archive.sha256")
echo "dist/$archive"
