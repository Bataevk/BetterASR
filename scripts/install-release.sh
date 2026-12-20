#!/bin/bash
# Installs the latest TinyDictate release from GitHub into /Applications and starts it:
#   curl -fsSL https://raw.githubusercontent.com/Bataevk/BetterASR/main/scripts/install-release.sh | bash
# Fetched with curl, the app carries no "downloaded from the internet" mark, so macOS opens it without the
# Gatekeeper prompt that a browser download of an app not notarized by Apple gets.
set -euo pipefail
REPO=Bataevk/BetterASR
DEST=${TINYDICTATE_DEST:-/Applications}

[[ $(uname -m) == arm64 ]] || { echo "TinyDictate needs a Mac with Apple Silicon (M1 or newer)."; exit 1; }

echo "Looking up the latest release of ${REPO}..."
RELEASE=$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")
URL=$(plutil -extract assets.0.browser_download_url raw - <<< "${RELEASE}")
DIGEST=$(plutil -extract assets.0.digest raw - <<< "${RELEASE}" 2>/dev/null || true)   # "sha256:<hex>"

TMP=$(mktemp -d)
trap 'rm -rf "${TMP}"' EXIT
echo "Downloading ${URL}"
curl -fL --progress-bar -o "${TMP}/TinyDictate.dmg" "${URL}"
if [[ ${DIGEST} == sha256:* ]]; then
  [[ $(shasum -a 256 "${TMP}/TinyDictate.dmg" | cut -d' ' -f1) == "${DIGEST#sha256:}" ]] \
    || { echo "Checksum mismatch: the download is damaged, try again."; exit 1; }
  echo "Checksum OK"
fi

ATTACH=$(hdiutil attach -nobrowse -readonly -noverify "${TMP}/TinyDictate.dmg" 2> >(grep -v deprecated >&2))
MNT=$(awk -F'\t' '/\/Volumes\// {m = $NF} END {print m}' <<< "${ATTACH}")
pkill -f "TinyDictate.app/Contents/MacOS/tinydictate" 2>/dev/null && sleep 1 || true
mkdir -p "${DEST}" 2>/dev/null || true
[[ -w ${DEST} ]] || DEST=${HOME}/Applications
mkdir -p "${DEST}"
rm -rf "${DEST}/TinyDictate.app"
cp -R "${MNT}/TinyDictate.app" "${DEST}/"
hdiutil detach -quiet "${MNT}" || true
xattr -dr com.apple.quarantine "${DEST}/TinyDictate.app" 2>/dev/null || true

echo "Installed: ${DEST}/TinyDictate.app"
[[ ${TINYDICTATE_NO_LAUNCH:-} == 1 ]] || open "${DEST}/TinyDictate.app"
echo "In the TinyDictate window, allow Microphone, Input Monitoring and Accessibility."
