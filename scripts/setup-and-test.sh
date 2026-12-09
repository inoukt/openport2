#!/usr/bin/env bash
set -euo pipefail

# One-command automated setup, build, install, and test for `openport2` on Linux & macOS.
# Usage:
#   ./scripts/setup-and-test.sh [--setup-driver] [--hardware] [--ecu generic|subaru|ford] [--no-install]

SETUP_DRIVER=0
HARDWARE=0
ECU=""
INSTALL=1

while [[ $# -gt 0 ]]; do
    case "$1" in
        --setup-driver) SETUP_DRIVER=1; shift ;;
        --hardware) HARDWARE=1; shift ;;
        --ecu) ECU="${2:-}"; shift 2 ;;
        --no-install) INSTALL=0; shift ;;
        -h|--help)
            echo "Usage: $0 [--setup-driver] [--hardware] [--ecu generic|subaru|ford] [--no-install]"
            exit 0
            ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "==> [1/5] Checking Rust toolchain..."
if ! command -v cargo >/dev/null 2>&1; then
    echo "Rust (cargo) is not installed. Install via: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
    exit 1
fi
rustc --version
cargo --version

echo ""
echo "==> [2/5] Running clippy and full workspace test suite..."
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

echo ""
echo "==> [3/5] Building release binary..."
cargo build --release -p openport2-cli
BIN="$REPO_ROOT/target/release/openport2"

if [[ "$INSTALL" -eq 1 ]]; then
    INSTALL_DIR="${HOME}/.local/bin"
    mkdir -p "$INSTALL_DIR"
    cp "$BIN" "$INSTALL_DIR/openport2"
    chmod +x "$INSTALL_DIR/openport2"
    echo "Installed: $INSTALL_DIR/openport2"
fi

echo ""
echo "==> [4/5] Running OS driver doctor & optional setup..."
"$BIN" doctor
if [[ "$SETUP_DRIVER" -eq 1 ]]; then
    "$BIN" setup --apply
fi

echo ""
echo "==> [5/5] Running automated end-to-end self-test..."
"$BIN" selftest --offline
if [[ "$HARDWARE" -eq 1 ]]; then
    if [[ -n "$ECU" ]]; then
        "$BIN" selftest --hardware --ecu "$ECU"
    else
        "$BIN" selftest --hardware
    fi
fi

echo ""
echo "All automated setup and test checks PASSED!"
