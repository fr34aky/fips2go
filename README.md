# fips2go

[FIPS](https://github.com/jmcorgan/fips) on Android: your phone becomes a
node of the fips mesh. The apps you choose reach the mesh, by `.fips` names,
and keep their normal internet; every other app is left alone.

| Overview | Settings | Diagnostics | Mesh apps |
|---|---|---|---|
| ![Overview: connected to the mesh](docs/screenshots/overview.png) | ![Settings](docs/screenshots/settings.png) | ![Diagnostics](docs/screenshots/diagnostics.png) | ![Per-app split tunnel](docs/screenshots/app-picker.png) |

## Install

From [GitHub Releases](https://github.com/fr34aky/fips2go/releases/latest)
or [Zapstore](https://zapstore.dev/apps/org.fips.android). For a first
install take the `universal` APK, which installs on any phone; updates then
fetch the smaller one for your phone by themselves. Android 8 or later.

The app updates itself (Diagnostics → *Check for updates*), from the
release events the publisher signs on Nostr, with GitHub as the fallback —
and without internet over the mesh, from relays and mirrors on it
([`mirror/`](mirror/README.md)).
Release signing
certificate, SHA-256:
`aa905e32bd0058874d252990abba26c78ddd8fca018195ebd1cd232a99a7a8e1`

Releases after 0.17.0 are reproducible: `repro/rebuild.sh <version>`
builds one from its source and checks that the published APKs are exactly
that build plus the signature ([`repro/`](repro/README.md)).

A phone that has fips2go passes it on with no internet: Diagnostics →
*Share app* sends the installed APK through Android's share sheet (Quick
Share, Bluetooth, LocalSend, …) and shows its SHA-256 and signing
certificate, to compare with the release's.

A fresh install connects with no setup.

## What it does

- **Per-app tunnel:** you pick the apps that reach the mesh; they keep normal
  internet too.
- **`.fips` names** resolve in those apps, with nothing to configure.
- **Mesh names:** your own address book, `home.fips` instead of an npub.
- **Public domain names over fips:** a site bound to a mesh node is reached
  over the mesh by its ordinary name, verified, and keeps resolving with no
  internet once verified.
- **Exit nodes:** your mesh apps' internet traffic can leave through a fips
  node you trust, like a VPN server. You can find exits on Nostr, including
  paid ones, and buy access from your own wallet. An exit can also publish
  services from its LAN to your phone.
- **Private sessions:** the internet through an exit under a key made for
  that session, paid with ecash, so that the exit cannot add your visits up
  ([who still sees what](docs/privacy.md#private-sessions)).
- **Inbound firewall,** closed by default.
- **Identity** sealed by the Android Keystore, with backup and restore.
- **Stays connected** across Wi-Fi and cellular, with three bootstrap peers,
  LAN discovery, auto-join of open `!FIPS` Wi-Fi, and optionally Bluetooth
  (Android 10+).
- **Diagnostics:** peers, relays, ping and resolve by npub, logs.

All of it in full: [docs/features.md](docs/features.md).

## Works with

None of these is needed: the app joins the public mesh on its own.

| Project | What it gives the phone |
|---|---|
| [fips-ui](https://github.com/fr34aky/fips-ui) | A dashboard for a fips node you run. The phone can sync its Mesh names from it, and open it over the mesh. |
| [fips-pub-domains](https://github.com/fr34aky/fips-pub-domains) | Public domain names over fips. Built into the app; a site runs its server. |
| [fips-exit](https://github.com/fr34aky/fips-exit) | Exit nodes, free or paid. |
| [`exit-node/`](exit-node/README.md) | An exit node as a Docker container, in this repository. |

How they fit together: [docs/ecosystem.md](docs/ecosystem.md).

## Languages

English, and in machine translation (see below):

- Arabic (العربية)
- Chinese, Simplified (简体中文)
- French (Français)
- German (Deutsch)
- Indonesian (Bahasa Indonesia)
- Persian (فارسی)
- Portuguese, Brazil (Português do Brasil)
- Russian (Русский)
- Spanish (Español)
- Turkish (Türkçe)
- Ukrainian (Українська)

The app follows the phone's language, or the one chosen in Settings → Appearance →
Language (on Android 13 and later, the phone's own settings for the app offer
the same choice).

Every translation was made by machine translation, and Settings says so
under the Language choice. They will have mistakes. Corrections are welcome:
open an issue, or a pull request that edits
`android/app/src/main/res/values-<language>/`. The glossary at the top of each
language's `strings_main.xml` lists the words chosen for recurring terms.
`android/check-translations.py` checks that every string is there and keeps
its placeholders and plural forms. CI runs it on every pull request.

## Build

Rust 1.94.1, NDK r27c (its path in `android-env.sh`), JDK 17, Gradle 8.7,
and the Android SDK 34 (its path in `android/local.properties`).

```bash
./build-native.sh                 # the Rust shim, all ABIs
cd android && gradle assembleDebug
```

Details, single-ABI builds and the emulator:
[docs/building.md](docs/building.md). Releases:
[RELEASING.md](RELEASING.md).

## More

- [Changelog](CHANGELOG.md): what changed in each release.
- [How it works](docs/how-it-works.md): the tunnel, DNS, exits, the code
  layout.
- [What is verified, and caveats](docs/status.md).
- [Security review](SECURITY-REVIEW.md): trust boundaries and deliberate
  choices.
- [Privacy: why fips2go is not Tor](docs/privacy.md): who sees what.
- From 0.22.0: an [in-app wallet](docs/wallet.md),
  [paying an exit by channel](docs/channels.md), and
  [selling internet on a local network](docs/selling-internet.md).

## License

MIT (see `LICENSE`). Binary releases bundle
[fips](https://github.com/jmcorgan/fips) (MIT, © Johnathan Corgan) and other
crates and libraries, whose notices ship with each release:
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
