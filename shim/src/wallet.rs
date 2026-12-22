//! A Cashu wallet in the phone (stage 8 of fips-exit's `docs/paid-exit.md`,
//! *The phone*). Only with the `wallet` feature, which no release builds
//! yet; `docs/wallet.md` says what it is, `docs/wallet-trial.md` why this
//! library.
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

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cdk::Amount;
use cdk::amount::SplitTarget;
use cdk::cdk_database::WalletDatabase;
use cdk::mint_url::MintUrl;
use cdk::nuts::nut00::KnownMethod;
use cdk::nuts::{CurrencyUnit, Id, MintQuoteState, PaymentMethod, State as ProofState, Token};
use cdk::wallet::types::{OperationData, ProofInfo, SendSagaState, WalletSaga, WalletSagaState};
use cdk::wallet::{ReceiveOptions, SendOptions, Wallet};
use cdk_sqlite::WalletSqliteDatabase;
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
/// Tokens out at once, at the most: one more is not made till one is
/// redeemed or taken back.
const OUT: usize = 64;
/// How long past its end a top-up is still asked about.
const DAY: u64 = 24 * 60 * 60;
/// One call at a time: the screen's calls run on threads of their own, and
/// a top-up minted twice at once, or a token taken back while it is sent,
/// is not what anyone asked for.
static ONE: Mutex<()> = Mutex::new(());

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
}

/// The wallet in `dir`, of `words`.
pub struct Purse {
    dir: PathBuf,
    db: Arc<WalletSqliteDatabase>,
    seed: [u8; 64],
    ledger: Ledger,
    forgotten_file: PathBuf,
    unlisted_file: PathBuf,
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
        Ok(Purse {
            dir: dir.to_path_buf(),
            db: Arc::new(db),
            seed,
            ledger: Ledger::at(dir),
            forgotten_file: dir.join("wallet-forgotten.json"),
            unlisted_file: dir.join("wallet-unlisted.json"),
        })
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
    /// much more it holds there then. An error where the mint is not heard,
    /// or a token the wallet was taking in is still not known to have come.
    async fn finish(&self, mint: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        if !self.mints().await?.contains(&mint) {
            return Ok(json!({ "sat": 0 }));
        }
        let holds = async || Ok::<_, String>(self.held().await?.get(&mint.to_string()).copied().unwrap_or(0));
        let before = holds().await?;
        let heard = self.recover_heard(&self.at(&mint)?).await.map_err(|(why, _)| why)?;
        let left = self.db.get_incomplete_sagas().await.map_err(said)?;
        let receiving = |saga: &WalletSaga| saga.mint_url == mint && matches!(saga.state, WalletSagaState::Receive(_));
        if !heard || left.iter().any(receiving) {
            return Err("the mint did not say what became of a token taken in before".into());
        }
        Ok(json!({ "sat": holds().await?.saturating_sub(before) }))
    }

    /// Finish, or undo, what was cut off at `wallet`'s mint: a request given
    /// up on after [`MINT_TIME`] is, to the library, a crash, and this is its
    /// way back from one. Before anything else is done there.
    async fn recover(&self, wallet: &Wallet) -> Result<(), String> {
        self.recover_heard(wallet).await.map(|_| ()).map_err(|(why, _)| why)
    }

    /// The same, and whether the mint answered when asked for its keysets:
    /// `false` only where it gave no answer at all. What was cut off failing
    /// to be finished is an error, with whether that was for no answer.
    async fn recover_heard(&self, wallet: &Wallet) -> Result<bool, (String, bool)> {
        match tokio::time::timeout(MINT_TIME, wallet.recover_incomplete_sagas()).await {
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
        aside.push(Aside {
            mint: mint.clone(),
            proofs: unlisted.iter().map(|info| info.proof.clone()).collect(),
        });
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

    /// What is this wallet's, or may be again: what it holds, the tokens it
    /// gave out that may come back, and the top-ups asked for that may yet be
    /// paid.
    async fn committed(&self) -> Result<u64, String> {
        let mut sum: u64 = self.held().await?.values().sum();
        sum = sum.saturating_add(self.ledger.read().iter().map(|o| o.sat).sum());
        let forgotten = self.forgotten();
        for mint in self.mints().await? {
            for quote in self
                .at(&mint)?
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
    /// what was cut off and to mint what was paid; one not heard is named.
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
                Ok(sat) => minted += sat,
                Err(_) => unheard.push(mint.to_string()),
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
    /// `minted`: by this call; `issued`: before, as the mint says.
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
                json!({ "state": "issued", "sat": now.amount_issued.to_u64() })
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
        self.send_heard(mints, sat, npub, package, now).await.map_err(|(why, _)| why)
    }

    /// The same, and where no token was made, whether that was for the mint
    /// not heard: where it may be paid with change, with no mint
    /// ([`Purse::send_offline`]).
    async fn send_heard(
        &self,
        mints: &[String],
        sat: u64,
        npub: Option<&str>,
        package: Option<&str>,
        now: u64,
    ) -> Result<Value, (String, bool)> {
        let mut unheard = false;
        let done = self.send_at(mints, sat, npub, package, now, &mut unheard).await;
        done.map_err(|why| (why, unheard))
    }

    async fn send_at(
        &self,
        mints: &[String],
        sat: u64,
        npub: Option<&str>,
        package: Option<&str>,
        now: u64,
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
        for mint in mints {
            let Ok(url) = mint_of(mint) else { continue };
            if held.get(&url.to_string()).is_none_or(|has| *has < sat) {
                continue;
            }
            let wallet = self.at(&url)?;
            // What was cut off there is finished first, at the mint: where it
            // does not answer, nothing more is asked of it, and no coins are
            // set aside for a swap it is not heard on.
            match self.recover_heard(&wallet).await {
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
                Err((e, false)) => return Err(e),
            }
            let options = SendOptions {
                include_fee: true,
                ..SendOptions::default()
            };
            let prepared = match tokio::time::timeout(MINT_TIME, wallet.prepare_send(Amount::from(sat), options)).await {
                Ok(Ok(prepared)) => prepared,
                Ok(Err(e)) => {
                    *unheard |= not_heard(&e);
                    why = said(e);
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
            };
            if let Err(e) = self.ledger.add(out) {
                let _ = prepared.cancel().await;
                return Err(format!(
                    "what is given out could not be written down, so nothing is: {e}"
                ));
            }
            let token = match tokio::time::timeout(MINT_TIME, prepared.confirm(None)).await {
                Ok(Ok(token)) => token.to_string(),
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

    /// The token given out as `id`, while the library keeps it.
    pub async fn token(&self, id: &str) -> Result<Option<String>, String> {
        Ok(match self.kept(id).await? {
            Kept::Out(token) => Some(token),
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
    pub async fn settled(&self, id: &str) -> Result<Value, String> {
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
    /// after the words were entered on a new phone.
    pub async fn restore(&self, mint: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        let wallet = self.meet(&mint).await?;
        self.recover(&wallet).await?;
        let found = tokio::time::timeout(MINT_TIME * 8, wallet.restore())
            .await
            .map_err(|_| "the mint did not answer in time".to_string())?
            .map_err(said)?;
        Ok(json!({
            "unspent": found.unspent.to_u64(),
            "spent": found.spent.to_u64(),
            "pending": found.pending.to_u64(),
        }))
    }
}

/// Where the library is with a token given out.
enum Kept {
    /// It has the token, and it is out.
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

/// One call of the app: `action` with `params`, on the wallet of `words` in
/// `dir`. JSON, with `error` where it did not happen.
pub fn act(dir: &Path, words: &str, action: &str, params: &Value, now: u64) -> Value {
    match action {
        "new_words" => return answer(new_words().map(|w| json!({ "words": w }))),
        "check_words" => {
            let words = params["words"].as_str().unwrap_or_default();
            return answer(words_of(words).map(|w| json!({ "words": w })));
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
        match action {
            "balance" => purse.balance(&list("mints"), now).await,
            "top_up" => {
                purse
                    .top_up(&s("mint"), params["sat"].as_u64().unwrap_or(0))
                    .await
            }
            "top_up_state" => purse.top_up_state(&s("mint"), &s("quote")).await,
            "send" => {
                let mints = list("mints");
                let npub = params["npub"].as_str();
                let package = params["package"].as_str();
                let sent = purse
                    .send_heard(
                        &mints,
                        params["sat"].as_u64().unwrap_or(0),
                        npub,
                        package,
                        now,
                    )
                    .await;
                match sent {
                    Ok(sent) => Ok(sent),
                    // The mint not heard: the app may pay with change instead.
                    Err((why, true)) => Ok(json!({ "error": why, "unheard": true })),
                    Err((why, false)) => Err(why),
                }
            }
            "token" => match purse.token(&s("id")).await? {
                // With the change it asked for, the same as the first time.
                Some(token) => Ok(match purse.change_asked(&s("id"))? {
                    Some(change) => json!({ "token": token, "change": change }),
                    None => json!({ "token": token }),
                }),
                None => Err("the wallet has that token no more".into()),
            },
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
            "settled" => purse.settled(&s("id")).await,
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

    /// A mint on loopback, as much of one as a receive asks: one keyset of
    /// keys of its own, and a swap answered with `swap` (200: signed as a
    /// mint signs; any other status with a body that is no Cashu error).
    struct LoopbackMint {
        url: String,
        id: Id,
        keys: BTreeMap<Amount, cdk::nuts::SecretKey>,
        swap: Arc<std::sync::atomic::AtomicU16>,
    }

    impl LoopbackMint {
        fn new() -> LoopbackMint {
            use cdk::nuts::{
                BlindSignature, KeySet, KeySetInfo, Keys, KeysResponse, KeysetResponse, MintInfo,
                SecretKey, SwapRequest, SwapResponse,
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
            std::thread::spawn(move || {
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
                    let (code, answer) = match path.as_str() {
                        "/v1/info" => (200, json(&MintInfo::default())),
                        "/v1/keysets" => (200, json(&keysets)),
                        p if p.starts_with("/v1/keys") => (200, json(&keyset)),
                        "/v1/swap" => match status.load(Ordering::SeqCst) {
                            200 => {
                                let asked: SwapRequest = serde_json::from_slice(&body).unwrap();
                                let signatures = asked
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
            }
        }

        /// A token of `sat` (one of the keyset's amounts) at this mint.
        fn token(&self, sat: u64) -> String {
            let secret = cdk::secret::Secret::generate();
            let point = cdk::dhke::hash_to_curve(secret.as_bytes()).unwrap();
            let c = cdk::dhke::sign_message(&self.keys[&Amount::from(sat)], &point).unwrap();
            let proof = cdk::nuts::Proof::new(Amount::from(sat), self.id, secret, c);
            Token::new(
                mint_of(&self.url).unwrap(),
                vec![proof],
                None,
                CurrencyUnit::Sat,
            )
            .to_string()
        }

        fn swap_answers(&self, code: u16) {
            self.swap.store(code, std::sync::atomic::Ordering::SeqCst);
        }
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
        assert_eq!(minted, json!({ "state": "minted", "sat": 500 }));
        let again = act(
            "top_up_state",
            json!({ "mint": mint, "quote": quote["quote"] }),
        );
        assert_eq!(again, json!({ "state": "issued", "sat": 500 }));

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
    }
}
