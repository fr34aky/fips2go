//! Paying an exit as it goes, by a payment channel (stage 9 of fips-exit's
//! `docs/paid-exit.md`, *The phone*; `docs/channels.md` here). Only with the
//! `channels` feature, which has the wallet too, and which releases build
//! from 0.22.0 on (a default feature).
//!
//! A channel is ecash locked at a mint so that the exit and this phone spend
//! it only together, until it expires. Paying is signing over a little more
//! of it, which goes to the exit over the mesh and to nobody else; the exit
//! takes the last of those to the mint, once. What it was not paid comes
//! home, and goes back into the wallet.
//!
//! What both ends compute, how a channel is locked, signed and brought
//! home, and how all of it is written down are fips-exit's own Linux
//! payer's (`fips-exit-pay`, `payd/client` there): the same code, at the
//! revision whose channel draft the exit takes. This module is the
//! conversation with the exit, as that payer's command line has it, over
//! the mesh by [`Shop::ask`]; and paying as the package is used, in a
//! thread of its own ([`keep`]).
//!
//! **Written down before it is sent**: the channel's key and proofs before
//! anything goes to the mint, and each balance before its signature goes to
//! the exit, in `<shop dir>/channels/<npub>.json`. Whoever has that file has
//! what is locked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cashu::nuts::{BlindSignature, Proof, PublicKey};
use fips_exit_channel::DRAFT;
use fips_exit_pay::kept::Kept as Journal;
use fips_exit_pay::mint::{self, Mint};
use fips_exit_pay::payer::{self, Back, How, NotLocked, Record, Said, State, Wanted};
use serde_json::{Value, json};

use crate::shop::{Answer, Failed, Shop, Stop, TRIES, code_of, failed, refusal, text, tokens_shown, waiting};
use crate::tokens;
use crate::wallet::bare_text;

/// How long a channel lasts where nothing else is said, in hours: the exit
/// closes one at half its life, twelve hours at the most.
const HOURS: u64 = 24;
/// A channel's life is chosen this far inside what the exit takes, in
/// seconds: its clock and this one differ, and locking takes a moment.
const EDGE: u64 = 600;
/// Paying as it is used keeps this much paid ahead at the least, in MB,
/// and pays up to twice that.
pub const AHEAD_MB: u64 = 50;
/// How long past a channel's expiry a mint that does not answer is waited
/// for, in seconds, as one does with no internet: after that the channel
/// may be set aside, or one whose mint never answers again would stand in
/// the way of every other at its exit.
const AWAY: u64 = 24 * 3600;
/// How often the exit is asked whether it has closed a channel it was
/// asked to close.
const CLOSING: u32 = 24;
/// How often paying as it is used looks, and how many looks in a row the
/// exit may be away before it stops.
const KEEP_EVERY: Duration = Duration::from_secs(30);
const SILENT: u32 = 20;
/// What the exit turns a channel it is asked to lock away for before
/// anything goes to the mint (`fund`): its refusals, and an order's. As
/// fips-exit's Linux payer has them.
const BEFORE_THE_MINT: [&str; 18] = [
    "no-channels",
    "bad-request",
    "not-taken",
    "no-key",
    "too-many",
    "token",
    "mint",
    "mint-away",
    "too-little",
    "too-much",
    "change",
    "used",
    "full",
    "taken-back",
    "listed",
    "no-ipv4",
    "exit-down",
    "not-sold",
];

/// The channel's side of the purchase screen: [`Shop`]'s way to the exit,
/// and where channels are written down.
pub struct Payer<'a> {
    pub shop: &'a Shop<'a>,
    pub journal: Journal,
}

/// The exit's word where it still carries less than a payment would buy.
const NO_ROOM: &str = "no-room";

/// The channel's terms, as the exit offers them now.
struct Offer {
    receiver: PublicKey,
    mints: Vec<String>,
    capacity_most: u64,
    /// The shortest and the longest life it takes, inside [`EDGE`].
    life: (u64, u64),
    price: u64,
    /// It locks a channel itself, of a token worth more, and gives change.
    change: bool,
    /// When it stops serving, where it serves for a while: a package that
    /// ends later is not paid into.
    until: Option<u64>,
}

/// A record, for a screen: nothing of its key or its proofs.
fn shown(record: &Record) -> Value {
    json!({
        "channel": record.id(),
        "state": match record.state {
            State::Locking => "locking",
            State::Locked => "locked",
            State::Open => "open",
        },
        "mint": record.params.mint,
        "capacity": record.params.capacity,
        "funding": record.params.funding,
        "over": record.over,
        "balance": record.balance,
        "expiry": record.params.expiry,
        "add": record.add.is_some(),
    })
}

/// The exit's view of a channel, for a screen: what it says, tidied.
fn view_shown(view: &Value) -> Value {
    json!({
        "state": text(view, "state", 12),
        "balance": view["balance"].as_u64().unwrap_or(0),
        "balance_most": view["balance_most"].as_u64(),
        "bytes": view["bytes"].as_u64().unwrap_or(0),
        "left": view["left"].as_u64().unwrap_or(0),
        "standing": text(view, "standing", 12),
        "package": view["package"].as_str().filter(|id| crate::shop::is_package_id(id)),
        "closes": view["closes"].as_u64(),
        "paused": paused(view),
    })
}

/// Whether the exit says it is paused (fips-exit, docs/selling-access.md,
/// *Pauses*): it carries nobody, takes no payment that pays more, and the
/// package ends later by the pause. A channel with no package yet says it
/// by `paused`, one with a package by its standing too.
fn paused(view: &Value) -> bool {
    view["paused"] == true || view["standing"] == "paused"
}

impl Payer<'_> {
    fn npub(&self) -> &str {
        self.shop.npub
    }

    fn now(&self) -> u64 {
        self.shop.now
    }

    /// The channel under way at this exit, as it is kept.
    fn kept(&self) -> Result<Option<Record>, Stop> {
        let Some(kept) = self.journal.channel(self.npub()) else {
            return Ok(None);
        };
        Record::read(&kept).map(Some).map_err(|why| {
            failed(format!(
                "what is kept of a channel at this exit is not whole ({why}): it is left as it is"
            ))
        })
    }

    fn keep_record(&self, record: &Record) -> Result<(), Stop> {
        self.journal
            .keep_channel(self.npub(), &record.written())
            .map(|_| ())
            .map_err(failed)
    }

    /// What became of what is locked, said with every refusal after it is.
    fn locked_said(&self, record: &Record) -> String {
        format!(
            "What is locked ({} sat) is not lost: once it expires, closing it here takes it back",
            record.params.funding
        )
    }

    /// The exit's channel terms, read as its Linux payer reads them.
    fn offer(&self) -> Result<Offer, Stop> {
        let terms = self.shop.terms_of()?;
        let offer = &terms["channel"];
        let named = terms["methods"]
            .as_array()
            .is_some_and(|ways| ways.iter().any(|way| way == "channel"));
        if !named || !offer.is_object() {
            return Err(failed("the exit takes no payment channel just now"));
        }
        if offer["draft"].as_str() != Some(DRAFT) {
            return Err(failed(format!(
                "the exit takes channels as another revision of their draft has them ({}) than this app makes \
                 ({DRAFT:.12}): nothing is locked",
                text(offer, "draft", 12)
            )));
        }
        if offer["unit"].as_str() != Some("sat") {
            return Err(failed("the exit takes channels in another unit than sat"));
        }
        let receiver = offer["pubkey"]
            .as_str()
            .and_then(|key| PublicKey::from_hex(key).ok())
            .ok_or_else(|| failed("the exit names no key for channels"))?;
        let mints: Vec<String> = offer["mints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(8)
            .filter_map(|mint| mint::name(mint).ok())
            .collect();
        let (least, most) = (
            offer["life_least"].as_u64().unwrap_or(0),
            offer["life_most"].as_u64().unwrap_or(0),
        );
        let life = (least.saturating_add(EDGE), most.saturating_sub(EDGE));
        Ok(Offer {
            receiver,
            mints,
            capacity_most: offer["capacity_most"].as_u64().unwrap_or(0),
            life,
            price: terms["price_msat_per_gb"].as_u64().unwrap_or(0),
            change: terms["change"].as_bool() == Some(true),
            until: offer["until"].as_u64(),
        })
    }

    /// Where it is: what the exit offers, the channel under way and what
    /// the exit says of it, and the channels that are over, with what came
    /// home of each (their tokens, for the wallet).
    pub fn shown(&self) -> Result<Value, Stop> {
        let offer = self.offer().ok().map(|o| {
            json!({
                "mints": o.mints,
                "capacity_most": o.capacity_most,
                // About: with an exit that serves for a while, both can be
                // within one hour.
                "hours": [o.life.0 / 3600, o.life.1.div_ceil(3600)],
                "price_msat_per_gb": o.price,
            })
        });
        let over: Vec<Value> = self
            .journal
            .channels_over(self.npub())
            .iter()
            .map(|end| {
                json!({
                    "channel": text(end, "channel", 64),
                    "how": text(end, "how", 12),
                    "home_sat": end["home_sat"].as_u64().unwrap_or(0),
                    "token": end["token"].as_str(),
                    "ended": end["ended"].as_u64(),
                })
            })
            .collect();
        let mut shown = json!({
            "offer": offer,
            "over": over,
            "keeping": keeping(self.npub()),
        });
        if let Some(record) = self.kept()? {
            shown["channel"] = self::shown(&record);
            if record.state == State::Open {
                match self.asked(&record) {
                    Ok(view) => {
                        self.keep_package_key(&record, &view);
                        shown["view"] = view_shown(&view);
                    }
                    Err(stop) => shown["view_not_had"] = json!(stop.said),
                }
            }
        }
        Ok(shown)
    }

    /// Open a channel of `token`'s ecash at this exit, or go on with the one
    /// under way (no `token`). `sat`: the most it may pay. `add`: what it
    /// pays goes into the package whose key is kept.
    ///
    /// `keyset`: the channel is locked by the exit (`fund`), in these keys
    /// of the token's mint, as the exit passed them on: a phone with no
    /// internet cannot lock it at the mint. The exit swaps the token for
    /// what the channel locks and its change, which comes home with what is
    /// left of the channel.
    pub fn open(
        &self,
        token: Option<&str>,
        sat: Option<u64>,
        hours: Option<u64>,
        add: bool,
        keyset: Option<&Value>,
    ) -> Result<Value, Stop> {
        let key = match add {
            true => Some(
                self.shop
                    .kept
                    .key()
                    .ok_or_else(|| failed("no key of a package is kept for this exit"))?
                    .1,
            ),
            false => None,
        };
        let (mut record, mint, fresh) = match (self.kept()?, token) {
            (Some(record), Some(given)) if bare_text(given) != bare_text(&record.token) => {
                return Err(failed(
                    "a channel is under way at this exit already, of another token: go on with it, or close it. The \
                     token that was given is untouched",
                ));
            }
            (Some(record), _) => {
                // What it pays into was said when it was made, and the exit
                // is told the same each time: not something else now.
                if key.is_some() && key != record.add {
                    return Err(failed(format!(
                        "the channel under way at this exit was made {}: go on with it as it is",
                        if record.add.is_some() {
                            "to add to another package"
                        } else {
                            "to pay for a package of its own"
                        }
                    )));
                }
                let mint = Mint::at(&record.params.mint).map_err(failed)?;
                (record, mint, false)
            }
            (None, None) => return Err(failed("of which token?")),
            (None, Some(token)) => {
                let (record, mint) = self.planned(&bare_text(token), sat, hours, key, keyset)?;
                (record, mint, true)
            }
        };
        let view = match record.state {
            // Locked by the exit, and open there with nothing signed: the
            // first signature, of nothing, without which it cannot close it.
            State::Locking if record.by_exit => {
                let funded = self.fund(&mut record, fresh)?;
                // Sent again when the channel is looked at or closed, till
                // the exit has it: the channel is open all the same.
                match self.paid(&record) {
                    Ok(view) => view,
                    Err(stop) => {
                        tracing::info!("the first signature did not reach the exit: {}", stop.said);
                        funded
                    }
                }
            }
            State::Locking => {
                self.lock(&mint, &mut record, fresh)?;
                self.offered(&mut record)?
            }
            State::Open => self.asked(&record)?,
            State::Locked => self.offered(&mut record)?,
        };
        self.keep_package_key(&record, &view);
        Ok(json!({ "channel": shown(&record), "view": view_shown(&view) }))
    }

    /// A channel of `token`, as the exit's terms and the token's mint allow
    /// one: written down, and nothing sent yet.
    fn planned(
        &self,
        token: &str,
        sat: Option<u64>,
        hours: Option<u64>,
        add: Option<String>,
        keyset: Option<&Value>,
    ) -> Result<(Record, Mint), Stop> {
        let offer = self.offer()?;
        if keyset.is_some() && !offer.change {
            return Err(failed(
                "the exit locks no channel itself: one is locked at the mint, and with no internet there is no way \
                 to it. The token is untouched",
            ));
        }
        let of = payer::mint_of(token).map_err(failed)?;
        if !offer.mints.contains(&of) {
            return Err(failed(format!(
                "the token is of {of}, and the exit takes channels at {}",
                if offer.mints.is_empty() {
                    "no mint".to_string()
                } else {
                    offer.mints.join(", ")
                }
            )));
        }
        let (from, to) = offer.life;
        if from > to {
            return Err(failed(
                "the exit names no length of life a channel could have",
            ));
        }
        let life = match hours {
            // At the most: less where the exit takes no more.
            Some(hours) => Some(hours.saturating_mul(3600).min(to))
                .filter(|life| *life >= from)
                .ok_or_else(|| {
                    failed(format!(
                        "the exit takes no channel that lasts less than {} minutes",
                        from.div_ceil(60)
                    ))
                })?,
            None => (HOURS * 3600).clamp(from, to),
        };
        // Known before anything is locked.
        if let (Some(key), Some(ends)) = (&add, offer.until) {
            let answer = (self.shop.ask)("POST", "/v1/package", Some(&json!({ "key": key })))
                .map_err(|f| failed(f_said(&f)))?;
            if answer.status != 200 {
                return Err(failed(refusal(&answer)));
            }
            if answer.body["until"].as_u64().is_none_or(|until| until == 0 || until > ends) {
                return Err(failed(
                    "the exit stops serving before the package to add to ends: no channel pays into it. The token is \
                     untouched",
                ));
            }
        }
        let most = offer.capacity_most.min(sat.unwrap_or(u64::MAX));
        if most == 0 {
            return Err(failed("the exit names no amount a channel could be of"));
        }
        let mint = Mint::at(&of).map_err(failed)?;
        let now = self.now();
        let wanted = Wanted {
            receiver: offer.receiver,
            most,
            now,
            expiry: now + life,
        };
        let mut record = match keyset {
            Some(keyset) => {
                let keyset: cashu::nuts::KeySet = serde_json::from_value(keyset.clone())
                    .map_err(|_| failed("keys this app does not read, for a channel the exit locks"))?;
                keyset
                    .verify_id()
                    .map_err(|_| failed("keys that are not those their id names, for a channel the exit locks"))?;
                payer::plan_by_exit(&keyset, token, &wanted).map_err(failed)?
            }
            None => payer::plan(&mint, token, &wanted).map_err(failed)?,
        };
        record.add = add;
        // Written down before anything is sent: the key is what brings back
        // what is locked.
        self.journal
            .keep_channel(self.npub(), &record.written())
            .map_err(|why| failed(format!("{why}. Nothing was sent to anyone")))?;
        Ok((record, mint))
    }

    /// Lock `record` at its mint. `fresh`: nothing of it was sent by any
    /// call before this one.
    fn lock(&self, mint: &Mint, record: &mut Record, fresh: bool) -> Result<(), Stop> {
        let npub = self.npub().to_string();
        match payer::lock(mint, record) {
            Ok(()) => self.keep_record(record),
            // Nothing of this channel was ever sent to the mint: its key
            // opens nothing, and is not kept.
            Err(NotLocked::NotSent(why)) if fresh => {
                self.journal
                    .channel_over(&npub, &record.id(), None)
                    .map_err(failed)?;
                Err(failed(format!(
                    "{why}. Nothing was sent to the mint, and nothing is kept of the channel"
                )))
            }
            Err(NotLocked::Refused(why)) if fresh => {
                self.journal
                    .channel_over(&npub, &record.id(), None)
                    .map_err(failed)?;
                Err(failed(format!(
                    "the mint did not take the token: {why}. Nothing is locked, and nothing is kept of the channel"
                )))
            }
            Err(NotLocked::NotSent(why)) => Err(waiting(format!(
                "{why}. Nothing was sent to the mint this time: go on with the channel again, or close it, which asks \
                 the mint what became of it"
            ))),
            // Refused now, after a call before this one sent the same and
            // heard nothing: with the token whole, nothing is locked. The
            // key is set aside and not thrown away: what was sent then may
            // not have arrived yet.
            Err(NotLocked::Refused(why)) => {
                if payer::token_whole(mint, record).unwrap_or(false) {
                    self.aside(record.written(), "not-locked")?;
                    return Err(failed(format!(
                        "the mint did not take the token: {why}. Nothing is locked; what was kept of the channel is set \
                         aside"
                    )));
                }
                Err(failed(format!(
                    "the mint refuses the token ({why}), and a call before this one may have locked it: what is kept \
                     of the channel stays. Closing it asks the mint what became of it"
                )))
            }
            Err(NotLocked::Unknown(why)) => Err(waiting(format!(
                "{why}. Whether the token is locked is not known: go on with the channel again, or close it, which \
                 asks the mint and ends it"
            ))),
        }
    }

    /// Have the exit lock `record` (`fund`): it swaps the token at the mint
    /// for the channel's funding and this phone's change, and the channel
    /// is open there with nothing signed: its view. `fresh`: nothing of it
    /// was sent by any call before this one.
    ///
    /// The screen takes the token back after a refusal that is not
    /// `waiting`: every refusal is, after which what is kept of the channel
    /// stays, as the exit may have taken the token to the mint.
    fn fund(&self, record: &mut Record, fresh: bool) -> Result<Value, Stop> {
        let again = "go on with the channel again; or close it, which asks the mint what became of it";
        // One begun by 0.22.0 was written down with what says how its coins
        // were blinded. The exit knows a channel by its parameters.
        record.token = bare_text(&record.token);
        let asked = match payer::fund_asked(record) {
            Ok(asked) => asked,
            Err(why) if fresh => {
                self.journal
                    .channel_over(self.npub(), &record.id(), None)
                    .map_err(failed)?;
                return Err(failed(format!(
                    "{why}. Nothing was sent to the exit, and nothing is kept of the channel"
                )));
            }
            Err(why) => return Err(waiting(format!("{why}: {again}"))),
        };
        let view = match self.sent(&asked) {
            Ok(Ok(view)) => view,
            // Turned away, the first time, for what the exit looks at before
            // anything goes to the mint: the key opens nothing. It is set
            // aside all the same, and not thrown away.
            Ok(Err(answer)) if fresh && BEFORE_THE_MINT.contains(&code_of(&answer)) => {
                self.aside(record.written(), "not-locked")?;
                return Err(failed(format!(
                    "the exit did not lock the channel: {}. The token is untouched; what was kept of the channel is \
                     set aside",
                    refusal(&answer)
                )));
            }
            Ok(Err(answer)) if code_of(&answer) == "not-yet" || answer.status >= 500 => {
                return Err(waiting(format!("{}: {again}", refusal(&answer))));
            }
            Ok(Err(answer)) => {
                return Err(waiting(format!(
                    "the exit did not lock the channel: {}. It may have taken the token to the mint all the same, so \
                     what is kept of the channel stays: {again}",
                    refusal(&answer)
                )));
            }
            Err(stop) => return Err(waiting(format!("{}: {again}", stop.said))),
        };
        if view["funding"].is_null() {
            return Err(waiting(format!("the exit is locking it still: {again}")));
        }
        payer::funded(record, &view)
            .map_err(|why| waiting(format!("{why}. What is kept of the channel stays: {again}")))?;
        if record.change_due {
            // Asked of the mint now where it can be, else when it is closed.
            if let Ok(mint) = Mint::at(&record.params.mint) {
                let _ = payer::change_found(&mint, record);
            }
        }
        record.state = State::Open;
        self.keep_record(record)?;
        Ok(view)
    }

    /// Send `asked` to the exit's channels, again where it is not known what
    /// became of it: everything sent there is the same sent twice. Its
    /// answer where it took it; `Ok(Err)` is its refusal.
    fn sent(&self, asked: &Value) -> Result<Result<Value, Answer>, Stop> {
        let mut why = String::new();
        for attempt in 0..TRIES {
            if attempt > 0 {
                std::thread::sleep(self.shop.pace);
            }
            match (self.shop.ask)("POST", "/v1/channel", Some(asked)) {
                Ok(answer) if answer.status == 200 => return Ok(Ok(answer.body)),
                Ok(answer) if ["busy", "try-again"].contains(&code_of(&answer)) => {
                    why = refusal(&answer)
                }
                Ok(answer) => return Ok(Err(answer)),
                Err(Failed::Refused(said)) => return Err(failed(said)),
                Err(f) => why = f_said(&f),
            }
        }
        Err(waiting(format!(
            "the exit did not say what became of it ({why})"
        )))
    }

    /// What opens `record` at the exit: sent again, it is the same channel.
    fn opening(&self, record: &Record) -> Result<Value, Stop> {
        let mut opening = json!({
            "params": record.params.to_json(),
            "funding": record.funding,
            "balance": record.balance,
            "signature": record.sign(record.balance).map_err(failed)?,
        });
        if let Some(key) = &record.add {
            opening["key"] = json!(key);
        }
        Ok(opening)
    }

    /// Set aside what is kept of a channel: under way no more, its key and
    /// proofs kept among the channels that are over.
    fn aside(&self, mut kept: Value, how: &str) -> Result<(), Stop> {
        let id = text(&kept, "channel", 64);
        kept["how"] = json!(how);
        kept["ended"] = json!(self.now());
        self.journal
            .channel_over(self.npub(), &id, Some(kept))
            .map(|_| ())
            .map_err(failed)
    }

    /// Offer the exit the channel that is locked. Its view of it.
    fn offered(&self, record: &mut Record) -> Result<Value, Stop> {
        let opening = self.opening(record)?;
        let again = "going on with the channel offers it again";
        match self.sent(&opening) {
            Ok(Ok(view)) => {
                record.state = State::Open;
                self.keep_record(record)?;
                Ok(view)
            }
            Ok(Err(answer)) => Err(failed(format!(
                "the exit did not take the channel: {}. {}; {again}",
                refusal(&answer),
                self.locked_said(record)
            ))),
            Err(stop) if stop.waiting => Err(waiting(format!("{}: {again}", stop.said))),
            Err(stop) => Err(failed(format!(
                "{}. {}; {again}",
                stop.said,
                self.locked_said(record)
            ))),
        }
    }

    /// What the exit says of the channel now. Where it has less than was
    /// signed over, the last signature is sent again.
    fn asked(&self, record: &Record) -> Result<Value, Stop> {
        let answer = (self.shop.ask)("GET", &format!("/v1/channel/{}", record.id()), None)?;
        if answer.status != 200 {
            return Err(failed(format!(
                "{}. {}",
                refusal(&answer),
                self.locked_said(record)
            )));
        }
        let view = answer.body;
        // The exit has less than was signed over; or, of a channel it
        // locked, maybe not the first signature, of nothing, without which
        // it cannot close it: sent again (the same again is no payment).
        // Not while the exit is paused: it takes no more till it goes on.
        let behind = view["balance"]
            .as_u64()
            .is_some_and(|theirs| theirs < record.balance)
            && !paused(&view);
        if view["state"] == "open" && (behind || (record.by_exit && record.balance == 0)) {
            return self.paid(record);
        }
        Ok(view)
    }

    /// Send the exit the most that was signed over. Its view of the channel.
    fn paid(&self, record: &Record) -> Result<Value, Stop> {
        let asked = json!({
            "channel": record.id(),
            "balance": record.balance,
            "signature": record.sign(record.balance).map_err(failed)?,
        });
        let kept = "It is signed and kept: it is sent again when the channel is next looked at";
        match self.sent(&asked) {
            Ok(Ok(view)) if view["state"] != "open" => Err(failed(CLOSED)),
            Ok(Ok(view)) if view["balance"].as_u64() != Some(record.balance) => Err(waiting(
                format!("the exit has the channel at another balance than was sent. {kept}"),
            )),
            Ok(Ok(view)) => {
                // Not kept: only another refusal could mistake it.
                let _ = self.journal.channel_paid(self.npub(), &record.id(), record.balance);
                Ok(view)
            }
            Ok(Err(answer)) if answer.body["code"] == "closed" => Err(failed(CLOSED)),
            // More than the exit still carries, one that serves for a while:
            // not paid, and not sent again. The next payment goes on from
            // what the exit has.
            Ok(Err(answer)) if answer.body["code"] == NO_ROOM => {
                let theirs = answer.body["balance"].as_u64().unwrap_or(record.balance);
                self.journal
                    .channel_refused(self.npub(), &record.id(), theirs)
                    .map_err(failed)?;
                Err(failed(format!(
                    "{}. What was signed cannot be taken back: an exit that is not honest could still close the channel \
                     at {} sat",
                    refusal(&answer),
                    record.balance
                )))
            }
            // Paused meanwhile: what was signed is sent again once it goes on.
            Ok(Err(answer)) if answer.body["code"] == "exit-down" => {
                Err(waiting(format!("{}. {kept}", refusal(&answer))))
            }
            Ok(Err(answer)) => Err(failed(refusal(&answer))),
            Err(stop) if stop.waiting => Err(waiting(format!("{}. {kept}", stop.said))),
            Err(stop) => Err(stop),
        }
    }

    /// The channel the exit took, or why there is none to pay through.
    fn open_here(&self) -> Result<Record, Stop> {
        match self.kept()? {
            Some(record) if record.state == State::Open => Ok(record),
            Some(_) => Err(failed(
                "the channel kept for this exit is not open there yet: go on with it first",
            )),
            None => Err(failed("no channel is open at this exit")),
        }
    }

    /// Sign over `sat` more to the exit, and send it: written down first.
    pub fn pay(&self, sat: u64) -> Result<Value, Stop> {
        let mut record = self.open_here()?;
        // More than the channel has: refused below, whatever the exit has
        // room for.
        if sat > record.params.capacity.saturating_sub(record.balance) {
            return self.pay_through(&mut record, sat);
        }
        // Never signed past what an exit that serves for a while says it can
        // still carry: a signature is not taken back. One that says nothing,
        // or is not heard, is paid as before.
        let looked = self.asked(&record);
        let kept = self.open_here()?;
        // What was signed before and not sent was sent now, and refused.
        if let Err(stop) = &looked
            && kept.balance < record.balance
        {
            return Err(failed(stop.said.clone()));
        }
        record = kept;
        if let Ok(view) = &looked
            && !paused(view)
            && let Some(most) = view["balance_most"].as_u64()
        {
            let room = most.saturating_sub(record.balance);
            if sat > room {
                return Err(failed(format!(
                    "the exit has room for {room} sat more just now: nothing was signed"
                )));
            }
        }
        let view = self.pay_through(&mut record, sat)?;
        self.keep_package_key(&record, &view);
        let tokens = self.tokens_after(&record, &view);
        Ok(json!({ "channel": shown(&record), "view": view_shown(&view), "paid": sat, "tokens": tokens }))
    }

    fn pay_through(&self, record: &mut Record, sat: u64) -> Result<Value, Stop> {
        if sat == 0 {
            return Err(failed("how many sat?"));
        }
        let left = record.params.capacity.saturating_sub(record.balance);
        if sat > left {
            return Err(failed(format!(
                "the channel has {left} sat left to pay: close it, and another can be opened"
            )));
        }
        let balance = record.balance + sat;
        self.journal
            .channel_signed(self.npub(), &record.id(), balance)
            .map_err(|why| failed(format!("{why}. Nothing was sent")))?;
        record.balance = balance;
        record.signed.push(balance);
        self.paid(record)
    }

    /// One look of paying as it is used: where less is left than `ahead`
    /// bytes, or the package is not live, pay up to twice that. `done`: there
    /// is nothing more to pay through this channel, and why.
    ///
    /// What is left is the exit's count, as it is for any package: an exit
    /// that counts wrongly is paid for what was not used, a step at a time.
    /// What a step buys is checked against the exit's own price, and paying
    /// stops where it buys less.
    ///
    /// `price`: the exit's price when paying as it is used began, which each
    /// step pays at; where the exit names another now, nothing more is paid.
    /// An exit that raised it would otherwise take the whole channel in one
    /// step, and the check of what it bought would pass at its own price.
    ///
    /// `Err` is a look that did not happen (the exit not heard, or not as it
    /// should be): looked again. `done` is a step that decided to pay no
    /// more.
    pub fn keep_step(&self, ahead: u64, price: Option<u64>) -> Result<Value, Stop> {
        let now = self.shop.terms_of()?["price_msat_per_gb"]
            .as_u64()
            .filter(|price| *price > 0);
        let now = now.ok_or_else(|| failed("the exit names no price"))?;
        let mut record = self.open_here()?;
        let view = self.asked(&record)?;
        let done = |why: &str, view: &Value, record: &Record| {
            Ok(
                json!({ "done": why, "view": view_shown(view), "channel": shown(record), "paid": 0 }),
            )
        };
        let price = price.unwrap_or(now);
        if now != price {
            let why = format!(
                "the exit's price is {now} msat a GB now, and was {price} when paying as it is used began: nothing more \
                 is paid by itself"
            );
            return done(&why, &view, &record);
        }
        if view["state"] != "open" {
            return done(
                "the exit has closed the channel: close it here, and what is left comes home",
                &view,
                &record,
            );
        }
        // Paused: nothing is carried, nor paid ahead, till the exit goes on;
        // its package ends later by the pause.
        if paused(&view) {
            return Ok(
                json!({ "view": view_shown(&view), "channel": shown(&record), "paid": 0, "paused": true }),
            );
        }
        let left = view["left"].as_u64().unwrap_or(0);
        // A package that has bytes and is past its end is no use: a payment
        // gives it the channel's time.
        let live = view["standing"] == "live";
        if left >= ahead && live {
            return Ok(json!({ "view": view_shown(&view), "channel": shown(&record), "paid": 0 }));
        }
        let room = record.params.capacity.saturating_sub(record.balance);
        if room == 0 {
            return done(
                "the channel is used up: it pays for no more than is left",
                &view,
                &record,
            );
        }
        // An exit that serves for a while says how far it can be paid: no
        // more than that. Not for good: another's order that lapses makes
        // room again, so it is looked at again till the exit closes it.
        let full = |view: &Value, record: &Record| {
            Ok(json!({ "view": view_shown(view), "channel": shown(record), "paid": 0, "full": true }))
        };
        let most = view["balance_most"].as_u64().unwrap_or(u64::MAX);
        let room = room.min(most.saturating_sub(record.balance));
        if room == 0 {
            return full(&view, &record);
        }
        let wanted = u128::from(ahead.saturating_mul(2).saturating_sub(left)) * u128::from(price);
        let sat = u64::try_from(wanted.div_ceil(1_000_000_000_000))
            .unwrap_or(u64::MAX)
            .clamp(1, room);
        let paid = match self.pay_through(&mut record, sat) {
            // The room went down since it was looked at: less is paid at the
            // next look.
            Err(stop) if !stop.waiting => match self.kept()? {
                Some(kept) if kept.balance < record.balance => return full(&view, &kept),
                _ => return Err(stop),
            },
            paid => paid?,
        };
        self.keep_package_key(&record, &paid);
        self.tokens_after(&record, &paid);
        // Did it buy what the exit's price says, within a hundredth? And is
        // the package live for it?
        let bought = paid["bytes"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(view["bytes"].as_u64().unwrap_or(0));
        let due = u64::try_from(u128::from(sat) * 1_000_000_000_000 / u128::from(price))
            .unwrap_or(u64::MAX);
        if bought < due - due / 100 {
            let why = format!(
                "{sat} sat bought {bought} bytes where the exit's price says {due}: nothing more is paid"
            );
            return done(&why, &paid, &record);
        }
        if paid["standing"] != "live" {
            let why = format!(
                "the package is not live after a payment ({}): nothing more is paid",
                text(&paid, "standing", 12)
            );
            return done(&why, &paid, &record);
        }
        Ok(json!({ "view": view_shown(&paid), "channel": shown(&record), "paid": sat }))
    }

    /// End the channel: the exit is asked to close it, and what is left
    /// comes home, as a token for the wallet.
    pub fn close(&self) -> Result<Value, Stop> {
        let Some(mut record) = self.kept()? else {
            return Err(failed("no channel is under way at this exit"));
        };
        stop_keeping(self.npub());
        let mint = Mint::at(&record.params.mint).map_err(failed)?;
        // One the exit was asked to lock: asked again what became of it, and
        // given the first signature, without which it cannot close it.
        if record.by_exit
            && record.state == State::Locking
            && let Err(stop) = self.fund(&mut record, false)
        {
            tracing::info!("the exit did not say it locked the channel: {}", stop.said);
        }
        if record.by_exit && record.state != State::Locking && record.balance == 0 {
            match self.paid(&record) {
                Ok(_) if record.state == State::Locked => {
                    record.state = State::Open;
                    self.keep_record(&record)?;
                }
                Ok(_) => {}
                Err(stop) => tracing::info!("the first signature did not reach the exit: {}", stop.said),
            }
        }
        // The exit is asked to take it to the mint, and waited for: it does
        // so within seconds, when it is there. One that is locked and not
        // known to be open there is asked about too: the exit may have taken
        // it, and its answer been lost.
        let mut said: Option<Said> = None;
        let mut not_closed = None;
        if record.state != State::Locking {
            let id = record.id();
            let sent = {
                let sign = |balance| signed_at(&record, balance);
                let channel = Signer::of(&record, &sign);
                let (closing, asks) = self.closing(&channel);
                let sent = self.sent(&closing);
                let sent = if asks { self.closed_tokens(&id, &closing, sent) } else { sent };
                // Only where the exit was reached: else closing waits on no
                // more questions to it.
                if sent.is_ok() {
                    self.tokens_left(&channel);
                }
                sent
            };
            let mut view = match sent {
                Ok(Ok(view)) => Some(view),
                Ok(Err(answer))
                    if record.state == State::Locked
                        && answer.body["code"] == "no-such-channel" =>
                {
                    None
                }
                Ok(Err(answer)) => {
                    not_closed = Some(format!(
                        "the exit does not close the channel: {}",
                        refusal(&answer)
                    ));
                    None
                }
                Err(stop) => {
                    not_closed = Some(format!(
                        "the exit was not asked to close the channel: {}",
                        stop.said
                    ));
                    None
                }
            };
            if view.is_some() && record.state == State::Locked {
                record.state = State::Open;
                self.keep_record(&record)?;
            }
            for _ in 0..CLOSING {
                let waits = view.as_ref().is_some_and(|view| {
                    ["open", "closing"].contains(&view["state"].as_str().unwrap_or_default())
                        && view["closed"].is_null()
                });
                if !waits {
                    break;
                }
                std::thread::sleep(self.shop.pace);
                view = match (self.shop.ask)("GET", &format!("/v1/channel/{id}"), None) {
                    Ok(answer) if answer.status == 200 => Some(answer.body),
                    _ => None,
                };
            }
            if let Some(closed) = view
                .as_ref()
                .map(|view| &view["closed"])
                .filter(|closed| closed.is_object())
            {
                let signatures: Option<Vec<BlindSignature>> =
                    serde_json::from_value(closed["signatures"].clone()).ok();
                if let (Some(balance), Some(signatures)) = (closed["balance"].as_u64(), signatures)
                {
                    said = Some((balance, signatures));
                }
            }
        }
        let before = record.clone();
        let came = payer::back(&mint, &mut record, said.as_ref(), self.now());
        if record != before {
            self.keep_record(&record)?;
        }
        let came = came.map_err(|why| {
            let away = mint_away(&record.params.mint, self.now(), record.params.expiry);
            not_back(why, away, said.as_ref(), record.params.capacity)
        })?;
        match came {
            Back::Home(proofs, how) => self.home(&record, proofs, how),
            // Nothing is locked, the mint says. The key is set aside and not
            // thrown away: a swap that was sent and never answered may not
            // have reached the mint yet.
            Back::Untouched => {
                self.aside(record.written(), "not-locked")?;
                Ok(json!({ "how": "not-locked", "home_sat": 0, "token": null }))
            }
            Back::UnderWay => Err(waiting(
                "a swap of the channel's is under way at the mint: close it again in a moment",
            )),
            Back::Locked => {
                let why = match record.state {
                    State::Open => format!(
                        "the exit has not closed the channel{}. When it has, what is left comes home; and after it \
                         expires, all of it does, whatever the exit does",
                        not_closed
                            .map(|why| format!(" ({why})"))
                            .unwrap_or_default()
                    ),
                    _ if record.by_exit => format!(
                        "the exit locked the channel and has not taken the first signature: closing it again sends it \
                         again. {}",
                        self.locked_said(&record)
                    ),
                    _ => format!(
                        "the exit never took the channel. {}",
                        self.locked_said(&record)
                    ),
                };
                Err(waiting(why))
            }
        }
    }

    /// What is the payer's of a channel that is over is in `proofs`: kept as
    /// a token, for the wallet, and the channel is under way no more.
    fn home(&self, record: &Record, proofs: Vec<Proof>, how: How) -> Result<Value, Stop> {
        let id = record.id();
        let sat = payer::worth_of(&proofs);
        let token = match sat {
            0 => None,
            _ => Some(payer::token_of(record, proofs).map_err(failed)?),
        };
        let (word, balance) = match how {
            How::Closed(balance) => ("closed", balance),
            How::Expired => ("expired", 0),
        };
        let end = json!({
            "channel": id,
            "mint": record.params.mint,
            "capacity": record.params.capacity,
            "how": word,
            "balance": balance,
            "home_sat": sat,
            "token": token,
            "ended": self.now(),
        });
        self.journal.channel_over(self.npub(), &id, Some(end)).map_err(|why| {
            failed(format!("{why}. What came home is not written down: closing it again brings it home again"))
        })?;
        let tokens = self.entry(&id).as_ref().map(tokens_shown);
        Ok(json!({
            "channel": id, "how": word, "balance": balance, "home_sat": sat, "token": token, "tokens": tokens,
        }))
    }

    /// Set aside the channel that cannot be ended: nothing asks about it
    /// any more; its key and proofs stay, among those that are over.
    pub fn forget(&self) -> Result<Value, Stop> {
        let Some(kept) = self.journal.channel(self.npub()) else {
            return Err(failed("no channel is under way at this exit"));
        };
        stop_keeping(self.npub());
        self.aside(kept, "forgotten")?;
        Ok(json!({ "forgotten": true }))
    }

    /// Keep the key of the package `view` says the channel pays into. The
    /// exit gives the key of a package the channel made with the first
    /// payment, once: where that answer was lost, the opening is sent
    /// again, which the exit answers with a new key for that package.
    fn keep_package_key(&self, record: &Record, view: &Value) {
        let Some(package) = view["package"]
            .as_str()
            .filter(|id| crate::shop::is_package_id(id))
        else {
            return;
        };
        // What the channel paid into it so far: what weighs the package in
        // the list of exits.
        let balance = view["balance"].as_u64().unwrap_or(0);
        let _ = self.shop.kept.keep_bought(package, &record.id(), balance);
        if let Some(key) = view["key"].as_str().filter(|key| crate::shop::is_key(key)) {
            let _ = self.shop.kept.keep_key(package, key);
            return;
        }
        if self.shop.kept.key_of(package).is_some() || view["state"] != "open" {
            return;
        }
        let again = self.opening(record).and_then(|opening| self.sent(&opening));
        let Ok(Ok(again)) = again else { return };
        match (
            again["key"].as_str().filter(|key| crate::shop::is_key(key)),
            &record.add,
        ) {
            (Some(key), _) if again["package"] == package => {
                let _ = self.shop.kept.keep_key(package, key);
            }
            (None, Some(key)) => {
                let _ = self.shop.kept.keep_key(package, key);
            }
            _ => {}
        }
    }
}

const CLOSED: &str = "the exit has closed the channel: close it here, and what is left comes home";

/// What the tokens of a channel need of it: its id, whether it is open
/// here, the most that was signed over, and the payer's signature on a
/// balance it signed over before ([`signed_at`]).
pub(crate) struct Signer<'a> {
    pub id: String,
    pub open: bool,
    pub balance: u64,
    pub sign: &'a dyn Fn(u64) -> Option<String>,
}

impl<'a> Signer<'a> {
    fn of(record: &Record, sign: &'a dyn Fn(u64) -> Option<String>) -> Signer<'a> {
        Signer { id: record.id(), open: record.state == State::Open, balance: record.balance, sign }
    }
}

/// Tokens for what a channel pays (fips-exit's docs/reputation.md, *Payment
/// channels*), as fips-exit-pay asks for them: under one report key for the
/// channel, kept in one entry in the shop's `reports` with all it was
/// given, for 100 sat or more paid since its last ones, and for what is left
/// at its close. Asked in a request of their own after a payment, on a
/// balance the exit has, so that a refusal of the tokens never refuses a
/// payment; the close carries those for what is left, and is sent again
/// without where they are refused.
impl Payer<'_> {
    /// What is kept of the tokens of channel `id`.
    fn entry(&self, id: &str) -> Option<Value> {
        self.shop.kept.reports().into_iter().rev().find(|kept| kept["channel"] == id)
    }

    /// Tokens for what `record` paid, after a payment the exit answered with
    /// `view`; what the channel has of them now, for the screen.
    fn tokens_after(&self, record: &Record, view: &Value) -> Option<Value> {
        let sign = |balance| signed_at(record, balance);
        let channel = Signer::of(record, &sign);
        self.tokens(&channel, view);
        self.entry(&channel.id).as_ref().map(tokens_shown)
    }

    /// Tokens for what `channel` paid since its last ones, where the exit's
    /// `view` says that is 100 sat or more. What was asked before and not
    /// answered is asked again first, as it was.
    pub(crate) fn tokens(&self, channel: &Signer, view: &Value) {
        if self.shop.exit.is_none() || !channel.open || view["state"] != "open" {
            return;
        }
        let id = &channel.id;
        let kept = self.entry(id);
        if let Some(entry) = kept.as_ref().filter(|entry| tokens::waits(entry)) {
            self.tokens_again(channel, entry);
            return;
        }
        if kept.as_ref().is_some_and(|kept| kept["why"].is_string()) {
            return;
        }
        let Some(from) = view["tokens_from"].as_u64() else {
            if kept.is_none() {
                self.names_none(id, view);
            }
            return;
        };
        // No more than the payer signed over, whatever the exit says it has.
        let balance = view["balance"].as_u64().unwrap_or(0).min(channel.balance);
        if balance < from.saturating_add(tokens::CHANNEL_STEP) {
            return;
        }
        let Some(signature) = (channel.sign)(balance) else { return };
        let Some(sent) = self.batch(id, kept, view, from, balance) else { return };
        let asked = json!({ "channel": id, "balance": balance, "signature": signature, "tokens": sent });
        self.tokens_sent(id, &asked);
    }

    /// What the kept `entry` of `channel` waits for, asked again as it was:
    /// the exit answers it with what it signed, if it did, whatever the
    /// channel is now.
    fn tokens_again(&self, channel: &Signer, entry: &Value) {
        let (Some(sent), Some(balance)) = (tokens::channel_asked_again(entry), entry["balance"].as_u64()) else {
            return;
        };
        let Some(signature) = (channel.sign)(balance) else { return };
        let asked = json!({ "channel": channel.id, "balance": balance, "signature": signature, "tokens": sent });
        self.tokens_sent(&channel.id, &asked);
    }

    /// Tokens for what channel `id` paid from `from` to `balance`, as the
    /// exit's `view` has it: blinded with the exit's certificate, and kept
    /// before they are sent, or not asked for. Kept only where what is kept
    /// of the channel is still `kept`: another call that asked for its
    /// tokens meanwhile is not undone. What the request carries as its
    /// `tokens`.
    fn batch(&self, id: &str, kept: Option<Value>, view: &Value, from: u64, balance: u64) -> Option<Value> {
        let exit = self.shop.exit?;
        let found = self.certificate(kept.as_ref(), id, view)?;
        let mut entry = kept.clone().unwrap_or_else(|| json!({ "channel": id }));
        if let Some(package) = view["package"].as_str().filter(|package| crate::shop::is_package_id(package)) {
            entry["package"] = json!(package);
        }
        let sent = tokens::channel_asking(&mut entry, &exit, &found, from, balance, self.now())?;
        let changed = self.shop.kept.change_reports(self.now(), |reports| {
            let at = reports.iter().rposition(|kept| kept["channel"] == id);
            if at.map(|at| &reports[at]) != kept.as_ref() {
                return false;
            }
            if let Some(at) = at {
                reports.remove(at);
            }
            reports.push(entry);
            true
        });
        match changed {
            Ok(true) => Some(sent),
            // Another call asks for them.
            Ok(false) => None,
            Err(why) => {
                tracing::warn!(error = %why, "no tokens asked for the channel: what unblinds them cannot be kept");
                None
            }
        }
    }

    /// The exit's certificate for channel `id`'s next tokens: the one its
    /// tokens were given with before, where the terms still name its keys,
    /// or else the relays'. None where tokens are not to be asked for now.
    fn certificate(&self, kept: Option<&Value>, id: &str, view: &Value) -> Option<tokens::Found> {
        let exit = self.shop.exit?;
        let terms = match self.shop.terms_of() {
            Ok(terms) => terms,
            Err(stop) => {
                tracing::info!("the exit's terms could not be read ({}): the channel's tokens wait", stop.said);
                return None;
            }
        };
        if let (Some((period, keys)), Some(kept)) = (tokens::named(&terms), kept)
            && tokens::current(period, self.now())
        {
            for event in tokens::certificates_of(kept) {
                let tags: Option<Vec<Vec<String>>> = serde_json::from_value(event["tags"].clone()).ok();
                let certificate = tags
                    .zip(event["created_at"].as_u64())
                    .and_then(|(tags, created_at)| fips_exit_proto::tokens::Certificate::read(&tags, created_at));
                if let Some(certificate) =
                    certificate.filter(|certificate| certificate.period == period && certificate.key_set() == keys)
                {
                    return Some(tokens::Found { certificate, event });
                }
            }
        }
        // Read not long ago, and no relay answered: not again yet.
        if relays_again(self.npub()) > self.now() {
            return None;
        }
        match self.shop.certified(&terms, &exit) {
            Ok(found) => Some(found),
            Err((why, true)) => {
                self.without(id, view, why);
                None
            }
            // Perhaps this phone's doing: read again a while later.
            Err((why, false)) => {
                relays_again_at(self.npub(), self.now() + RELAYS_AGAIN);
                tracing::info!("{why}: the channel's tokens are asked for with a later payment");
                None
            }
        }
    }

    /// The exit's answer to the first payment of channel `id`, `view`, names
    /// no tokens: an exit that gives none, where its terms name no token
    /// keys, which is kept; else, a fault of the moment, and the next
    /// payment looks again.
    fn names_none(&self, id: &str, view: &Value) {
        if let Ok(terms) = self.shop.terms_of()
            && tokens::named(&terms).is_none()
        {
            self.without(id, view, "the exit gives no tokens");
        }
    }

    /// Channel `id` is paid without tokens from now on, by the exit's doing,
    /// `why`: kept so. Those it was given before are kept.
    fn without(&self, id: &str, view: &Value, why: &str) {
        let (now, balance) = (self.now(), view["balance"].as_u64().unwrap_or(0));
        let package = view["package"]
            .as_str()
            .filter(|package| crate::shop::is_package_id(package))
            .map(str::to_string);
        let _ = self.shop.kept.change_reports(now, |reports| {
            match reports.iter_mut().rev().find(|kept| kept["channel"] == id) {
                Some(kept) => {
                    kept["why"] = json!(why);
                    kept["by_exit"] = json!(true);
                    kept["asked"] = json!([]);
                }
                None => {
                    let mut entry = tokens::without(balance, now, why, true);
                    entry["channel"] = json!(id);
                    if let Some(package) = package {
                        entry["package"] = json!(package);
                    }
                    reports.push(entry);
                }
            }
        });
    }

    /// Send what asks for channel `id`'s tokens, `asked`, and see what came
    /// of it: dropped where the exit says they were not given, asked again
    /// with the next payment where that is not known.
    fn tokens_sent(&self, id: &str, asked: &Value) {
        match self.sent(asked) {
            Ok(Ok(view)) => self.tokens_came(id, &asked["tokens"], &view),
            Ok(Err(answer)) if not_given(&answer) => self.batch_dropped(id),
            Ok(Err(_)) | Err(_) => {}
        }
    }

    /// What the exit's answer `view` carries of channel `id`'s tokens, asked
    /// as `sent`: none where what the channel waits for is no longer that
    /// (another call's, settled meanwhile).
    fn tokens_came(&self, id: &str, sent: &Value, view: &Value) {
        if self.entry(id).as_ref().and_then(tokens::channel_asked_again).as_ref() != Some(sent) {
            return;
        }
        let package = view["package"].as_str().unwrap_or_default();
        self.shop.tokens_came(("channel", id), "", package, view, false);
    }

    /// What channel `id` waits for is not given: dropped.
    fn batch_dropped(&self, id: &str) {
        if self.entry(id).is_some_and(|entry| tokens::waits(&entry)) {
            let _ = self.shop.kept.change_reports(self.now(), |reports| {
                if let Some(kept) = reports.iter_mut().rev().find(|kept| kept["channel"] == id) {
                    kept["asked"] = json!([]);
                }
            });
        }
    }

    /// What asks the exit to close `channel`: with tokens for what is left
    /// of it since its last ones, where there is any, and whether it does.
    /// What it waits for is asked again first; where that is still not
    /// known (the exit away, say), the close asks for none, and nothing more
    /// is asked of the exit before it.
    fn closing(&self, channel: &Signer) -> (Value, bool) {
        let id = &channel.id;
        let plain = json!({ "channel": id, "close": true });
        if self.shop.exit.is_none() || !channel.open {
            return (plain, false);
        }
        if let Some(entry) = self.entry(id).filter(tokens::waits) {
            self.tokens_again(channel, &entry);
        }
        let kept = self.entry(id);
        if kept.as_ref().is_some_and(|kept| kept["why"].is_string() || tokens::waits(kept)) {
            return (plain, false);
        }
        let view = match (self.shop.ask)("GET", &format!("/v1/channel/{id}"), None) {
            Ok(answer) if answer.status == 200 => answer.body,
            _ => return (plain, false),
        };
        let (Some(from), Some(balance)) = (view["tokens_from"].as_u64(), view["balance"].as_u64()) else {
            return (plain, false);
        };
        // The close names the balance the exit has: tokens for it only where
        // the payer signed it over.
        if balance <= from || (channel.sign)(balance).is_none() {
            return (plain, false);
        }
        match self.batch(id, kept, &view, from, balance) {
            Some(sent) => (json!({ "channel": id, "close": true, "balance": balance, "tokens": sent }), true),
            None => (plain, false),
        }
    }

    /// What came of a close that asked for tokens, `sent`: where the exit
    /// refused it, it is asked to close the channel without them. They are
    /// dropped where the refusal says they were not given, and asked again
    /// once the channel is closed where it does not.
    fn closed_tokens(
        &self,
        id: &str,
        closing: &Value,
        sent: Result<Result<Value, Answer>, Stop>,
    ) -> Result<Result<Value, Answer>, Stop> {
        match sent {
            Ok(Err(answer)) if answer.body["code"] != "no-such-channel" => {
                if not_given(&answer) {
                    self.batch_dropped(id);
                }
                tracing::info!(
                    "the exit does not close the channel with tokens for what is left of it ({}): it is asked to \
                     close it without",
                    refusal(&answer)
                );
                self.sent(&json!({ "channel": id, "close": true }))
            }
            Ok(Ok(view)) => {
                self.tokens_came(id, &closing["tokens"], &view);
                Ok(Ok(view))
            }
            other => other,
        }
    }

    /// What `channel` still waits for once its close was asked for, asked
    /// again: the exit gives what it signed whatever the channel is.
    fn tokens_left(&self, channel: &Signer) {
        if let Some(entry) = self.entry(&channel.id).filter(tokens::waits) {
            self.tokens_again(channel, &entry);
        }
    }
}

/// How long paying through a channel waits before it reads the relays
/// again for the exit's certificate, where none of them answered.
const RELAYS_AGAIN: u64 = 600;

/// When the relays are next read for each exit's channel certificate: a
/// payment is a call of its own, and paying as it is used makes one every
/// look.
static RELAYS_READ: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn relays_again(npub: &str) -> u64 {
    let read = RELAYS_READ.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    read.as_ref().and_then(|read| read.get(npub).copied()).unwrap_or(0)
}

fn relays_again_at(npub: &str, at: u64) {
    let mut read = RELAYS_READ.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    read.get_or_insert_with(HashMap::new).insert(npub.to_string(), at);
}

/// Whether the mint `url` of a channel that expires at `expiry` is to be
/// waited for: it does not answer at all (asked for its keysets, by a
/// [`Mint`] of its own, which has nothing of an earlier answer), and it is
/// not yet [`AWAY`] past the expiry.
fn mint_away(url: &str, now: u64, expiry: u64) -> bool {
    now <= expiry.saturating_add(AWAY) && Mint::at(url).and_then(|mint| mint.keysets()).is_err()
}

/// What closing says where what is left did not come home (`why`).
/// Where the mint does not answer at all (`away`: with no internet), it is
/// the payer's still, kept, and comes home when it answers: the channel
/// waits, and is not offered to be set aside, which would leave it there.
fn not_back(why: String, away: bool, said: Option<&Said>, capacity: u64) -> Stop {
    if !away {
        return failed(why);
    }
    let closed = said
        .map(|(balance, _)| format!("the exit says it closed the channel, at {balance} of {capacity} sat; "))
        .unwrap_or_default();
    waiting(format!(
        "{closed}what is left of it comes home once the mint answers: close it again then ({why})"
    ))
}

/// The payer's signature on `balance` of channel `record`, where it signed
/// that balance over before: no other is signed for tokens, so that asking
/// for them gives the exit nothing it did not have.
fn signed_at(record: &Record, balance: u64) -> Option<String> {
    let signed = balance == record.balance || record.signed.contains(&balance);
    signed.then(|| record.sign(balance).ok()).flatten()
}

/// Does the exit's refusal `answer` say that what it was asked for was not
/// given? A refusal of what was asked (4xx), and not one to ask again
/// (429), nor a fault of its own, which can come after it kept them.
fn not_given(answer: &Answer) -> bool {
    (400..500).contains(&answer.status) && answer.status != 429
}

fn f_said(f: &Failed) -> String {
    match f {
        Failed::NotSent(why) | Failed::NotKnown(why) | Failed::Refused(why) => why.clone(),
    }
}

/// The exits paid as they are used, now: a flag each, which stops its
/// thread.
static KEEPING: Mutex<Option<HashMap<String, Arc<AtomicBool>>>> = Mutex::new(None);

fn keeping(npub: &str) -> bool {
    let keeping = KEEPING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    keeping.as_ref().is_some_and(|k| k.contains_key(npub))
}

pub fn stop_keeping(npub: &str) {
    let mut keeping = KEEPING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(flag) = keeping.get_or_insert_with(HashMap::new).remove(npub) {
        flag.store(true, Ordering::SeqCst);
    }
}

/// Pay `npub` as its package is used, through its open channel: a look
/// every [`KEEP_EVERY`], in a thread of its own, by `look` (one
/// `channel_keep_step`, as the screen would ask it). Until the channel has
/// nothing more to pay, the exit is away for [`SILENT`] looks in a row, a
/// step is refused, or [`stop_keeping`]. While this process runs: it is not
/// begun again by itself after the app is.
pub fn keep(npub: &str, look: impl Fn() -> Value + Send + 'static) -> bool {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut keeping = KEEPING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let keeping = keeping.get_or_insert_with(HashMap::new);
        if keeping.contains_key(npub) {
            return false;
        }
        keeping.insert(npub.to_string(), stop.clone());
    }
    let npub = npub.to_string();
    let named = npub.clone();
    let spawned = std::thread::Builder::new().name("fips-channel-keep".into()).spawn(move || {
        let mut silent = 0;
        while !stop.load(Ordering::SeqCst) {
            // A step that panics ends paying as it is used, and says so.
            let looked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&look))
                .unwrap_or_else(|_| json!({ "done": "a step of paying as it is used failed inside this app" }));
            let ends = match looked["error"].as_str() {
                None => looked["done"].is_string(),
                // A look that did not happen (the exit away, busy, or not as
                // it should be just now): looked again, and not for ever.
                Some(_) => {
                    silent += 1;
                    silent >= SILENT
                }
            };
            if looked["error"].is_null() {
                silent = 0;
            }
            if ends {
                tracing::info!("paying {npub:.16}… as it is used stops: {looked}");
                break;
            }
            // In short sleeps, so that a stop is not waited on for long.
            for _ in 0..KEEP_EVERY.as_secs() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        let mut keeping = KEEPING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(keeping) = keeping.as_mut()
            && keeping.get(&npub).is_some_and(|flag| Arc::ptr_eq(flag, &stop))
        {
            keeping.remove(&npub);
        }
    });
    if spawned.is_err() {
        stop_keeping(&named);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    use super::*;
    use crate::shop::tests::{NOW, PACKAGE, dir, ok, relays_with_tokens, signed_for, terms, terms_with_tokens};
    use crate::shop::{Ask, Kept};
    use crate::tokens::tests::key_of;

    const CHANNEL: &str = "c0ffee0000000000000000000000000000000000000000000000000000000001";

    /// A payer at the exit `npub` whose key is `key_of(7)`, keeping what is
    /// kept in `at`, asking the exit by `ask` and the relays by
    /// `certificates`. Each test has an npub of its own: when the relays are
    /// next read is kept for each exit, in this process.
    fn payer_at<T>(
        at: &Path,
        npub: &str,
        ask: &Ask,
        certificates: &dyn Fn(u64) -> (Vec<Value>, usize, usize),
        run: impl FnOnce(&Payer) -> T,
    ) -> T {
        let shop = Shop {
            ask,
            npub,
            kept: Kept::at(at, npub),
            now: NOW,
            pace: Duration::ZERO,
            exit: Some(key_of(7)),
            certificates,
        };
        let journal = Journal::at(Some(&at.join("channels").display().to_string()), &|_| None);
        run(&Payer { shop: &shop, journal })
    }

    /// The relays of an exit that signs tokens, all answering.
    fn relays(_: u64) -> (Vec<Value>, usize, usize) {
        (relays_with_tokens(), 1, 1)
    }

    /// Relays that give nothing: none answered.
    fn no_relay(_: u64) -> (Vec<Value>, usize, usize) {
        (Vec::new(), 0, 1)
    }

    /// The payer's signature on any balance it signed over: `most`, or one
    /// in `before`.
    fn signs(most: u64, before: &[u64]) -> impl Fn(u64) -> Option<String> + '_ {
        move |balance| (balance == most || before.contains(&balance)).then(|| format!("signature-{balance}"))
    }

    fn open(balance: u64, sign: &dyn Fn(u64) -> Option<String>) -> Signer<'_> {
        Signer { id: CHANNEL.into(), open: true, balance, sign }
    }

    /// The exit's view of the channel at `balance`, its next tokens from
    /// `from` where it gives them.
    fn view(balance: u64, from: Option<u64>) -> Value {
        let mut view = json!({ "channel": CHANNEL, "state": "open", "balance": balance, "package": PACKAGE });
        if let Some(from) = from {
            view["tokens_from"] = json!(from);
        }
        view
    }

    /// `terms`, as the exit `npub` says them.
    fn of(npub: &str, mut terms: Value) -> Value {
        terms["exit"]["npub"] = json!(npub);
        terms
    }

    /// The exit `npub`, which signs what a channel asks for, from what it
    /// asks.
    fn signing<'a>(
        npub: &'a str,
        asked: &'a RefCell<Vec<Value>>,
    ) -> impl Fn(&str, &str, Option<&Value>) -> Result<Answer, Failed> + 'a {
        move |method, path, body| match (method, path) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            ("POST", "/v1/channel") => {
                let body = body.unwrap().clone();
                asked.borrow_mut().push(body.clone());
                let (balance, from) = (body["balance"].as_u64().unwrap(), body["tokens"]["from"].as_u64().unwrap());
                let mut answer = view(balance, Some(balance));
                answer["tokens"] = signed_for(&body["tokens"], balance - from);
                ok(200, answer)
            }
            _ => panic!("asked {method} {path}"),
        }
    }

    fn entry(at: &Path, npub: &str) -> Value {
        let kept = Kept::at(at, npub).reports();
        assert_eq!(kept.len(), 1, "{kept:?}");
        kept[0].clone()
    }

    /// A mint of the test's own, its keys in the test: what an exit that
    /// locks a channel (`fund`) gets signed at the mint.
    struct Signs {
        secrets: std::collections::BTreeMap<u64, cashu::nuts::SecretKey>,
        keyset: cashu::nuts::KeySet,
    }

    const MINT: &str = "https://mint.example.org";

    impl Signs {
        fn new(fee_ppk: u64) -> Signs {
            let secrets: std::collections::BTreeMap<u64, cashu::nuts::SecretKey> =
                (0..13).map(|bit| (1u64 << bit, cashu::nuts::SecretKey::generate())).collect();
            let keys = cashu::nuts::Keys::new(
                secrets.iter().map(|(amount, k)| (cashu::Amount::from(*amount), k.public_key())).collect(),
            );
            let id = cashu::nuts::Id::v2_from_data(&keys, &cashu::nuts::CurrencyUnit::Sat, fee_ppk, None);
            let keyset = cashu::nuts::KeySet {
                id,
                unit: cashu::nuts::CurrencyUnit::Sat,
                active: Some(true),
                keys,
                input_fee_ppk: fee_ppk,
                final_expiry: None,
            };
            Signs { secrets, keyset }
        }

        fn sign(&self, outputs: &[cashu::nuts::BlindedMessage]) -> Vec<BlindSignature> {
            outputs
                .iter()
                .map(|output| {
                    let k = &self.secrets[&output.amount.to_u64()];
                    let c = cashu::dhke::sign_message(k, &output.blinded_secret).unwrap();
                    BlindSignature::new(output.amount, c, output.keyset_id, &output.blinded_secret, k).unwrap()
                })
                .collect()
        }

        /// A token of coins of `amounts`.
        fn token(&self, amounts: &[u64]) -> String {
            let proofs = amounts
                .iter()
                .map(|amount| {
                    let secret = cashu::secret::Secret::generate();
                    let (blinded, r) = cashu::dhke::blind_message(secret.as_bytes(), None).unwrap();
                    let output = cashu::nuts::BlindedMessage::new(cashu::Amount::from(*amount), self.keyset.id, blinded);
                    let keys = &self.keyset.keys;
                    cashu::dhke::construct_proofs(self.sign(&[output]), vec![r], vec![secret], keys).unwrap().remove(0)
                })
                .collect();
            cashu::nuts::Token::new(MINT.parse().unwrap(), proofs, None, cashu::nuts::CurrencyUnit::Sat).to_string()
        }

        /// As a channel has it.
        fn of_channel(&self) -> fips_exit_channel::Keyset {
            fips_exit_channel::Keyset {
                id: self.keyset.id,
                unit: "sat".into(),
                fee_ppk: self.keyset.input_fee_ppk,
                keys: self.keyset.keys.iter().map(|(amount, key)| (amount.to_u64(), *key)).collect(),
            }
        }
    }

    /// The terms of an exit `npub` that takes channels at [`MINT`], whose
    /// key is `receiver`'s; and locks them itself, where `change`.
    fn channel_terms(npub: &str, receiver: &cashu::nuts::PublicKey, change: bool) -> Value {
        let mut terms = of(npub, terms());
        terms["change"] = json!(change);
        terms["channel"] = json!({
            "draft": DRAFT, "unit": "sat", "pubkey": receiver.to_hex(), "mints": [MINT],
            "life_least": 3600, "life_most": 7 * 24 * 3600, "capacity_most": 10_000,
        });
        terms
    }

    /// How the exit of [`locking`] behaves, and what it was sent.
    #[derive(Default)]
    struct Exit {
        /// It locks channels itself.
        change: bool,
        /// It turns `fund` away, with this code.
        refuse: Option<&'static str>,
        /// It gives no answer to `fund` this many times.
        lost: Cell<usize>,
        /// It gives no answer to a signature this many times.
        unsigned: Cell<usize>,
        /// It is paused: it takes no payment that pays more, and says so.
        paused: Cell<bool>,
        /// The balance it took.
        balance: Cell<u64>,
        /// The most it takes, and whether its view says so.
        most: Cell<Option<u64>>,
        says_most: Cell<bool>,
        asked: RefCell<Vec<Value>>,
    }

    /// An exit `npub` that locks the channel it is asked to (`fund`), as
    /// the mint signs it with `mint`'s keys, and takes the signatures sent;
    /// as `exit` says.
    fn locking<'a>(
        npub: &'a str,
        mint: &'a Signs,
        receiver: &'a cashu::nuts::SecretKey,
        exit: &'a Exit,
    ) -> impl Fn(&str, &str, Option<&Value>) -> Result<Answer, Failed> + 'a {
        move |method, path, body| match (method, path) {
            ("GET", "/v1/terms") => ok(200, channel_terms(npub, &receiver.public_key(), exit.change)),
            ("POST", "/v1/channel") => {
                let body = body.unwrap().clone();
                exit.asked.borrow_mut().push(body.clone());
                let params = fips_exit_channel::Params::from_json(&body["params"]);
                if body.get("fund").is_none() {
                    if exit.unsigned.get() > 0 {
                        exit.unsigned.set(exit.unsigned.get() - 1);
                        return Err(Failed::NotKnown("no answer in time".into()));
                    }
                    let balance = body["balance"].as_u64().unwrap();
                    if exit.paused.get() && balance > exit.balance.get() {
                        let paused = "The exit is paused: it sells nothing until it goes on.";
                        return ok(503, json!({ "error": paused, "code": "exit-down" }));
                    }
                    if exit.most.get().is_some_and(|most| balance > most) {
                        let had = exit.balance.get();
                        return ok(409, json!({ "error": "No room for more", "code": NO_ROOM, "balance": had }));
                    }
                    exit.balance.set(exit.balance.get().max(balance));
                    let mut view = json!({ "channel": body["channel"], "state": "open", "balance": body["balance"] });
                    if exit.paused.get() {
                        view["paused"] = json!(true);
                    }
                    return ok(200, view);
                }
                if let Some(code) = exit.refuse {
                    return ok(400, json!({ "error": "no", "code": code }));
                }
                if exit.lost.get() > 0 {
                    exit.lost.set(exit.lost.get() - 1);
                    return Err(Failed::NotKnown("no answer in time".into()));
                }
                let theirs = fips_exit_channel::Channel::between(params.unwrap(), mint.of_channel(), receiver).unwrap();
                let id = theirs.id().to_string();
                let funding = theirs.funded(&mint.sign(&theirs.funding_messages().unwrap())).unwrap();
                let outputs: Vec<cashu::nuts::BlindedMessage> =
                    serde_json::from_value(body["fund"]["change"]["outputs"].clone()).unwrap();
                ok(200, json!({
                    "channel": id, "state": "open", "balance": 0, "funding": funding,
                    "change": { "outputs": outputs, "signatures": mint.sign(&outputs) },
                }))
            }
            ("GET", channel) if channel.starts_with("/v1/channel/") => {
                let id = &channel["/v1/channel/".len()..];
                let mut view = json!({ "channel": id, "state": "open", "balance": exit.balance.get() });
                if let Some(most) = exit.most.get().filter(|_| exit.says_most.get()) {
                    view["balance_most"] = json!(most);
                }
                if exit.paused.get() {
                    view["paused"] = json!(true);
                }
                ok(200, view)
            }
            _ => panic!("asked {method} {path}"),
        }
    }

    fn signatures(exit: &Exit) -> usize {
        exit.asked.borrow().iter().filter(|body| body.get("fund").is_none()).count()
    }

    /// A phone with no internet has the exit lock its channel: it is locked
    /// as the channel's own outputs say, the change of the token is checked
    /// and kept to come home with it, and the exit is given the first
    /// signature, of nothing.
    #[test]
    fn a_channel_the_exit_locks_is_open_with_its_change() {
        for fee_ppk in [0, 100] {
            let (at, npub) = (dir(&format!("channel-fund-{fee_ppk}")), "npub1channelfund");
            let (mint, receiver) = (Signs::new(fee_ppk), cashu::nuts::SecretKey::generate());
            let exit = Exit { change: true, ..Exit::default() };
            let ask = locking(npub, &mint, &receiver, &exit);
            let keyset = serde_json::to_value(&mint.keyset).unwrap();
            let token = mint.token(&[512]);
            let opened = payer_at(&at, npub, &ask, &no_relay, |payer| {
                payer.open(Some(&token), Some(300), None, false, Some(&keyset))
            })
            .unwrap();
            assert_eq!(opened["channel"]["state"], "open", "{opened}");
            let asked = exit.asked.borrow();
            assert_eq!(asked.len(), 2, "{asked:?}");
            // Without what says how its coins were blinded.
            assert_eq!(asked[0]["fund"]["token"], json!(bare_text(&token)));
            assert_ne!(bare_text(&token), token);
            assert_eq!((asked[1]["balance"].as_u64(), asked[1]["signature"].is_string()), (Some(0), true));
            let journal = Journal::at(Some(&at.join("channels").display().to_string()), &|_| None);
            let record = Record::read(&journal.channel(npub).unwrap()).unwrap();
            assert!(record.by_exit && record.state == State::Open && !record.change_due);
            assert!(record.params.capacity <= 300 && record.params.capacity > 290, "{}", record.params.capacity);
            let worth = |proofs: &[Proof]| proofs.iter().map(|p| p.amount.to_u64()).sum::<u64>();
            assert_eq!((worth(&record.funding), worth(&record.change)), (record.params.funding, record.over));
            assert!(record.over > 0);
        }
    }

    /// A paused exit (fips-exit, *Pauses*): nothing is paid ahead; a
    /// payment it turns away for it is kept, signed, and not sent again
    /// till it goes on; then it is.
    #[test]
    fn nothing_is_paid_ahead_while_the_exit_is_paused() {
        let (at, npub) = (dir("channel-paused"), "npub1channelpaused");
        let (mint, receiver) = (Signs::new(0), cashu::nuts::SecretKey::generate());
        let exit = Exit { change: true, ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        let keyset = serde_json::to_value(&mint.keyset).unwrap();
        let token = mint.token(&[512]);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap();
            exit.paused.set(true);
            // Signatures of more than nothing: payments. (The first, of
            // nothing, of a channel the exit locked, is sent again as ever.)
            let paying = || {
                let asked = exit.asked.borrow();
                asked.iter().filter(|body| body.get("fund").is_none() && body["balance"] != 0).count()
            };
            let step = payer.keep_step(1_000_000, None).unwrap();
            assert_eq!(
                (step["paused"].as_bool(), step["paid"].as_u64(), step["view"]["paused"].as_bool()),
                (Some(true), Some(0), Some(true)),
                "{step}"
            );
            assert!(step["done"].is_null(), "paying as it is used goes on: {step}");
            assert_eq!(paying(), 0, "nothing paid");
            // Paid as the pause began: turned away, and kept to be sent.
            let refused = payer.pay(10).unwrap_err();
            assert!(refused.waiting && refused.said.contains("It is signed and kept"), "{}", refused.said);
            assert!(refused.said.contains("The exit is paused"), "{}", refused.said);
            assert_eq!(payer.kept().unwrap().unwrap().balance, 10);
            assert_eq!(paying(), 1);
            payer.keep_step(1_000_000, None).unwrap();
            assert_eq!(paying(), 1, "not sent again while paused");
            assert_eq!(exit.balance.get(), 0);
            // Gone on: sent at the next look, and paid ahead again.
            exit.paused.set(false);
            let _ = payer.keep_step(1_000_000, None);
            let sent: Vec<u64> = exit.asked.borrow().iter().filter_map(|body| body["balance"].as_u64()).collect();
            assert!(sent.ends_with(&[10, 14]), "{sent:?}");
        });
    }

    /// An exit that serves for a while: it is paid up to where it says; a
    /// payment it has no room for is not sent again, and the next one goes
    /// on from what it has.
    #[test]
    fn an_exit_with_no_room_is_paid_no_more_than_it_carries() {
        let (at, npub) = (dir("channel-no-room"), "npub1channelnoroom");
        let (mint, receiver) = (Signs::new(0), cashu::nuts::SecretKey::generate());
        let exit = Exit { change: true, ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        let keyset = serde_json::to_value(&mint.keyset).unwrap();
        let token = mint.token(&[512]);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap();
            payer.pay(5).unwrap();
            exit.most.set(Some(7));
            let refused = payer.pay(10).unwrap_err();
            assert!(!refused.waiting && refused.said.contains("at 15 sat"), "{}", refused.said);
            let kept = payer.kept().unwrap().unwrap();
            assert!(kept.balance == 5 && kept.signed.contains(&15), "{:?}", kept.signed);
            // The room is less than what is wanted, and not said: looked at
            // again, and nothing is over.
            let step = payer.keep_step(100_000_000, None).unwrap();
            assert_eq!((step["full"].as_bool(), step["paid"].as_u64()), (Some(true), Some(0)), "{step}");
            assert!(step["done"].is_null() && payer.kept().unwrap().unwrap().balance == 5, "{step}");
            // Said: paid up to it, and then waited for.
            exit.says_most.set(true);
            let _ = payer.keep_step(100_000_000, None);
            assert_eq!((exit.balance.get(), payer.kept().unwrap().unwrap().balance), (7, 7));
            let sent = signatures(&exit);
            let step = payer.keep_step(100_000_000, None).unwrap();
            assert_eq!((step["full"].as_bool(), step["view"]["balance_most"].as_u64()), (Some(true), Some(7)));
            let refused = payer.pay(1).unwrap_err();
            assert!(refused.said.contains("room for 0 sat"), "{}", refused.said);
            assert_eq!(signatures(&exit), sent, "nothing signed past it");
            exit.most.set(Some(9));
            let _ = payer.keep_step(100_000_000, None);
            assert_eq!(exit.balance.get(), 9);
            exit.most.set(Some(300));
            let refused = payer.pay(400).unwrap_err();
            assert!(refused.said.contains("the channel has"), "{}", refused.said);
            // Signed once, and lost on its way; meanwhile the room went down:
            // it is refused as it is sent again, and nothing is added to it.
            exit.most.set(Some(30));
            exit.unsigned.set(TRIES);
            assert!(payer.pay(10).unwrap_err().waiting);
            assert_eq!(payer.kept().unwrap().unwrap().balance, 19);
            exit.most.set(Some(12));
            let refused = payer.pay(1).unwrap_err();
            assert!(refused.said.contains("at 19 sat"), "{}", refused.said);
            let kept = payer.kept().unwrap().unwrap();
            assert!(kept.balance == 9 && !kept.signed.contains(&20), "{:?}", kept.signed);
            payer.pay(1).unwrap();
            assert_eq!(exit.balance.get(), 10);
        });
    }

    /// Locked, and the first signature lost: the channel is open all the
    /// same, and the signature sent again when it is gone on with.
    #[test]
    fn a_channel_the_exit_locked_is_open_with_its_first_signature_lost() {
        let (at, npub) = (dir("channel-fund-unsigned"), "npub1channelfundunsigned");
        let (mint, receiver) = (Signs::new(0), cashu::nuts::SecretKey::generate());
        let exit = Exit { change: true, unsigned: Cell::new(TRIES), ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        let keyset = serde_json::to_value(&mint.keyset).unwrap();
        let token = mint.token(&[512]);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            let opened = payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap();
            assert_eq!(opened["channel"]["state"], "open", "{opened}");
            assert_eq!(payer.kept().unwrap().unwrap().state, State::Open);
            let unanswered = signatures(&exit);
            payer.open(None, None, None, false, None).unwrap();
            assert_eq!(signatures(&exit), unanswered + 1);
        });
    }

    #[test]
    fn a_channel_the_exit_turns_away_is_set_aside_and_one_not_answered_goes_on() {
        let (mint, receiver) = (Signs::new(0), cashu::nuts::SecretKey::generate());
        let keyset = serde_json::to_value(&mint.keyset).unwrap();
        let token = mint.token(&[512]);
        // Turned away before anything went to the mint: nothing is under way,
        // and the token is the wallet's to take back.
        let (at, npub) = (dir("channel-fund-refused"), "npub1channelfundrefused");
        let exit = Exit { change: true, refuse: Some("too-much"), ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            let refused = payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap_err();
            assert!(!refused.waiting && refused.said.contains("untouched"), "{}", refused.said);
            assert!(payer.kept().unwrap().is_none());
        });
        // Turned away for what may come after the mint: kept, and the token
        // not to be taken back.
        let (at, npub) = (dir("channel-fund-unknown"), "npub1channelfundunknown");
        let exit = Exit { change: true, refuse: Some("something-new"), ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            let refused = payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap_err();
            assert!(refused.waiting, "{}", refused.said);
            assert_eq!(payer.kept().unwrap().unwrap().state, State::Locking);
        });
        // An exit that locks none itself is not asked to.
        let (at, npub) = (dir("channel-fund-none"), "npub1channelfundnone");
        let exit = Exit::default();
        let ask = locking(npub, &mint, &receiver, &exit);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            let refused = payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap_err();
            assert!(refused.said.contains("locks no channel itself"), "{}", refused.said);
            assert!(payer.kept().unwrap().is_none());
        });
        assert!(exit.asked.borrow().is_empty());
        // Its answer lost: kept, and going on with it asks the same again.
        let (at, npub) = (dir("channel-fund-lost"), "npub1channelfundlost");
        let exit = Exit { change: true, lost: Cell::new(TRIES), ..Exit::default() };
        let ask = locking(npub, &mint, &receiver, &exit);
        payer_at(&at, npub, &ask, &no_relay, |payer| {
            let waiting = payer.open(Some(&token), Some(300), None, false, Some(&keyset)).unwrap_err();
            assert!(waiting.waiting, "{}", waiting.said);
            let mut kept = payer.kept().unwrap().unwrap();
            assert_eq!(kept.state, State::Locking);
            // As 0.22.0 wrote it down: the token as it was given.
            assert_ne!(kept.token, token);
            kept.token = token.clone();
            payer.keep_record(&kept).unwrap();
            let opened = payer.open(None, None, None, false, None).unwrap();
            assert_eq!(opened["channel"]["state"], "open", "{opened}");
        });
        let asked = exit.asked.borrow();
        assert_eq!(asked[0]["fund"]["token"], json!(bare_text(&token)));
        assert!(asked.iter().filter(|body| body.get("fund").is_some()).all(|body| *body == asked[0]));
    }

    #[test]
    fn a_channel_is_given_tokens_for_each_hundred_sat_it_paid_in_one_entry() {
        let (at, npub) = (dir("channel-tokens"), "npub1channelgiven");
        let asked = RefCell::new(Vec::new());
        let ask = signing(npub, &asked);
        // 150 sat paid since none: asked for, in a request of their own.
        let sign = signs(150, &[]);
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        let sent = asked.borrow()[0].clone();
        assert_eq!((&sent["channel"], &sent["balance"], &sent["signature"]), (&json!(CHANNEL), &json!(150), &json!("signature-150")));
        assert_eq!((&sent["tokens"]["from"], sent["tokens"]["blinded"].as_array().map(Vec::len)), (&json!(0), Some(6)));
        let given = entry(&at, npub);
        assert_eq!((given["tokens"].as_array().map(Vec::len), &given["sat"], &given["package"]), (Some(6), &json!(150), &json!(PACKAGE)));
        assert!(!crate::tokens::waits(&given));
        assert_eq!(tokens_shown(&given), json!({ "state": "given", "count": 6, "sat": 150 }));
        // 70 more: under the step, nothing asked.
        let nothing = |m: &str, p: &str, _: Option<&Value>| -> Result<Answer, Failed> { panic!("asked {m} {p}") };
        let sign = signs(220, &[150]);
        payer_at(&at, npub, &nothing, &relays, |payer| payer.tokens(&open(220, &sign), &view(220, Some(150))));
        // 110 more: under the same report key, with the certificate kept, the
        // relays not read.
        let sign = signs(260, &[150, 220]);
        payer_at(&at, npub, &ask, &no_relay, |payer| payer.tokens(&open(260, &sign), &view(260, Some(150))));
        let sent = asked.borrow()[1].clone();
        assert_eq!((&sent["balance"], &sent["tokens"]["from"]), (&json!(260), &json!(150)));
        let again = entry(&at, npub);
        assert_eq!((again["tokens"].as_array().map(Vec::len), &again["sat"]), (Some(8), &json!(260)));
        assert_eq!(again["report"], given["report"]);
        assert_eq!(crate::tokens::certificates_of(&again).len(), 1);
        assert_eq!(crate::tokens::counted(&[again], NOW), (1, 0));
        // The exit says it has more than was signed over: tokens are asked
        // on what was, never more.
        let (at, npub) = (dir("channel-tokens-more"), "npub1channelmore");
        let asked = RefCell::new(Vec::new());
        let ask = signing(npub, &asked);
        let sign = signs(150, &[]);
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(150, &sign), &view(5000, Some(0))));
        assert_eq!(asked.borrow()[0]["balance"], 150);
    }

    #[test]
    fn a_batch_whose_answer_was_lost_is_asked_again_as_it_was_and_one_refused_anew() {
        let (at, npub) = (dir("channel-tokens-lost"), "npub1channellost");
        let lost = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            _ => Err(Failed::NotKnown("timed out".into())),
        };
        let sign = signs(150, &[]);
        payer_at(&at, npub, &lost, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        let waiting = entry(&at, npub);
        assert!(crate::tokens::waits(&waiting));
        let first = crate::tokens::channel_asked_again(&waiting).unwrap();
        // The next payment asks for those first, on the balance they were
        // asked on, and for nothing more this time.
        let asked = RefCell::new(Vec::new());
        let ask = signing(npub, &asked);
        let sign = signs(300, &[150]);
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(300, &sign), &view(300, Some(0))));
        assert_eq!(asked.borrow().len(), 1);
        assert_eq!((&asked.borrow()[0]["tokens"], &asked.borrow()[0]["balance"]), (&first, &json!(150)));
        assert_eq!(entry(&at, npub)["tokens"].as_array().map(Vec::len), Some(6));
        // Refused, as not given: dropped, and the next payment asks anew.
        let (at, npub) = (dir("channel-tokens-refused"), "npub1channelrefused");
        let refused = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            _ => ok(409, json!({ "error": "not the token keys of this period", "code": "token-keys" })),
        };
        payer_at(&at, npub, &refused, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        let dropped = entry(&at, npub);
        assert!(!crate::tokens::waits(&dropped) && dropped["why"].is_null());
        let asked = RefCell::new(Vec::new());
        let ask = signing(npub, &asked);
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        assert_eq!(asked.borrow().len(), 1);
        assert_ne!(asked.borrow()[0]["tokens"], crate::tokens::channel_asked_again(&waiting).unwrap());
        assert_eq!(entry(&at, npub)["tokens"].as_array().map(Vec::len), Some(6));
        // A fault of the exit's own (5xx): kept, and asked again as it was.
        let (at, npub) = (dir("channel-tokens-fault"), "npub1channelfault");
        let fault = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            _ => ok(500, json!({ "error": "the store is away" })),
        };
        payer_at(&at, npub, &fault, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        assert!(crate::tokens::waits(&entry(&at, npub)));
    }

    #[test]
    fn a_channel_of_an_exit_that_gives_none_is_kept_so_and_asks_no_more() {
        let (at, npub) = (dir("channel-tokens-none"), "npub1channelnone");
        let ask = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms())),
            _ => panic!("asked {m} {p}"),
        };
        let sign = signs(150, &[]);
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, None)));
        let none = entry(&at, npub);
        assert_eq!((&none["why"], &none["by_exit"], &none["package"]), (&json!("the exit gives no tokens"), &json!(true), &json!(PACKAGE)));
        assert_eq!(crate::tokens::counted(&[none], NOW), (0, 1));
        let nothing = |m: &str, p: &str, _: Option<&Value>| -> Result<Answer, Failed> { panic!("asked {m} {p}") };
        payer_at(&at, npub, &nothing, &relays, |payer| payer.tokens(&open(300, &sign), &view(300, Some(0))));
        // Its terms name token keys: a fault of the moment, nothing kept.
        let (at, npub) = (dir("channel-tokens-not-named"), "npub1channelnotnamed");
        let ask = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            _ => panic!("asked {m} {p}"),
        };
        payer_at(&at, npub, &ask, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, None)));
        assert!(Kept::at(&at, npub).reports().is_empty());
        // No exit key, a closed channel, or a balance not signed over: nothing.
        let (at, npub) = (dir("channel-tokens-nothing"), "npub1channelnothing");
        payer_at(&at, npub, &nothing, &relays, |payer| {
            payer.tokens(&Signer { open: false, ..open(150, &sign) }, &view(150, Some(0)));
            let unsigned = signs(149, &[]);
            payer.tokens(&open(150, &unsigned), &view(150, Some(0)));
        });
        assert!(Kept::at(&at, npub).reports().is_empty());
    }

    #[test]
    fn no_relay_answering_reads_them_again_ten_minutes_later() {
        let (at, npub) = (dir("channel-tokens-relays"), "npub1channelrelays");
        let read = Cell::new(0);
        let counted = |_: u64| {
            read.set(read.get() + 1);
            (Vec::new(), 0, 1)
        };
        let ask = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            _ => panic!("asked {m} {p}"),
        };
        let sign = signs(150, &[]);
        for _ in 0..3 {
            payer_at(&at, npub, &ask, &counted, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        }
        assert_eq!(read.get(), 1);
        assert!(Kept::at(&at, npub).reports().is_empty());
        assert_eq!(relays_again(npub), NOW + RELAYS_AGAIN);
    }

    /// What is left not brought home where the mint does not answer (with
    /// no internet): the channel waits, and says what the exit says it
    /// closed it at; where the mint answers, or has not for a day past the
    /// channel's expiry, the failure stands, and the channel may be set
    /// aside.
    #[test]
    fn a_close_with_no_mint_waits_and_one_the_mint_refuses_fails() {
        let why = || "the mint https://mint.example.org was not asked, or did not answer: io: no address".to_string();
        let said: Said = (5, Vec::new());
        let away = not_back(why(), true, Some(&said), 43);
        assert!(away.waiting, "{}", away.said);
        assert!(away.said.starts_with("the exit says it closed the channel, at 5 of 43 sat; what is left"), "{}", away.said);
        assert!(away.said.ends_with(&format!("({})", why())), "{}", away.said);
        let unsaid = not_back(why(), true, None, 43);
        assert!(unsaid.waiting && unsaid.said.starts_with("what is left of it comes home"), "{}", unsaid.said);
        let refused = not_back("the token is spent at the mint".into(), false, Some(&said), 43);
        assert!(!refused.waiting);
        assert_eq!(refused.said, "the token is spent at the mint");
        // A mint that does not answer (none is at that address) is waited
        // for till a day past the channel's expiry, and no more.
        let silent = "https://127.0.0.1:9";
        assert!(mint_away(silent, NOW, NOW + 3600));
        assert!(mint_away(silent, NOW + 3600 + AWAY, NOW + 3600));
        assert!(!mint_away(silent, NOW + 3601 + AWAY, NOW + 3600));
    }

    #[test]
    fn a_close_asks_for_what_is_left_and_is_sent_again_without_where_refused() {
        let (at, npub) = (dir("channel-tokens-close"), "npub1channelclose");
        let asked = RefCell::new(Vec::new());
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            ("GET", path) if path == format!("/v1/channel/{CHANNEL}") => ok(200, view(180, Some(100))),
            ("POST", "/v1/channel") => {
                let body = b.unwrap().clone();
                asked.borrow_mut().push(body.clone());
                let mut answer = view(180, Some(180));
                answer["state"] = json!("closing");
                answer["tokens"] = signed_for(&body["tokens"], 80);
                ok(200, answer)
            }
            _ => panic!("asked {m} {p}"),
        };
        let sign = signs(180, &[100]);
        let closing = payer_at(&at, npub, &ask, &relays, |payer| {
            let channel = open(180, &sign);
            let (closing, asks) = payer.closing(&channel);
            assert!(asks);
            let sent = payer.sent(&closing);
            payer.closed_tokens(CHANNEL, &closing, sent).unwrap().unwrap();
            closing
        });
        assert_eq!((&closing["close"], &closing["balance"], &closing["tokens"]["from"]), (&json!(true), &json!(180), &json!(100)));
        assert_eq!(entry(&at, npub)["tokens"].as_array().map(Vec::len), Some(8));
        // Refused with them: sent again without, and they are dropped.
        let (at, npub) = (dir("channel-tokens-close-refused"), "npub1channelcloserefused");
        let asked = RefCell::new(Vec::new());
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            ("GET", _) => ok(200, view(180, Some(100))),
            ("POST", "/v1/channel") => {
                let body = b.unwrap().clone();
                asked.borrow_mut().push(body.clone());
                match body["tokens"].is_object() {
                    true => ok(400, json!({ "error": "the tokens are not of its keys", "code": "tokens" })),
                    false => ok(200, view(180, Some(100))),
                }
            }
            _ => panic!("asked {m} {p}"),
        };
        payer_at(&at, npub, &ask, &relays, |payer| {
            let channel = open(180, &sign);
            let (closing, asks) = payer.closing(&channel);
            let sent = payer.sent(&closing);
            assert!(asks);
            payer.closed_tokens(CHANNEL, &closing, sent).unwrap().unwrap();
        });
        assert_eq!(asked.borrow().len(), 2);
        assert_eq!(asked.borrow()[1], json!({ "channel": CHANNEL, "close": true }));
        assert!(!crate::tokens::waits(&entry(&at, npub)));
        // A batch waits, and the exit is away: asked again once, then
        // nothing more before the close, which asks for none.
        let (at, npub) = (dir("channel-tokens-close-away"), "npub1channelcloseaway");
        let lost = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, of(npub, terms_with_tokens())),
            ("POST", "/v1/channel") => Err(Failed::NotKnown("timed out".into())),
            _ => panic!("asked {m} {p}"),
        };
        let sign = signs(150, &[]);
        payer_at(&at, npub, &lost, &relays, |payer| payer.tokens(&open(150, &sign), &view(150, Some(0))));
        assert!(crate::tokens::waits(&entry(&at, npub)));
        let posts = Cell::new(0);
        let away = |m: &str, p: &str, _: Option<&Value>| match (m, p) {
            ("POST", "/v1/channel") => {
                posts.set(posts.get() + 1);
                Err(Failed::NotKnown("timed out".into()))
            }
            _ => panic!("asked {m} {p}"),
        };
        let (closing, asks) = payer_at(&at, npub, &away, &relays, |payer| payer.closing(&open(150, &sign)));
        assert_eq!((closing, asks), (json!({ "channel": CHANNEL, "close": true }), false));
        assert_eq!(posts.get(), u32::try_from(TRIES).unwrap());
        assert!(crate::tokens::waits(&entry(&at, npub)));
    }
}
