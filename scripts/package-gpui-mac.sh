#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
native="$root/crates/daily-desktop-gpui"
profile=release
cargo_flags=(--release)
if [[ "${1:-}" == "--debug" ]]; then
  profile=debug
  cargo_flags=()
fi
if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
  echo "Build the arm64 bundle on Apple Silicon." >&2
  exit 1
fi
version="$(node -p "require(process.argv[1]).version" "$root/package.json")"
output="$root/release/gpui"
staging="$(mktemp -d "${TMPDIR:-/tmp}/daily-gpui-package.XXXXXX")"
trap 'rm -rf "$staging"' EXIT
bundle="$staging/Daily GPUI Preview.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources" "$output"

features=()
if [[ "${DAILY_GPUI_RUNTIME_SHADERS:-1}" == 1 ]]; then
  features=(--features runtime-shaders)
fi

cargo +1.98.1 build --manifest-path "$root/Cargo.toml" --locked "${cargo_flags[@]}" -p daily-app-server --features native-plugins
cargo +1.98.1 build --manifest-path "$native/Cargo.toml" --locked "${cargo_flags[@]}" "${features[@]}"
install -m 755 "$native/target/$profile/daily-desktop-gpui" "$bundle/Contents/MacOS/daily-desktop-gpui"
install -m 755 "$root/target/$profile/daily-app-server" "$bundle/Contents/MacOS/daily-app-server"
install -m 644 "$root/build/icons/icon.icns" "$bundle/Contents/Resources/icon.icns"
cat > "$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Daily GPUI Preview</string>
  <key>CFBundleIdentifier</key><string>com.jinxingjx.daily.gpui-preview</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>daily-desktop-gpui</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$bundle/Contents/Info.plist"
codesign --force --sign - "$bundle/Contents/MacOS/daily-app-server"
codesign --force --sign - "$bundle"
codesign --verify --strict --deep "$bundle"

name="Daily-GPUI-Preview-$version-arm64"
if [[ "$profile" == debug ]]; then name="$name-debug"; fi
ditto -c -k --keepParent "$bundle" "$staging/$name.zip"
ln -s /Applications "$staging/Applications"
mkdir "$staging/dmg"
mv "$bundle" "$staging/Applications" "$staging/dmg/"
hdiutil create -volname "Daily GPUI Preview" -srcfolder "$staging/dmg" -format UDZO "$staging/$name.dmg"
mv -f "$staging/$name.zip" "$staging/$name.dmg" "$output/"
