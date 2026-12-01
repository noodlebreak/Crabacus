#!/bin/bash
# Installs Crabacus.app into ~/Applications and pins it to the Dock.
#
# Usage: scripts/install-macos.sh [path/to/crabacus binary]
#   Default binary: target/release/crabacus (run `cargo build --release` first).
#
# Changes made:
#   1. Writes ~/Applications/Crabacus.app (replaces an older copy).
#   2. Makes the Dock hold exactly one Crabacus entry. Entries for the old
#      name (dir-stats.app) are removed. The Dock settings are backed up to
#      ~/Library/Preferences/com.apple.dock.plist.bak-crabacus before any change.
#   3. Restarts the Dock process when the Dock changed (it blinks for about a
#      second; open windows are untouched).
set -euo pipefail

cd "$(dirname "$0")/.."
binary="${1:-target/release/crabacus}"
[ -x "$binary" ] || { echo "Binary not found: $binary. Run: cargo build --release" >&2; exit 1; }
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"

app="$HOME/Applications/Crabacus.app"
staging="$(mktemp -d)/Crabacus.app"
mkdir -p "$staging/Contents/MacOS" "$staging/Contents/Resources"
cp assets/icon.icns "$staging/Contents/Resources/icon.icns"
cp "$binary" "$staging/Contents/MacOS/crabacus"
cat > "$staging/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Crabacus</string>
  <key>CFBundleDisplayName</key><string>Crabacus</string>
  <key>CFBundleIdentifier</key><string>io.github.noodlebreak.crabacus</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundleExecutable</key><string>crabacus</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# Ad-hoc signature: lets Gatekeeper run a locally built app without warnings.
codesign --force --sign - "$staging" >/dev/null 2>&1 || true

mkdir -p "$HOME/Applications"
rm -rf "$app"
mv "$staging" "$app"
echo "Installed $app"

# Rewrites the Dock's app list: drops old dir-stats and duplicate Crabacus
# entries, keeps everything else in order, appends one Crabacus entry.
changed="$(/usr/bin/python3 -I - "$app" <<'PY'
import os, plistlib, shutil, subprocess, sys
app = sys.argv[1]
raw = subprocess.run(["defaults", "export", "com.apple.dock", "-"], capture_output=True, check=True).stdout
dock = plistlib.loads(raw)
apps = dock.get("persistent-apps", [])
def url(entry):
    return entry.get("tile-data", {}).get("file-data", {}).get("_CFURLString", "")
ours = [e for e in apps if "Crabacus.app" in url(e)]
stale = [e for e in apps if "dir-stats.app" in url(e)]
if len(ours) == 1 and not stale:
    print("no")
    sys.exit(0)
backup = os.path.expanduser("~/Library/Preferences/com.apple.dock.plist.bak-crabacus")
with open(backup, "wb") as f:
    f.write(raw)
kept = [e for e in apps if e not in ours and e not in stale]
kept.append({"tile-data": {"file-data": {
    "_CFURLString": "file://" + app.replace(" ", "%20") + "/",
    "_CFURLStringType": 15}}, "tile-type": "file-tile"})
dock["persistent-apps"] = kept
subprocess.run(["defaults", "import", "com.apple.dock", "-"], input=plistlib.dumps(dock), check=True)
print("yes")
PY
)" || { echo "Dock not changed (could not read its settings)." >&2; exit 0; }

if [ "$changed" = "yes" ]; then
  echo "Pinned to Dock."
  killall Dock
else
  echo "Dock already has Crabacus."
fi
