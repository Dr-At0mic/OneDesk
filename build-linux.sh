#!/bin/bash
# Builds the Linux hub and client into ./dist. On Windows, build.ps1 runs this inside WSL.
# Needs Rust and g++ (sudo apt install build-essential). With nasm installed, video decodes faster.
set -e
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$HOME/onedesk/nasm/usr/bin:$PATH"
# Windows drives are slow from WSL, so keep the build files on its own disk.
case "$PWD" in /mnt/*) export CARGO_TARGET_DIR="$HOME/.cache/onedesk-build" ;; esac
command -v nasm >/dev/null || echo "note: nasm is missing, video decoding will be slower"
unset ONEDESK_TEST_KEY ONEDESK_TEST_URL ONEDESK_TEST_VERSION
cargo build --release -p hub --bin onedesk
# The client has everything inside, so that it runs on any distribution. Its little C code
# (encryption) is fine with the normal compiler, minus checks that only glibc has.
musl=x86_64-unknown-linux-musl
command -v rustup >/dev/null && rustup target add $musl
CC_x86_64_unknown_linux_musl=${CC:-gcc} CFLAGS_x86_64_unknown_linux_musl="-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0" \
    cargo build --release -p client-linux --target $musl
mkdir -p dist
cp "${CARGO_TARGET_DIR:-target}/release/onedesk" dist/onedesk-linux
cp "${CARGO_TARGET_DIR:-target}/$musl/release/onedesk-client-linux" dist/onedesk-client-linux
