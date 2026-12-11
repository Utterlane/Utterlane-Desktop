#!/bin/bash
# Build utterlane from the exact archived revision with a receipt outside the checkout.
#
# The 26fd7ca source needs the two Linux build patches in ./patches. They are
# test-only until the product source fixes them; see README.md.
set -euo pipefail
ROOT="${HOME}/qa"
SRC="${HOME}/src/utterlane-26fd7ca"
TARGET="${HOME}/build/utterlane-target"
EVIDENCE="${ROOT}/evidence/build"
ARCHIVE="${ROOT}/utterlane-26fd7ca.tar.gz"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
KEPT_BIN="${HOME}/bin-utterlane-26fd7ca"
mkdir -p "$SRC" "$TARGET" "$EVIDENCE"

export PATH="${HOME}/.cargo/bin:${PATH}"
if ! command -v cargo >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal > "$EVIDENCE/rustup.log" 2>&1
  # shellcheck disable=SC1091
  . "${HOME}/.cargo/env"
fi
rustc --version | tee "$EVIDENCE/toolchain.txt"
cargo --version | tee -a "$EVIDENCE/toolchain.txt"

rm -rf "$SRC"
mkdir -p "$SRC"
tar -xzf "$ARCHIVE" -C "$SRC"
cd "$SRC"

# Apply the two Linux-only fixes required by this revision. The patches use
# a/ and b/ prefixes so patch -p1 is the correct strip level.
for patch_file in "$SCRIPT_DIR"/patches/*.patch; do
  patch -p1 --batch --forward < "$patch_file"
done

echo "revision=archive-without-git (archive 26fd7ca)" | tee "$EVIDENCE/revision.txt"
sha256sum "$ARCHIVE" | tee -a "$EVIDENCE/revision.txt"

export CARGO_TARGET_DIR="$TARGET"
cargo fetch --locked --manifest-path crates/iced-app/Cargo.toml \
  > "$EVIDENCE/cargo-fetch.log" 2>&1
cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml \
  > "$EVIDENCE/cargo-build.log" 2>&1
BIN="$TARGET/debug/utterlane"
test -x "$BIN"
cp "$BIN" "$KEPT_BIN"
sha256sum "$KEPT_BIN" | tee "$EVIDENCE/binary.txt"
file "$KEPT_BIN" | tee -a "$EVIDENCE/binary.txt"
du -sh "$TARGET" | tee "$EVIDENCE/target-size.txt"
echo "build ok: $KEPT_BIN"
