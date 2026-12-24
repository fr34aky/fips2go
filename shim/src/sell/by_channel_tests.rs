//! A buyer paying a session by channel, end to end, at a real mint
//! (`FIPS_TEST_MINT`, as [`super::earnings`]'s tests): the app's own payer
//! against the app's own session.

use std::io::{Read, Write};

use fips_exit_payd::store::ChannelTest;

use super::tests::{NPUB, within};
use super::*;
use crate::channel::Payer;
use crate::shop::{Answer, Failed, Kept, Shop};

struct Sold {
    dir: PathBuf,
    url: String,
    at: SocketAddr,
    _alone: MutexGuard<'static, ()>,
}

impl Drop for Sold {
    fn drop(&mut self) {
        end(None, None, Duration::ZERO);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn token(url: &str, sat: u64) -> String {
    let bin = std::env::var("FIPS_TEST_MINT_BIN").expect("FIPS_TEST_MINT_BIN");
    let made = std::process::Command::new(bin).args(["token", url, &sat.to_string()]).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    String::from_utf8(made.stdout).unwrap().trim().to_string()
}

impl Sold {
    /// A session of `hours` at the test mint, reached at `url`, which it
    /// knows to do what a channel rests on.
    fn new(name: &str, hours: u64, url: String) -> Sold {
        let _alone = super::tests::alone();
        let dir = std::env::temp_dir().join(format!("fips-sell-channel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sell")).unwrap();
        let mut sold = Sold { dir, url, at: "[::1]:0".parse().unwrap(), _alone };
        sold.start(hours, true);
        sold
    }

    fn sell(&self) -> PathBuf {
        self.dir.join("sell")
    }

    /// `knows`: the mint is known to do what a channel rests on; or else the
    /// wallet holds 100 sat, to find out with.
    fn start(&mut self, hours: u64, knows: bool) {
        let asked = json!({
            "dir": self.sell(), "until": now() + hours * 3600, "bytes": 4_000_000_000u64,
            "price_msat_per_gb": 100_000, "packages": "1gb-1h:1GB:100:1h", "mints": [self.url],
        });
        let asked: Start = serde_json::from_value(asked).unwrap();
        let config = config(&asked).unwrap();
        super::tests::under_way_as(&self.sell(), asked.until, asked.bytes, KEPT_AHEAD, config);
        let selling = lock(&SELLING);
        let selling = selling.as_ref().unwrap();
        let service = selling.service.clone();
        let mint = service.site.desk.as_ref().unwrap().wallets.mints[0].clone();
        self.at = selling.runtime.block_on(async {
            mint.reach().await.unwrap();
            let passed = ChannelTest {
                mint: mint.name.clone(),
                version: mint.version(),
                state: "passed".into(),
                at: now(),
                said: String::new(),
                material: None,
            };
            if knows {
                service.site.store.channel_test_put(&passed).unwrap();
                service.site.desk.as_ref().unwrap().channels.passed(&mint.name, &mint.version());
            } else {
                mint.receive(&token(&self.url, 100), "sale-0").await.unwrap();
            }
            let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(async move { service.serve(listener, |_| true).await });
            at
        });
    }

    fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Answer, Failed> {
        let body = body.map(Value::to_string).unwrap_or_default();
        let answer = (|| {
            let mut to = std::net::TcpStream::connect(self.at)?;
            to.set_read_timeout(Some(Duration::from_secs(20)))?;
            write!(
                to,
                "{method} {path} HTTP/1.1\r\nHost: {NPUB}.fips:{PAY_PORT}\r\nConnection: close\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )?;
            let mut answer = String::new();
            to.read_to_string(&mut answer)?;
            Ok::<_, std::io::Error>(answer)
        })();
        let answer = answer.map_err(|e| Failed::NotKnown(e.to_string()))?;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or_else(|| Failed::NotKnown("cut off".into()))?;
        let status = head.split(' ').nth(1).and_then(|status| status.parse().ok()).unwrap();
        Ok(Answer { status, body: serde_json::from_str(body).unwrap_or(Value::Null) })
    }

    /// Do `what` as the buyer.
    fn buyer<T>(&self, what: impl FnOnce(&Payer) -> T) -> T {
        let shop = Shop {
            ask: &|method, path, body| self.ask(method, path, body),
            npub: NPUB,
            kept: Kept::at(&self.dir.join("buyer"), NPUB),
            now: now(),
            pace: Duration::from_millis(100),
            exit: None,
            certificates: &|_| (Vec::new(), 0, 0),
        };
        let journal = fips_exit_pay::kept::Kept::at(Some(&self.dir.join("channels").display().to_string()), &|_| None);
        what(&Payer { shop: &shop, journal })
    }

    fn earned(&self) -> Value {
        earnings::held(&json!({ "dir": self.sell() })).unwrap()
    }
}

/// A session of three hours takes a channel, for no more than it can still
/// carry; paid into, the money is owed, and in the selling wallet once the
/// session was stopped; and what was not paid comes home to the buyer, with
/// the exit gone.
#[test]
#[ignore]
fn earnings_by_channel_are_collected_as_a_session_ends() {
    let sold = Sold::new("ends", 3, std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT"));
    let token = token(&sold.url, 200);
    sold.buyer(|payer| {
        let shown = payer.shown().unwrap();
        assert_eq!((&shown["offer"]["hours"], shown["offer"]["capacity_most"].as_u64()), (&json!([2, 3]), Some(400)));
        payer.open(Some(&token), Some(150), None, false, None).unwrap();
        let paid = payer.pay(60).unwrap();
        assert_eq!(paid["view"]["balance"], 60, "{paid}");
        assert!(paid["view"]["balance_most"].as_u64() >= Some(60), "{paid}");
    });
    let status = act("status", &Value::Null);
    assert!(status["closes"].as_u64() > Some(now()) && status["left"]["sat"] == 0, "{status}");
    let before = sold.earned();
    assert_eq!((&before["held"], &before["owed"]["sat"]), (&json!(0), &json!(60)), "{before}");
    assert!(before["owed"]["until"].as_u64().unwrap() < now() + 3 * 3600);
    assert_eq!(act("stop", &json!({ "forget": true })), json!({}));
    let after = sold.earned();
    assert_eq!(after["owed"]["sat"], 0, "{after}");
    assert!((55..=60).contains(&after["held"].as_u64().unwrap()), "found at a mint paid by channel alone: {after}");
    let home = sold.buyer(|payer| payer.close()).unwrap();
    assert!((130..=140).contains(&home["home_sat"].as_u64().unwrap()), "{home}");
}

/// What a mint's test locked, cut off with its session, comes back as what
/// was earned is moved, with no session: after 10 minutes at the most.
#[test]
#[ignore]
fn slow_coins_of_a_test_cut_off_come_back() {
    let url = std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT");
    let mut sold = Sold::new("test", 3, url.clone());
    end(None, None, Duration::ZERO);
    let _ = std::fs::remove_dir_all(sold.sell());
    std::fs::create_dir_all(sold.sell()).unwrap();
    sold.start(3, false);
    let store = fips_exit_payd::store::Store::open(&sold.sell().join("payd.db")).unwrap();
    let cut = || store.channel_test(&url).unwrap().is_some_and(|test| test.material.is_some());
    // The service looks for a mint to test every minute or so.
    let begun = std::time::Instant::now();
    while !cut() {
        assert!(begun.elapsed() < Duration::from_secs(100), "no test began");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(act("stop", &json!({ "forget": true })), json!({}));
    assert_eq!(sold.earned()["locked"], true);
    let held = sold.earned()["held"].as_u64().unwrap();
    assert!(cut() && held < 100, "nothing was locked: {held}");
    let words = crate::wallet::new_words().unwrap();
    let asked = json!({ "dir": sold.sell(), "wallet_dir": sold.dir.join("wallet"), "words": words });
    let begun = std::time::Instant::now();
    let mut moved = 0;
    while cut() && begun.elapsed() < Duration::from_secs(780) {
        moved += act("collect", &asked)["moved"].as_u64().unwrap();
        std::thread::sleep(Duration::from_secs(20));
    }
    moved += act("collect", &asked)["moved"].as_u64().unwrap();
    assert!(!cut() && moved > held && moved >= 90, "{held} held, {moved} moved, after {:?}", begun.elapsed());
}

/// A session that ends with its mint away has what it was paid still to
/// collect, says so, and a try without a session, once the mint is there
/// again, collects it.
#[test]
#[ignore]
fn earnings_by_channel_not_collected_are_later() {
    let away = Arc::new(AtomicBool::new(false));
    let sold = Sold::new("later", 3, earnings::tests::way_to_the_mint_while(away.clone()));
    let token = token(&sold.url, 200);
    sold.buyer(|payer| {
        payer.open(Some(&token), Some(150), None, false, None).unwrap();
        payer.pay(60).unwrap();
    });
    away.store(true, Ordering::SeqCst);
    let begun = std::time::Instant::now();
    let ends = std::thread::spawn(|| act("stop", &Value::Null));
    std::thread::sleep(Duration::from_millis(500));
    let terms = sold.ask("GET", "/v1/terms", None).unwrap();
    assert_eq!(terms.body["packages"].as_array().map_or(0, Vec::len), 0, "nothing sold as it ends: {}", terms.body);
    assert_eq!(act("status", &Value::Null), json!({ "selling": false, "closing": true }));
    let dir = json!({ "dir": sold.sell() });
    assert_eq!(act("start", &json!({
        "dir": sold.sell(), "until": now() + 3600, "bytes": 1, "price_msat_per_gb": 1, "packages": "", "mints": [],
    })), json!({ "error": COLLECTING }));
    assert_eq!(ends.join().unwrap(), json!({}));
    assert!(begun.elapsed() < Duration::from_secs(11), "{:?}", begun.elapsed());
    assert_eq!(act("status", &Value::Null), json!({ "selling": false }));
    assert_eq!(act("owed", &dir)["sat"], 60);
    // Days later an open channel is its payer's; one the mint was asked to
    // close may be the phone's.
    let store = fips_exit_payd::store::Store::open(&sold.sell().join("payd.db")).unwrap();
    let state = store.channels_live().unwrap()[0].state.clone();
    let late = earnings::owed(&store, now() + 5 * 86_400).unwrap();
    assert_eq!(late["sat"], if state == "open" { 0 } else { 60 }, "{state}");
    assert!(late["until"].is_null(), "long past: {late}");
    drop(store);
    // A try makes way for a session that is to start, whose node is not there.
    let trying = {
        let dir = dir.clone();
        std::thread::spawn(move || act("close", &dir))
    };
    within("collecting", &|| COLLECTS.load(Ordering::SeqCst));
    let begun = std::time::Instant::now();
    let asked = json!({
        "dir": sold.sell(), "until": now() + 3600, "bytes": 1, "price_msat_per_gb": 1, "packages": "", "mints": [],
    });
    assert_eq!(act("start", &asked), json!({ "error": "the node is not running" }));
    assert!(begun.elapsed() < COLLECTS_WAIT, "{:?}", begun.elapsed());
    assert_eq!(trying.join().unwrap()["sat"], 60);
    away.store(false, Ordering::SeqCst);
    assert_eq!(act("close", &dir), json!({ "sat": 0, "until": null }));
    assert!((55..=60).contains(&sold.earned()["held"].as_u64().unwrap()), "{}", sold.earned());
    assert_eq!(act("close", &dir)["sat"], 0, "again");
}
