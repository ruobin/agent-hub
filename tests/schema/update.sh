#!/bin/sh
# Refreshes these files from the installed Codex. Then run `cargo test --test schema`.
set -eu
cd "$(dirname "$0")"
new=$(mktemp -d)
codex app-server generate-json-schema --experimental --out "$new"
for file in *.json; do
  cp "$(find "$new" -name "$file" | head -1)" "$file"
done
codex --version
