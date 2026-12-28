//! Buying from a paid exit (fips-exit, `docs/paid-exit.md`): the exit's
//! payment service, asked over the mesh as this node.
//!
//! The service answers on the exit's fips address at a port of its own, to
//! its own name only (`<npub>.fips:<port>`), and the request comes from this
//! node's address, which is how the exit knows who buys: fips has
//! authenticated it. So the shim's in-process HTTP client (`meshhttp.rs`) is
//! the way; the app's own sockets cannot reach `fd00::/8`.
//!
//! An exit is not trusted with more than what is paid to it. Before
//! anything is shown to be paid, as fips-exit's own command line checks
//! (`fips-exit-pay`, `payd/client` there):
//!
//! - the terms are of the version this app knows, and say they are the
//!   exit that was asked for;
//! - the terms asked for at the purchase name the price, size and days
//!   the screen showed for the package, or no token is sent and no order
//!   made (a token of this app's wallet sent again is the same purchase,
//!   and is not held to them);
//! - an order is for that price, waits to be paid, and is paid the way
//!   that was asked;
//! - an invoice asks for exactly that many sat (read out of the invoice),
//!   and an address is written as one.
//!
//! What the exit says is handed to the app as data, and its text tidied to
//! one line with nothing hidden in it; nothing it says names a file here.
//!
//! What is kept (`<dir>/<npub>.json`, the app's own files): the orders made
//! there and the keys of the packages bought or used there. An order paid
//! by invoice or on the chain is found again by its name only, and a
//! package is managed by its key only: the exit tells neither to a node
//! that has lost it.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fips_exit_proto as proto;
use serde_json::{Value, json};

use crate::tokens;

/// The terms' format this app knows.
const TERMS: u64 = 1;
/// The longest token an exit reads.
pub const MAX_TOKEN: usize = 24 * 1024;
/// Orders and keys remembered for an exit: the newest.
const ORDERS: usize = 20;
const KEYS: usize = 32;
/// Purchases remembered for an exit, the sat each paid into which package:
/// the newest. As fips-exit-pay keeps them.
const BOUGHT: usize = 100;
/// How often the same is sent again where it is not known what became of
/// it: the same token is the same purchase, and the same order asked for
/// again within a minute is the same order.
pub(crate) const TRIES: usize = 4;
/// A package's members a request names, at the most.
const MEMBERS: usize = 32;
/// How long to wait before the same is sent again.
pub const PACE: Duration = Duration::from_secs(2);
/// How often a paid order whose tokens are not signed yet is asked about
/// again, by the app that waited for its payment: as fips-exit-pay does.
const TOKEN_LOOKS: usize = 3;
/// How many purchases still waiting for their tokens are asked about each
/// time the terms are read ([`Shop::tokens_waited`]).
const TOKENS_WAITED: usize = 3;
/// What is kept is changed by one call at a time, in this process: the
/// screen's calls run on threads of their own. Asking an exit for a new key
/// is under it too, since a key asked for replaces the one before.
static KEPT: Mutex<()> = Mutex::new(());
/// Each write of what is kept goes to a file of its own first.
static WRITES: AtomicU64 = AtomicU64::new(0);
/// Where the comparison of the exit's count with this phone's began, for
/// each exit: see [`meter`].
static METERS: Mutex<Vec<(String, Meter)>> = Mutex::new(Vec::new());

/// The start of a comparison: the package, what the exit said was left of
/// it, what this phone had counted then, and when.
#[derive(Debug, Clone, PartialEq)]
pub struct Meter {
    pub package: String,
    pub left: u64,
    pub counted: u64,
    /// Which of this phone's counts it is (`exit::Counts::generation`), so
    /// that a count begun again (the exit selected anew, the node
    /// restarted) begins the comparison anew.
    pub counting: u64,
    pub at: u64,
}

/// The exit's count beside this phone's, for the package `package` of which
/// the exit says `left` is left, where this phone has counted `counted`
/// bytes to and from this exit in its count `counting`. The first time, or
/// once the package was topped up (more left than before; and any purchase
/// here begins it again too, [`forget_meter`]), or the count begun again,
/// it begins here: from then on what the exit says was used
/// is the difference in what is left, and what this phone counted the
/// difference in its count. `meters` holds where each began.
pub fn meter(
    meters: &mut Vec<(String, Meter)>,
    npub: &str,
    package: &str,
    left: u64,
    counted: u64,
    counting: u64,
    now: u64,
) -> Value {
    let fresh = Meter {
        package: package.to_string(),
        left,
        counted,
        counting,
        at: now,
    };
    let at = meters.iter().position(|(n, _)| n == npub);
    let began = match at.map(|at| &meters[at].1) {
        Some(m)
            if m.package == package
                && m.counting == counting
                && left <= m.left
                && counted >= m.counted =>
        {
            m.clone()
        }
        _ => {
            match at {
                Some(at) => meters[at].1 = fresh.clone(),
                None => meters.push((npub.to_string(), fresh.clone())),
            }
            fresh
        }
    };
    json!({
        "since": began.at,
        "exit_used": began.left - left,
        "phone_counted": counted - began.counted,
    })
}

/// Begin the comparison at exit `npub` again: something was bought there,
/// and what is left of the package grew by it, whether or not more is left
/// now than before.
pub fn forget_meter(npub: &str) {
    let mut meters = METERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    meters.retain(|(n, _)| n != npub);
}

/// The states an order is in, as the service writes them.
const STATES: [&str; 4] = ["waiting", "checking", "paid", "expired"];

/// What the exit answered, or why there is no answer.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Failed {
    /// Nothing of the request can have reached the exit.
    NotSent(String),
    /// It may have: what became of it is not known.
    NotKnown(String),
    /// Refused, and not in the service's words (a line of text, or no
    /// JSON): sent again, refused again.
    Refused(String),
}

impl Failed {
    fn said(&self) -> &str {
        match self {
            Failed::NotSent(why) | Failed::NotKnown(why) | Failed::Refused(why) => why,
        }
    }
}

/// The way to the exit's payment service: `method`, `path`, a JSON body.
pub type Ask<'a> = dyn Fn(&str, &str, Option<&Value>) -> Result<Answer, Failed> + 'a;

/// Why an action stops short: its words for a person, and whether the same
/// again later may end otherwise (an order that is not decided, a token
/// whose end is not known).
#[derive(Debug, PartialEq)]
pub struct Stop {
    pub said: String,
    pub waiting: bool,
}

pub(crate) fn failed(said: impl Into<String>) -> Stop {
    Stop {
        said: said.into(),
        waiting: false,
    }
}

pub(crate) fn waiting(said: impl Into<String>) -> Stop {
    Stop {
        said: said.into(),
        waiting: true,
    }
}

/// The exit not reached, or not heard: the same again later may end
/// otherwise. Refused: it will not.
impl From<Failed> for Stop {
    fn from(f: Failed) -> Stop {
        match f {
            Failed::Refused(_) => failed(f.said()),
            Failed::NotSent(_) | Failed::NotKnown(_) => waiting(f.said()),
        }
    }
}

/// The exit's text, for a screen: one line, nothing hidden, bounded.
pub(crate) fn text(of: &Value, field: &str, limit: usize) -> String {
    proto::tidy(of[field].as_str().unwrap_or_default(), limit)
}

pub fn is_order_id(id: &str) -> bool {
    id.len() == 17
        && id.starts_with('o')
        && id[1..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_package_id(id: &str) -> bool {
    id.len() == 17
        && id.starts_with('p')
        && id[1..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The amount a BOLT 11 invoice asks for, in sat: read from its human part,
/// which its signature covers (that signature is not checked here; the
/// wallet that pays checks it, and shows the amount again). `None` for one
/// that asks for no amount, or one that is no invoice. As fips-exit-pay's
/// `show::invoice_sat`.
pub fn invoice_sat(invoice: &str) -> Option<u64> {
    let invoice = invoice.to_ascii_lowercase();
    if !invoice.bytes().all(|b| b.is_ascii_alphanumeric()) || invoice.len() > 4096 {
        return None;
    }
    let (head, _) = invoice.rsplit_once('1')?;
    let rest = head.strip_prefix("ln")?;
    let amount = rest.trim_start_matches(|c: char| c.is_ascii_lowercase());
    if amount.len() == rest.len() || amount.is_empty() {
        return None;
    }
    let (digits, unit) = match amount.as_bytes()[amount.len() - 1] {
        b'0'..=b'9' => (amount, None),
        unit => (&amount[..amount.len() - 1], Some(unit)),
    };
    if digits.is_empty()
        || digits.len() > 18
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let n: u128 = digits.parse().ok()?;
    let msat = match unit {
        None => n.checked_mul(100_000_000_000)?,
        Some(b'm') => n * 100_000_000,
        Some(b'u') => n * 100_000,
        Some(b'n') => n * 100,
        Some(b'p') if n.is_multiple_of(10) => n / 10,
        _ => return None,
    };
    (msat % 1000 == 0)
        .then(|| u64::try_from(msat / 1000).ok())
        .flatten()
}

/// A bitcoin address as an order may carry one: what an address is made
/// of, and as long as one is. Whom it pays is the exit's word.
pub fn is_address(address: &str) -> bool {
    (14..=90).contains(&address.len()) && address.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// What a wallet opens: an invoice as a `lightning:` link, an address as a
/// `bitcoin:` one with its amount (BIP 21).
fn link(method: &str, request: &str, sat: u64) -> String {
    match method {
        "onchain" => format!(
            "bitcoin:{request}?amount={}.{:08}",
            sat / 100_000_000,
            sat % 100_000_000
        ),
        _ => format!("lightning:{request}"),
    }
}

/// `text` as a QR code: its width, and its modules row by row, `1` dark.
/// The error correction is the lowest: an invoice is long.
pub fn qr(text: &str) -> Option<Value> {
    use qrcode::{Color, EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).ok()?;
    let modules: String = code
        .to_colors()
        .iter()
        .map(|color| if *color == Color::Dark { '1' } else { '0' })
        .collect();
    Some(json!({ "width": code.width(), "modules": modules }))
}

/// What the service said when it refused: its words, and its word for a
/// program.
pub(crate) fn refusal(answer: &Answer) -> String {
    let (said, code) = (
        text(&answer.body, "error", 400),
        text(&answer.body, "code", 40),
    );
    match (said.is_empty(), code.is_empty()) {
        (true, true) => format!("the exit refused, with {}", answer.status),
        (true, false) => format!("the exit refused: {code}"),
        (false, true) => said,
        (false, false) => format!("{said} ({code})"),
    }
}

pub(crate) fn code_of(answer: &Answer) -> &str {
    answer.body["code"].as_str().unwrap_or_default()
}

// ---- what is kept --------------------------------------------------------------

/// Where things are kept, for an exit.
pub struct Kept {
    file: PathBuf,
}

impl Kept {
    /// The file of the exit `npub` in `dir`: the npub is checked as one by
    /// then (the engine resolves it), so it names nothing else.
    pub fn at(dir: &Path, npub: &str) -> Kept {
        Kept {
            file: dir.join(format!("{npub}.json")),
        }
    }

    /// What is kept: an object, empty where there is none or it cannot be
    /// read as one.
    pub fn read(&self) -> Value {
        std::fs::read(&self.file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    }

    /// Keep what `change` makes of it, whole or not at all: written to a
    /// new file of this app's alone, and renamed.
    fn change(&self, change: impl FnOnce(&mut Value)) -> Result<(), String> {
        let _one = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.change_held(change)
    }

    /// [`Kept::change`], by a caller that holds [`KEPT`].
    fn change_held(&self, change: impl FnOnce(&mut Value)) -> Result<(), String> {
        let mut kept = self.read();
        change(&mut kept);
        let dir = self.file.parent().ok_or("nowhere to keep it")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let new = self
            .file
            .with_extension(format!("json.{}.{n}", std::process::id()));
        let written = (|| {
            let mut out = std::fs::File::create(&new)?;
            out.write_all(
                serde_json::to_string_pretty(&kept)
                    .unwrap_or_default()
                    .as_bytes(),
            )?;
            out.sync_all()?;
            std::fs::rename(&new, &self.file)
        })();
        written.map_err(|e| {
            let _ = std::fs::remove_file(&new);
            e.to_string()
        })
    }

    /// The key kept for `package`.
    pub fn key_of(&self, package: &str) -> Option<String> {
        let kept = self.read();
        let keys = kept["keys"].as_array()?;
        let key = keys.iter().rev().find(|k| k["package"] == package)?["key"].as_str()?;
        is_key(key).then(|| key.to_string())
    }

    /// The package used here when none is named, and its key.
    pub fn key(&self) -> Option<(String, String)> {
        let package = self.read()["package"]
            .as_str()
            .filter(|id| is_package_id(id))?
            .to_string();
        let key = self.key_of(&package)?;
        Some((package, key))
    }

    /// Keep `key` as `package`'s, the package used here from now on.
    pub fn keep_key(&self, package: &str, key: &str) -> Result<(), String> {
        let _one = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.keep_key_held(package, key)
    }

    /// [`Kept::keep_key`], by a caller that holds [`KEPT`].
    fn keep_key_held(&self, package: &str, key: &str) -> Result<(), String> {
        self.change_held(|kept| {
            let mut keys: Vec<Value> = kept["keys"].as_array().cloned().unwrap_or_default();
            keys.retain(|k| k["package"] != package);
            keys.push(json!({ "package": package, "key": key }));
            let from = keys.len().saturating_sub(KEYS);
            kept["keys"] = Value::Array(keys.split_off(from));
            kept["package"] = json!(package);
        })
    }

    /// Keep that `order` was made: how it is paid, what it bought, its
    /// price in sat, when.
    pub fn keep_order(
        &self,
        order: &str,
        method: &str,
        offer: &str,
        sat: u64,
        now: u64,
    ) -> Result<(), String> {
        self.change(|kept| {
            let mut orders: Vec<Value> = kept["orders"].as_array().cloned().unwrap_or_default();
            orders.retain(|o| o["order"] != order);
            orders.push(json!({ "order": order, "method": method, "package": offer, "sat": sat, "at": now }));
            let from = orders.len().saturating_sub(ORDERS);
            kept["orders"] = Value::Array(orders.split_off(from));
        })
    }

    /// Keep that `sat` were paid into `package` by `by`, an order or a
    /// channel: each purchase once, the same told again taking the place of
    /// what was kept of it (a channel's as its balance grows); nothing of a
    /// name not as the exit's are, or of nothing paid. What the list of
    /// exits weighs each package by (`exitfind.rs`): the history holds no
    /// amounts. As fips-exit-pay's `Kept::keep_bought`.
    pub fn keep_bought(&self, package: &str, by: &str, sat: u64) -> Result<(), String> {
        if !is_package_id(package) || by.is_empty() || by.len() > 128 || sat == 0 {
            return Ok(());
        }
        let entry = json!({ "package": package, "by": by, "sat": sat });
        let kept = self.read();
        if kept["bought"]
            .as_array()
            .is_some_and(|bought| bought.contains(&entry))
        {
            return Ok(());
        }
        self.change(|kept| {
            let mut bought: Vec<Value> = kept["bought"].as_array().cloned().unwrap_or_default();
            bought.retain(|b| b["by"] != by);
            bought.push(entry);
            let from = bought.len().saturating_sub(BOUGHT);
            kept["bought"] = Value::Array(bought.split_off(from));
        })
    }

    /// The sat paid into each package, as kept.
    pub fn bought(&self) -> HashMap<String, u64> {
        let mut paid: HashMap<String, u64> = HashMap::new();
        for b in self.read()["bought"].as_array().into_iter().flatten() {
            if let (Some(package), Some(sat)) = (
                b["package"].as_str().filter(|id| is_package_id(id)),
                b["sat"].as_u64(),
            ) {
                let sum = paid.entry(package.to_string()).or_default();
                *sum = sum.saturating_add(sat);
            }
        }
        paid
    }

    /// What is kept to report with ([`crate::tokens`]): an entry for each
    /// purchase that asked for tokens, or was made without them.
    pub fn reports(&self) -> Vec<Value> {
        self.read()["reports"].as_array().cloned().unwrap_or_default()
    }

    /// Change what is kept to report with as `change` does, whole or not at
    /// all, at `now`; then drop what is older than [`tokens::KEPT_FOR`], and
    /// the oldest past [`tokens::ENTRIES`]. As fips-exit-pay's
    /// `Kept::change_reports`: a report still to go out is kept until it has
    /// gone, or until it expires.
    pub fn change_reports<T>(&self, now: u64, change: impl FnOnce(&mut Vec<Value>) -> T) -> Result<T, String> {
        let mut given = None;
        self.change(|kept| {
            let mut reports: Vec<Value> = kept["reports"].as_array().cloned().unwrap_or_default();
            given = Some(change(&mut reports));
            let since = now.saturating_sub(tokens::KEPT_FOR);
            let going = |kept: &Value| {
                kept["due"].is_u64()
                    && kept["reported"]["created_at"]
                        .as_u64()
                        .is_some_and(|at| at.saturating_add(tokens::KEPT_FOR) > now)
            };
            reports.retain(|kept| kept["at"].as_u64().is_some_and(|at| at >= since) || going(kept));
            // The oldest first, of those with nothing to go.
            while reports.len() > tokens::ENTRIES {
                let oldest = reports.iter().position(|kept| !going(kept)).unwrap_or(0);
                reports.remove(oldest);
            }
            kept["reports"] = Value::Array(reports);
        })?;
        given.ok_or_else(|| "nothing was changed".into())
    }

    /// The order `id` as it was kept when it was made.
    pub fn order(&self, id: &str) -> Option<Value> {
        self.read()["orders"]
            .as_array()?
            .iter()
            .rev()
            .find(|o| o["order"] == id)
            .cloned()
    }
}

// ---- the actions -----------------------------------------------------------------

/// One exit's shop: the way to it, the npub it is, and what is kept of it.
pub struct Shop<'a> {
    pub ask: &'a Ask<'a>,
    pub npub: &'a str,
    pub kept: Kept,
    pub now: u64,
    /// How long to wait before the same is sent again: [`PACE`].
    pub pace: Duration,
    /// The exit's key, read from its npub: without it no tokens are asked
    /// for ([`crate::tokens`]).
    pub exit: Option<[u8; 32]>,
    /// The certificates of token keys of a period, as the relays give them:
    /// not yet checked, and how many relays answered, of how many were asked
    /// ([`crate::tokens::certificates`]).
    pub certificates: &'a dyn Fn(u64) -> (Vec<Value>, usize, usize),
}

/// What a purchase asks of tokens (fips-exit's docs/reputation.md, *At
/// purchase*), as fips-exit-pay plans it.
enum Plan {
    /// Kept under this report key, and asked for.
    Asking(String),
    /// A token sent again: what it asked for the first time, kept under
    /// this report key.
    Again(String),
    /// Bought without tokens: why, and whether that is the exit's doing.
    Without(String, bool),
    /// Nothing asked, and nothing kept.
    Unasked,
}

/// What the kept `entry` of a purchase has to report with, for a screen:
/// `asked` (waiting for the payment), `waiting` (paid, not signed yet),
/// `given` with how many tokens for how many sat, or `none` with why and
/// whether that is the exit's doing.
pub(crate) fn tokens_shown(entry: &Value) -> Value {
    if tokens::waits(entry) {
        return match entry["package"].is_string() {
            true => json!({ "state": "waiting" }),
            false => json!({ "state": "asked" }),
        };
    }
    match entry["tokens"].as_array().map_or(0, Vec::len) {
        0 => json!({ "state": "none", "why": text(entry, "why", 120), "by_exit": entry["by_exit"] == true }),
        count => json!({ "state": "given", "count": count, "sat": entry["sat"].as_u64().unwrap_or(0) }),
    }
}

/// The packages a paid exit's terms offer, each with its term: those whose
/// term is in days (`packages`), then those whose term is in seconds
/// (`packages_seconds`, a phone's of hours, which an exit from before does
/// not say). One whose term is not there as it should be is none. In that
/// order, which the screen, the price and the purchase all go by: the
/// first of an id is the one.
fn offers(terms: &Value) -> Vec<(&Value, proto::Term)> {
    let list = |key: &str| terms[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let number = |o: &Value, key: &str| o[key].as_u64().and_then(|n| u32::try_from(n).ok());
    let days = list("packages")
        .iter()
        .filter_map(|o| Some((o, proto::Term::Days(number(o, "days")?))));
    let seconds = list("packages_seconds")
        .iter()
        .filter_map(|o| Some((o, proto::Term::Seconds(number(o, "seconds")?))));
    days.chain(seconds).collect()
}

/// A paid exit's terms as the app shows them; and the price of `package`
/// in them, in sat.
fn price_in(terms: &Value, package: &str) -> Option<u64> {
    offer_in(terms, package).map(|(sat, ..)| sat)
}

/// The price in sat, the bytes and the term of `package` in `terms`, as
/// [`Shop::terms`] shows them: the first offer of that id, with a price.
fn offer_in(terms: &Value, package: &str) -> Option<(u64, u64, proto::Term)> {
    let offers = offers(terms);
    let (o, term) = offers.iter().find(|(o, _)| o["id"].as_str() == Some(package))?;
    let sat = o["sat"].as_u64().filter(|sat| *sat > 0)?;
    Some((sat, o["bytes"].as_u64()?, *term))
}

/// A package's term as the app reads it: `days`, or `seconds` for one
/// whose term is in seconds.
fn term_json(term: proto::Term) -> (&'static str, u32) {
    match term {
        proto::Term::Days(days) => ("days", days),
        proto::Term::Seconds(seconds) => ("seconds", seconds),
    }
}

/// What a purchase is held to ([`Shop::buy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The package as the screen showed it: price in sat, bytes, term.
    Offer { sat: u64, bytes: u64, term: proto::Term },
    /// A token of this app's wallet sent again: the same purchase as when
    /// it was first sent, which the exit may have taken already. The exit
    /// knows the token; what the terms say now does not change it.
    Again,
}

/// An order that waits to be paid, read before it is shown as something to
/// pay: its name, that it is for `price` and paid by `method`, and that
/// what it asks to be paid is that. Its name.
fn to_pay(order: &Value, price: u64, method: &str) -> Result<String, Stop> {
    let nothing = |why: &str| failed(format!("{why}: nothing is shown to be paid"));
    let id = order["order"]
        .as_str()
        .filter(|id| is_order_id(id))
        .ok_or_else(|| nothing("the exit gave an order with no name"))?;
    let sat = order["sat"]
        .as_u64()
        .filter(|sat| *sat > 0)
        .ok_or_else(|| nothing("the exit's order names no price"))?;
    if price != sat {
        return Err(nothing(&format!(
            "the exit's order is for {sat} sat, and what was ordered costs {price} sat"
        )));
    }
    if order["state"] != "waiting" {
        return Err(nothing("the exit's order does not wait to be paid"));
    }
    if order["method"].as_str() != Some(method) {
        return Err(nothing(
            "the exit gave an order paid another way than was asked",
        ));
    }
    let request = order["request"].as_str().unwrap_or_default();
    match method {
        "bolt11" => match invoice_sat(request) {
            Some(asks) if asks == sat => {}
            Some(asks) => {
                return Err(nothing(&format!(
                    "the invoice asks for {asks} sat, not the order's {sat}"
                )));
            }
            None => return Err(nothing("the exit gave what is no invoice for an amount")),
        },
        "onchain" if is_address(request) => {}
        "onchain" => return Err(nothing("the exit gave what is no address")),
        _ => return Err(nothing("an order paid in a way this app does not show")),
    }
    if order["expires"].as_u64().is_none() {
        return Err(nothing("the exit's order has no end"));
    }
    Ok(id.to_string())
}

impl Shop<'_> {
    /// The exit's terms, as the exit itself says them to this node: of the
    /// version this app knows, and of the exit that was asked for.
    pub(crate) fn terms_of(&self) -> Result<Value, Stop> {
        let answer = (self.ask)("GET", "/v1/terms", None)?;
        if answer.status != 200 {
            return Err(failed(refusal(&answer)));
        }
        let terms = answer.body;
        if terms["version"].as_u64() != Some(TERMS) {
            return Err(failed(
                "the exit's terms are of a kind this app does not know: nothing is bought",
            ));
        }
        if terms["exit"]["npub"].as_str() != Some(self.npub) {
            return Err(failed(
                "who answers there says it is another exit than the one asked for",
            ));
        }
        Ok(terms)
    }

    /// The terms, for a screen: what it sells, for how much, how it is paid,
    /// and what this node has there. And the package whose key is kept.
    /// `counted`: this phone's count of what it sent to this exit and had
    /// from it, and which count it is, where this exit is the one selected:
    /// put beside the exit's ([`meter`]). Read once the exit has answered,
    /// so that the two are as near in time as they can be.
    pub fn terms(&self, counted: &dyn Fn() -> Option<(u64, u64)>) -> Result<Value, Stop> {
        let terms = self.terms_of()?;
        let counted = counted();
        self.tokens_waited();
        let exit = &terms["exit"];
        let offered = offers(&terms);
        let packages: Vec<Value> = offered
            .iter()
            .take(proto::MAX_PACKAGES * 2)
            .enumerate()
            .filter_map(|(at, (o, term))| {
                let (id, bytes, sat) = (o["id"].as_str()?, o["bytes"].as_u64()?, o["sat"].as_u64()?);
                // Shown as it is, or not at all: an id that tidies to
                // another, or repeats one before it, could have the screen
                // show one package's price and buy another's
                // ([`price_in`] takes the first).
                let first = offered.iter().position(|(p, _)| p["id"].as_str() == Some(id)) == Some(at);
                let shown = id == proto::tidy(id, proto::MAX_PACKAGE_ID);
                let (unit, count) = term_json(*term);
                (first && shown && !id.is_empty() && sat > 0)
                    .then(|| json!({ "id": id, "bytes": bytes, "sat": sat, unit: count }))
            })
            .collect();
        let methods: Vec<&str> = terms["methods"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|m| ["cashu", "bolt11", "onchain"].contains(m))
            .collect();
        let you = &terms["you"];
        let package = you["package"].as_object().map(|_| {
            let p = &you["package"];
            json!({
                "id": text(p, "id", 20),
                "standing": text(p, "standing", 12),
                "bytes_left": p["bytes_left"].as_u64().unwrap_or(0),
                "until": p["until"].as_u64(),
                "members": p["members"].as_u64().unwrap_or(0),
                "ipv4": p["ipv4"].as_bool().unwrap_or(true),
            })
        });
        let mints: Vec<String> = terms["mints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(8)
            .map(|m| proto::tidy(m, 256))
            .collect();
        Ok(json!({
            "exit": {
                "npub": self.npub,
                "name": text(exit, "name", proto::MAX_NAME),
                "about": text(exit, "about", proto::MAX_ABOUT),
                "country": exit["country"].as_str().filter(|c| proto::is_country(c)),
            },
            "price_msat_per_gb": terms["price_msat_per_gb"].as_u64().unwrap_or(0),
            "packages": packages,
            "methods": methods,
            "mints": mints,
            // A token worth more is taken, and the rest given back: what a
            // wallet with no internet pays with.
            "change": terms["change"].as_bool() == Some(true),
            // The exit is paused: it sells nothing, and carries nobody, till
            // it goes on; a package it holds ends later by the pause.
            "paused": terms["paused"].as_bool() == Some(true),
            "you": { "address": text(you, "address", 45), "package": package },
            "meter": match (&package, counted) {
                (Some(p), Some((counted, since))) if is_package_id(p["id"].as_str().unwrap_or_default()) => {
                    let mut meters = METERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let id = p["id"].as_str().unwrap_or_default();
                    let left = p["bytes_left"].as_u64().unwrap_or(0);
                    meter(&mut meters, self.npub, id, left, counted, since, self.now)
                }
                _ => Value::Null,
            },
            "kept": self.kept.key().map(|(package, _)| package),
        }))
    }

    /// Buy `package`, paid by `method`: with `token`, or by an invoice or an
    /// address the exit gives. `add`: to the package whose key is kept,
    /// not a new one. `shown`: the package as the screen showed it.
    ///
    /// The terms are asked for again here, and the package is bought only
    /// at the price, size and days that were shown: before, the order was
    /// held to the price in the terms asked for now, so an exit could show
    /// 64 sat and then answer the purchase with terms, order and invoice all
    /// for 50,000, or show 1 GB for 30 days and sell 1 MB for a day. Where
    /// the package is not the one shown, no token is sent and nothing is
    /// shown to be paid. A token sent [`Shown::Again`] is held to none of
    /// it.
    pub fn buy(
        &self,
        package: &str,
        method: &str,
        token: Option<&str>,
        add: bool,
        shown: Shown,
    ) -> Result<Value, Stop> {
        self.buy_giving(package, method, token, add, shown, None)
    }

    /// The same, with outputs for the change of a token worth more than the
    /// price (`{"outputs"}`, fips-exit `docs/paying-offline.md`): the answer
    /// carries the mint's signatures on them, for the wallet that made them.
    pub fn buy_giving(
        &self,
        package: &str,
        method: &str,
        token: Option<&str>,
        add: bool,
        shown: Shown,
        change: Option<&Value>,
    ) -> Result<Value, Stop> {
        match shown {
            Shown::Offer { sat: 0, .. } => return Err(failed("no price was shown for it: nothing is bought")),
            Shown::Again if !(method == "cashu" && token.is_some()) => {
                return Err(failed("only a token is sent again"));
            }
            _ => {}
        }
        let key = match add {
            true => Some(
                self.kept
                    .key()
                    .ok_or_else(|| failed("no key of a package is kept for this exit"))?
                    .1,
            ),
            false => None,
        };
        let token = match (method, token) {
            ("cashu", Some(token)) => Some(token_of(token)?),
            ("cashu", None) => return Err(failed("a token is needed")),
            ("bolt11" | "onchain", _) => None,
            _ => return Err(failed("paid how? a token, an invoice or an address")),
        };
        let terms = self.terms_of()?;
        let mut price = 0;
        if let Shown::Offer { sat, bytes, term } = shown {
            let offer =
                offer_in(&terms, package).ok_or_else(|| failed("the exit sells no such package"))?;
            price = offer.0;
            if price != sat {
                return Err(failed(format!(
                    "the exit asks {price} sat for it now, not the {sat} sat shown: nothing is paid. Look at \
                     its terms again"
                )));
            }
            if offer != (sat, bytes, term) {
                return Err(failed(format!(
                    "the exit sells it as {} bytes for {} now, not as shown: nothing is paid. Look at its terms \
                     again",
                    offer.1, offer.2
                )));
            }
            let takes = terms["methods"]
                .as_array()
                .is_some_and(|m| m.iter().any(|w| w == method));
            if !takes {
                return Err(failed("the exit does not take that way of paying just now"));
            }
        }
        if shown == Shown::Again {
            // Held to none of it: the price is only what tokens are asked
            // for where nothing was kept of its purchase, as the exit signs
            // them for the package's price.
            price = offer_in(&terms, package).map_or(0, |offer| offer.0);
        }
        let mut order = json!({ "package": package, "method": method });
        if let Some(key) = &key {
            order["key"] = json!(key);
        }
        if let Some(change) = change.filter(|_| token.is_some()) {
            order["change"] = change.clone();
        }
        let plan = self.plan(&terms, price, token.as_deref(), &mut order);
        match token {
            Some(token) => {
                // Known by the text that was given, and sent without what
                // says how its coins were blinded.
                let id = tokens::token_id(&token);
                order["token"] = json!(sent_as(token));
                self.buy_with_token(&order, &id, &plan, price)
            }
            None => self.buy_by_order(&order, price, method, package, &plan),
        }
    }

    /// A purchase kept under the name `was` is of `token`: an app up to
    /// 0.22.0 named it by the token's text with its coins' DLEQ proofs,
    /// which the wallet leaves off now. Not found by its token, it would be
    /// taken for a new one, and the exit's signatures, of what was asked
    /// first, for wrong ones.
    pub fn renamed(&self, was: &str, token: &str) {
        let id = tokens::token_id(token);
        if was.is_empty() || was == id || !self.kept.reports().iter().any(|kept| kept["token"] == was) {
            return;
        }
        let done = self.kept.change_reports(self.now, |reports| {
            for kept in reports.iter_mut().filter(|kept| kept["token"] == was) {
                kept["token"] = json!(id);
            }
        });
        if let Err(why) = done {
            tracing::warn!(error = %why, "a purchase sent again is not found by its token");
        }
    }

    /// What this purchase asks of tokens, with the order it is to send as
    /// `order`: where the exit's terms name the key set of its certificate
    /// on the relays, blinded messages for its `price`, kept before they are
    /// sent. A token sent before sends what it sent then, or none where that
    /// was answered; one sent again whose purchase kept nothing (its tokens
    /// were refused, say) asks for new ones, at the package's price in the
    /// terms now.
    fn plan(&self, terms: &Value, price: u64, token: Option<&str>, order: &mut Value) -> Plan {
        let Some(exit) = self.exit else { return Plan::Unasked };
        if let Some(id) = token.map(tokens::token_id)
            && let Some(kept) = self.kept.reports().into_iter().find(|kept| kept["token"] == id.as_str())
        {
            if let Some(sent) = tokens::asked_again(&kept) {
                order["tokens"] = sent;
            }
            return Plan::Again(kept["report"].as_str().unwrap_or_default().to_string());
        }
        if price == 0 {
            return Plan::Unasked;
        }
        let found = match self.certified(terms, &exit) {
            Ok(found) => found,
            Err((why, by_exit)) => return Plan::Without(why.into(), by_exit),
        };
        let Some((mut entry, sent)) = tokens::asking(price, &exit, &found, self.now) else {
            return Plan::Without("its price is given no tokens".into(), true);
        };
        let report = entry["report"].as_str().unwrap_or_default().to_string();
        if let Some(id) = token.map(tokens::token_id) {
            entry["token"] = json!(id);
        }
        // What unblinds the signatures is kept before they are asked for,
        // or they are not asked for.
        match self.kept.change_reports(self.now, |reports| reports.push(entry)) {
            Ok(()) => {
                order["tokens"] = sent;
                Plan::Asking(report)
            }
            Err(why) => {
                tracing::warn!(error = %why, "no tokens asked for: what unblinds them cannot be kept");
                Plan::Unasked
            }
        }
    }

    /// The exit's certificate of the key set its `terms` name, from the
    /// relays; or why tokens are not to be asked for, and whether that is
    /// the exit's doing.
    pub(crate) fn certified(&self, terms: &Value, exit: &[u8; 32]) -> Result<tokens::Found, (&'static str, bool)> {
        let named = tokens::named(terms);
        if let Some((period, _)) = &named
            && !tokens::current(*period, self.now)
        {
            return Err(("the exit's terms name token keys of another period (or this phone's clock is wrong)", false));
        }
        let period = named
            .as_ref()
            .map_or_else(|| proto::tokens::period_of(self.now), |(period, _)| *period);
        let (events, answered, _) = (self.certificates)(period);
        match tokens::among(&events, exit, period, named.as_ref().map(|(_, keys)| keys.as_str())) {
            tokens::Certified::Same(found) => Ok(found),
            tokens::Certified::Other => Err(("the exit's token keys are not those on the relays", true)),
            tokens::Certified::Nothing if named.is_none() => Err(("the exit gives no tokens", true)),
            // The exit's doing only where a relay answered: else this
            // phone's network may reach none.
            tokens::Certified::Nothing => Err(("no relay has the exit's certificate of its token keys", answered > 0)),
        }
    }

    /// What was kept for a purchase under the report key `report`, dropped:
    /// the purchase was not made.
    fn forget_report(&self, report: &str) {
        if !report.is_empty() {
            self.forget(|kept| kept["report"] == report);
        }
    }

    /// What was kept for purchases here that `which` picks, dropped;
    /// nothing written where it picks none.
    fn forget(&self, which: impl Fn(&Value) -> bool) {
        if self.kept.reports().iter().any(&which) {
            let _ = self
                .kept
                .change_reports(self.now, |reports| reports.retain(|kept| !which(kept)));
        }
    }

    /// Order `id` ended, and nothing was paid for it: what was kept for its
    /// tokens is dropped.
    fn order_ended(&self, id: &str) {
        self.forget(|kept| kept["order"] == id && !kept["package"].is_string());
    }

    /// What a purchase `plan` says once it is made, as `by` (its token's id,
    /// or its order) names it: one without tokens is kept so, once.
    fn made_without(&self, plan: &Plan, by: (&str, &str), price: u64) {
        let Plan::Without(why, by_exit) = plan else { return };
        let (field, id) = by;
        if id.is_empty() || self.kept.reports().iter().any(|kept| kept[field] == id) {
            return;
        }
        let mut entry = tokens::without(price, self.now, why, *by_exit);
        entry[field] = json!(id);
        let _ = self.kept.change_reports(self.now, |reports| reports.push(entry));
    }

    /// What `answer`, which says the purchase is paid, gives to report with:
    /// the purchase kept under `by` (its token's id, or its order) is now of
    /// `package`, and its tokens, where they came, are checked. Where they
    /// are not signed yet and the app `waited` for the payment, the order
    /// `order` is asked about again, a few times. What came of it, for the
    /// screen ([`tokens_shown`]); None where nothing was kept of it.
    pub(crate) fn tokens_came(&self, by: (&str, &str), order: &str, package: &str, answer: &Value, waited: bool) -> Option<Value> {
        let (field, id) = by;
        let exit = self.exit?;
        let mut answer = answer.clone();
        let mut looks = 0;
        loop {
            let kept = self.kept.reports();
            let entry = kept.iter().rev().find(|kept| kept[field] == id)?;
            if !tokens::waits(entry)
                && entry["package"] == package
                && (entry["order"] == order || !is_order_id(order))
            {
                return Some(tokens_shown(entry));
            }
            let given = self.kept.change_reports(self.now, |reports| {
                let entry = reports.iter_mut().rev().find(|kept| kept[field] == id)?;
                if is_order_id(order) {
                    entry["order"] = json!(order);
                }
                if is_package_id(package) {
                    entry["package"] = json!(package);
                }
                let given = tokens::given(entry, answer.get("tokens"), &exit);
                Some((given, tokens_shown(entry)))
            });
            match given {
                Ok(Some((tokens::Given::NotYet, _))) if waited && looks < TOKEN_LOOKS && is_order_id(order) => {
                    looks += 1;
                    std::thread::sleep(self.pace);
                    match (self.ask)("GET", &format!("/v1/orders/{order}"), None) {
                        Ok(asked) if asked.status == 200 && asked.body["order"] == order => answer = asked.body,
                        _ => looks = TOKEN_LOOKS,
                    }
                }
                Ok(Some((_, shown))) => return Some(shown),
                Ok(None) => return None,
                Err(why) => return Some(json!({ "state": "not_kept", "why": why })),
            }
        }
    }

    /// Tokens still waited for, asked for again by the order that names
    /// them: the exit signs a paid order's in the background, so the screen
    /// may have stopped asking before they were signed, or the order may
    /// have been paid once the screen was closed. And an order kept without
    /// tokens that was not paid yet: once it is, it counts as a purchase of
    /// its package. The newest few, each time the terms are read; an order
    /// that ended unpaid, or that the exit no longer knows, drops what was
    /// kept for it, and one not paid yet is asked about again the next time.
    fn tokens_waited(&self) {
        if self.exit.is_none() {
            return;
        }
        let orders: Vec<String> = self
            .kept
            .reports()
            .iter()
            .rev()
            .filter(|kept| tokens::waits(kept) || !kept["package"].is_string())
            .filter_map(|kept| kept["order"].as_str().filter(|order| is_order_id(order)).map(str::to_string))
            .take(TOKENS_WAITED)
            .collect();
        for order in orders {
            // The exit away: the rest wait for the next time too.
            let Ok(asked) = (self.ask)("GET", &format!("/v1/orders/{order}"), None) else { return };
            if asked.status == 404 {
                self.order_ended(&order);
                continue;
            }
            if asked.status != 200 || asked.body["order"] != order.as_str() {
                continue;
            }
            match asked.body["state"].as_str() {
                Some("paid") => {
                    let package = text(&asked.body["package"], "id", 20);
                    let _ = self.tokens_came(("order", &order), &order, &package, &asked.body, false);
                }
                Some("expired") => self.order_ended(&order),
                _ => {}
            }
        }
    }

    /// The same token is the same purchase, however often it is sent: where
    /// the answer is lost, or the exit does not know yet, it is sent again.
    ///
    /// What was kept for its tokens stays for the same token sent again, but
    /// where the token is known to be untouched: nothing sent, or every
    /// answer a refusal of what was asked. The exit answers a token it took
    /// with that purchase before it looks at anything else, so a refusal of
    /// the tokens themselves (other keys, by now) says the token is untouched
    /// too: what was kept for them is dropped then, and the same again asks
    /// for new ones.
    fn buy_with_token(&self, order: &Value, token: &str, plan: &Plan, price: u64) -> Result<Value, Stop> {
        let mut why = String::new();
        // Whether an attempt may have reached the exit's wallet, as far as
        // this app can tell.
        let mut touched = false;
        let untouched = |said: String| {
            if let Plan::Asking(report) = plan {
                self.forget_report(report);
            }
            Err(failed(said))
        };
        for attempt in 0..TRIES {
            if attempt > 0 {
                std::thread::sleep(self.pace);
            }
            let answer = match (self.ask)("POST", "/v1/orders", Some(order)) {
                Ok(answer) => answer,
                Err(Failed::NotSent(said)) if attempt == 0 => return untouched(said),
                Err(Failed::Refused(said)) if !touched => return untouched(said),
                Err(Failed::Refused(said)) => return Err(failed(said)),
                Err(f) => {
                    touched = true;
                    why = f.said().to_string();
                    continue;
                }
            };
            if answer.status == 200 {
                let mut shown = self.bought(&answer.body);
                let made = text(&answer.body, "order", 20);
                let package = text(&answer.body["package"], "id", 20);
                self.made_without(plan, ("token", token), price);
                if !matches!(plan, Plan::Unasked)
                    && let Some(tokens) = self.tokens_came(("token", token), &made, &package, &answer.body, false)
                {
                    shown["tokens"] = tokens;
                }
                return Ok(shown);
            }
            let code = code_of(&answer);
            if ["token-keys", "tokens"].contains(&code) {
                if let Plan::Asking(report) | Plan::Again(report) = plan {
                    self.forget_report(report);
                }
                return Err(failed(format!(
                    "{}. The token is untouched: the same again asks for new tokens",
                    refusal(&answer)
                )));
            }
            if !["not-yet", "try-again", "under-way"].contains(&code) {
                return match touched || answer.status >= 500 {
                    true => Err(failed(refusal(&answer))),
                    false => untouched(refusal(&answer)),
                };
            }
            touched = true;
            why = refusal(&answer);
        }
        Err(waiting(format!(
            "what became of the token is not known yet ({why}). The same token again is the same purchase, and is \
             not paid twice"
        )))
    }

    /// The keys the exit's mints that give change sign with now (`GET
    /// /v1/mints/keys`): what a wallet with no internet makes its change in.
    pub fn mint_keys(&self) -> Result<Value, Stop> {
        match (self.ask)("GET", "/v1/mints/keys", None) {
            Ok(answer) if answer.status == 200 => Ok(answer.body),
            Ok(answer) => Err(failed(refusal(&answer))),
            Err(f) => Err(failed(f.said())),
        }
    }

    /// A purchase by token, done: what arrived, the package, and its key,
    /// kept, where this purchase made one.
    fn bought(&self, bought: &Value) -> Value {
        forget_meter(self.npub);
        let package = text(&bought["package"], "id", 20);
        let paid = bought["paid_sat"].as_u64().unwrap_or(0);
        let _ = self
            .kept
            .keep_bought(&package, &text(bought, "order", 20), paid);
        let key = bought["key"]
            .as_str()
            .filter(|k| is_key(k) && is_package_id(&package));
        let kept = key.map(|key| self.kept.keep_key(&package, key));
        json!({
            "paid_sat": bought["paid_sat"].as_u64().unwrap_or(0),
            "fee_sat": bought["fee_sat"].as_u64().unwrap_or(0),
            "again": bought["again"].as_bool() == Some(true),
            "added": bought["added"].as_bool() == Some(true),
            "package": package,
            "key": key,
            "kept": kept.as_ref().map(|k| k.is_ok()),
            "not_kept": kept.and_then(|k| k.err()),
            // The mint's signatures on the wallet's change, for it to unblind.
            "change": bought.get("change").filter(|change| change.is_object()),
        })
    }

    /// Ask for an invoice or an address: read it before it is shown, and
    /// write it down first.
    fn buy_by_order(
        &self,
        asked: &Value,
        price: u64,
        method: &str,
        offer: &str,
        plan: &Plan,
    ) -> Result<Value, Stop> {
        let made = self.order_made(asked, price, method, offer);
        if let (Plan::Asking(report), Err(_)) = (plan, &made) {
            self.forget_report(report);
        }
        let (order, id, kept) = made?;
        let mut shown = self.order_shown(&order, method, true);
        if let Err(why) = kept {
            shown["not_kept"] = json!(why);
        }
        match plan {
            Plan::Asking(report) => {
                let named = self.kept.change_reports(self.now, |reports| {
                    let kept = reports.iter_mut().find(|kept| kept["report"] == report.as_str())?;
                    kept["order"] = json!(id);
                    Some(tokens_shown(kept))
                });
                match named {
                    Ok(Some(tokens)) => shown["tokens"] = tokens,
                    // Not written beside it: this purchase will have none.
                    _ => self.forget_report(report),
                }
            }
            Plan::Without(..) => {
                self.made_without(plan, ("order", &id), price);
                if let Some(kept) = self.kept.reports().iter().rev().find(|kept| kept["order"] == id.as_str()) {
                    shown["tokens"] = tokens_shown(kept);
                }
            }
            _ => {}
        }
        Ok(shown)
    }

    /// Ask for the order, read it, and write it down: the order, its name,
    /// and whether it was written down.
    fn order_made(
        &self,
        asked: &Value,
        price: u64,
        method: &str,
        offer: &str,
    ) -> Result<(Value, String, Result<(), String>), Stop> {
        let mut why = String::new();
        let mut made = None;
        for attempt in 0..TRIES {
            if attempt > 0 {
                std::thread::sleep(self.pace);
            }
            match (self.ask)("POST", "/v1/orders", Some(asked)) {
                Ok(answer) if answer.status == 201 || answer.status == 200 => {
                    made = Some(answer.body);
                    break;
                }
                Ok(answer) if ["try-again", "under-way"].contains(&code_of(&answer)) => {
                    why = refusal(&answer)
                }
                Ok(answer) => return Err(failed(refusal(&answer))),
                Err(Failed::NotSent(said)) if attempt == 0 => return Err(failed(said)),
                Err(Failed::Refused(said)) => return Err(failed(said)),
                // Asked again within a minute, it is the same order.
                Err(f) => why = f.said().to_string(),
            }
        }
        let order = made.ok_or_else(|| failed(format!("the exit gave no order: {why}")))?;
        let id = to_pay(&order, price, method)?;
        let kept = self.kept.keep_order(&id, method, offer, price, self.now);
        Ok((order, id, kept))
    }

    /// An order for a screen: and, while it waits, what to pay and how.
    /// `payable`: [`to_pay`] has read it, and what it asks to be paid may be
    /// shown. Its state is one of [`STATES`], as the caller checked.
    fn order_shown(&self, order: &Value, method: &str, payable: bool) -> Value {
        let state = order["state"].as_str().unwrap_or_default();
        let sat = order["sat"].as_u64().unwrap_or(0);
        let mut shown = json!({
            "order": text(order, "order", 20),
            "state": state,
            "method": method,
            "offer": text(order, "offer", proto::MAX_PACKAGE_ID),
            "bytes": order["bytes"].as_u64().unwrap_or(0),
            "days": order["days"].as_u64().unwrap_or(0),
            // A package whose term is in seconds: its days are those it
            // reaches into, and this is its term.
            "seconds": order["seconds"].as_u64(),
            "sat": sat,
            "expires": order["expires"].as_u64(),
            "late": order["expires"].as_u64().is_some_and(|ends| ends <= self.now),
        });
        if payable
            && state == "waiting"
            && let Some(request) = order["request"].as_str()
        {
            let link = link(method, request, sat);
            // An invoice in capitals makes a smaller code; an address is
            // written as it is (a legacy one is case-sensitive).
            let coded = if method == "bolt11" {
                link.to_ascii_uppercase()
            } else {
                link.clone()
            };
            shown["request"] = json!(request);
            shown["link"] = json!(link);
            shown["qr"] = qr(&coded).unwrap_or(Value::Null);
        }
        if order["paid_sat"].is_u64() {
            shown["paid_sat"] = order["paid_sat"].clone();
            shown["added"] = json!(order["added"].as_bool() == Some(true));
            shown["package"] = json!(text(&order["package"], "id", 20));
        }
        shown
    }

    /// What became of order `id`. Read again as it was read when it was
    /// made, while it waits. `waited`: this app waited for the payment, so
    /// that the key of a package the order made is asked for, once, when it
    /// is paid: nobody was shown that key.
    pub fn order(&self, id: &str, waited: bool) -> Result<Value, Stop> {
        if !is_order_id(id) {
            return Err(failed("no order's name"));
        }
        let kept = self.kept.order(id);
        // Who answers, and what it sells for: as before anything is bought.
        let terms = self.terms_of()?;
        let answer = (self.ask)("GET", &format!("/v1/orders/{id}"), None)?;
        if answer.status != 200 {
            return Err(failed(refusal(&answer)));
        }
        let order = answer.body;
        if order["order"].as_str() != Some(id) {
            return Err(failed(
                "the exit answered about another order than the one asked about",
            ));
        }
        let state = order["state"].as_str().unwrap_or_default();
        if !STATES.contains(&state) {
            return Err(failed(
                "the exit's order is in a state this app does not know",
            ));
        }
        // Paid the way it was ordered, where that was written down.
        let method = match kept.as_ref().and_then(|k| k["method"].as_str()) {
            Some(method) => method.to_string(),
            None => order["method"].as_str().unwrap_or_default().to_string(),
        };
        let payable = state == "waiting";
        if payable {
            // For what it was ordered for, written down; else what the
            // terms name now.
            let price = match kept.as_ref().and_then(|k| k["sat"].as_u64()) {
                Some(sat) => sat,
                None => price_in(&terms, order["offer"].as_str().unwrap_or_default())
                    .ok_or_else(|| failed("the exit sells no such package any more"))?,
            };
            to_pay(&order, price, &method)?;
        }
        let mut shown = self.order_shown(&order, &method, payable);
        let package = text(&order["package"], "id", 20);
        if state == "paid" {
            forget_meter(self.npub);
            let paid = order["paid_sat"].as_u64().unwrap_or(0);
            let _ = self.kept.keep_bought(&package, id, paid);
            // Its tokens, where it asked for them: signed once it is paid.
            if let Some(tokens) = self.tokens_came(("order", id), id, &package, &order, waited) {
                shown["tokens"] = tokens;
            }
        }
        if state == "expired" {
            self.order_ended(id);
        }
        let paid_alone = order["state"] == "paid"
            && order["added"].as_bool() != Some(true)
            && is_package_id(&package);
        if paid_alone {
            // Looked at, and asked for, by one call at a time: a key asked
            // for twice is a key that opens nothing.
            let _one = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.kept.key_of(&package).is_none() {
                match waited {
                    true => match self.new_key_held(id) {
                        Ok(key) => shown["key"] = json!(key),
                        Err(stop) => shown["key_not_had"] = json!(stop.said),
                    },
                    false => shown["key_not_kept"] = json!(true),
                }
            }
        }
        Ok(shown)
    }

    /// Ask the exit for a new key of the package order `id` made, and keep
    /// it. Any key it gave before opens nothing then.
    pub fn new_key(&self, id: &str) -> Result<String, Stop> {
        let _one = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.new_key_held(id)
    }

    /// [`Shop::new_key`], by a caller that holds [`KEPT`].
    fn new_key_held(&self, id: &str) -> Result<String, Stop> {
        if !is_order_id(id) {
            return Err(failed("no order's name"));
        }
        let answer = (self.ask)("POST", &format!("/v1/orders/{id}/key"), Some(&json!({})))?;
        if answer.status != 200 {
            return Err(failed(refusal(&answer)));
        }
        let package = text(&answer.body["package"], "id", 20);
        let key = answer.body["key"]
            .as_str()
            .filter(|k| is_key(k) && is_package_id(&package));
        let key = key.ok_or_else(|| failed("the exit gave what is no key of a package"))?;
        self.kept
            .keep_key_held(&package, key)
            .map_err(|why| failed(format!("THE KEY IS NOT KEPT: {why}. It is {key}")))?;
        Ok(key.to_string())
    }

    /// The package the kept key opens, as its key holder sees it: and with
    /// `change` (`{"add": [...]}`, `{"remove": [...]}`), changed first.
    pub fn package(&self, change: Option<&Value>) -> Result<Value, Stop> {
        let (_, key) = self
            .kept
            .key()
            .ok_or_else(|| failed("no key of a package is kept for this exit"))?;
        let mut body = json!({ "key": key });
        let path = match change {
            None => "/v1/package",
            Some(change) => {
                for field in ["add", "remove"] {
                    if let Some(members) = change[field].as_array() {
                        if members.len() > MEMBERS || !members.iter().all(Value::is_string) {
                            return Err(failed("members: npubs or fips addresses"));
                        }
                        body[field] = json!(members);
                    }
                }
                "/v1/package/members"
            }
        };
        let answer = (self.ask)("POST", path, Some(&body))?;
        if answer.status != 200 {
            return Err(failed(refusal(&answer)));
        }
        let p = &answer.body;
        let members: Vec<Value> = p["members"]
            .as_array()
            .into_iter()
            .flatten()
            .take(64)
            .map(|m| json!({ "name": text(m, "name", 80), "address": text(m, "address", 45) }))
            .collect();
        Ok(json!({
            "id": text(p, "id", 20),
            "standing": text(p, "standing", 12),
            "bytes_left": p["bytes_left"].as_u64().unwrap_or(0),
            "until": p["until"].as_u64(),
            "members": members,
            "you": p["you"].as_bool(),
        }))
    }

    /// Put this node into the package the kept key opens.
    pub fn join(&self) -> Result<Value, Stop> {
        let terms = self.terms_of()?;
        let this = terms["you"]["address"]
            .as_str()
            .ok_or_else(|| failed("the exit does not say who this node is"))?;
        self.package(Some(&json!({ "add": [this] })))
    }

    /// Take this node out of the package it is in.
    pub fn leave(&self) -> Result<Value, Stop> {
        let answer = (self.ask)("POST", "/v1/leave", Some(&json!({})))?;
        if answer.status != 200 {
            return Err(failed(refusal(&answer)));
        }
        Ok(json!({ "left": answer.body["left"].as_str().map(|id| proto::tidy(id, 20)) }))
    }
}

/// `token` as the exit gets it: without its coins' DLEQ proofs, whichever
/// wallet it is of (`wallet::bare`).
#[cfg(feature = "wallet")]
fn sent_as(token: String) -> String {
    crate::wallet::bare_text(&token)
}

/// A build without the wallet reads no tokens.
#[cfg(not(feature = "wallet"))]
fn sent_as(token: String) -> String {
    token
}

/// A token as it is sent: one word that begins as one does, and no longer
/// than an exit reads.
fn token_of(token: &str) -> Result<String, Stop> {
    let token = token.trim();
    if !token.to_ascii_lowercase().starts_with("cashu") || token.contains(char::is_whitespace) {
        return Err(failed(
            "that is no Cashu token: one word that begins with cashu",
        ));
    }
    if token.len() > MAX_TOKEN {
        return Err(failed(
            "the token is longer than an exit reads: have a wallet make one of fewer proofs",
        ));
    }
    Ok(token.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    pub(crate) const NPUB: &str = "npub1exit";
    pub(crate) const NOW: u64 = 1_800_000_000;
    const KEY: &str = "abababababababababababababababababababababababababababababababab";
    pub(crate) const PACKAGE: &str = "p0123456789abcdef";
    const ORDER: &str = "o0123456789abcdef";
    /// The packages of [`terms`], as the screen shows them.
    const SMALL: Shown = Shown::Offer { sat: 64, bytes: 10_000_000, term: proto::Term::Days(1) };
    const GB: Shown = Shown::Offer { sat: 1500, bytes: 1_000_000_000, term: proto::Term::Days(30) };

    /// A stand-in exit: answers from a script, and says what it was asked.
    pub(crate) struct Exit {
        pub(crate) answers: RefCell<VecDeque<Result<Answer, Failed>>>,
        pub(crate) asked: RefCell<Vec<(String, String, Option<Value>)>>,
    }

    impl Exit {
        pub(crate) fn new(answers: Vec<Result<Answer, Failed>>) -> Exit {
            Exit {
                answers: RefCell::new(answers.into()),
                asked: RefCell::default(),
            }
        }
        pub(crate) fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Answer, Failed> {
            self.asked
                .borrow_mut()
                .push((method.into(), path.into(), body.cloned()));
            self.answers
                .borrow_mut()
                .pop_front()
                .expect("asked more than the script answers")
        }
        pub(crate) fn paths(&self) -> Vec<String> {
            self.asked
                .borrow()
                .iter()
                .map(|(m, p, _)| format!("{m} {p}"))
                .collect()
        }
    }

    /// Relays that give nothing, and none answered.
    fn no_relays(_: u64) -> (Vec<Value>, usize, usize) {
        (Vec::new(), 0, 0)
    }

    pub(crate) fn ok(status: u16, body: Value) -> Result<Answer, Failed> {
        Ok(Answer { status, body })
    }

    pub(crate) fn terms() -> Value {
        json!({
            "version": 1,
            "exit": { "npub": NPUB, "name": "An \u{202e}exit", "about": "", "country": "DE" },
            "price_msat_per_gb": 2_000_000,
            "packages": [
                { "id": "small", "bytes": 10_000_000, "sat": 64, "days": 1 },
                { "id": "1gb", "bytes": 1_000_000_000, "sat": 1500, "days": 30 },
            ],
            "methods": ["cashu", "bolt11", "onchain", "channel"],
            "mints": ["https://mint.example.org"],
            "you": { "address": "fd99::2", "package": null },
        })
    }

    pub(crate) fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fips2go-shop-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn with<T>(
        name: &str,
        answers: Vec<Result<Answer, Failed>>,
        run: impl FnOnce(&Shop, &Exit) -> T,
    ) -> T {
        let exit = Exit::new(answers);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shop = Shop {
            ask: &ask,
            npub: NPUB,
            kept: Kept::at(&dir(name), NPUB),
            now: NOW,
            pace: Duration::ZERO,
            exit: None,
            certificates: &no_relays,
        };
        let out = run(&shop, &exit);
        assert!(
            exit.answers.borrow().is_empty(),
            "the script was not all asked"
        );
        out
    }

    fn invoice_order(sat: u64, invoice: &str) -> Value {
        json!({
            "order": ORDER, "state": "waiting", "method": "bolt11", "offer": "1gb",
            "bytes": 1_000_000_000, "days": 30, "sat": sat, "request": invoice, "expires": NOW + 600,
        })
    }

    #[test]
    fn an_invoice_says_what_it_asks_for() {
        // BOLT 11's own examples, and the units.
        assert_eq!(
            invoice_sat("lnbc2500u1pvjluezpp5qqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqqq"),
            Some(250_000)
        );
        assert_eq!(invoice_sat("lnbc20m1pvjluezpp5qqqsyqcyq"), Some(2_000_000));
        assert_eq!(invoice_sat("LNBC15U1PZZZZZ"), Some(1500));
        assert_eq!(invoice_sat("lntb10n1pzzzz"), Some(1));
        assert_eq!(invoice_sat("lnbcrt640n1pzzzz"), Some(64));
        assert_eq!(invoice_sat("lnbc1pvjluezpp5qqqsyqcyq"), None, "no amount");
        assert_eq!(
            invoice_sat("lnbc9678785340p1pwmna7l"),
            None,
            "a fraction of a sat"
        );
        assert_eq!(invoice_sat("lnbc015u1pzz"), None, "a zero in front");
        assert_eq!(invoice_sat("lnbc15x1pzz"), None, "no such unit");
        assert_eq!(invoice_sat("bitcoin:bc1q"), None);
        assert_eq!(
            invoice_sat(&format!("lnbc15u1{}", "q".repeat(5000))),
            None,
            "too long"
        );
    }

    #[test]
    fn the_terms_are_the_exits_own_and_tidied() {
        let shown = with("terms", vec![ok(200, terms())], |shop, _| {
            shop.terms(&|| None).unwrap()
        });
        assert_eq!(shown["exit"]["name"], "An exit", "nothing hidden in a name");
        assert_eq!(shown["exit"]["country"], "DE");
        assert_eq!(
            shown["methods"],
            json!(["cashu", "bolt11", "onchain"]),
            "only ways this app shows"
        );
        assert_eq!(shown["packages"][1]["sat"], 1500);
        assert_eq!(shown["you"]["address"], "fd99::2");
        assert!(shown["you"]["package"].is_null() && shown["kept"].is_null());

        let mut other = terms();
        other["exit"]["npub"] = json!("npub1other");
        let refused = with("terms-other", vec![ok(200, other)], |shop, _| {
            shop.terms(&|| None).unwrap_err()
        });
        assert!(refused.said.contains("another exit"), "{}", refused.said);
        let mut newer = terms();
        newer["version"] = json!(2);
        let refused = with("terms-newer", vec![ok(200, newer)], |shop, _| {
            shop.terms(&|| None).unwrap_err()
        });
        assert!(refused.said.contains("does not know"), "{}", refused.said);
        let refused = with(
            "terms-down",
            vec![ok(
                503,
                json!({ "error": "The exit is down.", "code": "exit-down" }),
            )],
            |shop, _| shop.terms(&|| None).unwrap_err(),
        );
        assert_eq!(refused.said, "The exit is down. (exit-down)");
    }

    /// An exit selling packages of hours (`packages_seconds`, which an
    /// exit from before does not say): shown with their term in seconds,
    /// after those in days, and bought as shown only; the first of an id
    /// in either list is the one.
    #[test]
    fn packages_of_hours_are_shown_and_bought_as_shown() {
        let mut hours = terms();
        hours["packages_seconds"] = json!([
            { "id": "3h", "bytes": 1_000_000_000, "sat": 150, "seconds": 10_800 },
            { "id": "small", "bytes": 1, "sat": 1, "seconds": 600 },
            { "id": "odd", "bytes": 1, "sat": 1, "days": 1 },
        ]);
        let shown = with("hours", vec![ok(200, hours.clone())], |shop, _| shop.terms(&|| None).unwrap());
        assert_eq!(
            shown["packages"],
            json!([
                { "id": "small", "bytes": 10_000_000, "sat": 64, "days": 1 },
                { "id": "1gb", "bytes": 1_000_000_000, "sat": 1500, "days": 30 },
                { "id": "3h", "bytes": 1_000_000_000, "sat": 150, "seconds": 10_800 },
            ]),
            "a repeated id, and one with no term in seconds, are not shown"
        );
        let three = Shown::Offer { sat: 150, bytes: 1_000_000_000, term: proto::Term::Seconds(10_800) };
        let mut order = invoice_order(150, "lnbc1500n1pzzzzz");
        order["offer"] = json!("3h");
        order["days"] = json!(1);
        order["seconds"] = json!(10_800);
        let bought = with("hours-bought", vec![ok(200, hours.clone()), ok(201, order)], |shop, exit| {
            let shown = shop.buy("3h", "bolt11", None, false, three).unwrap();
            assert_eq!(exit.asked.borrow()[1].2, Some(json!({ "package": "3h", "method": "bolt11" })));
            shown
        });
        assert_eq!((bought["offer"].as_str(), bought["seconds"].as_u64()), (Some("3h"), Some(10_800)));
        // Shown as a day, or as other hours: not bought.
        for term in [proto::Term::Days(1), proto::Term::Seconds(3600)] {
            let shown = Shown::Offer { sat: 150, bytes: 1_000_000_000, term };
            let refused = with("hours-other", vec![ok(200, hours.clone())], |shop, exit| {
                let refused = shop.buy("3h", "bolt11", None, false, shown).unwrap_err();
                assert_eq!(exit.paths(), ["GET /v1/terms"], "nothing ordered");
                refused
            });
            assert!(refused.said.contains("1000000000 bytes for 3 h now, not as shown"), "{}", refused.said);
        }
        // A package in days is not one in seconds of as long.
        let as_seconds = Shown::Offer { sat: 64, bytes: 10_000_000, term: proto::Term::Seconds(86_400) };
        let refused = with("hours-days", vec![ok(200, hours)], |shop, _| {
            shop.buy("small", "bolt11", None, false, as_seconds).unwrap_err()
        });
        assert!(refused.said.contains("for 1 day now, not as shown"), "{}", refused.said);
    }

    /// A paused exit (fips-exit, *Pauses*): it says so, names no way of
    /// paying, and a package it holds is paused, not over.
    #[test]
    fn a_paused_exit_is_shown_so() {
        let mut paused = terms();
        paused["paused"] = json!(true);
        paused["methods"] = json!([]);
        paused["you"]["package"] = json!({
            "id": PACKAGE, "standing": "paused", "bytes_left": 7, "until": NOW + 3600, "members": 1,
        });
        let shown = with("paused", vec![ok(200, paused)], |shop, _| shop.terms(&|| None).unwrap());
        assert_eq!((shown["paused"].as_bool(), shown["methods"].clone()), (Some(true), json!([])));
        assert_eq!(shown["you"]["package"]["standing"], "paused");
        let going = with("going", vec![ok(200, terms())], |shop, _| shop.terms(&|| None).unwrap());
        assert_eq!(going["paused"], false);
    }

    #[test]
    fn an_invoice_is_shown_only_for_the_price_the_terms_name() {
        let shown = with(
            "invoice",
            vec![
                ok(200, terms()),
                ok(201, invoice_order(1500, "lnbc15u1pzzzzz")),
            ],
            |shop, exit| {
                let shown = shop.buy("1gb", "bolt11", None, false, GB).unwrap();
                assert_eq!(exit.paths(), ["GET /v1/terms", "POST /v1/orders"]);
                assert_eq!(
                    exit.asked.borrow()[1].2,
                    Some(json!({ "package": "1gb", "method": "bolt11" }))
                );
                // Written down, with its price.
                assert_eq!(shop.kept.order(ORDER).unwrap()["sat"], 1500);
                shown
            },
        );
        assert_eq!(shown["link"], "lightning:lnbc15u1pzzzzz");
        let qr = &shown["qr"];
        let width = qr["width"].as_u64().unwrap() as usize;
        assert!(width >= 21 && qr["modules"].as_str().unwrap().len() == width * width);

        for (what, order) in [
            ("asks for more", invoice_order(1500, "lnbc16u1pzzzzz")),
            (
                "is for another price",
                invoice_order(1600, "lnbc16u1pzzzzz"),
            ),
            ("asks for no amount", invoice_order(1500, "lnbc1pzzzzz")),
            ("is paid another way", {
                let mut o = invoice_order(1500, "lnbc15u1pzzzzz");
                o["method"] = json!("onchain");
                o
            }),
            ("does not wait", {
                let mut o = invoice_order(1500, "lnbc15u1pzzzzz");
                o["state"] = json!("expired");
                o
            }),
        ] {
            let refused = with(
                "invoice-odd",
                vec![ok(200, terms()), ok(201, order)],
                |shop, _| {
                    let refused = shop.buy("1gb", "bolt11", None, false, GB).unwrap_err();
                    assert!(shop.kept.order(ORDER).is_none(), "{what}: not written down");
                    refused
                },
            );
            assert!(
                refused.said.ends_with("nothing is shown to be paid"),
                "{what}: {}",
                refused.said
            );
        }
        // An address is written as one, and asks for its amount.
        let mut onchain = invoice_order(64, "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh");
        onchain["method"] = json!("onchain");
        onchain["offer"] = json!("small");
        let shown = with(
            "onchain",
            vec![ok(200, terms()), ok(201, onchain)],
            |shop, _| shop.buy("small", "onchain", None, false, SMALL).unwrap(),
        );
        assert_eq!(
            shown["link"],
            "bitcoin:bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh?amount=0.00000064"
        );
        // What the exit does not sell, or a way it does not take.
        let refused = with("none", vec![ok(200, terms())], |shop, _| {
            shop.buy("2gb", "bolt11", None, false, GB).unwrap_err()
        });
        assert!(refused.said.contains("sells no such package"));
    }

    /// An exit that showed 64 sat and answers the purchase with terms, order
    /// and invoice all for 50,000: the terms are refused before anything is
    /// ordered or a token sent, whichever way it is paid. A purchase with
    /// no price shown is not made at all.
    #[test]
    fn a_package_is_bought_at_the_price_shown_only() {
        let mut dearer = terms();
        dearer["packages"][0]["sat"] = json!(50_000);
        for (method, token) in [
            ("bolt11", None),
            ("onchain", None),
            ("cashu", Some("cashuBexample")),
        ] {
            let refused = with(
                "dearer",
                vec![ok(200, dearer.clone())],
                |shop, exit| {
                    let refused = shop.buy("small", method, token, false, SMALL).unwrap_err();
                    assert_eq!(exit.paths(), ["GET /v1/terms"], "{method}: nothing ordered or sent");
                    assert!(shop.kept.order(ORDER).is_none());
                    refused
                },
            );
            assert!(!refused.waiting);
            assert!(
                refused.said.contains("50000 sat") && refused.said.contains("not the 64 sat shown"),
                "{method}: {}",
                refused.said
            );
        }
        let unshown = Shown::Offer { sat: 0, bytes: 10_000_000, term: proto::Term::Days(1) };
        let refused = with("unshown", vec![], |shop, _| {
            shop.buy("small", "bolt11", None, false, unshown).unwrap_err()
        });
        assert!(refused.said.contains("no price was shown"), "{}", refused.said);
    }

    /// The same price for less: shown as 1 GB for 30 days, sold as 1 MB for
    /// a day. Refused as a dearer price is, before anything is ordered or
    /// a token sent.
    #[test]
    fn a_package_is_bought_as_shown_only() {
        for (bytes, days) in [(1_000_000u64, 30u32), (1_000_000_000, 1), (1_000_000, 1)] {
            let mut less = terms();
            less["packages"][1]["bytes"] = json!(bytes);
            less["packages"][1]["days"] = json!(days);
            for (method, token) in [
                ("bolt11", None),
                ("onchain", None),
                ("cashu", Some("cashuBexample")),
            ] {
                let refused = with("less", vec![ok(200, less.clone())], |shop, exit| {
                    let refused = shop.buy("1gb", method, token, false, GB).unwrap_err();
                    assert_eq!(exit.paths(), ["GET /v1/terms"], "{method}: nothing ordered or sent");
                    assert!(shop.kept.order(ORDER).is_none());
                    refused
                });
                assert!(!refused.waiting);
                assert!(
                    refused.said.contains(&format!(
                        "{bytes} bytes for {} now, not as shown",
                        proto::Term::Days(days)
                    )),
                    "{method}: {}",
                    refused.said
                );
            }
        }
    }

    /// A wallet's token sent again is the purchase made when it was first
    /// sent, which the exit may have taken already: it is sent whatever the
    /// terms say now (here a dearer price), and the exit's answer decides.
    /// Only a token is sent again.
    #[test]
    fn a_token_sent_again_is_the_same_purchase() {
        let mut dearer = terms();
        dearer["packages"][1]["sat"] = json!(1800);
        let bought = json!({
            "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": true,
            "package": { "id": PACKAGE }, "key": KEY,
        });
        let done = with("token-again", vec![ok(200, dearer), ok(200, bought)], |shop, exit| {
            let done = shop
                .buy("1gb", "cashu", Some("cashuBexample"), false, Shown::Again)
                .unwrap();
            assert_eq!(exit.paths(), ["GET /v1/terms", "POST /v1/orders"]);
            done
        });
        assert_eq!(done["paid_sat"].as_u64(), Some(1500));
        for (method, token) in [("bolt11", None), ("onchain", None), ("cashu", None)] {
            let refused = with("again-no-token", vec![], |shop, exit| {
                let refused = shop.buy("1gb", method, token, false, Shown::Again).unwrap_err();
                assert!(exit.paths().is_empty(), "{method}: nothing asked");
                refused
            });
            assert!(refused.said.contains("only a token is sent again"), "{method}: {}", refused.said);
        }
    }

    /// A wallet with no internet pays with a token worth more, and outputs
    /// for the rest: they go with the order, and the mint's signatures on
    /// them come back in the answer, for the wallet. Only with a token.
    #[test]
    fn change_goes_with_a_token_and_comes_back() {
        let outputs = json!({ "outputs": [{ "amount": 4, "id": "00ab", "B_": "02aa" }] });
        let given = json!({ "outputs": outputs["outputs"], "signatures": [{ "amount": 4, "id": "00ab", "C_": "02bb" }] });
        let bought = json!({
            "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": false,
            "package": { "id": PACKAGE }, "key": KEY, "change": given,
        });
        let done = with("change", vec![ok(200, terms()), ok(200, bought)], |shop, exit| {
            let done = shop
                .buy_giving("1gb", "cashu", Some("cashuBexample"), false, GB, Some(&outputs))
                .unwrap();
            let order = exit.asked.borrow()[1].2.clone().unwrap();
            assert_eq!(order["change"], outputs);
            done
        });
        assert_eq!(done["change"], given);
        // With no change in the answer, none is passed on.
        let bought = json!({
            "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": false,
            "package": { "id": PACKAGE }, "key": KEY,
        });
        let done = with("no-change", vec![ok(200, terms()), ok(200, bought)], |shop, _| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB).unwrap()
        });
        assert!(done["change"].is_null(), "{done}");
        // Nor are outputs sent with an invoice.
        let invoice = json!({ "order": ORDER, "bolt11": "lnbc1", "sat": 1500 });
        with("change-invoice", vec![ok(200, terms()), ok(200, invoice)], |shop, exit| {
            let _ = shop.buy_giving("1gb", "bolt11", None, false, GB, Some(&outputs));
            let order = exit.asked.borrow()[1].2.clone().unwrap();
            assert!(order.get("change").is_none(), "{order}");
        });
    }

    #[test]
    fn a_token_whose_answer_is_lost_is_sent_again_and_its_key_kept() {
        let bought = json!({
            "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": false,
            "package": { "id": PACKAGE }, "key": KEY,
        });
        let answers = vec![
            ok(200, terms()),
            Err(Failed::NotKnown("no answer in time".into())),
            ok(409, json!({ "error": "Under way.", "code": "under-way" })),
            ok(200, bought),
        ];
        let done = with("token", answers, |shop, exit| {
            let done = shop
                .buy("1gb", "cashu", Some("  cashuBexample  "), false, GB)
                .unwrap();
            let sent: Vec<Value> = exit.asked.borrow()[1..]
                .iter()
                .map(|(_, _, b)| b.clone().unwrap())
                .collect();
            assert!(
                sent.iter().all(|b| b["token"] == "cashuBexample"),
                "the same token each time"
            );
            assert_eq!(
                shop.kept.key(),
                Some((PACKAGE.to_string(), KEY.to_string()))
            );
            done
        });
        assert_eq!(
            (done["paid_sat"].as_u64(), done["kept"].as_bool()),
            (Some(1500), Some(true))
        );

        // Never known: the same again later is the same purchase.
        let lost = (0..TRIES).map(|_| Err(Failed::NotKnown("no answer".into())));
        let stop = with(
            "token-lost",
            std::iter::once(ok(200, terms())).chain(lost).collect(),
            |shop, _| {
                shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
                    .unwrap_err()
            },
        );
        assert!(
            stop.waiting && stop.said.contains("same purchase"),
            "{stop:?}"
        );
        // Refused in the exit's words: said, and not sent again.
        let answers = vec![
            ok(200, terms()),
            ok(
                409,
                json!({ "error": "That token is spent.", "code": "spent" }),
            ),
        ];
        let stop = with("token-spent", answers, |shop, _| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
                .unwrap_err()
        });
        assert_eq!(
            (stop.said.as_str(), stop.waiting),
            ("That token is spent. (spent)", false)
        );
        // What is no token is not sent anywhere.
        for odd in ["lnbc15u1", "cashuB two words", ""] {
            let stop = with("token-odd", vec![], |shop, _| {
                shop.buy("1gb", "cashu", Some(odd), false, GB).unwrap_err()
            });
            assert!(stop.said.contains("no Cashu token"), "{odd}: {}", stop.said);
        }
        let long = format!("cashuB{}", "a".repeat(MAX_TOKEN));
        let stop = with("token-long", vec![], |shop, _| {
            shop.buy("1gb", "cashu", Some(&long), false, GB).unwrap_err()
        });
        assert!(stop.said.contains("longer"), "{}", stop.said);
    }

    #[test]
    fn a_paid_order_gives_its_key_once_to_whoever_waited_for_it() {
        let paid = json!({
            "order": ORDER, "state": "paid", "method": "bolt11", "offer": "1gb", "bytes": 1_000_000_000,
            "days": 30, "sat": 1500, "paid_sat": 1500, "added": false, "package": { "id": PACKAGE },
        });
        let answers = vec![
            ok(200, terms()),
            ok(200, paid.clone()),
            ok(200, json!({ "package": { "id": PACKAGE }, "key": KEY })),
        ];
        let shown = with("paid", answers, |shop, exit| {
            let shown = shop.order(ORDER, true).unwrap();
            assert_eq!(
                exit.paths(),
                [
                    "GET /v1/terms".to_string(),
                    format!("GET /v1/orders/{ORDER}"),
                    format!("POST /v1/orders/{ORDER}/key")
                ]
            );
            assert_eq!(
                shop.kept.key(),
                Some((PACKAGE.to_string(), KEY.to_string()))
            );
            shown
        });
        assert_eq!(
            (shown["state"].as_str(), shown["key"].as_str()),
            (Some("paid"), Some(KEY))
        );
        // Asked about later: no key is asked for by itself, since that
        // would replace one somebody may hold.
        let shown = with(
            "paid-later",
            vec![ok(200, terms()), ok(200, paid.clone())],
            |shop, _| shop.order(ORDER, false).unwrap(),
        );
        assert_eq!(shown["key_not_kept"], true);
        // Added to a package: no key of its own.
        let mut added = paid;
        added["added"] = json!(true);
        let shown = with(
            "paid-added",
            vec![ok(200, terms()), ok(200, added)],
            |shop, _| shop.order(ORDER, true).unwrap(),
        );
        assert!(shown.get("key").is_none() && shown.get("key_not_kept").is_none());
    }

    #[test]
    fn a_waiting_order_is_read_again_against_the_price_it_was_made_for() {
        with(
            "again",
            vec![
                ok(200, terms()),
                ok(201, invoice_order(1500, "lnbc15u1pzzzzz")),
            ],
            |shop, _| {
                shop.buy("1gb", "bolt11", None, false, GB).unwrap();
            },
        );
        // The same directory: the order is kept, at 1500 sat.
        let mut onchain_now = invoice_order(1500, "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh");
        onchain_now["method"] = json!("onchain");
        let mut another = invoice_order(1500, "lnbc15u1pzzzzz");
        another["order"] = json!("o0000000000000001");
        let mut odd_state = invoice_order(1500, "lnbc16u1pzzzzz");
        odd_state["state"] = json!("waiting ");
        let mut no_end = invoice_order(1500, "lnbc15u1pzzzzz");
        no_end.as_object_mut().unwrap().remove("expires");
        let exit = Exit::new(vec![
            ok(200, terms()),
            ok(200, invoice_order(1500, "lnbc16u1pzzzzz")),
            // Paid now another way than it was ordered.
            ok(200, terms()),
            ok(200, onchain_now),
            // About another order than the one asked about.
            ok(200, terms()),
            ok(200, another),
            // A state that is one only once it is tidied.
            ok(200, terms()),
            ok(200, odd_state),
            // No end.
            ok(200, terms()),
            ok(200, no_end),
        ]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let kept_dir =
            std::env::temp_dir().join(format!("fips2go-shop-{}-again", std::process::id()));
        let shop = Shop {
            ask: &ask,
            npub: NPUB,
            kept: Kept::at(&kept_dir, NPUB),
            now: NOW,
            pace: Duration::ZERO,
            exit: None,
            certificates: &no_relays,
        };
        let stop = shop.order(ORDER, true).unwrap_err();
        assert!(stop.said.contains("asks for 1600 sat"), "{}", stop.said);
        let stop = shop.order(ORDER, true).unwrap_err();
        assert!(stop.said.contains("paid another way"), "{}", stop.said);
        let stop = shop.order(ORDER, true).unwrap_err();
        assert!(stop.said.contains("another order"), "{}", stop.said);
        let stop = shop.order(ORDER, true).unwrap_err();
        assert!(
            stop.said.contains("state this app does not know"),
            "{}",
            stop.said
        );
        let stop = shop.order(ORDER, true).unwrap_err();
        assert!(stop.said.contains("has no end"), "{}", stop.said);
        assert!(exit.answers.borrow().is_empty());
        assert!(!is_order_id("../x") && is_order_id(ORDER));
        let stop = shop.order("../x", true).unwrap_err();
        assert_eq!(stop.said, "no order's name");
        let stop = shop.new_key("../package").unwrap_err();
        assert_eq!(stop.said, "no order's name");
    }

    #[test]
    fn a_package_is_managed_by_its_key() {
        let view = json!({
            "id": PACKAGE, "standing": "live", "bytes_left": 750_000_000, "until": NOW + 86400,
            "members": [{ "address": "fd99::2", "name": "npub1me\u{202e}" }], "you": true,
        });
        let none = with("package-none", vec![], |shop, _| {
            shop.package(None).unwrap_err()
        });
        assert!(none.said.contains("no key"));
        let dir_name = "package";
        with(
            dir_name,
            vec![
                ok(200, view.clone()),
                ok(200, terms()),
                ok(200, view.clone()),
                ok(200, json!({ "left": PACKAGE })),
            ],
            |shop, exit| {
                shop.kept.keep_key(PACKAGE, KEY).unwrap();
                let shown = shop.package(None).unwrap();
                assert_eq!(shown["members"][0]["name"], "npub1me");
                shop.join().unwrap();
                assert_eq!(shop.leave().unwrap()["left"], PACKAGE);
                let asked = exit.asked.borrow();
                assert_eq!(asked[0].2, Some(json!({ "key": KEY })));
                assert_eq!(
                    (asked[2].1.as_str(), asked[2].2.clone()),
                    (
                        "/v1/package/members",
                        Some(json!({ "key": KEY, "add": ["fd99::2"] }))
                    )
                );
                assert_eq!(asked[3].1, "/v1/leave");
            },
        );
        let too_many: Vec<String> = (0..MEMBERS + 1).map(|n| format!("fd00::{n}")).collect();
        let stop = with("package-many", vec![], |shop, _| {
            shop.kept.keep_key(PACKAGE, KEY).unwrap();
            shop.package(Some(&json!({ "remove": too_many })))
                .unwrap_err()
        });
        assert!(stop.said.contains("members"));
    }

    #[test]
    fn what_is_kept_is_read_again_and_bounded() {
        let dir = dir("kept");
        let kept = Kept::at(&dir, NPUB);
        assert_eq!((kept.key(), kept.order(ORDER)), (None, None));
        kept.keep_key(PACKAGE, KEY).unwrap();
        for n in 0..30 {
            kept.keep_order(&format!("o{n:016x}"), "bolt11", "1gb", 1500, NOW + n)
                .unwrap();
        }
        let again = Kept::at(&dir, NPUB);
        assert_eq!(again.key(), Some((PACKAGE.to_string(), KEY.to_string())));
        assert_eq!(again.read()["orders"].as_array().unwrap().len(), ORDERS);
        // A file that is not this app's JSON is read as nothing.
        std::fs::write(dir.join(format!("{NPUB}.json")), "not json").unwrap();
        assert_eq!(Kept::at(&dir, NPUB).key(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A package's name is shown as it is or not at all, and the first of
    /// a name only: the price shown is the price the order is held to.
    #[test]
    fn a_package_shown_is_the_package_bought() {
        let mut t = terms();
        t["packages"] = json!([
            { "id": "1gb", "bytes": 1_000_000_000, "sat": 15000, "days": 30 },
            { "id": "1gb", "bytes": 1_000_000_000, "sat": 1500, "days": 30 },
            { "id": "big\u{200b}", "bytes": 1_000_000_000, "sat": 1, "days": 30 },
            { "id": "small", "bytes": 10_000_000, "sat": 64, "days": 1 },
        ]);
        let shown = with("dup", vec![ok(200, t)], |shop, _| {
            shop.terms(&|| None).unwrap()
        });
        let ids: Vec<(&str, u64)> = shown["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["id"].as_str().unwrap(), p["sat"].as_u64().unwrap()))
            .collect();
        assert_eq!(ids, [("1gb", 15000), ("small", 64)]);
    }

    /// An address goes into its code as it is: a legacy one is
    /// case-sensitive. An invoice goes in capitals.
    #[test]
    fn an_address_is_coded_as_it_is_written() {
        let mut onchain = invoice_order(1500, "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy");
        onchain["method"] = json!("onchain");
        let shown = with(
            "legacy",
            vec![ok(200, terms()), ok(201, onchain)],
            |shop, _| shop.buy("1gb", "onchain", None, false, GB).unwrap(),
        );
        assert_eq!(
            shown["link"],
            "bitcoin:3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy?amount=0.00001500"
        );
        let coded = qr("bitcoin:3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy?amount=0.00001500").unwrap();
        assert_eq!(shown["qr"], coded);
        let shown = with(
            "upper",
            vec![
                ok(200, terms()),
                ok(201, invoice_order(1500, "lnbc15u1pzzzzz")),
            ],
            |shop, _| shop.buy("1gb", "bolt11", None, false, GB).unwrap(),
        );
        assert_eq!(shown["qr"], qr("LIGHTNING:LNBC15U1PZZZZZ").unwrap());
    }

    /// Two calls at once that would both ask for the key of one paid order:
    /// it is asked for once.
    #[test]
    fn a_key_is_asked_for_once_by_calls_at_once() {
        let paid = json!({
            "order": ORDER, "state": "paid", "method": "bolt11", "offer": "1gb", "bytes": 1_000_000_000,
            "days": 30, "sat": 1500, "paid_sat": 1500, "added": false, "package": { "id": PACKAGE },
            "expires": NOW + 600,
        });
        let dir = dir("once");
        let keys = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let ask =
                        |method: &str, path: &str, _: Option<&Value>| -> Result<Answer, Failed> {
                            Ok(match (method, path) {
                                ("GET", "/v1/terms") => Answer {
                                    status: 200,
                                    body: terms(),
                                },
                                ("GET", _) => Answer {
                                    status: 200,
                                    body: paid.clone(),
                                },
                                _ => {
                                    keys.fetch_add(1, Ordering::SeqCst);
                                    std::thread::sleep(Duration::from_millis(50));
                                    Answer {
                                        status: 200,
                                        body: json!({ "package": { "id": PACKAGE }, "key": KEY }),
                                    }
                                }
                            })
                        };
                    let shop = Shop {
                        ask: &ask,
                        npub: NPUB,
                        kept: Kept::at(&dir, NPUB),
                        now: NOW,
                        pace: Duration::ZERO,
                        exit: None,
                        certificates: &no_relays,
                    };
                    shop.order(ORDER, true).unwrap();
                });
            }
        });
        assert_eq!(keys.load(Ordering::SeqCst), 1);
        assert_eq!(
            Kept::at(&dir, NPUB).key(),
            Some((PACKAGE.to_string(), KEY.to_string()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The exit's count beside this phone's: from where it began, and begun
    /// again where they can no longer be compared.
    #[test]
    fn the_exits_count_is_put_beside_this_phones() {
        let mut meters = Vec::new();
        let m =
            |meters: &mut Vec<(String, Meter)>,
             package: &str,
             left: u64,
             counted: u64,
             since: u64,
             now: u64| { meter(meters, NPUB, package, left, counted, since, now) };
        let first = m(&mut meters, PACKAGE, 10_000_000, 500, 100, NOW);
        assert_eq!(
            first,
            json!({ "since": NOW, "exit_used": 0, "phone_counted": 0 })
        );
        let later = m(&mut meters, PACKAGE, 9_000_000, 1_000_400, 100, NOW + 60);
        assert_eq!(
            later,
            json!({ "since": NOW, "exit_used": 1_000_000, "phone_counted": 999_900 })
        );
        // Topped up: more left than before. Begun again.
        let topped = m(&mut meters, PACKAGE, 19_000_000, 1_000_400, 100, NOW + 120);
        assert_eq!(
            topped,
            json!({ "since": NOW + 120, "exit_used": 0, "phone_counted": 0 })
        );
        // This phone's count begun again (a restart): begun again.
        let restarted = m(&mut meters, PACKAGE, 18_000_000, 10, 200, NOW + 180);
        assert_eq!(restarted["since"], NOW + 180);
        // Another package: begun again; another exit has its own.
        assert_eq!(
            m(&mut meters, "p00000000000000aa", 5, 20, 200, NOW + 240)["since"],
            NOW + 240
        );
        assert_eq!(
            meter(&mut meters, "npub1other", PACKAGE, 5, 20, 200, NOW + 300)["since"],
            NOW + 300
        );
        assert_eq!(meters.len(), 2);
        // In the terms, where this exit is the one counted for.
        let mut t = terms();
        t["you"]["package"] =
            json!({ "id": PACKAGE, "standing": "live", "bytes_left": 7, "members": 1 });
        let shown = with("meter", vec![ok(200, t.clone())], |shop, _| {
            shop.terms(&|| Some((42, 7))).unwrap()
        });
        assert_eq!(shown["meter"]["exit_used"], 0);
        let shown = with("meter-none", vec![ok(200, t)], |shop, _| {
            shop.terms(&|| None).unwrap()
        });
        assert!(shown["meter"].is_null());
        // A purchase here begins it again, though less may be left than at
        // its start: what was bought is not taken for what was not used.
        meter(
            &mut METERS.lock().unwrap(),
            "npub1topped",
            PACKAGE,
            100,
            0,
            1,
            NOW,
        );
        let bought = json!({ "order": ORDER, "paid_sat": 64, "fee_sat": 0, "added": true, "again": false, "package": { "id": PACKAGE } });
        let exit = Exit::new(vec![]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shop = Shop {
            ask: &ask,
            npub: "npub1topped",
            kept: Kept::at(&dir("topped"), "npub1topped"),
            now: NOW,
            pace: Duration::ZERO,
            exit: None,
            certificates: &no_relays,
        };
        shop.bought(&bought);
        assert!(
            !METERS
                .lock()
                .unwrap()
                .iter()
                .any(|(n, _)| n == "npub1topped")
        );
    }


    // ---- tokens at purchase ----------------------------------------------------

    use crate::tokens::tests::{certificate, certificate_event, key_of, pairs, signatures_for};

    /// The terms of an exit that signs tokens with the keys of
    /// `crate::tokens::tests::certificate` this period.
    pub(crate) fn terms_with_tokens() -> Value {
        let mut terms = terms();
        let period = proto::tokens::period_of(NOW);
        terms["tokens"] = json!({ "period": period, "keys": certificate(period).key_set() });
        terms
    }

    /// The relays of an exit that signs tokens: its certificate of this
    /// period.
    pub(crate) fn relays_with_tokens() -> Vec<Value> {
        vec![certificate_event(7, proto::tokens::period_of(NOW))]
    }

    /// As [`with`], keeping what is kept in `dir`, at the exit whose key is
    /// `key_of(7)`, whose relays give `relays`, `answered` of them having
    /// answered.
    pub(crate) fn shop_at<T>(
        dir: &Path,
        ask: &Ask,
        relays: Vec<Value>,
        answered: usize,
        run: impl FnOnce(&Shop) -> T,
    ) -> T {
        let certificates = move |_: u64| (relays.clone(), answered, 1);
        let shop = Shop {
            ask,
            npub: NPUB,
            kept: Kept::at(dir, NPUB),
            now: NOW,
            pace: Duration::ZERO,
            exit: Some(key_of(7)),
            certificates: &certificates,
        };
        run(&shop)
    }

    /// What the exit signs for an order's `tokens`, for a price of `sat`:
    /// each blinded message with the key of its denomination.
    pub(crate) fn signed_for(tokens: &Value, sat: u64) -> Value {
        let blinded = tokens["blinded"].as_array().unwrap();
        let denominations = proto::tokens::split(sat);
        assert_eq!(blinded.len(), denominations.len());
        blinded
            .iter()
            .zip(denominations)
            .map(|(blinded, sat)| {
                let at = proto::tokens::DENOMINATIONS.iter().position(|d| *d == sat).unwrap();
                let blinded = proto::tokens::from_base64(blinded.as_str().unwrap()).unwrap();
                json!(proto::tokens::base64(&proto::tokens::sign(&pairs()[at].sk, &blinded).unwrap()))
            })
            .collect()
    }

    fn paid_order(tokens: Value) -> Value {
        json!({
            "order": ORDER, "state": "paid", "method": "bolt11", "offer": "1gb", "bytes": 1_000_000_000,
            "days": 30, "sat": 1500, "paid_sat": 1500, "added": true, "package": { "id": PACKAGE },
            "tokens": tokens,
        })
    }

    #[test]
    fn a_purchase_by_invoice_asks_for_tokens_and_has_them_once_it_is_paid() {
        let at = dir("tokens-invoice");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shown = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| shop.buy("1gb", "bolt11", None, false, GB));
        let shown = shown.unwrap();
        let sent = exit.asked.borrow()[1].2.clone().unwrap();
        // 1000 and five of 100: the fewest tokens, of the key set named.
        let period = proto::tokens::period_of(NOW);
        assert_eq!(sent["tokens"]["keys"], certificate(period).key_set());
        assert_eq!(sent["tokens"]["blinded"].as_array().unwrap().len(), 6);
        assert_eq!(shown["tokens"], json!({ "state": "asked" }));
        // Kept before it was sent, and named by its order once it was made.
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["order"], ORDER);
        assert!(crate::tokens::waits(&kept[0]));
        assert_eq!(crate::tokens::asked_again(&kept[0]), Some(sent["tokens"].clone()));
        // Paid, and not signed yet: asked again, as the app waited.
        let signatures = signatures_for(&kept[0]);
        let exit = Exit::new(vec![
            ok(200, terms_with_tokens()),
            ok(200, paid_order(Value::Null)),
            ok(200, paid_order(signatures)),
        ]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shown = shop_at(&at, &ask, vec![], 0, |shop| shop.order(ORDER, true)).unwrap();
        assert_eq!(
            exit.paths(),
            ["GET /v1/terms".to_string(), format!("GET /v1/orders/{ORDER}"), format!("GET /v1/orders/{ORDER}")]
        );
        assert_eq!(shown["tokens"], json!({ "state": "given", "count": 6, "sat": 1500 }));
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!((&kept[0]["package"], kept[0]["tokens"].as_array().unwrap().len()), (&json!(PACKAGE), 6));
        assert_eq!(crate::tokens::counted(&kept, NOW), (1, 0));
        // Looked at again later: the same, and nothing more asked of the exit.
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(200, paid_order(Value::Null))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shown = shop_at(&at, &ask, vec![], 0, |shop| shop.order(ORDER, false)).unwrap();
        assert_eq!(shown["tokens"]["state"], "given");
        assert!(exit.answers.borrow().is_empty());
    }

    #[test]
    fn tokens_not_signed_in_time_are_asked_for_when_the_terms_are_read_again() {
        let at = dir("tokens-later");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, relays_with_tokens(), 1, |shop| shop.buy("1gb", "bolt11", None, false, GB)).unwrap();
        let signatures = signatures_for(&Kept::at(&at, NPUB).reports()[0]);
        // Paid, and not signed in the looks the screen waits for.
        let exit = Exit::new(vec![
            ok(200, terms_with_tokens()),
            ok(200, paid_order(Value::Null)),
            ok(200, paid_order(Value::Null)),
            ok(200, paid_order(Value::Null)),
            ok(200, paid_order(Value::Null)),
        ]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let shown = shop_at(&at, &ask, vec![], 0, |shop| shop.order(ORDER, true)).unwrap();
        assert_eq!(shown["tokens"], json!({ "state": "waiting" }));
        // The terms read again, as the screen does next: the order is asked
        // about, and its tokens are had.
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(200, paid_order(signatures))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
        assert_eq!(exit.paths(), ["GET /v1/terms".to_string(), format!("GET /v1/orders/{ORDER}")]);
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!(kept[0]["tokens"].as_array().map(Vec::len), Some(6));
        assert_eq!(crate::tokens::counted(&kept, NOW), (1, 0));
        // Had: not asked about again.
        let exit = Exit::new(vec![ok(200, terms_with_tokens())]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
        assert_eq!(exit.paths(), ["GET /v1/terms"]);
        // An order that ended unpaid once the screen was closed: what was
        // kept for it goes when the terms are read; one not paid yet stays.
        let at = dir("tokens-later-expired");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, relays_with_tokens(), 1, |shop| shop.buy("1gb", "bolt11", None, false, GB)).unwrap();
        let mut expired = invoice_order(1500, "lnbc15u1pzzzzz");
        expired["state"] = json!("expired");
        for (answer, left) in [(invoice_order(1500, "lnbc15u1pzzzzz"), 1), (expired, 0)] {
            let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(200, answer)]);
            let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
            shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
            assert_eq!(Kept::at(&at, NPUB).reports().len(), left);
        }
        // Bought without tokens, and paid once the screen was closed: it
        // counts as a purchase without tokens once the terms are read.
        let at = dir("tokens-later-without");
        let exit = Exit::new(vec![ok(200, terms()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 1, |shop| shop.buy("1gb", "bolt11", None, false, GB)).unwrap();
        assert_eq!(crate::tokens::counted(&Kept::at(&at, NPUB).reports(), NOW), (0, 0));
        let mut paid = paid_order(Value::Null);
        paid.as_object_mut().unwrap().remove("tokens");
        let exit = Exit::new(vec![ok(200, terms()), ok(200, paid)]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!((&kept[0]["package"], crate::tokens::counted(&kept, NOW)), (&json!(PACKAGE), (0, 1)));
        // Had: not asked about again.
        let exit = Exit::new(vec![ok(200, terms())]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
        // One the exit no longer knows: dropped.
        let at = dir("tokens-later-unknown");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, relays_with_tokens(), 1, |shop| shop.buy("1gb", "bolt11", None, false, GB)).unwrap();
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(404, json!({ "error": "no such order" }))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.terms(&|| None)).unwrap();
        assert!(Kept::at(&at, NPUB).reports().is_empty());
    }

    /// A token sent with its DLEQ proofs, as an app up to 0.22.0 did, whose
    /// answer was lost, and sent again without them: the same purchase, with
    /// the blinded messages it first asked with.
    #[cfg(feature = "wallet")]
    #[test]
    fn a_token_sent_again_without_its_proofs_is_the_same_purchase() {
        use cdk::nuts::{CurrencyUnit, Id, Proof, ProofDleq, SecretKey, Token};
        let factor = SecretKey::generate();
        let mut coin = Proof::new(
            1500.into(),
            "009a1f293253e41e".parse::<Id>().unwrap(),
            cdk::secret::Secret::generate(),
            factor.public_key(),
        );
        coin.dleq = Some(ProofDleq::new(factor.clone(), factor.clone(), factor.clone()));
        let mint = "https://mint.example".parse().unwrap();
        let full = Token::new(mint, vec![coin], None, CurrencyUnit::Sat).to_string();
        let bare = crate::wallet::bare_text(&full);
        assert!(bare.len() < full.len());

        let at = dir("tokens-renamed");
        let lost = std::cell::RefCell::new(None);
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, terms_with_tokens()),
            ("POST", "/v1/orders") => {
                *lost.borrow_mut() = b.cloned();
                Err(Failed::NotKnown("no answer".into()))
            }
            _ => panic!("asked {m} {p}"),
        };
        let stop = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some(&full), false, GB).unwrap_err()
        });
        assert!(stop.waiting, "{stop:?}");
        let first = lost.into_inner().unwrap();
        // Pasted, it goes without them too.
        assert_eq!(first["token"], bare);
        assert_eq!(Kept::at(&at, NPUB).reports()[0]["token"], crate::tokens::token_id(&full));

        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, terms_with_tokens()),
            ("POST", "/v1/orders") => {
                assert_eq!(b.unwrap()["tokens"], first["tokens"], "what it asked first");
                ok(
                    200,
                    json!({
                        "order": ORDER, "paid_sat": 1500, "again": true, "package": { "id": PACKAGE },
                        "tokens": signed_for(&first["tokens"], 1500),
                    }),
                )
            }
            _ => panic!("asked {m} {p}"),
        };
        let shown = shop_at(&at, &ask, vec![], 0, |shop| {
            shop.renamed(&crate::tokens::token_id(&full), &bare);
            shop.buy("1gb", "cashu", Some(&bare), false, Shown::Again).unwrap()
        });
        assert_eq!(shown["tokens"]["state"], "given", "{shown}");
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!((kept.len(), &kept[0]["order"]), (1, &json!(ORDER)));
    }

    #[test]
    fn a_purchase_by_token_has_its_tokens_with_the_answer() {
        let at = dir("tokens-token");
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, terms_with_tokens()),
            ("POST", "/v1/orders") => ok(
                200,
                json!({
                    "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": false,
                    "package": { "id": PACKAGE }, "key": KEY,
                    "tokens": signed_for(&b.unwrap()["tokens"], 1500),
                }),
            ),
            _ => panic!("asked {m} {p}"),
        };
        let shown = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
        });
        let shown = shown.unwrap();
        assert_eq!(shown["tokens"], json!({ "state": "given", "count": 6, "sat": 1500 }));
        let kept = Kept::at(&at, NPUB).reports();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["token"], crate::tokens::token_id("cashuBexample"));
        assert_eq!((&kept[0]["order"], &kept[0]["package"]), (&json!(ORDER), &json!(PACKAGE)));
        // The same token again sends nothing new: it was answered.
        let sent = std::cell::RefCell::new(None);
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, terms_with_tokens()),
            ("POST", "/v1/orders") => {
                *sent.borrow_mut() = b.cloned();
                ok(200, json!({ "order": ORDER, "paid_sat": 1500, "again": true, "package": { "id": PACKAGE } }))
            }
            _ => panic!("asked {m} {p}"),
        };
        let shown = shop_at(&at, &ask, vec![], 0, |shop| shop.buy("1gb", "cashu", Some("cashuBexample"), false, Shown::Again));
        assert_eq!(shown.unwrap()["tokens"]["state"], "given");
        assert!(sent.borrow().as_ref().unwrap().get("tokens").is_none());
        assert_eq!(Kept::at(&at, NPUB).reports().len(), 1);
    }

    #[test]
    fn what_is_kept_for_tokens_goes_where_the_token_is_untouched() {
        // The tokens refused: the token is untouched, and the same again
        // asks for new ones.
        let at = dir("tokens-refused");
        let exit = Exit::new(vec![
            ok(200, terms_with_tokens()),
            ok(409, json!({ "error": "not the token keys of this period", "code": "token-keys" })),
        ]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let stop = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
        })
        .unwrap_err();
        assert!(stop.said.contains("untouched") && !stop.waiting, "{}", stop.said);
        assert!(Kept::at(&at, NPUB).reports().is_empty());
        // Nothing sent at all.
        let at = dir("tokens-not-sent");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), Err(Failed::NotSent("no route".into()))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
        })
        .unwrap_err();
        assert!(Kept::at(&at, NPUB).reports().is_empty());
        // Not known what became of it: kept, for the same token again.
        let at = dir("tokens-not-known");
        let lost = || Err(Failed::NotKnown("timed out".into()));
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), lost(), lost(), lost(), lost()]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let stop = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, GB)
        })
        .unwrap_err();
        assert!(stop.waiting);
        assert!(crate::tokens::waits(&Kept::at(&at, NPUB).reports()[0]));
        // Sent again, as the wallet does, once the period's keys changed:
        // its tokens refused, the token untouched, and what was kept goes.
        let exit = Exit::new(vec![
            ok(200, terms_with_tokens()),
            ok(409, json!({ "error": "not the token keys of this period", "code": "token-keys" })),
        ]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        let stop = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, Shown::Again)
        })
        .unwrap_err();
        assert!(stop.said.contains("the same again asks for new tokens"), "{}", stop.said);
        assert!(Kept::at(&at, NPUB).reports().is_empty());
        // And sent again: it asks for new ones, at the package's price in
        // the terms, as it said.
        let ask = |m: &str, p: &str, b: Option<&Value>| match (m, p) {
            ("GET", "/v1/terms") => ok(200, terms_with_tokens()),
            ("POST", "/v1/orders") => ok(
                200,
                json!({
                    "order": ORDER, "paid_sat": 1500, "fee_sat": 0, "added": false, "again": false,
                    "package": { "id": PACKAGE }, "key": KEY,
                    "tokens": signed_for(&b.unwrap()["tokens"], 1500),
                }),
            ),
            _ => panic!("asked {m} {p}"),
        };
        let shown = shop_at(&at, &ask, relays_with_tokens(), 1, |shop| {
            shop.buy("1gb", "cashu", Some("cashuBexample"), false, Shown::Again)
        })
        .unwrap();
        assert_eq!(shown["tokens"], json!({ "state": "given", "count": 6, "sat": 1500 }));
        // An order that ended unpaid: what was kept for it goes.
        let at = dir("tokens-expired");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, relays_with_tokens(), 1, |shop| shop.buy("1gb", "bolt11", None, false, GB)).unwrap();
        assert_eq!(Kept::at(&at, NPUB).reports().len(), 1);
        let mut expired = invoice_order(1500, "lnbc15u1pzzzzz");
        expired["state"] = json!("expired");
        let exit = Exit::new(vec![ok(200, terms_with_tokens()), ok(200, expired)]);
        let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
        shop_at(&at, &ask, vec![], 0, |shop| shop.order(ORDER, false)).unwrap();
        assert!(Kept::at(&at, NPUB).reports().is_empty());
    }

    #[test]
    fn a_purchase_without_tokens_says_why_and_whose_doing_that_is() {
        // The exit's certificate, changed after it was signed: no
        // certificate of the exit's at all.
        let mut forged = certificate_event(7, proto::tokens::period_of(NOW));
        forged["tags"][0][1] = json!("changed");
        let mut named_other = terms_with_tokens();
        named_other["tokens"]["keys"] = json!("ab".repeat(32));
        for (case, terms, relays, answered, why, by_exit) in [
            ("names none", terms(), vec![], 1, "the exit gives no tokens", true),
            ("other keys", named_other, relays_with_tokens(), 1, "the exit's token keys are not those on the relays", true),
            ("no relay has it", terms_with_tokens(), vec![forged], 1, "no relay has the exit's certificate", true),
            ("no relay answered", terms_with_tokens(), vec![], 0, "no relay has the exit's certificate", false),
        ] {
            let at = dir(&format!("tokens-without-{}", case.replace(' ', "-")));
            let exit = Exit::new(vec![ok(200, terms), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))]);
            let ask = |m: &str, p: &str, b: Option<&Value>| exit.ask(m, p, b);
            let shown = shop_at(&at, &ask, relays, answered, |shop| shop.buy("1gb", "bolt11", None, false, GB));
            let shown = shown.unwrap();
            assert!(exit.asked.borrow()[1].2.as_ref().unwrap().get("tokens").is_none(), "{case}");
            assert_eq!(shown["tokens"]["state"], "none", "{case}");
            assert!(shown["tokens"]["why"].as_str().unwrap().starts_with(why), "{case}: {}", shown["tokens"]);
            assert_eq!(shown["tokens"]["by_exit"], by_exit, "{case}");
            let kept = Kept::at(&at, NPUB).reports();
            assert_eq!((kept.len(), &kept[0]["order"]), (1, &json!(ORDER)), "{case}");
        }
        // An exit with no key read from its npub asks for none, and keeps
        // nothing.
        let shown = with("tokens-no-key", vec![ok(200, terms_with_tokens()), ok(201, invoice_order(1500, "lnbc15u1pzzzzz"))], |shop, _| {
            shop.buy("1gb", "bolt11", None, false, GB).unwrap()
        });
        assert!(shown.get("tokens").is_none());
    }
}
