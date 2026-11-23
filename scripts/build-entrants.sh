#!/bin/sh
# Build the optional subprocess entrants where their entrant.json commands expect them.
set -eu
project_dir=$(CDPATH= cd "$(dirname "$0")/.." && pwd)

for manifest in "$project_dir"/entrants/*/*/Cargo.toml; do
    entrant_dir=${manifest%/Cargo.toml}
    cargo build --release --locked --manifest-path "$manifest" --target-dir "$entrant_dir/target"
done
