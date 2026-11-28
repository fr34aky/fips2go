//! A Cashu wallet in the phone: the trial (stage 7 of fips-exit's
//! `docs/paid-exit.md`, *The phone*). Only with the `wallet` feature.
//!
//! What the trial asks: does the wallet library fips-exit's payment service
//! runs (`cdk`, with its SQLite store) build for the three ABIs, how much
//! does it add to the app, and under which licences. This module gives the
//! library a real call graph (a wallet opened on its store, a mint asked),
//! so that what is measured is what a wallet would link, and nothing the
//! linker drops as unused. It holds nothing and is called by nothing in the
//! app yet.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use cdk::nuts::CurrencyUnit;
use cdk::wallet::{ReceiveOptions, Wallet};
use cdk_sqlite::WalletSqliteDatabase;

/// Open a wallet of `seed` at `mint` on a store in `dir`, and ask the mint
/// what it is: its name, its keysets; with `token`, receive it. JSON.
pub async fn trial(
    dir: &Path,
    mint: &str,
    seed: [u8; 64],
    token: Option<&str>,
) -> Result<serde_json::Value, String> {
    let file = dir.join("wallet-trial.sqlite");
    let db = Arc::new(
        WalletSqliteDatabase::new(&file)
            .await
            .map_err(|e| e.to_string())?,
    );
    let wallet = Wallet::new(mint, CurrencyUnit::Sat, db, seed, None).map_err(|e| e.to_string())?;
    let info = wallet.fetch_mint_info().await.map_err(|e| e.to_string())?;
    let keysets = wallet
        .keysets(Default::default())
        .await
        .map_err(|e| e.to_string())?;
    let received = match token {
        Some(token) => {
            let token = cdk::nuts::Token::from_str(token).map_err(|e| e.to_string())?;
            wallet
                .receive(&token.to_string(), ReceiveOptions::default())
                .await
                .map_err(|e| e.to_string())?
                .to_u64()
        }
        None => 0,
    };
    let balance = wallet
        .total_balance()
        .await
        .map_err(|e| e.to_string())?
        .to_u64();
    Ok(serde_json::json!({
        "mint": info.and_then(|i| i.name),
        "keysets": keysets.len(),
        "received": received,
        "balance": balance,
    }))
}
