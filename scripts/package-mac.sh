#!/bin/bash
# Build a local development app; never overwrite an existing destination.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
APP_HOME=${PANDAEMON_HOME:-"$HOME/Library/Application Support/Pandaemon"}
APP_CLI=${PANDAEMON_CLI:-}
BINARY=
OUTPUT="$ROOT/.pandaemon/Pandaemon.app"

usage() {
    printf '%s\n' 'Usage: package-mac.sh [--home /absolute/path] [--cli /absolute/path] [--binary /absolute/path] [--output /absolute/path/Pandaemon.app]'
}
fail() { printf 'Pandaemon packaging: %s\n' "$1" >&2; exit 1; }
valid_path() {
    case "$1" in /*) ;; *) fail 'All paths must be absolute.';; esac
    if printf '%s' "$1" | LC_ALL=C grep -q '[[:cntrl:]]'; then fail 'Paths must not contain control characters.'; fi
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --home|--cli|--binary|--output)
            [ "$#" -ge 2 ] || fail "Missing value for $1"
            case "$1" in
                --home) APP_HOME=$2;;
                --cli) APP_CLI=$2;;
                --binary) BINARY=$2;;
                --output) OUTPUT=$2;;
            esac
            shift 2;;
        --help) usage; exit 0;;
        *) usage >&2; fail 'Unknown argument.';;
    esac
done
[ -n "$APP_CLI" ] || APP_CLI="$APP_HOME/bin/panda"
valid_path "$APP_HOME"
valid_path "$APP_CLI"
valid_path "$OUTPUT"
case "$OUTPUT" in *.app) ;; *) fail 'Output must end in .app.';; esac
if [ -n "$BINARY" ]; then valid_path "$BINARY"; fi
if [ -e "$OUTPUT" ] || [ -L "$OUTPUT" ]; then fail 'Output already exists; choose another destination.'; fi

TEMP=$(mktemp -d "${TMPDIR:-/tmp}/pandaemon-app.XXXXXX")
trap 'rm -rf "$TEMP"' EXIT
if [ -z "$BINARY" ]; then
    # Keep the build and compiler caches out of the user's normal locations.
    export CLANG_MODULE_CACHE_PATH="$TEMP/modules" SWIFTPM_MODULECACHE_OVERRIDE="$TEMP/modules" XDG_CACHE_HOME="$TEMP/cache"
    mkdir -p "$TEMP/modules" "$TEMP/cache"
    swift build --package-path "$ROOT/mac" --scratch-path "$TEMP/build" --configuration release >&2
    BIN_DIR=$(swift build --package-path "$ROOT/mac" --scratch-path "$TEMP/build" --configuration release --show-bin-path)
    BINARY="$BIN_DIR/PandaemonMac"
fi
[ -f "$BINARY" ] && [ -x "$BINARY" ] || fail 'The supplied executable is unavailable.'
/usr/bin/file -b "$BINARY" | grep -q 'Mach-O.*executable' || fail 'The executable must be a Mach-O program.'
STAGED="$TEMP/Pandaemon.app"
mkdir -p "$STAGED/Contents/MacOS"
cp "$BINARY" "$STAGED/Contents/MacOS/PandaemonMac"
chmod 755 "$STAGED/Contents/MacOS/PandaemonMac"
PLIST="$STAGED/Contents/Info.plist"
/usr/bin/plutil -create xml1 "$PLIST"
/usr/bin/plutil -insert CFBundleIdentifier -string 'local.pandaemon.development' "$PLIST"
/usr/bin/plutil -insert CFBundleName -string 'Pandaemon' "$PLIST"
/usr/bin/plutil -insert CFBundleDisplayName -string 'Pandaemon' "$PLIST"
/usr/bin/plutil -insert CFBundleExecutable -string 'PandaemonMac' "$PLIST"
/usr/bin/plutil -insert CFBundlePackageType -string 'APPL' "$PLIST"
/usr/bin/plutil -insert CFBundleShortVersionString -string '0.1.0' "$PLIST"
/usr/bin/plutil -insert CFBundleVersion -string '1' "$PLIST"
/usr/bin/plutil -insert LSMinimumSystemVersion -string '13.0' "$PLIST"
/usr/bin/plutil -insert NSHighResolutionCapable -bool YES "$PLIST"
/usr/bin/plutil -insert LSEnvironment -dictionary "$PLIST"
/usr/bin/plutil -insert LSEnvironment.PANDAEMON_HOME -string "$APP_HOME" "$PLIST"
/usr/bin/plutil -insert LSEnvironment.PANDAEMON_CLI -string "$APP_CLI" "$PLIST"
/usr/bin/plutil -lint "$PLIST" >/dev/null
/usr/bin/codesign --force --sign - "$STAGED" >&2
/usr/bin/codesign --verify --strict "$STAGED"
mkdir -p "$(dirname "$OUTPUT")"
# mkdir is the exclusive reservation: never replace an existing file, link or app.
mkdir "$OUTPUT" || fail 'Output could not be reserved; no existing destination was replaced.'
if ! cp -pR "$STAGED/Contents" "$OUTPUT/" || ! /usr/bin/codesign --verify --strict "$OUTPUT"; then
    fail 'Could not finish the reserved output; inspect and remove it before retrying.'
fi
printf '%s\n' "$OUTPUT"
