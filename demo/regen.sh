#!/usr/bin/env bash
# Records the README demo from the current source. Linux only; the packages it needs are in
# .github/workflows/demo-gif.yml.
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
output=$(realpath -m -- "${1:-demo/demo.gif}")
target_dir=$(realpath -m -- "${CARGO_TARGET_DIR:-target}")
cargo build --release --locked --target-dir "$target_dir"

# gpui refuses to draw in software unless it is told to.
export ZED_ALLOW_EMULATED_GPU=1
xvfb-run --auto-servernum --server-args='-screen 0 1100x640x24 -nolisten tcp' \
  python3 demo/record.py "$target_dir/release/futae" "$output"
