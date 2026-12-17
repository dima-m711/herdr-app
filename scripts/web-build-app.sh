#!/bin/bash
# Builds "Herdr Web.app" for daily use beside the
# official Herdr.app. The web-build feature disables telemetry, feedback and updates,
# regardless of release or endpoint environment variables. Its own name and
# bundle id (dev.herdr.app.web) keep the official updater and the herdr-app CLI link off it.
# It uses the same app home (~/.config/herdr-app) and the installed herdr-core.
#
#   scripts/web-build-app.sh           build, then install to ~/Applications/Herdr Web.app
#                                      unless Herdr Web is running (exit 3)
#   scripts/web-build-app.sh --verify  only check the installed bundle
#   scripts/web-build-app.sh --build-only  stage and verify without installing
set -euo pipefail
src=$(cd "$(dirname "$0")/.." && pwd)
app=${HERDR_WEB_APP:-$HOME/Applications/Herdr Web.app}
id=dev.herdr.app.web
stage_dir=$src/target/web-app
lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

running() { pgrep -f "^$app/Contents/MacOS/Herdr Web\$" >/dev/null; }

verify() {
  local plist="$app/Contents/Info.plist"
  [[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist") == "$id" ]] || { echo "verify: $app is not $id" >&2; return 1; }
  codesign --verify --strict "$app"
  "$app/Contents/MacOS/Herdr Web" --version
  echo "verify: $app is $id, commit $(/usr/libexec/PlistBuddy -c 'Print :HerdrWebCommit' "$plist")"
}

build_only=false
case ${1:-} in
  --verify) verify; exit ;;
  --build-only) build_only=true ;;
  '') ;;
  *) echo "Usage: $0 [--verify|--build-only]" >&2; exit 2 ;;
esac
[[ $# -le 1 ]] || { echo "Usage: $0 [--verify|--build-only]" >&2; exit 2; }

cd "$src"
[[ -z $(git status --porcelain --untracked-files=no) ]] || { echo "web-build-app: $src has uncommitted changes" >&2; exit 1; }
commit=$(git rev-parse --short HEAD)
version=$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)
toolchains=$src/../.toolchains
env -u HERDR_APP_RELEASE -u HERDR_RELEASES_URL ZIG="$toolchains/zig-aarch64-macos-0.16.0/zig" \
  PATH="$toolchains/zig-aarch64-macos-0.16.0:$PATH" cargo +1.95.0 build --release --locked --features web-build -j "${CARGO_BUILD_JOBS:-2}"

stage="$stage_dir/Herdr Web.app"
rm -rf "$stage"
mkdir -p "$stage/Contents/MacOS" "$stage/Contents/Resources"
cp target/release/herdr-app "$stage/Contents/MacOS/Herdr Web"
cp assets/icons/Herdr.icns "$stage/Contents/Resources/Herdr.icns"
cp LICENSE NOTICE THIRD-PARTY-NOTICES "$stage/Contents/Resources/"
cp scripts/web-Info.plist "$stage/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" -c "Set :CFBundleVersion $version.$commit" \
  -c "Add :HerdrWebCommit string $commit" "$stage/Contents/Info.plist"
codesign --force --sign - "$stage"

if $build_only; then
  app="$stage"
  verify
  echo "web-build-app: built $stage ($version, $commit); not installed"
  exit
fi

if running; then
  echo "web-build-app: built $stage ($commit). Quit Herdr Web first, then run scripts/web-build-app.sh again to install it." >&2
  exit 3
fi
mkdir -p "$(dirname "$app")"
rm -rf "$stage_dir/previous.app"
if [[ -e $app ]]; then mv "$app" "$stage_dir/previous.app"; fi
mv "$stage" "$app"
"$lsregister" -f "$app"
verify
echo "web-build-app: installed $app ($version, $commit); the previous bundle is $stage_dir/previous.app"
