//! A Cashu wallet in the phone (stage 8 of fips-exit's `docs/paid-exit.md`,
//! *The phone*). Only with the `wallet` feature, which releases build from
//! 0.22.0 on (a default feature); `docs/wallet.md` says what it is,
//! `docs/wallet-trial.md` why this library.
//!
//! The library is the one fips-exit's payment service runs (`cdk`, with its
//! SQLite store): it does the Cashu, and keeps what it holds in
//! `<dir>/wallet.sqlite`. What this module adds:
//!
//! - **Its words.** The wallet's money is its seed, and its seed is twelve
//!   BIP-39 words, so that any Cashu wallet that restores from words
//!   (NUT-13) finds the same money again. They are not the node's nsec: a
//!   new fips identity strands no money. The app keeps them sealed by the
//!   Android Keystore and hands them in with each call; nothing here
//!   writes them down.
//! - **A cap.** A wallet on a phone is a hot wallet, kept safe by being
//!   small: a top-up or a token received that would take it above
//!   [`CAP_SAT`] is refused.
//! - **What it gave out, and for whom.** A token made here is money out of
//!   the wallet until whoever it is for redeems it. Before it is made, it is
//!   written down (`<dir>/wallet-out.json`): for which exit and package, or
//!   for the user to take elsewhere. So a token whose purchase was not
//!   known to arrive, because the app was stopped or the exit not heard, is
//!   sent again (the same token is the same purchase) or taken back; the
//!   library keeps the token itself, until it is redeemed.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cdk::Amount;
use cdk::amount::SplitTarget;
use cdk::cdk_database::WalletDatabase;
use cdk::mint_url::MintUrl;
use cdk::nuts::nut00::KnownMethod;
use cdk::nuts::{CurrencyUnit, Id, MintQuoteState, PaymentMethod, ProofsMethods, State as ProofState, Token};
use cdk::wallet::types::{OperationData, ProofInfo, SendSagaState, TransactionDirection, WalletSaga, WalletSagaState};
use cdk::wallet::{ReceiveOptions, Wallet};
use cdk_sqlite::WalletSqliteDatabase;
use fips_exit_coins::{Done, Looked};
use serde_json::{Value, json};

/// Paying an exit with no internet: a token worth more, and its change.
#[path = "wallet_change.rs"]
mod change;

/// The most this wallet holds, in sat.
pub const CAP_SAT: u64 = 100_000;
/// The longest token read, as an exit reads it.
const MAX_TOKEN: usize = crate::shop::MAX_TOKEN;
/// How long anything asked of a mint may take: the library sets no limit
/// of its own on a request.
const MINT_TIME: Duration = Duration::from_secs(25);
/// The same for what is asked beside what the user waits for: what became
/// of an exchange that was cut off (three requests or four), and which coins
/// are spent (one for a hundred, which may take [`SPENT_TIME`]).
const ASIDE_TIME: Duration = if cfg!(test) { Duration::from_secs(2) } else { MINT_TIME };
const SPENT_TIME: Duration = Duration::from_secs(8);
/// A mint that did not say it in that time is asked again after this long:
/// what became of an exchange, and which coins are spent.
const EXCHANGE_LATER: Duration = Duration::from_secs(60);
const SPENT_LATER: Duration = Duration::from_secs(15 * 60);
/// Tokens out at once, at the most: one more is not made till one is
/// redeemed or taken back.
const OUT: usize = 64;
/// How long past its end a top-up is still asked about.
const DAY: u64 = 24 * 60 * 60;
/// The wallets (by their directory) and mints of which none of the coins
/// held is spent, as the mint said since the app started and since the
/// library last gave something up there ([`Purse::strike_spent`]).
static LOOKED_OVER: Mutex<Vec<(PathBuf, MintUrl)>> = Mutex::new(Vec::new());
/// How far that has come where it was given up on: it goes on from there.
static LOOKED: Mutex<Vec<((PathBuf, MintUrl), Looked)>> = Mutex::new(Vec::new());
/// One call at a time: the screen's calls run on threads of their own, and
/// a top-up minted twice at once, or a token taken back while it is sent,
/// is not what anyone asked for.
static ONE: Mutex<()> = Mutex::new(());

/// `token` as it leaves the wallet: without its coins' DLEQ proofs (NUT-12),
/// which carry the factor each was blinded with. Whoever saw the blinded
/// message, as an exit does that passed the wallet's change on to the mint,
/// could tell by it which purchase the coin came from. The mint, which
/// redeems the token, needs none of it.
fn bare(mut token: Token) -> Token {
    match &mut token {
        Token::TokenV3(token) => {
            for proof in token.token.iter_mut().flat_map(|of| &mut of.proofs) {
                proof.dleq = None;
            }
        }
        Token::TokenV4(token) => {
            for proof in token.token.iter_mut().flat_map(|of| &mut of.proofs) {
                proof.dleq = None;
            }
        }
    }
    token
}

/// The same of a token's text, as the purchase screen sends one that was
/// pasted, of whatever wallet. What this app cannot read is left as it is:
/// the exit says what it makes of it.
pub(crate) fn bare_text(text: &str) -> String {
    let text = text.trim();
    Token::from_str(text).map_or_else(|_| text.to_string(), |token| bare(token).to_string())
}

fn said(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn within<T, E: std::fmt::Display>(
    asked: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match tokio::time::timeout(MINT_TIME, asked).await {
        Ok(answer) => answer.map_err(said),
        Err(_) => Err("the mint did not answer in time".into()),
    }
}

/// Whether `e` is of a mint not heard: no answer at all, as against one
/// that refuses.
fn not_heard(e: &cdk::Error) -> bool {
    matches!(e, cdk::Error::HttpError(None, _) | cdk::Error::Timeout)
}

/// What is not asked before when, at the mints of a wallet: one that hangs
/// on it does not make every call wait.
static LATER: Mutex<Vec<(Later, Instant)>> = Mutex::new(Vec::new());
type Later = (Duration, (PathBuf, MintUrl));

/// Whether `what` is to be asked now.
fn is_due(what: &Later) -> bool {
    let mut later = LATER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    later.retain(|(_, till)| *till > Instant::now());
    !later.iter().any(|(put_off, _)| put_off == what)
}

/// `what` is not asked again before its time.
fn put_off(what: Later) {
    let till = Instant::now() + what.0;
    LATER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((what, till));
}

fn looked_over() -> std::sync::MutexGuard<'static, Vec<(PathBuf, MintUrl)>> {
    LOOKED_OVER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Twelve new words: a new wallet.
pub fn new_words() -> Result<String, String> {
    let mut entropy = [0u8; 16];
    getrandom::fill(&mut entropy).map_err(said)?;
    let words = bip39::Mnemonic::from_entropy(&entropy).map_err(said)?;
    Ok(words.to_string())
}

/// Words as they are kept: checked (the list, the checksum), in small
/// letters, one space between.
pub fn words_of(words: &str) -> Result<String, String> {
    let words = words
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let read = bip39::Mnemonic::parse_normalized(&words)
        .map_err(|e| format!("these are not a wallet's words: {e}"))?;
    Ok(read.to_string())
}

fn seed_of(words: &str) -> Result<[u8; 64], String> {
    let read = bip39::Mnemonic::parse_normalized(&words_of(words)?).map_err(said)?;
    Ok(read.to_seed(""))
}

/// A mint's address as the library writes it, or why it is none. Plain
/// HTTP only to this phone itself (a mint of the tests', reached over USB):
/// anywhere else, whoever sees the traffic sees the tokens.
fn mint_of(mint: &str) -> Result<MintUrl, String> {
    let url =
        MintUrl::from_str(mint.trim()).map_err(|e| format!("that is no mint's address: {e}"))?;
    let text = url.to_string();
    let here = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|h| {
            text.strip_prefix(h)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        });
    if !(text.starts_with("https://") || here) {
        return Err("a mint's address begins with https://".into());
    }
    Ok(url)
}

/// `mint` as this wallet writes it, one way for all that name one mint: an
/// error where the wallet takes none of its money (over plain HTTP).
#[cfg(feature = "sell")]
pub fn written(mint: &str) -> Result<String, String> {
    mint_of(mint).map(|url| url.to_string())
}

/// Proofs of `mint` set aside: their keyset was not listed there.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Aside {
    mint: String,
    proofs: Vec<cdk::nuts::Proof>,
}

/// A token given out: for whom, and how much.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Out {
    /// The library's name for it.
    pub id: String,
    pub mint: String,
    pub sat: u64,
    /// For a package at this exit, or (both `None`) for the user to take.
    pub npub: Option<String>,
    pub package: Option<String>,
    pub at: u64,
    /// When the exit it is for said it arrived: the purchase paid, or the
    /// channel locked. With no internet the mint cannot say so, and the
    /// exit's screen offers no more to send it again; it is struck off once
    /// the mint is reached and says it was redeemed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrived: Option<u64>,
    /// The private session it was made in ([`crate::session::tag`]), or
    /// none: it is given again in that one alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl Out {
    /// Whether it is for an exit, and was made under another key than that
    /// of `session` (none: the lasting one).
    fn of_another_key(&self, session: Option<&str>) -> bool {
        self.npub.is_some() && self.session.as_deref() != session
    }
}

/// What was given out and is not known to be redeemed.
pub struct Ledger {
    file: PathBuf,
}

impl Ledger {
    pub fn at(dir: &Path) -> Ledger {
        Ledger {
            file: dir.join("wallet-out.json"),
        }
    }

    pub fn read(&self) -> Vec<Out> {
        std::fs::read(&self.file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write(&self, outs: &[Out]) -> Result<(), String> {
        let new = self.file.with_extension("json.new");
        let mut f = std::fs::File::create(&new).map_err(said)?;
        f.write_all(&serde_json::to_vec(outs).map_err(said)?)
            .map_err(said)?;
        f.sync_all().map_err(said)?;
        std::fs::rename(&new, &self.file).map_err(said)
    }

    /// Write `out` down, before the token is made.
    pub fn add(&self, out: Out) -> Result<(), String> {
        let mut outs = self.read();
        outs.retain(|o| o.id != out.id);
        outs.push(out);
        self.write(&outs)
    }

    pub fn strike(&self, id: &str) -> Result<(), String> {
        let mut outs = self.read();
        let before = outs.len();
        outs.retain(|o| o.id != id);
        if outs.len() == before {
            return Ok(());
        }
        self.write(&outs)
    }

    pub fn get(&self, id: &str) -> Option<Out> {
        self.read().into_iter().find(|o| o.id == id)
    }

    /// The exit's word that `id` arrived, at `now`: kept as the first time.
    pub fn arrived(&self, id: &str, now: u64) -> Result<(), String> {
        let mut outs = self.read();
        let Some(out) = outs.iter_mut().find(|o| o.id == id) else {
            return Ok(());
        };
        if out.arrived.is_some() {
            return Ok(());
        }
        out.arrived = Some(now);
        self.write(&outs)
    }
}

/// The wallet in `dir`, of `words`.
pub struct Purse {
    dir: PathBuf,
    db: Arc<WalletSqliteDatabase>,
    seed: [u8; 64],
    ledger: Ledger,
    forgotten_file: PathBuf,
    unlisted_file: PathBuf,
    behind_file: PathBuf,
}

impl Purse {
    /// The wallet of `words` in `dir`. A store made for other words is set
    /// aside first (into `old-<its seed's name>-<now>/`): one seed's proofs
    /// are not another's, and the library counts what it derived per keyset,
    /// not per seed, so a new seed that went on from an old one's counts
    /// would not be found again from its own words.
    pub async fn open(dir: &Path, words: &str, now: u64) -> Result<Purse, String> {
        let seed = seed_of(words)?;
        std::fs::create_dir_all(dir).map_err(said)?;
        let named = dir.join("wallet-seed.id");
        let name = seed_name(&seed);
        match std::fs::read_to_string(&named) {
            Ok(was) if was.trim() == name => {}
            Ok(was) => set_aside(dir, &format!("old-{}-{now}", was.trim()))?,
            // A store of no name yet: one made before names were written
            // (none outside a test), or none at all.
            Err(_) => {}
        }
        write_file(&named, name.as_bytes())?;
        let db = WalletSqliteDatabase::new(&dir.join("wallet.sqlite"))
            .await
            .map_err(said)?;
        // Coins held while a channel's were picked, where the app stopped
        // before they were let go.
        db.release_proofs(&change::HELD.parse().map_err(said)?).await.map_err(said)?;
        let purse = Purse {
            dir: dir.to_path_buf(),
            db: Arc::new(db),
            seed,
            ledger: Ledger::at(dir),
            forgotten_file: dir.join("wallet-forgotten.json"),
            unlisted_file: dir.join("wallet-unlisted.json"),
            behind_file: dir.join("wallet-behind.json"),
        };
        // And while a token was being made.
        for mint in purse.mints().await? {
            fips_exit_coins::let_go(&purse.at(&mint)?).await.map_err(said)?;
        }
        Ok(purse)
    }

    fn at(&self, mint: &MintUrl) -> Result<Wallet, String> {
        Wallet::new(
            &mint.to_string(),
            CurrencyUnit::Sat,
            self.db.clone(),
            self.seed,
            None,
        )
        .map_err(said)
    }

    /// [`Purse::recover`] at `mint` alone, where the wallet knows it: how
    /// much came in there then. Not what it held back and holds again, nor
    /// less for what was struck off. An error where the mint is not heard,
    /// or a token the wallet was taking in is still not known to have come.
    async fn finish(&self, mint: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        if !self.mints().await?.contains(&mint) {
            return Ok(json!({ "sat": 0 }));
        }
        let wallet = self.at(&mint)?;
        let holds = async || {
            let held = wallet.total_balance().await.map_err(said)?.to_u64();
            Ok::<_, String>(held.saturating_add(wallet.total_reserved_balance().await.map_err(said)?.to_u64()))
        };
        let (before, mut done) = (holds().await?, Done::default());
        let heard = self.recover_heard(&wallet, &mut done).await.map_err(|(why, _)| why)?;
        let left = self.db.get_incomplete_sagas().await.map_err(said)?;
        let receiving = |saga: &WalletSaga| saga.mint_url == mint && matches!(saga.state, WalletSagaState::Receive(_));
        if !heard || left.iter().any(receiving) {
            return Err("the mint did not say what became of a token taken in before".into());
        }
        let after = holds().await?.saturating_add(done.fee).saturating_add(done.struck);
        Ok(json!({ "sat": after.saturating_sub(before) }))
    }

    /// Finish, or undo, what was cut off at `wallet`'s mint: a request given
    /// up on after [`MINT_TIME`] is, to the library, a crash, and this is its
    /// way back from one. Before anything else is done there.
    async fn recover(&self, wallet: &Wallet) -> Result<(), String> {
        self.recover_heard(wallet, &mut Done::default()).await.map(|_| ()).map_err(|(why, _)| why)
    }

    /// The same, and whether the mint answered when asked for its keysets:
    /// `false` only where it gave no answer at all. What was cut off failing
    /// to be finished is an error, with whether that was for no answer.
    /// Coins it was exchanging and did not say the end of stay held back
    /// ([`fips_exit_coins::held_back`]): the others are spent meanwhile. What
    /// the exchanges took, and what was struck off, comes to `done`.
    async fn recover_heard(&self, wallet: &Wallet, done: &mut Done) -> Result<bool, (String, bool)> {
        // One that hangs on that is left with what it holds back, for now.
        let exchanges = (EXCHANGE_LATER, self.looked_at(wallet));
        if is_due(&exchanges) {
            let finish = fips_exit_coins::finish(wallet, &self.seed, done);
            let asked = Instant::now();
            let finished = tokio::time::timeout(ASIDE_TIME, finish).await.unwrap_or(Ok(false));
            // Also where another one failed after it.
            self.note_behind(wallet, done);
            let all = finished.map_err(|e| (format!("{e} (finishing an exchange)"), not_heard(&e)))?;
            if !all && asked.elapsed() >= SPENT_TIME.min(ASIDE_TIME) {
                put_off(exchanges);
            }
        }
        let finished = async {
            // What it gives up is held again: spent coins with it, perhaps,
            // also where it does not come to its end.
            if fips_exit_coins::may_give_back(wallet).await? {
                looked_over().retain(|over| *over != self.looked_at(wallet));
                self.looked(wallet);
            }
            fips_exit_coins::recover(wallet).await
        };
        match tokio::time::timeout(MINT_TIME, finished).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err((format!("{e} (finishing what was cut off there)"), not_heard(&e))),
            Err(_) => {
                return Err(("the mint did not answer in time (finishing what was cut off there)".into(), true));
            }
        }
        let listed = match self.listed(wallet).await {
            Ok(listed) => listed,
            Err((why, unheard)) => {
                tracing::warn!("proofs of keysets {} does not list not looked for: {why}", wallet.mint_url);
                return Ok(!unheard);
            }
        };
        self.strike_spent(wallet, done).await;
        // Change of a token paid with no internet, whose answer did not come:
        // the mint gives its signatures again.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if let Err(why) = self.change_found(wallet, now).await {
            tracing::warn!("change to come at {} not looked for: {why}", wallet.mint_url);
        }
        // Not in the way of what is asked: what is held stays as it is, this
        // time.
        if let Err(why) = self.set_aside_unlisted(wallet, &listed).await {
            tracing::warn!("proofs of keysets {} does not list not looked for: {why}", wallet.mint_url);
        }
        Ok(true)
    }

    /// The mints at which the wallet knows less than its words were used for
    /// (on another phone, or before), as an exchange there showed. It says so
    /// until the rest is found ([`Purse::restore`]), which it does not do by
    /// itself: that takes long, and is not for a payment to wait for.
    fn behind(&self) -> Vec<String> {
        let kept = std::fs::read(&self.behind_file).unwrap_or_default();
        serde_json::from_slice(&kept).unwrap_or_default()
    }

    /// Write down that `wallet` is that, where `done` says so: the exchange
    /// that showed it is over, and nothing says it again.
    fn note_behind(&self, wallet: &Wallet, done: &Done) {
        if done.behind {
            self.set_behind(wallet, true);
        }
    }

    fn set_behind(&self, wallet: &Wallet, is: bool) {
        let (mut behind, mint) = (self.behind(), wallet.mint_url.to_string());
        if behind.contains(&mint) == is {
            return;
        }
        match is {
            true => behind.push(mint),
            false => behind.retain(|behind| *behind != mint),
        }
        let kept = serde_json::to_vec(&behind).map_err(said);
        if let Err(e) = kept.and_then(|kept| write_file(&self.behind_file, &kept)) {
            tracing::warn!("{} is not written: {e}", self.behind_file.display());
        }
    }

    /// Strike off the coins `wallet` counts as its own that its mint calls
    /// spent, where it did not say so since the app started, or since the
    /// library last gave something up: an earlier version left such behind,
    /// where it had coins exchanged inside a token ([`fips_exit_coins`]), and
    /// a token with one in it is refused whole. Where the mint does not say,
    /// that is in the way of nothing, and it is asked again later.
    async fn strike_spent(&self, wallet: &Wallet, done: &mut Done) {
        let this = self.looked_at(wallet);
        let spent = (SPENT_LATER, this.clone());
        if looked_over().contains(&this) || !is_due(&spent) {
            return;
        }
        let mut looked = self.looked(wallet);
        let strike = fips_exit_coins::strike_spent(wallet, SPENT_TIME, &mut looked);
        let all = tokio::time::timeout(ASIDE_TIME, strike).await.unwrap_or(Err(cdk::Error::Timeout));
        let sat = std::mem::take(&mut looked.struck);
        if sat > 0 {
            tracing::warn!("{sat} sat counted as held at {} are spent, and struck off", wallet.mint_url);
        }
        done.struck = done.struck.saturating_add(sat);
        match all {
            Ok(()) => looked_over().push(this),
            Err(e) => {
                tracing::warn!("{} does not say which coins are spent: {e}", wallet.mint_url);
                LOOKED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((this, looked));
                put_off(spent);
            }
        }
    }

    /// What is kept of `wallet` in [`LOOKED`], and is there no more.
    fn looked(&self, wallet: &Wallet) -> Looked {
        let this = self.looked_at(wallet);
        let mut all = LOOKED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let at = all.iter().position(|(of, _)| *of == this);
        at.map(|at| all.swap_remove(at).1).unwrap_or_default()
    }

    /// `wallet`'s name in [`LOOKED_OVER`] and [`LATER`].
    fn looked_at(&self, wallet: &Wallet) -> (PathBuf, MintUrl) {
        (self.dir.clone(), wallet.mint_url.clone())
    }

    /// The keysets `wallet`'s mint lists, asked of the mint itself: the
    /// library's own list keeps every keyset it ever learnt, listed by the
    /// mint now or not. Where it is not had, whether the mint gave no answer.
    async fn listed(&self, wallet: &Wallet) -> Result<Vec<Id>, (String, bool)> {
        use cdk::wallet::MintConnector;
        let client = cdk::wallet::HttpClient::new(wallet.mint_url.clone(), None);
        match tokio::time::timeout(MINT_TIME, client.get_mint_keysets()).await {
            Ok(Ok(listed)) => Ok(listed.keysets.iter().map(|keyset| keyset.id).collect()),
            Ok(Err(e)) => Err((format!("{e} (asked for its keysets)"), not_heard(&e))),
            Err(_) => Err(("the mint did not answer in time (asked for its keysets)".into(), true)),
        }
    }

    /// Proofs of a keyset the mint does not list are no use there: a token
    /// with one in it is refused, whatever else is in it, and so is a swap.
    /// A mint lists every keyset it ever signed with, so it has lost that
    /// one, or lists it no more for a while. They are taken out of what the
    /// wallet spends, into `wallet-unlisted.json`, not thrown away; and put
    /// back once the mint lists their keyset again. What is set aside now,
    /// in sat.
    async fn set_aside_unlisted(&self, wallet: &Wallet, listed: &[Id]) -> Result<u64, String> {
        if listed.is_empty() {
            return Ok(0);
        }
        // Nor is one it does not list active: new proofs are not asked of it.
        let known = self.db.get_mint_keysets(wallet.mint_url.clone()).await.map_err(said)?.unwrap_or_default();
        let gone: Vec<_> = known
            .into_iter()
            .filter(|keyset| keyset.active && !listed.contains(&keyset.id))
            .map(|mut keyset| {
                keyset.active = false;
                keyset
            })
            .collect();
        if !gone.is_empty() {
            self.db.add_mint_keysets(wallet.mint_url.clone(), gone).await.map_err(said)?;
        }
        let mint = wallet.mint_url.to_string();
        let mut aside = self.aside()?;
        // Back, those whose keyset the mint lists again: in the store first,
        // then out of the file.
        let mut back = vec![];
        for entry in aside.iter_mut().filter(|entry| entry.mint == mint) {
            let (listed_again, still): (Vec<_>, Vec<_>) =
                entry.proofs.drain(..).partition(|proof| listed.contains(&proof.keyset_id));
            entry.proofs = still;
            back.extend(listed_again);
        }
        if !back.is_empty() {
            let infos = back
                .iter()
                .map(|proof| ProofInfo::new(proof.clone(), wallet.mint_url.clone(), ProofState::Unspent, CurrencyUnit::Sat))
                .collect::<Result<Vec<_>, _>>()
                .map_err(said)?;
            self.db.update_proofs(infos, vec![]).await.map_err(said)?;
            aside.retain(|entry| !entry.proofs.is_empty());
            self.write_aside(&aside)?;
            tracing::info!("{} proofs of {mint} put back: it lists their keyset again", back.len());
        }
        let held = self
            .db
            .get_proofs(Some(wallet.mint_url.clone()), Some(CurrencyUnit::Sat), Some(vec![ProofState::Unspent]), None)
            .await
            .map_err(said)?;
        let unlisted: Vec<_> = held.into_iter().filter(|info| !listed.contains(&info.proof.keyset_id)).collect();
        if unlisted.is_empty() {
            return Ok(0);
        }
        let sat = unlisted.iter().map(|info| info.proof.amount.to_u64()).sum();
        // Some may be there already: a restore finds them again.
        let there: Vec<_> = aside.iter().flat_map(|entry| entry.proofs.iter().map(|proof| proof.secret.clone())).collect();
        let proofs: Vec<_> =
            unlisted.iter().map(|info| info.proof.clone()).filter(|proof| !there.contains(&proof.secret)).collect();
        if !proofs.is_empty() {
            aside.push(Aside { mint: mint.clone(), proofs });
        }
        // Written down first: the store forgets them only then.
        self.write_aside(&aside)?;
        let ys = unlisted.iter().map(|info| info.y).collect();
        self.db.update_proofs(vec![], ys).await.map_err(said)?;
        tracing::warn!("{sat} sat of keysets {mint} does not list set aside");
        Ok(sat)
    }

    /// What is set aside. A file that cannot be read is not taken for none:
    /// it may be the only copy of what is in it.
    fn aside(&self) -> Result<Vec<Aside>, String> {
        match std::fs::read(&self.unlisted_file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                format!("{} cannot be read ({e}): nothing more is set aside, and it is left as it is", self.unlisted_file.display())
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(format!("{}: {e}", self.unlisted_file.display())),
        }
    }

    fn write_aside(&self, aside: &[Aside]) -> Result<(), String> {
        write_file(&self.unlisted_file, &serde_json::to_vec(aside).map_err(said)?)
    }

    /// What is set aside, as [`Purse::set_aside_unlisted`] did, in sat.
    fn unlisted(&self) -> u64 {
        self.aside()
            .unwrap_or_default()
            .iter()
            .flat_map(|entry| entry.proofs.iter())
            .map(|proof| proof.amount.to_u64())
            .sum()
    }

    /// Mint what was paid for and not minted: a top-up whose screen was
    /// left, or forgotten, or replaced. Quotes a day past their end are not
    /// asked about any more (each one asked about tells the mint it is this
    /// wallet's).
    async fn mint_paid(&self, wallet: &Wallet, now: u64) -> Result<u64, String> {
        let mut minted = 0;
        for quote in wallet.get_unissued_mint_quotes().await.map_err(said)? {
            if quote.expiry > 0 && quote.expiry.saturating_add(DAY) < now {
                continue;
            }
            let state = within(wallet.check_mint_quote_status(&quote.id)).await?;
            if state.state == MintQuoteState::Paid {
                let proofs = within(wallet.mint(&quote.id, SplitTarget::default(), None)).await?;
                minted += proofs.iter().map(|p| p.amount.to_u64()).sum::<u64>();
            }
        }
        Ok(minted)
    }

    /// The mints this wallet has been at.
    async fn mints(&self) -> Result<Vec<MintUrl>, String> {
        Ok(self
            .db
            .get_mints()
            .await
            .map_err(said)?
            .into_keys()
            .collect())
    }

    /// What it holds, at each mint.
    async fn held(&self) -> Result<BTreeMap<String, u64>, String> {
        let mut held = BTreeMap::new();
        for mint in self.mints().await? {
            let sat = self
                .at(&mint)?
                .total_balance()
                .await
                .map_err(said)?
                .to_u64();
            held.insert(mint.to_string(), sat);
        }
        Ok(held)
    }

    /// What is this wallet's, or may be again: what it holds, and holds back
    /// while a mint exchanges it, the tokens it gave out that may come back,
    /// and the top-ups asked for that may yet be paid.
    async fn committed(&self) -> Result<u64, String> {
        let mut sum: u64 = self.held().await?.values().sum();
        sum = sum.saturating_add(self.ledger.read().iter().map(|o| o.sat).sum());
        let forgotten = self.forgotten();
        for mint in self.mints().await? {
            let wallet = self.at(&mint)?;
            sum = sum.saturating_add(fips_exit_coins::held_back(&wallet).await.map_err(said)?);
            for quote in wallet
                .get_active_mint_quotes()
                .await
                .map_err(said)?
            {
                if !forgotten.contains(&quote.id) {
                    sum = sum.saturating_add(quote.amount.map_or(0, |a| a.to_u64()));
                }
            }
        }
        Ok(sum)
    }

    /// The top-ups the user said they will not pay: not counted under the
    /// cap. The wallet still mints one that is paid even so.
    fn forgotten(&self) -> Vec<String> {
        std::fs::read(&self.forgotten_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Forget top-up `quote` at `mint`, where it is not paid: it counts under
    /// the cap no more.
    pub async fn forget_top_up(&self, mint: &str, quote: &str) -> Result<Value, String> {
        let wallet = self.at(&mint_of(mint)?)?;
        let now = within(wallet.check_mint_quote_status(quote)).await?;
        if now.state != MintQuoteState::Unpaid {
            return Ok(json!({ "forgotten": false }));
        }
        let active: Vec<String> = wallet
            .get_active_mint_quotes()
            .await
            .map_err(said)?
            .into_iter()
            .map(|q| q.id)
            .collect();
        // Those still open, and this one: the list stays as short as that.
        let mut forgotten: Vec<String> = self
            .forgotten()
            .into_iter()
            .filter(|q| active.contains(q))
            .collect();
        if !forgotten.iter().any(|q| q == quote) {
            forgotten.push(quote.to_string());
        }
        write_file(
            &self.forgotten_file,
            &serde_json::to_vec(&forgotten).map_err(said)?,
        )?;
        Ok(json!({ "forgotten": true }))
    }

    /// Refused where `more` would take the wallet above [`CAP_SAT`], with
    /// all that may be its counted.
    async fn under_cap(&self, more: u64) -> Result<(), String> {
        let has = self.committed().await?;
        if has.saturating_add(more) > CAP_SAT {
            return Err(format!(
                "this wallet holds {CAP_SAT} sat at the most, and has {has} (with tokens out and invoices open): \
                 {more} more would be too much"
            ));
        }
        Ok(())
    }

    /// Learn the mint, and keep it among this wallet's.
    async fn meet(&self, mint: &MintUrl) -> Result<Wallet, String> {
        let wallet = self.at(mint)?;
        let info = within(wallet.fetch_mint_info()).await?;
        self.db.add_mint(mint.clone(), info).await.map_err(said)?;
        Ok(wallet)
    }

    /// What it holds, and what it gave out that is not known to be redeemed;
    /// and of it, what is at `these` mints. Each mint is asked first to finish
    /// what was cut off and to mint what was paid; one not heard is named, or
    /// that did not say what became of coins it was exchanging: those are in
    /// none of the sums.
    pub async fn balance(&self, these: &[String], now: u64) -> Result<Value, String> {
        let mut unheard = vec![];
        let mut minted = 0;
        for mint in self.mints().await? {
            let wallet = self.at(&mint)?;
            let caught = async {
                self.recover(&wallet).await?;
                self.mint_paid(&wallet, now).await
            };
            match caught.await {
                Ok(sat) => {
                    minted += sat;
                    if fips_exit_coins::held_back(&wallet).await.map_err(said)? > 0 {
                        unheard.push(mint.to_string());
                    }
                }
                Err(_) => unheard.push(mint.to_string()),
            }
        }
        // What the library has nothing of any more was redeemed (a mint
        // reached just now said so, finishing what was cut off), or taken
        // back: it is out no more, as asking about it would say.
        for out in self.ledger.read() {
            if matches!(self.kept(&out.id).await, Ok(Kept::Gone)) {
                self.ledger.strike(&out.id)?;
            }
        }
        let held = self.held().await?;
        let total: u64 = held.values().sum();
        let these: Vec<String> = these
            .iter()
            .filter_map(|m| mint_of(m).ok())
            .map(|m| m.to_string())
            .collect();
        let at_these: u64 = held
            .iter()
            .filter(|(mint, _)| these.contains(mint))
            .map(|(_, sat)| sat)
            .sum();
        let mints: Vec<Value> = held
            .iter()
            .map(|(mint, sat)| json!({ "mint": mint, "sat": sat }))
            .collect();
        Ok(json!({
            "mints": mints,
            "total": total,
            "at_these": at_these,
            "cap": CAP_SAT,
            "out": self.ledger.read(),
            "minted": minted,
            "unheard": unheard,
            "behind": self.behind(),
            "unlisted": self.unlisted(),
        }))
    }

    /// An invoice for `sat`, from `mint`: what it pays, the mint makes into
    /// money here ([`Purse::top_up_state`], or the next [`Purse::balance`]).
    pub async fn top_up(&self, mint: &str, sat: u64) -> Result<Value, String> {
        if sat == 0 {
            return Err("how much?".into());
        }
        let mint = mint_of(mint)?;
        self.under_cap(sat).await?;
        let wallet = self.meet(&mint).await?;
        let bolt11 = PaymentMethod::Known(KnownMethod::Bolt11);
        let quote = within(wallet.mint_quote(bolt11, Some(Amount::from(sat)), None, None)).await?;
        match crate::shop::invoice_sat(&quote.request) {
            Some(asked) if asked == sat => {}
            _ => return Err(format!("the mint's invoice is not for {sat} sat")),
        }
        let link = format!("lightning:{}", quote.request);
        Ok(json!({
            "mint": mint.to_string(),
            "quote": quote.id,
            "sat": sat,
            "request": quote.request,
            "link": link,
            "qr": crate::shop::qr(&link.to_ascii_uppercase()),
            "expires": (quote.expiry > 0).then_some(quote.expiry),
        }))
    }

    /// What became of top-up `quote` at `mint`: paid, it is minted here.
    /// `minted`: by this call; `issued`: before, as the mint says, and
    /// `here` where this wallet's own record has it too ([`Purse::balance`]
    /// mints what was paid, and may be first).
    pub async fn top_up_state(&self, mint: &str, quote: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        let wallet = self.at(&mint)?;
        // A mint cut off before is finished first, so that what the mint
        // issued then is here before it is said to be.
        self.recover(&wallet).await?;
        let now = within(wallet.check_mint_quote_status(quote)).await?;
        Ok(match now.state {
            MintQuoteState::Unpaid => json!({ "state": "waiting" }),
            MintQuoteState::Issued => {
                let had = wallet.list_transactions(Some(TransactionDirection::Incoming)).await.map_err(said)?;
                let here = had.iter().any(|t| t.quote_id.as_deref() == Some(quote));
                json!({ "state": "issued", "sat": now.amount_issued.to_u64(), "here": here })
            }
            MintQuoteState::Paid => {
                let proofs = within(wallet.mint(quote, SplitTarget::default(), None)).await?;
                let sat = proofs.iter().map(|p| p.amount.to_u64()).sum::<u64>();
                json!({ "state": "minted", "sat": sat })
            }
        })
    }

    /// Make a token of `sat` at the first of `mints` that has it, its fee to
    /// redeem it included, for a package at an exit or for the user. It is
    /// written down before it is made.
    pub async fn send(
        &self,
        mints: &[String],
        sat: u64,
        npub: Option<&str>,
        package: Option<&str>,
        now: u64,
    ) -> Result<Value, String> {
        self.send_heard(mints, sat, npub, package, now, None, false).await.map_err(|(why, _)| why)
    }

    /// The same, and where no token was made, whether that was for the mint
    /// not heard: where it may be paid with change, with no mint
    /// ([`Purse::send_offline`]). `exact`: of coins that are there as they
    /// are needed, or not at all (`unsplit`, where a mint could split some).
    #[allow(clippy::too_many_arguments)]
    async fn send_heard(
        &self,
        mints: &[String],
        sat: u64,
        npub: Option<&str>,
        package: Option<&str>,
        now: u64,
        session: Option<&str>,
        exact: bool,
    ) -> Result<Value, (String, bool)> {
        let mut unheard = false;
        let done = self.send_at(mints, sat, npub, package, now, session, exact, &mut unheard).await;
        done.map_err(|why| (why, unheard))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_at(
        &self,
        mints: &[String],
        sat: u64,
        npub: Option<&str>,
        package: Option<&str>,
        now: u64,
        session: Option<&str>,
        exact: bool,
        unheard: &mut bool,
    ) -> Result<Value, String> {
        if sat == 0 {
            return Err("how much?".into());
        }
        // What is written down is how a token is found again: none is made
        // that could not be.
        if self.ledger.read().len() >= OUT {
            return Err(format!(
                "{OUT} tokens are out and not known to be redeemed: take some back, or ask whether they were, first"
            ));
        }
        let held = self.held().await?;
        let mut why = format!("this wallet has no {sat} sat at a mint asked for");
        let mut unsplit = false;
        let before = if exact { self.coins_known().await? } else { HashSet::new() };
        for mint in mints {
            let Ok(url) = mint_of(mint) else { continue };
            let wallet = self.at(&url)?;
            // What an exchange holds back may be there again once the mint
            // is asked.
            let back = fips_exit_coins::held_back(&wallet).await.map_err(said)?;
            if held.get(&url.to_string()).is_none_or(|has| has.saturating_add(back) < sat) {
                continue;
            }
            // What was cut off there is finished first, at the mint: where it
            // does not answer, nothing more is asked of it, and no coins are
            // set aside for a swap it is not heard on.
            match self.recover_heard(&wallet, &mut Done::default()).await {
                Ok(true) => {}
                Ok(false) => {
                    *unheard = true;
                    why = format!("{url} does not answer");
                    continue;
                }
                Err((e, true)) => {
                    *unheard = true;
                    why = e;
                    continue;
                }
                // Another mint may have the coins as they are.
                Err((e, false)) if exact => {
                    why = e;
                    continue;
                }
                Err((e, false)) => return Err(e),
            }
            // Looked at only now: what was finished there, or found spent,
            // may have changed which coins there are.
            if exact {
                let coins = wallet.get_unspent_proofs().await.map_err(said)?;
                if coins.ys().map_err(said)?.iter().any(|y| !before.contains(y)) {
                    // Paid with now, it could tell whom it gave them to.
                    why = format!("{url} gave this wallet coins only just now: wait ten minutes before you pay");
                    continue;
                }
                match self.fits_at(&wallet, sat).await {
                    Ok(true) => {}
                    Ok(false) => {
                        // Not where they are too few by now: found spent, or
                        // held back.
                        unsplit |= coins.total_amount().map_err(said)?.to_u64() >= sat;
                        continue;
                    }
                    Err((e, silent)) => {
                        *unheard |= silent;
                        why = e;
                        continue;
                    }
                }
            }
            let mut done = Done::default();
            let token = fips_exit_coins::token(&wallet, &self.seed, sat, &mut done);
            let made = tokio::time::timeout(MINT_TIME, token).await;
            self.note_behind(&wallet, &done);
            let prepared = match made {
                Ok(Ok(prepared)) => prepared,
                Ok(Err(e)) => {
                    *unheard |= not_heard(&e);
                    // Said where it is asked to pay: it fails again there.
                    why = match done.behind {
                        true => format!(
                            "this wallet may have more at {url} than it knows of, and cannot pay there before: \
                             open the wallet, and use Restore at a mint ({e})"
                        ),
                        false => said(e),
                    };
                    continue;
                }
                Err(_) => {
                    *unheard = true;
                    why = "the mint did not answer in time".into();
                    continue;
                }
            };
            let id = prepared.operation_id().to_string();
            let out = Out {
                id: id.clone(),
                mint: url.to_string(),
                sat,
                npub: npub.map(str::to_string),
                package: package.map(str::to_string),
                at: now,
                arrived: None,
                session: session.map(str::to_string),
            };
            if let Err(e) = self.ledger.add(out) {
                let _ = prepared.cancel().await;
                return Err(format!(
                    "what is given out could not be written down, so nothing is: {e}"
                ));
            }
            let token = match tokio::time::timeout(MINT_TIME, prepared.confirm(None)).await {
                Ok(Ok(token)) => bare(token).to_string(),
                // Cut off: the library finishes or undoes it when this mint
                // is next asked ([`Purse::recover`]); it stays written down
                // till then.
                Ok(Err(e)) => {
                    *unheard |= not_heard(&e);
                    return Err(format!("the token was not made: {e}"));
                }
                Err(_) => {
                    *unheard = true;
                    return Err("the token was not made: the mint did not answer in time".into());
                }
            };
            return Ok(json!({ "id": id, "mint": url.to_string(), "sat": sat, "token": token }));
        }
        if unsplit {
            let why = "the mint would have to split this wallet's coins for it";
            return Ok(json!({ "error": why, "unsplit": true }));
        }
        Err(why)
    }

    /// Where the library is with the token given out as `id`.
    async fn kept(&self, id: &str) -> Result<Kept, String> {
        let Ok(name) = id.parse() else {
            return Err("no token's name".into());
        };
        let saga = self.db.get_saga(&name).await.map_err(said)?;
        Ok(match saga.map(|s| (s.state, s.data)) {
            None => Kept::Gone,
            Some((
                WalletSagaState::Send(SendSagaState::TokenCreated),
                OperationData::Send(data),
            )) => match data.token {
                Some(token) => Kept::Out(token),
                None => Kept::UnderWay,
            },
            Some(_) => Kept::UnderWay,
        })
    }

    /// The token given out as `id`, while the library keeps it, and what
    /// the purchase screen knew a purchase with it by in an app up to
    /// 0.22.0, which gave it out as the library has it. In the `session` it
    /// was made in alone (none is one, too): the exit it was for may have
    /// seen its coins, and would know them again under another key. One for
    /// no exit is the user's to give to whom they like.
    pub async fn token(&self, id: &str, session: Option<&str>) -> Result<Option<(String, String)>, String> {
        if let Some(out) = self.ledger.get(id)
            && out.of_another_key(session)
        {
            return Err(
                "this token was made under another key, which its coins would give away: take it back into the \
                 wallet, and pay with a new one"
                    .into(),
            );
        }
        Ok(match self.kept(id).await? {
            Kept::Out(token) => Some((bare_text(&token), crate::tokens::token_id(&token))),
            Kept::Gone | Kept::UnderWay => None,
        })
    }

    /// The written-down token `id`, and its mint's wallet, with what was cut
    /// off there finished first.
    async fn out_at(&self, id: &str) -> Result<(Out, Wallet), String> {
        let out = self
            .ledger
            .get(id)
            .ok_or("no such token was given out here")?;
        let wallet = self.at(&mint_of(&out.mint)?)?;
        self.recover(&wallet).await?;
        Ok((out, wallet))
    }

    /// Ask the mint whether token `id` was redeemed: if so, it is struck off.
    /// `arrived`: the exit it was for said it arrived, which is written down
    /// first, as it holds where the mint cannot be asked.
    pub async fn settled(&self, id: &str, arrived: bool, now: u64) -> Result<Value, String> {
        if arrived {
            self.ledger.arrived(id, now)?;
        }
        let (_, wallet) = self.out_at(id).await?;
        let state = match self.kept(id).await? {
            // The library has nothing of it any more: it was redeemed, and
            // the library knows, or it was taken back.
            Kept::Gone => "gone",
            Kept::UnderWay => "under-way",
            Kept::Out(_) => {
                let name = id.parse().map_err(said)?;
                match within(wallet.check_send_status(name)).await? {
                    true => "redeemed",
                    false => "out",
                }
            }
        };
        if ["gone", "redeemed"].contains(&state) {
            self.ledger.strike(id)?;
        }
        Ok(json!({ "state": state }))
    }

    /// Take token `id` back into the wallet, where nobody redeemed it yet.
    pub async fn take_back(&self, id: &str) -> Result<Value, String> {
        let (_, wallet) = self.out_at(id).await?;
        match self.kept(id).await? {
            Kept::Gone => {
                self.ledger.strike(id)?;
                return Err(
                    "nothing of it is out any more: it was redeemed, or taken back before".into(),
                );
            }
            Kept::UnderWay => {
                return Err("the wallet is still at work on it: ask again in a moment".into());
            }
            Kept::Out(_) => {}
        }
        let name = id.parse().map_err(said)?;
        if within(wallet.check_send_status(name)).await? {
            self.ledger.strike(id)?;
            return Err("it was redeemed already: it is not this wallet's any more".into());
        }
        // Cut off, it stays written down: the library finishes taking it
        // back, or not, when the mint is next asked.
        let back = within(wallet.revoke_send(name)).await?.to_u64();
        self.ledger.strike(id)?;
        // Nobody swapped it: no change is to come of it.
        self.change_not_to_come(id)?;
        Ok(json!({ "sat": back }))
    }

    /// Receive `token`, of a mint this wallet then has. `home`: it is this
    /// wallet's own coming back (what was left of a channel), and is taken
    /// whatever the cap: refused, it would be stranded.
    pub async fn receive(&self, token: &str, home: bool) -> Result<Value, String> {
        let token = token.trim();
        if token.len() > MAX_TOKEN {
            return Err("the token is longer than this wallet reads".into());
        }
        let read = Token::from_str(token).map_err(|e| format!("that is no Cashu token: {e}"))?;
        let sat = read.value().map_err(said)?.to_u64();
        if read.unit().is_some_and(|unit| unit != CurrencyUnit::Sat) {
            return Err("this wallet holds sat only".into());
        }
        let mint = mint_of(&read.mint_url().map_err(said)?.to_string())?;
        if !home {
            self.under_cap(sat).await?;
        }
        // The mint is the token's word, and anyone can paste a token: every
        // balance asks each of the wallet's mints, under the one lock, for up
        // to MINT_TIME. One a token was taken at is the wallet's from then
        // on, and so is one where it may have been: a swap the mint did not
        // answer is finished there, at the next balance, as anything cut off
        // is. Any other that a receive fails at, the wallet did not have
        // before, is taken out again. It is written down before the receive,
        // not after: a token taken is then never left at a mint the wallet
        // does not ask, whatever fails next.
        let known = self.mints().await?.contains(&mint);
        if !known {
            self.db.add_mint(mint.clone(), None).await.map_err(said)?;
        }
        // Nothing cut off before is in the way of receiving: what was is
        // finished when something is next spent there.
        let wallet = self.at(&mint)?;
        match within(wallet.receive(token, ReceiveOptions::default())).await {
            Ok(got) => Ok(json!({ "sat": got.to_u64(), "mint": mint.to_string() })),
            Err(why) => {
                let keep = known || home || self.anything_at(&mint).await.unwrap_or(true);
                if !keep && let Err(e) = self.db.remove_mint(mint.clone()).await {
                    tracing::warn!("{mint} not taken off the wallet's mints: {e}");
                }
                Err(why)
            }
        }
    }

    /// Whether the store has anything at `mint` that is, or may yet be, this
    /// wallet's: proofs in any state, an operation not finished, a top-up.
    async fn anything_at(&self, mint: &MintUrl) -> Result<bool, String> {
        let proofs = self
            .db
            .get_proofs(Some(mint.clone()), None, None, None)
            .await
            .map_err(said)?;
        let sagas = self.db.get_incomplete_sagas().await.map_err(said)?;
        let quotes = self.db.get_mint_quotes().await.map_err(said)?;
        Ok(!proofs.is_empty()
            || sagas.iter().any(|saga| &saga.mint_url == mint)
            || quotes.iter().any(|quote| &quote.mint_url == mint))
    }

    /// Find again, from the words, what this wallet has at `mint` (NUT-09):
    /// after the words were entered on a new phone. The wallet says that
    /// there may be more ([`Purse::behind`]) till that is done, also where
    /// it is stopped.
    pub async fn restore(&self, mint: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        let wallet = self.meet(&mint).await?;
        self.recover(&wallet).await?;
        let was_behind = self.behind().contains(&wallet.mint_url.to_string());
        self.set_behind(&wallet, true);
        // Where a library's restore put coins too far on is not looked: only
        // builds that were no release did that here.
        let sums = match fips_exit_coins::restore(&wallet, &self.seed, MINT_TIME * 8).await {
            Ok((sums, _)) => sums,
            Err(e) => {
                // A mint that cannot do that has no more to give.
                let cannot = matches!(e, cdk::Error::HttpError(Some(404 | 405 | 501), _));
                self.set_behind(&wallet, was_behind || !cannot);
                return Err(said(e));
            }
        };
        // What the mint is still at work on may be the wallet's again: then
        // it is to be asked once more.
        self.set_behind(&wallet, sums.pending.to_u64() > 0);
        Ok(json!({
            "unspent": sums.unspent.to_u64(),
            "spent": sums.spent.to_u64(),
            "pending": sums.pending.to_u64(),
        }))
    }
}

/// The sums up to this are made ready to be paid exactly ([`Purse::split`]).
const READY: u64 = 8191;

/// Up to which sum every whole one can be made of coins of `amounts`.
fn reach(mut amounts: Vec<u64>) -> u64 {
    amounts.sort_unstable();
    amounts.into_iter().fold(0, |sum, next| if next <= sum + 1 { sum + next } else { sum })
}

/// The largest sum one under a power of two that `held` coins' worth pays
/// for: made of one coin of each power under it, it makes every smaller one.
fn ladder(held: u64) -> u64 {
    let room = held.min(READY);
    (1..=13).map(|k| (1u64 << k) - 1).take_while(|sum| *sum <= room).last().unwrap_or(0)
}

/// How many coins a token is made of at the most (`fips_exit_coins`): more
/// are exchanged for fewer.
const PIECES: usize = 64;

/// A coin: its sat, its keyset's fee for a thousand, and whether the mint
/// still signs with that keyset.
type Coin = (u64, u64, bool);

/// Whether coins of `coins` are worth `sat` once redeemed, and no more than coins the mint
/// would give for it, at the `fee` it takes for those: with a fee, not every
/// sum can be made to the sat. As `fips_exit_coins` finds them (`fitting`),
/// or it would exchange some after all: the largest that fits first, of all,
/// or of those the mint still signs.
fn fits(coins: &[Coin], fee: u64, sat: u64) -> bool {
    let mut coins = coins.to_vec();
    coins.sort_unstable_by_key(|(sat, fee, active)| (std::cmp::Reverse(*sat), *active, *fee));
    let of = |cost: u64| sat.saturating_add(cost);
    let most = (0..=1000u64)
        .find(|cost| u64::from(of(*cost).count_ones()).saturating_mul(fee).div_ceil(1000) <= *cost)
        .unwrap_or(0);
    let of_these = |only_active: bool| {
        (0..=most).any(|cost| {
            let (mut left, mut ppk, mut pieces) = (of(cost), 0u64, 0);
            for (sat, fee, active) in &coins {
                if *sat <= left && *sat > 0 && (*active || !only_active) {
                    left -= sat;
                    ppk = ppk.saturating_add(*fee);
                    pieces += 1;
                }
            }
            left == 0 && pieces <= PIECES && ppk.div_ceil(1000) <= cost
        })
    };
    of_these(false) || of_these(true)
}

impl Purse {
    /// Every coin the store knows, spent and held ones too, by its name.
    async fn coins_known(&self) -> Result<HashSet<cdk::nuts::PublicKey>, String> {
        Ok(self.db.get_proofs(None, None, None, None).await.map_err(said)?.into_iter().map(|coin| coin.y).collect())
    }

    /// Whether there are coins to spend that were not among `before`: a mint
    /// gave them since.
    async fn has_new(&self, before: &HashSet<cdk::nuts::PublicKey>) -> Result<bool, String> {
        let now = self.db.get_proofs(None, None, Some(vec![ProofState::Unspent]), None).await.map_err(said)?;
        Ok(now.iter().any(|coin| !before.contains(&coin.y)))
    }

    /// The unspent coins at `wallet`: not those of a keyset whose fee is not
    /// known.
    async fn coins(&self, wallet: &Wallet) -> Result<Vec<Coin>, String> {
        let mut coins = Vec::new();
        for proof in wallet.get_unspent_proofs().await.map_err(said)? {
            if let Some(keyset) = self.db.get_keyset_by_id(&proof.keyset_id).await.map_err(said)? {
                coins.push((proof.amount.to_u64(), keyset.input_fee_ppk, keyset.active));
            }
        }
        Ok(coins)
    }

    /// Whether the coins at `wallet` make `sat` as they are, by the fee its
    /// mint takes now; or why that is not known, and whether for no answer.
    async fn fits_at(&self, wallet: &Wallet, sat: u64) -> Result<bool, (String, bool)> {
        let fee = async {
            let active = wallet.active_keyset().await?.id;
            let fees = wallet.get_keyset_fees_and_amounts().await?;
            fees.get(&active).map(|fees| fees.fee()).ok_or(cdk::Error::UnknownKeySet)
        };
        let fee = match tokio::time::timeout(MINT_TIME, fee).await {
            Ok(fee) => fee.map_err(|e| (e.to_string(), not_heard(&e)))?,
            Err(_) => return Err(("the mint did not answer in time".into(), true)),
        };
        Ok(fits(&self.coins(wallet).await.map_err(|e| (e, false))?, fee, sat))
    }

    /// Have each mint the wallet holds coins at split them, where they do
    /// not make every sum up to [`READY`] or as far as they go: for a private
    /// session, whose purchase is then made of coins the mint gave long
    /// before, and is no sum it was asked for. `split`: whether a mint was
    /// asked to, or may have been: what it was asked for just now it can tell
    /// from what is redeemed next, also where its answer was lost; `why`:
    /// what went wrong at one, which is in no other's way.
    pub async fn split(&self) -> Result<Value, String> {
        let (mut split, mut why, mut held) = (false, None, 0);
        for mint in self.mints().await? {
            if let Err(e) = self.split_at(&mint, &mut split, &mut held).await {
                why = Some(e);
            }
        }
        Ok(json!({ "split": split, "sat": held, "why": why }))
    }

    /// [`Purse::split`] at one mint.
    async fn split_at(&self, mint: &MintUrl, split: &mut bool, held: &mut u64) -> Result<(), String> {
        let wallet = self.at(mint)?;
        let amounts: Vec<u64> = self.coins(&wallet).await?.into_iter().map(|(sat, ..)| sat).collect();
        let sum: u64 = amounts.iter().sum();
        *held += sum;
        let mut top = ladder(sum);
        if reach(amounts) >= top {
            return Ok(());
        }
        self.recover(&wallet).await?;
        let fee = wallet.get_keyset_fees_and_amounts().await.map_err(said)?.values().map(|f| f.fee()).max().unwrap_or(0);
        // The exchange has its own fee: where that leaves too little for
        // the largest, the next.
        while top > 0 {
            let coins = u64::from(top.count_ones());
            let net = top.saturating_sub(coins.saturating_mul(fee).div_ceil(1000));
            if net == 0 {
                break;
            }
            // Made as a token is, and not given out: its coins stay.
            let mut done = Done::default();
            let made = tokio::time::timeout(MINT_TIME, fips_exit_coins::token(&wallet, &self.seed, net, &mut done)).await;
            self.note_behind(&wallet, &done);
            match made {
                Ok(Err(cdk::Error::InsufficientFunds)) => top /= 2,
                Ok(Ok(prepared)) => {
                    *split = true;
                    return prepared.cancel().await.map_err(said);
                }
                Ok(Err(e)) => {
                    *split = true;
                    return Err(said(e));
                }
                Err(_) => {
                    *split = true;
                    return Err(format!("{mint} did not answer in time"));
                }
            }
        }
        Ok(())
    }
}

/// Where the library is with a token given out.
enum Kept {
    /// It has the token, as it made it (not [`bare`]), and it is out.
    Out(String),
    /// Something of it is cut off, or under way: finished or undone when the
    /// mint is next asked.
    UnderWay,
    /// Nothing of it: redeemed, or taken back.
    Gone,
}

/// A seed's name: what tells one store from another's, and nothing of the
/// seed.
fn seed_name(seed: &[u8; 64]) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::new()
        .chain_update(b"fips2go wallet store")
        .chain_update(seed)
        .finalize();
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Move the store, and what was given out from it, into `dir/<into>`.
fn set_aside(dir: &Path, into: &str) -> Result<(), String> {
    let aside = dir.join(into);
    std::fs::create_dir_all(&aside).map_err(said)?;
    for file in [
        "wallet.sqlite",
        "wallet.sqlite-wal",
        "wallet.sqlite-shm",
        "wallet-out.json",
        "wallet-forgotten.json",
        "wallet-unlisted.json",
        "wallet-behind.json",
    ] {
        let from = dir.join(file);
        if from.exists() {
            std::fs::rename(&from, aside.join(file)).map_err(said)?;
        }
    }
    Ok(())
}

fn write_file(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let new = file.with_extension("new");
    let mut f = std::fs::File::create(&new).map_err(said)?;
    f.write_all(bytes).map_err(said)?;
    f.sync_all().map_err(said)?;
    std::fs::rename(&new, file).map_err(said)
}

/// [`act`], for the app: in the private session under way, if there is one,
/// whatever `params` say of it.
pub fn act_now(dir: &Path, words: &str, action: &str, mut params: Value, now: u64) -> Value {
    let session = crate::session::tag();
    if let Some(params) = params.as_object_mut() {
        params.insert("session".into(), json!(session));
    }
    let id = params["id"].as_str().map(str::to_string);
    let done = act(dir, words, action, &params, now);
    // Not one made for somebody else: nothing would hold the session open
    // for what became of it at the exit.
    if let (Some(session), "send" | "token", Some(token)) = (&session, action, done["token"].as_str())
        && let Some(id) = done["id"].as_str().or(id.as_deref())
        && Ledger::at(dir).get(id).is_some_and(|out| !out.of_another_key(Some(session)) && out.npub.is_some())
    {
        crate::session::made(session, token);
    }
    done
}

/// One call of the app: `action` with `params`, on the wallet of `words` in
/// `dir`. JSON, with `error` where it did not happen.
pub fn act(dir: &Path, words: &str, action: &str, params: &Value, now: u64) -> Value {
    match action {
        "new_words" => return answer(new_words().map(|w| json!({ "words": w }))),
        "check_words" => {
            let words = params["words"].as_str().unwrap_or_default();
            return answer(words_of(words).map(|w| json!({ "words": w })));
        }
        // The tokens made in a private session that their exit is not known
        // to have taken: while there is one, the session is not over, as the
        // exit says what became of it to the session's address alone. No
        // mint is asked, and no words are needed.
        "session_open" => {
            let outs = Ledger::at(dir).read();
            let open: Vec<&Out> = outs.iter().filter(|o| o.npub.is_some() && o.session.is_some() && o.arrived.is_none()).collect();
            return json!({ "open": open });
        }
        _ => {}
    }
    let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(e) => return json!({ "error": e.to_string() }),
    };
    let s = |field: &str| params[field].as_str().unwrap_or_default().to_string();
    let done = runtime.block_on(async {
        let purse = Purse::open(dir, words, now).await?;
        let list = |field: &str| -> Vec<String> {
            params[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(8)
                .map(str::to_string)
                .collect()
        };
        let before = purse.coins_known().await?;
        let done: Result<Value, String> = async {
            match action {
                "balance" => purse.balance(&list("mints"), now).await.map(|mut held| {
                    // Those for an exit that are not to be shown to it now.
                    for (out, shown) in purse.ledger.read().iter().zip(held["out"].as_array_mut().into_iter().flatten()) {
                        if shown["id"] == out.id && out.of_another_key(params["session"].as_str()) {
                            shown["another_key"] = json!(true);
                        }
                    }
                    held
                }),
                "top_up" => {
                    purse
                        .top_up(&s("mint"), params["sat"].as_u64().unwrap_or(0))
                        .await
                }
                "top_up_state" => purse.top_up_state(&s("mint"), &s("quote")).await,
                "split" => purse.split().await,
                "send" => {
                    // In a private session, for its exit, of coins that are
                    // there as they are needed: split just then, the mint is
                    // asked for the very sum the exit redeems next. Unless the
                    // user says so. A token for somebody else is no part of it.
                    let session = params["session"].as_str().filter(|_| params["npub"].is_string());
                    let exact = session.is_some() && params["split_now"].as_bool() != Some(true);
                    let npub = params["npub"].as_str();
                    let package = params["package"].as_str();
                    let sent = purse
                        .send_heard(
                            &list("mints"),
                            params["sat"].as_u64().unwrap_or(0),
                            npub,
                            package,
                            now,
                            session,
                            exact,
                        )
                        .await;
                    match sent {
                        Ok(sent) => Ok(sent),
                        // The mint not heard: the app may pay with change instead.
                        Err((why, true)) => Ok(json!({ "error": why, "unheard": true })),
                        Err((why, false)) => Err(why),
                    }
                }
                "token" => match purse.token(&s("id"), params["session"].as_str()).await? {
                    // With the change it asked for, the same as the first time.
                    Some((token, was)) => Ok(match purse.change_asked(&s("id"))? {
                        Some(change) => json!({ "token": token, "was": was, "change": change }),
                        None => json!({ "token": token, "was": was }),
                    }),
                    None => Err("the wallet has that token no more".into()),
                },
                "send_offline" if params["session"].is_string() => {
                    Err("a private session is paid exactly, with no change: the mint has to be reached".into())
                }
                "send_offline" => {
                    let mints = list("mints");
                    purse
                        .send_offline(
                            &mints,
                            params["sat"].as_u64().unwrap_or(0),
                            &params["keys"],
                            params["npub"].as_str(),
                            params["package"].as_str(),
                            params["for_channel"].as_bool() == Some(true),
                            now,
                        )
                        .await
                }
                "change_came" => purse.change_came(&s("id"), &params["change"]).await,
                "settled" => {
                    purse
                        .settled(&s("id"), params["arrived"].as_bool() == Some(true), now)
                        .await
                }
                "take_back" => purse.take_back(&s("id")).await,
                // How much more it may hold; no mint is asked.
                "room" => Ok(json!({ "room": CAP_SAT.saturating_sub(purse.committed().await?) })),
                // What was cut off at one mint, and what that brought in.
                "finish" => purse.finish(&s("mint")).await,
                "receive" => purse.receive(&s("token"), params["home"].as_bool() == Some(true)).await,
                "restore" => purse.restore(&s("mint")).await,
                "forget_top_up" => purse.forget_top_up(&s("mint"), &s("quote")).await,
                _ => Err(format!("no such action: {action}")),
            }
        }
        .await;
        // Whether a mint gave the wallet coins just now, for whatever it was,
        // or finishing what was cut off before: a private session had better
        // not pay with them yet, also where this went wrong after it.
        let fresh = purse.has_new(&before).await?;
        let mut done = answer(done);
        if fresh && let Some(done) = done.as_object_mut() {
            done.insert("fresh".into(), json!(true));
        }
        Ok(done)
    });
    answer(done)
}

fn answer(done: Result<Value, String>) -> Value {
    done.unwrap_or_else(|e| json!({ "error": e }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of a test's own, gone after it.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            let mut name = [0u8; 8];
            getrandom::fill(&mut name).unwrap();
            let name: String = name.iter().map(|b| format!("{b:02x}")).collect();
            let dir = std::env::temp_dir().join(format!("fips-wallet-test-{name}"));
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn words_are_twelve_and_read_back() {
        let words = new_words().unwrap();
        assert_eq!(words.split(' ').count(), 12);
        assert_eq!(
            words_of(&format!("  {}  ", words.to_uppercase())).unwrap(),
            words
        );
        assert_ne!(new_words().unwrap(), words);
        // One word changed breaks the checksum, mostly; a word off the list
        // always does.
        let wrong = words.replacen(words.split(' ').next().unwrap(), "fipsy", 1);
        assert!(words_of(&wrong).is_err());
        assert!(words_of("").is_err());
    }

    #[test]
    fn the_seed_is_the_bip39_seed_other_wallets_restore() {
        // BIP-39's own vector, with no passphrase (as Cashu wallets use it).
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let seed = seed_of(words).unwrap();
        let seed: String = seed.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            seed,
            "5eb00bbddcf069084889a8ab9155568165f5c453ccb85e70811aaed6f6da5fc19a5ac40b389cd370d086206dec8aa6c43daea6690f20ad3d8d48b2d2ce9e38e4"
        );
    }

    #[test]
    fn a_mint_is_a_web_address() {
        assert!(mint_of("https://mint.example.com").is_ok());
        assert!(mint_of("http://127.0.0.1:3338").is_ok());
        assert!(mint_of("http://localhost").is_ok());
        assert!(mint_of("http://mint.example.com").is_err());
        assert!(mint_of("http://127.0.0.1.example.com").is_err());
        assert!(mint_of("mint.example.com").is_err());
        assert!(mint_of("file:///etc/passwd").is_err());
    }

    fn out(id: &str) -> Out {
        Out {
            id: id.into(),
            mint: "https://m".into(),
            sat: 64,
            npub: Some("npub1exit".into()),
            package: Some("small".into()),
            at: 1,
            arrived: None,
            session: None,
        }
    }

    #[test]
    fn what_is_given_out_is_written_down_and_struck_off() {
        let dir = Scratch::new();
        let ledger = Ledger::at(dir.path());
        assert!(ledger.read().is_empty());
        ledger.add(out("a")).unwrap();
        ledger.add(out("b")).unwrap();
        ledger.add(out("a")).unwrap();
        assert_eq!(
            ledger
                .read()
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(Ledger::at(dir.path()).get("b"), Some(out("b")));
        ledger.strike("b").unwrap();
        ledger.strike("nothing").unwrap();
        assert_eq!(ledger.read(), vec![out("a")]);
        // The exit's word that it arrived: kept as the first time, and
        // written only where it is said.
        ledger.arrived("a", 7).unwrap();
        ledger.arrived("a", 9).unwrap();
        ledger.arrived("nothing", 9).unwrap();
        assert_eq!(Ledger::at(dir.path()).get("a").unwrap().arrived, Some(7));
        let written = std::fs::read_to_string(dir.path().join("wallet-out.json")).unwrap();
        ledger.add(out("c")).unwrap();
        assert!(written.contains("\"arrived\":7"));
        let again = std::fs::read_to_string(dir.path().join("wallet-out.json")).unwrap();
        assert_eq!(again.matches("arrived").count(), 1, "{again}");
        // As written before there was such a word.
        std::fs::write(dir.path().join("wallet-out.json"), r#"[{"id":"x","mint":"https://m","sat":1,"npub":null,"package":null,"at":1}]"#).unwrap();
        assert_eq!(ledger.get("x").map(|o| o.arrived), Some(None));
    }

    #[test]
    fn a_store_of_other_words_is_set_aside() {
        let dir = Scratch::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (one, two) = (new_words().unwrap(), new_words().unwrap());
        rt.block_on(async {
            Purse::open(dir.path(), &one, 5).await.unwrap();
            Ledger::at(dir.path()).add(out("a")).unwrap();
            // The same words again: the same store.
            Purse::open(dir.path(), &one, 6).await.unwrap();
            assert_eq!(Ledger::at(dir.path()).read(), vec![out("a")]);
            // Other words: the old store and its tokens set aside, whole.
            Purse::open(dir.path(), &two, 7).await.unwrap();
            assert!(Ledger::at(dir.path()).read().is_empty());
            let old = dir
                .path()
                .join(format!("old-{}-7", seed_name(&seed_of(&one).unwrap())));
            assert!(old.join("wallet.sqlite").exists());
            assert_eq!(Ledger::at(&old).read(), vec![out("a")]);
        });
        assert_ne!(
            seed_name(&seed_of(&one).unwrap()),
            seed_name(&seed_of(&two).unwrap())
        );
    }

    /// A mint on loopback, as much of one as a receive and a send ask: one
    /// keyset of keys of its own, what it signed and what is spent, and a
    /// swap answered with `swap` (200: signed as a mint signs; [`LOST`]: the
    /// same, and the answer does not arrive; [`LAST`]: that, and nothing is
    /// answered from then on, until it is told otherwise; any other status
    /// with a body that is no Cashu error). A restore is answered with 404
    /// and 500 too.
    struct LoopbackMint {
        url: String,
        id: Id,
        keys: BTreeMap<Amount, cdk::nuts::SecretKey>,
        swap: Arc<std::sync::atomic::AtomicU16>,
        spent: Arc<Mutex<Vec<cdk::nuts::PublicKey>>>,
        /// How often it hung ([`HANGS`]).
        hung: Arc<std::sync::atomic::AtomicUsize>,
    }

    const LOST: u16 = 0;
    const LAST: u16 = 1;
    const AWAY: u16 = 2;
    /// Neither a swap nor which coins are spent is answered, nor refused.
    const HANGS: u16 = 3;

    impl LoopbackMint {
        fn new() -> LoopbackMint {
            use cdk::nuts::{
                BlindSignature, CheckStateRequest, CheckStateResponse, KeySet, KeySetInfo, Keys, KeysResponse,
                KeysetResponse, MintInfo, ProofState as StateOf, RestoreRequest,
                RestoreResponse, SecretKey, SwapRequest, SwapResponse,
            };
            use std::io::{BufRead, BufReader, Read};
            use std::sync::atomic::{AtomicU16, Ordering};
            fn json<T: serde::Serialize>(v: &T) -> String {
                serde_json::to_string(v).unwrap()
            }
            let keys: BTreeMap<Amount, SecretKey> = (0..8)
                .map(|i| (Amount::from(1u64 << i), SecretKey::generate()))
                .collect();
            let public = Keys::new(keys.iter().map(|(a, k)| (*a, k.public_key())).collect());
            let id = Id::v1_from_keys(&public);
            let keyset = KeysResponse {
                keysets: vec![KeySet {
                    id,
                    unit: CurrencyUnit::Sat,
                    active: Some(true),
                    keys: public,
                    input_fee_ppk: 0,
                    final_expiry: None,
                }],
            };
            let keysets = KeysetResponse {
                keysets: vec![KeySetInfo {
                    id,
                    unit: CurrencyUnit::Sat,
                    active: true,
                    input_fee_ppk: 0,
                    final_expiry: None,
                }],
            };
            let swap = Arc::new(AtomicU16::new(200));
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
            let (signing, status) = (keys.clone(), swap.clone());
            let spent = Arc::new(Mutex::new(vec![]));
            let gone = spent.clone();
            let hung_on = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hangs = hung_on.clone();
            std::thread::spawn(move || {
                let mut signed: Vec<(cdk::nuts::PublicKey, BlindSignature)> = vec![];
                let mut hung = vec![];
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                    let mut length = 0;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let mode = status.load(Ordering::SeqCst);
                    if mode == AWAY {
                        continue;
                    }
                    if mode == HANGS && ["/v1/swap", "/v1/checkstate"].contains(&path.as_str()) {
                        hung.push(stream);
                        hangs.fetch_add(1, Ordering::SeqCst);
                        continue;
                    }
                    let (code, answer) = match path.as_str() {
                        "/v1/info" => (200, json(&MintInfo::default())),
                        "/v1/keysets" => (200, json(&keysets)),
                        p if p.starts_with("/v1/keys") => (200, json(&keyset)),
                        "/v1/checkstate" => {
                            let asked: CheckStateRequest = serde_json::from_slice(&body).unwrap();
                            let gone = gone.lock().unwrap();
                            let state = |y| match gone.contains(&y) {
                                true => ProofState::Spent,
                                false => ProofState::Unspent,
                            };
                            let states =
                                asked.ys.into_iter().map(|y| StateOf::from((y, state(y)))).collect();
                            (200, json(&CheckStateResponse { states }))
                        }
                        "/v1/restore" if matches!(mode, 404 | 500) => (mode, "no".into()),
                        "/v1/restore" => {
                            let asked: RestoreRequest = serde_json::from_slice(&body).unwrap();
                            let known = |out: &cdk::nuts::BlindedMessage| {
                                signed.iter().find(|(blinded, _)| *blinded == out.blinded_secret)
                            };
                            let (outputs, signatures) = asked
                                .outputs
                                .into_iter()
                                .filter_map(|out| {
                                    let signature = known(&out)?.1.clone();
                                    Some((out, signature))
                                })
                                .unzip();
                            (200, json(&RestoreResponse { outputs, signatures }))
                        }
                        "/v1/swap" => match status.load(Ordering::SeqCst) {
                            code @ (200 | LOST | LAST) => {
                                let asked: SwapRequest = serde_json::from_slice(&body).unwrap();
                                let ys = asked.inputs().ys().unwrap();
                                let mut gone = gone.lock().unwrap();
                                let again = asked.outputs().iter().any(|out| {
                                    signed.iter().any(|(before, _)| *before == out.blinded_secret)
                                });
                                let spent = ys.iter().any(|y| gone.contains(y));
                                if spent || again {
                                    let refused = match spent {
                                        true => r#"{"code":11001,"detail":"Token already spent"}"#,
                                        false => r#"{"code":11003,"detail":"Blinded message already signed"}"#,
                                    };
                                    let _ = write!(
                                        stream,
                                        "HTTP/1.1 400 X\r\nContent-Type: application/json\r\n\
                                         Content-Length: {}\r\nConnection: close\r\n\r\n{refused}",
                                        refused.len()
                                    );
                                    continue;
                                }
                                gone.extend(ys);
                                drop(gone);
                                let signatures: Vec<_> = asked
                                    .outputs()
                                    .iter()
                                    .map(|out| BlindSignature {
                                        amount: out.amount,
                                        keyset_id: out.keyset_id,
                                        c: cdk::dhke::sign_message(
                                            &signing[&out.amount],
                                            &out.blinded_secret,
                                        )
                                        .unwrap(),
                                        dleq: None,
                                    })
                                    .collect();
                                let outputs = asked.outputs().iter().map(|out| out.blinded_secret);
                                signed.extend(outputs.zip(signatures.iter().cloned()));
                                if code == LAST {
                                    status.store(AWAY, Ordering::SeqCst);
                                }
                                if code != 200 {
                                    continue;
                                }
                                (200, json(&SwapResponse { signatures }))
                            }
                            other => (other, "no".to_string()),
                        },
                        _ => (404, "no".to_string()),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                }
            });
            LoopbackMint {
                url,
                id,
                keys,
                swap,
                spent,
                hung: hung_on,
            }
        }

        /// A token of `sat` (one of the keyset's amounts) at this mint.
        fn token(&self, sat: u64) -> String {
            let proof = self.proof(sat);
            Token::new(
                mint_of(&self.url).unwrap(),
                vec![proof],
                None,
                CurrencyUnit::Sat,
            )
            .to_string()
        }

        /// A proof of `sat` (one of the keyset's amounts) of this mint.
        fn proof(&self, sat: u64) -> cdk::nuts::Proof {
            let secret = cdk::secret::Secret::generate();
            let point = cdk::dhke::hash_to_curve(secret.as_bytes()).unwrap();
            let c = cdk::dhke::sign_message(&self.keys[&Amount::from(sat)], &point).unwrap();
            cdk::nuts::Proof::new(Amount::from(sat), self.id, secret, c)
        }

        fn swap_answers(&self, code: u16) {
            self.swap.store(code, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A token leaves the wallet without its coins' blinding factors, as it
    /// is made and as it is read again, and is still what the mint takes.
    #[test]
    fn a_token_given_out_does_not_say_how_its_coins_were_blinded() {
        let block = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        assert_eq!(act("receive", json!({ "token": mint.token(1) }))["sat"], 1);
        let url = mint_of(&mint.url).unwrap();
        let mut coin = mint.proof(64);
        let factor = cdk::nuts::SecretKey::generate();
        let proof = cdk::nuts::ProofDleq::new(factor.clone(), factor.clone(), factor.clone());
        coin.dleq = Some(proof);
        let (y, secret) = (coin.y().unwrap(), coin.secret.to_string());
        block().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let coin = ProofInfo::new(coin, url.clone(), ProofState::Unspent, CurrencyUnit::Sat);
            purse.db.update_proofs(vec![coin.unwrap()], vec![]).await.unwrap();
        });

        let sent = act("send", json!({ "mints": [url.to_string()], "sat": 64 }));
        let again = act("token", json!({ "id": sent["id"] }));
        assert_eq!(sent["token"], again["token"], "{sent} {again}");
        assert_ne!(again["was"], crate::tokens::token_id(again["token"].as_str().unwrap()), "its name up to 0.22.0");
        let token = Token::from_str(sent["token"].as_str().unwrap_or_else(|| panic!("{sent}"))).unwrap();
        let Token::TokenV4(token) = &token else { panic!("{token}") };
        let proofs: Vec<_> = token.token.iter().flat_map(|of| &of.proofs).collect();
        assert_eq!((proofs.len(), proofs[0].secret.to_string()), (1, secret));
        assert!(proofs[0].dleq.is_none(), "the coin names its blinding factor");
        // The wallet itself keeps it.
        let kept = block().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            purse.db.get_proofs_by_ys(vec![y]).await.unwrap()
        });
        assert!(kept[0].proof.dleq.is_some());
    }

    /// A token made in a private session is given again in that one alone;
    /// taken back, its coins are others, and none the exit saw is in the
    /// next token.
    #[test]
    fn a_sessions_token_is_given_again_in_that_session_alone() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        assert_eq!(act("receive", json!({ "token": mint.token(64) }))["sat"], 64);
        let url = mint_of(&mint.url).unwrap().to_string();
        let send = |session: Option<&str>| {
            let asked = json!({ "mints": [url], "sat": 64, "npub": "npub1exit", "package": "small", "session": session });
            let sent = act("send", asked);
            assert!(sent["token"].is_string(), "{sent}");
            sent
        };
        let secrets = |sent: &Value| Token::from_str(sent["token"].as_str().unwrap()).unwrap().token_secrets().into_iter().cloned().collect::<Vec<_>>();
        let open = || act("session_open", json!({}))["open"].as_array().unwrap().len();
        assert_eq!(open(), 0);

        let first = send(Some("one"));
        let again = |session: Option<&str>| act("token", json!({ "id": first["id"], "session": session }));
        assert_eq!(again(Some("one"))["token"], first["token"]);
        for other in [None, Some("two")] {
            assert!(again(other)["error"].as_str().unwrap().contains("another key"));
        }
        assert_eq!(open(), 1, "what became of it is not known");
        assert_eq!(act("take_back", json!({ "id": first["id"] }))["sat"], 64);
        assert_eq!(open(), 0);

        let second = send(None);
        assert!(secrets(&second).iter().all(|s| !secrets(&first).contains(s)), "coins the exit saw");
        // And the other way: one the lasting identity showed.
        let shown = act("token", json!({ "id": second["id"], "session": "two" }));
        assert!(shown["error"].is_string(), "{shown}");
        assert_eq!(act("take_back", json!({ "id": second["id"] }))["sat"], 64);

        let third = send(Some("two"));
        Ledger::at(dir.path()).arrived(third["id"].as_str().unwrap(), 2).unwrap();
        assert_eq!(open(), 0, "the exit took it");
        let offline = act("send_offline", json!({ "mints": [url], "sat": 1, "keys": {}, "session": "two" }));
        assert!(offline["error"].as_str().unwrap().contains("exactly"), "{offline}");
    }

    #[test]
    fn coins_are_ready_where_they_make_every_sum() {
        assert_eq!((reach(vec![]), reach(vec![2]), reach(vec![4, 1, 2, 16])), (0, 0, 7));
        assert_eq!((ladder(0), ladder(1), ladder(6), ladder(7), ladder(1 << 40)), (0, 1, 3, 7, READY));
        let free: Vec<Coin> = [1, 2, 4, 8].map(|sat| (sat, 0, true)).to_vec();
        assert!((1..=15).all(|sat| fits(&free, 0, sat)) && !fits(&free, 0, 16));
        assert!(!fits(&[(512, 0, true)], 0, 200));
        // With a fee the coins are worth less than their sum.
        let dear: Vec<Coin> = [1, 2, 4, 8].map(|sat| (sat, 400, true)).to_vec();
        assert!(fits(&dear, 400, 7) && !fits(&dear, 400, 15) && !fits(&dear, 400, 14));
        // Nothing is worth 6: 4 + 2 is worth 5, and so is 4 + 2 + 1. The mint
        // would give an 8 for it, worth 7: one that is there will do.
        assert!(fits(&dear, 400, 6) && !fits(&[(32, 400, true)], 400, 6));
        // More pieces than a token is made of would be exchanged.
        let small = vec![(1, 0, true); 100];
        assert!(fits(&small, 0, 64) && !fits(&small, 0, 65));
        // Dear coins the mint signs no more are not in the way of what fits.
        assert!(fits(&[(4, 9000, false), (4, 0, true)], 0, 4));
    }

    /// In a private session coins are not split for the price itself, but
    /// beforehand, into such that make any.
    #[test]
    fn a_session_pays_with_coins_split_beforehand() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        assert_eq!(act("split", json!({}))["split"], false, "nothing to split");
        assert_eq!(act("receive", json!({ "token": mint.token(1) }))["sat"], 1);
        let url = mint_of(&mint.url).unwrap();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let coins = [128, 128].map(|sat| {
                ProofInfo::new(mint.proof(sat), url.clone(), ProofState::Unspent, CurrencyUnit::Sat).unwrap()
            });
            purse.db.update_proofs(coins.to_vec(), vec![]).await.unwrap();
        });
        let pay = |more: Value| {
            let mut asked = json!({ "mints": [url.to_string()], "sat": 100, "npub": "npub1exit", "package": "small", "session": "one" });
            asked.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            act("send", asked)
        };
        let refused = pay(json!({}));
        assert!(refused["unsplit"] == true && refused["token"].is_null(), "{refused}");
        let split = act("split", json!({}));
        assert!(split["split"] == true && split["why"].is_null() && split["sat"] == 257, "{split}");
        assert_eq!(act("split", json!({}))["split"], false, "they are ready");
        assert_eq!(act("balance", json!({}))["total"], 257);
        assert!(pay(json!({}))["token"].is_string());
        // More than it has is said as before; and the user may have it so.
        assert!(pay(json!({ "sat": 5000 }))["unsplit"].is_null());
        assert!(pay(json!({ "sat": 101, "split_now": true }))["token"].is_string());
    }

    /// A wallet with a 1 sat coin and the coins `held` at each of `mints`.
    fn holding(dir: &Path, words: &str, mints: &[(&LoopbackMint, &[u64])]) {
        for (mint, _) in mints {
            assert_eq!(act(dir, words, "receive", &json!({ "token": mint.token(1) }), 1)["sat"], 1);
        }
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir, words, 1).await.unwrap();
            for (mint, held) in mints {
                let url = mint_of(&mint.url).unwrap();
                let coins = held.iter().map(|sat| {
                    ProofInfo::new(mint.proof(*sat), url.clone(), ProofState::Unspent, CurrencyUnit::Sat).unwrap()
                });
                purse.db.update_proofs(coins.collect(), vec![]).await.unwrap();
            }
        });
    }

    /// A session pays with the coins that fit at another mint, where the
    /// first does not answer or would have to split its own.
    #[test]
    fn a_session_pays_at_the_mint_that_can() {
        for (first, away) in [([64, 32], true), ([128, 128], false)] {
            let (one, two) = (LoopbackMint::new(), LoopbackMint::new());
            let dir = Scratch::new();
            let words = new_words().unwrap();
            holding(dir.path(), &words, &[(&one, &first), (&two, &[64, 32])]);
            if away {
                one.swap.store(AWAY, std::sync::atomic::Ordering::SeqCst);
            }
            let asked = json!({ "mints": [one.url, two.url], "sat": 96, "npub": "npub1exit", "package": "small", "session": "one" });
            let sent = act(dir.path(), &words, "send", &asked, 1);
            assert!(sent["token"].is_string() && sent["mint"] == mint_of(&two.url).unwrap().to_string(), "{sent}");
        }
    }

    /// A token for no exit, made while a session lasts, is no part of it: it
    /// may cost a split, is read again whenever, and holds no session open.
    #[test]
    fn a_token_for_somebody_else_is_no_part_of_a_session() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        assert_eq!(act("receive", json!({ "token": mint.token(64) }))["sat"], 64);
        let gift = act("send", json!({ "mints": [mint.url], "sat": 5, "session": "one" }));
        assert!(gift["token"].is_string(), "{gift}");
        assert_eq!(act("session_open", json!({}))["open"], json!([]));
        for session in [None, Some("one"), Some("two")] {
            assert_eq!(act("token", json!({ "id": gift["id"], "session": session }))["token"], gift["token"]);
        }
        // One for an exit says where it is not to be shown again.
        let paid = act("send", json!({ "mints": [mint.url], "sat": 3, "npub": "npub1exit", "package": "small" }));
        assert!(paid["token"].is_string(), "{paid}");
        for (session, other) in [(None, false), (Some("one"), true)] {
            let held = act("balance", json!({ "session": session }));
            for out in held["out"].as_array().unwrap() {
                assert_eq!(out["another_key"] == true, other && out["id"] == paid["id"], "{held}");
            }
        }
    }

    /// The mint was asked to split, and its answer was lost: it can tell all
    /// the same, so the app is to wait before it pays.
    #[test]
    fn a_split_whose_answer_was_lost_counts() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        holding(dir.path(), &words, &[(&mint, &[128, 128])]);
        mint.swap.store(LAST, std::sync::atomic::Ordering::SeqCst);
        let split = act(dir.path(), &words, "split", &json!({}), 1);
        assert!(split["split"] == true && split["why"].is_string(), "{split}");
    }

    /// Coins the mint gave just now are not paid with in a session, whatever
    /// they were for: the app is told of them, and what is found while it
    /// pays waits.
    #[test]
    fn a_session_does_not_pay_with_coins_it_was_given_just_now() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        holding(dir.path(), &words, &[(&mint, &[128, 128])]);
        assert!(act("balance", json!({}))["fresh"].is_null(), "nothing new");
        let pay = || act("send", json!({ "mints": [mint.url], "sat": 3, "npub": "npub1exit", "package": "small", "session": "one" }));
        // Asked to split, the answer was lost: found again as it pays.
        mint.swap.store(LAST, std::sync::atomic::Ordering::SeqCst);
        let gift = act("send", json!({ "mints": [mint.url], "sat": 5, "session": "one" }));
        assert!(gift["token"].is_null() && gift["fresh"].is_null(), "{gift}");
        mint.swap.store(200, std::sync::atomic::Ordering::SeqCst);
        let early = pay();
        assert!(early["token"].is_null() && early["fresh"] == true, "{early}");
        assert!(early["error"].as_str().unwrap().contains("just now"), "{early}");
        // Asked again, the app has said so, and they are paid with.
        let paid = pay();
        assert!(paid["token"].is_string() && paid["fresh"].is_null(), "{paid}");
        let gift = act("send", json!({ "mints": [mint.url], "sat": 3, "session": "one" }));
        assert!(gift["token"].is_string() && gift["fresh"] == true, "its change is new: {gift}");
    }

    /// Where the coins are found spent as it pays, a split is no help.
    #[test]
    fn too_few_coins_are_not_said_to_need_a_split() {
        let mint = LoopbackMint::new();
        let dir = Scratch::new();
        let words = new_words().unwrap();
        holding(dir.path(), &words, &[(&mint, &[64, 32])]);
        let asked = json!({ "mints": [mint.url], "sat": 500, "npub": "npub1exit", "package": "small", "session": "one" });
        let refused = act(dir.path(), &words, "send", &asked, 1);
        assert!(refused["unsplit"].is_null() && refused["error"].is_string(), "{refused}");
    }

    /// The older form of a token, too.
    #[test]
    fn a_token_of_either_form_is_made_bare() {
        let mint = LoopbackMint::new();
        let mut coin = mint.proof(8);
        let factor = cdk::nuts::SecretKey::generate();
        coin.dleq = Some(cdk::nuts::ProofDleq::new(factor.clone(), factor.clone(), factor));
        let made = Token::new(mint_of(&mint.url).unwrap(), vec![coin], None, CurrencyUnit::Sat);
        let old = Token::from_str(&made.to_v3_string()).unwrap();
        for token in [made, old] {
            let (before, after) = (token.to_v3_string(), bare(token.clone()).to_v3_string());
            assert!(after.len() < before.len());
            let after = Token::from_str(&after).unwrap();
            assert_eq!(after.token_secrets(), token.token_secrets());
            assert_eq!(after.value().unwrap(), token.value().unwrap());
            let Token::TokenV3(after) = after else { panic!() };
            assert!(after.token[0].proofs[0].dleq.is_none());
            // As text, and once more.
            let text = bare_text(&format!(" {token} "));
            assert_eq!(text, bare(token).to_string());
            assert_eq!(bare_text(&text), text);
        }
    }

    /// A token this app cannot read goes as it was pasted.
    #[test]
    fn a_text_that_is_no_token_stays_as_it_is() {
        assert_eq!(bare_text(" cashuBexample\n"), "cashuBexample");
    }

    /// A pasted token names its mint, and anyone can paste one. A mint is
    /// kept among the wallet's (asked by every balance) once a token of it
    /// is taken, or may have been; a receive that fails otherwise leaves none
    /// behind that the wallet did not have, though the library wrote it down
    /// on learning its keysets. Where the swap was left unanswered, the next
    /// balance finishes it there.
    #[test]
    fn a_receive_keeps_its_mint_only_where_money_may_be() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let mints = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
                    let mut mints: Vec<String> = purse
                        .mints()
                        .await
                        .unwrap()
                        .iter()
                        .map(|m| m.to_string())
                        .collect();
                    mints.sort();
                    (mints, purse.held().await.unwrap())
                })
        };
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let receive = |token: String| act("receive", json!({ "token": token }));
        let url = |mint: &LoopbackMint| mint_of(&mint.url).unwrap().to_string();

        // Refused by the mint (a 4xx: nothing of it was taken).
        let refusing = LoopbackMint::new();
        refusing.swap_answers(400);
        assert!(receive(refusing.token(64))["error"].is_string());
        assert_eq!(mints().0, Vec::<String>::new());

        // Not answered (a 5xx: the token may have been taken). The mint is
        // kept, and the next balance finishes the swap there.
        let silent = LoopbackMint::new();
        silent.swap_answers(500);
        assert!(receive(silent.token(64))["error"].is_string());
        assert_eq!(mints(), (vec![url(&silent)], [(url(&silent), 0)].into()));
        silent.swap_answers(200);
        let balance = act("balance", json!({}));
        assert_eq!(balance["unheard"], json!([]), "{balance}");
        assert_eq!(mints().1[&url(&silent)], 64);

        // Taken: kept, with what it holds there.
        let good = LoopbackMint::new();
        let got = receive(good.token(64));
        assert_eq!(got["sat"], 64, "{got}");
        let mut both = vec![url(&silent), url(&good)];
        both.sort();
        assert_eq!(mints().0, both);
        assert_eq!(mints().1[&url(&good)], 64);

        // A mint the wallet has stays, whatever a token of it does.
        good.swap_answers(400);
        assert!(receive(good.token(32))["error"].is_string());
        assert_eq!(mints().0, both);
    }

    /// The mint exchanges a coin to make a token of, and its answer is lost,
    /// with the mint there or away after it, or it fails to: what the
    /// wallet holds after that is what the mint has for it, and not the coin
    /// beside what it was exchanged for. As long as it does not know, the
    /// mint is named, and the coin still counts to what the wallet may hold.
    #[test]
    fn a_coin_exchanged_unheard_is_not_held_twice() {
        for answers in [LOST, LAST, 500] {
            let dir = Scratch::new();
            let words = new_words().unwrap();
            let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
            let mint = LoopbackMint::new();
            let url = mint_of(&mint.url).unwrap();
            assert_eq!(act("receive", json!({ "token": mint.token(1) }))["sat"], 1);
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
                let coin = ProofInfo::new(mint.proof(128), url.clone(), ProofState::Unspent, CurrencyUnit::Sat);
                purse.db.update_proofs(vec![coin.unwrap()], vec![]).await.unwrap();
            });
            assert_eq!(act("balance", json!({}))["total"], 129);

            mint.swap_answers(answers);
            let send = |sat: u64| act("send", json!({ "mints": [mint.url], "sat": sat }));
            // The coins of the token `sent`, none of which is spent.
            let good = |sent: Value| {
                let token = Token::from_str(sent["token"].as_str().unwrap_or_else(|| panic!("{sent}"))).unwrap();
                let info = [cdk::nuts::KeySetInfo {
                    id: mint.id,
                    unit: CurrencyUnit::Sat,
                    active: true,
                    input_fee_ppk: 0,
                    final_expiry: None,
                }];
                let ys = token.proofs(&info).unwrap().ys().unwrap();
                let spent = mint.spent.lock().unwrap();
                assert!(ys.iter().all(|y| !spent.contains(y)), "a coin that is spent is in it");
            };
            let balance = |total: u64, unheard: Value| {
                let after = act("balance", json!({}));
                assert_eq!((&after["total"], &after["unheard"]), (&json!(total), &unheard), "{after}");
            };
            let sent = send(100);
            let mut holds = 129;
            match answers {
                // Asked what it had made, it says so.
                LOST => {
                    good(sent);
                    holds -= 100;
                }
                LAST => {
                    assert_eq!(sent["unheard"], true, "{sent}");
                    balance(1, json!([url.to_string()]));
                    let full = act("top_up", json!({ "mint": mint.url, "sat": CAP_SAT - 100 }));
                    assert!(full["error"].as_str().unwrap().contains("and has 129 "), "{full}");
                }
                // It did not say no: it may have been asked, and do it yet.
                _ => {
                    assert!(sent["error"].is_string() && sent["unheard"].is_null(), "{sent}");
                    balance(1, json!([url.to_string()]));
                }
            }
            mint.swap_answers(200);
            if answers == 500 {
                // Tried again at once: what is held back is asked for first.
                good(send(100));
                holds -= 100;
            }
            // What was held back is no money that came in.
            assert_eq!(act("finish", json!({ "mint": mint.url }))["sat"], 0);
            balance(holds, json!([]));
            // All of it in one token.
            good(send(holds));
            balance(0, json!([]));
        }
    }

    /// A mint that hangs on what became of an exchange, and on which coins
    /// are spent, is waited for once: what is not held back there can be
    /// spent, and nothing asked after that waits again.
    #[test]
    fn a_mint_that_hangs_is_waited_for_once() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let mint = LoopbackMint::new();
        assert_eq!(act("receive", json!({ "token": mint.token(1) }))["sat"], 1);
        // One coin: what is received may be split.
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let url = mint_of(&mint.url).unwrap();
            let coin = ProofInfo::new(mint.proof(128), url, ProofState::Unspent, CurrencyUnit::Sat);
            purse.db.update_proofs(vec![coin.unwrap()], vec![]).await.unwrap();
        });
        mint.swap_answers(500);
        assert!(act("send", json!({ "mints": [mint.url], "sat": 100 }))["error"].is_string());
        looked_over().retain(|(of, _)| of != dir.path());
        mint.swap_answers(HANGS);
        let url = mint_of(&mint.url).unwrap().to_string();
        let asked = Instant::now();
        let after = act("balance", json!({}));
        assert_eq!((&after["total"], &after["unheard"]), (&json!(1), &json!([url])), "{after}");
        assert!(asked.elapsed() >= ASIDE_TIME, "it was not asked");
        let hung = || mint.hung.load(std::sync::atomic::Ordering::SeqCst);
        let before = hung();
        assert!(before > 0);
        assert!(act("send", json!({ "mints": [mint.url], "sat": 1 }))["token"].is_string());
        assert_eq!(hung(), before, "it was waited for again");
        // Once it answers, and is asked again, all is there.
        mint.swap_answers(200);
        LATER.lock().unwrap().retain(|((_, (of, _)), _)| of != dir.path());
        let after = act("balance", json!({}));
        assert_eq!((&after["total"], &after["unheard"]), (&json!(128), &json!([])), "{after}");
    }

    /// A coin an earlier version left counted although it is spent goes when
    /// the mint is first asked after the app starts, and a token made then is
    /// good. What a stop left held while a token was being made is there
    /// again when the wallet is next opened, before any mint is asked.
    #[test]
    fn what_an_earlier_run_left_is_put_right() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let mint = LoopbackMint::new();
        let url = mint_of(&mint.url).unwrap();
        assert_eq!(act("receive", json!({ "token": mint.token(64) }))["sat"], 64);
        let block = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        block().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let coin = ProofInfo::new(mint.proof(128), url.clone(), ProofState::Unspent, CurrencyUnit::Sat).unwrap();
            mint.spent.lock().unwrap().push(coin.y);
            purse.db.update_proofs(vec![coin], vec![]).await.unwrap();
        });
        // As when the app starts.
        looked_over().retain(|(of, _)| of != dir.path());
        assert_eq!(act("balance", json!({}))["total"], 64);

        block().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let wallet = purse.at(&url).unwrap();
            std::mem::forget(fips_exit_coins::token(&wallet, &purse.seed, 64, &mut Done::default()).await.unwrap());
            assert_eq!(purse.held().await.unwrap()[&url.to_string()], 0);
        });
        mint.swap_answers(500);
        assert_eq!(act("room", json!({}))["room"], CAP_SAT - 64);
        assert!(act("send", json!({ "mints": [mint.url], "sat": 64 }))["token"].is_string());
    }

    /// A wallet that turned out to know less than its words were used for
    /// says so of the mint, over a start of the app too, until it was asked
    /// to find the rest there. A token that is out stays out then.
    #[test]
    fn a_wallet_that_is_behind_says_so_till_it_is_restored() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let mint = LoopbackMint::new();
        let url = mint_of(&mint.url).unwrap();
        assert_eq!(act("receive", json!({ "token": mint.token(8) }))["sat"], 8);
        let sent = act("send", json!({ "mints": [mint.url], "sat": 8 }));
        assert!(sent["token"].is_string(), "{sent}");
        assert_eq!(act("receive", json!({ "token": mint.token(64) }))["sat"], 64);
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let wallet = purse.at(&url).unwrap();
            let held = wallet.get_unspent_proofs().await.unwrap().ys().unwrap();
            purse.db.update_proofs(vec![], held).await.unwrap();
            for behind in [true, true, false] {
                purse.note_behind(&wallet, &Done { behind, ..Done::default() });
            }
        });
        let balance = |total: u64, behind: Value| {
            let after = act("balance", json!({}));
            assert_eq!((&after["total"], &after["behind"]), (&json!(total), &behind), "{after}");
            assert_eq!(after["unheard"], json!([]));
        };
        balance(0, json!([url.to_string()]));
        balance(0, json!([url.to_string()]));
        // With the token that is out: the mint calls it unspent.
        assert_eq!(act("restore", json!({ "mint": mint.url }))["unspent"], 72);
        balance(64, json!([]));
        let back = act("take_back", json!({ "id": sent["id"] }));
        assert!(back["error"].is_null(), "{back}");
        balance(72, json!([]));
    }

    /// A restore that is cut short leaves the note that there may be more;
    /// a mint that cannot restore leaves none.
    #[test]
    fn a_restore_cut_short_says_there_may_be_more() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let mint = LoopbackMint::new();
        let url = mint_of(&mint.url).unwrap().to_string();
        assert_eq!(act("receive", json!({ "token": mint.token(64) }))["sat"], 64);
        let restore = |status: u16| {
            mint.swap.store(status, std::sync::atomic::Ordering::SeqCst);
            let said = act("restore", json!({ "mint": mint.url }));
            (said["error"].is_string(), act("balance", json!({}))["behind"].clone())
        };
        assert_eq!(restore(404), (true, json!([])));
        assert_eq!(restore(500), (true, json!([url])));
        assert_eq!(restore(404), (true, json!([url])));
        assert_eq!(restore(200), (false, json!([])));
    }

    /// Words that were used on another phone: a payment here that is refused
    /// for that says what to do about it, and is made once that is done.
    #[test]
    fn a_payment_that_fails_for_being_behind_says_what_to_do() {
        let (there, here) = (Scratch::new(), Scratch::new());
        let words = new_words().unwrap();
        let mint = LoopbackMint::new();
        let url = mint_of(&mint.url).unwrap();
        assert_eq!(act(there.path(), &words, "receive", &json!({ "token": mint.token(64) }), 1)["sat"], 64);
        let act = |action: &str, params: Value| act(here.path(), &words, action, &params, 1);
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(here.path(), &words, 1).await.unwrap();
            purse.meet(&url).await.unwrap();
            let coin = ProofInfo::new(mint.proof(128), url.clone(), ProofState::Unspent, CurrencyUnit::Sat);
            purse.db.update_proofs(vec![coin.unwrap()], vec![]).await.unwrap();
        });
        let send = || act("send", json!({ "mints": [mint.url], "sat": 100 }));
        let refused = send();
        assert!(refused["error"].as_str().unwrap().contains("Restore at a mint"), "{refused}");
        assert_eq!(act("balance", json!({}))["behind"], json!([url.to_string()]));
        assert_eq!(act("restore", json!({ "mint": mint.url }))["unspent"], 64);
        assert!(send()["token"].is_string());
        let after = act("balance", json!({}));
        assert_eq!((&after["total"], &after["behind"]), (&json!(92), &json!([])), "{after}");
    }

    /// Coins set aside, as their mint lists their keyset no more, are found
    /// again by a restore: they are set aside once more, and count once.
    #[test]
    fn what_is_set_aside_counts_once() {
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let mint = LoopbackMint::new();
        assert_eq!(act(dir.path(), &words, "receive", &json!({ "token": mint.token(64) }), 1)["sat"], 64);
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            let wallet = purse.at(&mint_of(&mint.url).unwrap()).unwrap();
            let coins = purse.db.get_proofs(None, None, Some(vec![ProofState::Unspent]), None).await.unwrap();
            let another = [Id::from_str("00ffffffffffffff").unwrap()];
            for _ in 0..2 {
                purse.db.update_proofs(coins.clone(), vec![]).await.unwrap();
                assert_eq!(purse.set_aside_unlisted(&wallet, &another).await.unwrap(), 64);
                assert_eq!(purse.unlisted(), 64);
                assert_eq!(wallet.total_balance().await.unwrap().to_u64(), 0);
            }
            assert_eq!(purse.set_aside_unlisted(&wallet, &[mint.id]).await.unwrap(), 0);
            assert_eq!((purse.unlisted(), wallet.total_balance().await.unwrap().to_u64()), (0, 64));
        });
    }

    /// Against a mint as [`a_wallet_at_a_mint`]'s, one with a fee too: the
    /// coins split beforehand pay a price as they are.
    #[test]
    #[ignore]
    fn coins_split_at_a_mint() {
        let mint = std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT");
        let pay = std::env::var("FIPS_TEST_MINT_BIN").expect("FIPS_TEST_MINT_BIN");
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| act(dir.path(), &words, action, &params, 1);
        let quote = act("top_up", json!({ "mint": mint, "sat": 1024 }));
        let paid = std::process::Command::new(&pay)
            .args(["pay", &mint, quote["request"].as_str().unwrap()])
            .status()
            .unwrap();
        assert!(paid.success());
        assert_eq!(act("balance", json!({}))["total"], 1024);
        let send = |sat: u64| act("send", json!({ "mints": [mint], "sat": sat, "npub": "npub1exit", "session": "one" }));
        // A top-up comes in several coins of each small amount: they pay for a
        // while, and then the mint would have to split a larger one.
        let spent = (0..40).position(|_| send(21)["unsplit"] == true);
        assert!(spent.is_some_and(|times| times > 0), "{spent:?}");
        let split = act("split", json!({}));
        assert!(split["split"] == true && split["why"].is_null(), "{split}");
        let held = act("balance", json!({}))["total"].as_u64().unwrap();
        assert_eq!(act("split", json!({}))["split"], false, "asked once");
        let most = ladder(held);
        assert!(most >= 63, "{held}");
        // Every price up to that, less what redeeming its coins costs: seen
        // from the coins alone, as each question to a mint takes its time.
        let coins = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let purse = Purse::open(dir.path(), &words, 1).await.unwrap();
            purse.coins(&purse.at(&mint_of(&mint).unwrap()).unwrap()).await.unwrap()
        });
        let fee = coins.iter().map(|(_, fee, _)| *fee).max().unwrap_or(0);
        let missing: Vec<u64> = (1..=most - 8).filter(|sat| !fits(&coins, fee, *sat)).collect();
        assert!(missing.is_empty(), "{missing:?} of {coins:?}");
        let sent = send(most / 2 + 1);
        assert!(sent["token"].is_string(), "{sent}");
    }

    /// Against a mint (fips-exit's `fips-exit-test-mint serve`, whose
    /// invoices `fips-exit-test-mint pay` pays, once told to `hold`):
    /// `FIPS_TEST_MINT=http://… FIPS_TEST_MINT_BIN=…/fips-exit-test-mint
    /// cargo test --features wallet -- --ignored a_wallet_at_a_mint`.
    #[test]
    #[ignore]
    fn a_wallet_at_a_mint() {
        let mint = std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT");
        let pay = std::env::var("FIPS_TEST_MINT_BIN").expect("FIPS_TEST_MINT_BIN");
        let held = std::process::Command::new(&pay)
            .args(["hold", &mint])
            .status()
            .unwrap();
        assert!(
            held.success(),
            "the test mint does not hold what is paid to it"
        );
        let dir = Scratch::new();
        let words = new_words().unwrap();
        let act = |action: &str, params: Value| {
            let done = act(dir.path(), &words, action, &params, 1);
            assert!(done["error"].is_null(), "{action}: {done}");
            done
        };
        assert_eq!(act("balance", json!({}))["total"], 0);
        let over = super::act(
            dir.path(),
            &words,
            "top_up",
            &json!({ "mint": mint, "sat": CAP_SAT + 1 }),
            1,
        );
        assert!(
            over["error"].as_str().unwrap().contains("at the most"),
            "{over}"
        );
        let quote = act("top_up", json!({ "mint": mint, "sat": 500 }));
        assert_eq!(
            act(
                "top_up_state",
                json!({ "mint": mint, "quote": quote["quote"] })
            )["state"],
            "waiting"
        );
        let paid = std::process::Command::new(&pay)
            .args(["pay", &mint, quote["request"].as_str().unwrap()])
            .status()
            .unwrap();
        assert!(paid.success());
        let minted = act(
            "top_up_state",
            json!({ "mint": mint, "quote": quote["quote"] }),
        );
        assert_eq!(minted, json!({ "state": "minted", "sat": 500, "fresh": true }));
        let again = act(
            "top_up_state",
            json!({ "mint": mint, "quote": quote["quote"] }),
        );
        assert_eq!(again, json!({ "state": "issued", "sat": 500, "here": true }));

        // An invoice paid while nobody looked: minted when the wallet is
        // next opened.
        let unseen = act("top_up", json!({ "mint": mint, "sat": 20 }));
        let paid = std::process::Command::new(&pay)
            .args(["pay", &mint, unseen["request"].as_str().unwrap()])
            .status()
            .unwrap();
        assert!(paid.success());
        let balance = act("balance", json!({ "mints": [format!("{mint}/")] }));
        assert_eq!(balance["minted"], 20, "{balance}");
        let seen = act("top_up_state", json!({ "mint": mint, "quote": unseen["quote"] }));
        assert_eq!(seen, json!({ "state": "issued", "sat": 20, "here": true }));
        assert_eq!(balance["total"], 520);
        assert_eq!(balance["at_these"], 520);

        // The cap counts what may be paid too: with 520 held, an open
        // invoice of all but 1,000 leaves room for 480 more.
        act("top_up", json!({ "mint": mint, "sat": CAP_SAT - 1_000 }));
        let over = super::act(
            dir.path(),
            &words,
            "top_up",
            &json!({ "mint": mint, "sat": 481 }),
            1,
        );
        assert!(
            over["error"].as_str().unwrap().contains("at the most"),
            "{over}"
        );
        let last = act("top_up", json!({ "mint": mint, "sat": 480 }));
        // An invoice the user will not pay counts no more; a paid one is
        // not forgotten.
        let forgot = act(
            "forget_top_up",
            json!({ "mint": mint, "quote": last["quote"] }),
        );
        assert_eq!(forgot["forgotten"], true, "{forgot}");
        let not = act(
            "forget_top_up",
            json!({ "mint": mint, "quote": quote["quote"] }),
        );
        assert_eq!(not["forgotten"], false, "{not}");
        act("top_up", json!({ "mint": mint, "sat": 480 }));

        // A token for an exit: written down, then taken back.
        let sent = act(
            "send",
            json!({ "mints": [mint], "sat": 100, "npub": "npub1exit", "package": "small" }),
        );
        assert!(sent["token"].as_str().unwrap().starts_with("cashu"));
        let id = sent["id"].as_str().unwrap();
        let balance = act("balance", json!({}));
        assert_eq!(balance["out"][0]["id"], id);
        assert_eq!(balance["out"][0]["package"], "small");
        assert_eq!(act("token", json!({ "id": id }))["token"], sent["token"]);
        assert_eq!(act("settled", json!({ "id": id }))["state"], "out");
        assert_eq!(act("take_back", json!({ "id": id }))["sat"], 100);
        let back = act("balance", json!({}));
        assert_eq!(back["out"], json!([]));
        assert!(back["total"].as_u64().unwrap() >= 518, "{back}");

        // A token redeemed elsewhere: settled, and cannot be taken back.
        let sent = act("send", json!({ "mints": [mint], "sat": 50 }));
        let other = Scratch::new();
        let theirs = new_words().unwrap();
        let got = super::act(
            other.path(),
            &theirs,
            "receive",
            &json!({ "token": sent["token"] }),
            1,
        );
        assert!(got["sat"].as_u64().unwrap() > 0, "{got}");
        let id = sent["id"].as_str().unwrap();
        let taken = super::act(dir.path(), &words, "take_back", &json!({ "id": id }), 1);
        assert!(
            taken["error"].as_str().unwrap().contains("redeemed"),
            "{taken}"
        );
        assert_eq!(act("balance", json!({}))["out"], json!([]));

        // The words on a new phone: the money is found again.
        let again = Scratch::new();
        let found = super::act(again.path(), &words, "restore", &json!({ "mint": mint }), 1);
        assert!(found["unspent"].as_u64().unwrap() >= 460, "{found}");

        // The exit's word that a token arrived, the mint not asked about it
        // yet: written down; once redeemed, the next balance strikes it off
        // without its being asked about.
        let sent = act(
            "send",
            json!({ "mints": [mint], "sat": 30, "npub": "npub1exit", "package": "small" }),
        );
        let id = sent["id"].as_str().unwrap();
        assert_eq!(act("settled", json!({ "id": id, "arrived": true }))["state"], "out");
        let out = act("balance", json!({}))["out"].clone();
        assert_eq!((&out[0]["id"], &out[0]["arrived"]), (&json!(id), &json!(1)), "{out}");
        let got = super::act(other.path(), &theirs, "receive", &json!({ "token": sent["token"] }), 1);
        assert!(got["sat"].as_u64().unwrap() > 0, "{got}");
        assert_eq!(act("balance", json!({}))["out"], json!([]));
    }
}
