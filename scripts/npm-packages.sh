#!/bin/bash
# Makes the npm packages for a release, without publishing anything:
#
#   scripts/npm-packages.sh VERSION CLI_DIR OUT_DIR
#
# CLI_DIR holds the built programs, named muxtra-<platform> (linux-x64,
# darwin-arm64, darwin-x64). OUT_DIR gets one .tgz per package:
#   muxtra                the launcher (npm/muxtra), with each platform
#                         package as an optional dependency
#   @muxtra/<platform>    one program each, installed only on its platform
# Publishing is a separate, manual step (.github/workflows/npm-publish.yml).

set -euo pipefail

version="${1:?Usage: scripts/npm-packages.sh VERSION CLI_DIR OUT_DIR}"
cli="${2:?Usage: scripts/npm-packages.sh VERSION CLI_DIR OUT_DIR}"
out="${3:?Usage: scripts/npm-packages.sh VERSION CLI_DIR OUT_DIR}"
here="$(cd "$(dirname "$0")/.." && pwd)"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "\"$version\" is not a version." >&2; exit 1; }
mkdir -p "$out"
out="$(cd "$out" && pwd)"
cli="$(cd "$cli" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

repository='"repository": { "type": "git", "url": "git+https://github.com/svvayyy/Muxtra.git" }'

# platform os cpu
for spec in "linux-x64 linux x64" "darwin-arm64 darwin arm64" "darwin-x64 darwin x64"; do
  read -r platform os cpu <<<"$spec"
  [ -f "$cli/muxtra-$platform" ] || { echo "No program at $cli/muxtra-$platform" >&2; exit 1; }
  dir="$work/$platform"
  mkdir -p "$dir/bin"
  install -m 0755 "$cli/muxtra-$platform" "$dir/bin/muxtra"
  cat >"$dir/package.json" <<EOF
{
  "name": "@muxtra/$platform",
  "version": "$version",
  "description": "The muxtra program for $os $cpu. Install the muxtra package instead.",
  "license": "MIT OR Apache-2.0",
  $repository,
  "homepage": "https://muxtra.dev",
  "os": ["$os"],
  "cpu": ["$cpu"],
  "files": ["bin/muxtra"],
  "preferUnplugged": true
}
EOF
  printf '# @muxtra/%s\n\nThe `muxtra` program for %s %s. Install it with `npm install -g muxtra`, which picks the right one.\n' \
    "$platform" "$os" "$cpu" >"$dir/README.md"
  (cd "$dir" && npm pack --silent --pack-destination "$out" >/dev/null)
done

dir="$work/muxtra"
mkdir -p "$dir/bin"
install -m 0755 "$here/npm/muxtra/bin/muxtra.js" "$dir/bin/muxtra.js"
cp "$here/npm/muxtra/README.md" "$dir/README.md"
cp "$here/LICENSE-MIT" "$here/LICENSE-APACHE" "$dir/"
cat >"$dir/package.json" <<EOF
{
  "name": "muxtra",
  "version": "$version",
  "description": "A Linux base for Intel Macs, built for AI agents.",
  "license": "MIT OR Apache-2.0",
  $repository,
  "homepage": "https://muxtra.dev",
  "keywords": ["mac", "linux", "debian", "intel", "agents"],
  "bin": { "muxtra": "bin/muxtra.js" },
  "files": ["bin/muxtra.js", "LICENSE-MIT", "LICENSE-APACHE"],
  "engines": { "node": ">=18" },
  "optionalDependencies": {
    "@muxtra/darwin-arm64": "$version",
    "@muxtra/darwin-x64": "$version",
    "@muxtra/linux-x64": "$version"
  }
}
EOF
(cd "$dir" && npm pack --silent --pack-destination "$out" >/dev/null)
ls -l "$out"
