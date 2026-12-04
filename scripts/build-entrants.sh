#!/bin/sh
# Build the optional subprocess entrants with one shared Cargo target dir and
# copy each release binary where its entrant.json expects it.
set -eu
project_dir=$(CDPATH= cd "$(dirname "$0")/.." && pwd)
shared_target="$project_dir/target/entrants"

for manifest in "$project_dir"/entrants/*/*/Cargo.toml; do
    entrant_dir=${manifest%/Cargo.toml}
    name=${entrant_dir##*/}
    cargo build --release --locked --manifest-path "$manifest" --target-dir "$shared_target"
    install -Dm755 "$shared_target/release/$name" "$entrant_dir/target/release/$name"
done
