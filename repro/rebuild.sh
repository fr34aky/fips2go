#!/usr/bin/env bash
# Rebuilds a published fips2go release and checks the published APKs
# against it (repro/README.md): builds the commit the release's tag names,
# in the build container that commit defines, and asks of each published
# APK whether it is exactly that build plus a signature.
#
#   repro/rebuild.sh 0.18.0             # APKs from the GitHub release
#   repro/rebuild.sh 0.18.0 <dir>       # APKs already downloaded, e.g. from
#                                       # Zapstore or a mirror on the mesh
#
# Needs git, curl and Docker (or CONTAINER=podman); takes the source from
# REPO_URL (GitHub by default; the Nostr git servers serve the same
# repository over https). Prints each APK's SHA-256 and the verdict; exits
# 0 only if every APK checked is the build plus a signature. Who signed it
# is the next question, and the one Android answers: apksigner verify
# --print-certs, against the certificate in the README.
set -euo pipefail

VERSION=${1:?usage: rebuild.sh <version> [dir with the published APKs]}
FROM=${2:-}
REPO_URL=${REPO_URL:-https://github.com/fr34aky/fips2go.git}
CONTAINER=${CONTAINER:-docker}
KINDS=(arm64-v8a armeabi-v7a x86_64 universal)

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
git clone -q --no-checkout "$REPO_URL" "$WORK/src"
COMMIT=$(git -C "$WORK/src" rev-parse "v$VERSION^{commit}")
echo "v$VERSION is $COMMIT"

# The container of that commit, not of today's main: a release is rebuilt
# with the tools it was built with.
if ! git -C "$WORK/src" cat-file -e "$COMMIT:repro/Dockerfile" 2> /dev/null; then
    echo "v$VERSION was built before releases were reproducible (its commit has no repro/)" >&2
    exit 1
fi
git -C "$WORK/src" archive "$COMMIT" repro | tar -x -C "$WORK"
IMAGE=fips2go-build:$(cat "$WORK/repro/Dockerfile" "$WORK/repro/build.sh" | sha256sum | cut -c1-16)
echo "=== build container $IMAGE"
"$CONTAINER" build -q -t "$IMAGE" "$WORK/repro" > /dev/null
mkdir "$WORK/out"
"$CONTAINER" run --rm -v "$WORK/src:/repo:ro" -v "$WORK/out:/out" -e COMMIT="$COMMIT" "$IMAGE"

mkdir "$WORK/published"
for kind in "${KINDS[@]}"; do
    name=fips-android-v$VERSION-$kind.apk
    if [ -n "$FROM" ]; then
        [ -f "$FROM/$name" ] && cp "$FROM/$name" "$WORK/published/"
    else
        # Not published (404) is reported below; any other failure stops
        # here, so that an APK that could not be fetched is not taken for
        # one the release does not have.
        code=$(curl -sSL -o "$WORK/published/$name" -w '%{http_code}' \
            "https://github.com/fr34aky/fips2go/releases/download/v$VERSION/$name") || code=failed
        case $code in
            200) ;;
            404) rm -f "$WORK/published/$name" ;;
            *) echo "$name: download failed ($code)" >&2; exit 1 ;;
        esac
    fi
done

failed=0 checked=0
echo
for kind in "${KINDS[@]}"; do
    name=fips-android-v$VERSION-$kind.apk
    [ -f "$WORK/published/$name" ] || { echo "$name: not found, not checked"; continue; }
    checked=$((checked + 1))
    hash=$(sha256sum "$WORK/published/$name" | cut -c1-64)
    if "$CONTAINER" run --rm --entrypoint apksigcopier \
        -v "$WORK/published:/published:ro" -v "$WORK/out:/out:ro" "$IMAGE" \
        compare "/published/$name" --unsigned "/out/fips-android-v$VERSION-$kind-unsigned.apk" 2> "$WORK/why"; then
        echo "$name  $hash  REPRODUCED: the build of $COMMIT plus a signature"
    else
        echo "$name  $hash  DIFFERS from the build of $COMMIT: $(tr '\n' ' ' < "$WORK/why")"
        failed=1
    fi
done
[ "$checked" -gt 0 ] || { echo "no published APK found to check" >&2; exit 1; }
exit "$failed"
