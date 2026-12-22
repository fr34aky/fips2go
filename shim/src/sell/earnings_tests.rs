use std::sync::atomic::Ordering;

use super::*;

/// A directory of a test's own, gone after it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("fips-earnings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sell")).unwrap();
        Scratch(dir)
    }

    fn sell(&self) -> PathBuf {
        self.0.join("sell")
    }

    fn asked(&self, words: &str) -> Value {
        json!({ "dir": self.sell(), "wallet_dir": self.0.join("wallet"), "words": words })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A token is made of what the largest proofs come to, or where there are
/// of a keyset the mint signs with no more, the smallest of those.
#[test]
fn a_part_is_of_few_proofs() {
    let now = |amounts: &[u64]| amounts.iter().map(|amount| (*amount, true)).collect::<Vec<_>>();
    assert_eq!(most(&[]), 0);
    assert_eq!(most(&now(&[1, 4, 2])), 7, "few: all of them");
    let mut many = vec![1; 200];
    many.extend([64, 128]);
    assert_eq!(most(&now(&many)), 192 + (PROOFS as u64 - 2));
    let old = [(8, false), (2, false), (1024, true)];
    assert_eq!(most(&old), 10, "those first");
    const { assert!(PROOFS < fips_exit_payd::wallet::MAX_PROOFS) };
}

/// However the library picks the proofs of a token of that much, or of less
/// (the app's wallet has less room), they are no more than the payment
/// service can ask its mint about: where they make up the sum exactly, and
/// so are handed out as they are.
#[test]
fn the_library_picks_no_more_proofs_than_the_service_can_ask_about() {
    use cdk::nuts::{Proof, SecretKey};
    use cdk::secret::Secret;
    let (old, new) = (Id::from_bytes(&[0; 8]).unwrap(), Id::from_bytes(&[0, 1, 1, 1, 1, 1, 1, 1]).unwrap());
    let powers: Vec<u64> = (0..32).map(|power| 1 << power).collect();
    let fees = [old, new].map(|id| (id, (0, powers.clone()).into())).into();
    let c = SecretKey::generate().public_key();
    let mut dice = 7u64;
    let mut roll = |sides: u64| {
        dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (dice >> 33) % sides
    };
    let mut most_seen = 0;
    for round in 0..300 {
        let olds = [0, 160, 30, 100][round % 4];
        let proofs: Vec<Proof> = (0..160)
            .map(|n| {
                let keyset = if n < olds { old } else { new };
                // Mostly small ones, as many small sales leave.
                let power = roll(9).min(roll(9));
                Proof::new(cdk::Amount::from(1 << power), keyset, Secret::generate(), c)
            })
            .collect();
        let held: Vec<_> = proofs.iter().map(|proof| (proof.amount.to_u64(), proof.keyset_id == new)).collect();
        let most = most(&held);
        for sat in [most, most - roll(most / 2 + 1), 1 + roll(most)] {
            let picked = cdk::wallet::Wallet::select_proofs(sat.into(), proofs.clone(), &vec![new], &fees, false).unwrap();
            let worth: u64 = picked.iter().map(|proof| proof.amount.to_u64()).sum();
            if worth == sat {
                most_seen = most_seen.max(picked.len());
                assert!(picked.len() <= fips_exit_payd::wallet::MAX_PROOFS, "{} for {sat} of {most}", picked.len());
            }
        }
    }
    assert!(most_seen > 8, "nothing was tested: {most_seen}");
}

/// Every mint anything was sold for is opened, each once.
#[test]
fn a_mint_is_opened_once() {
    let names = ["https://a.example", "https://b.example/x", "https://a.example/", "nonsense", "https://a.example"];
    assert_eq!(each_once(names.map(str::to_string).into_iter()), ["https://a.example", "https://b.example/x"]);
}

/// Where nothing was ever sold there is nothing to move, and nothing is
/// made: no wallet, and no seed of one. Without the app's wallet nothing
/// is moved.
#[test]
fn nothing_sold_makes_no_wallet() {
    let _alone = super::super::tests::alone();
    let dir = Scratch::new("none");
    let words = crate::wallet::new_words().unwrap();
    assert_eq!(held(&json!({ "dir": dir.sell() })).unwrap(), json!({ "held": 0, "mints": [] }));
    assert_eq!(collect(&dir.asked(&words)).unwrap()["moved"], 0);
    assert_eq!(std::fs::read_dir(dir.sell()).unwrap().count(), 0, "something was made");
    assert!(collect(&dir.asked("")).unwrap_err().contains("no wallet"));
    assert!(held(&Value::Null).is_err());
}

/// While a move has the wallet, asking what it holds does not wait for it.
#[test]
fn asking_does_not_wait_for_a_move() {
    let _alone = super::super::tests::alone();
    let dir = Scratch::new("moving");
    let _till = lock(&TILL);
    assert_eq!(held(&json!({ "dir": dir.sell() })).unwrap(), json!({ "moving": true }));
}

/// While a session is ending, which may be at work on the wallet, it is not
/// opened by another: a move waits a little for it.
#[test]
fn the_wallet_is_not_opened_while_a_session_ends() {
    let _alone = super::super::tests::alone();
    let dir = Scratch::new("ending");
    ENDING.store(true, Ordering::SeqCst);
    assert_eq!(held(&json!({ "dir": dir.sell() })).unwrap(), json!({ "moving": true }));
    let words = crate::wallet::new_words().unwrap();
    let refused = collect(&dir.asked(&words));
    let ends = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(100));
        ENDING.store(false, Ordering::SeqCst);
    });
    let moved = collect(&dir.asked(&words));
    ends.join().unwrap();
    assert_eq!(refused, Err(STILL_ENDING.to_string()));
    assert_eq!(moved.unwrap()["moved"], 0);
}

/// A session that ends while a step of a move is under way cuts it off: an
/// error, not a panic, and no waiting for ever.
#[test]
fn a_session_that_ends_cuts_a_step_off() {
    let _alone = super::super::tests::alone();
    let dir = Scratch::new("ends");
    let own = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    drop(Store::open(&dir.sell().join("payd.db")).unwrap());
    let site = Arc::new(own.block_on(alone(&dir.sell())).unwrap());
    let till = Till { runtime: own.handle().clone(), site, _own: None };
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        own.shutdown_timeout(Duration::from_secs(2));
    });
    let step = async {
        tokio::time::sleep(Duration::from_secs(600)).await;
        Ok(())
    };
    assert!(till.run(step).unwrap_err().contains("session ended"));
    ends.join().unwrap();
    assert!(till.run(async { Ok(()) }).unwrap_err().contains("session ended"), "nor is one begun after it");
}

/// The app's wallet says how much more it may hold.
#[test]
fn the_wallet_says_its_room() {
    let dir = Scratch::new("room");
    let words = crate::wallet::new_words().unwrap();
    let purse = Purse { dir: &dir.0.join("wallet"), words: &words };
    assert_eq!(purse.room().unwrap(), crate::wallet::CAP_SAT);
}

/// A phone that sold at the mint of `FIPS_TEST_MINT`, for the tests below:
/// fips-exit's `fips-exit-test-mint serve 127.0.0.1:3339`, and with a fee,
/// `… 400`. `FIPS_TEST_MINT=http://… FIPS_TEST_MINT_BIN=…/fips-exit-test-mint
/// cargo test --features sell -- --ignored earnings_`.
///
/// A wallet asks a mint 20 times at once and then once in three seconds
/// (cdk's own limit, kept in its file): so each test has wallets of its own.
struct Phone {
    dir: Scratch,
    words: String,
    url: String,
    bin: String,
    _alone: std::sync::MutexGuard<'static, ()>,
}

impl Phone {
    /// It sold something at the mint once, and holds nothing.
    fn new(name: &str) -> Phone {
        Phone::at(name, std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT"))
    }

    fn at(name: &str, url: String) -> Phone {
        let _alone = super::super::tests::alone();
        let bin = std::env::var("FIPS_TEST_MINT_BIN").expect("FIPS_TEST_MINT_BIN");
        let dir = Scratch::new(name);
        let new = fips_exit_payd::store::NewWithdrawal {
            mint: &url,
            kind: payouts::TOKEN,
            sat: 1,
            cost_most: 1,
            to_whom: "",
            reference: "none",
        };
        let store = Store::open(&dir.sell().join("payd.db")).unwrap();
        let named = store.withdrawal_begin(&new, now()).unwrap();
        store.withdrawal_end(&named, false, 0, now()).unwrap();
        Phone { dir, words: crate::wallet::new_words().unwrap(), url, bin, _alone }
    }

    fn bought(&self, sat: u64) -> String {
        let made = std::process::Command::new(&self.bin).args(["token", &self.url, &sat.to_string()]).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        String::from_utf8(made.stdout).unwrap().trim().to_string()
    }

    /// Buyers paid `sales`: in the selling wallet, as a session leaves it.
    fn sold(&self, sales: &[u64]) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let wallets = Wallets::open(&self.dir.sell(), std::slice::from_ref(&self.url)).await.unwrap();
            wallets.mints[0].reach().await.unwrap();
            for (at, sat) in sales.iter().enumerate() {
                wallets.mints[0].receive(&self.bought(*sat), &format!("sale-{at}")).await.unwrap();
            }
        });
    }

    /// As [`Phone::sold`], in proofs of `each` sat.
    fn sold_in(&self, sat: u64, each: u64) {
        self.sold(&[]);
        let token = self.bought(sat);
        // Its own: a mint signs what follows from a seed once.
        let mut seed = [0; 64];
        seed[..32].copy_from_slice(&self.words.as_bytes()[..32]);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let db = WalletSqliteDatabase::new(&self.dir.sell().join("wallet.db")).await.unwrap();
            let wallet = cdk::wallet::WalletBuilder::new()
                .mint_url(self.url.parse().unwrap())
                .unit(CurrencyUnit::Sat)
                .localstore(Arc::new(db))
                .seed(seed)
                .build()
                .unwrap();
            let ones = cdk::wallet::ReceiveOptions {
                amount_split_target: cdk::amount::SplitTarget::Value(cdk::Amount::from(each)),
                ..Default::default()
            };
            wallet.receive(&token, ones).await.unwrap();
        });
    }

    fn holds(&self) -> u64 {
        held(&json!({ "dir": self.dir.sell() })).unwrap()["held"].as_u64().unwrap()
    }

    fn purse(&self) -> PathBuf {
        self.dir.0.join("wallet")
    }

    fn has(&self) -> u64 {
        let answer = crate::wallet::act(&self.purse(), &self.words, "balance", &json!({}), now());
        assert!(answer["error"].is_null(), "{answer}");
        answer["total"].as_u64().unwrap()
    }

    /// A move cut off once its token of `sat` was made: its text.
    fn cut_off(&self, sat: u64) -> String {
        let _till = lock(&TILL);
        let till = Till::open(&self.dir.sell()).unwrap().unwrap();
        assert_eq!(till.reach(&self.dir.sell(), till.mints().to_vec()), []);
        hand_out(&till, &self.url, sat).unwrap().unwrap().text
    }

    /// A move that goes well: nothing went wrong, no token is out after it,
    /// and of the `before` sat there were, no more than `fees` are gone.
    fn moved(&self, before: u64, fees: u64) -> Value {
        let done = collect(&self.dir.asked(&self.words)).unwrap();
        assert_eq!(done["why"], json!([]), "{done}");
        let store = Store::open(&self.dir.sell().join("payd.db")).unwrap();
        assert_eq!(store.tokens_out(None).unwrap().len(), 0, "still listed as out: {done}");
        assert_eq!(done["left"], self.holds(), "{done}");
        let there = self.has() + self.holds();
        assert!(there <= before && before - there <= fees, "{before} sat, then {there}: {done}");
        done
    }
}

/// The way to the mint of `FIPS_TEST_MINT`, at an address of its own: while
/// `deaf`, what the mint answers to a swap does not arrive.
fn way_to_the_mint(deaf: Arc<std::sync::atomic::AtomicBool>) -> String {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    let mint = std::env::var("FIPS_TEST_MINT").expect("FIPS_TEST_MINT").replace("http://", "");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for from in listener.incoming().flatten() {
            let (mint, deaf) = (mint.clone(), deaf.clone());
            std::thread::spawn(move || {
                let to = TcpStream::connect(mint).unwrap();
                let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let pump = |mut from: TcpStream, mut to: TcpStream, asks: bool| {
                    let (lost, deaf) = (lost.clone(), deaf.clone());
                    std::thread::spawn(move || {
                        let mut bytes = [0; 16 * 1024];
                        while let Ok(n @ 1..) = from.read(&mut bytes) {
                            if asks && bytes.starts_with(b"POST /v1/swap") && deaf.load(Ordering::SeqCst) {
                                lost.store(true, Ordering::SeqCst);
                            }
                            if (asks || !lost.load(Ordering::SeqCst)) && to.write_all(&bytes[..n]).is_err() {
                                break;
                            }
                        }
                        if asks || !lost.load(Ordering::SeqCst) {
                            let _ = to.shutdown(Shutdown::Write);
                        }
                    })
                };
                pump(from.try_clone().unwrap(), to.try_clone().unwrap(), true);
                pump(to, from, false);
            });
        }
    });
    url
}

/// Cut off while the mint was making the token, whose answer never came:
/// it is counted still, and the next move finds what became of it and
/// moves it, with no session to do so.
#[test]
#[ignore]
fn earnings_cut_off_in_the_making_are_found() {
    let deaf = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let phone = Phone::at("making", way_to_the_mint(deaf.clone()));
    phone.sold_in(530, 256);
    let before = phone.holds();
    {
        let _till = lock(&TILL);
        let mut till = Till::open(&phone.dir.sell()).unwrap().unwrap();
        assert_eq!(till.reach(&phone.dir.sell(), till.mints().to_vec()), []);
        deaf.store(true, Ordering::SeqCst);
        // What it runs on ends, as a session's does, or the app.
        let own = till._own.take().unwrap();
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            own.shutdown_timeout(Duration::from_secs(1));
        });
        // Not a sum the wallet has the coins for: they are changed first.
        assert_eq!(hand_out(&till, &phone.url, 300).err(), Some(ENDED.to_string()));
        ends.join().unwrap();
        assert_eq!(till.site.store.tokens_out(None).unwrap().len(), 0, "it was made: nothing is tested");
        assert_eq!(till.begun(&till.mints()[0]).unwrap().len(), 1);
    }
    deaf.store(false, Ordering::SeqCst);
    assert!(phone.holds() >= 300, "what was cut off is not counted: {} of {before}", phone.holds());
    let done = phone.moved(before, 24);
    assert!(done["left"].as_u64().unwrap() <= 12, "{done}");
}

/// Of what a move did before something went wrong, it tells: here one mint
/// is not there, and the other is.
#[test]
#[ignore]
fn earnings_moved_are_told_whatever_else_went_wrong() {
    let phone = Phone::new("told");
    phone.sold(&[200]);
    let gone = "http://127.0.0.1:9";
    // Sold at another mint once, which is gone, with a token out there.
    let new = fips_exit_payd::store::NewWithdrawal {
        mint: gone,
        kind: payouts::TOKEN,
        sat: 40,
        cost_most: 40,
        to_whom: "",
        reference: "none",
    };
    let store = Store::open(&phone.dir.sell().join("payd.db")).unwrap();
    let id = store.withdrawal_begin(&new, now()).unwrap();
    store.withdrawal_token(&id, "cashuBnone", "[]", 40, now()).unwrap();
    let done = collect(&phone.dir.asked(&phone.words)).unwrap();
    assert!(done["moved"].as_u64().unwrap() >= 180, "{done}");
    assert_eq!(done["moved"], phone.has(), "{done}");
    assert!(done["why"][0].as_str().unwrap().starts_with(gone), "{done}");
    assert!(done["left"].as_u64().unwrap() >= 40, "what is left there is counted: {done}");
}

/// One token that cannot be taken in is not in the way of what else there
/// is at its mint.
#[test]
#[ignore]
fn earnings_beside_a_token_gone_bad_are_moved() {
    let phone = Phone::new("bad");
    phone.sold(&[400]);
    let new = fips_exit_payd::store::NewWithdrawal {
        mint: &phone.url,
        kind: payouts::TOKEN,
        sat: 40,
        cost_most: 40,
        to_whom: "",
        reference: "none",
    };
    let store = Store::open(&phone.dir.sell().join("payd.db")).unwrap();
    let id = store.withdrawal_begin(&new, now()).unwrap();
    store.withdrawal_token(&id, "cashuBnone", "[]", 40, now()).unwrap();
    let done = collect(&phone.dir.asked(&phone.words)).unwrap();
    assert!(done["moved"].as_u64().unwrap() >= 380, "{done}");
    assert_eq!(done["why"].as_array().unwrap().len(), 1, "{done}");
    assert!(done["left"].as_u64().unwrap() <= 40 + 12, "what was moved is not counted as left: {done}");
}

/// A move whose token the mint took in, but did not say so in time: it is
/// counted still, and the next move finds what became of it. Nothing is
/// missing, and nothing is told twice.
#[test]
#[ignore]
fn slow_earnings_taken_in_unheard_are_not_lost() {
    let deaf = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let phone = Phone::at("unheard", way_to_the_mint(deaf.clone()));
    phone.sold_in(512, 256);
    let before = phone.holds();
    deaf.store(true, Ordering::SeqCst);
    let cut = collect(&phone.dir.asked(&phone.words)).unwrap();
    assert_eq!((&cut["moved"], cut["why"].as_array().unwrap().len()), (&json!(0), 1), "{cut}");
    assert!(cut["left"].as_u64().unwrap() >= before - 12, "counted no more: {cut}");
    deaf.store(false, Ordering::SeqCst);
    let done = phone.moved(before, 24);
    assert_eq!(done["moved"], phone.has(), "what was finished is told too: {done}");
}

/// A token the payment service could not read is struck off all the same
/// once the app's wallet has it.
#[test]
#[ignore]
fn earnings_in_a_token_that_was_not_read_are_struck_off() {
    let phone = Phone::new("unread");
    phone.sold(&[500]);
    let before = phone.holds();
    let text = phone.cut_off(200);
    let store = Store::open(&phone.dir.sell().join("payd.db")).unwrap();
    let id = store.tokens_out(None).unwrap()[0].id.clone();
    store.withdrawal_token(&id, &text, "[]", 200, now()).unwrap();
    phone.moved(before, 24);
}

/// Earnings at a mint the app's wallet takes nothing of stay as they are:
/// no token is made of them.
#[test]
fn a_mint_the_wallet_does_not_take_is_left_alone() {
    let _alone = super::super::tests::alone();
    let dir = Scratch::new("http");
    let store = Store::open(&dir.sell().join("payd.db")).unwrap();
    let new = fips_exit_payd::store::NewWithdrawal {
        mint: "http://mint.example.onion",
        kind: payouts::TOKEN,
        sat: 40,
        cost_most: 40,
        to_whom: "",
        reference: "none",
    };
    let id = store.withdrawal_begin(&new, now()).unwrap();
    store.withdrawal_token(&id, "cashuBnone", "[]", 40, now()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    drop(runtime.block_on(Wallets::open(&dir.sell(), &[])).unwrap());
    let words = crate::wallet::new_words().unwrap();
    let done = collect(&dir.asked(&words)).unwrap();
    assert_eq!((&done["moved"], &done["left"]), (&json!(0), &json!(40)), "{done}");
    assert!(done["why"][0].as_str().unwrap().contains("https://"), "{done}");
}

/// A move ends in time, and says that there is more.
#[test]
fn a_move_says_that_its_time_is_over() {
    let mut tally = Tally { moved: 0, full: false, why: vec![], begun: Instant::now(), parts: 0 };
    for _ in 0..PARTS {
        tally.one_more().unwrap();
    }
    assert!(tally.one_more().unwrap_err().contains("more"));
}

/// All of it, with no session under way.
#[test]
#[ignore]
fn earnings_are_moved_to_the_wallet() {
    let phone = Phone::new("all");
    phone.sold(&[100, 250]);
    let before = phone.holds();
    assert!(before >= 340, "{before}");
    let done = phone.moved(before, 12);
    assert_eq!(done["moved"], phone.has(), "{done}");
    assert!(done["left"].as_u64().unwrap() <= 12, "{done}");
}

/// Cut off once the token was made: the next move takes it in.
#[test]
#[ignore]
fn earnings_cut_off_on_the_way_are_taken_in() {
    let phone = Phone::new("made");
    phone.sold(&[500]);
    let before = phone.holds();
    phone.cut_off(300);
    assert!(phone.holds() >= before - 12, "what is out is still counted: {} of {before}", phone.holds());
    let done = phone.moved(before, 16);
    assert!(done["left"].as_u64().unwrap() <= 12, "{done}");
}

/// Cut off once the app's wallet had taken it: not twice, and no trouble.
#[test]
#[ignore]
fn earnings_taken_in_before_are_not_taken_twice() {
    let phone = Phone::new("taken");
    phone.sold(&[500]);
    let before = phone.holds();
    let token = phone.cut_off(150);
    let taken = Purse { dir: &phone.purse(), words: &phone.words }.take(&token).unwrap();
    let done = phone.moved(before, 16);
    assert_eq!(done["moved"].as_u64().unwrap() + taken, phone.has(), "{done}");
}

/// More proofs than one token may have go in several.
#[test]
#[ignore]
fn earnings_of_many_proofs_are_moved_in_parts() {
    let phone = Phone::new("many");
    phone.sold_in(150, 1);
    let before = phone.holds();
    assert!(before > 140, "in proofs of 1 sat: {before}");
    let done = phone.moved(before, 150);
    assert!(done["moved"].as_u64().unwrap() > 0, "{done}");
    assert!(done["left"].as_u64().unwrap() <= 12, "{done}");
}

/// No token has more proofs than the payment service asks its mint about,
/// what the mint takes for them included.
#[test]
#[ignore]
fn earnings_go_in_tokens_the_service_can_ask_about() {
    let phone = Phone::new("proofs");
    phone.sold_in(400, 1);
    let _till = lock(&TILL);
    let till = Till::open(&phone.dir.sell()).unwrap().unwrap();
    assert_eq!(till.reach(&phone.dir.sell(), till.mints().to_vec()), []);
    let part = part(&till, &phone.dir.sell(), &phone.url).unwrap();
    let token = hand_out(&till, &phone.url, part).unwrap().unwrap().text;
    let (token, _) = fips_exit_payd::wallet::parse(&token).unwrap();
    let look = till.runtime.block_on(till.mints()[0].look(&token));
    let proofs = look.map(|look| serde_json::from_str::<Vec<String>>(&look.inputs).unwrap().len());
    eprintln!("a part of {part} sat: {proofs:?} proofs");
    assert!(proofs.is_ok(), "the service cannot describe it");
}

/// No more than the wallet has room for; the rest stays.
#[test]
#[ignore]
fn earnings_over_the_wallets_most_stay() {
    let phone = Phone::new("cap");
    let most = crate::wallet::CAP_SAT;
    phone.sold(&[most, 700]);
    let done = phone.moved(phone.holds(), 100);
    assert_eq!(done["full"], true, "{done}");
    assert!(phone.has() <= most, "{} over the most", phone.has());
    assert!(done["left"].as_u64().unwrap() >= 500, "{done}");
}
