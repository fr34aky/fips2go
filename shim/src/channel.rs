//! Paying an exit as it goes, by a payment channel (stage 9 of fips-exit's
//! `docs/paid-exit.md`, *The phone*; `docs/channels.md` here). Only with the
//! `channels` feature, which has the wallet too, and which no release builds.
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

use crate::shop::{Answer, Failed, Shop, Stop, TRIES, code_of, failed, refusal, text, waiting};

/// How long a channel lasts where nothing else is said, in hours: the exit
/// closes one at half its life, twelve hours at the most.
const HOURS: u64 = 24;
/// A channel's life is chosen this far inside what the exit takes, in
/// seconds: its clock and this one differ, and locking takes a moment.
const EDGE: u64 = 600;
/// Paying as it is used keeps this much paid ahead at the least, in MB,
/// and pays up to twice that.
pub const AHEAD_MB: u64 = 50;
/// How often the exit is asked whether it has closed a channel it was
/// asked to close.
const CLOSING: u32 = 24;
/// How often paying as it is used looks, and how many looks in a row the
/// exit may be away before it stops.
const KEEP_EVERY: Duration = Duration::from_secs(30);
const SILENT: u32 = 20;

/// The channel's side of the purchase screen: [`Shop`]'s way to the exit,
/// and where channels are written down.
pub struct Payer<'a> {
    pub shop: &'a Shop<'a>,
    pub journal: Journal,
}

/// The channel's terms, as the exit offers them now.
struct Offer {
    receiver: PublicKey,
    mints: Vec<String>,
    capacity_most: u64,
    /// The shortest and the longest life it takes, inside [`EDGE`].
    life: (u64, u64),
    price: u64,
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
        "bytes": view["bytes"].as_u64().unwrap_or(0),
        "left": view["left"].as_u64().unwrap_or(0),
        "standing": text(view, "standing", 12),
        "package": view["package"].as_str().filter(|id| crate::shop::is_package_id(id)),
        "closes": view["closes"].as_u64(),
    })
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
                "hours": [o.life.0.div_ceil(3600), o.life.1 / 3600],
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
    pub fn open(
        &self,
        token: Option<&str>,
        sat: Option<u64>,
        hours: Option<u64>,
        add: bool,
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
            (Some(record), Some(given)) if given.trim() != record.token => {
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
                let (record, mint) = self.planned(token.trim(), sat, hours, key)?;
                (record, mint, true)
            }
        };
        if record.state == State::Locking {
            self.lock(&mint, &mut record, fresh)?;
        }
        let view = match record.state {
            State::Open => self.asked(&record)?,
            _ => self.offered(&mut record)?,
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
    ) -> Result<(Record, Mint), Stop> {
        let offer = self.offer()?;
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
            Some(hours) => hours
                .checked_mul(3600)
                .filter(|life| (from..=to).contains(life))
                .ok_or_else(|| {
                    failed(format!(
                        "the exit takes channels that last {} to {} hours",
                        from.div_ceil(3600),
                        to / 3600
                    ))
                })?,
            None => (HOURS * 3600).clamp(from, to),
        };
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
        let mut record = payer::plan(&mint, token, &wanted).map_err(failed)?;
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
        if view["state"] == "open"
            && view["balance"]
                .as_u64()
                .is_some_and(|theirs| theirs < record.balance)
        {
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
            Ok(Ok(view)) => Ok(view),
            Ok(Err(answer)) if answer.body["code"] == "closed" => Err(failed(CLOSED)),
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
        let view = self.pay_through(&mut record, sat)?;
        self.keep_package_key(&record, &view);
        Ok(json!({ "channel": shown(&record), "view": view_shown(&view), "paid": sat }))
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
        let wanted = u128::from(ahead.saturating_mul(2).saturating_sub(left)) * u128::from(price);
        let sat = u64::try_from(wanted.div_ceil(1_000_000_000_000))
            .unwrap_or(u64::MAX)
            .clamp(1, room);
        let paid = self.pay_through(&mut record, sat)?;
        self.keep_package_key(&record, &paid);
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
        // The exit is asked to take it to the mint, and waited for: it does
        // so within seconds, when it is there. One that is locked and not
        // known to be open there is asked about too: the exit may have taken
        // it, and its answer been lost.
        let mut said: Option<Said> = None;
        let mut not_closed = None;
        if record.state != State::Locking {
            let id = record.id();
            let mut view = match self.sent(&json!({ "channel": id, "close": true })) {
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
        match came.map_err(failed)? {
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
        Ok(
            json!({ "channel": id, "how": word, "balance": balance, "home_sat": sat, "token": token }),
        )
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
