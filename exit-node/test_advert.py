"""Unit tests for advert.py: python3 -I -m unittest discover -s exit-node"""

import hashlib
import json
import os
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import advert as a  # noqa: E402
import exitctl as x  # noqa: E402

KEY = bytes.fromhex("0000000000000000000000000000000000000000000000000000000000000003")
ZERO = bytes(32)


class Schnorr(unittest.TestCase):
    def test_bip340_vector_0(self):
        self.assertEqual(
            a.pubkey(KEY).hex().upper(),
            "F9308A019258C31049344F85F89D5229B531C845836F99B08601F113BCE036F9",
        )
        sig = a.sign(ZERO, KEY, ZERO)
        self.assertEqual(
            sig.hex().upper(),
            "E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA8215"
            "25F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0",
        )
        self.assertTrue(a.verify(ZERO, a.pubkey(KEY), sig))

    def test_a_changed_message_key_or_signature_does_not_verify(self):
        msg = hashlib.sha256(b"advert").digest()
        sig = a.sign(msg, KEY, os.urandom(32))
        pub = a.pubkey(KEY)
        self.assertTrue(a.verify(msg, pub, sig))
        self.assertFalse(a.verify(hashlib.sha256(b"other").digest(), pub, sig))
        self.assertFalse(a.verify(msg, a.pubkey(bytes(31) + b"\x05"), sig))
        self.assertFalse(a.verify(msg, pub, sig[:-1] + bytes([sig[-1] ^ 1])))
        self.assertFalse(a.verify(msg, pub, sig[:40]))

    def test_a_key_outside_the_group_is_refused(self):
        for bad in (ZERO, bytes.fromhex("ff" * 32)):
            with self.assertRaises(a.AdvertError):
                a.pubkey(bad)


class KeyFile(unittest.TestCase):
    def read(self, text):
        with tempfile.NamedTemporaryFile("w", suffix=".key") as f:
            f.write(text)
            f.flush()
            return a.read_key(f.name)

    def test_hex_and_nsec_give_the_same_key(self):
        self.assertEqual(self.read(KEY.hex() + "\n"), KEY)
        # The nsec of that key, built with the same bech32 exitctl checks.
        nsec = "nsec1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsmhltgl"
        self.assertEqual(self.read(nsec + "\n"), bytes(31) + b"\x01")

    def test_a_typo_or_an_npub_is_not_a_key(self):
        for bad in ("nsec1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsmhltgx",
                    "npub12yu4dny6chzwghtq68ygmkyj7ugz93e403skz3y075mykjsheg7sp0yyzz", "", "abc"):
            with self.assertRaises(a.AdvertError):
                self.read(bad)


class Event(unittest.TestCase):
    def event(self, **kw):
        args = dict(access="open", name="My exit", about="Zurich", ttl=10800, now=1_800_000_000, aux=ZERO)
        args.update(kw)
        return a.build_event(KEY, **args)

    def test_shape_id_and_signature(self):
        e = self.event()
        self.assertEqual(e["kind"], 30078)
        self.assertEqual(e["content"], "")
        self.assertEqual(e["pubkey"], a.pubkey(KEY).hex())
        self.assertEqual(
            e["tags"],
            [["d", "fips-exit"], ["v", "1"], ["access", "open"], ["name", "My exit"],
             ["about", "Zurich"], ["expiration", "1800010800"]],
        )
        body = json.dumps([0, e["pubkey"], e["created_at"], 30078, e["tags"], ""], separators=(",", ":"),
                          ensure_ascii=False)
        self.assertEqual(e["id"], hashlib.sha256(body.encode()).hexdigest())
        self.assertTrue(a.verify(bytes.fromhex(e["id"]), bytes.fromhex(e["pubkey"]), bytes.fromhex(e["sig"])))

    def test_name_and_about_are_optional_and_tidied(self):
        e = self.event(name="", about="")
        self.assertEqual([t[0] for t in e["tags"]], ["d", "v", "access", "expiration"])
        e = self.event(name="  two\n lines\t", about="")
        self.assertIn(["name", "two lines"], e["tags"])
        self.assertIn(["name", "Zürich ☕"], self.event(name="Zürich ☕")["tags"])

    def test_a_country_goes_after_the_note(self):
        e = self.event(country="CH")
        self.assertEqual(
            e["tags"],
            [["d", "fips-exit"], ["v", "1"], ["access", "open"], ["name", "My exit"],
             ["about", "Zurich"], ["country", "CH"], ["expiration", "1800010800"]],
        )
        self.assertNotIn("country", [t[0] for t in self.event()["tags"]])
        # As fips-exit writes it (payd/proto/vectors/advert.json, "an open
        # exit that says only where it is"): the same tags, in the same order.
        e = self.event(name="", about="", country="IS")
        self.assertEqual(
            e["tags"],
            [["d", "fips-exit"], ["v", "1"], ["access", "open"], ["country", "IS"], ["expiration", "1800010800"]],
        )

    # fips-exit's list (payd/proto/vectors/advert.json, "countries"), as it
    # is there: the two publishers take and refuse the same codes.
    FIPS_EXIT_COUNTRIES = (
        "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI "
        "BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN "
        "CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK "
        "FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM "
        "HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN "
        "KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK "
        "ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP "
        "NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW "
        "SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF "
        "TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI "
        "VN VU WF WS YE YT ZA ZM ZW"
    )

    def test_the_countries_are_the_ones_assigned(self):
        self.assertEqual(sorted(a.COUNTRIES), self.FIPS_EXIT_COUNTRIES.split(" "))
        self.assertEqual(len(a.COUNTRIES), 249)
        self.assertTrue(all(len(c) == 2 and c.isascii() and c.isupper() for c in a.COUNTRIES))
        for code in ("DE", "IS", "US", "CH", "ZW", "AX"):
            self.assertEqual(a.check_country(code), code)
        self.assertEqual(a.check_country(""), "")

    def test_bad_input_is_refused(self):
        for kw in (dict(access="paid"), dict(name="x" * 41), dict(about="x" * 201),
                   dict(name="bell\x07"), dict(ttl=60), dict(ttl=31 * 86400),
                   dict(country="ch"), dict(country="CHE"), dict(country="EU"), dict(country="UK"),
                   dict(country="XX"), dict(country="C"), dict(country=" CH"), dict(country="ＣＨ")):
            with self.assertRaises(a.AdvertError, msg=kw):
                self.event(**kw)


class Relays(unittest.TestCase):
    NPUB = "npub12yu4dny6chzwghtq68ygmkyj7ugz93e403skz3y075mykjsheg7sp0yyzz"

    def test_urls(self):
        self.assertEqual(a.parse_relay("wss://relay.example.org"), (True, "relay.example.org", 443, "/", None))
        self.assertEqual(a.parse_relay("ws://10.0.0.5:7777/nostr"), (False, "10.0.0.5", 7777, "/nostr", None))
        self.assertEqual(
            a.parse_relay(f"ws://{self.NPUB}.fips:7777"), (False, f"{self.NPUB}.fips", 7777, "/", self.NPUB)
        )

    def test_bad_urls_are_refused(self):
        for bad in ("relay.example.org", "http://relay.example.org", "wss://relay.example.org:99999",
                    "ws://home.fips", f"wss://{self.NPUB}.fips", "wss://exa mple.org", "wss://x/ y"):
            with self.assertRaises(a.AdvertError, msg=bad):
                a.parse_relay(bad)

    def test_the_list_needs_one_relay_and_has_a_ceiling(self):
        self.assertEqual(a.parse_relays("wss://a.example, ws://b.example"), ["wss://a.example", "ws://b.example"])
        with self.assertRaises(a.AdvertError):
            a.parse_relays("")
        self.assertEqual(len(a.parse_relays(" ".join(f"wss://r{i}.example" for i in range(a.MAX_RELAYS)))),
                         a.MAX_RELAYS)
        with self.assertRaises(a.AdvertError):
            a.parse_relays(" ".join(f"wss://r{i}.example" for i in range(a.MAX_RELAYS + 1)))

    def test_default_is_where_the_app_looks_in_its_place(self):
        self.assertEqual(a.parse_relays("default"), a.DEFAULT_RELAYS)
        self.assertEqual(a.parse_relays("wss://mine.example default wss://nos.lol"),
                         ["wss://mine.example", *a.DEFAULT_RELAYS])
        for url in a.DEFAULT_RELAYS:
            a.parse_relay(url)
        self.assertTrue(a.DEFAULT_RELAYS[0].startswith("ws://npub1") and a.DEFAULT_RELAYS[0].endswith(".fips"))
        self.assertLess(len(a.DEFAULT_RELAYS), a.MAX_RELAYS)
        # The shim asks the public ones; the app's Settings hold the mesh one.
        here = pathlib.Path(__file__).resolve().parent
        shim = (here / ".." / "shim" / "src" / "exitfind.rs").read_text()
        for url in a.DEFAULT_RELAYS[1:]:
            self.assertIn(f'"{url}"', shim, url)
        app = here / ".." / "android" / "app" / "src" / "main" / "java" / "org" / "fips" / "android" / "ConfigStore.kt"
        self.assertIn(f'"{a.DEFAULT_RELAYS[0]}"', app.read_text())

    def test_check_command(self):
        self.assertEqual(a.main(["check", "open", "My exit", "", "", "wss://relay.example.org"]), 0)
        self.assertEqual(a.main(["check", "open", "My exit", "", "DE", "wss://relay.example.org"]), 0)
        self.assertEqual(a.main(["check", "open", "My exit", "", ""]), 1)
        self.assertEqual(a.main(["check", "paid", "", "", "", "wss://relay.example.org"]), 1)
        self.assertEqual(a.main(["check", "open", "", "", "Germany", "wss://relay.example.org"]), 1)

    def test_event_command(self):
        import contextlib
        import io
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key:
            key.write(KEY.hex())
            key.flush()
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "CH", "3600"]), 0)
            self.assertIn(["country", "CH"], json.loads(out.getvalue())["tags"])
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "ch", "3600"]), 1)



VECTORS = json.loads(
    (pathlib.Path(__file__).resolve().parent / ".." / "shim" / "src" / "exitfind_vectors.json").read_text()
)
OPERATOR = bytes(31) + b"\x05"
NOW = 1_800_000_000


def operator_event(exit_key, now=NOW, days=182, secret=OPERATOR, **change):
    """The event `operator` prints, signed by `secret` as a signer would,
    with any field of it changed after signing."""
    event = a.operator_unsigned(exit_key, now, days)
    event["pubkey"] = a.pubkey(secret).hex()
    body = json.dumps([0, event["pubkey"], event["created_at"], event["kind"], event["tags"], event["content"]],
                      separators=(",", ":"))
    event["id"] = hashlib.sha256(body.encode()).hexdigest()
    event["sig"] = a.sign(bytes.fromhex(event["id"]), secret, ZERO).hex()
    event.update(change)
    return event


class Operator(unittest.TestCase):
    """Who runs it: as fips-exit's script does it, held to its vectors (the
    shim's copy of them)."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.key = os.path.join(self.dir.name, "fips.key")
        with open(self.key, "w") as f:
            f.write(KEY.hex())
        self.exit = a.pubkey(KEY).hex()

    def tearDown(self):
        self.dir.cleanup()

    def run_command(self, args, now=NOW, stdin=None):
        import contextlib
        import io
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                status = a.operator_command(args, keyfile=self.key, now=now, stdin=stdin)
            except a.AdvertError as e:
                print(f"advert: {e}", file=sys.stderr)
                status = 1
        return status, out.getvalue(), err.getvalue()

    def test_an_npub_is_written_as_exitctl_reads_it(self):
        for key in (KEY, OPERATOR, bytes(range(32))):
            npub = a.npub_of(a.pubkey(key))
            self.assertTrue(npub.startswith("npub1") and len(npub) == 63, npub)
            self.assertEqual(x.npub_to_pubkey(npub), a.pubkey(key))

    def test_the_signature_holds_as_fips_exits_cases_say(self):
        cases = VECTORS["operator"]
        self.assertGreaterEqual(len(cases), 5)
        for case in cases:
            operator = case["operator"]
            self.assertEqual(a.operator_signed(operator, case["exit"]), case["signed"], case["case"])
            self.assertEqual(hashlib.sha256(case["signed"].encode()).hexdigest(), case["id"], case["case"])
            now = operator["created_at"] + 86400
            self.assertEqual(a.operator_holds(operator, case["exit"], now), case["holds"], case["case"])

    def test_the_tag_is_where_fips_exits_cases_put_it(self):
        """The publisher's cases, of an open or allow-list exit: the tags
        written, or none where the operator's fields are not in shape or in
        date. (They check the shape and dates a publisher writes; the
        signature is the reader's to check.)"""
        written = [c for c in VECTORS["write"] if isinstance(c["advert"].get("operator"), dict)
                   and c["advert"]["access"] in a.ACCESS]
        self.assertGreaterEqual(len(written), 5)
        for case in written:
            advert = case["advert"]

            def build():
                return a.build_event(KEY, advert["access"], advert["name"], advert["about"],
                                     advert["expires"] - case["now"], now=case["now"], aux=ZERO,
                                     country=advert.get("country") or "", operator=advert["operator"])
            if case.get("tags") is None:
                with self.assertRaises(a.AdvertError, msg=case["case"]):
                    build()
            else:
                self.assertEqual(build()["tags"], case["tags"], case["case"])
        # The first is a signature that holds, for this exit.
        self.assertTrue(a.operator_holds(written[0]["advert"]["operator"], self.exit, written[0]["now"]))

    def test_the_event_to_sign_is_printed(self):
        status, out, err = self.run_command([])
        self.assertEqual(status, 0, err)
        printed = json.loads(out)
        self.assertEqual(printed, {"kind": 30078, "created_at": NOW, "content": "",
                                   "tags": [["d", "fips-exit-operator"], ["p", self.exit],
                                            ["expiration", str(NOW + 182 * 86400)]]})
        self.assertIn("sign this event with your own Nostr key", err)
        status, out, _ = self.run_command(["--days", "366"])
        self.assertEqual(json.loads(out)["tags"][2], ["expiration", str(NOW + 366 * 86400)])
        for bad in (["--days", "367"], ["--days", "0"], ["--days", "07"], ["--days"], ["--days", "30", "x"],
                    ["signed.json", "--days", "30"], ["one", "two"]):
            status, _, err = self.run_command(bad)
            self.assertEqual(status, 1, bad)
            self.assertIn("advert:", err)

    def test_the_signed_event_is_taken_back_and_kept(self):
        import io
        signed = json.dumps(operator_event(self.exit)).encode()
        status, out, err = self.run_command(["-"], stdin=io.BytesIO(signed))
        self.assertEqual(status, 0, err)
        self.assertIn(a.npub_of(a.pubkey(OPERATOR)), out)
        kept = os.path.join(self.dir.name, "operator.json")
        with open(kept) as f:
            self.assertEqual(json.load(f), json.loads(signed))
        self.assertEqual(os.stat(kept).st_mode & 0o777, 0o644)
        # And from a file; printing again says who is named now.
        path = os.path.join(self.dir.name, "signed.json")
        with open(path, "wb") as f:
            f.write(signed)
        self.assertEqual(self.run_command([path])[0], 0)
        _, _, err = self.run_command([])
        self.assertIn(f"now named: {a.npub_of(a.pubkey(OPERATOR))}", err)

    def test_what_does_not_hold_is_not_taken(self):
        import io
        other = a.pubkey(bytes(31) + b"\x09").hex()
        bad = {
            "for another exit": operator_event(other),
            "with the exit's own key": operator_event(self.exit, secret=KEY),
            "with an id that is not its hash": operator_event(self.exit, id="0" * 64),
            "with a signature that is not its key's": operator_event(self.exit, sig="0" * 128),
            "run out": operator_event(self.exit, now=NOW - 200 * 86400),
            "for longer than 366 days": operator_event(self.exit, days=367),
            "too short for an advert": operator_event(self.exit, now=NOW - 182 * 86400 + 3600),
            "signed ahead of this clock": operator_event(self.exit, now=NOW + 3600),
            "not signed": a.operator_unsigned(self.exit, NOW, 182),
            "another kind": operator_event(self.exit, kind=1),
        }
        for why, event in bad.items():
            status, _, err = self.run_command(["-"], stdin=io.BytesIO(json.dumps(event).encode()))
            self.assertEqual(status, 1, why)
            self.assertIn("not taken", err, why)
        for text in (b"not json", b"[1, 2]", b"{" * 100000):
            status, _, err = self.run_command(["-"], stdin=io.BytesIO(text))
            self.assertEqual(status, 1, text[:10])
        self.assertFalse(os.path.exists(os.path.join(self.dir.name, "operator.json")))

    def test_each_advert_names_the_operator_while_it_holds_and_says_when_it_runs_out(self):
        kept = os.path.join(self.dir.name, "operator.json")
        # Nothing kept: no operator, and nothing to say.
        event, note = a.signed_advert(self.key, "open", "", "", "", 10800, now=NOW)
        self.assertEqual((note, [t for t in event["tags"] if t[0] == "p"]), (None, []))
        with open(kept, "w") as f:
            json.dump(operator_event(self.exit), f)
        event, note = a.signed_advert(self.key, "open", "", "", "DE", 10800, now=NOW)
        self.assertIsNone(note)
        tag = event["tags"][-2]
        self.assertEqual(tag[:4], ["p", a.pubkey(OPERATOR).hex(), "", "operator"])
        self.assertEqual(event["tags"][-3], ["country", "DE"])
        operator = {"key": tag[1], "created_at": int(tag[4]), "expiration": int(tag[5]), "sig": tag[6]}
        self.assertTrue(a.operator_holds(operator, event["pubkey"], NOW))
        self.assertTrue(a.verify(bytes.fromhex(event["id"]), bytes.fromhex(event["pubkey"]),
                                 bytes.fromhex(event["sig"])))
        # From 30 days before it runs out, each advert says so.
        late = NOW + 182 * 86400 - 20 * 86400
        event, note = a.signed_advert(self.key, "open", "", "", "", 10800, now=late)
        self.assertTrue(any(t[0] == "p" for t in event["tags"]))
        self.assertIn("sign again before then", note)
        # Once it runs out before the advert would, the advert names nobody.
        event, note = a.signed_advert(self.key, "open", "", "", "", 10800, now=NOW + 182 * 86400 - 3600)
        self.assertFalse(any(t[0] == "p" for t in event["tags"]))
        self.assertIn("names no operator", note)
        # A file that is no such event names nobody either, and says why.
        with open(kept, "w") as f:
            f.write("{not json")
        event, note = a.signed_advert(self.key, "open", "", "", "", 10800, now=NOW)
        self.assertFalse(any(t[0] == "p" for t in event["tags"]))
        self.assertIn("names no operator", note)

    def test_an_advert_never_names_an_operator_that_does_not_hold(self):
        held = a.operator_of(operator_event(self.exit), self.exit, NOW)
        for why, operator in {
            "the exit itself": dict(held, key=self.exit),
            "running out first": dict(held, expiration=NOW + 3600),
            "not hex": dict(held, sig="x" * 128),
        }.items():
            with self.assertRaises(a.AdvertError, msg=why):
                a.build_event(KEY, "open", "", "", 10800, now=NOW, aux=ZERO, operator=operator)


if __name__ == "__main__":
    unittest.main()
