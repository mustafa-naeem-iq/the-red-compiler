#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$HOME/.cargo/bin:$PATH"

OS_NAME="$(uname -s)"
if [ "$OS_NAME" = "Darwin" ]; then
  export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-undefined -C link-arg=-Wl,dynamic_lookup"
  SRC_LIB="target/release/libred_compiler.dylib"
  DST_BUNDLE="ruby/lib/red_cruby.bundle"
else
  SRC_LIB="target/release/libred_compiler.so"
  DST_BUNDLE="ruby/lib/red_cruby.so"
fi

cargo build --release --features cruby-ext
mkdir -p ruby/lib
cp "$SRC_LIB" "$DST_BUNDLE"
echo "built $DST_BUNDLE"
