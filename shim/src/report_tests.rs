use super::*;
use crate::shop::tests::{NOW, PACKAGE, dir};
use crate::tokens::tests::{certificate, certificate_event, found, key_of, keys_of, signatures_for, signed_saying};
use std::cell::{Cell, RefCell};
use std::net::{SocketAddr, TcpListener};
use tungstenite::Message as Ws;

const ORDER: &str = "o0123456789abcdef0123456789abcdef";
const OTHER: &str = "o1111111111111111111111111111111";

/// The exit whose key's secret is 32 bytes of 7, and its npub.
fn exit() -> ([u8; 32], String) {
    (key_of(7), keys_of(7).public_key().to_bech32().unwrap())
}

/// A purchase of `sat` at the exit, made at `at` as order `order`, given
/// its tokens: kept in `dir` as the shop keeps one.
fn bought(dir: &Path, sat: u64, at: u64, order: &str) {
    let (key, npub) = exit();
    let (mut entry, _) = tokens::asking(sat, &key, &found(), at).unwrap();
    let signatures = signatures_for(&entry);
    assert!(matches!(tokens::given(&mut entry, Some(&signatures), &key), tokens::Given::Tokens(..)));
    entry["order"] = json!(order);
    entry["package"] = json!(PACKAGE);
    Kept::at(dir, &npub).change_reports(NOW, |reports| reports.push(entry)).unwrap();
}

/// What is kept of the purchase `order` in `dir`.
fn entry_of(dir: &Path, order: &str) -> Value {
    Kept::at(dir, &exit().1).reports().into_iter().find(|entry| entry["order"] == order).unwrap()
}

/// Change what is kept of the purchase `order` in `dir` as `change` does.
fn change(dir: &Path, order: &str, change: impl FnOnce(&mut Value)) {
    Kept::at(dir, &exit().1)
        .change_reports(NOW, |reports| change(reports.iter_mut().find(|entry| entry["order"] == order).unwrap()))
        .unwrap();
}

/// The ids of `events`: the certificate is signed afresh each time it is
/// made in a test, so it is the same event by its id alone.
fn ids(events: &[Value]) -> Vec<Value> {
    events.iter().map(|event| event["id"].clone()).collect()
}

fn tags_of(event: &Value) -> Vec<Vec<String>> {
    serde_json::from_value(event["tags"].clone()).unwrap()
}

#[test]
fn a_report_is_made_of_a_purchases_tokens_and_kept_to_go_out_later() {
    let at = dir("report-make");
    let (key, npub) = exit();
    let today = day_of(NOW);
    bought(&at, 350, NOW - 3 * DAY, ORDER);

    let made = make(&at, &npub, "not-served", today, NOW);
    assert_eq!((&made["problem"], &made["sat"], &made["tokens"]), (&json!("not-served"), &json!(100), &json!(1)), "{made}");
    let entry = entry_of(&at, ORDER);
    let event = Event::from_json(entry["reported"].to_string()).unwrap();
    event.verify().expect("signed");
    assert_eq!((event.pubkey.to_hex(), event.created_at.as_secs()), (entry["report"].as_str().unwrap().into(), today));
    let report = Report::read(&tags_of(&entry["reported"]), today, NOW).expect("a report readers read");
    assert_eq!((report.exit, report.problem, report.tokens.len()), (key, Problem::NotServed, 1));
    assert_eq!(report.weight(&event.pubkey.to_bytes(), &[certificate(700)]), 100);
    let due = made["due"].as_u64().unwrap();
    assert!((NOW + SOONEST..=NOW + LATEST).contains(&due), "{due}");
    assert_eq!(entry["due"], json!(due));

    // Replaced on its day: dated a second after it, and said so.
    let again = make(&at, &npub, "broken", today, NOW);
    assert_eq!(again["created_at"], json!(today + 1));
    assert_eq!(again["replaced"], json!({ "problem": "not-served", "created_at": today }));

    // Its day: not to come, a day's start, not before the purchase.
    for day in [today + DAY, today + 5, today - 4 * DAY] {
        assert_eq!(make(&at, &npub, "broken", day, NOW)["code"], "day", "{day}");
    }

    // Once one is sent, a replacement is dated its day or later, and a
    // second later on its day.
    let sent = today - DAY;
    change(&at, ORDER, |entry| entry["sent_dated"] = json!(sent));
    assert_eq!(make(&at, &npub, "broken", today - 2 * DAY, NOW)["code"], "day");
    assert_eq!(make(&at, &npub, "broken", sent, NOW)["created_at"], json!(sent + 1));

    // What is kept, listed: and the days a report can be of, from the
    // purchase's to today.
    let listed = list(&at, &npub, NOW);
    let purchase = &listed["purchases"][0];
    assert_eq!((&purchase["order"], &purchase["sat"], &purchase["tokens_sat"]), (&json!(ORDER), &json!(350), &json!(350)));
    assert_eq!(
        purchase["reported"],
        json!({ "problem": "broken", "created_at": sent + 1, "sat": 100, "waits": true, "given_up": false, "due": entry_of(&at, ORDER)["due"] })
    );
    assert_eq!(listed["days"], json!([today, today - DAY, today - 2 * DAY, today - 3 * DAY]));
}

#[test]
fn the_day_chooses_the_purchase_and_too_long_ago_is_not_offered() {
    let at = dir("report-day");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 1500, NOW - 5 * DAY, ORDER);
    bought(&at, 120, NOW - DAY, OTHER);
    // The newest bought by the day: tokens worth the largest power of ten
    // not over its price.
    let made = make(&at, &npub, "unreachable", today, NOW);
    assert_eq!((&made["order"], &made["sat"]), (&json!(OTHER), &json!(100)));
    let made = make(&at, &npub, "unreachable", today - 3 * DAY, NOW);
    assert_eq!((&made["order"], &made["sat"]), (&json!(ORDER), &json!(1000)));
    assert_eq!(list(&at, &npub, NOW)["days"].as_array().unwrap().len(), 6);

    // Bought long ago: the days stop where a report would expire before a
    // day after it goes.
    let at = dir("report-long-ago");
    bought(&at, 500, NOW - 89 * DAY, ORDER);
    let days = list(&at, &npub, NOW)["days"].as_array().unwrap().clone();
    let first = days.last().unwrap().as_u64().unwrap();
    assert!(first + LIFETIME > NOW + SENT_WITHIN && first - DAY + LIFETIME <= NOW + SENT_WITHIN, "{first}");
    assert_eq!(make(&at, &npub, "unreachable", first - DAY, NOW)["code"], "day");
    assert_eq!(make(&at, &npub, "unreachable", first, NOW)["created_at"], json!(first));
}

#[test]
fn what_cannot_report_says_why() {
    let at = dir("report-cannot");
    let (key, npub) = exit();
    let today = day_of(NOW);
    assert_eq!(make(&at, &npub, "unreachable", today, NOW)["code"], "no_tokens");
    assert_eq!(list(&at, &npub, NOW), json!({ "purchases": [], "days": [] }));
    let kept = Kept::at(&at, &npub);
    let mut without = tokens::without(500, NOW, "the exit names no token keys", true);
    without["order"] = json!(ORDER);
    kept.change_reports(NOW, |reports| reports.push(without)).unwrap();
    assert_eq!(make(&at, &npub, "unreachable", today, NOW)["code"], "no_tokens");
    let (waiting, _) = tokens::asking(500, &key, &found(), NOW).unwrap();
    kept.change_reports(NOW, |reports| reports.push(waiting)).unwrap();
    assert_eq!(make(&at, &npub, "unreachable", today, NOW)["code"], "not_signed");
    let listed = list(&at, &npub, NOW);
    assert!(listed["purchases"].as_array().unwrap().iter().any(|purchase| purchase["waits"] == true), "{listed}");
    assert_eq!(make(&at, &npub, "slow", today, NOW)["code"], "problem");

    // What names a file is an npub, written as the shop writes it.
    for odd in ["../npub1x", "npub1x", ""] {
        for action in ["list", "make"] {
            let answer = json(action, &json!({ "npub": odd, "problem": "broken", "day": today }), &at, NOW);
            assert_eq!(answer["code"], "npub", "{action} {odd}");
        }
    }
    let written = json("list", &json!({ "npub": format!(" {} ", npub.to_uppercase()) }), &at, NOW);
    assert_eq!(written, list(&at, &npub, NOW));
    assert_eq!(json("drop", &json!({}), &at, NOW)["code"], "action");
    assert_eq!(json("next", &json!({}), &at, NOW), json!({ "next": null }));
}

#[test]
fn what_is_due_goes_out_in_its_order_and_is_kept_sent() {
    let at = dir("report-send");
    let npub = exit().1;
    bought(&at, 350, NOW - DAY, ORDER);
    let made = make(&at, &npub, "unreachable", day_of(NOW), NOW);
    let due = made["due"].as_u64().unwrap();
    let asked = Cell::new(0);
    let refusing = |events: &[Value]| {
        asked.set(asked.get() + 1);
        vec![Ok(events.iter().map(|_| Err("blocked: not today".to_string())).collect()), Err("timed out".into())]
    };
    // Not due yet: nothing goes, and the job runs past when it is due.
    assert_eq!(send(&at, NOW, &refusing), json!({ "sent": 0, "left": 0, "given_up": 0 }));
    assert_eq!(asked.get(), 0);
    let then = next(&at, NOW).unwrap();
    assert!((due..=due + SEND_WAIT).contains(&then), "{then}");

    // Refused, and not reached: still due, sent again an hour later at the
    // soonest.
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    assert_eq!(send(&at, NOW, &refusing), json!({ "sent": 0, "left": 1, "given_up": 0 }));
    assert_eq!(asked.get(), 1);
    let then = next(&at, NOW).unwrap();
    assert!((NOW + AGAIN..=NOW + AGAIN + SEND_WAIT).contains(&then), "{then}");

    // Taken by one: the certificate its token is of first, then the report.
    let went = RefCell::new(Vec::new());
    let taking = |events: &[Value]| {
        went.borrow_mut().push(events.to_vec());
        vec![Err("timed out".to_string()), Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &taking), json!({ "sent": 1, "left": 0, "given_up": 0 }));
    let entry = entry_of(&at, ORDER);
    assert_eq!(ids(&went.borrow()[0]), ids(&[certificate_event(7, 700), entry["reported"].clone()]));
    assert_eq!(
        (&entry["sent_id"], &entry["sent_dated"], &entry["due"], &entry["sent"]),
        (&entry["reported"]["id"], &entry["reported"]["created_at"], &Value::Null, &json!(NOW))
    );
    assert_eq!(next(&at, NOW), None);
    assert_eq!(send(&at, NOW, &taking)["sent"], 0);

    // A name to it, later: it goes alone.
    let name = signed_saying(9, NOW, &[vec!["t".into(), "fips-exit-named".into()]], "");
    change(&at, ORDER, |entry| {
        entry["named"] = name.clone();
        entry["due"] = json!(NOW - 1);
    });
    assert_eq!(send(&at, NOW, &taking), json!({ "sent": 0, "left": 0, "given_up": 0 }));
    assert_eq!(went.borrow()[1], vec![name.clone()]);
    let entry = entry_of(&at, ORDER);
    assert_eq!((&entry["name_sent_id"], &entry["due"]), (&name["id"], &Value::Null));
}

/// A relay on 127.0.0.1 that takes every event sent to it, on
/// `connections` connections, but reports where `refuses` says so. What it
/// was sent on each.
fn relay_taking(refuses: bool, connections: usize) -> (SocketAddr, std::thread::JoinHandle<Vec<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let served = std::thread::spawn(move || {
        let mut each = Vec::new();
        for _ in 0..connections {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let mut sent = Vec::new();
            while let Ok(message) = socket.read() {
                let Ws::Text(text) = message else { continue };
                let message: Value = serde_json::from_str(text.as_str()).unwrap();
                if message[0] != "EVENT" {
                    continue;
                }
                let report = message[1]["tags"].as_array().unwrap().contains(&json!(["t", "fips-exit-report"]));
                let (taken, said) = if refuses && report { (false, "blocked: not today") } else { (true, "") };
                sent.push(message[1].clone());
                let _ = socket.send(Ws::text(json!(["OK", message[1]["id"], taken, said]).to_string()));
            }
            each.push(sent);
        }
        each
    });
    (at, served)
}

#[test]
fn each_report_goes_out_to_the_relays_on_connections_of_its_own() {
    let at = dir("report-relay");
    let npub = exit().1;
    bought(&at, 350, NOW - 2 * DAY, ORDER);
    bought(&at, 120, NOW - DAY, OTHER);
    // Each purchase its report: the older's of the day it was bought.
    make(&at, &npub, "unreachable", day_of(NOW - 2 * DAY), NOW);
    make(&at, &npub, "broken", day_of(NOW), NOW);
    for order in [ORDER, OTHER] {
        change(&at, order, |entry| entry["due"] = json!(NOW - 1));
    }
    // Refused by one relay, and another not there: both still to go.
    let (relay, served) = relay_taking(true, 2);
    let urls = vec![format!("ws://{relay}"), "ws://127.0.0.1:9".to_string()];
    let sent = send(&at, NOW, &|events| to_relays(&urls, events));
    assert_eq!(sent, json!({ "sent": 0, "left": 2, "given_up": 0 }));
    assert_eq!(served.join().unwrap().len(), 2);

    // Taken: one report key on each connection, its certificate, then its
    // report.
    let (relay, served) = relay_taking(false, 2);
    let urls = vec![format!("ws://{relay}")];
    let sent = send(&at, NOW, &|events| to_relays(&urls, events));
    assert_eq!(sent, json!({ "sent": 2, "left": 0, "given_up": 0 }));
    let each = served.join().unwrap();
    let reports: Vec<Value> = [ORDER, OTHER].iter().map(|order| entry_of(&at, order)["reported"].clone()).collect();
    for connection in &each {
        assert_eq!(connection.len(), 2, "{connection:?}");
        assert_eq!(connection[0]["id"], certificate_event(7, 700)["id"]);
        assert!(reports.contains(&connection[1]));
    }
    assert_ne!(each[0][1], each[1][1]);
}

#[test]
fn what_can_no_longer_go_out_is_given_up() {
    let at = dir("report-given-up");
    let npub = exit().1;
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", day_of(NOW), NOW);
    let entry = entry_of(&at, ORDER);
    assert_eq!(report_given_up(&entry, NOW), None);
    // Dated no later than one that went out while it was made.
    let mut made_meanwhile = entry.clone();
    made_meanwhile["sent_dated"] = made_meanwhile["reported"]["created_at"].clone();
    assert!(report_given_up(&made_meanwhile, NOW).is_some());
    // Expired: relays drop it. No relay is asked.
    let later = entry["reported"]["created_at"].as_u64().unwrap() + LIFETIME;
    change(&at, ORDER, |entry| entry["due"] = json!(NOW));
    let asked = Cell::new(false);
    let sent = send(&at, later, &|_| {
        asked.set(true);
        Vec::new()
    });
    assert_eq!((sent, asked.get()), (json!({ "sent": 0, "left": 0, "given_up": 1 }), false));
    assert_eq!(Kept::at(&at, &npub).reports().len(), 0, "kept no longer once it was given up");

    // Given up while another purchase's report goes out, and replaced
    // meanwhile: the new report keeps its time.
    let at = dir("report-given-up-replaced");
    let today = day_of(NOW);
    bought(&at, 350, NOW - 2 * DAY, ORDER);
    bought(&at, 120, NOW - DAY, OTHER);
    assert_eq!(make(&at, &npub, "unreachable", today - 2 * DAY, NOW)["order"], ORDER);
    assert_eq!(make(&at, &npub, "broken", today, NOW)["order"], OTHER);
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    change(&at, OTHER, |entry| {
        entry["sent_dated"] = entry["reported"]["created_at"].clone();
        entry["due"] = json!(NOW - 1);
    });
    let replacing = |events: &[Value]| {
        let made = make(&at, &npub, "advert-wrong", today, NOW);
        assert_eq!(made["order"], OTHER, "{made}");
        vec![Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &replacing), json!({ "sent": 1, "left": 0, "given_up": 1 }));
    let other = entry_of(&at, OTHER);
    assert!(report_waits(&other) && other["due"].as_u64().is_some_and(|due| due > NOW), "{other}");
}

#[test]
fn a_report_replaced_while_it_goes_out_is_dated_after_it() {
    let at = dir("report-in-flight");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", today, NOW);
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    let first = entry_of(&at, ORDER)["reported"].clone();
    // Replaced on its day while it goes out: a second after it.
    let replacing = |events: &[Value]| {
        assert_eq!(make(&at, &npub, "broken", today, NOW)["created_at"], json!(today + 1));
        vec![Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &replacing)["sent"], 1);
    // The first went: kept as dated, and the second waits.
    let entry = entry_of(&at, ORDER);
    assert!(report_waits(&entry) && entry["sent_id"] == first["id"] && entry["due"].is_u64(), "{entry}");
    assert_eq!(entry["went"], first);
    assert_eq!((&entry["sent_dated"], entry["reported"]["created_at"].as_u64()), (&first["created_at"], Some(today + 1)));
    assert_eq!(report_given_up(&entry, NOW), None);
}

#[test]
fn files_not_of_an_exit_and_powers_of_ten_are_read_as_they_are() {
    let at = dir("report-files");
    std::fs::create_dir_all(&at).unwrap();
    for odd in ["x.json", "npub1nope.json", "terms"] {
        std::fs::write(at.join(odd), "{}").unwrap();
    }
    bought(&at, 350, NOW - DAY, ORDER);
    assert_eq!(exits(&at), vec![exit().1]);
    assert_eq!(
        [0, 1, 9, 10, 350, 5000, 9999, 1_000_000].map(power_of_ten_under),
        [1, 1, 1, 10, 100, 1000, 1000, 1_000_000]
    );
    let public = public_relays();
    assert!(!public.is_empty() && public.iter().all(|url| url.starts_with("wss://")), "{public:?}");
}

/// `unsigned` (a name's event, as `name` gives it) signed as a NIP-55
/// signer signs it, by the key whose secret is 32 bytes of `secret`.
fn signed_by(secret: u8, unsigned: &Value) -> Value {
    let event = UnsignedEvent::from_json(unsigned.to_string()).unwrap().sign_with_keys(&keys_of(secret)).unwrap();
    serde_json::from_str(&event.as_json()).unwrap()
}

/// This phone's own fips npub, in the tests.
fn own() -> String {
    keys_of(5).public_key().to_bech32().unwrap()
}

#[test]
fn a_name_is_made_for_the_signer_and_taken_back_signed() {
    let at = dir("report-name");
    let (key, npub) = exit();
    bought(&at, 350, NOW - DAY, ORDER);
    let made = make(&at, &npub, "not-served", day_of(NOW), NOW);
    let entry = entry_of(&at, ORDER);
    let report = entry["report"].as_str().unwrap();
    let reporter = keys_of(9).public_key();

    // The event to sign: the reporter's, with the report key's proof over
    // the reporter and the exit.
    let asked = json("name", &json!({ "npub": npub, "report": report, "reporter": reporter.to_hex(), "own": own() }), &at, NOW);
    let unsigned = &asked["event"];
    assert_eq!((&unsigned["pubkey"], &unsigned["created_at"], &asked["npub"]), (&json!(reporter.to_hex()), &json!(NOW), &json!(reporter.to_bech32().unwrap())));
    let name = Name::read(&tags_of(unsigned)).expect("a name readers read");
    assert_eq!((proto::tokens::hex(&name.report), name.exit), (report.to_string(), key));
    let proof = schnorr::Signature::from_slice(&name.proof).unwrap();
    let digest = Message::from_digest(Name::digest(&reporter.to_bytes(), &key));
    SECP256K1.verify_schnorr(&proof, &digest, &XOnlyPublicKey::from_slice(&name.report).unwrap()).expect("proved");
    // An npub does as well as hex.
    let by_npub = name_of(&at, &npub, report, &reporter.to_bech32().unwrap());
    assert_eq!(by_npub["event"]["pubkey"], unsigned["pubkey"]);

    // Signed, it goes with the report, when the report goes.
    let signed = signed_by(9, unsigned);
    let kept = json("publish_name", &json!({ "npub": npub, "event": signed.to_string(), "own": own() }), &at, NOW);
    assert_eq!((&kept["due"], &kept["with_report"], &kept["npub"]), (&made["due"], &json!(true), &asked["npub"]), "{kept}");
    let listed = list(&at, &npub, NOW);
    assert_eq!(listed["purchases"][0]["named"], json!({ "npub": asked["npub"], "waits": true }));
    assert_eq!(listed["purchases"][0]["report"], json!(report));

    // From a signer that gives the signature alone: the same name.
    let alone = json!({ "npub": npub, "unsigned": unsigned.to_string(), "signature": signed["sig"], "own": own() });
    assert_eq!(json("publish_name", &alone, &at, NOW)["with_report"], json!(true));
    assert_eq!(entry_of(&at, ORDER)["named"]["id"], signed["id"]);

    // Sent: the certificate, the report, the name, in that order.
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    let went = RefCell::new(Vec::new());
    let taking = |events: &[Value]| {
        went.borrow_mut().push(events.to_vec());
        vec![Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &taking)["sent"], 1);
    let entry = entry_of(&at, ORDER);
    assert_eq!(ids(&went.borrow()[0]), ids(&[certificate_event(7, 700), entry["reported"].clone(), signed.clone()]));
    assert_eq!((&entry["name_sent_id"], &entry["due"]), (&signed["id"], &Value::Null));

    // Named again once the report went: the name goes alone, later.
    let again = signed_by(9, &name_of(&at, &npub, report, &reporter.to_hex())["event"]);
    let kept = json("publish_name", &json!({ "npub": npub, "event": again.to_string(), "own": own() }), &at, NOW + 10);
    let due = kept["due"].as_u64().unwrap();
    assert!(kept["with_report"] == false && (NOW + 10 + SOONEST..=NOW + 10 + LATEST).contains(&due), "{kept}");
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    assert_eq!(send(&at, NOW, &taking), json!({ "sent": 0, "left": 0, "given_up": 0 }));
    assert_eq!(ids(&went.borrow()[1]), ids(&[again]));
}

/// The event `name` gives for `reporter` to the report of `report` at the
/// exit `npub`, kept in `at`.
fn name_of(at: &Path, npub: &str, report: &str, reporter: &str) -> Value {
    name(at, npub, report, reporter, &own(), NOW)
}

#[test]
fn what_cannot_be_a_name_says_why() {
    let at = dir("report-name-cannot");
    let npub = exit().1;
    bought(&at, 350, NOW - DAY, ORDER);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let reporter = keys_of(9).public_key().to_hex();
    // Not reported yet.
    assert_eq!(name_of(&at, &npub, &report, &reporter)["code"], "not_reported");
    make(&at, &npub, "broken", day_of(NOW), NOW);
    // Never the phone's own key, nor no key.
    assert_eq!(name_of(&at, &npub, &report, &own())["code"], "own");
    assert_eq!(name_of(&at, &npub, &report, "nope")["code"], "reporter");
    assert_eq!(name(&at, &npub, &report, &reporter, "", NOW)["code"], "own");
    assert_eq!(name_of(&at, &npub, &"0".repeat(64), &reporter)["code"], "not_reported");

    let publish = |event: &Value, own: &str| {
        json("publish_name", &json!({ "npub": npub, "event": event.to_string(), "own": own }), &at, NOW)["code"].clone()
    };
    let unsigned = name_of(&at, &npub, &report, &reporter)["event"].clone();
    // Signed by another key than the one it was made for: as that key's,
    // its signature holds and its proof does not; as the first key's, its
    // signature does not.
    let mut moved = unsigned.clone();
    moved["pubkey"] = json!(keys_of(8).public_key().to_hex());
    let moved = signed_by(8, &moved);
    assert!(Event::from_json(moved.to_string()).unwrap().verify().is_ok());
    assert_eq!(publish(&moved, &own()), "event");
    assert!(entry_of(&at, ORDER)["named"].is_null());
    assert_eq!(publish(&signed_by(8, &unsigned), &own()), "event");
    // Changed once signed.
    let mut changed = signed_by(9, &unsigned);
    changed["created_at"] = json!(NOW + 1);
    assert_eq!(publish(&changed, &own()), "event");
    // Its author is this phone's own key, given as such.
    assert_eq!(publish(&signed_by(9, &unsigned), &keys_of(9).public_key().to_bech32().unwrap()), "own");
    // Not one: no JSON, too long, another kind, more tags.
    assert_eq!(json("publish_name", &json!({ "npub": npub, "event": "{", "own": own() }), &at, NOW)["code"], "event");
    let long = json!({ "npub": npub, "event": " ".repeat(MOST_READ + 1), "own": own() });
    assert_eq!(json("publish_name", &long, &at, NOW)["code"], "event");
    let mut other = unsigned.clone();
    other["kind"] = json!(1);
    assert_eq!(publish(&signed_by(9, &other), &own()), "event");
    let mut more = unsigned.clone();
    more["tags"].as_array_mut().unwrap().push(json!(["client", "x"]));
    assert_eq!(publish(&signed_by(9, &more), &own()), "event");
    // Of another exit: kept in that exit's file, it names this one.
    let elsewhere = keys_of(6).public_key().to_bech32().unwrap();
    let there = json!({ "npub": elsewhere, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    assert_eq!(json("publish_name", &there, &at, NOW)["code"], "event");
    assert!(entry_of(&at, ORDER)["named"].is_null());
}

#[test]
fn what_has_not_gone_can_be_withdrawn() {
    let at = dir("report-withdraw");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 350, NOW - DAY, ORDER);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let withdraw_it = || json("withdraw", &json!({ "npub": npub, "report": report }), &at, NOW);
    assert_eq!(withdraw_it()["code"], "not_reported");
    // Made, and named: both taken back, and nothing is left to go.
    make(&at, &npub, "unreachable", today, NOW);
    let unsigned = name_of(&at, &npub, &report, &keys_of(9).public_key().to_hex())["event"].clone();
    let named = json!({ "npub": npub, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    assert_eq!(json("publish_name", &named, &at, NOW)["with_report"], json!(true));
    let taken = withdraw_it();
    assert_eq!((&taken["report"], &taken["name"], &taken["next"]), (&json!(true), &json!(true), &Value::Null), "{taken}");
    let entry = entry_of(&at, ORDER);
    assert!(entry["reported"].is_null() && entry["named"].is_null() && entry["due"].is_null(), "{entry}");
    assert!(list(&at, &npub, NOW)["purchases"][0]["reported"].is_null());

    // Made again and sent: it can no longer be withdrawn.
    make(&at, &npub, "broken", today, NOW);
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    let taking = |events: &[Value]| vec![Ok(events.iter().map(|_| Ok(())).collect())];
    assert_eq!(send(&at, NOW, &taking)["sent"], 1);
    let went = entry_of(&at, ORDER)["reported"].clone();
    assert_eq!(withdraw_it()["code"], "sent");
    // A replacement withdrawn: back to the one that went.
    assert_eq!(make(&at, &npub, "advert-wrong", today, NOW)["replaced"]["problem"], "broken");
    assert_eq!(withdraw_it()["report"], json!(true));
    let entry = entry_of(&at, ORDER);
    assert!(entry["reported"] == went && !report_waits(&entry) && entry["due"].is_null(), "{entry}");
    assert_eq!(list(&at, &npub, NOW)["purchases"][0]["reported"]["problem"], "broken");

    // Withdrawn while it went: kept as gone.
    make(&at, &npub, "not-served", today, NOW);
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    let racing = |events: &[Value]| {
        assert_eq!(withdraw_it()["report"], json!(true));
        vec![Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &racing)["sent"], 1);
    let entry = entry_of(&at, ORDER);
    assert_eq!((problem_of(&entry["reported"]), report_waits(&entry)), ("not-served".to_string(), false));
    assert_eq!(entry["went"], entry["reported"]);
}

#[test]
fn a_name_to_a_report_given_up_goes_by_itself_where_one_went_before() {
    let at = dir("report-name-given-up");
    let npub = exit().1;
    let today = day_of(NOW);
    let taking = |events: &[Value]| vec![Ok(events.iter().map(|_| Ok(())).collect())];
    bought(&at, 350, NOW - DAY, ORDER);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let publish = |signer: u8| {
        let unsigned = name_of(&at, &npub, &report, &keys_of(signer).public_key().to_hex())["event"].clone();
        let named = json!({ "npub": npub, "event": signed_by(signer, &unsigned).to_string(), "own": own() });
        json("publish_name", &named, &at, NOW)
    };
    make(&at, &npub, "unreachable", today, NOW);
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    assert_eq!(send(&at, NOW, &taking)["sent"], 1);
    let first = entry_of(&at, ORDER)["reported"].clone();
    // A replacement given up, as made while the one before went out.
    make(&at, &npub, "broken", today, NOW);
    change(&at, ORDER, |entry| {
        entry["sent_dated"] = entry["reported"]["created_at"].clone();
        entry["due"] = json!(NOW - 1);
    });
    assert_eq!(send(&at, NOW, &taking)["given_up"], 1);
    let entry = entry_of(&at, ORDER);
    assert!(!report_waits(&entry) && entry["due"].is_null() && entry["went"] == first, "{entry}");
    let listed = &list(&at, &npub, NOW)["purchases"][0];
    assert_eq!((&listed["reported"]["given_up"], &listed["reported"]["waits"], &listed["nameable"]), (&json!(true), &json!(false), &json!(true)));
    // A name to it goes by itself, to the report that went.
    assert_eq!(publish(9)["with_report"], json!(false));
    change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));
    let alone = |events: &[Value]| {
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["pubkey"], json!(keys_of(9).public_key().to_hex()));
        taking(events)
    };
    assert_eq!(send(&at, NOW, &alone)["left"], 0);
    let entry = entry_of(&at, ORDER);
    assert!(!name_waits(&entry) && entry["due"].is_null() && entry["name_went"] == entry["named"], "{entry}");

    // Nothing went, and the report is given up: no name can be put to it,
    // and one kept to go with it is given up with it.
    let at = dir("report-name-expired");
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", today, NOW);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let unsigned = name_of(&at, &npub, &report, &keys_of(9).public_key().to_hex())["event"].clone();
    let named = json!({ "npub": npub, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    assert_eq!(json("publish_name", &named, &at, NOW)["with_report"], json!(true));
    let mut entry = entry_of(&at, ORDER);
    entry["given_up"] = entry["reported"]["id"].clone();
    assert!(name_given_up(&entry, NOW) && !nameable(&entry, NOW));
    change(&at, ORDER, |entry| {
        entry["given_up"] = entry["reported"]["id"].clone();
        entry["due"] = json!(NOW - 1);
    });
    let nothing = |_: &[Value]| -> Vec<Said> { panic!("nothing is sent") };
    assert_eq!(send(&at, NOW, &nothing)["given_up"], 1);
    let entry = entry_of(&at, ORDER);
    assert!(entry["named"].is_null() && entry["due"].is_null() && !report_waits(&entry), "{entry}");
    let asked = name_of(&at, &npub, &report, &keys_of(9).public_key().to_hex());
    assert_eq!(asked["code"], "not_sent", "{asked}");
    assert_eq!(json("publish_name", &named, &at, NOW)["code"], "not_sent");
    assert_eq!(list(&at, &npub, NOW)["purchases"][0]["nameable"], json!(false));
}

#[test]
fn what_went_is_kept_whatever_was_done_while_it_went() {
    let at = dir("report-while-it-went");
    let npub = exit().1;
    let today = day_of(NOW);
    let taking = |events: &[Value]| vec![Ok(events.iter().map(|_| Ok(())).collect())];
    bought(&at, 350, NOW - DAY, ORDER);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let withdraw_it = || json("withdraw", &json!({ "npub": npub, "report": report }), &at, NOW);
    let publish = |signer: u8| {
        let unsigned = name_of(&at, &npub, &report, &keys_of(signer).public_key().to_hex())["event"].clone();
        let named = json!({ "npub": npub, "event": signed_by(signer, &unsigned).to_string(), "own": own() });
        json("publish_name", &named, &at, NOW)
    };
    let due_now = || change(&at, ORDER, |entry| entry["due"] = json!(NOW - 1));

    // A report and a name withdrawn while they went: kept as gone.
    make(&at, &npub, "unreachable", today, NOW);
    publish(9);
    due_now();
    let first = entry_of(&at, ORDER);
    let racing = |events: &[Value]| {
        let taken = withdraw_it();
        assert_eq!((&taken["report"], &taken["name"]), (&json!(true), &json!(true)), "{taken}");
        taking(events)
    };
    send(&at, NOW, &racing);
    let entry = entry_of(&at, ORDER);
    assert!(!report_waits(&entry) && !name_waits(&entry), "{entry}");
    assert_eq!((&entry["reported"], &entry["named"]), (&first["reported"], &first["named"]));
    assert_eq!((&entry["went"], &entry["name_went"]), (&first["reported"], &first["named"]));
    let named_npub = keys_of(9).public_key().to_bech32().unwrap();
    assert_eq!(list(&at, &npub, NOW)["purchases"][0]["named"]["npub"], json!(named_npub));

    // A second name withdrawn: the first, which went, is kept.
    publish(10);
    assert_eq!(withdraw_it()["name"], json!(true));
    let listed = list(&at, &npub, NOW)["purchases"][0]["named"].clone();
    assert_eq!((&listed["npub"], &listed["waits"]), (&json!(named_npub), &json!(false)));

    // A name withdrawn while it went, and another put meanwhile: the one put
    // is kept, to go, not the one that went over it.
    publish(10);
    due_now();
    let renamed = |events: &[Value]| {
        assert_eq!(withdraw_it()["name"], json!(true));
        assert!(publish(11)["due"].is_u64());
        taking(events)
    };
    send(&at, NOW, &renamed);
    let entry = entry_of(&at, ORDER);
    assert_eq!(entry["named"]["pubkey"], json!(keys_of(11).public_key().to_hex()), "{entry}");
    assert_eq!(entry["name_went"]["pubkey"], json!(keys_of(10).public_key().to_hex()));
    assert!(name_waits(&entry));
    change(&at, ORDER, |entry| entry["named"] = entry["name_went"].clone());

    // Replaced while it went: the replacement is kept, to go, and the one
    // that went is kept as gone; withdrawn, the replacement goes back to it.
    make(&at, &npub, "broken", today, NOW);
    due_now();
    let second = entry_of(&at, ORDER)["reported"].clone();
    let replacing = |events: &[Value]| {
        make(&at, &npub, "not-served", today, NOW);
        taking(events)
    };
    send(&at, NOW, &replacing);
    let entry = entry_of(&at, ORDER);
    assert!(report_waits(&entry) && problem_of(&entry["reported"]) == "not-served" && entry["went"] == second, "{entry}");
    assert_eq!(withdraw_it()["report"], json!(true));
    let entry = entry_of(&at, ORDER);
    assert!(entry["reported"] == second && !report_waits(&entry), "{entry}");

    // Withdrawn, and another made, while it went: the one made is kept, not
    // the one that went over it.
    make(&at, &npub, "advert-wrong", today, NOW);
    due_now();
    let third = entry_of(&at, ORDER)["reported"].clone();
    let remade = |events: &[Value]| {
        assert_eq!(withdraw_it()["report"], json!(true));
        make(&at, &npub, "unreachable", today, NOW);
        taking(events)
    };
    send(&at, NOW, &remade);
    let entry = entry_of(&at, ORDER);
    assert!(report_waits(&entry) && entry["reported"] != third && entry["went"] == third, "{entry}");
    assert_eq!(problem_of(&entry["reported"]), "unreachable");
}

#[test]
fn a_report_kept_before_there_was_went_is_read_as_gone() {
    let at = dir("report-kept-before");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", today, NOW);
    // Sent as part 6c kept it: its id as sent, and no `went`.
    change(&at, ORDER, |entry| {
        entry["sent_id"] = entry["reported"]["id"].clone();
        entry["sent_dated"] = entry["reported"]["created_at"].clone();
        entry["sent"] = json!(NOW);
        entry["due"] = Value::Null;
    });
    let first = entry_of(&at, ORDER)["reported"].clone();
    assert_eq!(went(&entry_of(&at, ORDER)), first);
    // Replaced, and the replacement withdrawn: back to it, sent.
    make(&at, &npub, "broken", today, NOW);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    assert_eq!(json("withdraw", &json!({ "npub": npub, "report": report }), &at, NOW)["report"], json!(true));
    let entry = entry_of(&at, ORDER);
    assert!(entry["reported"] == first && !report_waits(&entry), "{entry}");

    // What went and is no longer read cannot be named.
    let mut old = entry.clone();
    old["given_up"] = Value::Null;
    assert!(nameable(&old, NOW));
    assert!(!nameable(&old, first["created_at"].as_u64().unwrap() + LIFETIME));
}

#[test]
fn no_name_goes_with_a_report_the_next_send_gives_up() {
    let at = dir("report-name-expiring");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", today, NOW);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let reporter = keys_of(9).public_key().to_hex();
    // Still waiting, but expired, and none of it went: no name.
    let later = entry_of(&at, ORDER)["reported"]["created_at"].as_u64().unwrap() + LIFETIME;
    assert_eq!(name(&at, &npub, &report, &reporter, &own(), later)["code"], "not_sent");
    let unsigned = name_of(&at, &npub, &report, &reporter)["event"].clone();
    let named = json!({ "npub": npub, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    assert_eq!(json("publish_name", &named, &at, later)["code"], "not_sent");
    // Given up by part 6c as made while one went, unmarked, with no `went`:
    // the name goes by itself.
    change(&at, ORDER, |entry| {
        entry["sent_id"] = json!("0".repeat(64));
        entry["sent_dated"] = entry["reported"]["created_at"].clone();
    });
    let entry = entry_of(&at, ORDER);
    assert!(report_waits(&entry) && entry["due"].is_u64() && !goes(&entry, NOW) && nameable(&entry, NOW));
    assert_eq!(json("publish_name", &named, &at, NOW)["with_report"], json!(false));
}

#[test]
fn a_name_is_judged_by_when_it_goes() {
    let at = dir("report-name-when");
    let npub = exit().1;
    let today = day_of(NOW);
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", today, NOW);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let reporter = keys_of(9).public_key().to_hex();
    let unsigned = name_of(&at, &npub, &report, &reporter)["event"].clone();
    let named = json!({ "npub": npub, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    let created_at = entry_of(&at, ORDER)["reported"]["created_at"].as_u64().unwrap();
    // Refused by relays until its time is past: the job's next run and its
    // wait come after it expires, so it would not go, nor a name with it.
    change(&at, ORDER, |entry| entry["due"] = json!(created_at));
    let late = created_at + LIFETIME - AGAIN - SEND_WAIT + 1;
    let entry = entry_of(&at, ORDER);
    assert!(goes(&entry, late) && !with_report(&entry, late) && !nameable(&entry, late));
    assert_eq!(name(&at, &npub, &report, &reporter, &own(), late)["code"], "not_sent");
    assert_eq!(json("publish_name", &named, &at, late)["code"], "not_sent");
    let early = created_at + LIFETIME - AGAIN - SEND_WAIT - 1;
    assert!(with_report(&entry, early) && nameable(&entry, early));
    // No time to go at, as part 6c left one it gave up: none with it.
    let mut timeless = entry.clone();
    timeless["due"] = Value::Null;
    assert!(goes(&timeless, early) && !with_report(&timeless, early) && !nameable(&timeless, early));

    // By itself, to one that went: relays keep that until it is sent.
    change(&at, ORDER, |entry| {
        entry["given_up"] = entry["reported"]["id"].clone();
        entry["sent_dated"] = json!(created_at);
    });
    let entry = entry_of(&at, ORDER);
    let edge = created_at + LIFETIME - LATEST - SEND_WAIT;
    assert!(!nameable(&entry, edge) && nameable(&entry, edge - 1));
    assert_eq!(json("publish_name", &named, &at, edge)["code"], "not_sent");
    assert_eq!(json("publish_name", &named, &at, edge - 1)["with_report"], json!(false));
}

#[test]
fn a_name_goes_with_its_report_up_to_the_report_expiring() {
    let at = dir("report-name-near-expiry");
    let npub = exit().1;
    bought(&at, 350, NOW - DAY, ORDER);
    make(&at, &npub, "unreachable", day_of(NOW), NOW);
    let report = entry_of(&at, ORDER)["report"].as_str().unwrap().to_string();
    let unsigned = name_of(&at, &npub, &report, &keys_of(9).public_key().to_hex())["event"].clone();
    let named = json!({ "npub": npub, "event": signed_by(9, &unsigned).to_string(), "own": own() });
    assert_eq!(json("publish_name", &named, &at, NOW)["with_report"], json!(true));
    // Sent an hour before the report expires: both go, the name with it.
    change(&at, ORDER, |entry| {
        entry["reported"]["created_at"] = json!(NOW + AGAIN - LIFETIME);
        entry["due"] = json!(NOW - 1);
    });
    let both = |events: &[Value]| {
        assert_eq!(events.last().unwrap()["pubkey"], json!(keys_of(9).public_key().to_hex()));
        vec![Ok(events.iter().map(|_| Ok(())).collect())]
    };
    assert_eq!(send(&at, NOW, &both), json!({ "sent": 1, "left": 0, "given_up": 0 }));
    let entry = entry_of(&at, ORDER);
    assert!(!report_waits(&entry) && !name_waits(&entry) && entry["named"].is_object(), "{entry}");
}
