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
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, TryLockError};
use std::time::{Duration, Instant};

use cdk::cdk_database::WalletDatabase;
use cdk::mint_url::MintUrl;
use cdk::nuts::{CurrencyUnit, State as ProofState};
use cdk_sqlite::WalletSqliteDatabase;
use fips_exit_payd::orders::Desk;
use fips_exit_payd::store::Store;
use fips_exit_payd::wallet::{Mint, Wallets};
use fips_exit_payd::{Config, Exit, Site, payouts, sync};
use serde_json::{Value, json};

use super::carrier::{Seats, Session};
use super::{SELLING, TILL, lock, now};

/// Proofs in one token, at the most. The payment service describes a token
/// of 64 (its `MAX_PROOFS`) and no more: a larger one it would list as out
/// for ever, since it could not ask the mint about it. Some room is left,
/// for the mint's fee.
const PROOFS: usize = 48;
/// Tokens made in one [`collect`], at the most.
const PARTS: usize = 16;
/// When no other step is begun: a mint may take 25 seconds for each.
const LONGEST: Duration = Duration::from_secs(60);
/// What is left behind for the mint's fee, tried in turn: the least first.
const LEFT: [u64; 12] = [0, 1, 2, 3, 4, 6, 8, 12, 16, 32, 64, 128];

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
        if let Some(selling) = lock(&SELLING).as_ref() {
            let (runtime, site) = (selling.runtime.handle().clone(), selling.service.site.clone());
            return Ok(Some(Till { runtime, site, _own: None }));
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
        wait.recv().map_err(|_| "the session ended meanwhile".to_string())?
    }

    /// What is held at `mint`, in sat, as the wallet's file has it.
    fn held(&self, mint: &Arc<Mint>) -> Result<u64, String> {
        let mint = mint.clone();
        self.run(async move { Ok(mint.balance().await?.0) })
    }

    /// The same, with the tokens of it that are out: what it would hold if
    /// none had been redeemed.
    fn with_out(&self, mint: &Arc<Mint>) -> Result<u64, String> {
        let out = self.site.store.tokens_out(Some(&mint.name)).map_err(|e| e.to_string())?;
        Ok(out.iter().fold(self.held(mint)?, |all, token| all.saturating_add(token.sat)))
    }

    fn reach(&self, mint: &Arc<Mint>) -> Result<(), String> {
        let mint = mint.clone();
        self.run(async move { mint.reach().await })
    }

    /// The tokens handed out and not known to be spent: each its mint and
    /// its text. Those the mint says are spent are struck off.
    fn out(&self) -> Result<Vec<(String, String)>, String> {
        let site = self.site.clone();
        let tokens = self.run(async move { payouts::tokens(&site).await })?;
        Ok(tokens.into_iter().map(|(mint, _, text, _)| (mint, text)).collect())
    }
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
/// or a start has the wallet, `{"moving": true}`: this does not wait.
pub fn held(params: &Value) -> Result<Value, String> {
    let dir = params["dir"].as_str().ok_or("no directory")?;
    let _till = match TILL.try_lock() {
        Ok(till) => till,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return Ok(json!({ "moving": true })),
    };
    let Some(till) = Till::open(Path::new(dir))? else { return Ok(json!({ "held": 0, "mints": [] })) };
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

/// Move what the selling wallet in `dir` holds into the app's wallet
/// (`wallet_dir`, `words`): first what an earlier move left out there, then
/// what is held, in tokens of [`PROOFS`] proofs at the most, as far as the
/// app's wallet has room. `{"moved": sat, "left": sat, "full": bool,
/// "why": […]}`: what is left stays where it is, for the next time; `why`,
/// a line for each mint something went wrong at.
pub fn collect(params: &Value) -> Result<Value, String> {
    let field = |name: &str| params[name].as_str().filter(|text| !text.is_empty());
    let dir = field("dir").ok_or("no directory")?;
    let purse = Purse {
        dir: Path::new(field("wallet_dir").ok_or("no directory of the wallet's")?),
        words: field("words").ok_or("there is no wallet to move it to")?,
    };
    let _till = lock(&TILL);
    let Some(till) = Till::open(Path::new(dir))? else {
        return Ok(json!({ "moved": 0, "left": 0, "full": false, "why": [] }));
    };
    let begun = Instant::now();
    let mut moved = 0;
    let mut full = false;
    let mut why = Vec::new();
    // Alone, no mint was reached yet: what is known of its keys may be old.
    let mut away = Vec::new();
    for mint in till.mints() {
        if till.with_out(mint)? > 0
            && !mint.ready()
            && let Err(e) = till.reach(mint)
        {
            why.push(format!("{}: {e}", mint.name));
            away.push(mint.name.clone());
        }
    }
    if !till.site.store.tokens_out(None).map_err(|e| e.to_string())?.is_empty() {
        // A receive cut off is finished first, by the wallet it was cut off
        // in: what it took is then spent, and struck off here.
        let _ = purse.ask("balance", json!({}));
        for (mint, token) in till.out()? {
            // One of a mint this session does not name is not asked about,
            // so whether it was taken is not known: for a move without one.
            let named = till.mints().iter().any(|named| named.name == mint);
            if !named || away.contains(&mint) || begun.elapsed() > LONGEST {
                continue;
            }
            match purse.take(&token) {
                Ok(sat) => moved += sat,
                Err(e) => {
                    why.push(format!("{mint}: {e}"));
                    away.push(mint);
                }
            }
        }
    }
    let mut parts = 0;
    for mint in till.mints() {
        while !away.contains(&mint.name) && parts < PARTS && begun.elapsed() < LONGEST {
            let held = till.held(mint)?;
            if held == 0 {
                break;
            }
            let room = purse.room()?;
            if room == 0 {
                full = true;
                break;
            }
            let part = part(&till, Path::new(dir), &mint.name)?;
            parts += 1;
            let done = match hand_out(&till, &mint.name, held.min(room).min(part)) {
                Ok(Some(token)) => purse.take(&token),
                // Too little to pay the mint's fee with.
                Ok(None) => break,
                Err(e) => Err(e),
            };
            match done {
                Ok(sat) => moved += sat,
                Err(e) => {
                    why.push(format!("{}: {e}", mint.name));
                    break;
                }
            }
        }
    }
    // Those taken are struck off, now that their mints say they are spent.
    let _ = till.out();
    let left = till.mints().iter().try_fold(0, |all: u64, mint| Ok::<_, String>(all.saturating_add(till.with_out(mint)?)));
    let left = match left {
        Ok(left) => left,
        // The session is over: what it left is asked for again, without it.
        Err(e) => {
            why.push(e);
            0
        }
    };
    tracing::info!(moved, left, full, "selling: earnings moved to the app's wallet");
    Ok(json!({ "moved": moved, "left": left, "full": full, "why": why }))
}

/// The most one token of the wallet in `dir` at `mint` is made for: what its
/// [`PROOFS`] largest proofs come to.
fn part(till: &Till, dir: &Path, mint: &str) -> Result<u64, String> {
    let url = MintUrl::from_str(mint).map_err(|e| format!("{mint}: {e}"))?;
    let file = dir.join("wallet.db");
    till.run(async move {
        let db = WalletSqliteDatabase::new(&file).await.map_err(|e| e.to_string())?;
        let proofs = db
            .get_proofs(Some(url), Some(CurrencyUnit::Sat), Some(vec![ProofState::Unspent]), None)
            .await
            .map_err(|e| e.to_string())?;
        Ok(largest(proofs.iter().map(|proof| proof.proof.amount.to_u64()).collect()))
    })
}

/// The [`PROOFS`] largest of `amounts`, together.
fn largest(mut amounts: Vec<u64>) -> u64 {
    amounts.sort_unstable_by(|a, b| b.cmp(a));
    amounts.iter().take(PROOFS).sum()
}

/// A token of the wallet's at `mint`, worth `sat`, or a little less where
/// the mint's fee has to come out of it. None, where the fee would take
/// more than a third.
fn hand_out(till: &Till, mint: &str, sat: u64) -> Result<Option<String>, String> {
    for less in LEFT.into_iter().take_while(|less| less.saturating_mul(3) < sat) {
        let (site, mint) = (till.site.clone(), mint.to_string());
        match till.run(async move { payouts::token(&site, Some(&mint), sat - less).await }) {
            Ok((_, _, token)) => return Ok(Some(token)),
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
