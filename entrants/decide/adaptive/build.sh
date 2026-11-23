#!/bin/sh
# Builds ./target/release/adaptive, the program entrant.json runs. Needs only serde_json (cached crates suffice).
set -e
cd "$(dirname "$0")"
cargo build --release --offline --quiet || cargo build --release --quiet
