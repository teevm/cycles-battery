#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

target_dir="${CARGO_TARGET_DIR:-target}"

rustup show active-toolchain
cargo build --locked -p status_proxy -p battery --target wasm32-unknown-unknown --release

proxy="${target_dir}/wasm32-unknown-unknown/release/status_proxy.wasm"
battery="${target_dir}/wasm32-unknown-unknown/release/battery.wasm"

proxy_hash="$(sha256sum "$proxy")"
battery_hash="$(sha256sum "$battery")"

echo "status_proxy.wasm ${proxy_hash}"
echo "battery.wasm ${battery_hash}"
