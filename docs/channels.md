# Paying an exit as it goes, by a channel

Stage 9 of the phone's part in paid exits (fips-exit, `docs/paid-exit.md`,
*The phone*, and *Channels* there). In releases from 0.22.0 on: the shim's
cargo feature `channels`, which has the wallet too (`docs/wallet.md`) and
which its default features have.

## What it is

A channel is ecash locked at a mint so that the exit and this phone spend
it only together, until it expires. Paying is signing over a little more
of it, which goes to the exit over the mesh and to nobody else; the exit
takes the last of those to the mint, once. What it was not paid comes
home, into the wallet. A payer risks what it signed over and did not use
yet, if the exit stops serving; and the use of what is locked until it
expires, if the exit never closes it. Then all of it comes home.

## Whose code

What both ends compute, how a channel is locked, signed and brought home,
and how all of it is written down are fips-exit's own Linux payer's
(`fips-exit-pay`, `payd/client` there), at the revision of fips-exit this
app pins: the same code, and so the channel draft revision the exit takes
(the exit refuses another, and so does this app before anything is
locked). `shim/src/channel.rs` is the conversation with the exit, as that
payer's command line has it, over the mesh; and paying as the package is
used.

## On the purchase screen

Where the exit takes channels, and the app has a wallet: *Pay as you go*.

- **Open a channel**: a token of that much is made in the wallet (written
  down there first, as any token), the channel is worked out and written
  down (`<files>/shop/channels/<npub>.json`), locked at the mint with the
  token, and offered to the exit. Refused before anything was locked, the
  token is taken back into the wallet. With no internet, the exit locks
  it (below).
- **Pay more**: a higher balance, written down, then signed and sent; sent
  again, it is the same payment.
- **Pay as it is used**: every half minute, where the package has less than
  50 MB left, or is not live, it pays up to twice that, at the exit's own
  price, and checks that what it bought is what the price says. It stops
  when the channel is used up, the exit closes it, a step is refused, or
  the exit is away for ten minutes. An exit that serves for a while (a
  phone) says up to where it can be paid: nothing is signed past that, and
  paying goes on once it has room again; a payment it had no room for is
  not sent again, though what was signed cannot be taken back. While the exit is paused (fips-exit,
  *Pauses*) it pays nothing ahead and goes on; a payment the exit turned
  away for the pause is kept, signed, and sent when it goes on. It runs
  while the app's process does: after the app is started again, it is
  turned on again on the screen.
- **Close**: the exit is asked to close it, and what is left comes home as
  a token, kept in what is written down of the channel, and taken into the
  wallet whenever the screen is opened, once. Where the mint does not
  answer (with no internet), what is left stays kept, and closing it again
  once the mint answers brings it home: the channel is not offered to be
  set aside for that, till a day past its expiry (a mint that never
  answers again would stand in the way of every other channel at the
  exit).

## With no internet

A channel is locked at the mint, and a phone with no internet has no way
to it. Where the exit gives change (fips-exit after 0.18.0; its
`docs/channels.md`, `fund`), and Android says the phone has no internet,
or the mint does not answer, the exit locks it, as fips-exit's Linux payer
has it do:

- The wallet makes the token of coins it holds, without the mint (as for a
  purchase with no internet, [wallet.md](wallet.md)): worth the channel and
  the fee to redeem it, up to 10 times that, and all of the keys the mint
  signs with now, as the exit passes them on (`GET /v1/mints/keys`, taken
  only if of their id). The channel is planned by their fee alone, so
  coins of keys the mint signed with before are held out of it (the
  wallet's library would take those first): where the coins of the keys
  it signs with now are too few, no channel is opened with no internet.
  The wallet makes no change of its own: the channel's is its own.
- The channel is worked out and written down as any, and the exit is sent
  its parameters, the token, and outputs for the change (from the channel's
  key, written down with it). The exit swaps the token at the mint for what
  the channel locks and the change, and answers with the proofs of what is
  locked and the mint's signatures on the change: each checked by the
  channel's own outputs and the mint's DLEQ proofs. The change is kept with
  the channel, and comes home with what is left of it when it closes.
- The exit then has the channel open, with nothing signed: it is sent the
  first signature, of nothing, without which it cannot close it; again,
  when the channel is looked at or closed, until it has it. Where that
  first one is lost, the channel is open all the same.
- Turned away, the first time, for what the exit looks at before anything
  goes to the mint, what was kept of the channel is set aside and the
  token is taken back (when the mint can be reached). Turned away for
  anything else, or with no answer, the exit may have taken the token to
  the mint: what was kept stays, and the token stays out. Going on with
  the channel asks the exit the same again; closing it asks the mint what
  became of the token. Change the exit no longer gives is asked of the
  mint (NUT-09), at the close at the latest.

## Report tokens

Where the exit gives them (fips-exit 0.16.0 and later, and its
`docs/reputation.md`, *Payment channels*), a channel is given report
tokens as fips-exit-pay's channels are: for each 100 sat or more it paid
since its last ones, asked in a request of their own after a payment (on
a balance this phone signed over, never more, whatever the exit says it
has), and for what is left at its close, which is sent again without them
where they are refused. All of a channel's are kept under one report key,
in one entry of the exit's shop file (`reports`), beside the purchases':
the balloon counts a channel as one purchase. A batch whose answer was
lost is asked again as it was, with the next payment or the close; the
certificate a batch was checked with serves the next while the terms name
its keys; where no relay answered, they are read again ten minutes later
at the soonest. After a payment, and after the close, the screen says
what the channel was given.

## Tested

On the Pixel 9 Pro, a release-signed arm64 build with `channels`, through a
live fips-exit exit in paid mode with channels at the tests' mint (exit
test 14):

- the exit's own test of channels at that mint passed;
- a channel of 200 sat opened from the wallet; 30 sat paid through it
  bought 15 MB, in a package of the channel's own, whose key was kept;
- closed: the exit collected 30 of 200, and 170 sat came back into the
  wallet;
- a second channel of 150 sat; *Pay as it is used* paid all 150 at once
  (the package was empty), which bought 75 MB, and stopped, the channel
  used up; closed, nothing was left to come home;
- the exit listed both channels as collected, paid from the phone's npub,
  and its wallet held exactly what was paid.

Host tests do not cover this module, but for its report tokens and a
channel the exit locks: its parts are fips-exit's, tested there against a
real mint; what is the phone's own is the conversation, seen whole above.
The report tokens are tested on the host against an exit the tests script
(`cargo test channel::`), and so is a channel the exit
locks, with a mint whose keys are the test's: locked as its own outputs
say, with and without a fee, its change checked and kept, the first
signature sent, and sent again where it was lost; one turned away before
the mint is set aside, one turned away otherwise kept, one at an exit
that locks none not asked, and one whose answer was lost asked the same
again. So is the wallet's token for it: no change of the wallet's, and
coins of the keys the mint signs with now only, those of older keys held
out of the library's pick, and let go after, or when the wallet is next
opened.
CI checks that the feature builds and passes its tests. A phone that sells
took channels and collected them (2026-12-24 and 25,
`docs/selling-internet.md`, *Phases*); a channel the exit locks, opened by
a phone with no internet, is to be tried with a release build, against an
exit on fips-exit 0.19.0.

## Not settled yet

- *Pay as it is used* does not begin again by itself after the app is
  started again.
- A channel's token, refused by the mint because the wallet held proofs of
  a keyset the mint no longer lists, stays out in the wallet and cannot be
  taken back (the mint refuses the swap). The wallet now sets such proofs
  aside before anything is done at a mint (`docs/wallet.md`), but a token
  made before that stays as it is.
- The library's recovery of what was cut off at a mint waited more than
  25 s on such tokens; receiving no longer waits on it.
