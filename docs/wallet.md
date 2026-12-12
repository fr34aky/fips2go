# The in-app wallet

Stage 8 of the phone's part in paid exits (fips-exit, `docs/paid-exit.md`,
*The phone*). Only in a build with the shim's cargo feature `wallet`:

    SHIM_FEATURES=wallet ./build-native.sh

No release has it yet. Without it nothing changes: an exit is paid with a
token pasted from another wallet, or an invoice or an address paid from
one. `docs/wallet-trial.md` says why this library (`cdk`, the one
fips-exit's payment service runs) and what it costs.

## What it does

- **Holds a little money**, in Cashu, at the mints it was topped up at: at
  most 20,000 sat (`wallet::CAP_SAT`). A top-up or a token received that
  would take it above that is refused. A wallet on a phone is a hot wallet,
  and is kept safe by being small.
- **Is topped up by Lightning**, from another wallet: the mint gives an
  invoice (read first: it must be for exactly what was asked), the screen
  shows it with a QR code and hands it to a wallet app, and asks every few
  seconds until it is paid, then mints. A top-up under way is kept: leaving
  the screen loses nothing, and whatever was paid is minted whenever the
  wallet is next opened, up to a day after its invoice ended. An open
  invoice counts under the cap, until it ends or the user says they will
  not pay it.
- **Finishes what was cut off.** A request to a mint given up on after 25 s
  is, to the library, a crash: before anything is done at a mint, the
  library's recovery finishes or undoes what was under way there.
- **Pays an exit**: on the purchase screen, *Wallet* beside each package,
  where the exit takes Cashu tokens. A token of the price, its fee to
  redeem it included, at the first mint the exit takes that has enough.
- **Gives money back out** as a token to paste into another wallet, and
  receives one from another wallet. The token names its mint, and anyone
  can paste one: the mint is kept among the wallet's (each is asked at
  every balance) only once a token of it is taken, or may have been. One
  that fails otherwise leaves no new mint behind. A swap the mint left
  unanswered is finished there at the next balance, as anything cut off
  is; so a mint that never answers stays, and is named as not heard.
- **Finds its money again from its words** (NUT-09/13), at a mint named.
- **Sets aside what a mint no longer takes**: proofs of a keyset the mint
  does not list (asked of the mint itself) are taken out of what is spent,
  into `wallet-unlisted.json`, before anything is done there. A mint lists
  every keyset it ever signed with; one it does not list, it has lost, and
  a token with one such proof in it would be refused whole.

## Its words

The wallet's money is its seed, and its seed is twelve BIP-39 words
(English, no passphrase): what Cashu wallets restore from, so the same
money is found in another wallet with them.

- They are **not the node's nsec**: a new fips identity strands no money,
  and the nsec's backup does not carry the wallet.
- The app keeps them **sealed by the Android Keystore**, as the nsec
  (`WalletStore`), and hands them to the shim with each call; the shim
  writes them nowhere.
- They are shown once when the wallet is made, and again on asking. The
  wallet's screen, and each dialog that shows or takes its words or a
  token, is kept out of screenshots and the recent-apps list.
- Where the sealed words cannot be read (the Keystore key is gone), the
  app **never makes new ones by itself**, as it does for the nsec: that
  would lose the money. The user is asked for the words; only the user
  starts a new wallet over the old one.
- Android's cloud backup leaves the app out (`allowBackup="false"`). A
  device-to-device transfer to a new phone (Android 12 on, for an app that
  targets 31 or later, as this one does) copies it all the same, and so
  does a backup app that presents itself as one, the wallet with it:
  everything under `<files>/wallet/` (its proofs and counters, what it
  gave out, the stores set aside for earlier words), the payment
  channels' keys and proofs (`<files>/shop/channels/`, in a build with
  channels), and the shop's orders and packages' keys
  (`<files>/shop/<npub>.json`): money, and what manages it, for whoever
  holds the copy. The words move only sealed, which the new phone cannot
  open: it asks for them (above), and then goes on with the store that
  came along, as it was at the copy. So after a move, or after a backup
  app's archive is put back, *Restore at a mint* before spending, at each
  mint the wallet uses, or the wallet shows proofs spent since as its own
  and its swaps fail; and keep the wallet and its channels to one phone:
  two phones with the same proofs and counters spend each other's money
  and are refused by the mint, and two payers on one channel pay the exit
  against each other. A backup app's archive holds the same money; keep
  it as safe as the words.

## What it gave out

A token is money out of the wallet until whoever it is for redeems it.
Each one made here is **written down before it is made**
(`<files>/wallet/wallet-out.json`: for which exit and package, or for the
user), and the library keeps the token itself until it is redeemed.

- **Paid**: the exit redeems the token before it answers; the wallet asks
  the mint, and strikes it off.
- **Refused** by the exit: taken back into the wallet at once.
- **Not known** (the exit not heard, the app stopped): kept. The exit's
  screen offers to send it again (the same token is the same purchase, and
  is not paid twice), and the wallet's screen to take it back while nobody
  redeemed it.

## Tested

- Host tests (`cargo test --features wallet wallet::`, in CI): the words
  and their checksum, the seed against BIP-39's own vector, a mint's
  address, what is written down.
- Against a mint: `a_wallet_at_a_mint`, ignored unless asked for, with
  fips-exit's test mint:

      fips-exit-test-mint serve 127.0.0.1:3339 &
      FIPS_TEST_MINT=http://127.0.0.1:3339 FIPS_TEST_MINT_BIN=$(which fips-exit-test-mint) \
          cargo test --features wallet -- --ignored a_wallet_at_a_mint

  A top-up refused over the cap; one waiting, paid, minted; a token for an
  exit written down, read again, taken back; one redeemed by another
  wallet, which cannot be taken back; and the money found again from the
  words in an empty directory.

## Not settled yet

- Android's own certificate roots are not trusted, only Mozilla's
  compiled-in list; with the feature, every TLS connection logs a warning
  that it found no native roots (`docs/wallet-trial.md`).
- The mint sees the phone's address, as with any wallet app. fips-exit
  leaves open whether an exit should carry its mints over the mesh.
- `rusqlite` 0.31 carries RUSTSEC-2026-0459, accepted as fips-exit does:
  whoever can write the wallet's files, in the app's private directory,
  has the wallet already.
