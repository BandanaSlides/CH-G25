#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"

echo "==> Installing Linux Mint / Ubuntu system dependencies (requires sudo)..."
if command -v apt-get >/dev/null 2>&1; then
    sudo apt-get update
    sudo apt-get install -y \
        build-essential \
        pkg-config \
        libmpv-dev \
        libgtk-4-dev \
        libepoxy-dev \
        libgl1-mesa-dev \
        ffmpeg
else
    echo "Warning: apt-get not found. Please install libmpv, GTK4 (4.14+), libepoxy, OpenGL dev headers, and ffmpeg via your distro package manager."
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: Rust/Cargo not found. Install Rust via https://rustup.rs:"
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    exit 1
fi

echo "==> Building AirDeck release binaries (airdeck + airdeck-tui)..."
cd "${SCRIPT_DIR}"
cargo build --release --workspace

echo "==> Installing binaries to ${BIN_DIR}..."
mkdir -p "${BIN_DIR}" "${APP_DIR}"
install -m 755 target/release/airdeck "${BIN_DIR}/airdeck"
install -m 755 target/release/airdeck-tui "${BIN_DIR}/airdeck-tui"

echo "==> Installing desktop entry to ${APP_DIR}..."
sed "s|^Exec=airdeck|Exec=${BIN_DIR}/airdeck|" \
    packaging/org.airdeck.Player.desktop > "${APP_DIR}/org.airdeck.Player.desktop"
chmod 644 "${APP_DIR}/org.airdeck.Player.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APP_DIR}" || true
fi

echo ""
echo "AirDeck installed successfully!"
echo "  Desktop player: ${BIN_DIR}/airdeck"
echo "  Terminal TUI:   ${BIN_DIR}/airdeck-tui"
echo ""
if [[ ":${PATH}:" != *":${BIN_DIR}:"* ]]; then
    echo "Note: Add ~/.local/bin to your PATH if it isn't already:"
    echo "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.bashrc && source ~/.bashrc"
fi
echo "Launch AirDeck from your Linux Mint app menu or run:"
echo "  airdeck --folder ~/Videos"
