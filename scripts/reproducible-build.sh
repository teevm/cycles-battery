#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

rustup show active-toolchain
cargo build --locked -p status_proxy -p battery --target wasm32-unknown-unknown --release

proxy="target/wasm32-unknown-unknown/release/status_proxy.wasm"
battery="target/wasm32-unknown-unknown/release/battery.wasm"

echo "status_proxy.wasm $(sha256sum "$proxy")"
echo "battery.wasm $(sha256sum "$battery")"
