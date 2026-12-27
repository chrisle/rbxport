#!/bin/bash
# Builds and checks the universal macOS installer. See docs/development/releases.md.
#
#   macos-pkg.sh build APP PKG   wraps the built rbxport.app in an installer
#   macos-pkg.sh verify PKG      checks its architectures and minimum macOS
#
# APPLE_INSTALLER_SIGNING_IDENTITY names the "Developer ID Installer"
# certificate. Without it the installer is unsigned, for local use only.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "macos-pkg: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist"; }

# Rejects an app missing either architecture, or whose Info.plist promises an
# older macOS than its executable was built for. Apple silicon starts at 11.0.
check_app() {
  local app="$1" minimum binary built
  minimum="$(plist "$app" LSMinimumSystemVersion)"
  binary="$app/Contents/MacOS/$(plist "$app" CFBundleExecutable)"
  lipo "$binary" -verify_arch x86_64 arm64 || fail "$binary is not universal"
  built="$(vtool -arch x86_64 -show-build "$binary" | awk '$1 == "minos" || $1 == "version" { print $2; exit }')"
  [ "$built" = "$minimum" ] || fail "Info.plist says macOS $minimum but the Intel code targets $built"
  built="$(vtool -arch arm64 -show-build "$binary" | awk '$1 == "minos" { print $2; exit }')"
  [ "$built" = "11.0" ] || fail "the Apple silicon code targets macOS $built, not 11.0"
}

build() {
  local app="$1" pkg="$2" minimum version
  [ -d "$app" ] || fail "no app at $app"
  check_app "$app"
  minimum="$(plist "$app" LSMinimumSystemVersion)"
  version="$(plist "$app" CFBundleShortVersionString)"

  mkdir "$work/root"
  ditto "$app" "$work/root/rbxport.app"
  pkgbuild --analyze --root "$work/root" "$work/components.plist" >/dev/null
  # Always install to /Applications, even if a copy exists elsewhere, and let
  # someone go back to an older version by running its installer.
  plutil -replace 0.BundleIsRelocatable -bool NO "$work/components.plist"
  plutil -replace 0.BundleIsVersionChecked -bool NO "$work/components.plist"
  pkgbuild --root "$work/root" --component-plist "$work/components.plist" \
    --identifier com.rbxport.app --version "$version" --install-location /Applications \
    --scripts "$root/packaging/macos/scripts" "$work/rbxport.pkg"

  sed -e "s/@MINIMUM@/$minimum/" -e "s/@VERSION@/$version/" \
    "$root/packaging/macos/distribution.xml" > "$work/distribution.xml"
  local sign=()
  if [ -n "${APPLE_INSTALLER_SIGNING_IDENTITY:-}" ]; then
    sign=(--sign "$APPLE_INSTALLER_SIGNING_IDENTITY" --timestamp)
  else
    echo "macos-pkg: APPLE_INSTALLER_SIGNING_IDENTITY is not set; the installer is unsigned" >&2
  fi
  productbuild --distribution "$work/distribution.xml" --package-path "$work" \
    ${sign[@]+"${sign[@]}"} "$pkg"
}

verify() {
  local pkg="$1" app minimum
  pkgutil --expand-full "$pkg" "$work/expanded"
  app="$work/expanded/rbxport.pkg/Payload/rbxport.app"
  [ -d "$app" ] || fail "$pkg does not contain rbxport.app"
  check_app "$app"
  codesign --verify --strict --deep "$app"
  minimum="$(plist "$app" LSMinimumSystemVersion)"
  grep -qF "<os-version min=\"$minimum\"/>" "$work/expanded/Distribution" \
    || fail "$pkg does not require macOS $minimum"
  echo "$pkg: universal, macOS $minimum or later"
}

case "${1:-}:$#" in
  build:3) build "$2" "$3" ;;
  verify:2) verify "$2" ;;
  *) echo "usage: macos-pkg.sh build APP PKG | verify PKG" >&2; exit 64 ;;
esac
