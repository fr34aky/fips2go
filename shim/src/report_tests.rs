use super::*;
use crate::shop::tests::{NOW, PACKAGE, dir};
use crate::tokens::tests::{certificate, certificate_event, found, key_of, keys_of, signatures_for, signed_saying};
use std::cell::{Cell, RefCell};
use std::net::{SocketAddr, TcpListener};
use tungstenite::Message;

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
        json!({ "problem": "broken", "created_at": sent + 1, "sat": 100, "waits": true, "due": entry_of(&at, ORDER)["due"] })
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
                let Message::Text(text) = message else { continue };
                let message: Value = serde_json::from_str(text.as_str()).unwrap();
                if message[0] != "EVENT" {
                    continue;
                }
                let report = message[1]["tags"].as_array().unwrap().contains(&json!(["t", "fips-exit-report"]));
                let (taken, said) = if refuses && report { (false, "blocked: not today") } else { (true, "") };
                sent.push(message[1].clone());
                let _ = socket.send(Message::text(json!(["OK", message[1]["id"], taken, said]).to_string()));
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
    assert_eq!(given_up(&entry, NOW), None);
    // Dated no later than one that went out while it was made.
    let mut made_meanwhile = entry.clone();
    made_meanwhile["sent_dated"] = made_meanwhile["reported"]["created_at"].clone();
    assert!(given_up(&made_meanwhile, NOW).is_some());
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
    assert!(report_waits(&entry) && entry["sent_id"].is_null() && entry["due"].is_u64(), "{entry}");
    assert_eq!((&entry["sent_dated"], entry["reported"]["created_at"].as_u64()), (&first["created_at"], Some(today + 1)));
    assert_eq!(given_up(&entry, NOW), None);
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
