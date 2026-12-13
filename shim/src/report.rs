//! Reports of exits, made and sent (fips-exit's docs/reputation.md, *The
//! report* and *Sending*), as fips-exit-pay makes and sends them
//! (`payd/client/src/report.rs` there). Nothing here talks to an exit:
//!
//! - [`list`]: what this phone bought at an exit, what of it can report a
//!   problem, what it reported, and the days a report can be of: for
//!   *Report a problem* on the exit's shop.
//! - [`make`]: a report, with the tokens of a purchase (the newest that has
//!   them and was bought by the day of the problem), signed with its report
//!   key and kept beside them, to go out 2 to 26 hours later.
//! - [`name`] and [`publish_name`]: a name to a report, the user's own
//!   Nostr key's, signed in a NIP-55 signer (Amber): the event to be signed,
//!   with the report key's proof, and the signed one, checked as a reader
//!   checks it, kept to go out with the report.
//! - [`withdraw`]: what a purchase has still to go, taken back: a report or
//!   a name no relay took yet.
//! - [`send`]: what is due at every exit, to the public relays, each
//!   purchase's on connections of its own; from a job of the app's own,
//!   which [`next`] says when to run, never at the app's start or connect.
//!   The app's own traffic never goes through the VPN, so never through the
//!   exit a report is of: unlike fips-exit-pay, nothing waits for that.
//!
//! What it adds to an entry of `reports` (`shop::Kept`), as fips-exit-pay
//! does: `reported`, the report as signed, the newest made; `due`, when what
//! of it is not sent yet goes; and of what was sent, `sent` (when),
//! `sent_id` and `sent_dated` (the report's id and date: a report that
//! replaces it is never dated before it), and `name_sent_id`, of a name to
//! it (`named`). And, which fips-exit-pay does not keep: `went` and
//! `name_went`, the newest report and name a relay took, as signed, which
//! one withdrawn before it went goes back to; `withdrawn` and
//! `name_withdrawn`, the id of one withdrawn, which is kept as gone where a
//! relay took it all the same; and `given_up`, the id of a report that can
//! no longer go, which is shown as not sent.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use fips_exit_proto as proto;
use nostr_sdk::prelude::*;
use nostr_sdk::nostr::secp256k1::{Message, XOnlyPublicKey, schnorr};
use proto::report::{DAY, LIFETIME, Name, Problem, Report, Token, day_of};
use proto::tokens::{Certificate, DENOMINATIONS, MAX_TOKENS, key_id};
use serde_json::{Value, json};

use crate::shop::Kept;
use crate::tokens;

/// A report goes out this long after it is made, at the soonest and at the
/// latest: when, between them, is drawn at random as it is made.
const SOONEST: u64 = 2 * 3600;
const LATEST: u64 = 26 * 3600;
/// The job that sends waits up to this long past when something is due,
/// drawn afresh each time it is set.
const SEND_WAIT: u64 = 3600;
/// What no relay took is sent again this long after, at the soonest; and a
/// job set while something is due already runs no sooner, so that it never
/// runs as the app starts or connects.
const AGAIN: u64 = 3600;
/// A report made now goes out a day later at the latest, and is to be
/// taken then: what it says is dated at least this much less than its
/// lifetime ago.
const SENT_WITHIN: u64 = 2 * DAY;
/// How long a relay is waited for, to connect.
const CONNECT_WAIT: Duration = Duration::from_secs(10);
/// The most of a signed name that is read.
const MOST_READ: usize = 16 * 1024;
const NODES_OWN: &str = "that is this phone's own fips key, which the exit knows: a name is your own Nostr key's, never the node's";

/// Why no name can be put to a report: none of the purchase goes, and none
/// that went is still read.
const NOT_SENT: &str = "its report does not go out, or not before it expires, and no earlier one of it is read long enough: report again, then put your name to it";

/// What a relay said of each event sent to it, in their order: taken, or
/// why not; or why it was not reached.
pub type Said = Result<Vec<Result<(), String>>, String>;

/// `reports(action, params, dir)` of the app, at `now`, as JSON: see
/// [`list`], [`make`], [`name`], [`publish_name`], [`withdraw`], [`send`]
/// and [`next`]. Each answer but `list`'s says
/// when the job that sends is to run next (`next`, unix, or null).
pub fn json(action: &str, params: &Value, dir: &Path, now: u64) -> Value {
    let exit = || -> Result<String, Value> {
        // The npub names a file: written as the shop writes it
        // (`config::resolve_npub`), whatever it was given as.
        let npub = params["npub"].as_str().unwrap_or_default().trim();
        PublicKey::from_bech32(npub)
            .ok()
            .and_then(|key| key.to_bech32().ok())
            .ok_or_else(|| refused("npub", "no npub"))
    };
    let answer = match action {
        "list" => return exit().map_or_else(|refused| refused, |npub| list(dir, &npub, now)),
        "make" => match exit() {
            Ok(npub) => make(
                dir,
                &npub,
                params["problem"].as_str().unwrap_or_default(),
                params["day"].as_u64().unwrap_or(u64::MAX),
                now,
            ),
            Err(refused) => refused,
        },
        "name" => match exit() {
            Ok(npub) => name(
                dir,
                &npub,
                params["report"].as_str().unwrap_or_default(),
                params["reporter"].as_str().unwrap_or_default(),
                params["own"].as_str().unwrap_or_default(),
                now,
            ),
            Err(refused) => refused,
        },
        "withdraw" => match exit() {
            Ok(npub) => withdraw(dir, &npub, params["report"].as_str().unwrap_or_default(), now),
            Err(refused) => refused,
        },
        "publish_name" => match exit() {
            Ok(npub) => publish_name(dir, &npub, params, now),
            Err(refused) => refused,
        },
        "send" => {
            let relays = public_relays();
            send(dir, now, &|events| to_relays(&relays, events))
        }
        "next" => json!({}),
        _ => return refused("action", format!("no action {action}")),
    };
    let mut answer = answer;
    if let Some(object) = answer.as_object_mut() {
        object.insert("next".into(), json!(next(dir, now)));
    }
    answer
}

/// The public relays reports go to: the exits' (`exitfind::ADVERT_RELAYS`),
/// never the relay on the mesh, which knows this phone's npub.
pub fn public_relays() -> Vec<String> {
    crate::exitfind::ADVERT_RELAYS
        .iter()
        .filter(|url| url.starts_with("wss://"))
        .map(|url| url.to_string())
        .collect()
}

fn refused(code: &str, said: impl Into<String>) -> Value {
    json!({ "error": said.into(), "code": code })
}

/// What is kept of the exit `npub` in `dir`, at `now`: each purchase, the
/// newest first, what its tokens are worth, and what it reported; and the
/// days a report can be of now, the newest first (each the start of a day,
/// UTC): from today back to the first purchase with tokens, but no further
/// than a report is still taken once it goes.
pub fn list(dir: &Path, npub: &str, now: u64) -> Value {
    let mut entries = Kept::at(dir, npub).reports();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry["at"].as_u64().unwrap_or(0)));
    let purchases: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let reported = entry["reported"].is_object().then(|| {
                json!({
                    "problem": problem_of(&entry["reported"]),
                    "created_at": entry["reported"]["created_at"],
                    "sat": report_sat(entry),
                    "waits": report_waits(entry),
                    "given_up": entry["given_up"].is_string() && entry["given_up"] == entry["reported"]["id"],
                    "due": entry["due"],
                })
            });
            let named = PublicKey::from_hex(entry["named"]["pubkey"].as_str().unwrap_or_default())
                .ok()
                .and_then(|key| key.to_bech32().ok())
                .map(|npub| json!({ "npub": npub, "waits": name_waits(entry) }));
            json!({
                "order": entry["order"], "channel": entry["channel"], "package": entry["package"],
                "at": entry["at"], "sat": entry["sat"], "tokens_sat": tokens_sat(entry),
                "waits": tokens::waits(entry), "why": entry["why"], "reported": reported, "sent": entry["sent"],
                "report": entry["report"], "named": named, "nameable": nameable(entry, now),
            })
        })
        .collect();
    json!({ "purchases": purchases, "days": days(&entries, now) })
}

/// The days a report of a purchase in `entries` can be of at `now`, the
/// newest first.
fn days(entries: &[Value], now: u64) -> Vec<u64> {
    let today = day_of(now);
    // The first day still taken by a relay once it goes: `make` refuses any
    // day whose report would have expired by then.
    let first = day_of(now.saturating_add(SENT_WITHIN).saturating_sub(LIFETIME)) + DAY;
    let Some(bought) = entries
        .iter()
        .filter(|entry| reportable(entry))
        .filter_map(|entry| entry["at"].as_u64())
        .map(day_of)
        .min()
    else {
        return Vec::new();
    };
    let mut days = Vec::new();
    let mut day = today;
    while day >= first.max(bought) {
        days.push(day);
        let Some(before) = day.checked_sub(DAY) else { break };
        day = before;
    }
    days
}

/// A report of `problem` (its word) at the exit `npub`, of `day` (the start
/// of a day, UTC), at `now`: with the tokens of the newest purchase kept in
/// `dir` that has them and was bought by that day, worth the largest power
/// of ten not over its price, as other buyers' reports are; signed with its
/// report key, and kept to go out 2 to 26 hours later. What it is, or why
/// not (`error`, and `code`: `problem`, `npub`, `day`, `no_tokens`,
/// `not_signed` or `failed`).
pub fn make(dir: &Path, npub: &str, problem: &str, day: u64, now: u64) -> Value {
    let Some(problem) = Problem::from_word(problem) else {
        return refused("problem", "unreachable, not-served, broken or advert-wrong");
    };
    let Ok(exit) = PublicKey::from_bech32(npub) else { return refused("npub", "no npub") };
    let exit = exit.to_bytes();
    let kept = Kept::at(dir, npub);
    let entries = kept.reports();
    let today = day_of(now);
    if !day.is_multiple_of(DAY) || day > today {
        return refused("day", "a day to come, or not a day's start");
    }
    if day.saturating_add(LIFETIME) <= now.saturating_add(SENT_WITHIN) {
        return refused("day", "too long ago: a report lasts 90 days from its day, and goes out up to a day after");
    }
    let bought_by = |entry: &&Value| day_of(entry["at"].as_u64().unwrap_or(u64::MAX)) <= day;
    let Some(entry) = entries
        .iter()
        .filter(|entry| reportable(entry))
        .filter(bought_by)
        .max_by_key(|entry| entry["at"].as_u64().unwrap_or(0))
    else {
        return if entries.iter().any(reportable) {
            refused("day", "before every purchase with tokens")
        } else if entries.iter().any(tokens::waits) {
            refused("not_signed", "the tokens of a purchase here are not signed yet")
        } else {
            refused("no_tokens", "no purchase here holds report tokens")
        };
    };
    // Relays keep the later of two reports of one key, and of two of a
    // second the lower id: one that replaces a report sent is dated its day
    // or later; and a second after the one it replaces on its day, sent or
    // not, as that one may be going out right now.
    if entry["sent_dated"].as_u64().is_some_and(|sent| day < day_of(sent)) {
        return refused("day", "the report sent before is of a later day: one that replaces it is dated that day or later");
    }
    let earlier = [entry["sent_dated"].as_u64(), entry["reported"]["created_at"].as_u64()];
    let created_at = earlier
        .into_iter()
        .flatten()
        .filter(|&at| day_of(at) == day)
        .map(|at| at + 1)
        .fold(day, u64::max);
    let price = entry["sat"].as_u64().unwrap_or(0);
    let held = entry["tokens"].as_array().cloned().unwrap_or_default();
    let chosen = chosen_tokens(&held, &denominations(entry), power_of_ten_under(price));
    let sat: u64 = chosen.iter().map(|(_, sat)| sat).sum();
    let count = chosen.len();
    let report = Report { exit, problem, tokens: chosen.into_iter().map(|(token, _)| token).collect() };
    let Some(tags) = report.tags(created_at) else {
        return refused("failed", "no report can be made of these tokens");
    };
    let Some(secret) = entry["key"].as_str().and_then(tokens::unhex::<32>) else {
        return refused("failed", "the purchase's report key is not kept");
    };
    let Some(event) = signed(&secret, created_at, &tags) else {
        return refused("failed", "the purchase's report key does not sign");
    };
    let due = now + drawn(SOONEST, LATEST);
    let key = entry["report"].clone();
    let replaced = entry["reported"].is_object().then(|| {
        json!({ "problem": problem_of(&entry["reported"]), "created_at": entry["reported"]["created_at"] })
    });
    let changed = kept.change_reports(now, |reports| {
        let kept = reports.iter_mut().find(|kept| kept["report"] == key)?;
        let gone = went(kept);
        kept["went"] = gone;
        kept["withdrawn"] = Value::Null;
        kept["reported"] = event.clone();
        kept["due"] = json!(due);
        Some(())
    });
    match changed {
        Ok(Some(())) => json!({
            "problem": problem.word(), "created_at": created_at, "sat": sat, "tokens": count, "due": due,
            "replaced": replaced, "order": entry["order"], "channel": entry["channel"],
        }),
        Ok(None) => refused("failed", "the purchase is no longer kept"),
        Err(why) => refused("failed", format!("the report could not be kept: {why}")),
    }
}

/// The name of `reporter` (a key, hex or npub, as a NIP-55 signer gives it)
/// to the report of the purchase whose report key is `report` (hex), at the
/// exit `npub`, dated `now`: the event for `reporter` to sign, with the
/// report key's proof over `reporter` and the exit (`event`), and its npub.
/// Never the phone's own fips key, `own`: the exit knows it; and only
/// where a report of the purchase goes with it, or went and is still read.
/// Or why not (`error`, and `code`: `npub`, `reporter`, `own`,
/// `not_reported`, `not_sent` or `failed`).
pub fn name(dir: &Path, npub: &str, report: &str, reporter: &str, own: &str, now: u64) -> Value {
    let Ok(exit) = PublicKey::from_bech32(npub) else { return refused("npub", "no npub") };
    let Ok(reporter) = PublicKey::parse(reporter.trim()) else {
        return refused("reporter", "the signer gave no key");
    };
    let Ok(own) = PublicKey::parse(own.trim()) else {
        return refused("own", "this phone's own key is not known");
    };
    if reporter == own {
        return refused("own", NODES_OWN);
    }
    let entry = Kept::at(dir, npub).reports().into_iter().find(|entry| entry["report"] == report);
    let Some(entry) = entry.filter(|entry| entry["reported"].is_object()) else {
        return refused("not_reported", "no report of this exit made here has that report key");
    };
    if !nameable(&entry, now) {
        return refused("not_sent", NOT_SENT);
    }
    let Some(keys) = entry["key"]
        .as_str()
        .and_then(tokens::unhex::<32>)
        .and_then(|secret| SecretKey::from_slice(&secret).ok())
        .map(Keys::new)
    else {
        return refused("failed", "the purchase's report key is not kept");
    };
    let exit = exit.to_bytes();
    let proof = keys.sign_schnorr(&Message::from_digest(Name::digest(&reporter.to_bytes(), &exit)));
    let name = Name { report: keys.public_key().to_bytes(), exit, proof: proof.serialize() };
    json!({
        "event": { "pubkey": reporter.to_hex(), "created_at": now, "kind": proto::KIND, "tags": name.tags(), "content": "" },
        "npub": reporter.to_bech32().unwrap_or_default(),
    })
}

/// The signed name to a report at the exit `npub`, from a NIP-55 signer:
/// `params`' `event`, as it signed it, or the `unsigned` event that was
/// sent to it and its `signature`. Checked as a reader checks one (its id
/// and signature, its kind and empty content, its five tags, the exit, the
/// proof by the report key over its author and the exit) and kept to go
/// out with its report, where that is still to go, or alone 2 to 26 hours
/// from `now`. Never the phone's own fips key (`own`). Its author's npub,
/// when it goes (`due`) and whether with the report (`with_report`); or why
/// not (`error`, and `code`: `own`, `event`, `not_reported`, `not_sent` or
/// `failed`).
pub fn publish_name(dir: &Path, npub: &str, params: &Value, now: u64) -> Value {
    let Ok(exit) = PublicKey::from_bech32(npub) else { return refused("npub", "no npub") };
    let exit = exit.to_bytes();
    let Ok(own) = PublicKey::parse(params["own"].as_str().unwrap_or_default().trim()) else {
        return refused("own", "this phone's own key is not known");
    };
    let event = match (params["event"].as_str(), params["unsigned"].as_str(), params["signature"].as_str()) {
        (Some(text), _, _) if text.len() <= MOST_READ => Event::from_json(text.trim()).ok(),
        (None, Some(text), Some(signature)) if text.len() <= MOST_READ => UnsignedEvent::from_json(text.trim())
            .ok()
            .zip(tokens::unhex::<64>(signature.trim()).and_then(|bytes| schnorr::Signature::from_slice(&bytes).ok()))
            .and_then(|(unsigned, signature)| unsigned.add_signature(signature).ok()),
        _ => None,
    };
    let Some(event) = event else { return refused("event", "the signer gave no Nostr event") };
    if event.verify().is_err() {
        return refused("event", "its id or its signature does not hold");
    }
    let tags: Vec<Vec<String>> = event.tags.iter().map(|tag| tag.as_slice().to_vec()).collect();
    let name = (event.kind == Kind::from(proto::KIND) && event.content.is_empty())
        .then(|| Name::read(&tags))
        .flatten();
    let Some(name) = name else {
        return refused("event", "no name to a report as readers read one: its d, p, t, a and proof, and nothing else");
    };
    if name.exit != exit {
        return refused("event", "it names a report of another exit");
    }
    let report = proto::tokens::hex(&name.report);
    let kept = Kept::at(dir, npub);
    let entry = kept.reports().into_iter().find(|entry| entry["report"] == report.as_str());
    let Some(entry) = entry.filter(|entry| entry["reported"].is_object()) else {
        return refused("not_reported", "no report of this exit made here has its report key");
    };
    if !nameable(&entry, now) {
        return refused("not_sent", NOT_SENT);
    }
    let author = event.pubkey.to_bytes();
    let proved = (|| {
        let signature = schnorr::Signature::from_slice(&name.proof).ok()?;
        let key = XOnlyPublicKey::from_slice(&name.report).ok()?;
        let digest = Message::from_digest(Name::digest(&author, &exit));
        SECP256K1.verify_schnorr(&signature, &digest, &key).ok()
    })();
    if proved.is_none() {
        return refused("event", "its proof does not hold: it was made for another key than the one that signed it");
    }
    if event.pubkey == own {
        return refused("own", NODES_OWN);
    }
    let Ok(named) = serde_json::from_str::<Value>(&event.as_json()) else {
        return refused("failed", "the name could not be read back");
    };
    // With the report, where it is still to go; on its own otherwise.
    let together = with_report(&entry, now);
    let due = match entry["due"].as_u64() {
        Some(due) if together => due,
        _ => now + drawn(SOONEST, LATEST),
    };
    let changed = kept.change_reports(now, |reports| {
        let kept = reports.iter_mut().find(|kept| kept["report"] == report.as_str())?;
        kept["named"] = named.clone();
        kept["name_withdrawn"] = Value::Null;
        kept["due"] = json!(due);
        Some(())
    });
    match changed {
        Ok(Some(())) => json!({ "npub": event.pubkey.to_bech32().unwrap_or_default(), "due": due, "with_report": together }),
        Ok(None) => refused("failed", "the purchase is no longer kept"),
        Err(why) => refused("failed", format!("the name could not be kept: {why}")),
    }
}

/// What the purchase whose report key is `report` (hex), at the exit
/// `npub`, has still to go, taken back at `now`: its report, which goes back
/// to the one that went before it, if one did; and its name, which goes back
/// to the one that went before it likewise. Not what a relay took: that can
/// only be replaced; and one a relay takes while it is withdrawn is kept as
/// gone. What was taken back (`report`,
/// `name`), or why nothing (`error`, and `code`: `npub`, `sent`,
/// `not_reported` or `failed`).
pub fn withdraw(dir: &Path, npub: &str, report: &str, now: u64) -> Value {
    if PublicKey::from_bech32(npub).is_err() {
        return refused("npub", "no npub");
    }
    let changed = Kept::at(dir, npub).change_reports(now, |reports| {
        let kept = reports.iter_mut().find(|kept| kept["report"] == report && kept["reported"].is_object())?;
        let (report, name) = (report_waits(kept), name_waits(kept));
        if report {
            let gone = went(kept);
            kept["withdrawn"] = kept["reported"]["id"].clone();
            kept["reported"] = gone;
        }
        if name {
            kept["name_withdrawn"] = kept["named"]["id"].clone();
            kept["named"] = kept["name_went"].clone();
        }
        if report || name {
            kept["due"] = Value::Null;
        }
        Some((report, name))
    });
    match changed {
        Ok(Some((false, false))) => refused("sent", "nothing of it is still to go: what a relay took can only be replaced"),
        Ok(Some((report, name))) => json!({ "report": report, "name": name }),
        Ok(None) => refused("not_reported", "no report of this exit made here has that report key"),
        Err(why) => refused("failed", format!("it could not be taken back: {why}")),
    }
}

/// The exits whose files are kept in `dir`, by their npubs.
fn exits(dir: &Path) -> Vec<String> {
    let Ok(listed) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut npubs: Vec<String> = listed
        .filter_map(Result::ok)
        .filter_map(|file| file.file_name().to_str()?.strip_suffix(".json").map(str::to_string))
        .filter(|npub| npub.starts_with("npub1") && PublicKey::from_bech32(npub).is_ok())
        .collect();
    npubs.sort();
    npubs
}

/// Of every exit kept in `dir`, the entries with a report or a name to go
/// out at `now`: each with its exit's npub.
fn due(dir: &Path, now: u64) -> Vec<(String, Value)> {
    exits(dir)
        .into_iter()
        .flat_map(|npub| {
            Kept::at(dir, &npub)
                .reports()
                .into_iter()
                .filter(|entry| entry["due"].as_u64().is_some_and(|due| due <= now))
                .filter(|entry| report_waits(entry) || name_waits(entry))
                .map(move |entry| (npub.clone(), entry))
        })
        .collect()
}

/// When the job that sends is to run, at `now`: past the soonest that
/// something kept in `dir` is due, by a wait drawn afresh; an hour from now
/// at the soonest where that is now or past (it was not taken, or the job
/// was not set then). None where nothing is to go.
pub fn next(dir: &Path, now: u64) -> Option<u64> {
    let soonest = exits(dir)
        .into_iter()
        .flat_map(|npub| Kept::at(dir, &npub).reports())
        .filter(|entry| report_waits(entry) || name_waits(entry))
        .filter_map(|entry| entry["due"].as_u64())
        .min()?;
    Some(soonest.max(now + AGAIN) + drawn(0, SEND_WAIT))
}

/// Why what `entry` has to go out is given up, at `now`, if it is: its
/// report expired, which relays drop; or it is dated no later than one that
/// went out while it was made, which relays would keep instead.
fn report_given_up(entry: &Value, now: u64) -> Option<&'static str> {
    if !report_waits(entry) {
        return None;
    }
    let created_at = entry["reported"]["created_at"].as_u64().unwrap_or(0);
    if created_at.saturating_add(LIFETIME) <= now {
        return Some("it expired before a relay took it");
    }
    let sent = entry["sent_dated"].as_u64().unwrap_or(0);
    (created_at <= sent).then_some("it was made while the one before went out")
}

/// Can the name kept in `entry`, still to go, no longer go at `now`: no
/// report of it goes with it, or was taken and is still read?
fn name_given_up(entry: &Value, now: u64) -> bool {
    name_waits(entry) && !(entry["reported"].is_object() && (goes(entry, now) || read(entry, now)))
}

/// Can a name be put, at `now`, to the report kept in `entry`: it goes with
/// that report ([`with_report`]), or by itself to one of the purchase that
/// went, which relays still keep when it goes, 2 to 26 hours on and the
/// job's wait after?
fn nameable(entry: &Value, now: u64) -> bool {
    entry["reported"].is_object() && (with_report(entry, now) || read(entry, now + LATEST + SEND_WAIT))
}

/// Does a name kept at `now` go with the report kept in `entry`: it is still
/// to go, and is not given up when it goes, at its time or the job's next
/// run past it, and the job's wait after?
fn with_report(entry: &Value, now: u64) -> bool {
    let Some(due) = entry["due"].as_u64() else { return false };
    goes(entry, due.max(now + AGAIN) + SEND_WAIT)
}

/// Does a report of the purchase kept in `entry` that went still count at
/// `at`: relays keep it until 90 days after its date?
fn read(entry: &Value, at: u64) -> bool {
    entry["sent_dated"].as_u64().is_some_and(|dated| dated.saturating_add(LIFETIME) > at)
}

/// Is the report kept in `entry` still to go, and not one the next send
/// gives up (expired, or given up by part 6c, which did not mark it)?
fn goes(entry: &Value, now: u64) -> bool {
    report_waits(entry) && report_given_up(entry, now).is_none()
}

/// The newest report of `entry` that a relay took, as signed: `went`; or,
/// in an entry kept before there was `went`, the report kept where it went.
fn went(entry: &Value) -> Value {
    if entry["went"].is_object() {
        return entry["went"].clone();
    }
    let kept = &entry["reported"];
    if kept["id"].is_string() && kept["id"] == entry["sent_id"] { kept.clone() } else { Value::Null }
}

/// What goes out for one entry: its events, in their order, and where its
/// report and its name are among them.
struct Going {
    events: Vec<Value>,
    report: Option<usize>,
    name: Option<usize>,
}

/// What goes out for `entry`: the certificates its report's tokens are of,
/// first, so that a relay that checks tokens has their keys; the report;
/// and its name, last.
fn going(entry: &Value) -> Going {
    let mut events = Vec::new();
    let mut report = None;
    if report_waits(entry) {
        let tags = entry["reported"]["tags"].as_array().cloned().unwrap_or_default();
        let keys: Vec<&str> = tags
            .iter()
            .filter(|tag| tag[0] == "token")
            .filter_map(|tag| tag[1].as_str())
            .collect();
        for event in tokens::certificates_of(entry) {
            if certified_keys(&event).iter().any(|(key, _)| keys.contains(&key.as_str())) {
                events.push(event);
            }
        }
        report = Some(events.len());
        events.push(entry["reported"].clone());
    }
    let mut name = None;
    if name_waits(entry) {
        name = Some(events.len());
        events.push(entry["named"].clone());
    }
    Going { events, report, name }
}

/// Send what is due at `now` in `dir`, each entry's on connections of its
/// own (`relays` sends what it is given so, and says what each relay made of
/// it), so that no relay is shown two report keys together; and keep what
/// one relay or more took as sent. How many reports went (`sent`), how many
/// entries have something still to go (`left`), and how many were given up
/// (`given_up`).
pub fn send(dir: &Path, now: u64, relays: &dyn Fn(&[Value]) -> Vec<Said>) -> Value {
    let (mut sent, mut left, mut gave_up) = (0, 0, 0);
    for (npub, entry) in due(dir, now) {
        let kept = Kept::at(dir, &npub);
        let key = entry["report"].clone();
        let report_given = report_given_up(&entry, now);
        if report_given.is_some() || name_given_up(&entry, now) {
            if let Some(why) = report_given {
                tracing::info!(why, "a report is not sent");
            }
            // Only what was given up: what was made meanwhile is kept, with
            // its time. A name that still goes, by itself, goes the next time.
            let (given, name) = (entry["reported"]["id"].clone(), entry["named"]["id"].clone());
            let _ = kept.change_reports(now, |reports| {
                let Some(kept) = reports.iter_mut().find(|kept| kept["report"] == key) else { return };
                if report_given.is_some() && kept["reported"]["id"] == given {
                    kept["given_up"] = given.clone();
                }
                if kept["named"]["id"] == name && name_given_up(kept, now) {
                    tracing::info!("a name is not sent: no report of it is read");
                    let gone = kept["name_went"].clone();
                    kept["named"] = gone;
                }
                if !report_waits(kept) && !name_waits(kept) {
                    kept["due"] = Value::Null;
                }
            });
            gave_up += 1;
            continue;
        }
        let going = going(&entry);
        let said = relays(&going.events);
        for why in said.iter().filter_map(|said| said.as_ref().err()) {
            tracing::info!(why = %why, "a relay was not reached for a report");
        }
        let taken = |at: Option<usize>| {
            let at = at?;
            Some(said.iter().filter(|said| matches!(said.as_ref().map(|said| said.get(at)), Ok(Some(Ok(()))))).count())
        };
        let (report, name) = (taken(going.report), taken(going.name));
        let report_sent = report.is_some_and(|count| count > 0);
        let name_sent = name.is_some_and(|count| count > 0);
        let (report_id, name_id) = (entry["reported"]["id"].clone(), entry["named"]["id"].clone());
        let created_at = entry["reported"]["created_at"].as_u64().unwrap_or(0);
        let name_created = entry["named"]["created_at"].as_u64().unwrap_or(0);
        let changed = kept.change_reports(now, |reports| {
            let Some(kept) = reports.iter_mut().find(|kept| kept["report"] == key) else { return };
            if report_sent {
                // Taken, whatever replaced it meanwhile: what replaces it is
                // dated after it.
                kept["sent"] = json!(now);
                kept["sent_dated"] = json!(kept["sent_dated"].as_u64().unwrap_or(0).max(created_at));
                if went(kept)["created_at"].as_u64().is_none_or(|at| at <= created_at) {
                    kept["went"] = entry["reported"].clone();
                    kept["sent_id"] = report_id.clone();
                }
                // Withdrawn while it went: it went all the same.
                if kept["withdrawn"] == report_id {
                    kept["reported"] = entry["reported"].clone();
                    kept["withdrawn"] = Value::Null;
                }
            }
            if name_sent {
                if kept["name_went"]["created_at"].as_u64().is_none_or(|at| at <= name_created) {
                    kept["name_went"] = entry["named"].clone();
                    kept["name_sent_id"] = name_id.clone();
                }
                if kept["name_withdrawn"] == name_id {
                    kept["named"] = entry["named"].clone();
                    kept["name_withdrawn"] = Value::Null;
                }
            }
            if !report_waits(kept) && !name_waits(kept) {
                kept["due"] = Value::Null;
            }
        });
        if let Err(why) = changed {
            tracing::warn!(why = %why, "a report sent could not be kept as sent: it goes again");
        }
        sent += usize::from(report_sent);
        if (report.is_some() && !report_sent) || (name.is_some() && !name_sent) {
            left += 1;
        }
    }
    json!({ "sent": sent, "left": left, "given_up": gave_up })
}

/// What `events` come to at each relay of `urls`, sent in their order on a
/// connection of their own to each, at once. Blocking: up to about
/// [`CONNECT_WAIT`] and some seconds for each event.
pub fn to_relays(urls: &[String], events: &[Value]) -> Vec<Said> {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => return urls.iter().map(|_| Err(format!("no runtime: {e}"))).collect(),
    };
    runtime.block_on(sent_to(urls, events))
}

async fn sent_to(urls: &[String], events: &[Value]) -> Vec<Said> {
    let read: Result<Vec<Event>, String> = events
        .iter()
        .map(|event| Event::from_json(event.to_string()).map_err(|e| e.to_string()))
        .collect();
    let events = match read {
        Ok(events) => events,
        Err(why) => return urls.iter().map(|_| Err(format!("an event is not one: {why}"))).collect(),
    };
    // A client of its own: its connections carry these events alone.
    let client = Client::default();
    let mut sending: Vec<Result<tokio::task::JoinHandle<Said>, String>> = Vec::new();
    for url in urls {
        if let Err(e) = client.add_relay(url.as_str()).await {
            sending.push(Err(e.to_string()));
            continue;
        }
        let (client, url, events) = (client.clone(), url.clone(), events.clone());
        sending.push(Ok(tokio::spawn(async move {
            let relay = client.relay(url.as_str()).await.map_err(|e| e.to_string())?;
            relay.try_connect(CONNECT_WAIT).await.map_err(|e| e.to_string())?;
            let mut said = Vec::new();
            for event in &events {
                said.push(relay.send_event(event).await.map(|_| ()).map_err(|e| e.to_string()));
            }
            Ok(said)
        })));
    }
    let mut said = Vec::new();
    for task in sending {
        said.push(match task {
            Ok(task) => task.await.unwrap_or_else(|_| Err("failed".into())),
            Err(why) => Err(why),
        });
    }
    client.shutdown().await;
    said
}

/// Can `entry` report a problem: tokens, all of them had?
fn reportable(entry: &Value) -> bool {
    !tokens::waits(entry) && entry["tokens"].as_array().is_some_and(|tokens| !tokens.is_empty())
}

/// The problem a report says.
fn problem_of(event: &Value) -> String {
    let tags = event["tags"].as_array().cloned().unwrap_or_default();
    tags.iter()
        .find(|tag| tag[0] == "problem")
        .and_then(|tag| tag[1].as_str())
        .unwrap_or("?")
        .to_string()
}

/// What each token's key is worth, of the certificates `entry` keeps: by
/// the key's id, hex.
fn denominations(entry: &Value) -> HashMap<String, u64> {
    tokens::certificates_of(entry).iter().flat_map(certified_keys).collect()
}

/// The keys the certificate `event` names: each one's id, hex, and what a
/// token of it is worth.
fn certified_keys(event: &Value) -> Vec<(String, u64)> {
    let tags: Option<Vec<Vec<String>>> = serde_json::from_value(event["tags"].clone()).ok();
    let certificate = tags
        .zip(event["created_at"].as_u64())
        .and_then(|(tags, created_at)| Certificate::read(&tags, created_at));
    certificate
        .iter()
        .flat_map(|certificate| certificate.keys.iter().zip(DENOMINATIONS))
        .map(|(der, sat)| (proto::tokens::hex(&key_id(der)), sat))
        .collect()
}

/// What `entry`'s tokens are worth.
fn tokens_sat(entry: &Value) -> u64 {
    let worth = denominations(entry);
    let held = entry["tokens"].as_array().cloned().unwrap_or_default();
    held.iter().filter_map(|token| worth.get(token["key"].as_str()?)).sum()
}

/// What `entry`'s report is worth.
fn report_sat(entry: &Value) -> u64 {
    let worth = denominations(entry);
    let tags = entry["reported"]["tags"].as_array().cloned().unwrap_or_default();
    tags.iter()
        .filter(|tag| tag[0] == "token")
        .filter_map(|tag| worth.get(tag[1].as_str()?))
        .sum()
}

/// Of `held`, tokens worth `most` sat at the most, as close to it as they
/// come, the largest first, [`MAX_TOKENS`] at the most: the denominations
/// are powers of ten, each a tenth of the next, so the largest first comes
/// as close as any choice does. Each with what it is worth.
fn chosen_tokens(held: &[Value], worth: &HashMap<String, u64>, most: u64) -> Vec<(Token, u64)> {
    let mut known: Vec<(Token, u64)> = held
        .iter()
        .filter_map(|token| {
            let sat = *worth.get(token["key"].as_str()?)?;
            let token = Token {
                key: tokens::unhex(token["key"].as_str()?)?,
                nonce: tokens::unhex(token["nonce"].as_str()?)?,
                signature: proto::tokens::from_base64(token["signature"].as_str()?)?,
            };
            Some((token, sat))
        })
        .collect();
    known.sort_by_key(|(_, sat)| std::cmp::Reverse(*sat));
    let (mut left, mut chosen) = (most, Vec::new());
    for (token, sat) in known {
        if chosen.len() == MAX_TOKENS {
            break;
        }
        let twice = chosen.iter().any(|(had, _): &(Token, u64)| had.key == token.key && had.nonce == token.nonce);
        if sat <= left && !twice {
            left -= sat;
            chosen.push((token, sat));
        }
    }
    chosen
}

/// The largest power of ten not over `sat` (1 for none).
fn power_of_ten_under(sat: u64) -> u64 {
    let mut power = 1u64;
    while power.checked_mul(10).is_some_and(|next| next <= sat) {
        power *= 10;
    }
    power
}

/// A number between `least` and `most`, drawn at random.
fn drawn(least: u64, most: u64) -> u64 {
    let random = proto::tokens::random();
    let number = u64::from_le_bytes(random[..8].try_into().expect("eight bytes"));
    least + number % (most - least + 1)
}

/// An event of fips-exit's kind of the key whose secret is `secret`, dated
/// `created_at`, with `tags` and no content: signed, as a relay takes it.
fn signed(secret: &[u8; 32], created_at: u64, tags: &[Vec<String>]) -> Option<Value> {
    let keys = Keys::new(SecretKey::from_slice(secret).ok()?);
    let tags: Vec<Tag> = tags.iter().map(|tag| Tag::parse(tag.clone())).collect::<Result<_, _>>().ok()?;
    let event = EventBuilder::new(Kind::from(proto::KIND), "")
        .tags(tags)
        .custom_created_at(Timestamp::from(created_at))
        .sign_with_keys(&keys)
        .ok()?;
    serde_json::from_str(&event.as_json()).ok()
}

/// Is the report kept in `entry` still to go out?
fn report_waits(entry: &Value) -> bool {
    let id = &entry["reported"]["id"];
    id.is_string() && *id != entry["sent_id"] && *id != entry["given_up"]
}

/// Is the name kept in `entry` still to go out?
fn name_waits(entry: &Value) -> bool {
    entry["named"]["id"].is_string() && entry["named"]["id"] != entry["name_sent_id"]
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
