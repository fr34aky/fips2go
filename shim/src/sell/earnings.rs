//! What buyers paid, moved into the app's wallet (`docs/selling-internet.md`,
//! *Wallet*). It arrives in the payment service's own wallet, in the
//! directory selling keeps its files in, whose seed nobody was shown: with
//! the app's data it is gone. The app's wallet has its words.
//!
//! It is moved as tokens, which the payment service hands out as it does to
//! any operator: each is written down before it is made, and stays listed
//! as out until its mint says it is spent. So a move cut off anywhere (the
//! app stopped, the mint not heard) loses nothing: the next one receives
//! what is still out first ([`collect`]).
//!
//! While a session is under way its service is asked, at its mints. With
//! none, the selling wallet is opened alone, at every mint anything was
//! ever sold for or given out at, whatever the form names now ([`Till`]).

use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use cdk::cdk_database::WalletDatabase;
use cdk::mint_url::MintUrl;
use cdk::nuts::{CheckStateRequest, CurrencyUnit, Id, State as ProofState};
use cdk::types::ProofInfo;
use cdk::wallet::MintConnector;
use cdk_sqlite::WalletSqliteDatabase;
use fips_exit_payd::orders::Desk;
use fips_exit_payd::store::{Store, Withdrawal};
use fips_exit_payd::wallet::{Inputs, MINT_TIME, Mint, TokenState, Wallets};
use fips_exit_payd::{Config, Exit, Site, payouts, sync};
use serde_json::{Value, json};

use super::carrier::{Seats, Session};
use super::{ENDING, SELLING, TILL, TILL_WAIT, lock, lock_within, now};

/// Proofs in one token, at the most. The payment service describes a token
/// of 64 (its `MAX_PROOFS`) and no more: a larger one it would list as out
/// for ever, since it could not ask the mint about it. Some room is left,
/// for the mint's fee.
const PROOFS: usize = 48;
/// Tokens made in one [`collect`], at the most.
const PARTS: usize = 16;
/// When no other token is begun: a mint may take 25 seconds for each step
/// of one. Counted from when the mints were asked whether they are there.
const LONGEST: Duration = Duration::from_secs(60);
/// What is left behind for the mint's fee, tried in turn: the least first.
const LEFT: [u64; 12] = [0, 1, 2, 3, 4, 6, 8, 12, 16, 32, 64, 128];

/// Why a step was not finished, where the session it ran in ended.
const ENDED: &str = "the session ended meanwhile";
/// Why the wallet is not opened just now.
const STILL_ENDING: &str = "the session is just ending: try again in a moment";

/// The selling wallet, opened: a session's, or alone.
struct Till {
    runtime: tokio::runtime::Handle,
    site: Arc<Site>,
    /// Alone: what it runs on, for as long as it is open.
    _own: Option<tokio::runtime::Runtime>,
}

impl Till {
    /// The session's, where one is under way; or that in `dir`, alone.
    /// None, where nothing was ever sold. The caller holds [`TILL`].
    fn open(dir: &Path) -> Result<Option<Till>, String> {
        {
            let selling = lock(&SELLING);
            if let Some(selling) = selling.as_ref() {
                let (runtime, site) = (selling.runtime.handle().clone(), selling.service.site.clone());
                return Ok(Some(Till { runtime, site, _own: None }));
            }
            // Its service may be at work on the wallet still.
            if ENDING.load(Ordering::SeqCst) {
                return Err(STILL_ENDING.into());
            }
        }
        // Not made here: opening it would make a wallet, and its seed.
        if !dir.join("wallet.db").exists() || !dir.join("payd.db").exists() {
            return Ok(None);
        }
        let own = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("fips-till")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let site = Arc::new(own.block_on(alone(dir))?);
        Ok(Some(Till { runtime: own.handle().clone(), site, _own: Some(own) }))
    }

    fn mints(&self) -> &[Arc<Mint>] {
        self.site.desk.as_ref().map(|desk| desk.wallets.mints.as_slice()).unwrap_or_default()
    }

    /// Do `step` where the wallet runs, and wait for it. A session may end
    /// meanwhile, and what it runs on with it: the step is dropped then,
    /// which is a move cut off like any other.
    fn run<T: Send + 'static>(
        &self,
        step: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let _ = done.send(step.await);
        });
        wait.recv().map_err(|_| ENDED.to_string())?
    }

    /// What is held at `mint`, in sat, as the wallet's file has it.
    fn held(&self, mint: &Arc<Mint>) -> Result<u64, String> {
        let mint = mint.clone();
        self.run(async move { Ok(mint.balance().await?.0) })
    }

    /// The same, with the tokens of it that are out, and those it was cut
    /// off making: what it would hold if none had been redeemed.
    fn with_out(&self, mint: &Arc<Mint>) -> Result<u64, String> {
        let mut tokens = self.site.store.tokens_out(Some(&mint.name)).map_err(|e| e.to_string())?;
        for begun in self.begun(mint)? {
            let (mint, name) = (mint.clone(), begun.quote.clone().unwrap_or_default());
            // One the wallet has nothing of took nothing out of what is held.
            if self.run(async move { mint.token_state(&name).await })? != TokenState::Nothing {
                tokens.push(begun);
            }
        }
        Ok(tokens.iter().fold(self.held(mint)?, |all, token| all.saturating_add(token.sat)))
    }

    /// The tokens written down at `mint` before they were made, of which it
    /// is not known whether they were.
    fn begun(&self, mint: &Mint) -> Result<Vec<Withdrawal>, String> {
        let begun = self.site.store.withdrawals_begun(&mint.name).map_err(|e| e.to_string())?;
        Ok(begun.into_iter().filter(|begun| begun.kind == payouts::TOKEN).collect())
    }

    /// Ask those of `mints` that were not reached yet whether they are
    /// there, all at once; and those that are, what became of what was cut
    /// off there: a token made is out then, and one that was not is held
    /// again. A session's service does so by itself, now and then; alone,
    /// nothing else does. Proofs the wallet in `dir` has and its mint calls
    /// spent are struck off then ([`strike_spent`]). Why, for each mint that
    /// is not there.
    fn reach(&self, dir: &Path, mints: Vec<Arc<Mint>>) -> Vec<(String, String)> {
        let (done, answers) = std::sync::mpsc::channel();
        let mut asked: Vec<String> = mints.iter().map(|mint| mint.name.clone()).collect();
        for mint in mints {
            let (done, site, file) = (done.clone(), self.site.clone(), dir.join("wallet.db"));
            self.runtime.spawn(async move {
                let mut there = Ok(());
                if !mint.ready() {
                    there = mint.reach().await;
                }
                if there.is_ok() {
                    payouts::settle(&site, &mint).await;
                    there = strike_spent(&file, &mint).await;
                }
                let _ = done.send((mint.name.clone(), there));
            });
        }
        drop(done);
        let mut away = Vec::new();
        for (name, there) in answers {
            asked.retain(|asked| *asked != name);
            if let Err(e) = there {
                away.push((name, e));
            }
        }
        away.extend(asked.into_iter().map(|name| (name, ENDED.to_string())));
        away
    }

    /// The tokens handed out at `mint` that it, asked now, does not call
    /// spent. Those it does are struck off. For one it did not answer for,
    /// why: that is left for later, since it may have been taken, and so are
    /// those after it, which are not asked about then. (The payment service's
    /// own list, [`payouts::tokens`], would not tell the two apart.)
    fn out(&self, mint: &Arc<Mint>) -> Result<Vec<Result<Out, String>>, String> {
        let (site, mint) = (self.site.clone(), mint.clone());
        self.run(async move {
            let _turn = mint.turn.lock().await;
            let mut out = Vec::new();
            let mut silent = None;
            for token in site.store.tokens_out(Some(&mint.name)).map_err(|e| e.to_string())? {
                let (Some(text), Some(ys)) = (token.token, token.ys) else { continue };
                let token = Out { id: token.id, name: token.quote, text };
                // Of one the service could not read, its mint cannot be asked.
                let inputs = match &silent {
                    _ if ys == "[]" => Ok(Inputs::Unspent),
                    Some(e) => Err(String::clone(e)),
                    None => mint.inputs(&ys).await,
                };
                match inputs {
                    Ok(Inputs::Spent) => struck(&site, &mint, &token).await?,
                    Ok(_) => out.push(Ok(token)),
                    Err(e) => {
                        silent = Some(e.clone());
                        out.push(Err(e));
                    }
                }
            }
            payouts::remember_out(&site, &mint);
            Ok(out)
        })
    }

    /// Have the app's wallet take `token` of `mint`'s in, and strike it off
    /// once that has it, and not before: while it is listed, what became of
    /// it is asked again by the next move. What arrived, in sat.
    fn give(&self, purse: &Purse, mint: &Arc<Mint>, token: Out) -> Result<u64, String> {
        let sat = purse.take(&token.text)?;
        let (site, mint) = (self.site.clone(), mint.clone());
        let off = self.run(async move {
            let _turn = mint.turn.lock().await;
            struck(&site, &mint, &token).await?;
            payouts::remember_out(&site, &mint);
            Ok(())
        });
        // It has arrived all the same: the next move finds it spent.
        if let Err(e) = off {
            tracing::info!(error = %e, "selling: a token taken in not struck off yet");
        }
        Ok(sat)
    }
}

/// A token that is out: the names the store and the wallet know it by, and
/// its text.
struct Out {
    id: String,
    name: Option<String>,
    text: String,
}

/// `token` is redeemed, and out no more. The caller holds the mint's turn.
async fn struck(site: &Site, mint: &Mint, token: &Out) -> Result<(), String> {
    site.store.withdrawal_redeemed(&token.id).map_err(|e| e.to_string())?;
    if let Some(name) = &token.name {
        mint.token_struck(name).await;
    }
    Ok(())
}

/// Strike off, of the proofs the wallet in `file` holds at `mint`, those the
/// mint calls spent: a token with one in it is refused whole. The library
/// (cdk 0.18.3) leaves such behind where a token was cut off while its mint
/// made change for it: it finishes that exchange, and then undoes the token,
/// which gives back the very proofs the exchange took.
async fn strike_spent(file: &PathBuf, mint: &Mint) -> Result<(), String> {
    /// Asked about at once: a mint bounds how many.
    const AT_ONCE: usize = 500;
    let url = MintUrl::from_str(&mint.name).map_err(|e| e.to_string())?;
    let _turn = mint.turn.lock().await;
    let db = WalletSqliteDatabase::new(file).await.map_err(|e| e.to_string())?;
    let held = unspent(&db, url.clone()).await?;
    let client = cdk::wallet::HttpClient::new(url, None);
    let mut spent = Vec::new();
    for held in held.chunks(AT_ONCE) {
        let ys = held.iter().map(|proof| proof.y).collect();
        let asked = tokio::time::timeout(MINT_TIME, client.post_check_state(CheckStateRequest { ys })).await;
        let answer = asked.map_err(|_| "the mint did not answer in time")?.map_err(|e| e.to_string())?;
        let gone = answer.states.iter().filter(|state| state.state == ProofState::Spent).map(|state| state.y);
        spent.extend(gone.filter(|y| held.iter().any(|proof| proof.y == *y)));
    }
    if !spent.is_empty() {
        tracing::warn!(mint = mint.name, proofs = spent.len(), "selling: proofs the mint calls spent struck off");
        db.update_proofs(Vec::new(), spent).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The proofs the wallet of `db` holds at `mint`, to spend.
async fn unspent(db: &WalletSqliteDatabase, mint: MintUrl) -> Result<Vec<ProofInfo>, String> {
    let unspent = Some(vec![ProofState::Unspent]);
    db.get_proofs(Some(mint), Some(CurrencyUnit::Sat), unspent, None).await.map_err(|e| e.to_string())
}

/// The payment service's wallet and store in `dir`, with none of its tasks
/// and nothing served.
async fn alone(dir: &Path) -> Result<Site, String> {
    let store = Arc::new(Store::open(&dir.join("payd.db"))?);
    let settings = [("ACCESS", "paid"), ("PRICE_MSAT_PER_GB", "1")];
    let settings = settings.map(|(key, value)| (key.to_string(), value.to_string())).into();
    let config = Config::from_settings(&settings).map_err(|e| e.to_string())?.ok_or("not a paid exit")?;
    let sold = store.orders(usize::MAX).map_err(|e| e.to_string())?.into_iter().map(|order| order.mint);
    let given = store.withdrawals(usize::MAX).map_err(|e| e.to_string())?.into_iter().map(|given| given.mint);
    let wallets = Arc::new(Wallets::open(dir, &each_once(sold.chain(given))).await?);
    let exit =
        Exit { npub: String::new(), address: Ipv6Addr::UNSPECIFIED, name: String::new(), about: String::new(), country: None };
    let changed = Arc::new(tokio::sync::Notify::new());
    let mut site = Site::new(config, exit, store, sync::Seats::default(), changed);
    let nobody = Arc::new(Seats::new(Session { until: 0, cap: 0, used: 0 }));
    site.desk = Some(Arc::new(Desk::new(wallets, nobody)));
    payouts::start(&site).await;
    Ok(site)
}

/// The mints named, each once: two ways to write one address are one mint.
fn each_once(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut urls = Vec::new();
    names
        .filter(|name| match MintUrl::from_str(name) {
            Ok(url) if !urls.contains(&url) => {
                urls.push(url);
                true
            }
            _ => false,
        })
        .collect()
}

/// What the selling wallet in `dir` holds, with what is out of it on its
/// way to the app's (`{"held": sat, "mints": […]}`): at the session's mints
/// while one is under way, or else at all. No mint is asked. While a move
/// or a start has the wallet, or a session is just ending, `{"moving":
/// true}`: this does not wait.
pub fn held(params: &Value) -> Result<Value, String> {
    let dir = params["dir"].as_str().ok_or("no directory")?;
    let Some(_till) = lock_within(&TILL, Duration::ZERO) else { return Ok(json!({ "moving": true })) };
    let till = match Till::open(Path::new(dir)) {
        Ok(Some(till)) => till,
        Ok(None) => return Ok(json!({ "held": 0, "mints": [] })),
        Err(e) if e == STILL_ENDING => return Ok(json!({ "moving": true })),
        Err(e) => return Err(e),
    };
    let mut mints = Vec::new();
    let mut all = 0u64;
    for mint in till.mints() {
        let sat = till.with_out(mint)?;
        if sat > 0 {
            all = all.saturating_add(sat);
            mints.push(json!({ "mint": mint.name, "sat": sat }));
        }
    }
    Ok(json!({ "held": all, "mints": mints }))
}

/// The app's wallet, as it is asked: its directory and its words.
struct Purse<'a> {
    dir: &'a Path,
    words: &'a str,
}

impl Purse<'_> {
    fn ask(&self, action: &str, params: Value) -> Result<Value, String> {
        let answer = crate::wallet::act(self.dir, self.words, action, &params, now());
        match answer["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(answer),
        }
    }

    /// How much more it may hold, in sat.
    fn room(&self) -> Result<u64, String> {
        self.ask("room", json!({}))?["room"].as_u64().ok_or_else(|| "the wallet does not say its room".into())
    }

    /// Take `token` in, whatever the room: there was room when it was made,
    /// and refused, it would be stranded. What arrived, in sat.
    fn take(&self, token: &str) -> Result<u64, String> {
        Ok(self.ask("receive", json!({ "token": token, "home": true }))?["sat"].as_u64().unwrap_or(0))
    }
}

/// What a move came to so far, and when it is to begin no other token.
struct Tally {
    moved: u64,
    /// Whether the app's wallet has no room for more.
    full: bool,
    /// A line for each mint something went wrong at.
    why: Vec<String>,
    begun: Instant,
    parts: usize,
}

impl Tally {
    /// One token more is to be moved: an error once that is for later.
    fn one_more(&mut self) -> Result<(), String> {
        if self.parts == PARTS || self.begun.elapsed() > LONGEST {
            return Err("there is more than was moved in this time: move the rest next".into());
        }
        self.parts += 1;
        Ok(())
    }
}

/// Move what the selling wallet in `dir` holds into the app's wallet
/// (`wallet_dir`, `words`): first what an earlier move left out there, then
/// what is held, in tokens of [`PROOFS`] proofs at the most, as far as the
/// app's wallet has room. `{"moved": sat, "left": sat, "full": bool,
/// "why": […]}`: what is left (null, where that is not known) stays where
/// it is, for the next time. Whatever goes wrong once something may have
/// moved is in `why`, so that `moved` is always told.
pub fn collect(params: &Value) -> Result<Value, String> {
    let field = |name: &str| params[name].as_str().filter(|text| !text.is_empty());
    let dir = Path::new(field("dir").ok_or("no directory")?);
    let purse = Purse {
        dir: Path::new(field("wallet_dir").ok_or("no directory of the wallet's")?),
        words: field("words").ok_or("there is no wallet to move it to")?,
    };
    let _till = lock(&TILL);
    // A session that ends takes two seconds and a little to.
    let asked = Instant::now();
    let till = loop {
        match Till::open(dir) {
            Err(e) if e == STILL_ENDING && asked.elapsed() < TILL_WAIT * 2 => {
                std::thread::sleep(Duration::from_millis(50));
            }
            opened => break opened?,
        }
    };
    let Some(till) = till else {
        return Ok(json!({ "moved": 0, "left": 0, "full": false, "why": [] }));
    };
    let mut why = Vec::new();
    let mut from = Vec::new();
    for mint in till.mints() {
        let nothing = till.with_out(mint)? == 0 && till.begun(mint)?.is_empty();
        if nothing {
            continue;
        }
        // Before a token is made: the app's wallet would not take it, and
        // it would stay out.
        match crate::wallet::written(&mint.name) {
            Ok(_) => from.push(mint.clone()),
            Err(e) => why.push(format!("{}: {e}", mint.name)),
        }
    }
    let away = till.reach(dir, from.clone());
    from.retain(|mint| away.iter().all(|(name, _)| *name != mint.name));
    why.extend(away.into_iter().map(|(name, e)| format!("{name}: {e}")));
    let mut tally = Tally { moved: 0, full: false, why, begun: Instant::now(), parts: 0 };
    // What the app's wallet was cut off taking in, it finishes first: a
    // token taken a second time would leave it unable to.
    from.retain(|mint| match till.site.store.tokens_out(Some(&mint.name)) {
        Ok(out) if out.is_empty() => true,
        Ok(out) => match purse.ask("finish", json!({ "mint": mint.name })) {
            Ok(finished) => {
                let out = out.iter().fold(0u64, |all, token| all.saturating_add(token.sat));
                tally.moved += finished["sat"].as_u64().unwrap_or(0).min(out);
                true
            }
            Err(e) => {
                tally.why.push(format!("{}: {e}", mint.name));
                false
            }
        },
        Err(e) => {
            tally.why.push(format!("{}: {e}", mint.name));
            false
        }
    });
    // One token that is not taken in is not in the way of the others, nor of
    // what is held.
    for mint in &from {
        let out = till.out(mint).unwrap_or_else(|e| vec![Err(e)]);
        for token in out {
            match token.and_then(|token| tally.one_more().and_then(|()| till.give(&purse, mint, token))) {
                Ok(sat) => tally.moved += sat,
                Err(e) => tally.why.push(format!("{}: {e}", mint.name)),
            }
        }
    }
    for mint in &from {
        if let Err(e) = empty(&till, &purse, dir, mint, &mut tally) {
            tally.why.push(format!("{}: {e}", mint.name));
        }
    }
    let left = till.mints().iter().try_fold(0u64, |all, mint| Ok::<_, String>(all.saturating_add(till.with_out(mint)?)));
    let Tally { moved, full, mut why, .. } = tally;
    let left = left.map_err(|e| why.push(e));
    tracing::info!(moved, ?left, full, "selling: earnings moved to the app's wallet");
    Ok(json!({ "moved": moved, "left": left.ok(), "full": full, "why": why }))
}

/// Move what is held at `mint`, token by token, as far as there is room.
fn empty(till: &Till, purse: &Purse, dir: &Path, mint: &Arc<Mint>, tally: &mut Tally) -> Result<(), String> {
    loop {
        let held = till.held(mint)?;
        if held == 0 {
            return Ok(());
        }
        let room = purse.room()?;
        if room == 0 {
            tally.full = true;
            return Ok(());
        }
        tally.one_more()?;
        let most = part(till, dir, &mint.name)?;
        // None: too little is left to pay the mint's fee with.
        let Some(token) = hand_out(till, &mint.name, held.min(room).min(most))? else { return Ok(()) };
        tally.moved += till.give(purse, mint, token)?;
    }
}

/// The most one token of the wallet in `dir` at `mint` is made for
/// ([`most`]).
fn part(till: &Till, dir: &Path, mint: &str) -> Result<u64, String> {
    let url = MintUrl::from_str(mint).map_err(|e| format!("{mint}: {e}"))?;
    let file = dir.join("wallet.db");
    till.run(async move {
        let db = WalletSqliteDatabase::new(&file).await.map_err(|e| e.to_string())?;
        let keysets = db.get_mint_keysets(url.clone()).await.map_err(|e| e.to_string())?.unwrap_or_default();
        let signs = |id: Id| keysets.iter().any(|keyset| keyset.id == id && keyset.active);
        let proofs = unspent(&db, url).await?;
        Ok(most(&proofs.iter().map(|proof| (proof.proof.amount.to_u64(), signs(proof.proof.keyset_id))).collect::<Vec<_>>()))
    })
}

/// Of `proofs` (what each is worth, and whether its keyset is one the mint
/// signs with still), how much one token is made for, so that it has no
/// more than about [`PROOFS`] of them. The library picks them: of keysets
/// the mint signs with, the largest that make up the sum; but those of a
/// keyset it signs with no more first, and of them rather the small ones.
/// So where there are such, what the smallest come to: no more of them make
/// up as much.
fn most(proofs: &[(u64, bool)]) -> u64 {
    let of = |active: bool| proofs.iter().filter(|proof| proof.1 == active).map(|proof| proof.0).collect::<Vec<_>>();
    let (mut old, mut now) = (of(false), of(true));
    old.sort_unstable();
    now.sort_unstable_by(|a, b| b.cmp(a));
    if old.is_empty() { now } else { old }.iter().take(PROOFS).sum()
}

/// A token of the wallet's at `mint`, worth `sat`, or a little less where
/// the mint's fee has to come out of it. None, where the fee would take
/// more than a third.
fn hand_out(till: &Till, mint: &str, sat: u64) -> Result<Option<Out>, String> {
    for less in LEFT.into_iter().take_while(|less| less.saturating_mul(3) < sat) {
        let (site, mint) = (till.site.clone(), mint.to_string());
        match till.run(async move { payouts::token(&site, Some(&mint), sat - less).await }) {
            // Its name in the wallet is in the store, for the next list.
            Ok((id, _, text)) => return Ok(Some(Out { id, name: None, text })),
            // Refused before anything was asked of the mint, or written.
            Err(e) if e.to_lowercase().contains("insufficient funds") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "earnings_tests.rs"]
mod tests;
