#!/usr/bin/env bash
# Build release binaries and install tiktok-ult for the current user.
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found. Install Rust (https://rustup.rs) and try again." >&2
  exit 1
fi

cargo build --release

install -Dm755 target/release/tiktok-ult "$HOME/.local/bin/tiktok-ult"
install -Dm755 target/release/ttu-bridge "$HOME/.local/lib/tiktok-ult/ttu-bridge"

# Chromium-engine bridge (used when `electron` is installed).
for f in main.js preload.js package.json; do
  install -Dm644 "bridge-electron/$f" "$HOME/.local/lib/tiktok-ult/bridge-electron/$f"
done
install -Dm644 bridge/src/inject.js "$HOME/.local/lib/tiktok-ult/bridge-electron/inject.js"

# Real-browser bridge (used when node and a Chromium-family browser exist).
install -Dm644 bridge-cdp/main.js "$HOME/.local/lib/tiktok-ult/bridge-cdp/main.js"
install -Dm644 bridge/src/inject.js "$HOME/.local/lib/tiktok-ult/bridge-cdp/inject.js"

mkdir -p "$HOME/.local/share/applications"
cat > "$HOME/.local/share/applications/io.github.tiktok_ult.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=TikTok (tiktok-ult)
Comment=Native phone-style TikTok client
Exec=$HOME/.local/bin/tiktok-ult
Icon=applications-multimedia
Categories=AudioVideo;Network;
StartupWMClass=io.github.tiktok_ult
DESKTOP

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi

echo "Installed to $HOME/.local/bin/tiktok-ult."
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *) echo "Note: add \$HOME/.local/bin to your PATH to run 'tiktok-ult' directly." ;;
esac
echo "Run: tiktok-ult"
