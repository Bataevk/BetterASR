#!/bin/bash
# Installs the latest TinyDictate release from GitHub and starts it:
#   curl -fsSL https://raw.githubusercontent.com/Bataevk/BetterASR/main/scripts/install-release.sh | bash
# Fetched with curl, the app carries no "downloaded from the internet" mark, so macOS opens it without the
# Gatekeeper prompt that a browser download of an app not notarized by Apple gets.
#
# One copy only: if this version is installed already, it is just started; otherwise the installed copy is
# replaced where it is, and extra copies in the Applications folders are removed.
# TINYDICTATE_FORCE=1 reinstalls anyway. TINYDICTATE_DEST=<dir> installs there and touches no other copy (tests).
# Keep this file ASCII-only: macOS /bin/bash 3.2 can read a non-ASCII byte after "$NAME" as part of the name.
set -euo pipefail
REPO=Bataevk/BetterASR
APP_NAME=TinyDictate.app
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

[[ $(uname -m) == arm64 ]] || { echo "TinyDictate needs a Mac with Apple Silicon (M1 or newer)."; exit 1; }

# Installed copies: found by bundle id, plus the two Applications folders; builds and mounted images are not installs.
installed_copies() {
  {
    mdfind "kMDItemCFBundleIdentifier == 'local.tinydictate'" 2>/dev/null || true
    for d in /Applications "${HOME}/Applications"; do
      [[ -d ${d}/${APP_NAME} ]] && echo "${d}/${APP_NAME}"
    done
  } | grep -v -e '/target/' -e '^/Volumes/' -e '/\.Trash/' | sort -u || true
}

app_version() {
  plutil -extract CFBundleShortVersionString raw "${1}/Contents/Info.plist" 2>/dev/null || echo none
}

# Removes every installed copy except $1 from the Applications folders; reports copies elsewhere.
remove_other_copies() {
  local keep=$1 copy
  while IFS= read -r copy; do
    [[ -z ${copy} || ${copy} == "${keep}" ]] && continue
    "${LSREGISTER}" -u "${copy}" 2>/dev/null || true
    if [[ ${copy} == "/Applications/${APP_NAME}" || ${copy} == "${HOME}/Applications/${APP_NAME}" ]]; then
      rm -rf "${copy}"
      echo "Removed an extra copy: ${copy}"
    else
      echo "Another copy is left where it is (not in an Applications folder): ${copy}"
    fi
  done <<< "${COPIES}"
}

echo "Looking up the latest release of ${REPO}..."
RELEASE=$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")
VERSION=$(plutil -extract tag_name raw - <<< "${RELEASE}")
VERSION=${VERSION#v}
URL=$(plutil -extract assets.0.browser_download_url raw - <<< "${RELEASE}")
DIGEST=$(plutil -extract assets.0.digest raw - <<< "${RELEASE}" 2>/dev/null || true)   # "sha256:<hex>"

COPIES=""
if [[ -n ${TINYDICTATE_DEST:-} ]]; then
  DEST=${TINYDICTATE_DEST}
else
  COPIES=$(installed_copies)
  # the copy to keep: the first one in an Applications folder, if any
  KEEP=$(grep -e "^/Applications/" -e "^${HOME}/Applications/" <<< "${COPIES}" | head -n 1 || true)
  if [[ -n ${KEEP} && $(app_version "${KEEP}") == "${VERSION}" && ${TINYDICTATE_FORCE:-} != 1 ]]; then
    echo "TinyDictate ${VERSION} is already installed: ${KEEP}"
    remove_other_copies "${KEEP}"
    [[ ${TINYDICTATE_NO_LAUNCH:-} == 1 ]] || open "${KEEP}"
    exit 0
  fi
  DEST=$(dirname "${KEEP:-/Applications/${APP_NAME}}")
  [[ -n ${KEEP} ]] && echo "Updating TinyDictate $(app_version "${KEEP}") to ${VERSION}: ${KEEP}"
fi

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
pkill -f "${APP_NAME}/Contents/MacOS/tinydictate" 2>/dev/null && sleep 1 || true
mkdir -p "${DEST}" 2>/dev/null || true
[[ -w ${DEST} ]] || DEST=${HOME}/Applications
mkdir -p "${DEST}"
rm -rf "${DEST:?}/${APP_NAME}"
cp -R "${MNT}/${APP_NAME}" "${DEST}/"
hdiutil detach -quiet "${MNT}" || true
"${LSREGISTER}" -u "${MNT}/${APP_NAME}" 2>/dev/null || true
xattr -dr com.apple.quarantine "${DEST}/${APP_NAME}" 2>/dev/null || true
[[ -n ${TINYDICTATE_DEST:-} ]] || remove_other_copies "${DEST}/${APP_NAME}"

echo "Installed: ${DEST}/${APP_NAME} (${VERSION})"
[[ ${TINYDICTATE_NO_LAUNCH:-} == 1 ]] || open "${DEST}/${APP_NAME}"
echo "In the TinyDictate window, allow Microphone, Input Monitoring and Accessibility."
