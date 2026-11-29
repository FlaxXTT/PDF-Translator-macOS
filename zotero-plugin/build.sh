#!/usr/bin/env bash
set -euo pipefail

project=$(cd "$(dirname "$0")/.." && pwd -P)
out="$project/dist/pdf-translator-zotero.xpi"
mkdir -p "$(dirname "$out")"
cargo run --manifest-path "$project/Cargo.toml" --locked -- --export-zotero-plugin "$out"
printf '%s\n' "$out"
