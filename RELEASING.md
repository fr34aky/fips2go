# Releasing

The full sequence for cutting a release, as actually performed for v0.3.3.
Every step here has been run; the gotchas are ones that bit, not ones that
might.

Two distribution channels, in order: **GitHub Releases** (which the in-app
updater reads) and **Zapstore** (Nostr-based). GitHub first — Zapstore's
manifest pulls the APK from the GitHub release. The repository is also
mirrored to Nostr (ngit); step 8 brings that mirror up to the release.

## 0. Decide whether to release at all

Check what actually changed:

```bash
git diff <last-tag>..main -- android/app/src/ shim/src/
```

If that is **empty**, the binary is functionally identical to the last
release. `DEF_AUTO_UPDATE` is on, so every installed user gets prompted to
download about 25 MB (arm64, as of 0.16.0) for no behavioural change. That is sometimes still the right
call — v0.3.3 was cut precisely that way, because v0.3.2's artifacts had been
built by a verification script that turned out never to work — but it should
be a decision, not an accident, and the release notes should say so plainly.

Versioning (pre-1.0 semver, adopted after 0.1.6):

- **minor** (0.2 → 0.3) for new user-visible features
- **patch** (0.3.2 → 0.3.3) for bug fixes and polish
- **1.0** is reserved for the native npub-addressed API milestone
- `versionCode` is a plain +1 counter, independent of the name

The updater compares dotted numerics, so differing segment counts (`0.2` vs
`0.1.6`) are fine.

## 1. Prerequisites

| Need | Where |
|---|---|
| Signing keystore | `~/.android-keys/fips-android-release.keystore` on the publisher's workstation (mode 600, its directory 700), referenced by gitignored `android/keystore.properties` |
| Container engine | Docker, or Podman with `CONTAINER=podman`: the release is built in `repro/`'s container, which brings its own toolchain |
| Signing tools | JDK 17 (`~/.local/jdk-17`), the SDK's build-tools (`apksigner`, `zipalign`) and the NDK's `llvm-readelf`, for signing and checking on the workstation |
| GitHub CLI | `gh auth status` — needs `repo` scope |
| Zapstore CLI | `zsp` (`~/go/bin/zsp`; on PATH via `~/.profile`). Prebuilt: `gh release download -R zapstore/zsp -p 'zsp-*-linux-amd64' -O ~/go/bin/zsp` |
| Nostr signer | The publisher nsec in `~/.zsp-nsec` (mode 600) — see step 5. `nak` (`~/go/bin/nak`, prebuilt from `fiatjaf/nak`) for the identity link and relay checks |
| ngit | `ngit` + `git-remote-nostr` (`cargo install ngit --locked`, run outside this repo so the pinned toolchain does not apply), for the Nostr mirror — see step 8 |

Without `keystore.properties`, or with a key it cannot sign with,
`release-build.sh` stops before it builds anything: it signs a probe file
with the key first.

## 2. Bump the version and build

```bash
# android/app/build.gradle.kts — bump BOTH together
#   versionCode = <n+1>
#   versionName = "<x.y.z>"

git switch main && git pull --ff-only
./release-build.sh          # all ABIs + the universal APK
```

Land the bump through a PR like any other change; CI cross-compiles all three
ABIs, which is the check that matters. The same PR moves what
[`CHANGELOG.md`](CHANGELOG.md) has under `[Unreleased]` into a new
`## [<x.y.z>] - <date>` below it, leaves `## [Unreleased]` above it empty,
points the `[Unreleased]` link at `compare/v<x.y.z>...main` and adds a
`[<x.y.z>]` link below it. Then build from `main` with the bump
merged: the release is tagged at the commit that was built (step 3), and a
squash merge gives the PR's commit another id.

The build is reproducible ([`repro/README.md`](repro/README.md)):
`release-build.sh` builds the committed `HEAD` in the build container
(`repro/Dockerfile`; Docker, or `CONTAINER=podman`), unsigned, and signs the
APKs here afterwards. It refuses uncommitted changes and an existing
`dist/v<version>/`, so a published release is never overwritten. The first
run on a machine builds the image (about 6.5 GB, mostly downloads); a build
of all three ABIs takes about 15 minutes. The last lines name the commit
built: that is what gets tagged.

`release-build.sh` produces, into `dist/v<versionName>/`:

- one signed APK per ABI + `.sha256`
- one signed **universal** APK (all three ABIs) + `.sha256`
- an unstripped `.so` per ABI, for symbolicating native crashes
- `UNSIGNED-SHA256SUMS`, the container's output, for comparing with a rebuild

and verifies, per APK: exactly the expected ABI(s) present, 16 KB LOAD
alignment on 64-bit (4 KB on `armeabi-v7a`), zip alignment, the signing
certificate, and that the signature is all the signing added (`apksigcopier
compare`, the check a rebuild makes).

> The universal APK is built **only when one run produces every ABI**:
> `./release-build.sh arm64-v8a` skips it.

Confirm before going further:

```bash
cd dist/v<version> && sha256sum -c *.sha256

# aapt2 is not on PATH; it lives in the SDK build-tools
BT=$(ls -d "$(sed -n 's/^sdk.dir=//p' android/local.properties)"/build-tools/* | sort -V | tail -1)
"$BT/aapt2" dump badging fips-android-v<version>-universal.apk \
  | grep -E "versionCode|native-code"
```

Expect the new `versionCode`/`versionName` and all three ABIs in the universal
APK. The signature line in the build output must read `CN=fr34aky`.

Regenerate `THIRD-PARTY-NOTICES.md` whenever `shim/Cargo.lock` changed since
the last tag — `git diff <last-tag>..main --stat -- shim/Cargo.lock` — not
only when the fips pin moved: any new direct dependency (the pubdom crates
arrived without the fips pin moving, and 0.9.0 nearly shipped the 0.8.0
notices) or version bump changes what is linked. The table comes from
`cd shim && cargo tree --target aarch64-linux-android -e normal --prefix none
-f "{p}|{l}" --locked | LC_ALL=C sort -u`, one row per crate and version, in
that order (the C locale's: `anstyle` before `anstyle-parse`, `0.10` before
`0.9`; another locale reshuffles rows no dependency moved): strip the
`(*)` (repeated subtree) and `(proc-macro)` markers, drop the shim crate
itself, keep the git dependencies (fips, fips-pub-domains, fips-exit) in
their own sections with their pinned rev rather than in the crates.io
table. That is the tree of the default features, which is what a release
builds (the wallet, channels and selling, from 0.22.0): `release-build.sh`
refuses `SHIM_FEATURES`, since a rebuild could not tell which features a
release had.
Otherwise attach the existing one.

## 3. Publish the GitHub release

```bash
C=<the commit release-build.sh named>    # = git rev-parse HEAD on main
gh release create v<version> --target $C --title "v<version>" \
  --notes "$(cat notes.md)" \
  dist/v<version>/fips-android-v<version>-arm64-v8a.apk{,.sha256} \
  dist/v<version>/fips-android-v<version>-armeabi-v7a.apk{,.sha256} \
  dist/v<version>/fips-android-v<version>-x86_64.apk{,.sha256} \
  dist/v<version>/fips-android-v<version>-universal.apk{,.sha256} \
  dist/v<version>/UNSIGNED-SHA256SUMS THIRD-PARTY-NOTICES.md
```

The tag is what a rebuild builds (`repro/rebuild.sh` takes the commit from
it), so it names the commit that was built, not whatever `main` is by now.

**Asset names are load-bearing.** `Updater.kt` selects assets by the suffixes
`-<abi>.apk` and `-<abi>.apk.sha256`. Renaming or omitting either silently
breaks in-app updates for every installed user — the check just returns "no
update", and no later release repairs it because the same mismatch recurs.

- Publish **all four** APKs. The per-ABI ones are what the updater consumes;
  the universal one is a first-install convenience for the release page.
- `-universal.apk` deliberately matches no ABI suffix, so the updater never
  selects it. `release-build.sh` asserts that non-collision.
- Never re-upload per-ABI assets over an existing release: the published
  hashes are signed on Nostr (step 6) and copied to mirrors.

Verify the updater contract:

```bash
curl -s https://api.github.com/repos/fr34aky/fips2go/releases/latest \
  | python3 -c "import json,sys; d=json.load(sys.stdin); print(d['tag_name']); [print(' ',a['name']) for a in d['assets']]"
```

`/releases/latest` must resolve to the new tag, and each ABI must have both its
`.apk` and `.apk.sha256`.

Then rebuild the release as anyone would, from a fresh clone of GitHub and
the published APKs:

```bash
repro/rebuild.sh <version>      # about 15 minutes; every APK must say REPRODUCED
```

## 4. Release notes

Start from the version's section of [`CHANGELOG.md`](CHANGELOG.md), which
says what changed; the notes can say more of it, but not otherwise. Then
add which APK to pick, the signing fingerprint, and what was checked on
which device.

```
aa905e32bd0058874d252990abba26c78ddd8fca018195ebd1cd232a99a7a8e1
```

The fingerprint matters most on a **first** install — there is no previously
installed signature for Android to compare against, so the checksum and this
fingerprint are the only things identifying a genuine build. Updates are
enforced against the key automatically.

If the binary is unchanged (step 0), say so in the first line so anyone
reading the update prompt knows it is optional.

## 5. Zapstore: prepare the credential

`zapstore.yaml` at the repo root already tracks this repo's latest GitHub
release and pins the universal APK via `match: '.*-universal\.apk$'`. It needs
no edit per release.

Signing needs a Nostr key: the publisher nsec, kept in `~/.zsp-nsec` (mode
600, one line, no newline needed). **That file is the identity, not a
session token** — `relay.zapstore.dev` accepts events only from the pubkey
declared in this repo's `zapstore.yaml`, and every published release and the
certificate proof below hang off it. Back it up; do not shred it after a
release. **Never paste it into a shared session or a shell command** — it
would land in shell history and `ps`. `$(cat ~/.zsp-nsec)` in the commands
below keeps it out of `argv`. (A `bunker://` URI in the same file works too,
if you run a remote signer.)

If the key is ever lost (it was thought to be, 2026-09-10 — a new key was
generated, allowlisted and cert-linked before the old one turned up, and the
relay's ownership rule below is what made that a dead end): generate a new
one, commit its npub as `pubkey:` in `zapstore.yaml` — the relay fetches that file from the
repo to allowlist the key, so until it is on `main` every publish fails with
`event pubkey is not allowed` — then redo the one-time certificate link at the
bottom of this document. The app pins the publisher key too
(`update::PUBLISHER` in `shim/src/update.rs`, held equal to `zapstore.yaml`
by a test): with a new key, installed apps find nothing on Nostr and fall
back to GitHub's `/releases/latest` until they run a build that names it, so
change both in the same release. Earlier releases stay under the old pubkey; Zapstore
users see the app as a new publisher.

The allowlist is only the first gate. The relay also enforces **one publisher
per app id**: a kind-32267 app event whose `d` tag (`org.fips.android`) is
already held by a different pubkey is refused with `another pubkey has already
published an app with the same 'd' tag identifier`, and nothing on our side
can clear that — the relay's own code only lets a developer reclaim an app
from Zapstore's *indexer* key, not from another developer key. The old app
event has to be deleted or transferred by the Zapstore team (open an issue on
`zapstore/relay`, naming the app id, the old npub and the new one). Until
then `zsp publish` fails on `software_application` and publishes nothing.

```bash
umask 077
hex=$(nak key generate)
printf '%s' "$(nak encode nsec "$hex")" > ~/.zsp-nsec
nak key public "$hex" | nak encode npub        # → the pubkey: line
```

`/.env` and `/signing-crt_*.txt` are gitignored because zsp's own flows leave
credentials there.

## 6. Publish to Zapstore

The in-app updater reads these events before anything else (shim
`update.rs`): until the release is on Zapstore's relay, no installed app is
offered it, whatever GitHub has. GitHub's `/releases/latest` is asked when
no relay has any release of the app, and for the per-ABI APK of a newer
release Nostr announced, since `zsp` announces only the universal one; the
asset names and `.sha256` files of step 2 therefore still matter.

```bash
cd ~/fips2go
SIGN_WITH=$(cat ~/.zsp-nsec) zsp publish -q --skip-preview --verbose zapstore.yaml
```

`-q` auto-confirms; without it, `zsp publish` opens an interactive selector
that needs a real TTY. `--verbose` is what tells a publish from a silent
no-op (below).

> **`zsp publish -q` prints nothing on success**, and zsp documents "nothing to
> do: silent exit 0". **Exit 0 does not mean it published.** Always verify
> against the relay.

**Did it publish? Read the `--verbose` output first.** A publish names the
new APK's download URL, then `software_application`, `software_release`
and `software_asset`, each `-> wss://relay.zapstore.dev: OK`. A no-op prints
only `Source type: github`, and a new release can come out as one too:
releasing 0.16.0 (2026-11-30) the command above did exactly that, although
the GitHub release `v0.16.0` existed and `/releases/latest` named it. zsp
keeps the GitHub release it last saw in `~/.cache/zsp/github/fr34aky_fips2go.json`
(an `etag`, the release, `latest_published_release_version`), and a stale
entry there is the likely cause. Then run the same with
`--overwrite-release`, which zsp describes as bypassing that cache, and
which published 0.16.0:

```bash
SIGN_WITH=$(cat ~/.zsp-nsec) zsp publish -q --skip-preview --verbose --overwrite-release zapstore.yaml
```

**After the `OK`s, wait before step 7.** The asset event names a copy of the
APK at `cdn.zapstore.dev/<sha256>`, and the relay shows the release only
once that copy is there. For 0.16.0's 62 MB universal APK it answered 404
for about two minutes after zsp's `OK`s, and step 7's query showed 0.15.0
as the newest until it answered 200. So a release that step 7 does not show
yet is not a failure while the CDN still answers 404; re-run with
`--overwrite-release` only if the output was the no-op's, or if after a few
minutes the CDN still answers 404 and step 7 still shows the old release:

```bash
curl -sSI "https://cdn.zapstore.dev/$(cut -c1-64 dist/v<version>/fips-android-v<version>-universal.apk.sha256)" | head -1   # HTTP/2 200 once it is there
```

Then verify as step 7 says: the newest `d` is `org.fips.android@<version>`,
and the asset's `x` and `size` are the APK's.

**Listing text or screenshots changed, no new release?** Plain `zsp publish`
is "nothing to do" then and exits 0 without touching the relay (seen
2026-10-06). `--overwrite-release` makes it re-sign and re-publish the
current release's events together with the kind-32267 app event, which is
what carries `description`, `summary` and `images`:

```bash
SIGN_WITH=$(cat ~/.zsp-nsec) zsp publish -q --skip-preview --verbose --overwrite-release zapstore.yaml
```

The release events are byte-for-byte about the same APK (same `x`, same
`size`), so re-publishing them is harmless. Verify the app event's
`created_at` moved (step 7, kind 32267 instead of 30063).

Optional pre-flight (no signing, no publishing):

```bash
zsp publish --check zapstore.yaml     # → {"package_id":"org.fips.android"}
```

## 7. Verify the Zapstore release

The relay is the source of truth — zapstore.dev renders its Releases panel
client-side, so `curl`/fetch tools show "No releases found." even for
long-published apps. Do not read anything into that.

Quickest check, with `nak` (the release event is kind 30063, addressed by the
package id; the asset event it references is kind 3063, zsp's
`software_asset`):

```bash
nak req -k 30063 -t i=org.fips.android --limit 3 wss://relay.zapstore.dev \
  | python3 -c "import json,sys; [print([t for t in json.loads(l)['tags'] if t[0] in ('d','e')]) for l in sys.stdin]"
nak req --id <e-tag> wss://relay.zapstore.dev    # → filename, x (sha256), size, version_code
```

The filter is `-t i=…` (a tag filter), not `-i`: in `nak` `-i` means `--id`, so
`-i org.fips.android` matches no event and prints **nothing** — which reads
exactly like "not published" (seen with nak v0.20.7 while releasing 0.6.0).
An empty result from this check is only meaningful if the same command shows
the previous release.

Or the longer script below, which walks the same events:

```python
# python3 - <<'PY'   (needs the `websockets` package)
import asyncio, json, websockets
async def q(f):
    out=[]
    async with websockets.connect("wss://relay.zapstore.dev", open_timeout=20) as ws:
        await ws.send(json.dumps(["REQ","v",f]))
        while True:
            try:
                m=json.loads(await asyncio.wait_for(ws.recv(), timeout=8))
            except asyncio.TimeoutError:
                break
            if m[0]=="EVENT": out.append(m[2])
            elif m[0]=="EOSE": break
    return out
async def main():
    rels=await q({"kinds":[30063],"#i":["org.fips.android"],"limit":10})
    for r in sorted(rels, key=lambda x:-x["created_at"]):
        tags={}
        for t in r["tags"]: tags.setdefault(t[0],[]).append(t[1])
        print(tags["d"][0])
        for eid in tags.get("e",[]):
            fe=await q({"ids":[eid]})
            ft={}
            for t in fe[0]["tags"]: ft.setdefault(t[0],[]).append(t[1])
            print("  ", ft["filename"][0], ft["x"][0], ft["size"][0], "vc="+ft["version_code"][0])
asyncio.run(main())
# PY
```

Check the newest `d` tag is `org.fips.android@<version>` and that the file
event's `x` (sha256) and `size` match `dist/v<version>/` exactly.

**Then send the same events to the app's other relays.** The updater asks
`wss://relay.zapstore.dev`, `wss://nos.lol` and `wss://relay.primal.net`
(`update::RELAYS`), so that Zapstore's relay alone does not decide whether an
update is seen. `zsp` publishes only to Zapstore's. The events are already
signed: this copies them as they are and needs no key.

```bash
P=20561146bd43a111168d0190c25dd3bdb9feb28ce646490443fc541a7b3c72f2   # the publisher npub, hex
EV=dist/v<version>/nostr-events.jsonl
nak req -k 30063 -a $P -t i=org.fips.android --limit 1 wss://relay.zapstore.dev </dev/null > $EV
for id in $(python3 -c "import json,sys; [print(t[1]) for t in json.loads(open(sys.argv[1]).readline())['tags'] if t[0]=='e']" $EV); do
  nak req --id $id wss://relay.zapstore.dev </dev/null
done >> $EV
grep -c . $EV                                    # the release and its asset(s): 2 today
nak event wss://nos.lol wss://relay.primal.net < $EV
```

Check that the first line of `$EV` is the new release (`d` =
`org.fips.android@<version>`) before sending, then that both relays have it:

```bash
for r in wss://nos.lol wss://relay.primal.net; do
  nak req -k 30063 -a $P -t i=org.fips.android --limit 1 $r </dev/null \
    | python3 -c "import json,sys; [print([t[1] for t in json.loads(l)['tags'] if t[0]=='d']) for l in sys.stdin]"
done
```

A relay that refuses or cannot be reached costs nothing but redundancy:
the app takes the highest version any of the three has.

**And to the relay on the mesh.** A phone without internet learns of a
release from the relays on the mesh in its Settings, of which the app seeds
one: the relay exits publish to (`ConfigStore.DEFAULT_EXIT_MESH_RELAYS`). It
is reached over fips, so this needs the workstation on the mesh (`fips0` up):

```bash
M=ws://npub1lx2m36mtzpvae7caw6tphqzhuyufg82y63p8lvd8n6nvkdkw0thq08hdpz.fips
nak event $M < $EV
nak req -k 30063 -a $P -t i=org.fips.android --limit 1 $M </dev/null \
  | python3 -c "import json,sys; [print([t[1] for t in json.loads(l)['tags'] if t[0]=='d']) for l in sys.stdin]"
```

The APK itself reaches such a phone from a mirror on the mesh
(`mirror/README.md`). A phone asks one only after every URL of the asset has
failed, GitHub's and then Zapstore's CDN, and only while connected. A node
that runs `mirror/update-mirror.sh` fetches new releases by itself.

**Then copy the APK to the Blossom mirror on the mesh.** The Blossom server on
fips-exit-vps holds nothing until it is asked to. It takes files only on a
request signed with the publisher key (its one storage rule names that key),
and fetches each one itself from Zapstore's CDN. Like the relay above, it is
reached over fips. Every phone lists it by default under Settings → Power &
updates → *Update mirrors on the mesh* (`ConfigStore.DEFAULT_UPDATE_MIRRORS`),
so a release not copied in is one no phone without internet can get.

```bash
EV=dist/v<version>/nostr-events.jsonl          # the events saved above
B=http://npub1tqyv8849h645keyctnvx39jdqpdtal4w8gleph2s8q34efw3ft6sndtf7r.fips:3000
for X in $(python3 -c "import json,sys; [print(t[1]) for l in open(sys.argv[1]) for t in json.loads(l)['tags'] if t[0]=='x']" $EV); do
  NOSTR_SECRET_KEY=$(cat ~/.zsp-nsec) nak blossom -s $B mirror https://cdn.zapstore.dev/$X </dev/null
  curl -sI $B/$X | grep -iE '^HTTP|content-length'
done
```

Each asset gets a JSON line with its `sha256` and `size`. The `curl` that
follows should show `200` and the asset event's `size` exactly. A phone
takes from the mirror only the file the signed asset event names, with that
hash and size, so a copy that is cut short or wrong is never installed. It
just leaves offline phones without the update. The server keeps a file for
a year after its last download.

The server fetches the file from Zapstore's CDN, which step 6 waited for. If
the request fails anyway, check the CDN as step 6 does and run the loop again
once it answers 200.

## 8. Sync the Nostr mirror

The repository is announced on Nostr (NIP-34) by the publisher npub
`…wha52w`, the same key as Zapstore, with the git data on the grasp servers
`relay.ngit.dev` and `gitnostr.com` and GitHub listed as a third clone:

```
nostr://npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w/relay.ngit.dev/fips2go
```

GitHub stays where PRs are merged and tags are made, so the mirror only moves
when someone moves it. After the release tag exists on GitHub:

```bash
ngit sync
git fetch origin tag v<version> && git push nostr v<version>
```

Nostr state is the source of truth for ngit, and a plain `ngit sync` pushes
that state *to* the servers. What makes it run the other way here is
`nostr.trust-server-domains=github.com` in this clone's git config: a ref on
GitHub that is a clean fast-forward ahead is adopted into the Nostr state and
copied to the grasp servers. Without that setting, pass `--trust-server`.

That carries `main` over, but not the tag: `ngit sync` adopts only branches
the Nostr state already has, never a tag and never a new branch. It lists the
tag as `refs/tags/v<version> not deleted` (releasing 0.19.0), since the Nostr
state lacks it and only `--force` would take it off GitHub. The `git push
nostr` above puts the tag into the Nostr state and on the grasp servers. On
GitHub, which already has it, the push changes nothing. The fetch is of that
tag alone, so another tag that differs locally cannot stop it.

Verify — all three must name the release commit, and the tag must be there:

```bash
git ls-remote origin main v<version>
git ls-remote nostr  main v<version>
ngit sync --ref-name main          # → "already in sync" for all three servers
ngit sync --ref-name v<version>    # the same for the tag
```

`git ls-remote nostr` reads the Nostr state, so it shows the tag even when a
grasp server missed the push. The two `ngit sync --ref-name` ask the servers.

- This is not only a release step: run `ngit sync` after any merge to `main`
  if the mirror should not lag until the next release.
- `git push nostr …` also pushes to GitHub, because GitHub is a listed clone.
  Push to `origin` as always and let `ngit sync` carry it over, as it does for
  `main`. A tag, or a branch the mirror does not have yet, it never carries
  over: push that through `nostr` as above.
- Never pass `--force` to `ngit sync`: it deletes and force-updates refs on
  GitHub to match the Nostr state.
- The remote is named `nostr` and `origin` is GitHub. `ngit init` sets it up
  the other way round (`origin` = nostr, `github` = GitHub).

**On a new machine** (the announcement already exists — do not run
`ngit init` again):

```bash
ngit account login --local --nsec-file ~/.zsp-nsec --profile fips2go
git remote add nostr nostr://npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w/relay.ngit.dev/fips2go
git config nostr.trust-server-domains github.com
git fetch nostr && ngit repo        # health: ok, three servers
```

**Pull requests opened on Nostr.** A contributor can open a pull request on
ngit instead of GitHub. Review happens there, and GitHub's CI does not see
it. [`mirror-ngit-prs.sh`](mirror-ngit-prs.sh) brings the open ones to a
GitHub **fork**, one branch per pull request (`ngit/<name>-<8 hex of the
event id>`) at its latest revision, so the checks can run on them in a
GitHub pull request:

```bash
./mirror-ngit-prs.sh -n <fork>         # what would be pushed
./mirror-ngit-prs.sh <fork>            # push them
./mirror-ngit-prs.sh --prune <fork>    # and delete the ones no longer open
```

`--prune` deletes only the fork's `ngit/…` branches whose pull request is no
longer open or a draft, and nothing when Nostr gives no open pull request at
all (a relay that did not answer looks the same).

The script never pushes to fr34aky/fips2go itself, nor to its Nostr remote, which
pushes to GitHub too: a branch there would run as a same-repository pull
request, with a write-scoped token and the repository's environments; from a
fork it gets a read-only token and neither. It opens no GitHub pull request
either. One you open yourself is not held for the approval outside
contributors need, so read what the branch does to `.github/` first (the
script says when it changes it), then:

```bash
gh pr create --repo fr34aky/fips2go --head <fork owner>:<branch> \
  --title "<subject> (ngit <id>)" --body "Mirrored from ngit; review happens there."
```

Nothing flows back: CI results and GitHub comments are not posted to ngit.
The script's header has the rest.

## 9. Clean up

Nothing to shred: `~/.zsp-nsec` is the publisher identity and stays (step 5).
`zsp`'s own flows can leave `/.env` and `/signing-crt_*.txt` in the repo; both
are gitignored, but check `git status` before the next commit. Rotate the key
if it was ever exposed — an ignore rule does not undo exposure.

## One-time: link the signing certificate

Only needed when the **signing key changes** or the proof expires. The current
proof (kind 30509, from the publisher npub `…wha52w`) covers cert
`aa905e32…a7a8e1` until **2027-08-30**; every release signed with that key is
covered, so this is not a per-release step.

```bash
KEYSTORE_PASSWORD=$(sed -n 's/^storePassword=//p' android/keystore.properties) \
SIGN_WITH=$(cat ~/.zsp-nsec) \
  zsp identity --link-key ~/.android-keys/fips-android-release.p12 \
               --key-alias fips-android --link-key-expiry 2y --offline \
  | nak event wss://relay.primal.net wss://relay.damus.io wss://relay.zapstore.dev
```

`--offline` prints the signed kind-30509 event instead of publishing it, and
`nak event` publishes an already-signed event unchanged — which is what makes
this runnable from a script or an agent session (see the second trap below).
Two of the three relays accepting is enough; `relay.damus.io` rate-limits
freely.

Two traps:

- **The keystore is PKCS#12 despite its `.keystore` name** (modern `keytool`
  defaults to PKCS12). zsp picks its loader from the file *extension*, so
  `.keystore` makes it try JKS and fail with `got invalid magic`. Point it at
  a `.p12` name — a symlink is enough, and avoids a second copy of the key.
  One already exists: `~/.android-keys/fips-android-release.p12`.
- **`zsp identity` has no `--yes`.** Its final confirmation is a TUI selector
  needing a real TTY; `--json` and `-q` do not suppress it, and neither a
  background shell nor Claude Code's `!` prefix can drive it. The `--offline |
  nak event` form above sidesteps the prompt entirely; if you drop `--offline`,
  run it in a real terminal and press Enter on "Publish now".

Verify (prompts for the npub; pipe it in for a non-interactive run):

```bash
printf '%s\n' npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w \
  | zsp identity --verify dist/v<version>/fips-android-v<version>-universal.apk
```

Expect `Cert hash match: YES`, `Status: ACTIVE`, `Signature: VALID`.

## Gotchas worth remembering

- **Do not reinstall or force-stop the app while the VPN is connected** — it
  can leak netd routing rules that block other apps' connectivity until
  reboot. Disconnect first.
- **Installing a release over a debug build (or vice versa) needs an
  uninstall** — different signing keys — which **wipes the mesh identity**,
  since the nsec is sealed by a non-exportable Keystore key. Since 0.3 this is
  survivable if planned: Overview → **Back up** reveals the nsec, **Restore**
  takes it back. There is no recovery from a build already uninstalled. Check
  what is installed (`adb shell dumpsys package org.fips.android`) and compare
  signers (`apksigner verify --print-certs`) first.
- **`armeabi-v7a` is the build most likely to break on a fips pin bump**
  (32-bit pointer-width casts). CI covers it; look at the result.
- Only `arm64-v8a` is device-verified. `x86_64` is emulator-verified,
  `armeabi-v7a` has never run on real 32-bit hardware.
