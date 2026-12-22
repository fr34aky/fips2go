use std::collections::VecDeque;
use std::time::Instant;

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

use super::*;
use crate::meshhttp::Device;

/// Held by the tests that touch what a session under way is (the bridge's
/// gate, the session itself): one at a time.
static ALONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    lock(&ALONE)
}

const OURS: &str = "fd14::1";
const BUYER: &str = "fd99::2";
const NPUB: &str = "npub1example";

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

/// While selling, a TCP packet to the payment service is taken: to the
/// service from a peer on the Wi-Fi, dropped from anyone else. Any other
/// packet, and every packet while nothing is sold, is given back.
#[test]
fn the_bridge_gives_the_payment_service_its_packets() {
    let _alone = alone();
    let (ours, buyer, stranger) = (OURS.parse().unwrap(), BUYER.parse().unwrap(), "fd77::7".parse().unwrap());
    let to_service = tcp_to(buyer, ours, PAY_PORT);
    assert!(claim(to_service.clone()).is_some(), "nothing sold");
    let (to_stack, mut stack) = tokio::sync::mpsc::channel(8);
    *GATE.write().unwrap() = Some(Gate { ours, allowed: [buyer].into(), to_stack });
    ON.store(true, Ordering::SeqCst);
    assert_eq!(claim(to_service.clone()), None);
    assert_eq!(stack.try_recv().ok(), Some(to_service));
    assert_eq!(claim(tcp_to(stranger, ours, PAY_PORT)), None, "dropped");
    assert!(stack.try_recv().is_err(), "not given to the service");
    for other in [tcp_to(buyer, ours, 443), tcp_to(buyer, stranger, PAY_PORT)] {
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
    let exit = Exit { npub: NPUB.into(), address: OURS.parse().unwrap(), name: String::new(), about: String::new(), country: None };
    let seats = Arc::new(Seats::new(Session { until, cap: 1 << 40, used: 0 }));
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
    runtime.spawn(look_around(id, seats.clone(), dir.to_path_buf(), mark));
    *lock(&SELLING) = Some(Selling { id, runtime, service, seats: seats.clone(), dir: dir.to_path_buf() });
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
    let within = |what: &str, done: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}: not in 10 seconds");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    seats.count("p1", KEPT_AHEAD / 4, 0);
    std::thread::sleep(REFRESH + Duration::from_millis(500));
    assert_eq!(kept_for(&dir, until), None, "not half of it yet: nothing written");
    seats.count("p1", KEPT_AHEAD / 4, 0);
    within("written ahead", &|| kept_for(&dir, until) == Some(KEPT_AHEAD / 2 + KEPT_AHEAD));
    end(Some(id + 1000));
    assert_eq!(act("status", &Value::Null)["selling"], true, "another session's end");
    within("ended at its end", &|| act("status", &Value::Null) == json!({ "selling": false }));
    assert!(now() >= until);
    // Written once the session is taken off, which status already says.
    within("what it carried, as it ended", &|| kept_for(&dir, until) == Some(KEPT_AHEAD / 2));
    let _ = std::fs::remove_dir_all(&dir);
}
