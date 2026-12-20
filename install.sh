#!/bin/zsh
# Build tinydictate, wrap it in ~/Applications/TinyDictate.app and (re)start it at login via launchd.
# Uninstall: ./install.sh --uninstall
set -euo pipefail
HERE=${0:A:h}
APP=~/Applications/TinyDictate.app
LABEL=local.tinydictate
AGENT=~/Library/LaunchAgents/$LABEL.plist

launchctl bootout gui/$UID/$LABEL 2>/dev/null || true
# a copy started from Finder or Spotlight runs outside launchd; the new one would hand over to it and quit
pkill -f "$APP/Contents/MacOS/tinydictate" 2>/dev/null || true
if [[ ${1:-} == --uninstall ]]; then
  rm -rf "$APP" "$AGENT"
  hidutil property --set '{"UserKeyMapping":[]}' >/dev/null   # give the Dictation key back to macOS
  echo "removed $APP and $AGENT; Dictation key restored"
  exit 0
fi

export PATH=/opt/homebrew/opt/rustup/bin:$PATH
command -v cargo >/dev/null || { echo "Rust is missing: brew install rustup && rustup default stable"; exit 1; }

# TinyASR (Telegram, GPL-3.0): code plus only the models we use; the full repository is ~2 GB with 75 languages.
TINYASR=$HERE/vendor/tinyasr
if [[ ! -f $TINYASR/Cargo.toml ]]; then
  git clone --depth 1 --filter=blob:none --sparse https://github.com/dkaraush/tinyasr.git "$TINYASR"
  git -C "$TINYASR" sparse-checkout set --no-cone '/*' '!/models/*' '!/checkpoints/*' '!/train/*' '!/web/*' \
    '/models/en-ru-uk.tzf.gz' '/models/silero_vad.onnx.gz' '/models/tinypar.tpar.gz'
fi
MODELS=~/.local/share/tinyasr-dictate/models
mkdir -p $MODELS
for f in en-ru-uk.tzf silero_vad.onnx; do
  [[ -f $MODELS/$f ]] || gunzip -c "$TINYASR/models/$f.gz" > "$MODELS/$f"
done

(cd "$HERE" && RUSTFLAGS="-C target-cpu=native" cargo build --release -q)

mkdir -p "$APP/Contents/MacOS" ~/Library/LaunchAgents ~/Library/Logs ~/.config/tinydictate
cp "$HERE/target/release/tinydictate" "$APP/Contents/MacOS/tinydictate"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>$LABEL</string>
  <key>CFBundleName</key><string>TinyDictate</string>
  <key>CFBundleExecutable</key><string>tinydictate</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSUIElement</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>TinyDictate records your voice while you hold the Dictation key and recognizes it locally.</string>
</dict></plist>
EOF
# A real certificate keeps the code requirement stable across rebuilds, so macOS keeps the granted permissions.
# Ad-hoc signing ("-") ties them to one exact build: after every rebuild the switches in Settings stop applying.
IDENTITY=${TINYDICTATE_SIGN:-$(security find-identity -v -p codesigning | awk '/Apple Development|Developer ID Application/ {print $2; exit}')}
codesign --force --sign "${IDENTITY:--}" --identifier $LABEL "$APP"
codesign -dr - "$APP" 2>&1 | grep designated

[[ -f ~/.config/tinydictate/words.txt ]] || cat > ~/.config/tinydictate/words.txt <<'EOF'
# One word or phrase per line: names and terms the recognizer should prefer.
EOF

cat > "$AGENT" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$APP/Contents/MacOS/tinydictate</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key><string>$HOME/Library/Logs/tinydictate.log</string>
  <key>StandardOutPath</key><string>$HOME/Library/Logs/tinydictate.log</string>
</dict></plist>
EOF
launchctl bootstrap gui/$UID "$AGENT"
echo "installed: $APP (log: ~/Library/Logs/tinydictate.log)"
