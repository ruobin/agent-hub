#!/usr/bin/env bash
# Builds "Agent Hub" and puts it in Applications, with the daemon inside. Double-click this file in
# Finder, or run it in a terminal. Do it again after changing the code.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

app="${INSTALL_DIR:-/Applications}/Agent Hub.app"
new="target/mac/Agent Hub.app"

echo "Building the daemon and the app. The first time takes several minutes."
(cd .. && cargo build --release --bin hub)
cargo build --release --bin agent-hub

mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources"
cp mac/Info.plist "$new/Contents/Info.plist"
cp mac/icon.icns "$new/Contents/Resources/icon.icns"
cp target/release/agent-hub "$new/Contents/MacOS/agent-hub"
cp ../target/release/hub "$new/Contents/MacOS/hub"
# macOS wants a signature. This one is only good for this Mac.
codesign --force --sign - "$new/Contents/MacOS/hub"
codesign --force --sign - "$new"

# Replaces files one by one, so what is running keeps the old version.
mkdir -p "$app"
rsync -a --delete "$new/" "$app/"
touch "$app" # so that Finder notices a new icon
codesign --verify --strict --deep "$app"
echo "Installed: $app"
echo "If it was open, quit it (⌘Q) and open it again."
echo "If a daemon is running, use Agent Hub > Stop Daemon and then Start, once no agent is working."
