#!/usr/bin/env bash
# Builds fips2go's unsigned release APKs of one commit. Runs inside the
# container of repro/Dockerfile, which holds every tool at a pinned version;
# the source is cloned to /src and cargo's and Gradle's homes are under
# /opt, so no path of the machine it runs on reaches a binary.
#
# In:  COMMIT  the full commit to build.
#      /repo   a git repository that holds it (mounted read-only), or
#      SOURCE  a URL to clone instead.
#      ABIS    a space-separated subset of arm64-v8a armeabi-v7a x86_64;
#              all three, and then the universal APK too, when unset.
# Out: /out    fips-android-v<version>-<abi|universal>-unsigned.apk, the
#              unstripped .so of each ABI (for symbolication), SHA256SUMS;
#              owned by whoever owns /out itself.
#
# Each APK is packaged from a clean Gradle build, so it depends on its own
# ABIs only, not on what else was built before it here: a release of one
# ABI and a rebuild of all three give the same APK for it.
set -euo pipefail

: "${COMMIT:?COMMIT: the full commit to build}"
# The mounted repository belongs to the caller, not to the container's root.
git config --global --add safe.directory '*'
git clone -q --no-checkout "${SOURCE:-/repo}" /src
cd /src
git -c advice.detachedHead=false checkout -q "$COMMIT"
if [ "$(git rev-parse HEAD)" != "$COMMIT" ]; then
    echo "COMMIT must be a full commit id, not $COMMIT" >&2
    exit 1
fi

VERSION=$(sed -n 's/.*versionName = "\(.*\)".*/\1/p' android/app/build.gradle.kts)
ALL_ABIS=(arm64-v8a armeabi-v7a x86_64)
read -r -a ABIS <<< "${ABIS:-${ALL_ABIS[*]}}"
source ./android-env.sh
mkdir -p /out

for abi in "${ABIS[@]}"; do
    echo "=== $abi"
    # Unstripped first, so the archive keeps a .so to symbolicate with;
    # the APK gets it stripped by the NDK's own llvm-strip.
    CARGO_PROFILE_RELEASE_STRIP=false ./build-native.sh "$abi" > /dev/null
    # cargo resolves what the lockfile does not settle and writes it back;
    # what it resolves today a rebuild may resolve differently.
    if ! git diff --quiet -- shim/Cargo.lock; then
        echo "shim/Cargo.lock does not match shim/Cargo.toml at $COMMIT" >&2
        exit 1
    fi
    SO=android/app/src/main/jniLibs/$abi/libfips_android.so
    cp "$SO" "/out/libfips_android-v$VERSION-$abi-unstripped.so"
    "$NDK_BIN/llvm-strip" "$SO"
    rm -rf android/app/build
    (cd android && gradle --no-daemon -q assembleRelease "-PreleaseAbi=$abi")
    cp android/app/build/outputs/apk/release/app-release-unsigned.apk \
       "/out/fips-android-v$VERSION-$abi-unsigned.apk"
done

if [ "$(printf '%s\n' "${ABIS[@]}" | sort -u)" = "$(printf '%s\n' "${ALL_ABIS[@]}" | sort -u)" ]; then
    echo "=== universal"
    rm -rf android/app/build
    (cd android && gradle --no-daemon -q assembleRelease "-PreleaseAbi=$(IFS=,; echo "${ALL_ABIS[*]}")")
    cp android/app/build/outputs/apk/release/app-release-unsigned.apk \
       "/out/fips-android-v$VERSION-universal-unsigned.apk"
fi

cd /out
sha256sum -- *-unsigned.apk > SHA256SUMS
cat SHA256SUMS
# To the caller: under a rootful engine /out belongs to the caller's uid and
# what root wrote here to root; under a rootless one root is the caller.
chown -R --reference=/out /out
