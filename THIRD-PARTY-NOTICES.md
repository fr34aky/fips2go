# Third-party notices

Binary releases of fips-android bundle `libfips_android.so`, which
statically links the components below. This file is generated from the
`aarch64-linux-android` dependency tree of `shim/` with its default
features, which is what releases build (from 0.22.0 the wallet, payment
channels and selling; normal dependencies only, build tools excluded;
proc-macro crates appear in that tree and are listed for completeness,
though they run at build time and do not ship).

## fips

[fips](https://github.com/jmcorgan/fips) v0.6.0-dev (crates `fips-mesh`
and `fips-core`) — MIT License, Copyright (c) Johnathan Corgan. The mesh
daemon this app embeds (via the `fr34aky/fips` fork, branch
`android-hooks-2026-12`, git dependency at rev eb6b539, which adds the
embedder hooks under the same license).

## fips-pub-domains

[fips-pub-domains](https://github.com/fr34aky/fips-pub-domains) v0.2.10
(`pubdom-core`, `pubdom-resolve`; git dependency at rev 8a64884, the
commit tagged v0.2.10) — MIT License, Copyright (c) fr34aky. Public
domain names over fips: the verification policy and the resolver this
app's DNS proxy runs.

## fips-exit

[fips-exit](https://github.com/fr34aky/fips-exit) (git dependency at rev
05bfd87, the fips-exit 0.19.0 release) — MIT License, Copyright (c)
fr34aky. Its crates: `fips-exit-proto` v0.12.0 (`payd/proto`, with its
`tokens` feature), `fips-exit-pay` v0.14.0 (`payd/client`, with
`headers` and `channels`), `fips-exit-channel` v0.1.0 (`payd/channel`),
`fips-exit-coins` v0.1.0 (`payd/coins`), `fips-exit-payd` v0.1.0
(`payd/payd`, the payment service as a library, with `channels` and without
`bip353`) and `fips-exit-net` v0.19.0 (`net`). What an exit's advert on
Nostr says, an organization's list of the exits it runs, the limits on what
its payment service answers, the tokens a purchase is given and the
certificate of their keys, reports and the names put to them, and the
stamps that prove an exit's age, as fips-exit's exits write them, with the
Bitcoin block headers those stamps name, from two block explorers, checked
and kept as fips-exit's own client does; the change a token is paid with
and paying by channel, as fips-exit's Linux payer does; which coins a token
is made of and the exchange at the mint where none fit; and, on a phone
that sells its internet, fips-exit's payment service and its list of what
is not the public internet.

## Android app dependencies

Apache License 2.0: AndroidX (core-ktx, appcompat, fragment-ktx,
constraintlayout), Google Material Components, and the Kotlin standard
library — all © their respective authors,
<https://www.apache.org/licenses/LICENSE-2.0>.

## Rust crates linked into libfips_android.so

Each crate is available on [crates.io](https://crates.io) under the listed
SPDX license expression; unmodified sources are used. For MPL-2.0-covered
code (`option-ext`), the source is available at its listed version on
crates.io per MPL §3.2(b).

| Crate | Version | License |
|---|---|---|
| aead | 0.5.2 | MIT OR Apache-2.0 |
| ahash | 0.8.17 | MIT OR Apache-2.0 |
| aho-corasick | 1.1.5 | Unlicense OR MIT |
| allocator-api2 | 0.2.21 | MIT OR Apache-2.0 |
| anstream | 1.0.0 | MIT OR Apache-2.0 |
| anstyle | 1.0.14 | MIT OR Apache-2.0 |
| anstyle-parse | 1.0.0 | MIT OR Apache-2.0 |
| anstyle-query | 1.1.5 | MIT OR Apache-2.0 |
| anyhow | 1.0.104 | MIT OR Apache-2.0 |
| arc-swap | 1.9.2 | MIT OR Apache-2.0 |
| arrayvec | 0.7.8 | MIT OR Apache-2.0 |
| async-trait | 0.1.92 | MIT OR Apache-2.0 |
| async-utility | 0.3.2 | MIT |
| async-wsocket | 0.13.2 | MIT |
| async-wsocket | 0.17.0 | MIT |
| atomic-destructor | 0.3.0 | MIT |
| atomic-waker | 1.1.2 | Apache-2.0 OR MIT |
| base16ct | 1.0.0 | Apache-2.0 OR MIT |
| base58ck | 0.1.101 | CC0-1.0 |
| base64 | 0.21.7 | MIT OR Apache-2.0 |
| base64 | 0.22.1 | MIT OR Apache-2.0 |
| base64 | 0.23.1 | MIT OR Apache-2.0 |
| base64ct | 1.8.3 | Apache-2.0 OR MIT |
| bech32 | 0.11.1 | MIT |
| bech32 | 0.12.0 | MIT |
| bip39 | 2.2.2 | CC0-1.0 |
| bitcoin | 0.32.102 | CC0-1.0 |
| bitcoin-consensus-encoding | 1.1.0 | CC0-1.0 |
| bitcoin-internals | 0.6.0 | CC0-1.0 |
| bitcoin-io | 0.1.101 | CC0-1.0 |
| bitcoin-payment-instructions | 0.7.1 | MIT OR Apache-2.0 |
| bitcoin-units | 0.1.101 | CC0-1.0 |
| bitcoin_hashes | 0.14.101 | CC0-1.0 |
| bitcoin_hashes | 1.2.0 | CC0-1.0 |
| bitflags | 1.3.2 | MIT/Apache-2.0 |
| bitflags | 2.13.2 | MIT OR Apache-2.0 |
| bitreq | 0.3.8 | ISC |
| blind-rsa-signatures | 0.19.0 | MIT |
| block-buffer | 0.10.4 | MIT OR Apache-2.0 |
| block-buffer | 0.12.1 | MIT OR Apache-2.0 |
| block-padding | 0.3.3 | MIT OR Apache-2.0 |
| bs58 | 0.5.1 | MIT/Apache-2.0 |
| byteorder | 1.5.0 | Unlicense OR MIT |
| bytes | 1.12.1 | MIT |
| cashu | 0.18.3 | Apache-2.0 OR MIT |
| castaway | 0.2.4 | MIT |
| cbor-diag | 0.1.13 | MIT OR Apache-2.0 |
| cdk | 0.18.3 | Apache-2.0 OR MIT |
| cdk-common | 0.18.3 | Apache-2.0 OR MIT |
| cdk-http-client | 0.18.3 | Apache-2.0 OR MIT |
| cdk-sql-common | 0.18.3 | Apache-2.0 OR MIT |
| cdk-sqlite | 0.18.3 | Apache-2.0 OR MIT |
| cesu8 | 1.1.0 | Apache-2.0/MIT |
| cfg-if | 1.0.4 | MIT OR Apache-2.0 |
| chacha20 | 0.10.1 | MIT OR Apache-2.0 |
| chacha20 | 0.9.1 | Apache-2.0 OR MIT |
| chacha20poly1305 | 0.10.1 | Apache-2.0 OR MIT |
| ciborium | 0.2.2 | Apache-2.0 |
| ciborium-io | 0.2.2 | Apache-2.0 |
| ciborium-ll | 0.2.2 | Apache-2.0 |
| cipher | 0.4.4 | MIT OR Apache-2.0 |
| clap | 4.6.6 | MIT OR Apache-2.0 |
| clap_builder | 4.6.6 | MIT OR Apache-2.0 |
| clap_derive | 4.6.4 | MIT OR Apache-2.0 |
| clap_lex | 1.1.0 | MIT OR Apache-2.0 |
| cmov | 0.5.4 | Apache-2.0 OR MIT |
| colorchoice | 1.0.5 | MIT OR Apache-2.0 |
| combine | 4.6.7 | MIT |
| compact_str | 0.9.1 | MIT |
| const-oid | 0.10.2 | Apache-2.0 OR MIT |
| convert_case | 0.10.0 | MIT |
| cpubits | 0.1.1 | MIT OR Apache-2.0 |
| cpufeatures | 0.2.17 | MIT OR Apache-2.0 |
| cpufeatures | 0.3.0 | MIT OR Apache-2.0 |
| crc | 3.4.0 | MIT OR Apache-2.0 |
| crc-catalog | 2.5.0 | MIT OR Apache-2.0 |
| critical-section | 1.2.0 | MIT OR Apache-2.0 |
| crossbeam-channel | 0.5.16 | MIT OR Apache-2.0 |
| crossbeam-epoch | 0.9.21 | MIT OR Apache-2.0 |
| crossbeam-utils | 0.8.22 | MIT OR Apache-2.0 |
| crossterm | 0.29.0 | MIT |
| crypto-bigint | 0.7.12 | Apache-2.0 OR MIT |
| crypto-common | 0.1.7 | MIT OR Apache-2.0 |
| crypto-common | 0.2.2 | MIT OR Apache-2.0 |
| crypto-primes | 0.7.2 | Apache-2.0 OR MIT |
| ct-codecs | 1.1.8 | MIT |
| ctutils | 0.4.9 | Apache-2.0 OR MIT |
| darling | 0.24.0 | MIT |
| darling_core | 0.24.0 | MIT |
| darling_macro | 0.24.0 | MIT |
| data-encoding | 2.11.1 | MIT |
| der | 0.8.3 | Apache-2.0 OR MIT |
| deranged | 0.5.8 | MIT OR Apache-2.0 |
| derive-new | 0.7.0 | MIT |
| derive_more | 2.1.1 | MIT |
| derive_more-impl | 2.1.1 | MIT |
| digest | 0.10.7 | MIT OR Apache-2.0 |
| digest | 0.11.3 | MIT OR Apache-2.0 |
| dirs | 6.0.0 | MIT OR Apache-2.0 |
| dirs-sys | 0.5.0 | MIT OR Apache-2.0 |
| displaydoc | 0.2.7 | MIT OR Apache-2.0 |
| dnssec-prover | 0.6.10 | MIT OR Apache-2.0 |
| document-features | 0.2.12 | MIT OR Apache-2.0 |
| either | 1.17.0 | MIT OR Apache-2.0 |
| equivalent | 1.0.2 | Apache-2.0 OR MIT |
| errno | 0.3.14 | MIT OR Apache-2.0 |
| etherparse | 0.21.1 | MIT OR Apache-2.0 |
| fallible-iterator | 0.3.0 | MIT/Apache-2.0 |
| fallible-streaming-iterator | 0.1.9 | MIT/Apache-2.0 |
| faster-hex | 0.10.1 | MIT |
| fastrand | 2.5.0 | Apache-2.0 OR MIT |
| flume | 0.12.0 | Apache-2.0/MIT |
| foldhash | 0.2.0 | Zlib |
| form_urlencoded | 1.2.3 | MIT OR Apache-2.0 |
| futures | 0.3.33 | MIT OR Apache-2.0 |
| futures-channel | 0.3.33 | MIT OR Apache-2.0 |
| futures-core | 0.3.33 | MIT OR Apache-2.0 |
| futures-executor | 0.3.33 | MIT OR Apache-2.0 |
| futures-io | 0.3.33 | MIT OR Apache-2.0 |
| futures-macro | 0.3.33 | MIT OR Apache-2.0 |
| futures-sink | 0.3.33 | MIT OR Apache-2.0 |
| futures-task | 0.3.33 | MIT OR Apache-2.0 |
| futures-util | 0.3.33 | MIT OR Apache-2.0 |
| generic-array | 0.14.7 | MIT |
| getrandom | 0.2.17 | MIT OR Apache-2.0 |
| getrandom | 0.3.4 | MIT OR Apache-2.0 |
| getrandom | 0.4.3 | MIT OR Apache-2.0 |
| half | 2.7.1 | MIT OR Apache-2.0 |
| hash32 | 0.3.1 | MIT OR Apache-2.0 |
| hashbrown | 0.13.2 | MIT OR Apache-2.0 |
| hashbrown | 0.14.5 | MIT OR Apache-2.0 |
| hashbrown | 0.16.1 | MIT OR Apache-2.0 |
| hashbrown | 0.17.1 | MIT OR Apache-2.0 |
| hashlink | 0.9.1 | MIT OR Apache-2.0 |
| heapless | 0.8.0 | MIT OR Apache-2.0 |
| heapless | 0.9.3 | MIT OR Apache-2.0 |
| heck | 0.5.0 | MIT OR Apache-2.0 |
| hex | 0.4.3 | MIT OR Apache-2.0 |
| hex-conservative | 0.2.2 | CC0-1.0 |
| hex-conservative | 1.2.0 | CC0-1.0 |
| hex_lit | 0.1.1 | MITNFA |
| hickory-net | 0.26.3 | MIT OR Apache-2.0 |
| hickory-proto | 0.26.3 | MIT OR Apache-2.0 |
| hickory-resolver | 0.26.3 | MIT OR Apache-2.0 |
| hkdf | 0.13.0 | MIT OR Apache-2.0 |
| hmac | 0.13.0 | MIT OR Apache-2.0 |
| hmac-sha256 | 1.1.16 | ISC |
| hmac-sha512 | 1.1.14 | ISC |
| http | 1.5.0 | MIT OR Apache-2.0 |
| http-body | 1.1.0 | MIT |
| http-body-util | 0.1.5 | MIT |
| httparse | 1.10.1 | MIT OR Apache-2.0 |
| httpdate | 1.0.4 | MIT OR Apache-2.0 |
| hybrid-array | 0.4.15 | MIT OR Apache-2.0 |
| hyper | 1.13.1 | MIT |
| hyper-util | 0.1.22 | MIT |
| icu_collections | 2.2.0 | Unicode-3.0 |
| icu_locale_core | 2.2.0 | Unicode-3.0 |
| icu_normalizer | 2.2.0 | Unicode-3.0 |
| icu_normalizer_data | 2.2.0 | Unicode-3.0 |
| icu_properties | 2.2.0 | Unicode-3.0 |
| icu_properties_data | 2.2.0 | Unicode-3.0 |
| icu_provider | 2.2.0 | Unicode-3.0 |
| ident_case | 1.0.1 | MIT/Apache-2.0 |
| idna | 1.1.0 | MIT OR Apache-2.0 |
| idna_adapter | 1.2.2 | Apache-2.0 OR MIT |
| if-addrs | 0.15.0 | MIT OR BSD-3-Clause |
| indexmap | 2.14.0 | Apache-2.0 OR MIT |
| indoc | 2.0.7 | MIT OR Apache-2.0 |
| inout | 0.1.4 | MIT OR Apache-2.0 |
| instability | 0.3.13 | MIT |
| ipnet | 2.12.1 | MIT OR Apache-2.0 |
| ipstack | 1.1.1 | Apache-2.0 |
| is_terminal_polyfill | 1.70.2 | MIT OR Apache-2.0 |
| itertools | 0.14.0 | MIT OR Apache-2.0 |
| itoa | 1.0.18 | MIT OR Apache-2.0 |
| jiff | 1.0.3 | Unlicense OR MIT |
| jiff-core | 1.0.2 | Unlicense OR MIT |
| jni | 0.21.1 | MIT/Apache-2.0 |
| jni | 0.22.4 | MIT OR Apache-2.0 |
| jni-macros | 0.22.4 | MIT OR Apache-2.0 |
| jni-sys | 0.3.1 | MIT OR Apache-2.0 |
| jni-sys | 0.4.1 | MIT OR Apache-2.0 |
| jni-sys-macros | 0.4.1 | MIT OR Apache-2.0 |
| jsonwebtoken | 9.3.1 | MIT |
| kasuari | 0.4.12 | MIT OR Apache-2.0 |
| lazy_static | 1.5.0 | MIT OR Apache-2.0 |
| libc | 0.2.192 | MIT OR Apache-2.0 |
| libm | 0.2.16 | MIT |
| libsqlite3-sys | 0.28.0 | MIT |
| lightning | 0.2.8 | MIT OR Apache-2.0 |
| lightning-invoice | 0.34.2 | MIT OR Apache-2.0 |
| lightning-macros | 0.2.1 | MIT OR Apache-2.0 |
| lightning-types | 0.3.5 | MIT OR Apache-2.0 |
| line-clipping | 0.3.8 | MIT OR Apache-2.0 |
| linked-hash-map | 0.5.6 | MIT/Apache-2.0 |
| linux-raw-sys | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| litemap | 0.8.2 | Unicode-3.0 |
| litrs | 1.0.0 | MIT OR Apache-2.0 |
| lock_api | 0.4.14 | MIT OR Apache-2.0 |
| log | 0.4.35 | MIT OR Apache-2.0 |
| lru | 0.16.4 | MIT |
| lru | 0.18.2 | MIT |
| lru-cache | 0.1.2 | MIT/Apache-2.0 |
| managed | 0.8.0 | 0BSD |
| matchers | 0.2.0 | MIT |
| mdns-sd | 0.20.3 | Apache-2.0 OR MIT |
| mdns-sd | 0.22.1 | Apache-2.0 OR MIT |
| memchr | 2.8.3 | Unlicense OR MIT |
| minicbor | 2.3.1 | BlueOak-1.0.0 |
| minimal-lexical | 0.2.1 | MIT/Apache-2.0 |
| mio | 1.2.6 | MIT |
| moka | 0.12.16 | (MIT OR Apache-2.0) AND Apache-2.0 |
| ndk-context | 0.1.1 | MIT OR Apache-2.0 |
| negentropy | 0.5.0 | MIT |
| nix | 0.31.3 | MIT |
| nom | 7.1.3 | MIT |
| nostr | 0.44.8 | MIT |
| nostr | 0.45.10 | MIT |
| nostr-database | 0.44.0 | MIT |
| nostr-database | 0.45.2 | MIT |
| nostr-gossip | 0.44.0 | MIT |
| nostr-gossip | 0.45.1 | MIT |
| nostr-relay-pool | 0.44.3 | MIT |
| nostr-sdk | 0.44.1 | MIT |
| nostr-sdk | 0.45.7 | MIT |
| nu-ansi-term | 0.50.3 | MIT |
| num-bigint | 0.4.8 | MIT OR Apache-2.0 |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-rational | 0.4.2 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| num_threads | 0.1.7 | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| opaque-debug | 0.3.1 | MIT OR Apache-2.0 |
| opaquerr | 0.2.1 | MIT |
| openssl-probe | 0.2.2 | MIT OR Apache-2.0 |
| option-ext | 0.2.0 | MPL-2.0 |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 |
| paste | 1.0.15 | MIT OR Apache-2.0 |
| pem | 3.0.6 | MIT |
| pem-rfc7468 | 1.0.0 | Apache-2.0 OR MIT |
| percent-encoding | 2.3.2 | MIT OR Apache-2.0 |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT |
| pkcs1 | 0.8.0 | Apache-2.0 OR MIT |
| pkcs8 | 0.11.0 | Apache-2.0 OR MIT |
| poly1305 | 0.8.0 | Apache-2.0 OR MIT |
| portable-atomic | 1.14.0 | Apache-2.0 OR MIT |
| possiblyrandom | 0.2.1 | MIT OR Apache-2.0 |
| potential_utf | 0.1.5 | Unicode-3.0 |
| powerfmt | 0.2.0 | MIT OR Apache-2.0 |
| ppv-lite86 | 0.2.21 | MIT OR Apache-2.0 |
| prefix-trie | 0.8.4 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| psl | 2.1.238 | MIT/Apache-2.0 |
| psl-types | 2.0.11 | MIT/Apache-2.0 |
| qrcode | 0.14.1 | MIT OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| rand | 0.10.5 | MIT OR Apache-2.0 |
| rand | 0.8.7 | MIT OR Apache-2.0 |
| rand | 0.9.5 | MIT OR Apache-2.0 |
| rand_chacha | 0.3.1 | MIT OR Apache-2.0 |
| rand_chacha | 0.9.0 | MIT OR Apache-2.0 |
| rand_core | 0.10.1 | MIT OR Apache-2.0 |
| rand_core | 0.6.4 | MIT OR Apache-2.0 |
| rand_core | 0.9.5 | MIT OR Apache-2.0 |
| rand_xoshiro | 0.8.2 | MIT OR Apache-2.0 |
| ratatui | 0.30.2 | MIT |
| ratatui-core | 0.1.2 | MIT |
| ratatui-crossterm | 0.1.2 | MIT |
| ratatui-macros | 0.7.2 | MIT |
| ratatui-widgets | 0.3.2 | MIT |
| regex | 1.13.1 | MIT OR Apache-2.0 |
| regex-automata | 0.4.18 | MIT OR Apache-2.0 |
| regex-syntax | 0.8.11 | MIT OR Apache-2.0 |
| resolv-conf | 0.7.6 | MIT OR Apache-2.0 |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rsa | 0.10.0 | MIT OR Apache-2.0 |
| rusqlite | 0.31.0 | MIT |
| rustix | 1.1.4 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| rustls | 0.23.46 | Apache-2.0 OR ISC OR MIT |
| rustls-native-certs | 0.8.5 | Apache-2.0 OR ISC OR MIT |
| rustls-pki-types | 1.15.1 | MIT OR Apache-2.0 |
| rustls-webpki | 0.103.17 | ISC |
| rustversion | 1.0.23 | MIT OR Apache-2.0 |
| ryu | 1.0.23 | Apache-2.0 OR BSL-1.0 |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 |
| secp256k1 | 0.29.1 | CC0-1.0 |
| secp256k1 | 0.30.0 | CC0-1.0 |
| secp256k1-sys | 0.10.1 | CC0-1.0 |
| separator | 0.4.1 | MIT |
| serde | 1.0.229 | MIT OR Apache-2.0 |
| serde_bytes | 0.11.19 | MIT OR Apache-2.0 |
| serde_core | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive | 1.0.229 | MIT OR Apache-2.0 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 |
| serde_urlencoded | 0.7.1 | MIT/Apache-2.0 |
| serde_with | 3.25.0 | MIT OR Apache-2.0 |
| serde_with_macros | 3.25.0 | MIT OR Apache-2.0 |
| serde_yaml | 0.9.34+deprecated | MIT OR Apache-2.0 |
| serdect | 0.4.3 | Apache-2.0 OR MIT |
| sha1 | 0.10.7 | MIT OR Apache-2.0 |
| sha2 | 0.10.9 | MIT OR Apache-2.0 |
| sha2 | 0.11.0 | MIT OR Apache-2.0 |
| sharded-slab | 0.1.7 | MIT |
| signal-hook | 0.3.18 | Apache-2.0/MIT |
| signal-hook-mio | 0.2.5 | MIT OR Apache-2.0 |
| signal-hook-registry | 1.4.8 | MIT OR Apache-2.0 |
| signature | 3.0.0 | Apache-2.0 OR MIT |
| simd_cesu8 | 1.2.0 | Apache-2.0 OR MIT |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 |
| simple-dns | 0.11.3 | MIT |
| simple_asn1 | 0.6.4 | ISC |
| siphasher | 1.0.3 | MIT/Apache-2.0 |
| slab | 0.4.12 | MIT |
| smallvec | 1.15.2 | MIT OR Apache-2.0 |
| smoltcp | 0.14.0 | 0BSD |
| socket-pktinfo | 0.4.1 | MIT |
| socket2 | 0.6.5 | MIT OR Apache-2.0 |
| spin | 0.9.9 | MIT |
| spki | 0.8.1 | Apache-2.0 OR MIT |
| stable_deref_trait | 1.2.1 | MIT OR Apache-2.0 |
| static_assertions | 1.1.0 | MIT OR Apache-2.0 |
| strsim | 0.11.1 | MIT |
| strum | 0.28.0 | MIT |
| strum_macros | 0.28.0 | MIT |
| subtle | 2.6.1 | BSD-3-Clause |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.3 | MIT OR Apache-2.0 |
| synstructure | 0.13.2 | MIT |
| tagptr | 0.2.0 | MIT/Apache-2.0 |
| thiserror | 1.0.69 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 1.0.69 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| thread_local | 1.1.10 | MIT OR Apache-2.0 |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| tinystr | 0.8.3 | Unicode-3.0 |
| tinyvec | 1.12.0 | Zlib OR Apache-2.0 OR MIT |
| tinyvec_macros | 0.1.1 | MIT OR Apache-2.0 OR Zlib |
| tokio | 1.55.0 | MIT |
| tokio-happy-eyeballs | 0.1.0 | MIT |
| tokio-macros | 2.7.2 | MIT |
| tokio-rustls | 0.26.4 | MIT OR Apache-2.0 |
| tokio-socks | 0.5.3 | MIT |
| tokio-stream | 0.1.19 | MIT |
| tokio-tungstenite | 0.26.2 | MIT |
| tokio-tungstenite | 0.28.0 | MIT |
| tokio-util | 0.7.19 | MIT |
| tracing | 0.1.44 | MIT |
| tracing-attributes | 0.1.31 | MIT |
| tracing-core | 0.1.36 | MIT |
| tracing-log | 0.2.0 | MIT |
| tracing-subscriber | 0.3.23 | MIT |
| tun | 0.8.14 | WTFPL |
| tungstenite | 0.26.2 | MIT OR Apache-2.0 |
| tungstenite | 0.28.0 | MIT OR Apache-2.0 |
| typenum | 1.20.1 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.24 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-normalization | 0.1.25 | MIT OR Apache-2.0 |
| unicode-segmentation | 1.13.3 | MIT OR Apache-2.0 |
| unicode-truncate | 2.0.1 | MIT OR Apache-2.0 |
| unicode-width | 0.2.2 | MIT OR Apache-2.0 |
| unicode-xid | 0.2.6 | MIT OR Apache-2.0 |
| universal-hash | 0.5.1 | MIT OR Apache-2.0 |
| universal-time | 0.3.1 | MIT |
| unsafe-libyaml | 0.2.11 | MIT |
| untrusted | 0.9.0 | ISC |
| ur | 0.5.2 | MIT |
| ureq | 3.5.2 | MIT OR Apache-2.0 |
| ureq-proto | 0.7.1 | MIT OR Apache-2.0 |
| url | 2.5.9 | MIT OR Apache-2.0 |
| utf-8 | 0.7.6 | MIT OR Apache-2.0 |
| utf8-zero | 0.8.1 | MIT OR Apache-2.0 |
| utf8_iter | 1.0.4 | Apache-2.0 OR MIT |
| utf8parse | 0.2.2 | Apache-2.0 OR MIT |
| uuid | 1.29.3 | Apache-2.0 OR MIT |
| web-time | 1.1.0 | MIT OR Apache-2.0 |
| webpki-roots | 0.26.11 | CDLA-Permissive-2.0 |
| webpki-roots | 1.0.12 | CDLA-Permissive-2.0 |
| writeable | 0.6.3 | Unicode-3.0 |
| yoke | 0.8.3 | Unicode-3.0 |
| yoke-derive | 0.8.2 | Unicode-3.0 |
| zerocopy | 0.8.56 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy-derive | 0.8.56 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerofrom | 0.1.8 | Unicode-3.0 |
| zerofrom-derive | 0.1.7 | Unicode-3.0 |
| zeroize | 1.9.0 | Apache-2.0 OR MIT |
| zeroize_derive | 1.5.0 | Apache-2.0 OR MIT |
| zerotrie | 0.2.4 | Unicode-3.0 |
| zerovec | 0.11.6 | Unicode-3.0 |
| zerovec-derive | 0.11.3 | Unicode-3.0 |
| zmij | 1.0.23 | MIT |

## License texts

- MIT: <https://opensource.org/license/mit>
- Apache-2.0: <https://www.apache.org/licenses/LICENSE-2.0>
- LLVM-exception (to Apache-2.0): <https://spdx.org/licenses/LLVM-exception.html>
- BSD-3-Clause: <https://opensource.org/license/bsd-3-clause>
- BSD-2-Clause: <https://opensource.org/license/bsd-2-clause>
- 0BSD: <https://opensource.org/license/0bsd>
- ISC: <https://opensource.org/license/isc-license-txt>
- CC0-1.0: <https://creativecommons.org/publicdomain/zero/1.0/>
- Zlib: <https://opensource.org/license/zlib>
- Unicode-3.0: <https://www.unicode.org/license.txt>
- MPL-2.0: <https://www.mozilla.org/en-US/MPL/2.0/>
- CDLA-Permissive-2.0: <https://cdla.dev/permissive-2-0/>
- WTFPL: <http://www.wtfpl.net/about/>
- BSL-1.0: <https://www.boost.org/LICENSE_1_0.txt>
- Unlicense: <https://unlicense.org/>
- MITNFA: <https://spdx.org/licenses/MITNFA.html>
- BlueOak-1.0.0: <https://blueoakcouncil.org/license/1.0.0>
