#!/usr/bin/env bash
set -euo pipefail

# One-line zero-clone installer & automated test for Linux and macOS:
#   curl -fsSL https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.sh | bash

REPO_SLUG="inoukt/openport2"
OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"

if [[ "$OS_NAME" == "Linux" && "$ARCH_NAME" == "x86_64" ]]; then
    ASSET="openport2-linux-x86_64.tar.gz"
elif [[ "$OS_NAME" == "Darwin" && "$ARCH_NAME" == "arm64" ]]; then
    ASSET="openport2-macos-aarch64.tar.gz"
else
    echo "Unsupported prebuilt target $OS_NAME/$ARCH_NAME. Clone the repo and run ./scripts/setup-and-test.sh." >&2
    exit 1
fi

echo "==> [openport2] Automated installer for $OS_NAME ($ARCH_NAME)"
URL="$(curl -fsSL "https://api.github.com/repos/$REPO_SLUG/releases/latest" | grep -oE "https://[^\"]*$ASSET" | head -n1)"
if [[ -z "$URL" ]]; then
    echo "Could not find $ASSET in latest GitHub Release." >&2
    exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT
echo "==> Downloading $ASSET..."
curl -fsSL "$URL" -o "$TMP_DIR/$ASSET"
tar -xzf "$TMP_DIR/$ASSET" -C "$TMP_DIR"

INSTALL_DIR="${HOME}/.local/bin"
mkdir -p "$INSTALL_DIR"
cp "$TMP_DIR/openport2" "$INSTALL_DIR/openport2"
chmod +x "$INSTALL_DIR/openport2"

if [[ -d "$TMP_DIR/addons" ]]; then
    mkdir -p "${HOME}/.config/openport2/addons"
    cp "$TMP_DIR/addons/"*.toml "${HOME}/.config/openport2/addons/" 2>/dev/null || true
fi

export PATH="$INSTALL_DIR:$PATH"
echo "==> Installed $INSTALL_DIR/openport2"

echo ""
echo "==> Running OS driver doctor..."
"$INSTALL_DIR/openport2" doctor
if [[ "$OS_NAME" == "Linux" && ! -f /etc/udev/rules.d/70-openport2.rules ]]; then
    echo "Tip: Run 'openport2 setup --apply' once to install non-root Linux udev rules for CC4D & CC4C."
fi

echo ""
echo "==> Running automated self-test (offline + live cable if plugged in)..."
"$INSTALL_DIR/openport2" selftest
echo ""
echo "[openport2] Ready! Ensure $INSTALL_DIR is in your PATH and run: openport2 --help"
