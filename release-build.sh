#!/usr/bin/env bash
# Release build (GitHub Releases flow): one signed APK per ABI, each with an
# unstripped copy of the shim archived for symbolizing native crash dumps,
# plus one universal APK carrying all three ABIs.
#
#   ./release-build.sh                # all supported ABIs + universal
#   ./release-build.sh arm64-v8a      # subset (any of: arm64-v8a,
#                                     #   armeabi-v7a, x86_64); no universal
#
# The per-ABI APKs are what the in-app updater consumes: Updater.kt matches
# release assets by the suffixes -<abi>.apk and -<abi>.apk.sha256, so those
# names are load-bearing and must not change. The universal APK exists only
# for the GitHub release page, so a human installing for the first time does
# not have to identify their own ABI (a wrong pick fails with
# INSTALL_FAILED_NO_MATCHING_ABIS). Its "-universal" suffix deliberately
# matches no ABI, so the updater never selects it and installed users keep
# taking the ~25 MB arm64 APK instead of the ~60 MB universal one.
#
# Reproducible (repro/README.md): the APKs are built from the committed
# HEAD in the build container (repro/Dockerfile, Docker or CONTAINER=podman),
# unsigned, and signed here afterwards. The signature is the only thing the
# signing adds (apksigner --alignment-preserved, scheme v2 as before), and
# this script checks that with apksigcopier, so anyone who builds the same
# commit in the same container gets the published APK minus its signature.
# The key never enters the container.
#
# Needs android/keystore.properties (gitignored; see docs/building.md,
# "Release build"), checked before the build starts. Artifacts land in
# dist/v<versionName>/, which must not exist yet (a published release is
# never overwritten) and is only made once every check has passed: per-ABI
# APK + sha256 + unstripped .so, the universal APK + sha256, and
# UNSIGNED-SHA256SUMS (the container's output, for comparing with a rebuild).
set -euo pipefail
cd "$(dirname "$0")"
source ./android-env.sh
export JAVA_HOME=$HOME/.local/jdk-17
# apksigner is a shell wrapper that execs `java` from PATH, not JAVA_HOME.
export PATH="$JAVA_HOME/bin:$PATH"
SDK_DIR=$(sed -n 's/^sdk.dir=//p' android/local.properties)
BUILD_TOOLS=$(ls -d "$SDK_DIR"/build-tools/* | sort -V | tail -1)
CONTAINER=${CONTAINER:-docker}

if [ -n "${SHIM_FEATURES:-}" ]; then
    echo "SHIM_FEATURES is not for releases: a release is built with the default features" >&2
    exit 1
fi
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "uncommitted changes: a release is built from a commit, and this is not one" >&2
    exit 1
fi
COMMIT=$(git rev-parse HEAD)
VERSION=$(git show HEAD:android/app/build.gradle.kts | sed -n 's/.*versionName = "\(.*\)".*/\1/p')
DIST=dist/v$VERSION
if [ -e "$DIST" ]; then
    echo "$DIST exists: move it away first (a published release is never overwritten)" >&2
    exit 1
fi

ALL_ABIS=(arm64-v8a armeabi-v7a x86_64)
ABIS=("$@")
[ ${#ABIS[@]} -gt 0 ] || ABIS=("${ALL_ABIS[@]}")

# keystore.properties as Gradle read it (java.util.Properties): `key=value`
# or `key: value`, the last one counting, a relative storeFile from
# android/app. Escapes are not read, so a value with a backslash is refused.
[ -f android/keystore.properties ] || { echo "no android/keystore.properties: nothing to sign with" >&2; exit 1; }
keyprop() {
    local v
    v=$(sed -n "s/^[[:space:]]*$1[[:space:]]*[=:][[:space:]]*//p" android/keystore.properties | tail -1)
    [ -n "$v" ] || { echo "android/keystore.properties has no $1" >&2; return 1; }
    case $v in *\\*) echo "android/keystore.properties: $1 has a backslash; write it without escapes" >&2; return 1 ;; esac
    printf '%s' "$v"
}
KS=$(keyprop storeFile)
case $KS in /*) ;; *) KS=android/app/$KS ;; esac
KS_ALIAS=$(keyprop keyAlias)
KS_PASS=$(keyprop storePassword)   # not exported: each command that needs it
KEY_PASS=$(keyprop keyPassword)    # is given it in its own environment

# Everything is made in dist/.v<version>.*, beside where it goes, and moved
# there at the end: a failed run leaves no half release in its place.
mkdir -p dist
WORK=$(mktemp -d "dist/.v$VERSION.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
UNSIGNED=$WORK/unsigned STAGE=$WORK/dist
mkdir "$UNSIGNED" "$STAGE"

# sign <unsigned apk> <signed apk> [apksigner option...]: adds the signature
# and nothing else.
sign() {
    FIPS_KS_PASS=$KS_PASS FIPS_KEY_PASS=$KEY_PASS "$BUILD_TOOLS/apksigner" sign \
        --ks "$KS" --ks-key-alias "$KS_ALIAS" \
        --ks-pass env:FIPS_KS_PASS --key-pass env:FIPS_KEY_PASS \
        --v1-signing-enabled false --v2-signing-enabled true \
        --v3-signing-enabled false --v4-signing-enabled false \
        --alignment-preserved "${@:3}" --out "$2" "$1"
}

# The key is tried before the build, not after it: the same signing, of a
# file with nothing in it.
echo probe > "$WORK/probe"
"$JAVA_HOME/bin/jar" --create --file "$WORK/probe.apk" -C "$WORK" probe
if ! sign "$WORK/probe.apk" "$WORK/probe-signed.apk" --min-sdk-version 26 > /dev/null; then
    echo "cannot sign with the key $KS_ALIAS in $KS (android/keystore.properties)" >&2
    exit 1
fi

# The image is named by what it is built from, so a changed Dockerfile is
# a new image and an unchanged one is not built twice.
IMAGE=fips2go-build:$(cat repro/Dockerfile repro/build.sh | sha256sum | cut -c1-16)
echo "=== build container $IMAGE"
"$CONTAINER" build -q -t "$IMAGE" repro > /dev/null

echo "=== building $COMMIT (v$VERSION) in it"
"$CONTAINER" run --rm -v "$PWD:/repo:ro" -v "$PWD/$UNSIGNED:/out" \
    -e COMMIT="$COMMIT" -e ABIS="${ABIS[*]}" "$IMAGE"

cp "$UNSIGNED"/libfips_android-*-unstripped.so "$STAGE/"
cp "$UNSIGNED/SHA256SUMS" "$STAGE/UNSIGNED-SHA256SUMS"

# check <signed apk> <unsigned apk> <abi...>: what is packaged, aligned and signed.
check() {
    local apk=$1 unsigned=$2; shift 2
    echo "--- packaged ABIs (must be: $*):"
    local found
    found=$( { unzip -Z1 "$apk" | grep -oE '^lib/[^/]+/' || true; } | sed 's#^lib/##; s#/$##' | sort -u)
    echo "$found"
    if [ "$found" != "$(printf '%s\n' "$@" | sort -u)" ]; then
        echo "::error:: expected $*, found: $(echo $found)"
        exit 1
    fi
    for abi in "$@"; do
        local want=0x4000 got
        [ "$abi" = armeabi-v7a ] && want=0x1000
        got=$(unzip -p "$apk" "lib/$abi/libfips_android.so" > "$UNSIGNED/check.so" \
            && "$NDK_BIN/llvm-readelf" -l "$UNSIGNED/check.so" | awk '/LOAD/ {print $NF}' | sort -u)
        echo "--- $abi ELF LOAD alignment: $got (must be $want)"
        [ "$got" = "$want" ]
    done
    "$BUILD_TOOLS/zipalign" -c -P 16 4 "$apk"
    echo "--- signature:"
    "$BUILD_TOOLS/apksigner" verify --print-certs "$apk"
    # The signed APK is the container's output plus the signature, byte for
    # byte; the same check a rebuild makes (repro/rebuild.sh).
    "$CONTAINER" run --rm --entrypoint apksigcopier -v "$PWD/$STAGE:/dist:ro" -v "$PWD/$UNSIGNED:/unsigned:ro" \
        "$IMAGE" compare "/dist/$(basename "$apk")" --unsigned "/unsigned/$(basename "$unsigned")"
    echo "--- the signature is all the signing added"
    (cd "$STAGE" && sha256sum "$(basename "$apk")" > "$(basename "$apk").sha256")
}

for abi in "${ABIS[@]}"; do
    echo "=== $abi"
    APK=$STAGE/fips-android-v$VERSION-$abi.apk
    sign "$UNSIGNED/fips-android-v$VERSION-$abi-unsigned.apk" "$APK"
    check "$APK" "$UNSIGNED/fips-android-v$VERSION-$abi-unsigned.apk" "$abi"
done

if [ -f "$UNSIGNED/fips-android-v$VERSION-universal-unsigned.apk" ]; then
    echo "=== universal"
    UAPK=$STAGE/fips-android-v$VERSION-universal.apk
    for abi in "${ALL_ABIS[@]}"; do
        case "$(basename "$UAPK")" in
            *-"$abi".apk) echo "universal APK name collides with the updater's $abi asset!"; exit 1 ;;
        esac
    done
    sign "$UNSIGNED/fips-android-v$VERSION-universal-unsigned.apk" "$UAPK"
    check "$UAPK" "$UNSIGNED/fips-android-v$VERSION-universal-unsigned.apk" "${ALL_ABIS[@]}"
else
    echo
    echo "note: partial ABI set (${ABIS[*]}) — skipping the universal APK."
fi

mv "$STAGE" "$DIST"
echo
echo "Release artifacts (built from $COMMIT):"
ls -la "$DIST"
