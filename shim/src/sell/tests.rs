use std::collections::VecDeque;
use std::net::IpAddr;
use std::time::Instant;

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

use super::*;
use crate::meshhttp::Device;

/// Held by the tests that touch what a session under way is (the bridge's
/// gate, the session itself): one at a time.
static ALONE: Mutex<()> = Mutex::new(());

pub(super) fn alone() -> MutexGuard<'static, ()> {
    lock(&ALONE)
}

const OURS: &str = "fd14::1";
const BUYER: &str = "fd99::2";
pub(super) const NPUB: &str = "npub1example";

/// An IPv6 TCP packet's first 60 bytes, from `from` to `to`, port `port`.
fn tcp_to(from: Ipv6Addr, to: Ipv6Addr, port: u16) -> Vec<u8> {
    let mut packet = vec![0u8; 60];
    packet[0] = 0x60;
    packet[4..6].copy_from_slice(&20u16.to_be_bytes());
    packet[6] = 6;
    packet[7] = 64;
    packet[8..24].copy_from_slice(&from.octets());
    packet[24..40].copy_from_slice(&to.octets());
    packet[40..42].copy_from_slice(&40000u16.to_be_bytes());
    packet[42..44].copy_from_slice(&port.to_be_bytes());
    packet
}

/// `members` seated in a package `name` of `seats`, with bytes, till
/// `until`.
fn hold(seats: &Seats, name: &str, members: &[Ipv6Addr], until: u64) {
    let account = fips_exit_payd::carrier::Account {
        name,
        granted: 1 << 40,
        used_in: 0,
        used_out: 0,
        members,
        until,
    };
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(fips_exit_payd::carrier::Carrier::put(seats, account)).unwrap();
}

/// A packet from `from` to `to` under next header `next`, with `rest` after
/// the IPv6 header.
fn ipv6(from: Ipv6Addr, to: Ipv6Addr, next: u8, rest: &[u8]) -> Vec<u8> {
    let mut packet = vec![0x60, 0, 0, 0];
    packet.extend_from_slice(&(rest.len() as u16).to_be_bytes());
    packet.extend_from_slice(&[next, 64]);
    packet.extend_from_slice(&from.octets());
    packet.extend_from_slice(&to.octets());
    packet.extend_from_slice(rest);
    packet
}

/// While selling, the bridge takes what is selling's. The payment
/// service's packets: from a peer on the Wi-Fi, dropped from anyone else.
/// Queries and tunnels: from a peer on the Wi-Fi with a package carried; a
/// query from anyone else is dropped, and a tunnel's packet given back, as
/// one from an exit the phone uses. Any other packet, and every packet
/// while nothing is sold, is given back.
#[test]
fn the_bridge_gives_selling_its_packets() {
    let _alone = alone();
    let (ours, buyer, stranger) = (OURS.parse().unwrap(), BUYER.parse().unwrap(), "fd77::7".parse().unwrap());
    let (unpaid, away): (Ipv6Addr, Ipv6Addr) = ("fd99::3".parse().unwrap(), "fd99::4".parse().unwrap());
    let to_service = tcp_to(buyer, ours, PAY_PORT);
    assert!(claim(to_service.clone()).is_some(), "nothing sold");
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer, away], now() + 3600);
    let (to_stack, mut stack) = tokio::sync::mpsc::channel(8);
    let (to_tunnel, mut tunnels) = tokio::sync::mpsc::channel(8);
    let (to_dns, mut queries) = tokio::sync::mpsc::channel(8);
    let allowed = [buyer, unpaid].into();
    *GATE.write().unwrap() = Some(Gate { ours, allowed, seats, to_stack, to_tunnel, to_dns });
    ON.store(true, Ordering::SeqCst);

    assert_eq!(claim(to_service.clone()), None);
    assert_eq!(stack.try_recv().ok(), Some(to_service));
    assert_eq!(claim(tcp_to(unpaid, ours, PAY_PORT)), None, "to the service, paid or not");
    assert!(stack.try_recv().is_ok());
    assert_eq!(claim(tcp_to(stranger, ours, PAY_PORT)), None, "dropped");
    assert!(stack.try_recv().is_err(), "not given to the service");

    let query = |from| ipv6(from, ours, 17, &[0x9c, 0x40, 0, 53, 0, 8, 0, 0]);
    assert_eq!(claim(query(buyer)), None);
    assert_eq!(queries.try_recv().ok(), Some(query(buyer)));
    for nobody in [unpaid, away, stranger] {
        assert_eq!(claim(query(nobody)), None, "{nobody}: dropped");
        assert!(queries.try_recv().is_err(), "{nobody}: not answered");
    }

    let inner = [0x45u8; 28];
    let fragment = [4u8, 0, 0, 1, 0, 0, 0, 7, 0x45, 0, 0, 0];
    for tunnel in [ipv6(buyer, ours, 4, &inner), ipv6(buyer, ours, 41, &inner), ipv6(buyer, ours, 44, &fragment)] {
        assert_eq!(claim(tunnel.clone()), None);
        assert_eq!(tunnels.try_recv().ok(), Some(tunnel));
    }
    for nobody in [unpaid, away, stranger] {
        let tunnel = ipv6(nobody, ours, 4, &inner);
        assert_eq!(claim(tunnel.clone()), Some(tunnel), "{nobody}: given back");
    }
    let mut another = fragment;
    another[0] = 17;
    let other = ipv6(buyer, ours, 44, &another);
    assert_eq!(claim(other.clone()), Some(other), "a fragment of something else");

    for other in [tcp_to(buyer, ours, 443), tcp_to(buyer, stranger, PAY_PORT), ipv6(buyer, stranger, 4, &inner)] {
        assert_eq!(claim(other.clone()), Some(other));
    }
    let mut udp = tcp_to(buyer, ours, PAY_PORT);
    udp[6] = 17;
    assert_eq!(claim(udp.clone()), Some(udp), "not TCP");
    let short = tcp_to(buyer, ours, PAY_PORT)[..50].to_vec();
    assert_eq!(claim(short.clone()), Some(short), "too short to be TCP");
    ON.store(false, Ordering::SeqCst);
    *GATE.write().unwrap() = None;
    assert!(claim(tcp_to(buyer, ours, PAY_PORT)).is_some());
}

fn start(packages: &str, mints: &[&str]) -> Start {
    Start {
        dir: String::new(),
        until: 0,
        bytes: 0,
        price_msat_per_gb: 2_000_000,
        packages: packages.into(),
        mints: mints.iter().map(|mint| mint.to_string()).collect(),
        name: "A phone".into(),
        pause_battery: None,
        roaming: false,
        local: false,
        new: false,
    }
}

/// The config is fips-exit's, checked as its daemon checks it: packages
/// and a mint are needed; its buyers are forgotten.
#[test]
fn a_session_is_configured_as_fips_exit_reads_it() {
    let read = config(&start("1gb-3h:1GB:150:3h 500mb-1h:500MB:60:1h", &["https://mint.example.org"])).unwrap();
    assert_eq!(read.packages.len(), 2);
    assert!(read.forget_buyers);
    assert_eq!((read.port, read.name.as_str()), (PAY_PORT, "A phone"));
    assert_eq!(config(&start("", &["https://mint.example.org"])), Err("no package to sell".into()));
    assert_eq!(config(&start("1gb-3h:1GB:150:3h", &[])), Err("no mint to be paid at".into()));
    let said = config(&start("1gb:1GB:150:3x", &["https://mint.example.org"])).unwrap_err();
    assert!(said.contains("PACKAGES"), "{said}");
    let said = config(&start("1gb-3h:1GB:150:3h", &["mint.example.org"])).unwrap_err();
    assert!(said.contains("MINTS"), "{said}");
}

/// A mint is written one way, however it was typed, and is one whose money
/// the app's wallet takes: over plain HTTP, only on the phone itself.
#[test]
fn a_mint_is_named_one_way_and_is_one_the_wallet_takes() {
    let named = |mints: &[&str]| config(&start("1gb-3h:1GB:150:3h", mints)).map(|config| config.mints);
    let one = named(&["https://mint.example.org"]).unwrap();
    assert_eq!(named(&["https://mint.example.org/"]).unwrap(), one);
    assert_eq!(named(&["https://mint.example.org/", "https://mint.example.org"]).unwrap(), one, "once");
    assert_eq!(named(&["http://127.0.0.1:3338"]).unwrap(), ["http://127.0.0.1:3338"]);
    let said = named(&["http://mint.example.onion"]).unwrap_err();
    assert!(said.contains("https://"), "{said}");
}

/// While what was earned is moved, a session does not start, and says why
/// soon: what stops the node waits for a start.
#[test]
fn a_start_does_not_wait_for_a_move() {
    let _alone = alone();
    let till = lock(&TILL);
    let begun = std::time::Instant::now();
    let asked = json!({ "dir": "", "until": now() + 3600, "bytes": 1, "price_msat_per_gb": 1,
                        "packages": "a:1GB:1:1h", "mints": [] });
    assert_eq!(act("start", &asked)["error"], MOVING);
    assert!(begun.elapsed() < Duration::from_secs(2));
    drop(till);
    assert_eq!(act("start", &asked)["error"], "the node is not running");
}

/// What a session carried is written down and read again for the same
/// session, and for no other.
#[test]
fn what_a_session_carried_is_kept_for_it() {
    let dir = std::env::temp_dir().join(format!("fips-sell-kept-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(kept_for(&dir, 1_000), None, "nothing kept");
    keep(&dir, Session { until: 1_000, cap: 5_000, used: 1_000 }, 1_234);
    assert_eq!(kept_for(&dir, 1_000), Some(1_234));
    assert_eq!(kept_for(&dir, 2_000), None, "another session");
    std::fs::write(kept_path(&dir), b"not json").unwrap();
    assert_eq!(kept_for(&dir, 1_000), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new session's bounds are refused before anything starts; the same
/// session again, after the app was stopped in it, goes on in its last
/// minutes, and not past its end.
#[test]
fn a_session_is_refused_before_anything_starts() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-bounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let asked = |until: u64| {
        json!({ "dir": dir.to_str().unwrap(), "until": until, "bytes": 1, "price_msat_per_gb": 1,
                "packages": "a:1GB:1:1h", "mints": [] })
    };
    let bounds = "a session ends in 15 minutes at the least, and within a day";
    let soon = now() + 300;
    assert_eq!(act("start", &asked(soon))["error"], bounds);
    assert_eq!(act("start", &asked(now() + 2 * 86_400))["error"], bounds);
    keep(&dir, Session { until: soon, cap: 1, used: 0 }, 0);
    // Past the bounds; what stops it next is the node, or the mint.
    assert_ne!(act("start", &asked(soon))["error"], bounds, "the same session goes on");
    let over = now() - 1;
    keep(&dir, Session { until: over, cap: 1, used: 0 }, 0);
    assert_eq!(act("start", &asked(over))["error"], bounds, "not past its end");
    let later = now() + 3600;
    keep(&dir, Session { until: later, cap: 1, used: 1 }, 1);
    assert_eq!(act("start", &asked(later))["error"], "the session's data is used up", "one that carried its cap");
    let mut by_hand = asked(later);
    by_hand["new"] = json!(true);
    // Past what was written down: what stops it next is the node.
    assert_eq!(act("start", &by_hand)["error"], "the node is not running", "a new one, by hand");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(act("start", &json!({ "dir": 1 }))["error"].as_str().unwrap().starts_with("what was asked"));
    assert_eq!(act("status", &Value::Null), json!({ "selling": false }));
    assert_eq!(act("command", &json!({ "line": "pause" }))["error"], "not selling");
    assert_eq!(act("stop", &Value::Null), json!({}));
    assert_eq!(act("sell", &Value::Null)["error"], "no such action: sell");
}

/// A buyer's TCP connection to the phone's port 5170, as its packets come
/// off the mesh, reaches the payment service, which answers it as a
/// connection from the buyer's address.
#[test]
fn a_buyer_reaches_the_payment_service_over_the_mesh() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let dir = std::env::temp_dir().join(format!("fips-sell-listen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // No mint: nothing is sold, and the terms are answered all the same.
    let settings = "ACCESS=paid\nPRICE_MSAT_PER_GB=2000000\nPACKAGES=1gb-3h:1GB:150:3h\nPAY_PORT=5170\n";
    let config = Config::from_settings(&fips_exit_payd::config::settings(settings)).unwrap().unwrap();
    let exit = Exit { npub: NPUB.into(), address: ours, name: "A phone".into(), about: String::new(), country: None };
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 30, used: 0 }));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let service = Arc::new(runtime.block_on(Service::start(config, exit, &dir, seats, Limits::default())).unwrap());
    let (to_stack, inbound) = tokio::sync::mpsc::channel::<Vec<u8>>(1024);
    let (to_buyer, from_phone) = std::sync::mpsc::channel::<Vec<u8>>();
    let egress: listen::Egress = Box::new(move |packet| {
        let _ = to_buyer.send(packet);
    });
    runtime.spawn(listen::serve(inbound, egress, service.clone(), ours));

    // The buyer: a TCP stack of its own, its packets to the phone's.
    let start = Instant::now();
    let clock = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
    let mut device = Device {
        rx: VecDeque::new(),
        egress: move |packet: Vec<u8>| {
            let _ = to_stack.blocking_send(packet);
            Ok(())
        },
        failed: None,
    };
    let mut iface = Interface::new(IfaceConfig::new(HardwareAddress::Ip), &mut device, clock());
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(buyer), 8));
    });
    let mut sockets = SocketSet::new(Vec::new());
    let socket = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 16384]), tcp::SocketBuffer::new(vec![0; 16384]));
    let handle = sockets.add(socket);
    sockets
        .get_mut::<tcp::Socket>(handle)
        .connect(iface.context(), (IpAddress::Ipv6(ours), PAY_PORT), 40000)
        .unwrap();
    let request = format!("GET /v1/terms HTTP/1.1\r\nHost: {NPUB}.fips:{PAY_PORT}\r\nConnection: close\r\n\r\n");
    let (mut sent, mut answer) = (false, Vec::new());
    while start.elapsed() < Duration::from_secs(10) {
        while let Ok(packet) = from_phone.try_recv() {
            device.rx.push_back(packet);
        }
        iface.poll(clock(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if !sent && socket.can_send() {
            socket.send_slice(request.as_bytes()).unwrap();
            sent = true;
        }
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = socket.recv_slice(&mut buf) {
            answer.extend_from_slice(&buf[..n]);
        }
        if sent && !socket.may_recv() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let body: Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["exit"]["npub"], NPUB);
    assert_eq!(body["you"]["address"], BUYER, "answered as a connection from the buyer");
    assert_eq!(body["packages_seconds"][0]["id"], "1gb-3h");
    drop(service);
    runtime.shutdown_timeout(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session under way, as `start` makes one but for the node: a service
/// that sells nothing (no mint), its carrier holding a package, and the
/// look around it, from `mark`.
fn under_way(dir: &Path, until: u64, mark: u64) -> (u64, Arc<Seats>) {
    let settings = "ACCESS=paid\nPRICE_MSAT_PER_GB=2000000\nPACKAGES=1gb-3h:1GB:150:3h\nPAY_PORT=5170\n";
    let config = Config::from_settings(&fips_exit_payd::config::settings(settings)).unwrap().unwrap();
    under_way_as(dir, until, 1 << 40, mark, config)
}

/// The same, as `config` says, for `cap` bytes in all.
pub(super) fn under_way_as(dir: &Path, until: u64, cap: u64, mark: u64, config: Config) -> (u64, Arc<Seats>) {
    let exit = Exit { npub: NPUB.into(), address: OURS.parse().unwrap(), name: String::new(), about: String::new(), country: None };
    let seats = Arc::new(Seats::new(Session { until, cap, used: 0 }));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let service = Arc::new(runtime.block_on(Service::start(config, exit, dir, seats.clone(), Limits::default())).unwrap());
    let account = fips_exit_payd::carrier::Account {
        name: "p1",
        granted: 1 << 40,
        used_in: 0,
        used_out: 0,
        members: &[],
        until,
    };
    runtime.block_on(fips_exit_payd::carrier::Carrier::put(&*seats, account)).unwrap();
    let id = SESSIONS.fetch_add(1, Ordering::SeqCst);
    let networks = Arc::new(RwLock::new(Networks::default()));
    let carry = Arc::new(Carry::new(seats.clone(), OURS.parse().unwrap(), networks.clone(), Arc::new(|_| {})));
    let announcer = Arc::new(Mutex::new(Announcer::default()));
    let around = Around {
        id,
        seats: seats.clone(),
        service: service.clone(),
        announcer: announcer.clone(),
        dir: dir.to_path_buf(),
        rules: Rules { battery: pauses::BATTERY, roaming: false },
        local: false,
    };
    runtime.spawn(look_around(around, mark, networks, Vec::new()));
    *lock(&SELLING) = Some(Selling { id, runtime, service, seats: seats.clone(), carry, announcer, dir: dir.to_path_buf(), local: false });
    (id, seats)
}

/// What a session carries is written down ahead of it, once it carried
/// half of what it is ahead; another session's end ends nothing; and a
/// session ends by itself at its end, with what it carried written down.
#[test]
fn a_session_keeps_ahead_and_ends_at_its_end() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-end-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Time for what comes before the end, on a slow machine too: about 5 s.
    let until = now() + 9;
    let (id, seats) = under_way(&dir, until, KEPT_AHEAD);
    // Nothing to announce: no Wi-Fi sold on, and nothing to pay with.
    assert_eq!(act("status", &Value::Null)["announced"], false);
    let site = lock(&SELLING).as_ref().map(|selling| selling.service.site.clone()).unwrap();
    assert_eq!(advert::of(&site, until, now()), None, "no mint reached");
    seats.count("p1", KEPT_AHEAD / 4, 0);
    std::thread::sleep(REFRESH + Duration::from_millis(500));
    assert_eq!(kept_for(&dir, until), None, "not half of it yet: nothing written");
    seats.count("p1", KEPT_AHEAD / 4, 0);
    within("written ahead", &|| kept_for(&dir, until) == Some(KEPT_AHEAD / 2 + KEPT_AHEAD));
    end(Some(id + 1000), None, CLOSES);
    assert_eq!(act("status", &Value::Null)["selling"], true, "another session's end");
    within("ended at its end", &|| act("status", &Value::Null) == json!({ "selling": false }));
    assert!(now() >= until);
    // Written once the session is taken off, which status already says.
    within("what it carried, as it ended", &|| kept_for(&dir, until) == Some(KEPT_AHEAD / 2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a session carries is written down ahead of it once its service
/// is started, and not where that fails: a start that failed carried
/// nothing, and one after it with the same end does not begin with more.
#[test]
fn a_start_that_fails_carried_nothing() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("seed")).unwrap(); // no seed can be read
    let until = now() + 3600;
    // A mint, so that the service opens a wallet, which reads the seed.
    let settings = "ACCESS=paid\nPRICE_MSAT_PER_GB=2000000\nPACKAGES=1gb-3h:1GB:150:3h\nPAY_PORT=5170\nMINTS=http://127.0.0.1:9\n";
    let config = || Config::from_settings(&fips_exit_payd::config::settings(settings)).unwrap().unwrap();
    let exit = || Exit { npub: NPUB.into(), address: OURS.parse().unwrap(), name: String::new(), about: String::new(), country: None };
    let seats = Arc::new(Seats::new(Session { until, cap: 1 << 40, used: 0 }));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    assert!(opened(&runtime, config(), exit(), &dir, &seats, KEPT_AHEAD).is_err());
    assert_eq!(kept_for(&dir, until), None, "nothing written down");
    std::fs::remove_dir(dir.join("seed")).unwrap();
    let service = opened(&runtime, config(), exit(), &dir, &seats, KEPT_AHEAD).unwrap();
    assert_eq!(kept_for(&dir, until), Some(KEPT_AHEAD), "ahead of it, once started");
    drop(service);
    runtime.shutdown_timeout(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Wait until `done`, for 10 seconds at the most.
pub(super) fn within(what: &str, done: &dyn Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}: not in 10 seconds");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A session that carried its cap ends, says so while none is under way,
/// and is written down as it ended: started again, it is refused.
#[test]
fn a_session_ends_at_its_cap() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let until = now() + 3600;
    let (_, seats) = under_way(&dir, until, KEPT_AHEAD);
    assert_eq!(act("status", &Value::Null)["selling"], true);
    assert_eq!(act("status", &Value::Null)["wifi"], false, "no node: on no Wi-Fi sold on");
    seats.count("p1", 1 << 40, 0);
    within("the session ended", &|| act("status", &Value::Null) == json!({ "selling": false, "ended": "cap" }));
    within("what it carried, as it ended", &|| kept_for(&dir, until) == Some(1 << 40));
    assert_eq!(act("stop", &Value::Null), json!({}));
    assert_eq!(act("status", &Value::Null), json!({ "selling": false }), "said until a stop");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session pauses by itself once a reason held for a while, says why,
/// and resumes once none holds; heat holds until the phone cools, the
/// session started again included; a pause of the app's (the node going),
/// it leaves to the app.
#[test]
fn a_session_pauses_and_resumes_as_the_phone_is() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-pauses-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let on = |own: bool| {
        let lan = Lan { transport: HOTSPOT.into(), addr: "10.42.0.2".parse().unwrap(), prefix_len: 24 };
        Some((lan, own))
    };
    let well = || json!({ "uplink": "yes", "battery": 80, "charging": false, "thermal": 0 });
    let said = |phone: Value| assert_eq!(act("phone", &phone), json!({}));
    said(well());
    *lock(&LAN) = on(false);
    under_way(&dir, now() + 3600, KEPT_AHEAD);
    let status = || act("status", &Value::Null);
    let paused_for = |why: Value| move || status()["paused"] == true && status()["paused_for"] == why;
    let going = || status()["paused"] == false && status()["paused_for"] == json!([]);
    assert!(going(), "{}", status());
    assert_eq!(status()["wifi"], true);

    said(json!({ "uplink": "yes", "battery": 10, "charging": false, "thermal": 0 }));
    within("paused for the battery", &paused_for(json!(["battery"])));
    said(json!({ "uplink": "roaming", "battery": 10, "charging": true, "thermal": 0 }));
    within("charging, and roaming", &paused_for(json!(["roaming"])));
    said(well());
    within("resumed", &going);

    *lock(&LAN) = None;
    within("paused, the Wi-Fi left", &paused_for(json!(["wifi"])));
    *lock(&LAN) = on(false);
    within("resumed, on the Wi-Fi again", &going);
    *lock(&LAN) = on(true);
    within("paused, on the phone's own Wi-Fi, which it was not started for", &paused_for(json!(["wifi"])));
    assert_eq!(status()["wifi"], false);
    *lock(&LAN) = on(false);
    within("resumed there", &going);

    assert!(act("command", &json!({ "line": "pause" }))["answer"].as_str().unwrap().starts_with("ok"));
    std::thread::sleep(2 * REFRESH);
    assert_eq!(status()["paused"], true, "the app's pause, left to it");
    assert_eq!(status()["paused_for"], json!([]));
    assert!(act("command", &json!({ "line": "resume" }))["answer"].as_str().unwrap().starts_with("ok"));
    assert!(going());

    said(json!({ "uplink": "yes", "battery": 80, "charging": false, "thermal": 3 }));
    within("paused, hot", &paused_for(json!(["heat"])));
    assert_eq!(act("stop", &Value::Null), json!({}));
    said(json!({ "uplink": "yes", "battery": 80, "charging": false, "thermal": 2 }));
    under_way(&dir, now() + 3600, KEPT_AHEAD);
    within("started again, still warm: still paused", &paused_for(json!(["heat"])));
    said(well());
    within("cooled", &going);

    assert!(act("phone", &json!({ "uplink": "maybe" }))["error"].is_string());
    assert_eq!(act("stop", &Value::Null), json!({}));

    *lock(&LAN) = None;
    under_way(&dir, now() + 3600, KEPT_AHEAD);
    std::thread::sleep(pauses::HELD_FOR + REFRESH + Duration::from_millis(500));
    assert!(going(), "waiting for the Wi-Fi as it begins: {}", status());
    within("paused, the Wi-Fi never there", &paused_for(json!(["wifi"])));
    *lock(&LAN) = on(false);
    within("there at last", &going);
    assert_eq!(act("stop", &Value::Null), json!({}));
    *lock(&PHONE) = None;
    *lock(&LAN) = None;
    HOT.store(false, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Android's NAT64 prefixes for the uplink are taken in place of those it
/// gave before, and held with those the resolvers found, once each.
#[test]
fn android_nat64_prefixes_are_held_too() {
    let _alone = alone();
    let well_known: Ipv6Addr = "64:ff9b::".parse().unwrap();
    let carrier: Ipv6Addr = "2001:db8:64::".parse().unwrap();
    assert_eq!(act("nat64", &json!({ "prefixes": ["2001:db8:64::/96", "64:ff9b::/96"] })), json!({}));
    assert_eq!(with_given(vec![(well_known, 96)]), [(well_known, 96), (carrier, 96)]);
    for wrong in ["2001:db8::", "10.0.0.0/8", "2001:db8::/128"] {
        assert!(act("nat64", &json!({ "prefixes": [wrong] }))["error"].is_string(), "{wrong}");
    }
    assert_eq!(with_given(Vec::new()).len(), 2, "a refused list changes nothing");
    assert!(act("nat64", &Value::Null)["error"].is_string());
    assert_eq!(act("nat64", &json!({ "prefixes": [] })), json!({}));
    assert_eq!(with_given(Vec::new()), [], "an uplink with none");
}

/// A session stopped for a while (the node going) is written down to go
/// on; one stopped by hand is over, and what it carried taken away, so
/// that one started with the same end is new; and that of a session not
/// under way, by its directory.
#[test]
fn a_session_stopped_by_hand_is_forgotten() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("fips-sell-forget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let until = now() + 3600;
    let (_, seats) = under_way(&dir, until, KEPT_AHEAD);
    seats.count("p1", 1000, 0);
    assert_eq!(act("stop", &Value::Null), json!({}));
    assert_eq!(kept_for(&dir, until), Some(1000), "to go on");
    let (_, seats) = under_way(&dir, until, KEPT_AHEAD);
    seats.count("p1", 1000, 0);
    assert_eq!(act("stop", &json!({ "forget": true })), json!({}));
    assert_eq!(kept_for(&dir, until), None, "over");
    keep(&dir, Session { until, cap: 1, used: 5 }, 5);
    assert_eq!(act("stop", &json!({ "forget": true, "dir": dir.to_str().unwrap() })), json!({}));
    assert_eq!(kept_for(&dir, until), None, "not under way, by its directory");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the phone sent into the mesh, as the buyer gets it: put together
/// where it came in two. With how many packets it came in.
fn arrived(from_phone: &std::sync::mpsc::Receiver<Vec<u8>>, wait: Duration) -> Option<(Vec<u8>, usize)> {
    let mut pieces = crate::fragment::Reassembly::default();
    let deadline = Instant::now() + wait;
    let mut came = 0;
    loop {
        let packet = from_phone.recv_timeout(deadline.checked_duration_since(Instant::now())?).ok()?;
        came += 1;
        if packet[6] != crate::fragment::IPPROTO_FRAGMENT {
            return Some((packet, came));
        }
        if let crate::fragment::Added::Whole(whole) = pieces.add(&packet, Instant::now()) {
            return Some((whole, came));
        }
    }
}

/// An IPv4 UDP packet, its header's checksum right and its UDP one none.
fn udp4(from: ([u8; 4], u16), to: ([u8; 4], u16), payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![0x45, 0];
    packet.extend_from_slice(&((28 + payload.len()) as u16).to_be_bytes());
    packet.extend_from_slice(&[0, 0, 0x40, 0, 64, 17, 0, 0]);
    packet.extend_from_slice(&from.0);
    packet.extend_from_slice(&to.0);
    let mut sum: u32 = packet.chunks(2).map(|pair| u32::from(u16::from_be_bytes([pair[0], pair[1]]))).sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    packet[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    packet.extend_from_slice(&from.1.to_be_bytes());
    packet.extend_from_slice(&to.1.to_be_bytes());
    packet.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    packet.extend_from_slice(&[0, 0]);
    packet.extend_from_slice(payload);
    packet
}

/// Write the checksum of the TCP in `packet`, after a header of so many
/// bytes, IPv4's or IPv6's.
fn tcp_sum(packet: &mut [u8], header: usize) {
    packet[header + 16..header + 18].fill(0);
    let length = ((packet.len() - header) as u16).to_be_bytes();
    let addresses = if header == 20 { 12..20 } else { 8..40 };
    let sum = super::ping::checksum(&[&packet[addresses], &[0, 6], &length, &packet[header..]]);
    packet[header + 16..header + 18].copy_from_slice(&sum.to_be_bytes());
}

/// An IPv4 TCP SYN.
fn syn4(from: ([u8; 4], u16), to: ([u8; 4], u16)) -> Vec<u8> {
    let mut packet = udp4(from, to, &[0; 12]);
    packet[9] = 6;
    // Sequence 0, ack 0; a 20-byte header, SYN; a window.
    packet[24..34].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0x50, 0x02]);
    packet[34..36].copy_from_slice(&65535u16.to_be_bytes());
    packet[36..40].fill(0);
    tcp_sum(&mut packet, 20);
    packet[10..12].fill(0);
    let sum = super::ping::checksum(&[&packet[..20]]);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    packet
}

/// What package `name` has used, from the buyer and to it.
fn used(seats: &Seats, name: &str) -> (u64, u64) {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let usage = runtime.block_on(fips_exit_payd::carrier::Carrier::usage(seats)).unwrap();
    usage.into_iter().find(|usage| usage.name == name).map_or((0, 0), |usage| (usage.used_in, usage.used_out))
}

/// A carrier for `seats` whose packets to the buyers come out of the
/// receiver, and whose connections are dialed to `at`, each address asked
/// for written down.
#[allow(clippy::type_complexity)]
fn carrying(
    seats: &Arc<Seats>,
    at: SocketAddr,
    most_flows: usize,
) -> (Arc<Carry>, std::sync::mpsc::Receiver<Vec<u8>>, Arc<Mutex<Vec<SocketAddr>>>) {
    let (to_buyer, from_phone) = std::sync::mpsc::channel::<Vec<u8>>();
    // An uplink with IPv6.
    let networks = Arc::new(RwLock::new(Networks::new(vec![("2a02:1::5".parse().unwrap(), 64)]).with_way_out(Some("2a02:1::5".parse().unwrap()))));
    let mut carry = Carry::new(
        seats.clone(),
        OURS.parse().unwrap(),
        networks,
        Arc::new(move |packet| {
            let _ = to_buyer.send(packet);
        }),
    );
    let dialed = Arc::new(Mutex::new(Vec::new()));
    let log = dialed.clone();
    carry.dial = Arc::new(move |to| {
        lock(&log).push(to);
        at
    });
    carry.most_flows = most_flows;
    (Arc::new(carry), from_phone, dialed)
}

/// A buyer's TCP connection, in its tunnel (IPv6, next header 41), is
/// dialed out where it went, copied both ways and counted; and ends once
/// its package is used up.
#[test]
fn a_buyers_connection_is_carried_out_and_ends_with_its_package() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer], now() + 3600);
    // A server on the internet: on loopback, where the dial takes it.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = server.local_addr().unwrap();
    let (closed, gone) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut connection, _) = server.accept().unwrap();
        connection.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut buf = [0u8; 64];
        let n = connection.read(&mut buf).unwrap();
        connection.write_all(&[b"hello ", &buf[..n]].concat()).unwrap();
        // Till the phone lets go of it.
        let _ = closed.send(connection.read(&mut buf).ok());
    });
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (carry, from_phone, dialed) = carrying(&seats, at, forward::MOST_FLOWS);
    let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(forward::serve(tunnels, carry.clone()));

    let start = Instant::now();
    let clock = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
    let mut device = Device {
        rx: VecDeque::new(),
        egress: move |inner: Vec<u8>| {
            let _ = to_tunnel.blocking_send(forward::wrap(41, &inner, &buyer, &ours));
            Ok(())
        },
        failed: None,
    };
    let mut iface = Interface::new(IfaceConfig::new(HardwareAddress::Ip), &mut device, clock());
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(buyer), 8));
    });
    iface.routes_mut().add_default_ipv6_route(ours).unwrap();
    let mut sockets = SocketSet::new(Vec::new());
    let socket = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 16384]), tcp::SocketBuffer::new(vec![0; 16384]));
    let handle = sockets.add(socket);
    let google: Ipv6Addr = "2001:4860::8888".parse().unwrap();
    sockets.get_mut::<tcp::Socket>(handle).connect(iface.context(), (IpAddress::Ipv6(google), 80), 40001).unwrap();
    let (mut sent, mut answer) = (false, Vec::new());
    while start.elapsed() < Duration::from_secs(10) && answer != b"hello ping" {
        while let Ok(packet) = from_phone.try_recv() {
            assert_eq!((packet[6], &packet[8..24], &packet[24..40]), (41, &ours.octets()[..], &buyer.octets()[..]));
            device.rx.push_back(packet[40..].to_vec());
        }
        iface.poll(clock(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if !sent && socket.can_send() {
            socket.send_slice(b"ping").unwrap();
            sent = true;
        }
        let mut buf = [0u8; 64];
        while let Ok(n @ 1..) = socket.recv_slice(&mut buf) {
            answer.extend_from_slice(&buf[..n]);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(String::from_utf8_lossy(&answer), "hello ping");
    assert_eq!(*lock(&dialed), [SocketAddr::from((google, 80))], "dialed where it went");
    assert_eq!(carry.open(), 1);
    let (from_buyer, to_buyer) = used(&seats, "p1");
    assert!(from_buyer > 0 && to_buyer > 0, "counted both ways: {from_buyer} {to_buyer}");
    assert_eq!(seats.session().used, from_buyer + to_buyer, "and to the session");

    seats.count("p1", 1 << 40, 0);
    assert_eq!(gone.recv_timeout(Duration::from_secs(10)), Ok(Some(0)), "the server's side closed");
    let ended = Instant::now();
    while carry.open() != 0 {
        assert!(ended.elapsed() < Duration::from_secs(10), "its place given back");
        std::thread::sleep(Duration::from_millis(50));
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// The largest segment a buyer is asked for, over IPv4 and IPv6, is one its
/// tunnel's packet fits in one mesh packet. Where none is named, Linux sends
/// 1220 bytes over IPv6, which are not carried.
#[test]
fn a_buyer_is_told_how_large_its_segments_may_be() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer], now() + 3600);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (carry, from_phone, _) = carrying(&seats, "127.0.0.1:9".parse().unwrap(), forward::MOST_FLOWS);
    let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(forward::serve(tunnels, carry));

    let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
    let four = syn4((mine, 40001), ([1, 1, 1, 1], 443));
    let mut six = tcp_to(buyer, "2001:4860::8888".parse().unwrap(), 443);
    six[52..56].copy_from_slice(&[0x50, 0x02, 0xff, 0xff]);
    tcp_sum(&mut six, 40);
    for (proto, header, syn) in [(4, 20, four), (41, 40, six)] {
        to_tunnel.blocking_send(forward::wrap(proto, &syn, &buyer, &ours)).unwrap();
        let (packet, _) = arrived(&from_phone, Duration::from_secs(10)).expect("an answer to the SYN");
        let tcp = &packet[40 + header..];
        assert_eq!((packet[6], tcp[13]), (proto as u8, 0x12), "a SYN-ACK");
        // Its first option: the largest segment (kind 2, of 4 bytes).
        assert!(tcp[12] >> 4 > 5 && tcp[20..22] == [2, 4], "it names none: {tcp:?}");
        let mss = usize::from(u16::from_be_bytes([tcp[22], tcp[23]]));
        assert!((1000..=crate::fragment::MESH_MTU - 40 - header - 20).contains(&mss), "{mss}");
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// A buyer's upload to a server that does not take it waits: the phone does
/// not keep in memory what the buyer sends meanwhile.
#[test]
fn a_buyers_upload_waits_for_its_server() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer], now() + 3600);
    // It takes the connection, and nothing of it.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (carry, from_phone, _) = carrying(&seats, server.local_addr().unwrap(), forward::MOST_FLOWS);
    let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(forward::serve(tunnels, carry));

    let start = Instant::now();
    let clock = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
    let mut device = Device {
        rx: VecDeque::new(),
        egress: move |inner: Vec<u8>| {
            let _ = to_tunnel.blocking_send(forward::wrap(41, &inner, &buyer, &ours));
            Ok(())
        },
        failed: None,
    };
    let mut iface = Interface::new(IfaceConfig::new(HardwareAddress::Ip), &mut device, clock());
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(buyer), 8));
    });
    iface.routes_mut().add_default_ipv6_route(ours).unwrap();
    let mut sockets = SocketSet::new(Vec::new());
    let socket = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 16384]), tcp::SocketBuffer::new(vec![0; 65536]));
    let handle = sockets.add(socket);
    let google: Ipv6Addr = "2001:4860::8888".parse().unwrap();
    sockets.get_mut::<tcp::Socket>(handle).connect(iface.context(), (IpAddress::Ipv6(google), 80), 40001).unwrap();
    let (mut taken, mut at) = (0, Instant::now());
    // Till no more of it is taken for a while.
    while start.elapsed() < Duration::from_secs(20) && (taken == 0 || at.elapsed() < Duration::from_secs(2)) {
        while let Ok(packet) = from_phone.try_recv() {
            device.rx.push_back(packet[40..].to_vec());
        }
        iface.poll(clock(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        while let Ok(n @ 1..) = socket.send_slice(&[7; 4096]) {
            (taken, at) = (taken + n, Instant::now());
        }
        assert!(taken < 8 << 20, "all of it is taken");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(taken > 65536, "{taken}");
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// A session may end at any moment of a connection, also as one comes: what
/// is left of it is dropped, and nothing panics (which, in a drop, would end
/// the app).
#[test]
fn a_session_ends_as_connections_come() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer], now() + 3600);
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for round in 0..60 {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (carry, _from_phone, _) = carrying(&seats, server.local_addr().unwrap(), forward::MOST_FLOWS);
        let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
        runtime.spawn(forward::serve(tunnels, carry));
        for port in 0..100 {
            let syn = syn4((mine, 40000 + port), ([1, 1, 1, 1], 443));
            to_tunnel.blocking_send(forward::wrap(4, &syn, &buyer, &ours)).unwrap();
        }
        std::thread::sleep(Duration::from_micros(round * 50));
        runtime.shutdown_timeout(Duration::from_secs(5));
    }
}

/// A buyer's datagrams, in its tunnel (IPv4, next header 4), are dialed out
/// and answered, in two fragments where the answer needs them, and counted
/// as the inner packets they are. Nothing is dialed for a packet to where
/// buyers may not go, or that is not the buyer's own; and a buyer has as
/// many flows as it may.
#[test]
fn a_buyers_datagrams_are_carried_where_it_may_go() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
    let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
    hold(&seats, "p1", &[buyer], now() + 3600);
    let echo = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    echo.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let at = echo.local_addr().unwrap();
    // As big as a tunnel's packet: 1250 bytes and the headers, 1278.
    let big: Vec<u8> = (0..1250u32).map(|i| i as u8).collect();
    let answer = big.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = echo.recv_from(&mut buf) {
            // Two bytes more than a tunnel's packet takes, when asked.
            let _ = if &buf[..n] == b"huge" { echo.send_to(&[7; 1254], from) } else { echo.send_to(&answer, from) };
        }
    });
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (carry, from_phone, dialed) = carrying(&seats, at, 2);
    let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(forward::serve(tunnels, carry.clone()));
    let send = |inner: Vec<u8>| to_tunnel.blocking_send(forward::wrap(4, &inner, &buyer, &ours)).unwrap();
    let google = [8, 8, 8, 8];

    send(udp4((mine, 40000), (google, 4000), b"ping"));
    let (back, came) = arrived(&from_phone, Duration::from_secs(5)).expect("an answer");
    assert_eq!((back[6], &back[8..24], &back[24..40]), (4, &ours.octets()[..], &buyer.octets()[..]));
    let inner = &back[40..];
    assert_eq!((&inner[12..16], &inner[16..20]), (&google[..], &mine[..]), "from where it went, to the buyer");
    assert_eq!((&inner[20..22], &inner[22..24]), (&4000u16.to_be_bytes()[..], &40000u16.to_be_bytes()[..]));
    assert_eq!(&inner[28..], &big[..]);
    assert_eq!(came, 2, "in two fragments");
    assert_eq!(*lock(&dialed), [SocketAddr::from((google, 4000))]);
    assert_eq!(used(&seats, "p1"), (28 + 4, 28 + 1250), "the inner packets, both ways");
    send(udp4((mine, 40000), (google, 4000), b"huge"));
    assert!(arrived(&from_phone, Duration::from_secs(1)).is_none(), "too big to go back: dropped, not cut");
    assert_eq!(used(&seats, "p1"), (2 * (28 + 4), 28 + 1250));

    // A place left, and none of these takes it.
    send(udp4((mine, 40000), ([10, 0, 0, 1], 4000), b"ping"));
    send(udp4((mine, 40000), ([192, 168, 43, 1], 53), b"ping"));
    send(syn4((mine, 40000), (google, 25)));
    send(udp4(([100, 64, 0, 9], 40000), (google, 4000), b"ping"));
    assert!(arrived(&from_phone, Duration::from_secs(1)).is_none());
    assert_eq!(lock(&dialed).len(), 1, "nothing dialed: {:?}", lock(&dialed));
    assert_eq!(used(&seats, "p1"), (2 * (28 + 4), 28 + 1250), "nor counted");

    send(udp4((mine, 40001), (google, 4000), b"ping"));
    assert!(arrived(&from_phone, Duration::from_secs(5)).is_some(), "its second flow");
    send(udp4((mine, 40002), (google, 4000), b"ping"));
    assert!(arrived(&from_phone, Duration::from_secs(1)).is_none(), "a flow more than it may have");
    assert_eq!(lock(&dialed).len(), 2);
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// An echo request with `id` and `payload`, in a packet from `from` to
/// `to`; its checksum none, which the kernel writes.
fn echo_request(from: IpAddr, to: IpAddr, id: u16, payload: &[u8]) -> Vec<u8> {
    let kind = if from.is_ipv4() { 8 } else { 128 };
    let icmp = [&[kind, 0, 0, 0][..], &id.to_be_bytes(), &[0, 1], payload].concat();
    match (from, to) {
        (IpAddr::V4(from), IpAddr::V4(to)) => {
            let mut packet = udp4((from.octets(), 0), (to.octets(), 0), &icmp[8..]);
            packet[9] = 1;
            packet[20..].copy_from_slice(&icmp);
            packet
        }
        (IpAddr::V6(from), IpAddr::V6(to)) => ipv6(from, to, 58, &icmp),
        _ => unreachable!(),
    }
}

/// A buyer's pings, small and as big as a tunnel's packet, over IPv4 and
/// IPv6, are answered from where they went, with the buyer's identifier and
/// right checksums, and counted; each identifier takes one of its places.
#[test]
fn a_buyers_pings_are_answered() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let mine = IpAddr::from(crate::exit::inner_ipv4(&buyer.octets()));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    // Android lets every app; Linux, the groups in that range.
    let allowed = runtime.block_on(async { super::ping::socket(true).map(|_| ()) });
    allowed.expect("a ping socket: is this user's group in net.ipv4.ping_group_range?");
    for (from, to, at, proto, header) in [
        (mine, "8.8.8.8", "127.0.0.1:0", 4, 20),
        (IpAddr::from(buyer), "2001:4860::8888", "[::1]:0", 41, 40),
    ] {
        let to: IpAddr = to.parse().unwrap();
        let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
        hold(&seats, "p1", &[buyer], now() + 3600);
        let (carry, from_phone, dialed) = carrying(&seats, at.parse().unwrap(), 2);
        let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(1024);
        runtime.spawn(forward::serve(tunnels, carry.clone()));
        let mut counted = 0;
        for (id, total, pieces) in [(7, 64, 1), (7, 1278, 2), (8, 84, 1)] {
            let payload: Vec<u8> = (0..total - header as u32 - 8).map(|i| i as u8).collect();
            let request = echo_request(from, to, id, &payload);
            assert_eq!(request.len(), total as usize);
            for piece in crate::fragment::split(forward::wrap(proto, &request, &buyer, &ours), 1) {
                to_tunnel.blocking_send(piece).unwrap();
            }
            let (back, came) = arrived(&from_phone, Duration::from_secs(5)).expect("a reply");
            assert_eq!((back[6], &back[24..40], came), (proto as u8, &buyer.octets()[..], pieces));
            let inner = &back[40..];
            let (sender, receiver, pseudo) = match proto {
                4 => {
                    assert_eq!(super::ping::checksum(&[&inner[..20]]), 0, "the header's checksum");
                    (IpAddr::from(<[u8; 4]>::try_from(&inner[12..16]).unwrap()), &inner[16..20], vec![])
                }
                _ => {
                    let pseudo = [&inner[8..40], &[0, 0], &inner[4..6], &[0, 0, 0, 58]].concat();
                    (IpAddr::from(<[u8; 16]>::try_from(&inner[8..24]).unwrap()), &inner[24..40], pseudo)
                }
            };
            assert_eq!((sender, receiver.len()), (to, if proto == 4 { 4 } else { 16 }));
            let icmp = &inner[header..];
            assert_eq!(super::ping::checksum(&[&pseudo, icmp]), 0, "the reply's checksum");
            assert_eq!(icmp[..2], [if proto == 4 { 0 } else { 129 }, 0], "an echo reply");
            assert_eq!((&icmp[4..6], &icmp[6..8]), (&u16::to_be_bytes(id)[..], &[0, 1][..]));
            assert_eq!(icmp[8..], payload[..]);
            counted += u64::from(total);
            assert_eq!(used(&seats, "p1"), (counted, counted), "both ways");
        }
        assert_eq!((carry.open(), lock(&dialed).len()), (2, 2), "a place each");
        to_tunnel.blocking_send(forward::wrap(proto, &echo_request(from, to, 9, b""), &buyer, &ours)).unwrap();
        assert!(arrived(&from_phone, Duration::from_secs(1)).is_none(), "more than it may have at once");
        // No longer carried: its places are given back.
        seats.count("p1", 1 << 40, 0);
        let ended = Instant::now();
        while carry.open() != 0 {
            assert!(ended.elapsed() < Duration::from_secs(8), "its places given back");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// A query of type A for `name`, id 0xbeef.
fn dns_query(name: &str) -> Vec<u8> {
    let mut query = vec![0xbe, 0xef, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        query.push(label.len() as u8);
        query.extend_from_slice(label.as_bytes());
    }
    query.extend_from_slice(&[0, 0, 1, 0, 1]);
    query
}

/// A buyer's query is asked of the phone's resolvers and answered from
/// the phone's address; an answer too big for a mesh packet is a truncated
/// one, and none at all a SERVFAIL.
#[test]
fn a_buyers_query_is_answered_by_the_phones_resolvers() {
    let (ours, buyer): (Ipv6Addr, Ipv6Addr) = (OURS.parse().unwrap(), BUYER.parse().unwrap());
    let upstream = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    upstream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let at = upstream.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok((n, from)) = upstream.recv_from(&mut buf) {
            let mut answer = buf[..n].to_vec();
            answer[2] |= 0x80;
            if answer.windows(3).any(|window| window == b"big") {
                answer.resize(1500, 0);
            }
            let _ = upstream.send_to(&answer, from);
        }
    });
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (to_buyer, answers) = std::sync::mpsc::channel::<Vec<u8>>();
    let to_mesh: Arc<dyn Fn(Vec<u8>) + Send + Sync> = Arc::new(move |packet| {
        let _ = to_buyer.send(packet);
    });
    let (to_dns, queries) = tokio::sync::mpsc::channel(16);
    runtime.spawn(dns::serve(queries, vec![at], ours, to_mesh.clone()));
    let (to_nowhere, unanswerable) = tokio::sync::mpsc::channel(16);
    runtime.spawn(dns::serve(unanswerable, Vec::new(), ours, to_mesh));
    let ask = |to: &tokio::sync::mpsc::Sender<Vec<u8>>, name: &str| {
        to.blocking_send(crate::packet::build_ipv6_udp(buyer.octets(), ours.octets(), 40000, 53, &dns_query(name)))
            .unwrap();
        let packet = answers.recv_timeout(Duration::from_secs(5)).expect("an answer");
        let answer = crate::packet::parse_ipv6_udp(&packet).unwrap();
        assert_eq!((answer.src, answer.dst), (ours.octets(), buyer.octets()));
        assert_eq!((answer.src_port, answer.dst_port), (53, 40000));
        answer.payload.to_vec()
    };
    let answer = ask(&to_dns, "example.org");
    assert_eq!(&answer[..3], &[0xbe, 0xef, 0x81], "the upstream's answer");
    let truncated = ask(&to_dns, "big.example.org");
    assert_eq!(truncated.len(), dns_query("big.example.org").len(), "the question alone");
    assert_eq!(truncated[2] & 0x82, 0x82, "truncated");
    let failed = ask(&to_nowhere, "example.org");
    assert_eq!(failed[3] & 0x0f, 2, "SERVFAIL");
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// The uplink's NAT64 prefix is asked of its resolvers as RFC 7050 has it,
/// and read from what they synthesize; none from a resolver that does not.
#[test]
fn the_uplinks_nat64_prefix_is_found() {
    let resolver = |synthesizes: bool, rcode: u8| {
        let upstream = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        upstream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let at = upstream.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let Ok((n, from)) = upstream.recv_from(&mut buf) else { return };
            let query = &buf[..n];
            assert!(query.windows(9).any(|window| window == b"\x08ipv4only"), "asks for ipv4only.arpa");
            assert_eq!(&query[n - 4..], &[0, 28, 0, 1], "of type AAAA");
            let mut answer = query.to_vec();
            answer[2] |= 0x80;
            answer[3] |= rcode;
            if synthesizes {
                answer[7] = 1;
                answer.extend_from_slice(&[0xc0, 12, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
                answer.extend_from_slice(&"2a00:1:2:3:4:5:c000:aa".parse::<Ipv6Addr>().unwrap().octets());
            }
            let _ = upstream.send_to(&answer, from);
        });
        at
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let found = runtime.block_on(dns::nat64(&[resolver(false, 2), resolver(true, 0)]));
    assert_eq!(found, Some(vec![("2a00:1:2:3:4:5::".parse::<Ipv6Addr>().unwrap(), 96)]));
    assert_eq!(runtime.block_on(dns::nat64(&[resolver(false, 0)])), Some(Vec::new()));
    assert_eq!(runtime.block_on(dns::nat64(&[])), None, "nobody answered");
    assert_eq!(runtime.block_on(dns::nat64(&[resolver(false, 2)])), None, "SERVFAIL");
    runtime.shutdown_timeout(Duration::from_secs(2));
}
