//! Tokens at purchase (fips-exit's docs/reputation.md, *At purchase* and
//! *What the client keeps*): what lets this phone report a problem with an
//! exit later, weighed by what it paid there, without saying who it is.
//!
//! Where the exit's terms name a key set, a purchase reads the exit's
//! certificate of it from the relays, makes a report key, splits the price
//! into denominations, and blinds a message for each with the key of its
//! denomination. What unblinds the signatures is kept before the order is
//! sent, in the exit's file of the shop (`reports`, see `shop::Kept`): for an
//! invoice or an address they come once it is paid, often days later. When
//! they come, each is unblinded and checked against the certificate's key. A
//! purchase whose tokens do not all check counts as one without tokens, as
//! does one at an exit that names none, or keys not those on the relays.
//!
//! As fips-exit-pay has it (`payd/client/src/tokens.rs` there), in the same
//! form, so that the two keep the same and agree on what a report weighs:
//! the events are checked with nostr-sdk here, and the relays are asked as
//! the exit search asks them (`exitfind.rs`): the mesh relays through their
//! loopback listeners, the public ones only while Android reports a
//! validated Internet.
//!
//! What is kept of each purchase:
//!
//! ```text
//! { "order": "o…", "token": <SHA-256 of the cashu token, hex: a purchase by token>, "package": "p…" once paid,
//!   "at": <unix>, "sat": <its price>,
//!   "key": <the report key's secret, hex>, "report": <the report key, hex>, "keys": <the key set's id>,
//!   "asked":  [ { "key": <key id>, "nonce", "blinded", "secret" } ],   until the signatures come
//!   "tokens": [ { "key": <key id>, "nonce", "signature" } ],           then: [] where it has none,
//!   "why": <why it has none>, "by_exit": <whether that is the exit's doing>,
//!   "certificate": <the certificate event, as signed>,
//!   "sent": null }
//! ```

use std::sync::Arc;
use std::time::Duration;

use fips_exit_proto as proto;
use nostr_sdk::prelude::*;
use proto::tokens::{self, Certificate};
use serde_json::{Value, json};

use crate::meshhttp::MeshLink;
use crate::meshtcp::MeshRelayProxy;

/// How many certificates of one period a relay is asked for: every
/// exit's, an exit's twice where it changed its keys.
const CERTIFICATES_ASKED: usize = 500;
/// Within a day of a period's boundary, the exit may give tokens of the
/// adjacent period's keys, as payd takes them.
const DAY: u64 = 86_400;
/// How long what is kept of a purchase is kept, sent or not: as long as a
/// report of it lives, as one can be replaced until then.
pub const KEPT_FOR: u64 = 90 * DAY;
/// What is kept for an exit: the newest purchases, as fips-exit-pay keeps.
pub const ENTRIES: usize = 100;

/// The key set the exit's terms say its tokens are signed with now: its
/// period and id. None where they name none: an exit before tokens, one
/// that sells nothing, or one whose keys are not made yet.
pub fn named(terms: &Value) -> Option<(u64, String)> {
    let tokens = terms.get("tokens")?;
    let period = tokens["period"].as_u64()?;
    let keys = tokens["keys"].as_str()?;
    is_hex(keys, 32).then(|| (period, keys.to_string()))
}

/// Whether tokens of `period` may be given at `now`: of the period it is,
/// or, within a day of its boundary, of the adjacent one. Keys of any other
/// period would set this purchase apart from the others there.
pub fn current(period: u64, now: u64) -> bool {
    let current = tokens::period_of(now);
    period == current
        || (period == current + 1 && now.saturating_add(DAY) >= tokens::begins(period))
        || (period.checked_add(1) == Some(current) && now < tokens::begins(current).saturating_add(DAY))
}

/// The exit's certificate, as the relays have it.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub certificate: Certificate,
    /// The event, as signed: a report carries it, for a relay to have the
    /// keys its tokens are checked with.
    pub event: Value,
}

/// What the relays have of the exit's certificates of a period.
#[derive(Debug, Clone, PartialEq)]
pub enum Certified {
    /// The certificate of the key set the terms name.
    Same(Found),
    /// Certificates of the period, of other keys than the terms name, or
    /// of keys where the terms name none.
    Other,
    /// None that names keys.
    Nothing,
}

/// The event `value` as signed, with its id and signature checked: its
/// author, its kind, its date and its tags. None where it is not one.
fn verified(value: &Value) -> Option<Verified> {
    let event = Event::from_json(value.to_string()).ok()?;
    event.verify().ok()?;
    Some(Verified {
        author: event.pubkey.to_bytes(),
        kind: event.kind.as_u16(),
        created_at: event.created_at.as_secs(),
        tags: event.tags.iter().map(|tag| tag.as_slice().to_vec()).collect(),
    })
}

/// What [`verified`] reads of an event whose signature checked.
struct Verified {
    author: [u8; 32],
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
}

/// What `events` (not yet checked) have of `exit`'s certificates of
/// `period`, against the key set its terms name, `keys`: those signed by the
/// exit and read as certificates of that period count.
pub fn among(events: &[Value], exit: &[u8; 32], period: u64, keys: Option<&str>) -> Certified {
    let mut other = false;
    for value in events {
        if value["content"] != "" {
            continue;
        }
        let Some(event) = verified(value) else { continue };
        if event.author != *exit || u64::from(event.kind) != u64::from(proto::KIND) {
            continue;
        }
        let Some(certificate) = Certificate::read(&event.tags, event.created_at) else { continue };
        if certificate.period != period {
            continue;
        }
        match keys {
            Some(keys) if certificate.key_set() == keys => {
                return Certified::Same(Found { certificate, event: value.clone() });
            }
            Some(_) => other = true,
            None => other |= !certificate.keys.is_empty(),
        }
    }
    if other { Certified::Other } else { Certified::Nothing }
}

/// Ask the relays for every certificate of `period`, as the exit search
/// asks for every advert: no relay learns which exit this phone is about to
/// buy from, as one asked for one author's would. The `mesh_relays` through
/// their own loopback listeners, for this question only, and the
/// `public_relays` only when `online`. Blocking, up to about `timeout`.
/// What they gave, not yet checked, and how many relays answered whole
/// (said they sent all they have) of how many were asked.
pub fn certificates(
    link: &Arc<MeshLink>,
    mesh_relays: &[String],
    public_relays: &[String],
    online: bool,
    period: u64,
    timeout: Duration,
) -> (Vec<Value>, usize, usize) {
    let proxies: Vec<MeshRelayProxy> = mesh_relays
        .iter()
        .filter_map(|url| match MeshRelayProxy::start(link.clone(), url) {
            Ok(proxy) => Some(proxy),
            Err(e) => {
                tracing::warn!(error = %e, "mesh relay not asked for certificates");
                None
            }
        })
        .collect();
    let mut urls: Vec<String> = proxies.iter().map(|proxy| proxy.local_url.clone()).collect();
    if online {
        urls.extend(public_relays.iter().cloned());
    }
    if urls.is_empty() {
        return (Vec::new(), 0, 0);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::warn!(error = %e, "no runtime to ask for certificates");
            return (Vec::new(), 0, urls.len());
        }
    };
    let (events, answered) = runtime.block_on(fetch(&urls, period, timeout));
    (events, answered, urls.len())
}

/// Ask each of `urls` for the certificates of `period`, all at once, until
/// `timeout`: the events they gave, and how many answered whole.
async fn fetch(urls: &[String], period: u64, timeout: Duration) -> (Vec<Value>, usize) {
    let client = Client::default();
    let mut added = Vec::new();
    for url in urls {
        match client.add_relay(url.as_str()).await {
            Ok(true) => added.push(url.clone()),
            Ok(false) => {}
            Err(e) => tracing::debug!(error = %e, "relay not asked for certificates"),
        }
    }
    client.connect().await;
    let dated = Timestamp::from(tokens::made(period));
    let filter = Filter::new()
        .kind(Kind::from(proto::KIND))
        .hashtag(tokens::T_TAG)
        .since(dated)
        .until(dated)
        .limit(CERTIFICATES_ASKED);
    let deadline = tokio::time::Instant::now() + timeout;
    let mut asked = tokio::task::JoinSet::new();
    for url in added {
        let (client, filter) = (client.clone(), filter.clone());
        asked.spawn(async move {
            let mut events = Vec::new();
            // Whether the relay answered the question whole: it said it sent
            // all it has (EOSE), or as many as are read. Not that it was
            // reached: one reached that stops short, refuses (CLOSED), or is
            // still sending at the deadline does not say the exit has no
            // certificate, and a purchase is not held against the exit for it.
            let mut whole = false;
            if let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now())
                && let Ok(relay) = client.relay(url.as_str()).await
            {
                // The stream ends alike at EOSE, at the deadline, and where
                // the relay goes away: its EOSE is heard on its own
                // notifications, which this client's question alone uses.
                let mut heard = relay.notifications();
                if let Ok(mut stream) = relay.stream_events(filter, left, ReqExitPolicy::ExitOnEOSE).await {
                    // Streamed, so the count is ours to bound.
                    while let Some(event) = stream.next().await {
                        // A refusal, or authentication that failed.
                        let Ok(event) = event else { break };
                        if let Ok(value) = serde_json::from_str::<Value>(&event.as_json()) {
                            events.push(value);
                        }
                        if events.len() >= CERTIFICATES_ASKED {
                            whole = true;
                            break;
                        }
                    }
                }
                loop {
                    match heard.try_recv() {
                        Ok(RelayNotification::Message { message: RelayMessage::EndOfStoredEvents(_) }) => whole = true,
                        Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                        Err(_) => break,
                    }
                }
            }
            (events, whole)
        });
    }
    let (mut events, mut answered) = (Vec::new(), 0);
    while let Some(joined) = asked.join_next().await {
        // A relay's task that failed takes nothing from the others'.
        let Ok((given, whole)) = joined else { continue };
        events.extend(given);
        answered += usize::from(whole);
    }
    client.shutdown().await;
    (events, answered)
}

/// What a purchase for `sat` at `exit`, whose certificate is `found`, asks
/// for, made at `now`: what is kept of it, before the order is sent, and
/// what the order carries as its `tokens`. None where the price is given
/// no tokens.
pub fn asking(sat: u64, exit: &[u8; 32], found: &Found, now: u64) -> Option<(Value, Value)> {
    let (secret, report) = report_key();
    let entry = json!({
        "at": now,
        "sat": sat,
        "key": tokens::hex(&secret),
        "report": tokens::hex(&report),
        "keys": found.certificate.key_set(),
        "asked": blinded(sat, exit, &report, found)?,
        "certificate": found.event,
        "sent": null,
    });
    let sent = asked_again(&entry)?;
    Some((entry, sent))
}

/// A new report key: its secret, and itself.
fn report_key() -> ([u8; 32], [u8; 32]) {
    // A secret secp256k1 takes: all but once in some 2^128 draws.
    loop {
        let secret = tokens::random();
        if let Ok(key) = SecretKey::from_slice(&secret) {
            return (secret, Keys::new(key).public_key().to_bytes());
        }
    }
}

/// A message blinded for each token of `sat` at `exit`, for the report key
/// `report`, with the key of its denomination in `found`: what is kept of
/// each. None where `sat` is given no tokens.
fn blinded(sat: u64, exit: &[u8; 32], report: &[u8; 32], found: &Found) -> Option<Vec<Value>> {
    let denominations = tokens::split(sat);
    if denominations.is_empty() {
        return None;
    }
    let mut asked = Vec::with_capacity(denominations.len());
    for denomination in denominations {
        let at = tokens::DENOMINATIONS.iter().position(|sat| *sat == denomination)?;
        let der = found.certificate.keys.get(at)?;
        let key = tokens::read_key(der)?;
        let nonce = tokens::random();
        let blinded = tokens::blind(&key, &tokens::message(exit, report, &nonce))?;
        asked.push(json!({
            "key": tokens::hex(&tokens::key_id(der)),
            "nonce": tokens::hex(&nonce),
            "blinded": tokens::base64(&blinded.blinded),
            "secret": tokens::base64(&blinded.secret),
        }));
    }
    Some(asked)
}

/// What an order carries as its `tokens` for the kept `entry`: the blinded
/// messages it kept, never new ones, as the exit answers an order sent
/// again with what it signed for those. None where it waits for none.
pub fn asked_again(entry: &Value) -> Option<Value> {
    let asked = entry["asked"].as_array().filter(|asked| !asked.is_empty())?;
    let blinded: Vec<Value> = asked.iter().map(|asked| asked["blinded"].clone()).collect();
    Some(json!({ "keys": entry["keys"], "blinded": blinded }))
}

/// A payment channel is given tokens for this many sat or more that it paid
/// since its last ones, or for what is left at its close (payd's
/// `CHANNEL_STEP`, fips-exit's docs/reputation.md, *Payment channels*).
pub const CHANNEL_STEP: u64 = 100;

/// Ask, in the kept `entry` of a payment channel (`{"channel": <id>}` where
/// it is new), for the tokens of what the channel paid from `from` sat to
/// `balance`, with the exit's certificate `found`, at `now`. Under the
/// channel's one report key, made with its first tokens. The entry waits
/// for them then; what the request carries as its `tokens`. None where
/// that is given no tokens.
#[cfg(feature = "channels")]
pub fn channel_asking(
    entry: &mut Value,
    exit: &[u8; 32],
    found: &Found,
    from: u64,
    balance: u64,
    now: u64,
) -> Option<Value> {
    let kept = (|| Some((unhex(entry["key"].as_str()?)?, unhex(entry["report"].as_str()?)?)))();
    let (secret, report): ([u8; 32], [u8; 32]) = kept.unwrap_or_else(report_key);
    let asked = blinded(balance.checked_sub(from)?, exit, &report, found)?;
    if !entry["at"].is_u64() {
        entry["at"] = json!(now);
        entry["sent"] = Value::Null;
    }
    entry["sat"] = json!(balance);
    entry["key"] = json!(tokens::hex(&secret));
    entry["report"] = json!(tokens::hex(&report));
    entry["keys"] = json!(found.certificate.key_set());
    entry["asked"] = Value::Array(asked);
    entry["from"] = json!(from);
    entry["balance"] = json!(balance);
    entry["certificate"] = found.event.clone();
    channel_asked_again(entry)
}

/// What a channel's request carries as its `tokens` for what the kept
/// `entry` waits for: the same messages, from the same balance, as the
/// exit answers those with what it signed for them. None where it waits
/// for none.
pub fn channel_asked_again(entry: &Value) -> Option<Value> {
    let mut sent = asked_again(entry)?;
    sent["from"] = json!(entry["from"].as_u64()?);
    Some(sent)
}

/// The certificates the kept `entry` was given tokens with: a channel's
/// may be of more than one key set, where it lasted past a period's end.
pub fn certificates_of(entry: &Value) -> Vec<Value> {
    let mut all = entry["certificates"].as_array().cloned().unwrap_or_default();
    if entry["certificate"].is_object() && !all.contains(&entry["certificate"]) {
        all.push(entry["certificate"].clone());
    }
    all
}

/// Whether the kept `entry` waits for its signatures.
pub fn waits(entry: &Value) -> bool {
    entry["asked"].as_array().is_some_and(|asked| !asked.is_empty())
}

/// The name a purchase with the cashu `token` is kept under: the token's
/// SHA-256, so that the token itself is not kept twice.
pub fn token_id(token: &str) -> String {
    use nostr_sdk::hashes::{Hash, sha256};
    tokens::hex(sha256::Hash::hash(token.trim().as_bytes()).as_byte_array())
}

/// What is kept of a purchase for `sat` without tokens, made at `now`;
/// `why` it has none, and whether that is the exit's doing (`by_exit`), as
/// opposed to what may be this phone's: its clock, or relays its network
/// does not reach.
pub fn without(sat: u64, now: u64, why: &str, by_exit: bool) -> Value {
    json!({ "at": now, "sat": sat, "tokens": [], "why": why, "by_exit": by_exit, "sent": null })
}

/// What came of the signatures an answer carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Given {
    /// Every token checks: so many, for so many sat.
    Tokens(usize, u64),
    /// Not every one does, or the exit gave none: none counts, and the
    /// purchase is one without tokens.
    Unchecked,
    /// None signed yet: asked again later.
    NotYet,
    /// Nothing waited for them.
    Settled,
}

/// What the signatures an answer carried, `signatures` (its `tokens`: one
/// for each message asked for, in their order, or null until all are
/// signed; not there where the exit kept none), give the kept `entry` of a
/// purchase at `exit`: each unblinded and checked against its key in the
/// kept certificate. The entry is changed where they came: its tokens
/// filled, or emptied with why; what unblinds them dropped either way.
pub fn given(entry: &mut Value, signatures: Option<&Value>, exit: &[u8; 32]) -> Given {
    if !waits(entry) {
        return Given::Settled;
    }
    let checked = match signatures {
        Some(Value::Null) => return Given::NotYet,
        None => Err("the exit gave no tokens"),
        Some(signatures) => checked(entry, signatures, exit).ok_or("the exit's tokens did not check"),
    };
    entry["asked"] = json!([]);
    let mut had = entry["tokens"].as_array().cloned().unwrap_or_default();
    match checked {
        Ok((tokens, sat)) => {
            let count = tokens.len();
            had.extend(tokens);
            entry["tokens"] = Value::Array(had);
            // A channel's batches may each be of another certificate.
            if entry["channel"].is_string() {
                entry["certificates"] = Value::Array(certificates_of(entry));
            }
            Given::Tokens(count, sat)
        }
        Err(why) => {
            entry["tokens"] = Value::Array(had);
            entry["why"] = json!(why);
            entry["by_exit"] = json!(true);
            Given::Unchecked
        }
    }
}

/// The tokens `signatures` give `entry`, and what they are for in all;
/// None unless each of them checks.
fn checked(entry: &Value, signatures: &Value, exit: &[u8; 32]) -> Option<(Vec<Value>, u64)> {
    let asked = entry["asked"].as_array()?;
    let signatures = signatures.as_array().filter(|signatures| signatures.len() == asked.len())?;
    let event = &entry["certificate"];
    let tags: Vec<Vec<String>> = serde_json::from_value(event["tags"].clone()).ok()?;
    let certificate = Certificate::read(&tags, event["created_at"].as_u64()?)?;
    let report: [u8; 32] = unhex(entry["report"].as_str()?)?;
    let (mut tokens, mut sat) = (Vec::with_capacity(asked.len()), 0u64);
    for (asked, signature) in asked.iter().zip(signatures) {
        let id: [u8; 32] = unhex(asked["key"].as_str()?)?;
        let at = certificate.keys.iter().position(|der| tokens::key_id(der) == id)?;
        let key = tokens::read_key(&certificate.keys[at])?;
        let nonce: [u8; 32] = unhex(asked["nonce"].as_str()?)?;
        let secret = tokens::from_base64(asked["secret"].as_str()?)?;
        let blind = tokens::from_base64(signature.as_str()?)?;
        let message = tokens::message(exit, &report, &nonce);
        let token = tokens::finalize(&key, &secret, &blind, &message)?;
        if !tokens::verify(&key, &token, &message) {
            return None;
        }
        sat += tokens::DENOMINATIONS[at];
        tokens.push(json!({ "key": asked["key"], "nonce": asked["nonce"], "signature": tokens::base64(&token) }));
    }
    Some((tokens, sat))
}

/// Lowercase hex of `n` bytes.
fn is_hex(text: &str, n: usize) -> bool {
    text.len() == 2 * n && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if !is_hex(text, N) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..N).map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()).collect();
    bytes?.try_into().ok()
}

/// Of the purchases kept for an exit that were paid in the 90 days before
/// `now`, how many were given tokens and how many not, by the exit's doing:
/// those that still wait for theirs count as neither, and so do those
/// without where that may be this phone's doing.
pub fn counted(entries: &[Value], now: u64) -> (usize, usize) {
    let since = now.saturating_sub(KEPT_FOR);
    let (mut given, mut none) = (0, 0);
    for entry in entries.iter().filter(|entry| entry["package"].is_string() && !waits(entry)) {
        if entry["at"].as_u64().is_none_or(|at| at < since) {
            continue;
        }
        match (entry["by_exit"] == true, entry["tokens"].as_array()) {
            (true, _) => none += 1,
            (false, Some(tokens)) if !tokens.is_empty() => given += 1,
            _ => {}
        }
    }
    (given, none)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proto::tokens::blind_rsa_signatures::DefaultRng;
    use proto::tokens::{KEY_BITS, KeyPair};
    use std::sync::OnceLock;

    /// Five token keys, made once for all the tests.
    pub(crate) fn pairs() -> &'static [KeyPair] {
        static PAIRS: OnceLock<Vec<KeyPair>> = OnceLock::new();
        PAIRS.get_or_init(|| (0..5).map(|_| KeyPair::generate(&mut DefaultRng, KEY_BITS).unwrap()).collect())
    }

    pub(crate) fn certificate(period: u64) -> Certificate {
        Certificate { period, keys: pairs().iter().map(|pair| tokens::key_der(&pair.pk)).collect() }
    }

    /// The keys whose secret is 32 bytes of `secret`.
    pub(crate) fn keys_of(secret: u8) -> Keys {
        Keys::new(SecretKey::from_slice(&[secret; 32]).unwrap())
    }

    /// The key whose secret is 32 bytes of `secret`.
    pub(crate) fn key_of(secret: u8) -> [u8; 32] {
        keys_of(secret).public_key().to_bytes()
    }

    /// An event of fips-exit's kind with `tags`, dated `created_at` and
    /// saying `content`, signed by the key whose secret is 32 bytes of
    /// `secret`, as a relay gives it.
    pub(crate) fn signed_saying(secret: u8, created_at: u64, tags: &[Vec<String>], content: &str) -> Value {
        let tags: Vec<Tag> = tags.iter().map(|tag| Tag::parse(tag.clone()).unwrap()).collect();
        let event = EventBuilder::new(Kind::from(proto::KIND), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .sign_with_keys(&keys_of(secret))
            .unwrap();
        serde_json::from_str(&event.as_json()).unwrap()
    }

    /// The certificate of `period`, signed by the key whose secret is 32
    /// bytes of `secret`.
    pub(crate) fn certificate_event(secret: u8, period: u64) -> Value {
        let certificate = certificate(period);
        signed_saying(secret, certificate.created_at(), &certificate.tags().unwrap(), "")
    }

    /// What the exit signs for what `entry` asked: each blinded message,
    /// with the key its id names.
    pub(crate) fn signatures_for(entry: &Value) -> Value {
        let ids: Vec<String> =
            pairs().iter().map(|pair| tokens::hex(&tokens::key_id(&tokens::key_der(&pair.pk)))).collect();
        let asked = entry["asked"].as_array().expect("it waits");
        asked
            .iter()
            .map(|asked| {
                let at = ids.iter().position(|id| asked["key"] == id.as_str()).expect("a key of the certificate");
                let blinded = tokens::from_base64(asked["blinded"].as_str().unwrap()).unwrap();
                json!(tokens::base64(&tokens::sign(&pairs()[at].sk, &blinded).unwrap()))
            })
            .collect()
    }

    #[test]
    fn the_key_set_the_terms_name_is_read_and_is_of_this_period_or_beside_it() {
        let keys = "ab".repeat(32);
        assert_eq!(named(&json!({ "tokens": { "period": 693, "keys": keys } })), Some((693, keys.clone())));
        for terms in [
            json!({}),
            json!({ "tokens": null }),
            json!({ "tokens": { "period": 693, "keys": "none" } }),
            json!({ "tokens": { "period": 693, "keys": "AB".repeat(32) } }),
            json!({ "tokens": { "period": 693, "keys": "ab".repeat(31) } }),
            json!({ "tokens": { "keys": keys } }),
            json!({ "tokens": { "period": "693", "keys": keys } }),
        ] {
            assert_eq!(named(&terms), None, "{terms}");
        }
        let begins = tokens::begins(700);
        let mid = begins + 10 * DAY;
        assert!(current(700, mid) && !current(699, mid) && !current(701, mid));
        // Within a day of the boundary, the period beside it too.
        let before = begins - 3600;
        assert!(current(700, before) && current(699, before) && !current(701, before) && !current(698, before));
        let after = begins + 3600;
        assert!(current(700, after) && current(699, after) && !current(698, after) && !current(701, after));
        assert!(!current(699, begins + DAY) && !current(700, begins - DAY - 1));
        // Whatever period an exit's terms name.
        assert!(!current(u64::MAX, mid) && !current(u64::MAX - 1, mid));
    }

    /// Ask a relay for this period's certificates, as a purchase does: what
    /// it gave, and whether it answered whole. By hand, against a relay that
    /// holds an exit's certificate:
    /// `CERTIFICATE_RELAY=wss://relay.example.org cargo test certificates_from_a_relay -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn certificates_from_a_relay() {
        let url = std::env::var("CERTIFICATE_RELAY").expect("CERTIFICATE_RELAY");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let (events, answered) = rt.block_on(fetch(&[url], tokens::period_of(now), Duration::from_secs(8)));
        println!("{} certificate(s), answered whole: {answered}", events.len());
        for event in &events {
            println!("{}", event["tags"][0]);
        }
        assert_eq!(answered, 1);
    }

    #[test]
    fn the_certificate_is_the_exits_of_the_period_and_of_the_keys_named() {
        let exit = key_of(7);
        let event = certificate_event(7, 700);
        let keys = certificate(700).key_set();
        match among(std::slice::from_ref(&event), &exit, 700, Some(&keys)) {
            Certified::Same(found) => assert_eq!((found.certificate, found.event), (certificate(700), event.clone())),
            other => panic!("{other:?}"),
        }
        // Another's, of another period, saying something, or not as signed:
        // not the exit's certificate of the period.
        let mut changed = event.clone();
        changed["created_at"] = json!(event["created_at"].as_u64().unwrap() + 1);
        let saying = signed_saying(7, certificate(700).created_at(), &certificate(700).tags().unwrap(), "hello");
        let mut kind = signed_saying(7, certificate(700).created_at(), &certificate(700).tags().unwrap(), "");
        kind["kind"] = json!(1);
        for (case, events) in [
            ("another's", vec![certificate_event(8, 700)]),
            ("another period's", vec![certificate_event(7, 701)]),
            ("one that says something", vec![saying]),
            ("one not as signed", vec![changed]),
            ("one of another kind", vec![kind]),
            ("none", vec![]),
        ] {
            assert_eq!(among(&events, &exit, 700, Some(&keys)), Certified::Nothing, "{case}");
        }
        // Other keys than the terms name, or keys where they name none.
        assert_eq!(among(std::slice::from_ref(&event), &exit, 700, Some(&"ab".repeat(32))), Certified::Other);
        assert_eq!(among(std::slice::from_ref(&event), &exit, 700, None), Certified::Other);
        // An exit that sells nothing certifies no keys: none named is the same.
        let empty = Certificate { period: 700, keys: Vec::new() };
        let empty = signed_saying(7, empty.created_at(), &empty.tags().unwrap(), "");
        assert_eq!(among(std::slice::from_ref(&empty), &exit, 700, None), Certified::Nothing);
        assert_eq!(
            among(&[empty, event.clone()], &exit, 700, Some(&keys)),
            Certified::Same(Found { certificate: certificate(700), event })
        );
    }

    pub(crate) fn found() -> Found {
        Found { certificate: certificate(700), event: certificate_event(7, 700) }
    }

    #[test]
    fn a_purchase_asks_for_its_price_in_tokens_and_has_them_once_they_are_signed() {
        let exit = key_of(7);
        let (mut entry, sent) = asking(1500, &exit, &found(), 1_800_000_000).unwrap();
        // 1000 and five of 100: the fewest tokens.
        assert_eq!(sent["keys"], certificate(700).key_set());
        assert_eq!(sent["blinded"].as_array().unwrap().len(), 6);
        assert_eq!(asked_again(&entry), Some(sent.clone()));
        assert_eq!(
            (entry["at"].as_u64(), entry["sat"].as_u64(), &entry["sent"]),
            (Some(1_800_000_000), Some(1500), &Value::Null)
        );
        // The report key is the secret's.
        let secret: [u8; 32] = unhex(entry["key"].as_str().unwrap()).unwrap();
        let report = Keys::new(SecretKey::from_slice(&secret).unwrap()).public_key().to_bytes();
        assert_eq!(entry["report"], tokens::hex(&report));
        // Each purchase its own report key and nonces.
        let (other, _) = asking(1500, &exit, &found(), 1_800_000_000).unwrap();
        assert_ne!(other["report"], entry["report"]);
        assert_ne!(other["asked"][0]["nonce"], entry["asked"][0]["nonce"]);
        // Not signed yet: nothing changes.
        let before = entry.clone();
        assert_eq!(given(&mut entry, Some(&Value::Null), &exit), Given::NotYet);
        assert_eq!(entry, before);
        let signatures = signatures_for(&entry);
        assert_eq!(given(&mut entry, Some(&signatures), &exit), Given::Tokens(6, 1500));
        assert!(!waits(&entry) && asked_again(&entry).is_none());
        let tokens = entry["tokens"].as_array().unwrap();
        assert_eq!(tokens.len(), 6);
        // Each token checks against its key, for this exit and report key.
        for token in tokens {
            let id: [u8; 32] = unhex(token["key"].as_str().unwrap()).unwrap();
            let der = certificate(700).keys.into_iter().find(|der| tokens::key_id(der) == id).unwrap();
            let nonce: [u8; 32] = unhex(token["nonce"].as_str().unwrap()).unwrap();
            let signature = tokens::from_base64(token["signature"].as_str().unwrap()).unwrap();
            let key = tokens::read_key(&der).unwrap();
            assert!(tokens::verify(&key, &signature, &tokens::message(&exit, &report, &nonce)));
        }
        // Given once: the same answer again changes nothing.
        let had = entry.clone();
        assert_eq!(given(&mut entry, Some(&signatures), &exit), Given::Settled);
        assert_eq!(entry, had);
        // Less than a sat: nothing to ask for.
        assert!(asking(0, &exit, &found(), 1_800_000_000).is_none());
    }

    #[test]
    fn tokens_that_do_not_check_or_are_not_given_count_as_none() {
        let exit = key_of(7);
        let (entry, _) = asking(110, &exit, &found(), 1_800_000_000).unwrap();
        let signatures = signatures_for(&entry);
        // One signature changed, one missing, of another exit: none counts.
        let mut changed = signatures.clone();
        changed[0] = json!(tokens::base64(&[7u8; tokens::SIZE]));
        let mut short = signatures.clone();
        short.as_array_mut().unwrap().pop();
        for (case, signatures, of) in [
            ("one that does not check", Some(&changed), exit),
            ("one fewer", Some(&short), exit),
            ("not given", None, exit),
            ("of another exit", Some(&signatures), key_of(8)),
        ] {
            let mut entry = entry.clone();
            assert_eq!(given(&mut entry, signatures, &of), Given::Unchecked, "{case}");
            assert!(!waits(&entry), "{case}");
            assert_eq!(entry["tokens"], json!([]), "{case}");
            assert_eq!(entry["by_exit"], true, "{case}");
            assert!(entry["why"].as_str().is_some_and(|why| !why.is_empty()), "{case}");
        }
    }

    #[test]
    fn a_purchase_by_token_is_kept_under_the_tokens_hash() {
        let id = token_id("  cashuBtoken\n");
        assert_eq!(id, token_id("cashuBtoken"));
        assert!(is_hex(&id, 32));
        assert_ne!(id, token_id("cashuBother"));
    }

    #[test]
    fn purchases_are_counted_given_or_not_by_the_exit_within_90_days() {
        let now = 1_800_000_000;
        let paid = |entry: Value| {
            let mut entry = entry;
            entry["package"] = json!("p1");
            entry
        };
        let (mut with, _) = asking(100, &key_of(7), &found(), now - DAY).unwrap();
        let signatures = signatures_for(&with);
        given(&mut with, Some(&signatures), &key_of(7));
        let (waiting, _) = asking(100, &key_of(7), &found(), now - DAY).unwrap();
        let entries = [
            paid(with.clone()),
            paid(without(100, now - DAY, "the exit gives no tokens", true)),
            paid(without(100, now - DAY, "no relay answered", false)),
            paid(waiting),
            // Not paid, or long ago: not counted.
            without(100, now - DAY, "the exit gives no tokens", true),
            paid(without(100, now - KEPT_FOR - 1, "the exit gives no tokens", true)),
        ];
        assert_eq!(counted(&entries, now), (1, 1));
    }
}
