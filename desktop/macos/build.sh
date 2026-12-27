#!/bin/bash
# Build inside an isolated staging directory. Run from any working directory.
set -euo pipefail
cd "$(dirname "$0")"
root="$(cd ../.. && pwd)"
export MACOSX_DEPLOYMENT_TARGET=14.0
if [[ "$(uname -m)" != arm64 ]]; then
  echo "Build on Apple Silicon using a native arm64 terminal." >&2
  exit 1
fi
identity=${NOISE_MAC_IDENTITY:--}
profile=${NOISE_NOTARY_PROFILE:-}
if [[ "$identity" == - && -n "$profile" ]]; then
  echo "Notarization requires a Developer ID signing identity." >&2
  exit 1
fi
swift test
swift build -c release --arch arm64
bin="$(swift build -c release --arch arm64 --show-bin-path)"
(
  cd "$root"
  # Stripped proc macros can fail to load with this deployment target.
  CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP=none \
  cargo build --locked --release --features opus-audio --bin noise-mac-publish --target aarch64-apple-darwin
)
mkdir -p dist
stage="$(mktemp -d "$PWD/dist/build.XXXXXXXX")"
app="$stage/Noise.app"
mkdir -p "$app/Contents/"{MacOS,Helpers,Resources}
install -m 755 "$bin/Noise" "$app/Contents/MacOS/Noise"
helper="${CARGO_TARGET_DIR:-$root/target}"
[[ "$helper" = /* ]] || helper="$root/$helper"
install -m 755 "$helper/aarch64-apple-darwin/release/noise-mac-publish" "$app/Contents/Helpers/"
install -m 644 Info.plist "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
install -m 644 "$root/LICENSE" "$app/Contents/Resources/LICENSE"
install -m 644 "$root/assets/wordmark.svg" "$app/Contents/Resources/"
install -m 644 "$root/assets/fonts/figtree/Figtree-Variable.woff2" "$app/Contents/Resources/"
install -m 644 "$root/assets/fonts/figtree/OFL.txt" "$app/Contents/Resources/Figtree-OFL.txt"
if [[ -n "$profile" ]]; then
  # Include the locked publisher's dependency notices before signing.
  python3 "$root/scripts/release-notices.py" --target aarch64-apple-darwin \
    --features opus-audio --output-dir "$stage/notices"
  install -m 644 "$stage/notices/THIRD-PARTY-NOTICES.txt" "$app/Contents/Resources/"
fi
icons="$stage/Noise.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    suffix=""
    if [[ "$scale" = 2 ]]; then suffix="@2x"; fi
    sips -Z $((size * scale)) "$root/assets/pwa/icon-512.png" --out "$icons/icon_${size}x${size}${suffix}.png" >/dev/null
  done
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/Noise.icns"
args=(--force --sign "$identity" --options runtime)
if [[ "$identity" != - ]]; then args+=(--timestamp); fi
for file in "$app/Contents/Helpers/noise-mac-publish" "$app/Contents/MacOS/Noise"; do
  # Older Xcode treats everything after -verify_arch as an architecture.
  lipo "$file" -verify_arch arm64
  if otool -L "$file" | tail -n +2 | grep -Ev '^[[:space:]]+(/System/|/usr/lib/|@rpath/libswift)' ; then
    echo "Unexpected external library in $file" >&2
    exit 1
  fi
done
codesign "${args[@]}" "$app/Contents/Helpers/noise-mac-publish"
codesign "${args[@]}" --entitlements Noise.entitlements "$app"
codesign --verify --deep --strict --verbose=2 "$app"
if [[ -n "$profile" ]]; then
  ditto -c -k --keepParent "$app" "$stage/submission.zip"
  xcrun notarytool submit "$stage/submission.zip" --keychain-profile "$profile" --wait
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
  spctl --assess --type execute --verbose=2 "$app"
  archive=Noise-macOS-arm64.zip
else
  archive=Noise-macOS-arm64-local.zip
fi
ditto -c -k --keepParent "$app" "$stage/$archive"
shasum -a 256 "$stage/$archive"
echo "Built $app"
