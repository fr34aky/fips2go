# The in-app wallet

Stage 8 of the phone's part in paid exits (fips-exit, `docs/paid-exit.md`,
*The phone*). In releases from 0.22.0 on: the shim's cargo feature
`wallet`, which its default features have. A build without it
(`--no-default-features`, as releases before) has no wallet: an exit is
paid with a token pasted from another wallet, or an invoice or an address
paid from one. `docs/wallet-trial.md` says why this library (`cdk`, the one
fips-exit's payment service runs) and what it costs.

## What it does

- **Holds a little money**, in Cashu, at the mints it was topped up at: at
  most 100,000 sat (`wallet::CAP_SAT`). A top-up or a token received that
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
  library's recovery finishes or undoes what was under way there. Coins for
  a sum the wallet does not hold are exchanged at the mint before the token
  is begun, never inside it: the library (cdk 0.18.3) would give them back
  after a lost answer, beside what the mint gave for them. fips-exit's
  `payd/coins` does that, as in its payment service, and asks the mint what
  became of an exchange that was cut off. Until the mint says, those coins
  are in none of the balance's sums, the mint is named as not heard, and
  they still count to what the wallet may hold; the others can be spent.
  When the app first asks something of a mint after it starts, and when the
  library gave something up there, it asks which of the coins are spent,
  and strikes those off: an earlier version may have left some.
- **Pays an exit**: on the purchase screen, *Wallet* beside each package,
  where the exit takes Cashu tokens. A token of the price, its fee to
  redeem it included, at the first mint the exit takes that has enough.
- **Pays with no internet**, where the exit gives change (below).
- **Gives money back out** as a token to paste into another wallet, and
  receives one from another wallet. The token names its mint, and anyone
  can paste one: the mint is kept among the wallet's (each is asked at
  every balance) only once a token of it is taken, or may have been. One
  that fails otherwise leaves no new mint behind. A swap the mint left
  unanswered is finished there at the next balance, as anything cut off
  is; so a mint that never answers stays, and is named as not heard.
- **Finds its money again from its words** (NUT-09/13), at a mint named.
  Coins in a token that is out stay the token's. Where an exchange shows
  that the words were used for more than this wallet knows of (on another
  phone, or before), the wallet says that there may be more at that mint
  (`wallet-behind.json`) until it was restored there. It does not do that
  by itself: it takes long, and is not for a payment to wait for. The
  search is fips-exit's (`payd/coins`), not the wallet library's, which
  counts on too far each time in a wallet in use: what is made after that
  is not found from the words. Builds before that used the library's, but
  no release did: what such a build made after a restore in use is there
  while the wallet's file is, and may not be found from the words alone.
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
  the mint, and strikes it off. Where the mint cannot be asked (with no
  internet), the exit's word that it arrived is written down with it, and
  the exit's screen no more offers to send it again; it is struck off once
  a mint is reached and the library knows it was redeemed (each look at
  the balance has every mint finish what was cut off).
- **Refused** by the exit: taken back into the wallet at once.
- **Not known** (the exit not heard, the app stopped): kept. The exit's
  screen offers to send it again (the same token is the same purchase, and
  is not paid twice), and the wallet's screen to take it back while nobody
  redeemed it.

## Paying with no internet

A token of the price is made at the mint: the wallet swaps its coins for
some that add up to the price. With no internet there is no mint to ask.
Where the exit gives change (fips-exit after 0.18.0: the terms say
`"change": true`; fips-exit's `docs/paying-offline.md`), the wallet pays
with coins it holds as they are, worth more than the price, and gets the
rest back from the exit.

- **Only then.** With internet the token is made at the mint, exact, as
  ever: nothing of it is in the exit's hands. With change it is when
  Android says the phone has no internet, or when the mint does not answer
  (no answer at all when asked for its keysets, before anything else; the
  online send says so with `"unheard": true`), and the exit gives change.
  A mint that answers with an error is not paid around. Coins that make
  the price exactly, its fee included, are sent as they are, with no
  change.
- **The rest comes back as the wallet's own coins.** For what the token is
  worth over the price and the mint's fee to redeem it, the wallet makes
  blinded outputs (NUT-00) of its own: one per power of two, at the next
  numbers of its counter for the keyset (NUT-13), so they follow from its
  words. The exit swaps the token at the mint with those outputs among its
  own, and its answer carries the mint's signatures on them, each with its
  DLEQ proof (NUT-12), checked against the keys before the wallet makes
  them its coins. A token worth more than 10 times the price is not made
  (the exit would not take it): the wallet's coins are chosen by the
  library, the least it has over the price, and then over the price and
  its fee.
- **A token says nothing of where its coins came from.** The wallet takes
  the DLEQ proofs off every token it gives out, with internet or without:
  they carry each coin's blinding factor, by which an exit that passed the
  change on could tell it when it is spent there again. The purchase
  screen takes them off a token pasted there as well. Whoever takes a
  token in can check it by the mint alone.
- **The keys are the exit's word, till the mint is reached.** The mint may
  sign with keys the wallet has not seen; the exit passes on the ones it
  signs with now (`GET /v1/mints/keys`, as the mint gave them at most 15
  minutes before), taken only if they are of their id (NUT-02). An id of
  the first version (`00…`) names the keys and nothing else, not their fee,
  by which the change is counted: keys of such an id that the wallet has not
  seen from the mint itself make no change. The wallet keeps the keys it
  takes, not as keys the mint signs with now; once the mint is reached, a
  keyset it does not list is set aside, as any is.
- **Written down first.** The change to come is written down
  (`<files>/wallet/wallet-change.json`: the token, the keyset, the first
  number of the counter) before the token is, beside it in what was given
  out. The token sent again carries the same outputs. An answer that never
  came is not lost: whenever the mint is next asked (every balance, and
  before anything is done there), the wallet asks it for its signatures on
  those outputs (NUT-09), and makes what it signed its coins (those it has
  not already: they are left as they are). Change the mint says it never
  signed, whose token is out no more, is let go after 7 days; that of a
  token taken back at once.
- **The exit learns no more than with any token**, and something of the
  wallet: what its coins were worth beside the price. The change outputs
  are blinded; the exit cannot tell them from its own, nor the mint.

A payment channel, with no internet, is locked by the exit: [channels.md](channels.md), *With no internet*.

## Tested

- Host tests (`cargo test`, in CI): the words
  and their checksum, the seed against BIP-39's own vector, a mint's
  address, what is written down.
- Against a mint: `a_wallet_at_a_mint`, ignored unless asked for, with
  fips-exit's test mint:

      fips-exit-test-mint serve 127.0.0.1:3339 &
      FIPS_TEST_MINT=http://127.0.0.1:3339 FIPS_TEST_MINT_BIN=$(which fips-exit-test-mint) \
          cargo test -- --ignored a_wallet_at_a_mint

  A top-up refused over the cap; one waiting, paid, minted; a token for an
  exit written down, read again, taken back; one redeemed by another
  wallet, which cannot be taken back; the money found again from the
  words in an empty directory; and one the exit said arrived, struck off
  by the next balance once it is redeemed.
- Paying with no internet, on the host (in CI): the change's outputs
  follow from the words and the counter, and are made into coins only with
  the mint's DLEQ proofs, in their order; keys passed on are taken only if
  of their id, unit and fee; a wallet whose mint cannot be reached pays
  with a token of its coins, gets its change from the answer, and the next
  change is at new numbers. Against a mint, `paying_with_no_internet`
  (run as `a_wallet_at_a_mint` is; with the test mint's fee, `serve
  127.0.0.1:3340 400`, too): the exit's swap gives the change; an answer
  lost is found at the mint when it is next reached; a token never swapped
  is taken back, with no change to come of it.

## Not settled yet

- Android's own certificate roots are not trusted, only Mozilla's
  compiled-in list; with the feature, every TLS connection logs a warning
  that it found no native roots (`docs/wallet-trial.md`).
- The mint sees the phone's address, as with any wallet app. fips-exit
  leaves open whether an exit should carry its mints over the mesh.
- `rusqlite` 0.31 carries RUSTSEC-2026-0459, accepted as fips-exit does:
  whoever can write the wallet's files, in the app's private directory,
  has the wallet already.
