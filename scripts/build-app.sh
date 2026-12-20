#!/bin/zsh
# Builds target/bundle.noindex/TinyDictate.app: the program, the Russian/English/Ukrainian model inside, the icon, the signature.
# Signing: TINYDICTATE_SIGN=<identity>, else the first "Developer ID Application" or "Apple Development" identity,
# else ad hoc ("-"; then macOS asks for the permissions again after every rebuild).
set -euo pipefail
ROOT=${0:A:h:h}
cd "$ROOT"
export PATH=/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH
command -v cargo >/dev/null || { echo "Rust is missing: brew install rustup && rustup default stable"; exit 1; }

# TinyASR (Telegram, GPL-3.0): code plus only the models we use; the full repository is ~2 GB with 75 languages.
TINYASR=vendor/tinyasr
if [[ ! -f $TINYASR/Cargo.toml ]]; then
  git clone --depth 1 --filter=blob:none --sparse https://github.com/dkaraush/tinyasr.git "$TINYASR"
  git -C "$TINYASR" sparse-checkout set --no-cone '/*' '!/models/*' '!/checkpoints/*' '!/train/*' '!/web/*' \
    '/models/en-ru-uk.tzf.gz' '/models/silero_vad.onnx.gz'
fi
mkdir -p target/models
for f in en-ru-uk.tzf silero_vad.onnx; do
  [[ -f target/models/$f ]] || gunzip -c "$TINYASR/models/$f.gz" > "target/models/$f"
done

# apple-m1: runs on every Apple Silicon Mac; TinyASR picks faster instructions (i8mm, dotprod) at run time.
RUSTFLAGS="-C target-cpu=apple-m1" cargo build --release -q

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# ".noindex": Spotlight skips the folder, so the build does not show up as a second installed TinyDictate
APP=target/bundle.noindex/TinyDictate.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/models"
cp target/release/tinydictate "$APP/Contents/MacOS/tinydictate"
cp target/models/en-ru-uk.tzf target/models/silero_vad.onnx "$APP/Contents/Resources/models/"
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp LICENSE "$APP/Contents/Resources/LICENSE"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>local.tinydictate</string>
  <key>CFBundleName</key><string>TinyDictate</string>
  <key>CFBundleDisplayName</key><string>TinyDictate</string>
  <key>CFBundleExecutable</key><string>tinydictate</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSArchitecturePriority</key><array><string>arm64</string></array>
  <key>LSUIElement</key><true/>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-or-later. Speech recognition: TinyASR by Telegram.</string>
  <key>NSMicrophoneUsageDescription</key><string>TinyDictate records your voice while you hold the dictation key and recognizes it on this Mac.</string>
</dict></plist>
EOF

IDENTITIES=$(security find-identity -v -p codesigning || true)   # read whole: an early-exiting pipe trips pipefail
# by SHA-1 fingerprint: several certificates may share one name, which codesign refuses as ambiguous
IDENTITY=${TINYDICTATE_SIGN:-$(awk '/Developer ID Application/ {print $2; exit}' <<< "$IDENTITIES")}
IDENTITY=${IDENTITY:-$(awk '/Apple Development/ {print $2; exit}' <<< "$IDENTITIES")}
codesign --force --sign "${IDENTITY:--}" --identifier local.tinydictate "$APP"
# and keep it out of LaunchServices (Launchpad, "Open With", login items): only the installed copy belongs there
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$APP" 2>/dev/null || true
echo "$APP ($VERSION, signed with: ${IDENTITY:-ad hoc})"
