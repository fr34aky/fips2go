//! Paying an exit with no internet (fips-exit `docs/paying-offline.md`,
//! phase 2): a token of coins the wallet holds, worth more than the price,
//! made without a swap, with blinded messages for the rest. The exit swaps
//! the token at the mint and gives back the mint's signatures on them, which
//! this wallet unblinds into coins of its own.
//!
//! - **Only offline.** With internet the wallet makes an exact token at the
//!   mint, as before: nothing of it is in the exit's hands. The app pays with
//!   change only where Android says there is no internet, or the mint is not
//!   heard.
//! - **The change follows from the words.** Its outputs are the wallet's
//!   own, at the next numbers of its counter for the keyset (NUT-13), so the
//!   mint gives their signatures again (NUT-09): an answer that is lost is
//!   found at the mint, the next time it is reached. What is to come is
//!   written down (`<dir>/wallet-change.json`) before the token is made.
//! - **The keys are the exit's word.** The mint may have changed the keys it
//!   signs with since the wallet last saw it: the exit passes on the ones it
//!   signs with now (`GET /v1/mints/keys`), taken only if they are of their
//!   id (NUT-02), and each signature is checked against them by its DLEQ
//!   proof (NUT-12). Whether they are the mint's only the mint can say: it is
//!   asked when next reached, and a keyset it does not list is set aside, as
//!   any is.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use cdk::Amount;
use cdk::dhke::{blind_message, construct_proofs};
use cdk::mint_url::MintUrl;
use cdk::nuts::{
    BlindSignature, BlindedMessage, CurrencyUnit, KeySet, KeySetInfo, Proof, RestoreRequest, SecretKey,
    State as ProofState,
};
use cdk::secret::Secret;
use cdk::cdk_database::WalletDatabase;
use cdk::wallet::types::ProofInfo;
use cdk::wallet::{SendKind, SendOptions, Wallet};
use fips_exit_proto::change::{NoChange, amounts, due};
use serde_json::{Value, json};

use super::{OUT, Out, Purse, mint_of, said, write_file};

/// The operation coins of other keysets are held under while the library
/// picks a channel's (it takes those first): released once it has, and
/// whenever the wallet is opened, should the app have stopped between.
pub(super) const HELD: &str = "f1b5e7a0-c4a2-4e1d-9b0a-000000c4a221";

/// How long change that never came is looked for at the mint: as long as
/// the exit gives it again.
const KEPT: u64 = 7 * 24 * 60 * 60;

/// Change to come for the token given out as `id`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pending {
    pub id: String,
    pub mint: String,
    /// The keyset its outputs are of, as the exit passed it on.
    pub keyset: KeySet,
    /// The first number of the wallet's counter its outputs are at.
    pub counter: u32,
    pub sat: u64,
    pub at: u64,
}

/// What change is to come.
pub struct Owed {
    file: PathBuf,
}

impl Owed {
    pub fn at(dir: &Path) -> Owed {
        Owed { file: dir.join("wallet-change.json") }
    }

    pub fn read(&self) -> Vec<Pending> {
        std::fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn write(&self, all: &[Pending]) -> Result<(), String> {
        write_file(&self.file, &serde_json::to_vec(all).map_err(said)?)
    }

    fn add(&self, pending: Pending) -> Result<(), String> {
        let mut all = self.read();
        all.retain(|p| p.id != pending.id);
        all.push(pending);
        self.write(&all)
    }

    fn drop(&self, id: &str) -> Result<(), String> {
        let mut all = self.read();
        let before = all.len();
        all.retain(|p| p.id != id);
        if all.len() == before {
            return Ok(());
        }
        self.write(&all)
    }

    pub fn get(&self, id: &str) -> Option<Pending> {
        self.read().into_iter().find(|p| p.id == id)
    }
}

/// The keyset `mint` signs sat with, of what the exit passed on (`all`):
/// found by its address as a mint's is compared, and taken only if its id
/// is of its keys.
pub fn relayed(all: &Value, mint: &MintUrl) -> Result<KeySet, String> {
    let at = all
        .as_object()
        .and_then(|all| all.iter().find(|(url, _)| MintUrl::from_str(url).ok().as_ref() == Some(mint)))
        .map(|(_, keyset)| keyset.clone())
        .ok_or("the exit gives no change at this mint")?;
    let keyset: KeySet = serde_json::from_value(at).map_err(|_| "the exit passed on keys this wallet does not read")?;
    if keyset.unit != CurrencyUnit::Sat {
        return Err("the exit passed on keys of another unit than sat".into());
    }
    keyset.verify_id().map_err(|_| "the keys the exit passed on are not those their id names: they are not taken")?;
    Ok(keyset)
}

impl Pending {
    /// Its outputs, with the secrets and blindings that unblind them: the
    /// wallet's own, at its counter's numbers from [`Pending::counter`].
    fn outputs(&self, seed: &[u8; 64]) -> Result<Vec<(BlindedMessage, Secret, SecretKey)>, String> {
        let mut made = Vec::new();
        for (at, amount) in amounts(self.sat).into_iter().enumerate() {
            let counter = self.counter.checked_add(at as u32).ok_or("a counter beyond counting")?;
            let secret = Secret::from_seed(seed, self.keyset.id, counter).map_err(said)?;
            let blinding = SecretKey::from_seed(seed, self.keyset.id, counter).map_err(said)?;
            let (blinded, blinding) = blind_message(secret.as_bytes(), Some(blinding)).map_err(said)?;
            made.push((BlindedMessage::new(Amount::from(amount), self.keyset.id, blinded), secret, blinding));
        }
        Ok(made)
    }

    /// What an order carries: `{"outputs": [...]}`.
    pub fn asked(&self, seed: &[u8; 64]) -> Result<Value, String> {
        let made = self.outputs(seed)?;
        Ok(json!({ "outputs": made.iter().map(|(output, _, _)| output).collect::<Vec<_>>() }))
    }

    /// The proofs of `signatures`, on its outputs in their order: each
    /// proven to be of the key of its amount (DLEQ, NUT-12).
    fn proofs(&self, seed: &[u8; 64], signatures: Vec<BlindSignature>) -> Result<Vec<Proof>, String> {
        let made = self.outputs(seed)?;
        if signatures.len() != made.len() {
            return Err("more or fewer signatures than outputs".into());
        }
        for (signature, (output, _, _)) in signatures.iter().zip(&made) {
            if signature.amount != output.amount || signature.keyset_id != output.keyset_id {
                return Err("a signature of another amount or keyset than its output".into());
            }
            let key = self.keyset.keys.amount_key(signature.amount).ok_or("a signature of an amount with no key")?;
            if signature.dleq.is_none() || signature.verify_dleq(key, output.blinded_secret).is_err() {
                return Err("a signature is not proven to be of the mint's key (NUT-12)".into());
            }
        }
        let (secrets, blindings): (Vec<Secret>, Vec<SecretKey>) =
            made.into_iter().map(|(_, secret, blinding)| (secret, blinding)).unzip();
        construct_proofs(signatures, blindings, secrets, &self.keyset.keys).map_err(said)
    }
}

impl Purse {
    /// What change is to come.
    pub(super) fn owed(&self) -> Owed {
        Owed::at(&self.dir)
    }

    /// A token for `price` at the first of `mints` where the wallet holds
    /// enough, made of coins it holds without asking the mint (it may not be
    /// reached), worth up to 10 times the price; and outputs for the rest, in
    /// the keyset the exit passed on (`keys`). Written down before it is
    /// made, as any token, with the change to come.
    ///
    /// `channel`: for a payment channel the exit locks (`fund`), of `price`
    /// sat at the most. Its change is the channel's, made and kept with it,
    /// and comes home when it closes: the wallet makes none. Its coins are
    /// all of the keyset passed on, as the channel is planned by its fee
    /// alone; and that keyset is in the answer (`keyset`), with the fee the
    /// wallet knows from the mint where it knows one.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_offline(
        &self,
        mints: &[String],
        price: u64,
        keys: &Value,
        npub: Option<&str>,
        package: Option<&str>,
        channel: bool,
        now: u64,
    ) -> Result<Value, String> {
        if price == 0 {
            return Err("how much?".into());
        }
        if self.ledger.read().len() >= OUT {
            return Err(format!(
                "{OUT} tokens are out and not known to be redeemed: take some back, or ask whether they were, first"
            ));
        }
        let held = self.held().await?;
        let mut why = format!("this wallet has no {price} sat at a mint asked for");
        for mint in mints {
            let Ok(url) = mint_of(mint) else { continue };
            if held.get(&url.to_string()).is_none_or(|has| *has < price) {
                continue;
            }
            let keyset = match relayed(keys, &url) {
                Ok(keyset) => keyset,
                Err(e) => {
                    why = e;
                    continue;
                }
            };
            let wallet = self.at(&url)?;
            match self.send_offline_at(&wallet, &url, &keyset, price, npub, package, channel, now).await {
                Ok(sent) => return Ok(sent),
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_offline_at(
        &self,
        wallet: &Wallet,
        url: &MintUrl,
        keyset: &KeySet,
        price: u64,
        npub: Option<&str>,
        package: Option<&str>,
        channel: bool,
        now: u64,
    ) -> Result<Value, String> {
        // A keyset of the first version names its keys and nothing else: its
        // fee, by which the exit counts the change, would be the exit's word
        // alone. It is taken where the wallet knows it from the mint.
        let known = self.db.get_keyset_by_id(&keyset.id).await.map_err(said)?;
        if known.is_none() && keyset.id.get_version() == cdk::nuts::nut02::KeySetVersion::Version00 {
            return Err(
                "the mint signs with keys this wallet has not seen, whose fee it cannot check with no internet".into(),
            );
        }
        // The keys the change is made in, where the wallet has not seen them:
        // the mint is asked about them when it is next reached. Not as keys
        // the mint signs with now: the library makes its own outputs in the
        // cheapest of those, and these are only the exit's word till then.
        if self.db.get_keys(&keyset.id).await.map_err(said)?.is_none() {
            self.db.add_keys(keyset.clone()).await.map_err(said)?;
        }
        if known.is_none() {
            let info = KeySetInfo {
                id: keyset.id,
                unit: CurrencyUnit::Sat,
                active: false,
                input_fee_ppk: keyset.input_fee_ppk,
                final_expiry: keyset.final_expiry,
            };
            self.db.add_mint_keysets(url.clone(), vec![info]).await.map_err(said)?;
        }
        // A channel's coins are of the keyset it is planned by: those of
        // others are held while the library picks.
        let held = HELD.parse().map_err(said)?;
        let others: Vec<_> = match channel {
            true => wallet
                .get_unspent_proofs()
                .await
                .map_err(said)?
                .iter()
                .filter(|proof| proof.keyset_id != keyset.id)
                .map(|proof| proof.y())
                .collect::<Result<_, _>>()
                .map_err(said)?,
            false => Vec::new(),
        };
        if !others.is_empty() {
            self.db.reserve_proofs(others.clone(), &held).await.map_err(said)?;
        }
        let picked = self.picked(wallet, keyset, price, channel, !others.is_empty()).await;
        if !others.is_empty()
            && let Err(e) = self.db.release_proofs(&held).await
        {
            if let Ok((prepared, _, _)) = picked {
                let _ = prepared.cancel().await;
            }
            return Err(said(e));
        }
        let (prepared, value, sat) = picked?;
        let id = prepared.operation_id().to_string();
        let count = amounts(sat).len() as u32;
        let counter = match count {
            0 => 0,
            count => match self.db.increment_keyset_counter(&keyset.id, count).await {
                Ok(end) => end.saturating_sub(count),
                Err(e) => {
                    let _ = prepared.cancel().await;
                    return Err(said(e));
                }
            },
        };
        let pending = Pending { id: id.clone(), mint: url.to_string(), keyset: keyset.clone(), counter, sat, at: now };
        let change = match pending.asked(&self.seed) {
            Ok(change) => change,
            Err(e) => {
                let _ = prepared.cancel().await;
                return Err(e);
            }
        };
        // Written down before the token is made: the change it is to bring,
        // and the token.
        let out = Out {
            id: id.clone(),
            mint: url.to_string(),
            sat: value,
            npub: npub.map(str::to_string),
            package: package.map(str::to_string),
            at: now,
            arrived: None,
            session: None,
        };
        let kept = match sat {
            0 => Ok(()),
            _ => self.owed().add(pending),
        };
        if let Err(e) = kept.and_then(|()| self.ledger.add(out)) {
            let _ = prepared.cancel().await;
            let _ = self.owed().drop(&id);
            return Err(format!("what is given out could not be written down, so nothing is: {e}"));
        }
        let token = match prepared.confirm(None).await {
            Ok(token) => super::bare(token).to_string(),
            Err(e) => return Err(format!("the token was not made: {e}")),
        };
        let mut sent = json!({ "id": id, "mint": url.to_string(), "sat": value, "token": token, "change_sat": sat });
        if sat > 0 {
            sent["change"] = change;
        }
        if channel {
            // Its fee as the mint gave it, where the wallet has it: that of a
            // keyset of the first version is not named by its id.
            let mut planned = keyset.clone();
            if let Some(known) = known.filter(|_| keyset.id.get_version() == cdk::nuts::nut02::KeySetVersion::Version00) {
                planned.input_fee_ppk = known.input_fee_ppk;
                planned.final_expiry = known.final_expiry;
            }
            sent["keyset"] = serde_json::to_value(&planned).map_err(said)?;
        }
        Ok(sent)
    }

    /// The library's coins for a token of `price` at `wallet`, prepared;
    /// their value, and the change due for them. `held`: coins of keysets
    /// other than `keyset` are held out of its reach.
    async fn picked<'w>(
        &self,
        wallet: &'w Wallet,
        keyset: &KeySet,
        price: u64,
        channel: bool,
        held: bool,
    ) -> Result<(cdk::wallet::PreparedSend<'w>, u64, u64), String> {
        let most = fips_exit_proto::change::MOST_TIMES_THE_PRICE.saturating_mul(price);
        let too_much = || {
            format!(
                "the coins this wallet holds make no token for {price} sat that the exit gives change for \
                 ({most} sat at the most)"
            )
        };
        // The library's coins for `target`, the least it has over that; and
        // where they do not pay the price and their fee too, for the price
        // and that fee. The library's own count of the fee is of a token
        // split for the price, not of the coins it takes.
        let mut target = price;
        loop {
            let options = SendOptions {
                send_kind: SendKind::OfflineTolerance(Amount::from(most.saturating_sub(target))),
                include_fee: false,
                ..SendOptions::default()
            };
            let prepared = match wallet.prepare_send(Amount::from(target), options).await {
                Ok(prepared) => prepared,
                Err(cdk::Error::InsufficientFunds) => {
                    let has = wallet.total_balance().await.map_err(said)?.to_u64();
                    return Err(match has < target {
                        true if held => format!(
                            "this wallet has no {price} sat and the mint's fee for it here in coins of the keys the \
                             mint signs with now: with no internet, a channel is made only of those"
                        ),
                        true => format!("this wallet has no {price} sat and the mint's fee for it here"),
                        false => too_much(),
                    });
                }
                Err(e) => return Err(said(e)),
            };
            let value: u64 = prepared.proofs().iter().map(|proof| proof.amount.to_u64()).sum();
            let fee = match self.fee_of(&prepared.proofs()).await {
                Ok(fee) => fee,
                Err(e) => {
                    let _ = prepared.cancel().await;
                    return Err(e);
                }
            };
            // A channel's coins are of the keyset it is planned by: the
            // library takes those of older keysets first, where it has any.
            if channel && prepared.proofs().iter().any(|proof| proof.keyset_id != keyset.id) {
                let _ = prepared.cancel().await;
                return Err(
                    "some of the coins this wallet holds here are of keys the mint signed with before: with no \
                     internet, a channel is made only of coins of the keys it signs with now"
                        .into(),
                );
            }
            match due(value, fee, price) {
                // A channel's change is its own.
                Ok(_) if channel => return Ok((prepared, value, 0)),
                Ok(sat) => return Ok((prepared, value, sat)),
                Err(NoChange::TooMuch) => {
                    let _ = prepared.cancel().await;
                    return Err(too_much());
                }
                // These are under `price + fee`, and so is all it has under
                // that: what it takes next is more.
                Err(NoChange::TooLittle) => {
                    let _ = prepared.cancel().await;
                    target = price.saturating_add(fee);
                    if target > most {
                        return Err(too_much());
                    }
                }
            }
        }
    }

    /// The fee to swap `proofs`, as the mint and the exit count it.
    async fn fee_of(&self, proofs: &[Proof]) -> Result<u64, String> {
        let mut fees = Vec::new();
        for proof in proofs {
            let info = self.db.get_keyset_by_id(&proof.keyset_id).await.map_err(said)?;
            fees.push(info.ok_or("a coin of a keyset this wallet knows nothing of")?.input_fee_ppk);
        }
        Ok(fips_exit_proto::change::fee(fees))
    }

    /// What is to be sent with the token given out as `id`, again: the same
    /// outputs.
    pub fn change_asked(&self, id: &str) -> Result<Option<Value>, String> {
        self.owed().get(id).map(|pending| pending.asked(&self.seed)).transpose()
    }

    /// The change that came for the token given out as `id` (an answer's
    /// `change`): checked, unblinded, and the wallet's.
    pub async fn change_came(&self, id: &str, given: &Value) -> Result<Value, String> {
        let pending = self.owed().get(id).ok_or("no change is to come for that token")?;
        let theirs: Vec<BlindedMessage> =
            serde_json::from_value(given["outputs"].clone()).map_err(|_| "the answer names no outputs of the change")?;
        let ours: Vec<BlindedMessage> = pending.outputs(&self.seed)?.into_iter().map(|(output, _, _)| output).collect();
        if theirs != ours {
            return Err("the change was given for other outputs than this wallet's".into());
        }
        let signatures: Vec<BlindSignature> = serde_json::from_value(given["signatures"].clone())
            .map_err(|_| "the answer carries no signatures of the change")?;
        let proofs = pending.proofs(&self.seed, signatures)?;
        self.keep_change(&pending, proofs).await
    }

    /// `proofs` of the change `pending`, into the wallet: those it has not
    /// already, which may be spent, or on their way to be, since.
    async fn keep_change(&self, pending: &Pending, proofs: Vec<Proof>) -> Result<Value, String> {
        let url = mint_of(&pending.mint)?;
        let mut infos = Vec::new();
        for proof in proofs {
            infos.push(ProofInfo::new(proof, url.clone(), ProofState::Unspent, CurrencyUnit::Sat).map_err(said)?);
        }
        let had: Vec<_> = self
            .db
            .get_proofs_by_ys(infos.iter().map(|info| info.y).collect())
            .await
            .map_err(said)?
            .into_iter()
            .map(|info| info.y)
            .collect();
        infos.retain(|info| !had.contains(&info.y));
        if !infos.is_empty() {
            self.db.update_proofs(infos, vec![]).await.map_err(said)?;
        }
        self.owed().drop(&pending.id)?;
        Ok(json!({ "sat": pending.sat }))
    }

    /// The change to come at `wallet`'s mint, asked of the mint (NUT-09):
    /// whatever it signed is the wallet's. Change the mint never signed, and
    /// whose token is out no more, is let go after [`KEPT`]: the exit swapped
    /// the token without it, or the keys it was made in were not the mint's.
    /// The change of a token taken back goes at once.
    pub(super) async fn change_found(&self, wallet: &Wallet, now: u64) -> Result<u64, String> {
        let mut found = 0;
        for pending in self.owed().read() {
            if mint_of(&pending.mint).ok().as_ref() != Some(&wallet.mint_url) {
                continue;
            }
            match self.change_found_of(wallet, &pending).await {
                Ok(Some(sat)) => found += sat,
                // The mint's word that it signed none of it.
                Ok(None) if now.saturating_sub(pending.at) > KEPT && self.ledger.get(&pending.id).is_none() => {
                    tracing::warn!("change of {} sat never signed at {}: let go", pending.sat, pending.mint);
                    self.owed().drop(&pending.id)?;
                }
                Ok(None) => {}
                // Not heard: nothing more is asked of it this time.
                Err((why, true)) => return Err(why),
                Err((why, false)) => {
                    tracing::warn!("change of {} sat at {} not looked for: {why}", pending.sat, pending.mint);
                }
            }
        }
        Ok(found)
    }

    /// The change `pending`, if the mint signed it; where it is not known,
    /// whether the mint gave no answer.
    async fn change_found_of(&self, wallet: &Wallet, pending: &Pending) -> Result<Option<u64>, (String, bool)> {
        let ours = |e: String| (e, false);
        let made = pending.outputs(&self.seed).map_err(ours)?;
        let outputs: Vec<BlindedMessage> = made.into_iter().map(|(output, _, _)| output).collect();
        let request = RestoreRequest { outputs: outputs.clone() };
        let restored = match tokio::time::timeout(super::MINT_TIME, wallet.mint_connector().post_restore(request)).await {
            Ok(Ok(restored)) => restored,
            Ok(Err(e)) => return Err((said(&e), super::not_heard(&e))),
            Err(_) => return Err(("the mint did not answer in time".into(), true)),
        };
        let signed: Option<Vec<BlindSignature>> = outputs
            .iter()
            .map(|output| {
                restored
                    .outputs
                    .iter()
                    .position(|theirs| theirs.blinded_secret == output.blinded_secret)
                    .and_then(|at| restored.signatures.get(at).cloned())
            })
            .collect();
        let Some(signatures) = signed else { return Ok(None) };
        let proofs = pending.proofs(&self.seed, signatures).map_err(ours)?;
        self.keep_change(pending, proofs).await.map_err(ours)?;
        Ok(Some(pending.sat))
    }

    /// The change of the token given out as `id` is not to come: it was
    /// taken back, and nobody swapped it.
    pub(super) fn change_not_to_come(&self, id: &str) -> Result<(), String> {
        self.owed().drop(id)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use cdk::nuts::{SwapRequest, Token};
    use cdk::wallet::{HttpClient, MintConnector};

    use super::super::{act, new_words, seed_of};
    use super::*;

    /// A mint of the test's own: its keys, and the keyset they make.
    struct Signer {
        secrets: std::collections::BTreeMap<Amount, SecretKey>,
        keyset: KeySet,
    }

    impl Signer {
        fn new(input_fee_ppk: u64) -> Signer {
            let secrets: std::collections::BTreeMap<Amount, SecretKey> =
                (0..12).map(|bit| (Amount::from(1u64 << bit), SecretKey::generate())).collect();
            let keys = cdk::nuts::Keys::new(secrets.iter().map(|(amount, k)| (*amount, k.public_key())).collect());
            let id = cdk::nuts::Id::v2_from_data(&keys, &CurrencyUnit::Sat, input_fee_ppk, None);
            let keyset =
                KeySet { id, unit: CurrencyUnit::Sat, active: Some(true), keys, input_fee_ppk, final_expiry: None };
            Signer { secrets, keyset }
        }

        /// One whose keyset id is of the first version: of its keys alone.
        fn v1(input_fee_ppk: u64) -> Signer {
            let mut signer = Signer::new(input_fee_ppk);
            signer.keyset.id = cdk::nuts::Id::v1_from_keys(&signer.keyset.keys);
            signer
        }

        fn sign(&self, outputs: &[BlindedMessage]) -> Vec<BlindSignature> {
            outputs
                .iter()
                .map(|output| {
                    let k = &self.secrets[&output.amount];
                    let c = cdk::dhke::sign_message(k, &output.blinded_secret).unwrap();
                    BlindSignature::new(output.amount, c, output.keyset_id, &output.blinded_secret, k).unwrap()
                })
                .collect()
        }

        /// A coin of `amount`.
        fn coin(&self, amount: u64) -> Proof {
            let secret = Secret::generate();
            let (blinded, r) = blind_message(secret.as_bytes(), None).unwrap();
            let signed = self.sign(&[BlindedMessage::new(Amount::from(amount), self.keyset.id, blinded)]);
            construct_proofs(signed, vec![r], vec![secret], &self.keyset.keys).unwrap().remove(0)
        }
    }

    fn seed(byte: u8) -> [u8; 64] {
        [byte; 64]
    }

    #[test]
    fn the_change_is_of_the_words_and_proven_by_the_mint() {
        let mint = Signer::new(0);
        let pending = Pending {
            id: "op".into(),
            mint: "http://mint.example".into(),
            keyset: mint.keyset.clone(),
            counter: 5,
            sat: 413,
            at: 1,
        };
        let asked = pending.asked(&seed(1)).unwrap();
        // The same words make the same outputs; others, others.
        assert_eq!(asked, pending.asked(&seed(1)).unwrap());
        assert_ne!(asked, pending.asked(&seed(2)).unwrap());
        let outputs: Vec<BlindedMessage> = serde_json::from_value(asked["outputs"].clone()).unwrap();
        assert_eq!(outputs.iter().map(|o| o.amount.to_u64()).collect::<Vec<_>>(), amounts(413));
        assert!(outputs.iter().all(|o| o.keyset_id == mint.keyset.id));
        // At the counter's numbers, as a NUT-09 restore looks for them.
        let first = Secret::from_seed(&seed(1), mint.keyset.id, 5).unwrap();
        let r = SecretKey::from_seed(&seed(1), mint.keyset.id, 5).unwrap();
        assert_eq!(blind_message(first.as_bytes(), Some(r)).unwrap().0, outputs[0].blinded_secret);

        let signed = mint.sign(&outputs);
        let proofs = pending.proofs(&seed(1), signed.clone()).unwrap();
        assert_eq!(proofs.iter().map(|p| p.amount.to_u64()).sum::<u64>(), 413);
        for (proof, k) in proofs.iter().map(|p| (p, &mint.secrets[&p.amount])) {
            let y = cdk::dhke::hash_to_curve(proof.secret.as_bytes()).unwrap();
            assert_eq!(cdk::dhke::sign_message(k, &y).unwrap(), proof.c, "a coin of the mint's key");
        }
        // Not without proof that they are of the mint's keys, nor of others'.
        let mut bare = signed.clone();
        bare[0].dleq = None;
        assert!(pending.proofs(&seed(1), bare).is_err());
        let other = Signer::new(0);
        let mut forged = signed.clone();
        forged[1] = other.sign(&outputs[1..2]).remove(0);
        forged[1].keyset_id = mint.keyset.id;
        assert!(pending.proofs(&seed(1), forged).is_err());
        assert!(pending.proofs(&seed(1), signed[1..].to_vec()).is_err());
        let mut swapped = signed.clone();
        swapped.swap(0, 1);
        assert!(pending.proofs(&seed(1), swapped).is_err());
    }

    #[test]
    fn the_keys_passed_on_are_taken_only_if_of_their_id() {
        let mint = Signer::new(100);
        let url = MintUrl::from_str("https://mint.example/").unwrap();
        let all = json!({ "https://Mint.example": mint.keyset });
        assert_eq!(relayed(&all, &url).unwrap(), mint.keyset);
        assert!(relayed(&json!({ "https://other.example": mint.keyset }), &url).is_err());
        assert!(relayed(&json!([]), &url).is_err());
        // A fee, a key, or a unit other than the id says: not taken.
        let mut cheaper = mint.keyset.clone();
        cheaper.input_fee_ppk = 0;
        assert!(relayed(&json!({ "https://mint.example": cheaper }), &url).is_err());
        let mut keys: std::collections::BTreeMap<Amount, cdk::nuts::PublicKey> =
            mint.keyset.keys.iter().map(|(a, k)| (*a, *k)).collect();
        keys.insert(Amount::from(1), SecretKey::generate().public_key());
        let mut swapped = mint.keyset.clone();
        swapped.keys = cdk::nuts::Keys::new(keys);
        assert!(relayed(&json!({ "https://mint.example": swapped }), &url).is_err());
        let mut usd = mint.keyset.clone();
        usd.unit = CurrencyUnit::Usd;
        assert!(relayed(&json!({ "https://mint.example": usd }), &url).is_err());
    }

    /// A keyset of the first version names only its keys: its fee, if the
    /// wallet has not seen it, is the exit's word alone, and no change is
    /// made in it. One the wallet knows, it pays with.
    #[test]
    fn keys_whose_fee_the_wallet_cannot_check_make_no_change() {
        let dir = std::env::temp_dir().join(format!("fips-wallet-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let words = new_words().unwrap();
        let url = "http://127.0.0.1:9";
        let known = Signer::v1(0);
        holding(&dir, &words, url, &known, &[512]);
        let call = |action: &str, params: Value| act(&dir, &words, action, &params, 1);
        let unseen = Signer::v1(0);
        let refused = call("send_offline", json!({ "mints": [url], "sat": 99, "keys": { url: unseen.keyset } }));
        assert!(refused["error"].as_str().unwrap().contains("cannot check"), "{refused}");
        assert!(Owed::at(&dir).read().is_empty() && super::super::Ledger::at(&dir).read().is_empty());
        let sent = call("send_offline", json!({ "mints": [url], "sat": 99, "keys": { url: known.keyset } }));
        assert_eq!(sent["change_sat"], 413, "{sent}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A token for a channel the exit locks: no change of the wallet's (the
    /// channel's is its own), the keys it is planned by in the answer, and
    /// only coins of those keys.
    #[test]
    fn a_token_for_a_channel_has_no_change_of_the_wallets_and_coins_of_one_keyset() {
        let dir = std::env::temp_dir().join(format!("fips-wallet-channel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let words = new_words().unwrap();
        let url = "http://127.0.0.1:9";
        let mint = Signer::new(100);
        holding(&dir, &words, url, &mint, &[512]);
        let call = |action: &str, params: Value| act(&dir, &words, action, &params, 1);
        let keys = json!({ url: mint.keyset });
        let sent = call(
            "send_offline",
            json!({ "mints": [url], "sat": 300, "keys": keys, "npub": "npub1x", "package": "channel", "for_channel": true }),
        );
        assert_eq!((sent["sat"].as_u64(), sent["change_sat"].as_u64()), (Some(512), Some(0)), "{sent}");
        assert!(sent.get("change").is_none() && Owed::at(&dir).read().is_empty());
        assert_eq!(sent["keyset"], serde_json::to_value(&mint.keyset).unwrap());
        assert_eq!(super::super::Ledger::at(&dir).get(sent["id"].as_str().unwrap()).unwrap().sat, 512);
        // Coins of keys the mint signed with before, which the library takes
        // first: held out of a channel's. Without them too little, it is
        // said so, and they are the wallet's to spend, as before.
        let older = Signer::new(0);
        holding(&dir, &words, url, &older, &[64]);
        holding(&dir, &words, url, &mint, &[256]);
        let unspent = |id: cdk::nuts::Id| {
            block(async {
                let purse = Purse::open(&dir, &words, 1).await.unwrap();
                let wallet = purse.at(&MintUrl::from_str(url).unwrap()).unwrap();
                let proofs = wallet.get_unspent_proofs().await.unwrap();
                proofs.iter().filter(|proof| proof.keyset_id == id).map(|proof| proof.amount.to_u64()).sum::<u64>()
            })
        };
        block(async {
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            let mut info = purse.db.get_keyset_by_id(&older.keyset.id).await.unwrap().unwrap();
            info.active = false;
            purse.db.add_mint_keysets(MintUrl::from_str(url).unwrap(), vec![info]).await.unwrap();
        });
        let short = call("send_offline", json!({ "mints": [url], "sat": 300, "keys": keys, "for_channel": true }));
        assert!(short["error"].as_str().unwrap().contains("keys the mint signs with now"), "{short}");
        assert_eq!((unspent(older.keyset.id), unspent(mint.keyset.id)), (64, 256));
        holding(&dir, &words, url, &mint, &[512]);
        let sent = call("send_offline", json!({ "mints": [url], "sat": 300, "keys": keys, "for_channel": true }));
        // Not 64 and 256, as the library would have it: the 512 alone.
        assert_eq!(sent["sat"].as_u64(), Some(512), "{sent}");
        assert_eq!((unspent(older.keyset.id), unspent(mint.keyset.id)), (64, 256));
        assert_eq!(super::super::Ledger::at(&dir).read().len(), 2);
        // Held when the app stopped: let go when the wallet is next opened.
        block(async {
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            let wallet = purse.at(&MintUrl::from_str(url).unwrap()).unwrap();
            let ys = wallet.get_unspent_proofs().await.unwrap().iter().map(|proof| proof.y().unwrap()).collect();
            purse.db.reserve_proofs(ys, &HELD.parse().unwrap()).await.unwrap();
        });
        assert_eq!((unspent(older.keyset.id), unspent(mint.keyset.id)), (64, 256));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wallet with `coins` of `mint`'s at `url`, where no mint answers.
    fn holding(dir: &Path, words: &str, url: &str, mint: &Signer, coins: &[u64]) {
        block(async {
            let purse = Purse::open(dir, words, 1).await.unwrap();
            let url = MintUrl::from_str(url).unwrap();
            purse.db.add_mint(url.clone(), None).await.unwrap();
            let info = KeySetInfo {
                id: mint.keyset.id,
                unit: CurrencyUnit::Sat,
                active: true,
                input_fee_ppk: mint.keyset.input_fee_ppk,
                final_expiry: None,
            };
            if purse.db.get_keys(&mint.keyset.id).await.unwrap().is_none() {
                purse.db.add_mint_keysets(url.clone(), vec![info]).await.unwrap();
                purse.db.add_keys(mint.keyset.clone()).await.unwrap();
            }
            let held = coins
                .iter()
                .map(|amount| ProofInfo::new(mint.coin(*amount), url.clone(), ProofState::Unspent, CurrencyUnit::Sat).unwrap())
                .collect();
            purse.db.update_proofs(held, vec![]).await.unwrap();
        });
    }

    #[test]
    fn a_wallet_with_no_way_to_its_mint_pays_and_gets_its_change() {
        let dir = std::env::temp_dir().join(format!("fips-wallet-offline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let words = new_words().unwrap();
        // Nothing answers there.
        let url = "http://127.0.0.1:9";
        let mint = Signer::new(400);
        holding(&dir, &words, url, &mint, &[512, 4]);
        let keys = json!({ url: mint.keyset });
        let call = |action: &str, params: Value| act(&dir, &words, action, &params, 1);

        // Made at the mint, as with internet: not heard, and said so.
        let online = call("send", json!({ "mints": [url], "sat": 99 }));
        assert_eq!(online["unheard"], true, "{online}");
        assert!(super::super::Ledger::at(&dir).read().is_empty());

        // A token of more than 10 times the price is not made, and nothing
        // of it is out.
        let much = call("send_offline", json!({ "mints": [url], "sat": 30, "keys": keys }));
        assert!(much["error"].as_str().unwrap().contains("change for"), "{much}");
        // Nor one of more than it holds, with the fee.
        let more = call("send_offline", json!({ "mints": [url], "sat": 516, "keys": keys }));
        assert!(more["error"].as_str().unwrap().contains("fee"), "{more}");
        // Nor where the exit passed on no keys of this mint.
        let none = call("send_offline", json!({ "mints": [url], "sat": 99, "keys": {} }));
        assert!(none["error"].as_str().unwrap().contains("no change"), "{none}");
        assert!(Owed::at(&dir).read().is_empty() && super::super::Ledger::at(&dir).read().is_empty());

        // An exact one asks for no change.
        let exact = call("send_offline", json!({ "mints": [url], "sat": 3, "keys": keys }));
        assert_eq!((exact["sat"].as_u64(), exact["change_sat"].as_u64()), (Some(4), Some(0)), "{exact}");
        assert!(exact.get("change").is_none() && Owed::at(&dir).read().is_empty());

        let sent = call("send_offline", json!({ "mints": [url], "sat": 99, "keys": keys, "npub": "npub1x", "package": "p" }));
        assert!(sent["error"].is_null(), "{sent}");
        // 512, less its fee of 1 and the price.
        assert_eq!((sent["sat"].as_u64(), sent["change_sat"].as_u64()), (Some(512), Some(412)));
        let out = super::super::Ledger::at(&dir).get(sent["id"].as_str().unwrap()).unwrap();
        assert_eq!((out.sat, out.npub.as_deref(), out.package.as_deref()), (512, Some("npub1x"), Some("p")));
        let again = call("token", json!({ "id": sent["id"] }));
        assert_eq!((&again["token"], &again["change"]), (&sent["token"], &sent["change"]));

        // The exit's answer: the mint's signatures on the change.
        let outputs: Vec<BlindedMessage> = serde_json::from_value(sent["change"]["outputs"].clone()).unwrap();
        let given = json!({ "outputs": outputs, "signatures": mint.sign(&outputs) });
        // Not for other outputs than the wallet's.
        let mut other = given.clone();
        other["outputs"][0]["B_"] = json!(SecretKey::generate().public_key());
        assert!(call("change_came", json!({ "id": sent["id"], "change": other }))["error"].is_string());
        let came = call("change_came", json!({ "id": sent["id"], "change": given }));
        assert_eq!(came, json!({ "sat": 412, "fresh": true }));
        assert!(Owed::at(&dir).read().is_empty());
        // Found again (its entry not struck, say), the change's coins are
        // left as they are: here on their way to be spent.
        let pending = Pending {
            id: sent["id"].as_str().unwrap().into(),
            mint: url.into(),
            keyset: mint.keyset.clone(),
            counter: 0,
            sat: 412,
            at: 1,
        };
        let ys: Vec<_> = pending
            .proofs(&seed_of(&words).unwrap(), mint.sign(&outputs))
            .unwrap()
            .iter()
            .map(|proof| proof.y().unwrap())
            .collect();
        block(async {
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            purse.db.update_proofs_state(ys.clone(), ProofState::Reserved).await.unwrap();
            purse.owed().add(pending.clone()).unwrap();
        });
        assert_eq!(call("change_came", json!({ "id": sent["id"], "change": given }))["sat"], 412);
        let states = block(async {
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            purse.db.get_proofs_by_ys(ys.clone()).await.unwrap().into_iter().map(|p| p.state).collect::<Vec<_>>()
        });
        assert!(states.len() == ys.len() && states.iter().all(|s| *s == ProofState::Reserved), "{states:?}");
        block(async {
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            purse.db.update_proofs_state(ys, ProofState::Unspent).await.unwrap();
        });
        let held = block(async { Purse::open(&dir, &words, 1).await.unwrap().held().await.unwrap() });
        assert_eq!(held.values().sum::<u64>(), 412);
        // Its outputs are not made again: the counter went on.
        holding(&dir, &words, url, &mint, &[256]);
        let next = call("send_offline", json!({ "mints": [url], "sat": 100, "keys": keys }));
        let first: Vec<BlindedMessage> = serde_json::from_value(next["change"]["outputs"].clone()).unwrap();
        assert!(first.iter().all(|o| !outputs.iter().any(|p| p.blinded_secret == o.blinded_secret)), "{next}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An exit passed the wallet's change on to the mint, so it has seen the
    /// blinded messages. Paid with those very coins later, it must not be
    /// able to tell them by their blinding factors: that would tie the two
    /// purchases together, whoever makes the second.
    #[test]
    fn a_coin_that_was_change_does_not_say_so_when_it_is_spent() {
        let dir = std::env::temp_dir().join(format!("fips-wallet-unlinked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let words = new_words().unwrap();
        let url = "http://127.0.0.1:9";
        let mint = Signer::new(400);
        holding(&dir, &words, url, &mint, &[512]);
        let keys = json!({ url: mint.keyset });
        let call = |action: &str, params: Value| act(&dir, &words, action, &params, 1);
        let first = call("send_offline", json!({ "mints": [url], "sat": 99, "keys": keys }));
        let outputs: Vec<BlindedMessage> = serde_json::from_value(first["change"]["outputs"].clone()).unwrap();
        let given = json!({ "outputs": outputs, "signatures": mint.sign(&outputs) });
        assert_eq!(call("change_came", json!({ "id": first["id"], "change": given }))["sat"], 412);

        // All it holds now is that change.
        let second = call("send_offline", json!({ "mints": [url], "sat": 100, "keys": keys }));
        let again = call("token", json!({ "id": second["id"] }));
        let info = KeySetInfo {
            id: mint.keyset.id,
            unit: CurrencyUnit::Sat,
            active: true,
            input_fee_ppk: 400,
            final_expiry: None,
        };
        for token in [&second["token"], &again["token"]] {
            let token = Token::from_str(token.as_str().unwrap_or_else(|| panic!("{second} {again}"))).unwrap();
            let proofs = token.proofs(std::slice::from_ref(&info)).unwrap();
            assert!(!proofs.is_empty());
            for proof in proofs {
                let told = proof.dleq.is_some_and(|dleq| {
                    let (blinded, _) = blind_message(proof.secret.as_bytes(), Some(dleq.r)).unwrap();
                    outputs.iter().any(|output| output.blinded_secret == blinded)
                });
                assert!(!told, "the coin names the purchase it was change of");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A way to the mint at `upstream` that the test closes, as the phone's
    /// internet goes: what it does with no way to the mint, it does with none.
    fn relay(upstream: SocketAddr) -> (String, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let open = Arc::new(AtomicBool::new(true));
        let is_open = open.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if !is_open.load(Ordering::SeqCst) {
                    drop(client);
                    continue;
                }
                let Ok(mint) = TcpStream::connect(upstream) else { continue };
                let (mut a, mut b) = (client.try_clone().unwrap(), mint.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut a, &mut b);
                    let _ = b.shutdown(std::net::Shutdown::Write);
                });
                let (mut c, mut d) = (mint, client);
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut c, &mut d);
                    let _ = d.shutdown(std::net::Shutdown::Write);
                });
            }
        });
        (url, open)
    }

    fn block<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    /// What the exit passes on of the mint at `mint`, under the name `as_named`.
    fn passed_on(mint: &str, as_named: &str) -> Value {
        let client = HttpClient::new(MintUrl::from_str(mint).unwrap(), None);
        let infos = block(client.get_mint_keysets()).unwrap().keysets;
        let info = infos.iter().filter(|i| i.active && i.unit == CurrencyUnit::Sat).min_by_key(|i| i.input_fee_ppk).unwrap();
        let keyset = block(client.get_mint_keyset(info.id)).unwrap();
        json!({ as_named: keyset })
    }

    /// The exit's swap of `token` for `price`: its own outputs, and the
    /// buyer's change. The mint's signatures on the change.
    fn exit_swaps(mint: &str, token: &str, price: u64, change: &Value) -> Vec<BlindSignature> {
        let client = HttpClient::new(MintUrl::from_str(mint).unwrap(), None);
        let infos = block(client.get_mint_keysets()).unwrap().keysets;
        let inputs = Token::from_str(token).unwrap().proofs(&infos).unwrap();
        let theirs: Vec<BlindedMessage> = serde_json::from_value(change["outputs"].clone()).unwrap_or_default();
        let id = theirs.first().map_or(inputs[0].keyset_id, |output| output.keyset_id);
        let mut outputs: Vec<BlindedMessage> = amounts(price)
            .into_iter()
            .map(|amount| {
                let secret = Secret::generate();
                let (blinded, _) = blind_message(secret.as_bytes(), None).unwrap();
                BlindedMessage::new(Amount::from(amount), id, blinded)
            })
            .collect();
        outputs.extend(theirs.iter().cloned());
        let signed = block(client.post_swap(SwapRequest::new(inputs, outputs))).unwrap().signatures;
        signed[signed.len() - theirs.len()..].to_vec()
    }

    /// Against a mint, as `a_wallet_at_a_mint`: `FIPS_TEST_MINT=http://…
    /// FIPS_TEST_MINT_BIN=…/fips-exit-test-mint cargo test --features wallet
    /// -- --ignored paying_with_no_internet`.
    #[test]
    #[ignore]
    fn paying_with_no_internet() {
        let mint = std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT");
        let bin = std::env::var("FIPS_TEST_MINT_BIN").expect("FIPS_TEST_MINT_BIN");
        let run = |args: &[&str]| assert!(std::process::Command::new(&bin).args(args).status().unwrap().success());
        run(&["hold", &mint]);
        let upstream: SocketAddr = mint.trim_start_matches("http://").trim_end_matches('/').parse().unwrap();
        let (via, internet) = relay(upstream);
        let dir = std::env::temp_dir().join(format!("fips-wallet-change-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let words = new_words().unwrap();
        let call = |action: &str, params: Value| act(&dir, &words, action, &params, 1);
        let ok = |action: &str, params: Value| {
            let done = call(action, params);
            assert!(done["error"].is_null(), "{action}: {done}");
            done
        };
        // A coin of 1 from a top-up (the mint and its keys, known), and one
        // of 512: the library mints a spread of coins, which pay most prices
        // as they are, and this wallet pays with change where they do not.
        let quote = ok("top_up", json!({ "mint": via, "sat": 1 }));
        run(&["pay", &mint, quote["request"].as_str().unwrap()]);
        assert_eq!(ok("top_up_state", json!({ "mint": via, "quote": quote["quote"] }))["state"], "minted");
        let out = std::process::Command::new(&bin).args(["token", &mint, "512"]).output().unwrap();
        let big = Token::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
        block(async {
            let client = HttpClient::new(MintUrl::from_str(&mint).unwrap(), None);
            let infos = client.get_mint_keysets().await.unwrap().keysets;
            let proofs = big.proofs(&infos).unwrap();
            assert_eq!(proofs.len(), 1);
            let purse = Purse::open(&dir, &words, 1).await.unwrap();
            let url = MintUrl::from_str(&via).unwrap();
            let info = ProofInfo::new(proofs[0].clone(), url, ProofState::Unspent, CurrencyUnit::Sat).unwrap();
            purse.db.update_proofs(vec![info], vec![]).await.unwrap();
        });
        let keys = passed_on(&mint, &format!("{via}/"));

        // No internet: a token of coins it holds, and outputs for the rest.
        internet.store(false, Ordering::SeqCst);
        let sent = ok("send_offline", json!({ "mints": [via], "sat": 99, "keys": keys, "npub": "npub1x", "package": "p" }));
        let (value, change) = (sent["sat"].as_u64().unwrap(), sent["change_sat"].as_u64().unwrap());
        let ppk = keys.as_object().unwrap().values().next().unwrap()["input_fee_ppk"].as_u64().unwrap_or(0);
        let coins = |token: &Value| Token::from_str(token.as_str().unwrap()).unwrap().token_secrets().len();
        let fee = |token: &Value| fips_exit_proto::change::fee(std::iter::repeat_n(ppk, coins(token)));
        assert!(value >= 512 && change == value - 99 - fee(&sent["token"]), "{sent}");
        assert_eq!(sent["change"]["outputs"].as_array().unwrap().len(), amounts(change).len());
        let id = sent["id"].as_str().unwrap().to_string();
        // Sent again: the same token, and the same outputs.
        let again = ok("token", json!({ "id": id }));
        assert_eq!((&again["token"], &again["change"]), (&sent["token"], &sent["change"]));
        // The exit swaps it, and its answer carries the change.
        let signatures = exit_swaps(&mint, sent["token"].as_str().unwrap(), 99, &sent["change"]);
        let given = json!({ "outputs": sent["change"]["outputs"], "signatures": signatures });
        // Signatures without their proofs are not taken.
        let mut bare = given.clone();
        for signature in bare["signatures"].as_array_mut().unwrap() {
            signature.as_object_mut().unwrap().remove("dleq");
        }
        assert!(call("change_came", json!({ "id": id, "change": bare }))["error"].is_string());
        assert_eq!(ok("change_came", json!({ "id": id, "change": given }))["sat"], change);

        // An answer that is lost: the change is found at the mint when it is
        // next reached.
        let lost = ok("send_offline", json!({ "mints": [via], "sat": 45, "keys": keys }));
        assert!(lost["change_sat"].as_u64().unwrap() > 0, "{lost}");
        exit_swaps(&mint, lost["token"].as_str().unwrap(), 45, &lost["change"]);
        // And a token the exit refused, never swapped: taken back once the
        // mint is reached, with no change to come of it.
        let refused = ok("send_offline", json!({ "mints": [via], "sat": 200, "keys": keys }));
        internet.store(true, Ordering::SeqCst);
        let balance = ok("balance", json!({}));
        let lost_value = lost["sat"].as_u64().unwrap();
        let refused_value = refused["sat"].as_u64().unwrap();
        let expected = 513 - value + change - lost_value + lost["change_sat"].as_u64().unwrap() - refused_value;
        assert_eq!(balance["total"], expected, "{balance}");
        // Swapped by the exit, the answer to it lost or not: struck off by
        // the balance, as the mint, reached, finished them. The token never
        // swapped is out still.
        let out: Vec<&Value> = balance["out"].as_array().unwrap().iter().map(|o| &o["id"]).collect();
        assert_eq!(out, [&refused["id"]], "{balance}");
        assert!(call("settled", json!({ "id": id }))["error"].is_string());
        // Back, less the mint's fee to swap it.
        let back = ok("take_back", json!({ "id": refused["id"] }))["sat"].as_u64().unwrap();
        assert_eq!(back, refused_value - fee(&refused["token"]));
        assert!(Owed::at(&dir).read().is_empty(), "nothing is to come any more");
        assert_eq!(ok("balance", json!({}))["total"], expected + back);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
