#!/bin/bash
# Builds the Linux hub into ./dist. On Windows, build.ps1 runs this inside WSL.
# Needs Rust and g++ (sudo apt install build-essential). With nasm installed, video decodes faster.
set -e
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$HOME/onedesk/nasm/usr/bin:$PATH"
# Windows drives are slow from WSL, so keep the build files on its own disk.
case "$PWD" in /mnt/*) export CARGO_TARGET_DIR="$HOME/.cache/onedesk-build" ;; esac
command -v nasm >/dev/null || echo "note: nasm is missing, video decoding will be slower"
cargo build --release -p hub --bin onedesk
mkdir -p dist
cp "${CARGO_TARGET_DIR:-target}/release/onedesk" dist/onedesk-linux
