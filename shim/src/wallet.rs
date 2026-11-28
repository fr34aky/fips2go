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
use cdk::nuts::{CurrencyUnit, MintQuoteState, PaymentMethod, Token};
use cdk::wallet::types::{OperationData, SendSagaState, WalletSagaState};
use cdk::wallet::{ReceiveOptions, SendOptions, Wallet};
use cdk_sqlite::WalletSqliteDatabase;
use serde_json::{Value, json};

/// The most this wallet holds, in sat.
pub const CAP_SAT: u64 = 20_000;
/// The longest token read, as an exit reads it.
const MAX_TOKEN: usize = crate::shop::MAX_TOKEN;
/// How long anything asked of a mint may take: the library sets no limit
/// of its own on a request.
const MINT_TIME: Duration = Duration::from_secs(25);
/// Tokens given out and remembered, at the most.
const OUT: usize = 64;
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

/// A mint's address as the library writes it, or why it is none.
fn mint_of(mint: &str) -> Result<MintUrl, String> {
    let url =
        MintUrl::from_str(mint.trim()).map_err(|e| format!("that is no mint's address: {e}"))?;
    let text = url.to_string();
    if !(text.starts_with("https://") || text.starts_with("http://")) {
        return Err("a mint's address begins with https://".into());
    }
    Ok(url)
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

    /// Write `out` down, before the token is made. The oldest go where there
    /// are more than [`OUT`]; the library still has them.
    pub fn add(&self, out: Out) -> Result<(), String> {
        let mut outs = self.read();
        outs.retain(|o| o.id != out.id);
        outs.push(out);
        let over = outs.len().saturating_sub(OUT);
        outs.drain(..over);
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
    db: Arc<WalletSqliteDatabase>,
    seed: [u8; 64],
    ledger: Ledger,
}

impl Purse {
    pub async fn open(dir: &Path, words: &str) -> Result<Purse, String> {
        let seed = seed_of(words)?;
        std::fs::create_dir_all(dir).map_err(said)?;
        let db = WalletSqliteDatabase::new(&dir.join("wallet.sqlite"))
            .await
            .map_err(said)?;
        Ok(Purse {
            db: Arc::new(db),
            seed,
            ledger: Ledger::at(dir),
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

    async fn total(&self) -> Result<u64, String> {
        Ok(self.held().await?.values().sum())
    }

    /// Refused where `more` would take the wallet above [`CAP_SAT`].
    async fn under_cap(&self, more: u64) -> Result<(), String> {
        let total = self.total().await?;
        if total.saturating_add(more) > CAP_SAT {
            return Err(format!(
                "this wallet holds {CAP_SAT} sat at the most, and has {total}: {more} more would be too much"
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

    /// What it holds, and what it gave out that is not known to be redeemed.
    pub async fn balance(&self) -> Result<Value, String> {
        let held = self.held().await?;
        let total: u64 = held.values().sum();
        let mints: Vec<Value> = held
            .iter()
            .map(|(mint, sat)| json!({ "mint": mint, "sat": sat }))
            .collect();
        Ok(json!({ "mints": mints, "total": total, "cap": CAP_SAT, "out": self.ledger.read() }))
    }

    /// An invoice for `sat`, from `mint`: what it pays, the mint makes into
    /// money here ([`Purse::top_up_state`]).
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
    pub async fn top_up_state(&self, mint: &str, quote: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        let wallet = self.at(&mint)?;
        let now = within(wallet.check_mint_quote_status(quote)).await?;
        Ok(match now.state {
            MintQuoteState::Unpaid => json!({ "state": "waiting" }),
            MintQuoteState::Issued => {
                json!({ "state": "minted", "sat": now.amount_issued.to_u64() })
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
        if sat == 0 {
            return Err("how much?".into());
        }
        let held = self.held().await?;
        let mut why = format!("this wallet has no {sat} sat at a mint asked for");
        for mint in mints {
            let Ok(url) = mint_of(mint) else { continue };
            if held.get(&url.to_string()).is_none_or(|has| *has < sat) {
                continue;
            }
            let wallet = self.at(&url)?;
            let options = SendOptions {
                include_fee: true,
                ..SendOptions::default()
            };
            let prepared = match within(wallet.prepare_send(Amount::from(sat), options)).await {
                Ok(prepared) => prepared,
                Err(e) => {
                    why = e;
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
            let token = match within(prepared.confirm(None)).await {
                Ok(token) => token.to_string(),
                Err(e) => {
                    // What the library has of it, it finishes or undoes at
                    // its next start; what is written down shows it till then.
                    return Err(format!("the token was not made: {e}"));
                }
            };
            return Ok(json!({ "id": id, "mint": url.to_string(), "sat": sat, "token": token }));
        }
        Err(why)
    }

    /// The token given out as `id`, while the library keeps it.
    pub async fn token(&self, id: &str) -> Result<Option<String>, String> {
        let Ok(name) = id.parse() else {
            return Ok(None);
        };
        let saga = self.db.get_saga(&name).await.map_err(said)?;
        Ok(match saga.map(|s| (s.state, s.data)) {
            Some((
                WalletSagaState::Send(SendSagaState::TokenCreated),
                OperationData::Send(data),
            )) => data.token,
            _ => None,
        })
    }

    /// Ask the mint whether token `id` was redeemed: if so, it is struck off.
    pub async fn settled(&self, id: &str) -> Result<Value, String> {
        let out = self
            .ledger
            .get(id)
            .ok_or("no such token was given out here")?;
        let Ok(name) = id.parse() else {
            return Err("no token's name".into());
        };
        let made = self.token(id).await?.is_some();
        let redeemed = match made {
            true => within(self.at(&mint_of(&out.mint)?)?.check_send_status(name)).await?,
            // The library has no token of that name: it was never made, or it
            // was taken back, or is long redeemed. Nothing of it is out.
            false => true,
        };
        if redeemed {
            self.ledger.strike(id)?;
        }
        Ok(json!({ "redeemed": redeemed && made, "made": made }))
    }

    /// Take token `id` back into the wallet, where nobody redeemed it yet.
    pub async fn take_back(&self, id: &str) -> Result<Value, String> {
        let out = self
            .ledger
            .get(id)
            .ok_or("no such token was given out here")?;
        let Ok(name) = id.parse() else {
            return Err("no token's name".into());
        };
        if self.token(id).await?.is_none() {
            self.ledger.strike(id)?;
            return Ok(json!({ "sat": 0, "had": false }));
        }
        let wallet = self.at(&mint_of(&out.mint)?)?;
        if within(wallet.check_send_status(name)).await? {
            self.ledger.strike(id)?;
            return Err("it was redeemed already: it is not this wallet's any more".into());
        }
        let back = within(wallet.revoke_send(name)).await?.to_u64();
        self.ledger.strike(id)?;
        Ok(json!({ "sat": back, "had": true }))
    }

    /// Receive `token`, of a mint this wallet then has.
    pub async fn receive(&self, token: &str) -> Result<Value, String> {
        let token = token.trim();
        if token.len() > MAX_TOKEN {
            return Err("the token is longer than this wallet reads".into());
        }
        let read = Token::from_str(token).map_err(|e| format!("that is no Cashu token: {e}"))?;
        let sat = read.value().map_err(said)?.to_u64();
        if read.unit().is_some_and(|unit| unit != CurrencyUnit::Sat) {
            return Err("this wallet holds sat only".into());
        }
        self.under_cap(sat).await?;
        let mint = read.mint_url().map_err(said)?;
        let wallet = self.meet(&mint).await?;
        let got = within(wallet.receive(token, ReceiveOptions::default()))
            .await?
            .to_u64();
        Ok(json!({ "sat": got, "mint": mint.to_string() }))
    }

    /// Find again, from the words, what this wallet has at `mint` (NUT-09):
    /// after the words were entered on a new phone.
    pub async fn restore(&self, mint: &str) -> Result<Value, String> {
        let mint = mint_of(mint)?;
        let wallet = self.meet(&mint).await?;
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
        let purse = Purse::open(dir, words).await?;
        match action {
            "balance" => purse.balance().await,
            "top_up" => {
                purse
                    .top_up(&s("mint"), params["sat"].as_u64().unwrap_or(0))
                    .await
            }
            "top_up_state" => purse.top_up_state(&s("mint"), &s("quote")).await,
            "send" => {
                let mints: Vec<String> = params["mints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .take(8)
                    .map(str::to_string)
                    .collect();
                let npub = params["npub"].as_str();
                let package = params["package"].as_str();
                purse
                    .send(
                        &mints,
                        params["sat"].as_u64().unwrap_or(0),
                        npub,
                        package,
                        now,
                    )
                    .await
            }
            "token" => match purse.token(&s("id")).await? {
                Some(token) => Ok(json!({ "token": token })),
                None => Err("the wallet has that token no more".into()),
            },
            "settled" => purse.settled(&s("id")).await,
            "take_back" => purse.take_back(&s("id")).await,
            "receive" => purse.receive(&s("token")).await,
            "restore" => purse.restore(&s("mint")).await,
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
        for i in 0..OUT + 5 {
            ledger.add(out(&i.to_string())).unwrap();
        }
        assert_eq!(ledger.read().len(), OUT);
        assert_eq!(ledger.read()[0].id, "5");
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
        assert_eq!(act("balance", json!({}))["total"], 500);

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
        assert_eq!(act("settled", json!({ "id": id }))["redeemed"], false);
        assert_eq!(act("take_back", json!({ "id": id }))["sat"], 100);
        let back = act("balance", json!({}));
        assert_eq!(back["out"], json!([]));
        assert!(back["total"].as_u64().unwrap() >= 498, "{back}");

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
        assert!(found["unspent"].as_u64().unwrap() >= 440, "{found}");
    }
}
