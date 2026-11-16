#!/bin/sh
# Build release binaries and install them for the current user.
set -e
cd "$(dirname "$0")"
cargo build --release
install -Dm755 target/release/tiktok-ult "$HOME/.local/bin/tiktok-ult"
install -Dm755 target/release/ttu-bridge "$HOME/.local/lib/tiktok-ult/ttu-bridge"
# Chromium-engine bridge (used when `electron` is installed).
for f in main.js preload.js package.json; do
  install -Dm644 "bridge-electron/$f" "$HOME/.local/lib/tiktok-ult/bridge-electron/$f"
done
install -Dm644 bridge/src/inject.js "$HOME/.local/lib/tiktok-ult/bridge-electron/inject.js"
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
echo "Installed. Run: tiktok-ult"
