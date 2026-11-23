#!/bin/sh
# Builds ./target/release/objects, the program entrant.json runs. Needs only serde_json (cached crates suffice).
set -e
cd "$(dirname "$0")"
cargo build --release --offline --quiet --bin objects || cargo build --release --quiet --bin objects
