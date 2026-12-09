#!/usr/bin/env bash
set -euo pipefail

# Zero-friction automated setup, build/download, install, driver setup, and testing
# for `openport2` on Linux and macOS.
#
# Usage:
#   ./scripts/setup-and-test.sh [--setup-driver] [--hardware] [--ecu generic|subaru|ford] [--from-release] [--no-install]

SETUP_DRIVER=0
HARDWARE=0
FROM_RELEASE=0
ECU=""
INSTALL=1
REPO_SLUG="inoukt/openport2"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --setup-driver) SETUP_DRIVER=1; shift ;;
        --hardware) HARDWARE=1; shift ;;
        --from-release) FROM_RELEASE=1; shift ;;
        --ecu) ECU="${2:-}"; shift 2 ;;
        --no-install) INSTALL=0; shift ;;
        -h|--help)
            echo "Usage: $0 [--setup-driver] [--hardware] [--ecu generic|subaru|ford] [--from-release] [--no-install]"
            exit 0
            ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"
echo "==> Detected $OS_NAME ($ARCH_NAME)"

BIN="$REPO_ROOT/target/release/openport2"

download_release() {
    local pattern=""
    if [[ "$OS_NAME" == "Linux" && "$ARCH_NAME" == "x86_64" ]]; then
        pattern="openport2-linux-x86_64.tar.gz"
    elif [[ "$OS_NAME" == "Darwin" && "$ARCH_NAME" == "arm64" ]]; then
        pattern="openport2-macos-aarch64.tar.gz"
    else
        echo "No prebuilt archive for $OS_NAME/$ARCH_NAME — install Rust (https://rustup.rs) to build locally." >&2
        exit 1
    fi
    echo "Fetching latest prebuilt $pattern from https://github.com/$REPO_SLUG/releases ..."
    local url
    url="$(curl -fsSL "https://api.github.com/repos/$REPO_SLUG/releases/latest" | grep -oE "https://[^\"]*$pattern" | head -n1)"
    if [[ -z "$url" ]]; then
        echo "Could not find $pattern in latest GitHub Release." >&2
        exit 1
    fi
    local tmp
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' RETURN
    curl -fsSL "$url" -o "$tmp/$pattern"
    tar -xzf "$tmp/$pattern" -C "$tmp"
    mkdir -p "$(dirname "$BIN")"
    cp "$tmp/openport2" "$BIN"
    chmod +x "$BIN"
    echo "Downloaded prebuilt binary -> $BIN"
}

if [[ "$FROM_RELEASE" -eq 0 ]] && command -v cargo >/dev/null 2>&1; then
    echo "==> [1/4] Rust toolchain detected — running clippy, workspace tests & release build..."
    rustc --version
    cargo --version
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    cargo build --release -p openport2-cli
else
    echo "==> [1/4] Using prebuilt GitHub Release binary..."
    download_release
fi

if [[ "$INSTALL" -eq 1 ]]; then
    echo ""
    echo "==> [2/4] Installing openport2 to ~/.local/bin/openport2..."
    INSTALL_DIR="${HOME}/.local/bin"
    mkdir -p "$INSTALL_DIR"
    cp "$BIN" "$INSTALL_DIR/openport2"
    chmod +x "$INSTALL_DIR/openport2"
    echo "Installed: $INSTALL_DIR/openport2"
fi

echo ""
echo "==> [3/4] Running OS driver doctor & optional setup..."
"$BIN" doctor
if [[ "$SETUP_DRIVER" -eq 1 ]]; then
    "$BIN" setup --apply
    "$BIN" doctor
fi

echo ""
echo "==> [4/4] Running automated self-test suite..."
if [[ "$HARDWARE" -eq 1 ]]; then
    "$BIN" selftest --offline
    if [[ -n "$ECU" ]]; then
        "$BIN" selftest --hardware --ecu "$ECU"
    else
        "$BIN" selftest --hardware
    fi
else
    # Auto mode: runs full offline suite + automatically runs live hardware check if cable is plugged in!
    if [[ -n "$ECU" ]]; then
        "$BIN" selftest --ecu "$ECU"
    else
        "$BIN" selftest
    fi
fi

echo ""
echo "All automated $OS_NAME setup and test checks PASSED!"
