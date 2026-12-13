use super::*;
use crate::tokens::tests::{certificate_event, key_of, keys_of, pairs};
use proto::report::{Problem, Token};
use std::net::TcpListener;
use std::sync::Mutex;
use tungstenite::Message as Ws;

const DAY: u64 = 86_400;
/// The paid exit's secret, the open one's, and the user's.
const PAID: u8 = 7;
const OPEN: u8 = 8;
const USER: u8 = 30;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fips-android-others-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An event of `kind` with `tags`, dated `created_at` and saying
/// `content`, signed by the key whose secret is 32 bytes of `secret`, as a
/// relay gives it.
fn signed_as(secret: u8, kind: u16, created_at: u64, tags: &[Vec<String>], content: &str) -> Value {
    let tags: Vec<Tag> = tags.iter().map(|tag| Tag::parse(tag.clone()).unwrap()).collect();
    let event = EventBuilder::new(Kind::from(kind), content)
        .tags(tags)
        .custom_created_at(Timestamp::from(created_at))
        .sign_with_keys(&keys_of(secret))
        .unwrap();
    serde_json::from_str(&event.as_json()).unwrap()
}

/// Whether `filter` asks for `event`, as NIP-01 reads a filter.
fn matches(filter: &Value, event: &Value) -> bool {
    filter.as_object().unwrap().iter().all(|(key, value)| match key.as_str() {
        "kinds" => value.as_array().unwrap().contains(&event["kind"]),
        "authors" => value.as_array().unwrap().contains(&event["pubkey"]),
        "since" => event["created_at"].as_u64() >= value.as_u64(),
        "until" => event["created_at"].as_u64() <= value.as_u64(),
        "limit" => true,
        tag if tag.starts_with('#') => event["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t[0] == tag[1..] && value.as_array().unwrap().contains(&t[1])),
        _ => false,
    })
}

/// A relay on 127.0.0.1 that keeps `kept` and answers each question as
/// NIP-01 says, newest first and as many as asked for, then EOSE; but a
/// question for the kind `refuses` names is refused (CLOSED). Its URL, and
/// each question it was asked: its filter.
fn keeping(kept: Vec<Value>, refuses: Option<u16>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (kept, questions) = (Arc::new(kept), asked.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let (kept, questions) = (kept.clone(), questions.clone());
            std::thread::spawn(move || {
                let Ok(mut socket) = tungstenite::accept(stream) else { return };
                while let Ok(message) = socket.read() {
                    let Ws::Text(text) = message else { continue };
                    let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                    if message[0] != "REQ" {
                        continue;
                    }
                    let (id, filter) = (message[1].clone(), message[2].clone());
                    questions.lock().unwrap().push(filter.clone());
                    if refuses.is_some_and(|kind| filter["kinds"].as_array().unwrap().contains(&json!(kind))) {
                        let _ = socket.send(Ws::text(json!(["CLOSED", id, "blocked: not here"]).to_string()));
                        continue;
                    }
                    let mut given: Vec<&Value> = kept.iter().filter(|event| matches(&filter, event)).collect();
                    given.sort_by_key(|event| std::cmp::Reverse(event["created_at"].as_u64()));
                    let limit = filter["limit"].as_u64().map_or(usize::MAX, |limit| limit as usize);
                    for event in given.into_iter().take(limit) {
                        let _ = socket.send(Ws::text(json!(["EVENT", id, event]).to_string()));
                    }
                    let _ = socket.send(Ws::text(json!(["EOSE", id]).to_string()));
                }
            });
        }
    });
    (url, asked)
}

/// A token of the exit's key `pair` (one of [`pairs`]) for the report key
/// whose secret is `reporter`: blinded, signed and made whole as a purchase
/// makes one.
fn token(exit: &[u8; 32], reporter: u8, pair: usize, nonce: u8) -> Token {
    let nonce = [nonce; 32];
    let message = tokens::message(exit, &key_of(reporter), &nonce);
    let key = &pairs()[pair];
    let blinded = tokens::blind(&key.pk, &message).unwrap();
    let signature = tokens::sign(&key.sk, &blinded.blinded).unwrap();
    let signature = tokens::finalize(&key.pk, &blinded.secret, &signature, &message).unwrap();
    Token { key: tokens::key_id(&tokens::key_der(&key.pk)), nonce, signature }
}

/// A report of `exit` by the report key whose secret is `reporter`.
fn report(exit: &[u8; 32], reporter: u8, problem: Problem, tokens: Vec<Token>, created_at: u64) -> Value {
    let report = Report { exit: *exit, problem, tokens };
    signed_as(reporter, KIND, created_at, &report.tags(created_at).unwrap(), "")
}

/// A name, by the key whose secret is `by`, to the report key whose secret
/// is `reporter`, its proof signed by the key whose secret is `signer`.
fn name(by: u8, reporter: u8, signer: u8, exit: &[u8; 32], created_at: u64) -> Value {
    let digest = Message::from_digest(Name::digest(&key_of(by), exit));
    let proof = keys_of(signer).sign_schnorr(&digest).serialize();
    let name = Name { report: key_of(reporter), exit: *exit, proof };
    signed_as(by, KIND, created_at, &name.tags(), "")
}

/// An `.ots` file of `digest`, a path of one append (`0xf0`) or prepend
/// (`0xf1`) of `beside` and one SHA-256 to a Bitcoin attestation of block
/// `height`: the file, as a proof's content, and the message attested.
fn ots(digest: &[u8; 32], (op, beside): (u8, &[u8]), height: u32) -> (String, [u8; 32]) {
    use nostr_sdk::nostr::hashes::{Hash, sha256};
    let mut file = b"\x00OpenTimestamps\x00\x00Proof\x00\xbf\x89\xe2\xe8\x84\xe8\x92\x94\x01\x08".to_vec();
    file.extend(digest);
    file.extend([op, beside.len() as u8]);
    file.extend(beside);
    file.push(0x08);
    let joined = if op == 0xf0 { [&digest[..], beside].concat() } else { [beside, &digest[..]].concat() };
    let message: [u8; 32] = sha256::Hash::hash(&joined).to_byte_array();
    file.extend([0x00, 0x05, 0x88, 0x96, 0x0d, 0x73, 0xd7, 0x19, 0x01]);
    let mut height_bytes = Vec::new();
    let mut left = height;
    loop {
        let low = (left & 0x7f) as u8;
        left >>= 7;
        if left == 0 {
            height_bytes.push(low);
            break;
        }
        height_bytes.push(low | 0x80);
    }
    file.push(height_bytes.len() as u8);
    file.extend(height_bytes);
    (tokens::base64(&file), message)
}

/// A block header holding `message` as its merkle root, of `time`: what
/// the explorers' stand-in gives (the work is theirs to check).
fn header_of(message: &[u8; 32], time: u64) -> [u8; 80] {
    let mut header = [0u8; 80];
    header[36..68].copy_from_slice(message);
    header[68..72].copy_from_slice(&(time as u32).to_le_bytes());
    header
}

fn id_of(event: &Value) -> [u8; 32] {
    EventId::from_hex(event["id"].as_str().unwrap()).unwrap().to_bytes()
}

/// The stamp of the certificate `certificate`, by the exit whose secret is
/// `exit`, in block `height` of `time`, `beside` what it was put with on its
/// way there: the proof's event, and the block's header.
fn stamped(exit: u8, certificate: &Value, beside: (u8, &[u8]), height: u32, time: u64) -> (Value, (u32, [u8; 80])) {
    let id = id_of(certificate);
    let (content, message) = ots(&id, beside, height);
    let proof = signed_as(exit, stamp::KIND, time + 3600, &Proof::tags(&id), &content);
    (proof, (height, header_of(&message, time)))
}

/// What a relay keeps of the paid exit and the open one, at `now`: their
/// certificates of this period and the last, stamped; the paid one's
/// reports and the names put to them. The headers of the blocks.
fn kept_at(now: u64) -> (Vec<Value>, HashMap<u32, [u8; 80]>) {
    let (paid, open) = (key_of(PAID), key_of(OPEN));
    let period = tokens::period_of(now);
    let mut kept = Vec::new();
    let mut headers = HashMap::new();
    let last = certificate_event(PAID, period - 1);
    let this = certificate_event(PAID, period);
    let open_this = certificate_event(OPEN, period);
    // The last period's in a block of its own; this period's of both in
    // one, each put beside the other.
    let (this_id, open_id) = (id_of(&this), id_of(&open_this));
    for (exit, certificate, beside, height, time) in [
        (PAID, &last, (0xf0, &b"beside"[..]), 900_100, tokens::begins(period - 1) + 2 * DAY),
        (PAID, &this, (0xf0, &open_id[..]), 900_200, now - 7200),
        (OPEN, &open_this, (0xf1, &this_id[..]), 900_200, now - 7200),
    ] {
        let (proof, (height, header)) = stamped(exit, certificate, beside, height, time);
        kept.extend([certificate.clone(), proof]);
        assert!(headers.insert(height, header).is_none_or(|had| had == header), "one block, one header");
    }
    kept.extend([
        // Counted: 1,100 sat and 10 sat.
        report(&paid, 41, Problem::NotServed, vec![token(&paid, 41, 2, 1), token(&paid, 41, 3, 2)], now - DAY),
        report(&paid, 42, Problem::Unreachable, vec![token(&paid, 42, 1, 3)], now - 2 * DAY),
        // A forged token: nothing.
        report(
            &paid,
            43,
            Problem::Broken,
            vec![Token { signature: vec![1; tokens::SIZE], ..token(&paid, 43, 0, 4) }],
            now - DAY,
        ),
        // Older than 30 days: not shown.
        report(&paid, 44, Problem::Broken, vec![token(&paid, 44, 4, 5)], now - 31 * DAY),
        // Of the open exit, which is not asked for reports.
        report(&open, 45, Problem::Broken, vec![token(&open, 45, 4, 6)], now - DAY),
        // A name to 41's report by 21, and a later one by 22; one to 42's
        // whose proof another key signed; one to 44's, not shown.
        name(21, 41, 41, &paid, now - 3600),
        name(22, 41, 41, &paid, now - 1800),
        name(23, 42, 43, &paid, now - 3600),
        name(24, 44, 44, &paid, now - 3600),
        // 41's key put 25's name to a report of the open exit: not of this
        // one.
        name(25, 41, 41, &open, now - 3600),
    ]);
    (kept, headers)
}

/// The user's follow list, of `follows` (secrets), dated `created_at`.
fn follow_list(follows: &[u8], created_at: u64) -> Value {
    let tags: Vec<Vec<String>> = follows
        .iter()
        .map(|secret| vec!["p".to_string(), PublicKey::from_slice(&key_of(*secret)).unwrap().to_hex()])
        .collect();
    signed_as(USER, 3, created_at, &tags, "")
}

/// A relay as the search named it, dialled at `dial`.
fn asking(dial: &str, named: &str, public: bool, answered: bool) -> Asking {
    Asking { dial: dial.into(), named: named.into(), public, answered }
}

fn listed(secret: u8, paid: bool, carried_by: &[&str]) -> Listed {
    Listed { key: key_of(secret), paid, carried_by: carried_by.iter().map(|url| url.to_string()).collect() }
}

/// The explorers' stand-in: the blocks of `headers`, each height asked
/// noted in `asked`.
fn explorers(headers: HashMap<u32, [u8; 80]>, asked: Arc<Mutex<Vec<u32>>>) -> HeaderOf {
    Arc::new(move |height| {
        asked.lock().unwrap().push(height);
        Ok(headers.get(&height).copied())
    })
}

fn run(asking: &[Asking], listed: &[Listed], header: Option<HeaderOf>, kept: &Kept, user: Option<u8>, now: u64) -> Others {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let user = user.map(key_of);
    runtime.block_on(others(asking, listed, header, kept, user, now, Duration::from_secs(10)))
}

/// The kinds a relay was asked for.
fn kinds_asked(asked: &Mutex<Vec<Value>>) -> Vec<u64> {
    let mut kinds: Vec<u64> = asked
        .lock()
        .unwrap()
        .iter()
        .flat_map(|filter| filter["kinds"].as_array().unwrap().clone())
        .filter_map(|kind| kind.as_u64())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

const MESH: &str = "ws://npub1relay.fips";
/// Block 900000's header, as both explorers give it.
const BLOCK_900000: &str = "00a0ab20247d4d9f582f9750344cdf62c46d81d046be960340960100000000000000000070f96945530651135839d8adc3f40e595118ec74c7ad81a3d17bb022e554fb0c937f4268743702177ad05f92";

#[test]
fn what_others_can_see_of_the_exits_listed_is_asked_and_read() {
    let now = now();
    let period = tokens::period_of(now);
    let (mut kept, headers) = kept_at(now);
    // A proof of this period's certificate in block 900000, kept here (its
    // header has the work its target asks, as one kept is to): not asked
    // for, and as it does not hold there, it proves nothing.
    let this = certificate_event(PAID, period);
    kept.push(stamped(PAID, &this, (0xf0, &b"elsewhere"[..]), 900_000, now - 3600).0);
    let (url, asked) = keeping(kept, None);
    let relays = [asking(&url, MESH, false, true)];
    let found = [listed(PAID, true, &[MESH]), listed(OPEN, false, &[MESH])];
    let dir = scratch("asked");
    std::fs::write(dir.join("headers"), format!("900000 {BLOCK_900000}\n")).unwrap();
    let state = Kept::at(dir.to_str(), &|_| None);
    let heights_asked = Arc::new(Mutex::new(Vec::new()));
    let others = run(&relays, &found, Some(explorers(headers.clone(), heights_asked.clone())), &state, None, now);
    assert_eq!(others.failed, Vec::<(String, String)>::new(), "nothing failed");
    assert_eq!(others.follows, Follows::NotAsked, "no npub set: nobody is asked whom the user follows");
    assert!(!kinds_asked(&asked).contains(&3));

    let paid = &others.seen[0];
    let summary = paid.reports.as_ref().expect("the relay answered for the reports");
    assert_eq!((summary.count, summary.sat), (2, 1110));
    assert_eq!(summary.by_problem, vec![(Problem::Unreachable, 1), (Problem::NotServed, 1)]);
    assert_eq!(paid.named, vec![(key_of(41), vec![key_of(21), key_of(22)])], "23's proof is another's; 44 does not count");
    assert_eq!(paid.keys, Some(Keys::Given));
    let since = tokens::begins(period - 1) + 2 * DAY;
    assert_eq!(paid.age, Some(Age { since, first: period - 1, certified: 2, periods: 2 }));
    assert_eq!(paid.age_not_shown, None);

    let open = &others.seen[1];
    assert_eq!((&open.reports, open.keys), (&None, None), "an open exit is asked no reports, and has no keys to say");
    assert_eq!(open.age, Some(Age { since: now - 7200, first: period, certified: 1, periods: 1 }));

    // Each block not kept asked once, though two proofs name one; the one
    // a day old kept, the newer not.
    let mut heights = heights_asked.lock().unwrap().clone();
    heights.sort_unstable();
    assert_eq!(heights, vec![900_100, 900_200]);
    let file = std::fs::read_to_string(dir.join("headers")).unwrap();
    let mut kept: Vec<&str> = file.lines().map(|line| line.split(' ').next().unwrap()).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["900000", "900100"]);

    // Its advert from another relay alone, or heard on the local network
    // alone: this relay is asked nothing of it, and nothing of it is said.
    asked.lock().unwrap().clear();
    let elsewhere = [listed(PAID, true, &["wss://elsewhere.example"]), listed(OPEN, false, &[])];
    let others = run(&relays, &elsewhere, None, &state, None, now);
    for seen in &others.seen {
        assert_eq!((&seen.reports, seen.keys, &seen.age), (&None, None, &None));
    }
    assert!(asked.lock().unwrap().is_empty(), "a relay that carried none of them is not asked");

    // With one it carried: only that one is named to it.
    let (paid_hex, open_hex) = (hex_of(&key_of(PAID)), hex_of(&key_of(OPEN)));
    let mixed = [listed(PAID, true, &["wss://elsewhere.example"]), listed(OPEN, false, &[MESH])];
    let others = run(&relays, &mixed, None, &state, None, now);
    assert!(others.seen[1].age_not_shown.is_some(), "the open one is asked: {:?}", others.seen[1]);
    let questions = asked.lock().unwrap().iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    assert!(questions.contains(&open_hex) && !questions.contains(&paid_hex), "{questions}");
}

fn hex_of(key: &[u8; 32]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}


#[test]
fn whom_the_user_follows_is_asked_of_the_public_relays_alone_and_only_where_a_report_is_named() {
    let now = now();
    let (kept, headers) = kept_at(now);
    let (mesh, mesh_asked) = keeping(kept.clone(), None);
    // A public relay that did not answer the search: asked whom the user
    // follows, and nothing else. An older list, and the newest.
    let (public, public_asked) =
        keeping(vec![follow_list(&[21], now - 2 * DAY), follow_list(&[22, 50], now - DAY)], None);
    let relays = [asking(&mesh, MESH, false, true), asking(&public, &public, true, false)];
    let found = [listed(PAID, true, &[MESH]), listed(OPEN, false, &[MESH])];
    let dir = scratch("follows");
    let state = Kept::at(dir.to_str(), &|_| None);
    let header = || Some(explorers(headers.clone(), Arc::new(Mutex::new(Vec::new()))));
    let others = run(&relays, &found, header(), &state, Some(USER), now);
    let follows: HashSet<[u8; 32]> = [key_of(22), key_of(50)].into_iter().collect();
    assert_eq!(others.follows, Follows::Known(follows));
    assert!(!kinds_asked(&mesh_asked).contains(&3), "never a relay on the mesh");
    assert_eq!(kinds_asked(&public_asked), vec![3], "a public relay that did not answer is asked that alone");
    // 41's report is named by 21 and 22: the one the user follows is shown.
    assert_eq!(names_shown(&others.seen[0], &others.follows), vec![(key_of(22), Some(true))]);
    let shown = json_of(&found, &others);
    assert_eq!(shown["follows"], "known");
    assert_eq!(
        shown["exits"][0]["reports"],
        json!({
            "count": 2,
            "sat": 1110,
            "by_problem": [{ "problem": "unreachable", "count": 1 }, { "problem": "not-served", "count": 1 }],
            "named_reports": 1,
            "named": [{ "npub": npub_of(&key_of(22)), "follow": true }],
            "named_more": 0,
        })
    );
    assert_eq!(shown["exits"][0]["npub"], npub_of(&key_of(PAID)));
    assert_eq!(shown["exits"][0]["token_keys"], "given");
    assert_eq!(shown["exits"][0]["age"]["periods"], 2);
    assert_eq!(shown["exits"][0]["age_not_shown"], Value::Null);
    assert_eq!((&shown["exits"][1]["reports"], &shown["exits"][1]["token_keys"]), (&Value::Null, &Value::Null));

    // No list on any public relay: said so.
    let (empty, _) = keeping(Vec::new(), None);
    let relays = [asking(&mesh, MESH, false, true), asking(&empty, &empty, true, false)];
    let others = run(&relays, &found, header(), &state, Some(USER), now);
    assert_eq!(others.follows, Follows::NotHad);
    assert_eq!(names_shown(&others.seen[0], &others.follows), vec![(key_of(21), None)], "the earliest name");
    assert_eq!(json_of(&found, &others)["follows"], "not_had");

    // Nothing named: nobody is asked.
    public_asked.lock().unwrap().clear();
    let open_only = [listed(OPEN, false, &[MESH])];
    let relays = [asking(&mesh, MESH, false, true), asking(&public, &public, true, false)];
    let others = run(&relays, &open_only, header(), &state, Some(USER), now);
    assert_eq!(others.follows, Follows::NotAsked);
    assert!(public_asked.lock().unwrap().is_empty());
}

#[test]
fn a_relay_that_refuses_or_an_explorer_not_asked_shows_nothing_it_cannot_back() {
    let now = now();
    let (kept, headers) = kept_at(now);
    // The relay refuses fips-exit's kind: certificates, reports and names.
    let (url, _) = keeping(kept.clone(), Some(KIND));
    let relays = [asking(&url, MESH, false, true)];
    let found = [listed(PAID, true, &[MESH]), listed(OPEN, false, &[MESH])];
    let dir = scratch("refused");
    let state = Kept::at(dir.to_str(), &|_| None);
    let others = run(&relays, &found, Some(explorers(headers, Arc::new(Mutex::new(Vec::new())))), &state, None, now);
    let paid = &others.seen[0];
    assert_eq!((&paid.reports, paid.keys, paid.age), (&None, None, None), "not answered: not said");
    assert_eq!(others.failed.len(), 1);
    assert_eq!(others.failed[0].0, MESH, "the relay as the search named it");
    assert!(others.failed[0].1.contains("blocked: not here"), "{:?}", others.failed);

    // Without the internet the explorers are not asked, and an age that
    // needs a block not kept is not shown, and says why.
    let (url, _) = keeping(kept, None);
    let relays = [asking(&url, MESH, false, true)];
    let others = run(&relays, &found, None, &state, None, now);
    for seen in &others.seen {
        assert_eq!(seen.age, None);
        assert!(seen.age_not_shown.as_deref().is_some_and(|why| why.contains("internet")), "{seen:?}");
    }
    assert!(others.seen[0].reports.is_some(), "what the relays give is still shown");
}

/// Ask a relay at `url` `filter` page by page, as [`others`] does.
fn paged(url: &str, filter: Filter) -> (Vec<Event>, Option<String>, bool) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut socket = connect(url, MAX_MESSAGE, deadline).await.unwrap();
        pages(&mut socket, &filter, MOST, deadline).await
    })
}

/// An event of kind 1 by key 9 dated `created_at`, expired where asked.
fn dated(created_at: u64, expired: bool, now: u64) -> Value {
    let tags = if expired { vec![vec!["expiration".to_string(), (now - 10).to_string()]] } else { Vec::new() };
    signed_as(9, 1, created_at, &tags, &created_at.to_string())
}

fn ids_holding(events: &[Value]) -> HashSet<String> {
    events
        .iter()
        .filter(|event| event["tags"].as_array().unwrap().is_empty())
        .map(|event| event["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_relay_is_asked_page_by_page_until_a_page_is_short() {
    let now = now();
    // 250 events, one a second, every seventh expired: each counts toward
    // its page, and only those that hold are read.
    let events: Vec<Value> = (0..250u64).map(|i| dated(now - 1000 + i, i % 7 == 3, now)).collect();
    let holding = ids_holding(&events);
    let (url, asked) = keeping(events, None);
    let (given, stopped, full) = paged(&url, Filter::new().kind(Kind::from(1)));
    let ids: HashSet<String> = given.iter().map(|event| event.id.to_hex()).collect();
    assert_eq!((ids, stopped, full), (holding, None, false), "all of them, and that is all");
    let questions = asked.lock().unwrap().clone();
    assert_eq!(questions.len(), 3, "two full pages and a short one: {questions:?}");
    assert!(questions.iter().all(|filter| filter["limit"] == PAGE), "{questions:?}");

    // A full page of expired events, newer than those that hold: they cost
    // nothing to make, and still the older are read, all of them.
    let mut events: Vec<Value> = (0..PAGE as u64).map(|i| dated(now - 100 + i, true, now)).collect();
    events.extend((0..30u64).map(|i| dated(now - 1000 + i, false, now)));
    let holding = ids_holding(&events);
    let (url, _) = keeping(events, None);
    let (given, stopped, full) = paged(&url, Filter::new().kind(Kind::from(1)));
    let ids: HashSet<String> = given.iter().map(|event| event.id.to_hex()).collect();
    assert_eq!((ids, stopped, full), (holding, None, false));

    // A message larger than is taken: the relay is cut short, never read as
    // done.
    let large = signed_as(9, 1, now - 10, &[], &"x".repeat(MAX_MESSAGE));
    let (url, _) = keeping(vec![large, dated(now - 1000, false, now)], None);
    let (given, stopped, full) = paged(&url, Filter::new().kind(Kind::from(1)));
    assert!(given.is_empty() && stopped.is_some() && !full, "{given:?} {stopped:?}");

    // More than a page of one second: it may have more.
    let same: Vec<Value> = (0..130u8).map(|i| signed_as(9, 1, now - 100, &[], &i.to_string())).collect();
    let (url, _) = keeping(same, None);
    let (given, stopped, full) = paged(&url, Filter::new().kind(Kind::from(1)));
    assert_eq!((stopped, full), (None, true));
    assert!(given.len() >= PAGE);

    // Nothing at all: no more.
    let (url, _) = keeping(Vec::new(), None);
    let (given, stopped, full) = paged(&url, Filter::new().kind(Kind::from(1)));
    assert_eq!((given.len(), stopped, full), (0, None, false));
}
