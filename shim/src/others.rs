//! What others can see of the exits a search listed (fips-exit's
//! `docs/reputation.md`, *Reading reports* and *Reading the age*): buyers'
//! reports and the names put to them, what an exit's certificates say of
//! its token keys, and how long its key has provably been there. Asked as
//! `fips-exit-pay find` asks it (its `seen.rs`), with nostr-sdk.
//!
//! Asked once the list is shown, by a call of its own (`othersOf`), of the
//! relays that answered the search, on connections of its own to each: the
//! listed exits' certificates and the proofs of their stamps, by author;
//! the reports of the paid ones of the last 30 days, by `p`; and the names
//! put to the reports that count, by `d`. Every event is checked (its id
//! and signature, by nostr-sdk), then read as fips-exit-proto reads it:
//! nothing a relay says counts otherwise.
//!
//! The blocks the proofs name are had from the two block explorers
//! fips-exit-pay asks, and checked as it checks them
//! (`fips_exit_pay::explorer`), only while Android reports a validated
//! Internet; each, once a day old, is kept in the directory the app names.
//! An explorer learns which blocks are asked for, and this phone's address.
//!
//! Whom the user follows (NIP-02), only where the user set their npub in
//! Settings and a report shown is named: asked of the public relays alone,
//! never of a relay on the mesh, which would learn which fips node that
//! npub is.
//!
//! A relay is asked a page at a time, older and older, until a page brings
//! nothing older than the last. nostr-sdk drops an event that does not hold
//! (expired, not as signed, too large) without a word, so a page smaller
//! than asked for is no end; fips-exit-pay, which reads every event itself,
//! stops at one.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use fips_exit_pay::explorer;
use fips_exit_pay::kept::Kept;
use fips_exit_proto as proto;
use nostr_sdk::nostr::secp256k1::{Message, XOnlyPublicKey, schnorr};
use nostr_sdk::prelude::*;
use proto::report::{self, Name, Read, Report, Summary};
use proto::stamp::{self, Age, Proof};
use proto::tokens::{self, Certificate, Keys};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

const KIND: u16 = proto::KIND;

/// Events asked for at a time, and the most taken of each question from
/// one relay.
const PAGE: usize = 100;
const MOST: usize = 2000;
/// Report keys whose names are asked at a time, and the most asked of one
/// relay.
const NAMES_ASKED: usize = 100;
const MOST_NAMES: usize = 1000;
/// The user's follow lists asked of each public relay, the newest first:
/// a few, not the newest alone, so that one that does not hold (a relay's
/// forgery) does not hide the user's own.
const FOLLOW_LISTS: usize = 3;
/// How long the public relays are given for the user's follow list, asked
/// once the rest is had.
const FOLLOWS_WAIT: Duration = Duration::from_secs(5);
/// The most npubs named on an exit's line of names.
const NAMES_SHOWN: usize = 3;

/// A relay to ask.
#[derive(Debug, Clone)]
pub struct Asking {
    /// The URL it is dialled at: a mesh relay's loopback listener.
    pub dial: String,
    /// The URL the search named it by, as an exit's `carried_by` does.
    pub named: String,
    /// A public relay, not one on the mesh: the one kind asked whom the
    /// user follows.
    pub public: bool,
    /// It answered the search: asked what others can see of the exits.
    pub answered: bool,
}

/// An exit the search listed.
#[derive(Debug, Clone)]
pub struct Listed {
    pub key: [u8; 32],
    /// What its advert says: reports, names and token keys are asked of a
    /// paid exit alone.
    pub paid: bool,
    /// The relays (as the search named them) that gave its advert.
    pub carried_by: Vec<String>,
}

/// The block explorers, asked for the header of the block at a height:
/// [`explorer::header`], or a stand-in.
pub type HeaderOf = Arc<dyn Fn(u32) -> explorer::Header + Send + Sync>;

/// An event that holds, reduced to what is read of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Got {
    pub id: [u8; 32],
    pub author: [u8; 32],
    pub kind: u16,
    pub created_at: u64,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}

impl Got {
    fn of(event: &Event) -> Got {
        Got {
            id: event.id.to_bytes(),
            author: event.pubkey.to_bytes(),
            kind: event.kind.as_u16(),
            created_at: event.created_at.as_secs(),
            tags: event.tags.iter().map(|tag| tag.as_slice().to_vec()).collect(),
            content: event.content.clone(),
        }
    }
}

/// What the relays gave, each event once.
#[derive(Debug, Default, PartialEq)]
pub struct Gathered {
    pub events: Vec<Got>,
    /// Of each relay (as the search named it), the exits whose certificates
    /// it gave all of: what an exit whose advert it carries has there is
    /// all it has there.
    pub certificates_from: Vec<(String, HashSet<[u8; 32]>)>,
    /// The paid exits whose reports a relay gave all of.
    pub reports_for: HashSet<[u8; 32]>,
    /// The reports of each paid exit, counted against its certificates from
    /// every relay.
    pub summaries: HashMap<[u8; 32], Summary>,
    /// The relays that gave nothing, or stopped short, and why; and those
    /// that gave as many as were asked for, and may have more.
    pub failed: Vec<(String, String)>,
}

/// Ask `relay` `filter`, a question of its own, until `deadline`: what it
/// gave, its first `most`, and why it stopped short of saying it sent all
/// it has (EOSE), if it did. Its answer is read from the relay's own
/// notifications, heard from before the question goes: the stream
/// nostr-sdk offers ends alike at EOSE, at the deadline, and where the
/// relay goes away.
async fn question(relay: &Relay, filter: Filter, most: usize, deadline: Instant) -> (Vec<Event>, Option<String>) {
    let mut events = Vec::new();
    let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) else {
        return (events, Some("no time left".into()));
    };
    let id = SubscriptionId::generate();
    let mut heard = relay.notifications();
    // Closed by nostr-sdk at EOSE, or at the deadline.
    let close = SubscribeAutoCloseOptions::default().exit_policy(ReqExitPolicy::ExitOnEOSE).timeout(Some(left));
    if let Err(e) = relay.subscribe_with_id(id.clone(), filter, SubscribeOptions::default().close_on(Some(close))).await {
        return (events, Some(e.to_string()));
    }
    loop {
        let notification = match tokio::time::timeout_at(deadline, heard.recv()).await {
            Err(_) => return (events, Some("no answer in time".into())),
            Ok(Err(RecvError::Lagged(_))) => return (events, Some("more at once than was read".into())),
            Ok(Err(RecvError::Closed)) => return (events, Some("gone".into())),
            Ok(Ok(notification)) => notification,
        };
        match notification {
            RelayNotification::Message { message } => match message {
                RelayMessage::Event { subscription_id, event } if *subscription_id == id => {
                    // Read, so the count is ours to bound.
                    if events.len() < most {
                        events.push(event.into_owned());
                    }
                }
                RelayMessage::EndOfStoredEvents(subscription_id) if *subscription_id == id => return (events, None),
                RelayMessage::Closed { subscription_id, message } if *subscription_id == id => {
                    return (events, Some(format!("refused: {message}")));
                }
                _ => {}
            },
            RelayNotification::RelayStatus {
                status: RelayStatus::Disconnected | RelayStatus::Terminated | RelayStatus::Banned,
            } => return (events, Some("not reached, or gone".into())),
            RelayNotification::Shutdown => return (events, Some("gone".into())),
            _ => {}
        }
    }
}

/// Ask `filter` a page at a time, older and older (`until` the oldest of
/// the last page), until a page brings nothing older, `most` are had, or
/// the relay stops short: what it gave, why it stopped short, and whether
/// it may have more (it gave `most`, or a full page of one second).
async fn pages(relay: &Relay, filter: &Filter, most: usize, deadline: Instant) -> (Vec<Event>, Option<String>, bool) {
    let mut given = Vec::new();
    let mut until: Option<Timestamp> = None;
    loop {
        let mut asked = filter.clone().limit(PAGE);
        if let Some(until) = until {
            asked = asked.until(until);
        }
        let (events, stopped) = question(relay, asked, PAGE, deadline).await;
        let (n, oldest) = (events.len(), events.iter().map(|event| event.created_at).min());
        let older = oldest.is_some_and(|oldest| until.is_none_or(|until| oldest < until));
        given.extend(events);
        if stopped.is_some() {
            return (given, stopped, false);
        }
        if !older {
            return (given, None, n >= PAGE);
        }
        if given.len() >= most {
            return (given, None, true);
        }
        until = oldest;
    }
}

/// Where a question names the keys it asks of: its authors, or its `p`
/// tags.
#[derive(Debug, Clone, Copy)]
enum By {
    Author,
    P,
}

impl By {
    fn put(self, filter: &Filter, keys: &[PublicKey]) -> Filter {
        let keys = keys.iter().copied();
        match self {
            By::Author => filter.clone().authors(keys),
            By::P => filter.clone().pubkeys(keys),
        }
    }

    /// The keys an event is of, as this asks for them.
    fn keys_of(self, event: &Event) -> Vec<PublicKey> {
        match self {
            By::Author => vec![event.pubkey],
            By::P => event
                .tags
                .iter()
                .map(Tag::as_slice)
                .filter(|tag| tag.first().is_some_and(|name| name == "p"))
                .filter_map(|tag| PublicKey::from_hex(tag.get(1)?).ok())
                .collect(),
        }
    }
}

/// What one relay gave of a question asked of many keys.
#[derive(Debug, Default)]
struct Answer {
    events: Vec<Event>,
    /// The keys whose answer was all the relay has.
    whole: HashSet<PublicKey>,
    full: bool,
    stopped: Option<String>,
}

/// Ask `filter` of `keys`, put where `by` says: of all at once and, where
/// that answer may not be all (one key's flood, say), of each on its own,
/// those with the fewest events in it first, so that one key's flood
/// leaves the others' answers whole.
async fn of_each(relay: &Relay, filter: &Filter, by: By, keys: &[PublicKey], deadline: Instant) -> Answer {
    // Never a question without keys, which a relay may read as any.
    if keys.is_empty() {
        return Answer::default();
    }
    let (events, stopped, full) = pages(relay, &by.put(filter, keys), MOST, deadline).await;
    let mut answer = Answer { events, stopped, ..Answer::default() };
    if answer.stopped.is_some() {
        return answer;
    }
    if !full {
        answer.whole = keys.iter().copied().collect();
        return answer;
    }
    let mut counted: HashMap<PublicKey, usize> = HashMap::new();
    for key in answer.events.iter().flat_map(|event| by.keys_of(event)) {
        *counted.entry(key).or_default() += 1;
    }
    let mut order: Vec<PublicKey> = keys.to_vec();
    order.sort_by_key(|key| counted.get(key).copied().unwrap_or(0));
    let mut more = Vec::new();
    for key in order {
        let (events, stopped, full) = pages(relay, &by.put(filter, &[key]), MOST, deadline).await;
        more.extend(events);
        if stopped.is_some() {
            answer.stopped = stopped;
            break;
        }
        if full {
            answer.full = true;
        } else {
            answer.whole.insert(key);
        }
    }
    answer.events.extend(more);
    answer
}

/// What one relay gave of all it was asked first.
#[derive(Debug, Default)]
struct Gave {
    events: Vec<Event>,
    /// The keys whose answer was all the relay has: of the certificates'
    /// question, and of the reports'.
    certificates: HashSet<PublicKey>,
    reports: HashSet<PublicKey>,
    full: bool,
    stopped: Option<String>,
}

/// Ask one relay for what others can see of `exits`: their certificates
/// and proofs, and the reports of the `paid` among them dated `since` or
/// later, the three questions at once.
async fn ask(relay: Relay, exits: Vec<PublicKey>, paid: Vec<PublicKey>, since: Timestamp, deadline: Instant) -> Gave {
    let certificates = Filter::new().kind(Kind::from(KIND)).hashtag(tokens::T_TAG);
    let proofs = Filter::new()
        .kind(Kind::from(stamp::KIND))
        .custom_tag(SingleLetterTag::lowercase(Alphabet::K), KIND.to_string());
    let reports = Filter::new().kind(Kind::from(KIND)).hashtag(report::REPORT_T).since(since);
    let (certificates, proofs, reports) = tokio::join!(
        of_each(&relay, &certificates, By::Author, &exits, deadline),
        of_each(&relay, &proofs, By::Author, &exits, deadline),
        of_each(&relay, &reports, By::P, &paid, deadline),
    );
    let stopped = [&certificates, &proofs, &reports].iter().find_map(|answer| answer.stopped.clone());
    let full = certificates.full || proofs.full || reports.full;
    let mut events = certificates.events;
    events.extend(proofs.events);
    events.extend(reports.events);
    Gave { events, certificates: certificates.whole, reports: reports.whole, full, stopped }
}

/// What a relay gave of the names asked, whether it may have more, and why
/// it stopped short.
type Named = (Vec<Event>, bool, Option<String>);

/// Ask one relay for the names put to the reports of the report keys
/// `keys`, so many at a time.
async fn names(relay: Relay, keys: Arc<Vec<[u8; 32]>>, deadline: Instant) -> Named {
    let (mut given, mut full) = (Vec::new(), false);
    for asked in keys.chunks(NAMES_ASKED) {
        let filter = Filter::new().kind(Kind::from(KIND)).identifiers(asked.iter().map(Name::d_tag));
        let (events, stopped, more) = pages(&relay, &filter, MOST, deadline).await;
        given.extend(events);
        full |= more;
        if stopped.is_some() {
            return (given, full, stopped);
        }
    }
    (given, full, None)
}

/// Each of `futures` run at once, on this runtime: their answers, in their
/// order.
async fn all<T: Send + 'static>(futures: Vec<impl Future<Output = T> + Send + 'static>) -> Vec<T> {
    let mut set = tokio::task::JoinSet::new();
    let n = futures.len();
    for (i, future) in futures.into_iter().enumerate() {
        set.spawn(async move { (i, future.await) });
    }
    let mut answers: Vec<Option<T>> = (0..n).map(|_| None).collect();
    while let Some(joined) = set.join_next().await {
        if let Ok((i, answer)) = joined {
            answers[i] = Some(answer);
        }
    }
    answers.into_iter().map(|answer| answer.expect("a task of ours does not panic")).collect()
}

/// The reports of `exit` among `events` at `now`, counted against its
/// certificates among them.
fn summary_of(events: &[Got], exit: &[u8; 32], now: u64) -> Summary {
    let certificates: Vec<Certificate> =
        certificates_of(events, exit).into_iter().map(|(_, certificate)| certificate).collect();
    let reads: Vec<Read> = events
        .iter()
        .filter(|got| got.kind == KIND && got.content.is_empty())
        .filter_map(|got| {
            let report = Report::read(&got.tags, got.created_at, now)?;
            Some(Read { author: got.author, created_at: got.created_at, id: got.id, report })
        })
        .collect();
    Summary::of(exit, &reads, &certificates, now)
}

/// The exit's certificates among `events`, each with its id: signed by it,
/// read as certificates.
pub fn certificates_of(events: &[Got], exit: &[u8; 32]) -> Vec<([u8; 32], Certificate)> {
    events
        .iter()
        .filter(|got| got.author == *exit && got.kind == KIND && got.content.is_empty())
        .filter_map(|got| Some((got.id, Certificate::read(&got.tags, got.created_at)?)))
        .collect()
}

/// The proofs among `events` by the exit of `certificates` (its own) of a
/// certificate among them, of a period up to the current one at `now`.
pub fn proofs_of(events: &[Got], exit: &[u8; 32], certificates: &[([u8; 32], Certificate)], now: u64) -> Vec<Proof> {
    let current = tokens::period_of(now);
    let ids: HashSet<[u8; 32]> =
        certificates.iter().filter(|(_, certificate)| certificate.period <= current).map(|(id, _)| *id).collect();
    events
        .iter()
        .filter(|got| got.author == *exit && got.kind == stamp::KIND)
        .filter_map(|got| Proof::read(&got.tags, &got.content))
        .filter(|proof| ids.contains(&proof.certificate))
        .collect()
}

/// The heights of the blocks that the proofs of `exits` among `events`
/// name, at `now`: the headers their age needs, each once. Taken from each
/// exit in turn, the lowest of each first, so that one exit's many proofs
/// (anyone's to make by their own key, naming any block) cannot keep the
/// blocks of another's from being asked.
pub fn heights(events: &[Got], exits: &[[u8; 32]], now: u64) -> Vec<u32> {
    let each: Vec<Vec<u32>> = exits
        .iter()
        .map(|exit| {
            let proofs = proofs_of(events, exit, &certificates_of(events, exit), now);
            let mut heights: Vec<u32> = proofs.iter().map(|proof| proof.attested.height).collect();
            heights.sort_unstable();
            heights
        })
        .collect();
    let mut once = HashSet::new();
    let mut heights = Vec::new();
    for at in 0..each.iter().map(Vec::len).max().unwrap_or(0) {
        for height in each.iter().filter_map(|heights| heights.get(at)) {
            if once.insert(*height) {
                heights.push(*height);
            }
        }
    }
    heights
}

/// The report key whose report of `exit` the name `got` names, if it holds:
/// read as a name, its proof the report key's signature of the name's
/// author and the exit.
fn named_report(got: &Got, exit: &[u8; 32]) -> Option<[u8; 32]> {
    if got.kind != KIND || !got.content.is_empty() {
        return None;
    }
    let name = Name::read(&got.tags).filter(|name| name.exit == *exit)?;
    let digest = Message::from_digest(Name::digest(&got.author, exit));
    let key = XOnlyPublicKey::from_slice(&name.report).ok()?;
    let signature = schnorr::Signature::from_slice(&name.proof).ok()?;
    SECP256K1.verify_schnorr(&signature, &digest, &key).ok()?;
    Some(name.report)
}

/// What others can see of one exit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    /// Its reports, where it is paid and a relay answered for them.
    pub reports: Option<Summary>,
    /// The reports of it that someone put a name to: the report key, and
    /// who named it (each signed by the report key too), the earliest name
    /// first.
    pub named: Vec<([u8; 32], Vec<[u8; 32]>)>,
    /// What its certificates of the current period say of its token keys,
    /// where it is paid and a relay that carries its advert answered for
    /// them.
    pub keys: Option<Keys>,
    pub age: Option<Age>,
    /// Why its age is not shown, where a block it needs could not be had.
    pub age_not_shown: Option<String>,
}

/// What `gathered` shows of the exit `exit` at `now`: its age, with the
/// headers `header` gives (checked), unless a block it needs is among
/// `unknown`, which could not be had; and where it is `paid`, its reports
/// and the names put to them, and what its certificates say of its keys
/// where `certificates_heard` (a relay that carries its advert answered).
pub fn seen(
    exit: &[u8; 32],
    paid: bool,
    certificates_heard: bool,
    gathered: &Gathered,
    header: &dyn Fn(u32) -> Option<[u8; 80]>,
    unknown: &HashMap<u32, String>,
    now: u64,
) -> Seen {
    let events = &gathered.events;
    let certificates = certificates_of(events, exit);
    let proofs = proofs_of(events, exit, &certificates, now);
    let mut seen = Seen::default();
    match proofs.iter().find_map(|proof| unknown.get(&proof.attested.height)) {
        Some(why) => seen.age_not_shown = Some(why.clone()),
        None => seen.age = stamp::age(&certificates, &proofs, header, now),
    }
    if !paid {
        return seen;
    }
    let only: Vec<Certificate> = certificates.into_iter().map(|(_, certificate)| certificate).collect();
    if certificates_heard {
        seen.keys = Some(Keys::of(&only, tokens::period_of(now)));
    }
    if gathered.reports_for.contains(exit) {
        let summary = gathered.summaries.get(exit).cloned().unwrap_or_else(|| summary_of(events, exit, now));
        let mut names: Vec<(&Got, [u8; 32])> =
            events.iter().filter_map(|got| Some((got, named_report(got, exit)?))).collect();
        names.sort_by_key(|(got, _)| (got.created_at, got.id));
        for report_key in &summary.authors {
            let mut by: Vec<[u8; 32]> = Vec::new();
            for (got, _) in names.iter().filter(|(_, key)| key == report_key) {
                if !by.contains(&got.author) {
                    by.push(got.author);
                }
            }
            if !by.is_empty() {
                seen.named.push((*report_key, by));
            }
        }
        seen.reports = Some(summary);
    }
    seen
}

/// Whom the user follows, as far as it is known.
#[derive(Debug, Clone, PartialEq)]
pub enum Follows {
    /// No npub set, or no report shown is named.
    NotAsked,
    /// Asked, and no public relay gave the list.
    NotHad,
    Known(HashSet<[u8; 32]>),
}

/// What others can see of the exits listed, each in the list's order, and
/// whom the user follows.
#[derive(Debug)]
pub struct Others {
    pub seen: Vec<Seen>,
    pub follows: Follows,
    /// The relays that gave nothing, or stopped short, and why.
    pub failed: Vec<(String, String)>,
}

/// The keys `user` follows (NIP-02: the `p` tags of its newest kind 3
/// event), as the `public` relays have them. None where no relay gave the
/// list.
async fn follows(public: Vec<Relay>, user: PublicKey, deadline: Instant) -> Option<HashSet<[u8; 32]>> {
    if public.is_empty() {
        return None;
    }
    let filter = Filter::new().kind(Kind::ContactList).author(user).limit(FOLLOW_LISTS);
    let asked =
        public.into_iter().map(|relay| {
            let filter = filter.clone();
            async move { question(&relay, filter, FOLLOW_LISTS, deadline).await.0 }
        });
    let given: Vec<Event> = all(asked.collect()).await.into_iter().flatten().collect();
    let newest = given
        .iter()
        .filter(|event| event.pubkey == user && event.kind == Kind::ContactList)
        .max_by_key(|event| (event.created_at, std::cmp::Reverse(event.id)))?;
    Some(
        newest
            .tags
            .iter()
            .map(Tag::as_slice)
            .filter(|tag| tag.first().is_some_and(|name| name == "p"))
            .filter_map(|tag| PublicKey::from_hex(tag.get(1)?).ok())
            .map(PublicKey::to_bytes)
            .collect(),
    )
}

/// Ask the relays of `asking` that answered the search, at `now` and for
/// about `timeout`, what others can see of the exits `listed`, and of the
/// paid among them their reports too; then, on the same connections, for
/// the names put to the reports that count, while the explorers (`header`,
/// none without the internet) are asked for the blocks the proofs name
/// that `kept` lacks. A report that does not count is anyone's to make,
/// for nothing: it is asked no name, so that many of them cannot keep the
/// names of those that count from being asked. Where a report shown is
/// named and `user` (the npub set in Settings) is given, its follow list
/// is asked of the public relays of `asking`, for [`FOLLOWS_WAIT`] more.
pub async fn others(
    asking: &[Asking],
    listed: &[Listed],
    header: Option<HeaderOf>,
    kept: &Kept,
    user: Option<[u8; 32]>,
    now: u64,
    timeout: Duration,
) -> Others {
    let deadline = Instant::now() + timeout;
    let client = Client::default();
    let mut answered: Vec<(&Asking, Relay)> = Vec::new();
    for asked in asking.iter().filter(|asked| asked.answered) {
        if client.add_relay(asked.dial.as_str()).await.is_ok()
            && let Ok(relay) = client.relay(asked.dial.as_str()).await
        {
            answered.push((asked, relay));
        }
    }
    client.connect().await;
    let (mut gathered, (blocks, unknown)) = gather(&answered, listed, header, kept, now, deadline).await;
    let header = |height: u32| blocks.get(&height).copied();
    let seen: Vec<Seen> = listed
        .iter()
        .map(|exit| {
            let heard = exit.carried_by.iter().any(|url| {
                gathered.certificates_from.iter().any(|(from, whole)| from == url && whole.contains(&exit.key))
            });
            self::seen(&exit.key, exit.paid, heard, &gathered, &header, &unknown, now)
        })
        .collect();
    let named = seen.iter().any(|seen| !seen.named.is_empty());
    let follows = match user.filter(|_| named).and_then(|user| PublicKey::from_slice(&user).ok()) {
        Some(user) => {
            let mut public = Vec::new();
            for asked in asking.iter().filter(|asked| asked.public) {
                if client.add_relay(asked.dial.as_str()).await.is_ok()
                    && let Ok(relay) = client.relay(asked.dial.as_str()).await
                {
                    public.push(relay);
                }
            }
            client.connect().await;
            match follows(public, user, Instant::now() + FOLLOWS_WAIT).await {
                Some(follows) => Follows::Known(follows),
                None => Follows::NotHad,
            }
        }
        None => Follows::NotAsked,
    };
    client.shutdown().await;
    Others { seen, follows, failed: std::mem::take(&mut gathered.failed) }
}

/// The headers had, kept and from the explorers, and why each block not had
/// could not be.
type Blocks = (HashMap<u32, [u8; 80]>, HashMap<u32, String>);

/// The two rounds of [`others`] on the relays `answered`, and the blocks.
async fn gather(
    answered: &[(&Asking, Relay)],
    listed: &[Listed],
    header: Option<HeaderOf>,
    kept: &Kept,
    now: u64,
    deadline: Instant,
) -> (Gathered, Blocks) {
    let mut gathered = Gathered::default();
    let exits: Vec<[u8; 32]> = listed.iter().map(|exit| exit.key).collect();
    let paid: Vec<[u8; 32]> = listed.iter().filter(|exit| exit.paid).map(|exit| exit.key).collect();
    if exits.is_empty() || answered.is_empty() {
        return (gathered, (kept.headers(), HashMap::new()));
    }
    let keys = |keys: &[[u8; 32]]| -> Vec<PublicKey> {
        keys.iter().filter_map(|key| PublicKey::from_slice(key).ok()).collect()
    };
    let since = Timestamp::from(now.saturating_sub(report::SHOWN));
    let first = all(answered
        .iter()
        .map(|(_, relay)| ask(relay.clone(), keys(&exits), keys(&paid), since, deadline))
        .collect())
    .await;
    let mut ids: HashSet<[u8; 32]> = HashSet::new();
    let mut take = |gathered: &mut Gathered, events: &[Event]| {
        for event in events {
            if ids.insert(event.id.to_bytes()) {
                gathered.events.push(Got::of(event));
            }
        }
    };
    let bytes = |keys: &HashSet<PublicKey>| -> HashSet<[u8; 32]> { keys.iter().map(|key| key.to_bytes()).collect() };
    let more = format!("it gave as many as were asked for ({MOST}), and may have more");
    let mut open: Vec<(&Asking, Relay, bool)> = Vec::new();
    for ((asked, relay), gave) in answered.iter().zip(first) {
        take(&mut gathered, &gave.events);
        gathered.certificates_from.push((asked.named.clone(), bytes(&gave.certificates)));
        gathered.reports_for.extend(bytes(&gave.reports));
        match gave.stopped {
            Some(why) => gathered.failed.push((asked.named.clone(), why)),
            None => {
                if gave.full {
                    gathered.failed.push((asked.named.clone(), more.clone()));
                }
                open.push((asked, relay.clone(), gave.full));
            }
        }
    }
    for exit in &paid {
        gathered.summaries.insert(*exit, summary_of(&gathered.events, exit, now));
    }
    let mut report_keys: Vec<[u8; 32]> = Vec::new();
    for key in paid.iter().filter_map(|exit| gathered.summaries.get(exit)).flat_map(|summary| &summary.authors) {
        if !report_keys.contains(key) {
            report_keys.push(*key);
        }
    }
    let cut = report_keys.len() > MOST_NAMES;
    report_keys.truncate(MOST_NAMES);
    let report_keys = Arc::new(report_keys);
    // The blocks, while the names are asked.
    let mut headers = kept.headers();
    let wanted: Vec<u32> =
        heights(&gathered.events, &exits, now).into_iter().filter(|height| !headers.contains_key(height)).collect();
    let blocks = async {
        match header {
            _ if wanted.is_empty() => (Vec::new(), HashMap::new()),
            Some(header) => tokio::task::spawn_blocking(move || explorer::headers(&wanted, &*header))
                .await
                .unwrap_or_else(|_| (Vec::new(), HashMap::new())),
            None => {
                let why = "the block explorers are asked only with the internet".to_string();
                (Vec::new(), wanted.iter().map(|height| (*height, why.clone())).collect())
            }
        }
    };
    let asked_names = all(open
        .iter()
        .map(|(_, relay, _)| {
            let (relay, report_keys) = (relay.clone(), report_keys.clone());
            async move {
                if report_keys.is_empty() { (Vec::new(), false, None) } else { names(relay, report_keys, deadline).await }
            }
        })
        .collect());
    let (named, (had, unknown)) = tokio::join!(asked_names, blocks);
    for ((asked, _, noted), (events, full, stopped)) in open.iter().zip(named) {
        take(&mut gathered, &events);
        match stopped {
            Some(why) => gathered.failed.push((asked.named.clone(), why)),
            None if (full || cut) && !noted => gathered.failed.push((asked.named.clone(), more.clone())),
            None => {}
        }
    }
    // Kept once a day old: a newer block may yet be replaced by another.
    if let Err(e) = kept.keep_headers(&explorer::lasting(&had, now)) {
        tracing::warn!(error = %e, "the blocks checked are not kept");
    }
    headers.extend(had);
    (gathered, (headers, unknown))
}

/// The names put to an exit's reports, one for each report named: one the
/// user `follows` first, else the earliest; each npub once, those the user
/// follows first. Whether the user follows each, where that is known.
fn names_shown(seen: &Seen, follows: &Follows) -> Vec<([u8; 32], Option<bool>)> {
    let followed = |key: &[u8; 32]| match follows {
        Follows::Known(follows) => Some(follows.contains(key)),
        _ => None,
    };
    let mut shown: Vec<([u8; 32], Option<bool>)> = Vec::new();
    for (_, names) in &seen.named {
        let Some(key) = names.iter().find(|key| followed(key) == Some(true)).or(names.first()) else { continue };
        if !shown.iter().any(|(known, _)| known == key) {
            shown.push((*key, followed(key)));
        }
    }
    shown.sort_by_key(|(_, followed)| *followed != Some(true));
    shown
}

fn npub_of(key: &[u8; 32]) -> String {
    PublicKey::from_slice(key).ok().and_then(|key| key.to_bech32().ok()).unwrap_or_default()
}

/// What the app shows of `others`, the exits `listed`: each exit's npub,
/// its reports (counted, the sat they are backed by, each problem's count
/// in fips-exit-proto's order; the reports named, and the first few npubs
/// that named them, whether the user follows each where that is known),
/// what its token keys are, its age, and why its age is not shown; and
/// whether whom the user follows was asked (`known`, `not_had`, or null).
pub fn json_of(listed: &[Listed], others: &Others) -> Value {
    let exits: Vec<Value> = listed
        .iter()
        .zip(&others.seen)
        .map(|(exit, seen)| {
            let names = names_shown(seen, &others.follows);
            json!({
                "npub": npub_of(&exit.key),
                "reports": seen.reports.as_ref().map(|summary| json!({
                    "count": summary.count,
                    "sat": summary.sat,
                    "by_problem": summary.by_problem.iter()
                        .map(|(problem, n)| json!({ "problem": problem.word(), "count": n }))
                        .collect::<Vec<_>>(),
                    "named_reports": seen.named.len(),
                    "named": names.iter().take(NAMES_SHOWN)
                        .map(|(key, follow)| json!({ "npub": npub_of(key), "follow": follow }))
                        .collect::<Vec<_>>(),
                    "named_more": names.len().saturating_sub(NAMES_SHOWN),
                })),
                "token_keys": seen.keys.map(Keys::word),
                "age": seen.age.as_ref().map(|age| json!({
                    "since": age.since, "first_period": age.first,
                    "certified": age.certified, "periods": age.periods,
                })),
                "age_not_shown": seen.age_not_shown,
            })
        })
        .collect();
    let follows = match others.follows {
        Follows::NotAsked => Value::Null,
        Follows::NotHad => json!("not_had"),
        Follows::Known(_) => json!("known"),
    };
    json!({ "exits": exits, "follows": follows })
}

#[cfg(test)]
#[path = "others_tests.rs"]
mod tests;
