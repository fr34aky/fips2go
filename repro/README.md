# Reproducible builds

Every release APK of fips2go is built from one commit in the container this
directory defines, and anyone can build the same commit in the same
container and check that the published APK is exactly that build plus the
publisher's signature. Nothing about the APK has to be taken on trust: what
you install is what the source at that commit says.

## Check a release

```bash
git clone https://github.com/fr34aky/fips2go.git && cd fips2go
repro/rebuild.sh 0.18.0                 # fetches the APKs from GitHub
repro/rebuild.sh 0.18.0 ~/Downloads     # or checks copies you already have
```

It needs git, curl and Docker (or `CONTAINER=podman`), about 10 GB of disk
and network access for the toolchain and the dependencies. It takes the
release's commit from its tag, builds it in the container of that commit
(not of today's `main`), and prints for each APK:

```
fips-android-v0.18.0-arm64-v8a.apk  <sha256>  REPRODUCED: the build of <commit> plus a signature
```

or `DIFFERS`. It exits 0 only if every APK it found reproduced. The source
can come from elsewhere: `REPO_URL=https://relay.ngit.dev/npub1yptpz34agws3z95dqxgvyhwnhkulav5vueryjpzrl32p57euwteqwha52w/fips2go.git`
is the same repository on a Nostr git server.

"Plus a signature" is the check: [apksigcopier](https://github.com/obfusk/apksigcopier)
copies the published APK's signature onto your build and asks `apksigner`
whether it verifies, which it only does if every other byte is the same.
Whose signature it is, is the next question: `apksigner verify
--print-certs` on the APK, against the certificate in the
[README](../README.md#install).

Releases from the first one built this way on are reproducible; earlier
ones were built outside the container and do not reproduce.

## What is pinned

| | |
|---|---|
| Base image | Debian trixie-slim, by digest |
| JDK | Eclipse Temurin 17.0.21.1+2, by SHA-256 |
| Gradle | 8.7, by SHA-256 |
| Android SDK | command-line tools 17093898 by SHA-256; platform 34 revision 3 and build-tools 34.0.0 through `sdkmanager`, the revision checked |
| NDK | r27c (27.2.12479018), by SHA-256 |
| Rust | rustup 1.29.3 by SHA-256; toolchain 1.94.1 and the three Android targets, checked by rustup against the release manifest |
| Crates | `shim/Cargo.lock`, git dependencies by commit |
| Gradle dependencies | by version in `android/app/build.gradle.kts` |

The source is cloned to `/src` and cargo's and Gradle's homes are under
`/opt`, so no path of the machine reaches a binary (a build outside the
container puts the builder's home directory into the native library, in
panic messages). The Debian packages (git, curl, unzip, apksigcopier, and
gcc, which links only cargo's build scripts, programs run during the build)
are not pinned: none of them writes a byte of an APK.

## How a release uses it

`release-build.sh` builds the committed `HEAD` in the container, unsigned,
and signs on the workstation afterwards, so the key never enters the
container. The signing adds the signature block and nothing else
(`apksigner --alignment-preserved`, scheme v2 as before), and the script
checks that with the same `apksigcopier compare` a rebuild makes. It also
writes `UNSIGNED-SHA256SUMS` into `dist/v<version>/`, the container's
output, for comparing with a rebuild directly. The release is tagged at the
commit that was built (RELEASING.md, step 3).

## What it does not show

- **That the source is good.** A reproducible build shows that the APK is
  the source; whether the source does what it should is reading it.
- **That the tools are.** They are pinned to what their publishers (Debian,
  Adoptium, Gradle, Google, the Rust project) serve under those hashes and
  versions. Maven artifacts are pinned by version only, as Gradle has no
  hashes for them here.
- **Who rebuilt it.** One person's rebuild convinces that person. Signed
  statements by rebuilders that others can collect are the next step.
