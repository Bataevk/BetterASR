#!/bin/zsh
# Builds dist/TinyDictate-<version>.dmg: the app and a shortcut to Applications to drag it onto.
set -euo pipefail
ROOT=${0:A:h:h}
cd "$ROOT"
scripts/build-app.sh
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
STAGE=target/dmg
DMG=dist/TinyDictate-$VERSION.dmg
rm -rf "$STAGE" "$DMG"
mkdir -p "$STAGE" dist
cp -R target/TinyDictate.app "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "TinyDictate $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG"
rm -rf "$STAGE"
IDENTITIES=$(security find-identity -v -p codesigning || true)
IDENTITY=${TINYDICTATE_SIGN:-$(awk '/Developer ID Application/ {print $2; exit}' <<< "$IDENTITIES")}
IDENTITY=${IDENTITY:-$(awk '/Apple Development/ {print $2; exit}' <<< "$IDENTITIES")}
[[ -n $IDENTITY ]] && codesign --force --sign "$IDENTITY" "$DMG"
shasum -a 256 "$DMG"
