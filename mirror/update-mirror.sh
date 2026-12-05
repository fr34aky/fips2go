#!/usr/bin/env bash
# Keep a mirror of fips2go's releases for phones without internet: the APKs
# the publisher announced on Nostr, each saved under its SHA-256 in DIR, for
# a web server on this node's fips address to serve (README.md, here).
#
#   update-mirror.sh [--keep N] [--relay URL]... [--copy-to URL]... DIR
#
#   --keep N       the newest N releases are kept (default 2); older files
#                  in DIR named by a hash are removed
#   --relay URL    where the release events are read (default: the relays
#                  the app asks, update::RELAYS); may be given again
#   --copy-to URL  send the same signed events there too, e.g. a relay on
#                  the mesh (ws://<npub>.fips), so that phones there find
#                  the release without internet; may be given again
#
# Nothing here has to be trusted by a phone, and nothing is signed here: the
# events are the publisher's (checked with `nak verify`, and only by the
# publisher's key), and a file is kept only if it has the hash they name.
# Needs nak, jq, curl and sha256sum. Run it from a timer (README.md).
set -euo pipefail

# update::PUBLISHER and update::APP_ID; the release's own asset kinds.
PUBLISHER=20561146bd43a111168d0190c25dd3bdb9feb28ce646490443fc541a7b3c72f2
APP=org.fips.android
APK_MIME=application/vnd.android.package-archive
# No APK of the app is near this (update::MAX_APK_BYTES).
MAX_BYTES=$((200 * 1024 * 1024))

keep=2
relays=()
copy_to=()
dir=
while [ $# -gt 0 ]; do
    case "$1" in
        --keep) keep=$2; shift 2 ;;
        --relay) relays+=("$2"); shift 2 ;;
        --copy-to) copy_to+=("$2"); shift 2 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        -*) echo "unknown option: $1" >&2; exit 2 ;;
        *) dir=$1; shift ;;
    esac
done
[ -n "$dir" ] || { sed -n '2,20p' "$0" >&2; exit 2; }
[[ "$keep" =~ ^[1-9][0-9]*$ ]] || { echo "--keep wants a number from 1" >&2; exit 2; }
[ ${#relays[@]} -gt 0 ] || relays=(wss://relay.zapstore.dev wss://nos.lol wss://relay.primal.net)
for tool in nak jq curl sha256sum; do
    command -v "$tool" >/dev/null || { echo "$tool is needed" >&2; exit 2; }
done
mkdir -p "$dir"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Each event once, only the publisher's, only if its id and signature hold.
verified() {
    jq -c --arg pub "$PUBLISHER" 'select(.pubkey == $pub)' |
        while IFS= read -r event; do
            [ -n "$event" ] || continue
            if printf '%s\n' "$event" | nak verify >/dev/null 2>&1; then
                printf '%s\n' "$event"
            fi
        done | jq -sc 'unique_by(.id) | .[]'
}

# Releases of the app, on its main channel (update.rs, release_of). A relay
# that cannot be reached is not an error; none answering is, below.
{ nak req -k 30063 -a "$PUBLISHER" -t i="$APP" -l 20 "${relays[@]}" </dev/null 2>/dev/null || true; } |
    verified |
    jq -c --arg app "$APP" '
        def tag($n): [.tags[] | select(.[0] == $n) | .[1]] | first;
        select(tag("i") == $app)
        | select((tag("d") // "") | startswith($app + "@"))
        | select((tag("c") // "main") == "main")' >"$work/releases.jsonl"

# Their assets, asked by id (update.rs asks the same way).
ids=$(jq -r '.tags[] | select(.[0] == "e") | .[1]' "$work/releases.jsonl" | sort -u)
: >"$work/assets.jsonl"
if [ -n "$ids" ]; then
    args=()
    for id in $ids; do args+=(-i "$id"); done
    { nak req -k 3063 -a "$PUBLISHER" "${args[@]}" "${relays[@]}" </dev/null 2>/dev/null || true; } |
        verified |
        jq -c --arg app "$APP" --arg mime "$APK_MIME" '
            def tag($n): [.tags[] | select(.[0] == $n) | .[1]] | first;
            select(tag("i") == $app and tag("m") == $mime)
            | select((tag("x") // "") | test("^[0-9a-f]{64}$"))' >"$work/assets.jsonl"
fi

# Each release's APKs, newest version code first; one line per file:
# version_code sha256 size url...
jq -rs --slurpfile assets "$work/assets.jsonl" '
    def tag($n): [.tags[] | select(.[0] == $n) | .[1]] | first;
    def tags($n): [.tags[] | select(.[0] == $n) | .[1]];
    .[] as $r
    | ($r | tag("version")) as $version
    | $assets[]
    | select(.id as $id | any($r | tags("e")[]; . == $id))
    | select(tag("version") == $version)
    | select((tag("version_code") // "" | test("^[0-9]{1,18}$"))
        and (tag("size") // "" | test("^[0-9]{1,12}$")))
    | [tag("version_code"), tag("x"), tag("size")] + tags("url")
    | @tsv' "$work/releases.jsonl" |
    sort -t$'\t' -k1,1nr -k2,2 -u >"$work/files.tsv"

codes=$(cut -f1 "$work/files.tsv" | sort -nru | head -n "$keep")
if [ -z "$codes" ]; then
    echo "no release of $APP found on ${relays[*]}" >&2
    exit 1
fi

kept=()
while IFS=$'\t' read -r code sha size urls; do
    grep -qx "$code" <<<"$codes" || continue
    [[ "$size" =~ ^[0-9]+$ ]] && [ "$size" -gt 0 ] && [ "$size" -le "$MAX_BYTES" ] || continue
    kept+=("$sha")
    if [ -f "$dir/$sha" ] && [ "$(sha256sum "$dir/$sha" | cut -d' ' -f1)" = "$sha" ]; then
        continue
    fi
    got=
    for url in $urls; do
        case "$url" in https://*) ;; *) continue ;; esac
        part="$dir/.$sha.part"
        if curl -fsSL --proto '=https' --max-filesize "$size" -o "$part" "$url" &&
            [ "$(stat -c %s "$part")" = "$size" ] &&
            [ "$(sha256sum "$part" | cut -d' ' -f1)" = "$sha" ]; then
            chmod 0644 "$part"
            mv "$part" "$dir/$sha"
            echo "kept version code $code: $sha ($size bytes) from $url"
            got=1
            break
        fi
        rm -f "$part"
        echo "not taken from $url" >&2
    done
    [ -n "$got" ] || echo "version code $code ($sha): no URL gave the file" >&2
done <"$work/files.tsv"

# Files of older releases go; nothing else in DIR is touched.
for file in "$dir"/*; do
    name=$(basename "$file")
    [[ "$name" =~ ^[0-9a-f]{64}$ ]] || continue
    printf '%s\n' "${kept[@]}" | grep -qx "$name" || { rm -f "$file"; echo "removed $name"; }
done

# The signed events of the releases kept, to the relays named: each asset
# kept and the releases that name it.
if [ ${#copy_to[@]} -gt 0 ] && [ ${#kept[@]} -gt 0 ]; then
    printf '%s\n' "${kept[@]}" | jq -R . | jq -s . >"$work/kept.json"
    jq -c --slurpfile kept "$work/kept.json" '
        select([.tags[] | select(.[0] == "x") | .[1]] | any(. as $x | $kept[0] | index($x)))' \
        "$work/assets.jsonl" >"$work/send-assets.jsonl"
    jq -r .id "$work/send-assets.jsonl" | jq -R . | jq -s . >"$work/send-ids.json"
    jq -c --slurpfile ids "$work/send-ids.json" '
        select([.tags[] | select(.[0] == "e") | .[1]] | any(. as $e | $ids[0] | index($e)))' \
        "$work/releases.jsonl" >"$work/send-releases.jsonl"
    cat "$work/send-releases.jsonl" "$work/send-assets.jsonl" |
        nak event "${copy_to[@]}" >/dev/null
    echo "$(wc -l <"$work/send-releases.jsonl") release(s) and $(wc -l <"$work/send-assets.jsonl") asset(s) sent to ${copy_to[*]}"
fi
