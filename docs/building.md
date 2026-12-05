# Building fips2go

The [README](../README.md) has the short version; [`RELEASING.md`](../RELEASING.md) the whole release.

## Prerequisites

- Rust 1.94.1 with the Android targets (all pinned in `rust-toolchain.toml`;
  `rustup target add aarch64-linux-android armv7-linux-androideabi
  x86_64-linux-android` if rustup doesn't auto-install them).
- Android NDK r27c (paths in `android-env.sh`).
- JDK 17, Android SDK (platform-34, build-tools 34) + Gradle 8.7.

## Build

```bash
./build-native.sh                          # Rust shim, all ABIs → jniLibs
cd android
JAVA_HOME=~/.local/jdk-17 ~/.local/gradle-8.7/bin/gradle assembleDebug
# → app/build/outputs/apk/debug/app-debug.apk (universal, all three ABIs)
adb install app/build/outputs/apk/debug/app-debug.apk
```

(SDK path in `android/local.properties`; adjust for your machine.)

To iterate on a single platform, pass the ABI(s) to the native build —
Gradle repackages whatever is in `jniLibs/`:

```bash
./build-native.sh arm64-v8a                # physical phone only
./build-native.sh x86_64                   # emulator only
./build-native.sh arm64-v8a x86_64         # both
```

Per-ABI notes:

- **arm64-v8a / x86_64**: `shim/.cargo/config.toml` forces 16 KB
  page-aligned LOAD segments (required on Android 15+ devices and by
  Google's 16 KB-page policy); don't remove those rustflags.
- **armeabi-v7a**: stays 4 KB-aligned (32-bit Android never uses 16 KB
  pages). This is the ABI most likely to surface pointer-width issues in
  the fips dependency — build it before bumping the fips pin.
- **Emulator (x86_64)**: create an AVD on the "Google APIs" x86_64 image
  (API 26+), `adb install` the same APK; the emulator picks the x86_64
  `.so` automatically. To exercise the mesh, run a peer daemon on the host
  (`fips --config <yaml>` with a UDP bind, `tun.enabled: false`) and set
  the app's peer endpoint to `10.0.2.2:<port>` — the emulator's alias for
  the host loopback.

## Release build

```bash
./release-build.sh                # all ABIs + the universal APK
./release-build.sh arm64-v8a      # subset; no universal APK
# → dist/v<versionName>/: one signed APK per ABI + sha256 + unstripped .so,
#   plus fips-android-v<version>-universal.apk + sha256
```

The full release process — version decision, build, GitHub release, Zapstore
publish and credential handling — is in [`RELEASING.md`](../RELEASING.md).

Releases ship **one APK per ABI** — `arm64-v8a` is the device-verified one
(see [Supported platforms](how-it-works.md#supported-platforms)) — **plus one universal APK** carrying all three.
Point first-time installers at the universal APK: it is ~60 MB against ~25 MB
for arm64, but it always installs, whereas picking the wrong per-ABI APK
fails with `INSTALL_FAILED_NO_MATCHING_ABIS`.

The per-ABI APKs are not redundant: the in-app updater selects assets by the
`-<abi>.apk` suffix, so an installed app keeps taking the APK matching
its own device on every update, universal-installed or not (same package, same
signing key, higher `versionCode` — it updates in place). The universal APK's
`-universal` suffix matches no ABI, so the updater never picks it. **Publish
all of them**: dropping the per-ABI assets silently breaks in-app updates for
every already-installed user, since the updater would find no matching asset
and just report "no update".

A partial run (`./release-build.sh arm64-v8a`) skips the universal APK.

Release builds are reproducible: `release-build.sh` builds the committed
`HEAD` in the container of [`repro/`](../repro/README.md), unsigned, and signs
afterwards, so anyone can rebuild a release (`repro/rebuild.sh <version>`)
and check that the published APK is that build plus the signature. It needs
Docker or Podman, refuses uncommitted changes, and never overwrites an
existing `dist/v<version>/`.

Signing needs `android/keystore.properties` (gitignored):

```properties
storeFile=/path/to/release.keystore
storePassword=...
keyAlias=fips-android
keyPassword=...
```

Without it, or with a key that does not sign, `release-build.sh` stops
before it builds anything; a relative `storeFile` is read from
`android/app/`, as Gradle read it. The script archives an
unstripped copy of the shim next to the APK for symbolizing native crash
dumps — keep it (and the keystore!) with the release, not in the repo.
`THIRD-PARTY-NOTICES.md` lists everything statically linked into the
binary and is attached to each GitHub release. Bump `versionCode` and
`versionName` together in `android/app/build.gradle.kts` for every release.

## Local fips development

To hack on the fips hooks against a local checkout instead of the pinned
fork, add a patch to `shim/Cargo.toml` (and `smoke/Cargo.toml`):

```toml
[patch."https://github.com/fr34aky/fips"]
fips-mesh = { path = "../fips" }   # your local fips checkout on android-hooks
# (the key is the PACKAGE name; `fips = …` matches nothing and cargo only warns)
```
