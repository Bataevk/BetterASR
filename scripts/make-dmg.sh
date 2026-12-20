#!/bin/zsh
# Builds dist/TinyDictate-<version>.dmg: the app and a shortcut to Applications to drag it onto.
set -euo pipefail
ROOT=${0:A:h:h}
cd "$ROOT"
scripts/build-app.sh
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
STAGE=target/dmg.noindex
DMG=dist/TinyDictate-$VERSION.dmg
rm -rf "$STAGE" "$DMG"
mkdir -p "$STAGE" dist
cp -R target/bundle.noindex/TinyDictate.app "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "TinyDictate $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$STAGE/TinyDictate.app" 2>/dev/null || true
rm -rf "$STAGE"
IDENTITIES=$(security find-identity -v -p codesigning || true)
IDENTITY=${TINYDICTATE_SIGN:-$(awk '/Developer ID Application/ {print $2; exit}' <<< "$IDENTITIES")}
IDENTITY=${IDENTITY:-$(awk '/Apple Development/ {print $2; exit}' <<< "$IDENTITIES")}
[[ -n $IDENTITY ]] && codesign --force --sign "$IDENTITY" "$DMG"
shasum -a 256 "$DMG"
