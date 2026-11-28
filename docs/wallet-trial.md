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
wallet opened on its SQLite store, a mint asked for its info and keysets,
the balance read — reached from a JNI export (`walletTrial`, in a build
with the feature only). It takes no money: its seed is made for the one
call, so what it received could never be found again. Without a caller the
linker would drop the library, and the sizes below would mean nothing.
Nothing in the app calls it.

Stage 8 replaced that module with the wallet itself (`docs/wallet.md`);
what is below is the trial as it was run.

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

- **Which certificates a mint is trusted by.** The library's HTTP client
  (`bitreq`, through `cdk-http-client`'s `async-https-rustls`) is built
  with Mozilla's root list compiled in (`webpki-roots`): a request to a
  mint over HTTPS is checked against that list, on a phone as anywhere.
  It is not checked against Android's own store, so a CA a user installed
  by hand is not trusted, and a root Android revokes is trusted until the
  app is updated with a newer list. Stage 8 can live with that, or add
  Android's roots (`/system/etc/security/cacerts`, and since Android 14
  `/apex/com.android.conscrypt/cacerts`: 112 each on the Pixel 9 Pro,
  Android 17).
- **The WebSocket client looks for native roots too, and finds none.** For
  a mint's notifications over `wss://` (NUT-17) the library uses
  `tokio-tungstenite` with `rustls-tls-native-roots`, which loads roots
  with `rustls-native-certs`. That asks `openssl-probe`, and Rust's
  `target_os` for a phone is `android`, not `linux`: it looks in
  `/etc/ssl/certs`, which no phone has, and logs a warning. It is not
  left without roots: one build has one `tokio-tungstenite`, and the
  relay libraries (fips, nostr-sdk, pubdom-resolve) already turn on its
  `rustls-tls-webpki-roots`, so Mozilla's roots are added to the empty
  native ones, and a `wss://` connection to a mint is checked as an HTTPS
  request is. The same holds the other way: with the feature, every relay
  connection the app makes also looks for native roots, finds none, logs
  that warning, and connects with Mozilla's roots as before. Stage 8
  should keep that warning out of the in-app log, or say what it means.
- **SQLite with an open advisory.** `cdk-sqlite` pins `rusqlite` 0.31,
  which has RUSTSEC-2026-0459 (memory disclosure on a crafted WAL file).
  fips-exit records and accepts the same for its server: whoever can write
  the wallet's files has the wallet already. On a phone those files are in
  the app's private directory.
- **Its seed.** The wallet's money is its seed. The design says: separate
  from the nsec, so that a new fips identity does not strand money, kept
  sealed by the Android Keystore like the nsec, with a backup the user can
  write down. Unlike the nsec, it must never be made anew by itself where
  the sealed one cannot be read: that would lose the money; the user is
  asked for the backup instead. It comes from the system's own source of
  randomness (`getrandom`).
- **The mint sees the phone.** A wallet in the phone asks its mint from the
  phone's own connection, so the mint sees the phone's address, as with
  any wallet app. fips-exit's design leaves open whether the exit should
  proxy its accepted mints over the mesh.

## What the trial did not do

It did not run the wallet on a phone. The call graph above is built and
linked for the three ABIs, but SQLite opening a file in the app's
directory, a mint answering over HTTP, and the certificate findings above
are first seen in stage 8, against the tests' own mint. CI builds the feature
for armeabi-v7a, with the NDK, on every pull request.

## Verdict

The library fits: it builds for the three ABIs, its licences are all
permissive, and it costs about 4 MB of download per ABI. HTTPS and
WebSocket to a mint are checked against Mozilla's roots, compiled in.
What stage 8 has to settle: whether Android's own roots should be
trusted too, and a warning about native roots that every TLS connection
then logs. Stage 8 can go ahead behind the `wallet` feature, with releases
built without it until it has proven itself.
