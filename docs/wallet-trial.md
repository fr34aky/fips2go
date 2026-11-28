# A Cashu wallet in the phone: the trial

Stage 7 of the phone's part in paid exits (fips-exit, `docs/paid-exit.md`,
*The phone*). Stages 1 to 6 need no wallet in the phone: a token is pasted
from a wallet app, an invoice or an address is paid from one. Stages 8 and
9 (a wallet behind a build feature, then a channel payer) would put one
in. Before that, this trial asks four questions of the wallet library
fips-exit's payment service runs — `cdk` 0.18.3, with its SQLite store
`cdk-sqlite` — and answers them.

What was built: a `wallet` cargo feature in `shim/` (off unless asked for),
and `shim/src/wallet.rs`, which gives the library a real call graph — a
wallet opened on its SQLite store, a mint asked for its info and keysets, a
token received, the balance read — reached from a JNI export
(`walletTrial`, in a build with the feature only). Without a caller the
linker would drop the library, and the sizes below would mean nothing.
Nothing in the app calls it.

## Does it build for the three ABIs?

Yes. `cargo build --release --target <t> --features wallet` builds for
`aarch64-linux-android`, `armv7-linux-androideabi` and
`x86_64-linux-android` with the NDK the app uses (r27c, API 24), with no
change to the toolchain and no warning. SQLite is the library's bundled C
(`libsqlite3-sys` 0.28, `bundled`), compiled by the NDK's clang like the
rest. HTTP is `bitreq` with `rustls` (the `ring` provider the tree already
has): no OpenSSL, no C TLS.

## How large is it?

The shim, stripped (`[profile.release] strip = true`), built from the same
tree without and with the feature:

| ABI | without | with the wallet | added | added, gzipped |
|---|---|---|---|---|
| arm64-v8a | 19.9 MB | 29.3 MB | +9.4 MB (+47 %) | +3.9 MB |
| armeabi-v7a | 14.8 MB | 21.7 MB | +7.0 MB (+47 %) | +3.7 MB |
| x86_64 | 21.9 MB | 32.3 MB | +10.4 MB (+47 %) | +4.2 MB |

An APK stores the library compressed, so a download grows by about 4 MB
per ABI, and the installed app by about 9 MB.

## Under which licences?

The feature adds 65 crates to the arm64 tree (`cargo tree -e normal
--target aarch64-linux-android`, with and without). All are permissive:

| licence | crates |
|---|---|
| MIT or Apache-2.0 (in its spellings) | 40 |
| MIT | 7 |
| CC0-1.0 (the `bitcoin` crates) | 6 |
| Apache-2.0 | 3 |
| Unlicense or MIT | 3 |
| ISC (`bitreq`, `simple_asn1`) | 2 |
| BlueOak-1.0.0 (`minicbor`) | 1 |
| MITNFA (`hex_lit`: MIT with no false attribution) | 1 |
| BSD-2-Clause, Apache-2.0 or MIT; Apache-2.0, ISC or MIT | 2 |

SQLite itself is in the public domain. `THIRD-PARTY-NOTICES.md` would list
them for a release that ships the feature; none asks for more than a notice.

## What it costs a build that does not use it

Optional dependencies are resolved into `Cargo.lock` whether they are used
or not, and one build has one version of a crate. So naming the library in
`shim/Cargo.toml` moves five crates of the normal build, wallet or not, to
the newer versions the library asks for: `form_urlencoded` 1.2.2 → 1.2.3,
`rustls-webpki` 0.103.15 → 0.103.17, `url` 2.5.8 → 2.5.9, `uuid` 1.24.0 →
1.29.3, `webpki-roots` 1.0.9 → 1.0.12. Patch and minor versions; nothing
else in the normal build changes (292 crates either way).

## What the trial found that stage 8 has to settle

- **No trusted certificates on Android.** The library's HTTP client finds
  its roots with `rustls-native-certs`, which on a `unix` that is not
  macOS asks `openssl-probe`. Rust's `target_os` for a phone is `android`,
  not `linux`, so the probe falls back to `/etc/ssl/certs`, which no phone
  has. Every HTTPS request to a mint would fail its certificate check.
  Android's roots are in `/system/etc/security/cacerts` and, since Android
  14, `/apex/com.android.conscrypt/cacerts` (112 each on the Pixel 9 Pro,
  Android 17). Two ways, both small:
  - turn on `bitreq`'s `webpki-roots` feature from the shim (features add
    up): Mozilla's list, compiled in, updated with the app. A CA a user
    installed by hand is not trusted, and a root Android revokes is
    trusted until the app is updated;
  - or point `SSL_CERT_DIR` at Android's directory before the first
    request: the phone's own list, as it updates. Setting an environment
    variable in a process that already runs threads is not sound in Rust;
    it would have to happen before the node starts.

  The trial recommends the first, for stage 8: it does not depend on
  where a given Android keeps its certificates.
- **SQLite with an open advisory.** `cdk-sqlite` pins `rusqlite` 0.31,
  which has RUSTSEC-2026-0459 (memory disclosure on a crafted WAL file).
  fips-exit records and accepts the same for its server: whoever can write
  the wallet's files has the wallet already. On a phone those files are in
  the app's private directory.
- **Its seed.** The wallet's money is its seed. The design says: separate
  from the nsec, so that a new fips identity does not strand money, kept
  sealed by the Android Keystore like the nsec, with a backup the user can
  write down.
- **The mint sees the phone.** A wallet in the phone asks its mint from the
  phone's own connection, so the mint sees the phone's address, as with
  any wallet app. fips-exit's design leaves open whether the exit should
  proxy its accepted mints over the mesh.

## What the trial did not do

It did not run the wallet on a phone. The call graph above is built and
linked for the three ABIs, but SQLite opening a file in the app's
directory, a mint answering over HTTP, and the certificate finding above
are first seen working in stage 8, against the tests' own mint.

## Verdict

The library fits: it builds for the three ABIs, its licences are all
permissive, and it costs about 4 MB of download per ABI. The one thing
that would not have worked is HTTPS, and its fix is a feature flag.
Stage 8 can go ahead behind the `wallet` feature, with releases built
without it until it has proven itself.
