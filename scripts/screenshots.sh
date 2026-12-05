#!/usr/bin/env bash
set -euo pipefail

out_dir="${1:-screenshots}"
cargo run --release -p aecr-app --bin aecr-screenshots -- "$out_dir"
