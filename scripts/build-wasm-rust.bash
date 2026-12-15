#!/bin/bash
# Builds the playground of the Rust port (crates/jactionlint-wasm) for wasm32-unknown-unknown and writes its
# wasm-bindgen glue. The page uses it instead of the Go build (scripts/build-wasm.bash) when the site is built with
# VITE_JACTIONLINT_PLAYGROUND=rust (docs/rust-port.md).
# Outputs: docs/public/playground-rust/{jactionlint_wasm.js,jactionlint_wasm_bg.wasm} (gitignored build outputs).
# Needs the wasm-bindgen command of the version that Cargo.lock has (`mise run docs:wasm-rust` installs it).

set -e -o pipefail

if [ ! -d .git ] && [ ! -f .git ]; then
    echo 'This script must be run from root of repository: bash ./scripts/build-wasm-rust.bash' 1>&2
    exit 1
fi

out=./docs/public/playground-rust
target=wasm32-unknown-unknown

if command -v rustup >/dev/null; then
    rustup target add "$target"
fi

echo "Building crates/jactionlint-wasm for ${target}"
cargo build --release --locked --package jactionlint-wasm --target "$target"

# wasm-bindgen refuses a module made by another version of the wasm-bindgen crate, so say which one is needed
want="$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)"
have="$(wasm-bindgen --version | awk '{print $2}')"
if [ "$want" != "$have" ]; then
    echo "wasm-bindgen ${have} is installed, and Cargo.lock has the crate ${want}: they must be the same" 1>&2
    exit 1
fi

wasm="${CARGO_TARGET_DIR:-./target}/${target}/release/jactionlint_wasm.wasm"
echo "Writing ${out} from ${wasm}"
rm -rf "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$wasm"
ls -l "$out"
