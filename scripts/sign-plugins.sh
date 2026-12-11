#!/usr/bin/env bash
# Builds and signs the official plugins with the Fiscenvo publisher key (docs/PLUGINS.md "Official packages").
# The key never enters the repository: it stays on the signing host (default /root/.keys/fiscenvo/publisher.key).
set -euo pipefail
cd "$(dirname "$0")/.."
KEY="${FISCENVO_PUBLISHER_KEY:-/root/.keys/fiscenvo/publisher.key}"
[ -r "$KEY" ] || { echo "publisher key not readable: $KEY" >&2; exit 1; }
(cd backend && cargo build --release --bin fiscenvo-plugin)
TOOL=backend/target/release/fiscenvo-plugin
OUT=dist/plugins
mkdir -p "$OUT"
for manifest in plugins/*/manifest.json plugins/examples/*/manifest.json; do
  dir=$(dirname "$manifest")
  crate=$(sed -n 's/^name = "\(.*\)"/\1/p' "$dir/Cargo.toml" | head -1)
  version=$(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$manifest" | head -1)
  (cd "$dir" && cargo build --release --target wasm32-unknown-unknown)
  wasm="$dir/target/wasm32-unknown-unknown/release/${crate//-/_}.wasm"
  name=$(basename "$dir")
  "$TOOL" pack "$manifest" "$wasm" "$KEY" > "$OUT/$name-$version.fpk"
  "$TOOL" verify "$OUT/$name-$version.fpk" > /dev/null
done
(cd "$OUT" && sha256sum *.fpk > SHA256SUMS)
echo "signed packages in $OUT"
