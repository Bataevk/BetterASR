#!/bin/zsh
# Developer install: builds the app (scripts/build-app.sh), puts it in /Applications and starts it.
# The app turns on start at login itself on its first run (checkbox in its window).
#   ./install.sh               build and install
#   ./install.sh --uninstall   quit, stop starting at login, remove the app, give the Dictation key back to macOS
set -euo pipefail
ROOT=${0:A:h}
APP=/Applications/TinyDictate.app
OLD_APP=~/Applications/TinyDictate.app            # where versions before 0.1.0 lived
OLD_AGENT=~/Library/LaunchAgents/local.tinydictate.plist

stop() {
  launchctl bootout gui/$UID/local.tinydictate 2>/dev/null || true
  pkill -f "TinyDictate.app/Contents/MacOS/tinydictate" 2>/dev/null || true
  sleep 0.5
}

if [[ ${1:-} == --uninstall ]]; then
  stop
  for a in "$APP" "$OLD_APP"; do
    [[ -x $a/Contents/MacOS/tinydictate ]] && "$a/Contents/MacOS/tinydictate" --unregister || true
  done
  rm -rf "$APP" "$OLD_APP" "$OLD_AGENT" ~/Library/Application\ Support/TinyDictate
  hidutil property --set '{"UserKeyMapping":[]}' >/dev/null
  echo "removed TinyDictate; the Dictation key is back with macOS"
  echo "kept: ~/.config/tinydictate (dictionary) and ~/Library/Logs/tinydictate.log"
  exit 0
fi

"$ROOT/scripts/build-app.sh"
stop
rm -rf "$OLD_APP" "$OLD_AGENT"
rm -rf "$APP"
cp -R "$ROOT/target/TinyDictate.app" "$APP"
open "$APP"
echo "installed: $APP (log: ~/Library/Logs/tinydictate.log)"
