#!/usr/bin/env bash
# Bootstrap the pinned Rust + Verus + Z3 development toolchain for teamloom.
# Matches Cargo.toml [workspace.metadata.verus] and rust-toolchain.toml.

set -euo pipefail

RUST_CHANNEL="1.100.0"
VERUS_VERSION="0.2026.11.22.1ce6a59"
INSTALL_ROOT="${TEAMLOOM_VERUS_HOME:-$HOME/.local/share/verus/releases/$VERUS_VERSION}"
BIN_DIR="${TEAMLOOM_BIN_DIR:-$HOME/.local/bin}"

echo "==> Ensuring Rust toolchain $RUST_CHANNEL with Verus compiler components..."
rustup toolchain install "$RUST_CHANNEL" \
  --profile minimal \
  --component rustfmt,clippy,rust-src,rustc-dev,llvm-tools-preview

mkdir -p "$BIN_DIR"
export PATH="$BIN_DIR:$HOME/.cargo/bin:$PATH"

if command -v verus >/dev/null 2>&1 && verus --version 2>/dev/null | grep -q "$VERUS_VERSION"; then
  echo "==> Verus $VERUS_VERSION already installed: $(command -v verus)"
else
  OS_NAME="$(uname -s)"
  ARCH_NAME="$(uname -m)"
  case "${OS_NAME}:${ARCH_NAME}" in
    Darwin:arm64|Darwin:aarch64) ASSET_SUFFIX="arm64-macos" ;;
    Darwin:x86_64)               ASSET_SUFFIX="x86-macos" ;;
    Linux:x86_64)                ASSET_SUFFIX="x86-linux" ;;
    *)
      echo "Unsupported prebuilt Verus platform: ${OS_NAME}/${ARCH_NAME}" >&2
      exit 1
      ;;
  esac

  ZIP_NAME="verus-${VERUS_VERSION}-${ASSET_SUFFIX}.zip"
  DOWNLOAD_URL="https://github.com/verus-lang/verus/releases/download/release%2F${VERUS_VERSION}/${ZIP_NAME}"
  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_DIR"' EXIT

  echo "==> Downloading $DOWNLOAD_URL..."
  curl -fsSL "$DOWNLOAD_URL" -o "$TMP_DIR/$ZIP_NAME"
  unzip -q "$TMP_DIR/$ZIP_NAME" -d "$TMP_DIR/extracted"

  mkdir -p "$(dirname "$INSTALL_ROOT")"
  rm -rf "$INSTALL_ROOT"
  mv "$TMP_DIR/extracted/verus-${ASSET_SUFFIX}" "$INSTALL_ROOT"

  if [ "$OS_NAME" = "Darwin" ] && [ -x "$INSTALL_ROOT/macos_allow_gatekeeper.sh" ]; then
    (cd "$INSTALL_ROOT" && ./macos_allow_gatekeeper.sh || true)
  fi

  ln -sf "$INSTALL_ROOT/verus" "$BIN_DIR/verus"
  ln -sf "$INSTALL_ROOT/cargo-verus" "$BIN_DIR/cargo-verus"
  echo "==> Installed Verus $VERUS_VERSION to $INSTALL_ROOT"
fi

verus --version
cargo verus toolchain list | head -n 4
