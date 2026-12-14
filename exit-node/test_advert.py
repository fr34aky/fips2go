"""Unit tests for advert.py: python3 -I -m unittest discover -s exit-node"""

import contextlib
import hashlib
import io
import json
import os
import pathlib
import socket
import struct
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import advert as a  # noqa: E402
import exitctl as x  # noqa: E402

KEY = bytes.fromhex("0000000000000000000000000000000000000000000000000000000000000003")
OPERATOR_KEY = bytes.fromhex("0000000000000000000000000000000000000000000000000000000000000005")
ZERO = bytes(32)
HERE = pathlib.Path(__file__).resolve().parent
# fips-exit's cases (payd/proto/vectors/advert.json and operator.json), as the
# shim holds its reader to them.
ADVERT_VECTORS = json.loads((HERE / ".." / "shim" / "src" / "exitfind_vectors.json").read_text())
OPERATOR_VECTORS = json.loads((HERE / ".." / "shim" / "src" / "exitfind_operator_vectors.json").read_text())


def bech32(hrp: str, data: bytes) -> str:
    """The bech32 of 32 bytes, as an npub or nsec is written."""
    acc, bits, values = 0, 0, []
    for byte in data:
        acc = (acc << 8) | byte
        bits += 8
        while bits >= 5:
            bits -= 5
            values.append((acc >> bits) & 31)
    if bits:
        values.append((acc << (5 - bits)) & 31)
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    poly = x._polymod(expanded + values + [0] * 6) ^ 1  # noqa: SLF001
    return hrp + "1" + "".join(x.CHARSET[c] for c in values + [(poly >> 5 * (5 - i)) & 31 for i in range(6)])


OPERATOR = a.pubkey(OPERATOR_KEY).hex()
OPERATOR_NPUB = bech32("npub", a.pubkey(OPERATOR_KEY))
EXIT = a.pubkey(KEY).hex()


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

    def test_the_operator_goes_after_the_country_as_fips_exit_writes_it(self):
        case = next(c for c in ADVERT_VECTORS["write"] if c["case"] == "an exit that names its operator, after the country")
        ad = case["advert"]
        e = self.event(access=ad["access"], name=ad["name"], about=ad["about"], country=ad["country"],
                       operator=ad["operator"], ttl=ad["expires"] - case["now"], now=case["now"])
        self.assertEqual(e["tags"], case["tags"])
        self.assertNotIn("operator", [t[0] for t in self.event()["tags"]])
        for wrong in ("0A" * 32, OPERATOR_NPUB, "0a" * 31):
            with self.subTest(wrong), self.assertRaises(a.AdvertError):
                self.event(operator=wrong)

    def test_the_operator_is_named_by_its_npub_only(self):
        self.assertEqual(a.check_operator(OPERATOR_NPUB), OPERATOR)
        self.assertEqual(a.check_operator(" " + OPERATOR_NPUB.upper() + "\n"), OPERATOR)
        self.assertEqual(a.check_operator(""), "")
        # A secret key, the key in hex, a typo: refused, and said what it is for.
        for wrong in (bech32("nsec", OPERATOR_KEY), OPERATOR, OPERATOR_NPUB[:-1] + "q", "npub1notreally"):
            with self.subTest(wrong), self.assertRaises(a.AdvertError) as caught:
                a.check_operator(wrong)
            self.assertIn("ADVERT_OPERATOR is the npub of the organization that runs this exit", str(caught.exception))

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
        self.assertEqual(a.main(["check", "open", "My exit", "", "", "", "", "wss://relay.example.org"]), 0)
        self.assertEqual(a.main(["check", "open", "My exit", "", "DE", "", "", "wss://relay.example.org"]), 0)
        self.assertEqual(a.main(["check", "open", "My exit", "", "DE", OPERATOR_NPUB, "100", "wss://relay.example.org"]), 0)
        with contextlib.redirect_stderr(io.StringIO()) as said:
            self.assertEqual(a.main(["check", "open", "My exit", "", "", "", ""]), 1)
            self.assertEqual(a.main(["check", "paid", "", "", "", "", "", "wss://relay.example.org"]), 1)
            self.assertEqual(a.main(["check", "open", "", "", "Germany", "", "", "wss://relay.example.org"]), 1)
            self.assertEqual(a.main(["check", "open", "", "", "", OPERATOR, "", "wss://relay.example.org"]), 1)
        self.assertIn("advert: ADVERT_OPERATOR is the npub of the organization that runs this exit", said.getvalue())
        with contextlib.redirect_stderr(io.StringIO()) as said:
            for bad in ("0", "0100", "100001", "+100", "1e3", "100 Mbit", "１００"):
                self.assertEqual(a.main(["check", "open", "", "", "", "", bad, "wss://relay.example.org"]), 1, bad)
        self.assertIn("advert: ADVERT_UPLINK_MBIT is the uplink's speed in Mbit/s, 1 to 100000", said.getvalue())
        self.assertEqual(a.main(["check", "open", "", "", "", "", "100000", "wss://relay.example.org"]), 0)

    def test_event_command(self):
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key:
            key.write(KEY.hex())
            key.flush()
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "CH", OPERATOR_NPUB, "250", "3600"]), 0)
            tags = json.loads(out.getvalue())["tags"]
            self.assertIn(["country", "CH"], tags)
            self.assertIn(["operator", OPERATOR], tags)
            self.assertIn(["uplink", "250"], tags)
            # After the operator, as fips-exit puts it.
            self.assertEqual([tag[0] for tag in tags][-3:], ["operator", "uplink", "expiration"])
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "ch", "", "", "3600"]), 1)


class LocalRelay:
    """A relay on 127.0.0.1 that does what a test asks of it with each
    connection: `good` takes the advert, `reject` refuses it with a remark
    of two lines, `trickle` sends its upgrade a byte at a time, `pings`
    upgrades and then only pings."""

    GAP = 0.05  # between two bytes or two pings: far under any deadline

    def __init__(self, mode):
        self.mode, self.got_at = mode, None
        self.server = socket.create_server(("127.0.0.1", 0))
        self.url = f"ws://127.0.0.1:{self.server.getsockname()[1]}"
        threading.Thread(target=self._accept, daemon=True).start()

    def close(self):
        self.server.close()

    def _accept(self):
        while True:
            try:
                conn, _ = self.server.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    @staticmethod
    def _exact(conn, n):
        buf = b""
        while len(buf) < n:
            chunk = conn.recv(n - len(buf))
            if not chunk:
                raise OSError("closed")
            buf += chunk
        return buf

    def _frame(self, conn):
        b0, b1 = self._exact(conn, 2)
        n = b1 & 0x7F
        if n == 126:
            (n,) = struct.unpack(">H", self._exact(conn, 2))
        elif n == 127:
            (n,) = struct.unpack(">Q", self._exact(conn, 8))
        mask = self._exact(conn, 4)
        return bytes(b ^ mask[i % 4] for i, b in enumerate(self._exact(conn, n)))

    @staticmethod
    def _text(text):
        data = text.encode()
        assert len(data) < 126
        return bytes([0x81, len(data)]) + data

    def _serve(self, conn):
        with conn:
            try:
                head = b""
                while b"\r\n\r\n" not in head:
                    head += self._exact(conn, 1)
                upgrade = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n" + b"X-Pad: x\r\n" * 20
                if self.mode == "trickle":
                    for byte in upgrade:
                        conn.sendall(bytes([byte]))
                        time.sleep(self.GAP)
                    return
                conn.sendall(upgrade + b"\r\n")
                event = json.loads(self._frame(conn))[1]
                self.got_at = time.monotonic()
                if self.mode == "good":
                    conn.sendall(self._text(json.dumps(["OK", event["id"], True, ""])))
                elif self.mode == "reject":
                    remark = "blocked\nwss://evil.example: accepted"
                    conn.sendall(self._text(json.dumps(["OK", event["id"], False, remark])))
                elif self.mode == "pings":
                    while True:
                        conn.sendall(b"\x89\x00")
                        time.sleep(self.GAP)
            except OSError:
                pass


class Publishing(unittest.TestCase):
    """Each relay has one deadline for all of it, and the relays are asked
    at once: a relay that answers a byte at a time, or never with an OK,
    neither keeps the run going nor delays another relay."""

    DEADLINE = 0.5

    @classmethod
    def setUpClass(cls):
        cls.event = a.build_event(KEY, "open", "", "", 3600, aux=ZERO)

    def relay(self, mode):
        r = LocalRelay(mode)
        self.addCleanup(r.close)
        return r

    def test_a_good_relay_takes_the_advert(self):
        r = self.relay("good")
        self.assertEqual(a.publish(self.event, r.url, timeout=self.DEADLINE), "")

    def test_a_trickling_relay_is_cut_off_at_the_deadline(self):
        # Each byte or ping comes well within the deadline: only a deadline
        # for the whole publish ends these.
        for mode in ("trickle", "pings"):
            r = self.relay(mode)
            start = time.monotonic()
            with self.assertRaises(a.AdvertError, msg=mode) as said:
                a.publish(self.event, r.url, timeout=self.DEADLINE)
            self.assertEqual(str(said.exception), a.LATE)
            self.assertLess(time.monotonic() - start, self.DEADLINE + 0.5, mode)

    def hung(self):
        """An address on 127.0.0.1 that neither takes nor refuses a
        connection: its queue is full, so a SYN to it goes unanswered, as
        one to an address with no route does."""
        server = socket.create_server(("127.0.0.1", 0), backlog=0)
        self.addCleanup(server.close)
        for _ in range(3):
            c = socket.socket()
            self.addCleanup(c.close)
            c.setblocking(False)
            c.connect_ex(server.getsockname())
        time.sleep(0.05)
        return server.getsockname()

    def test_a_dead_first_address_leaves_the_next_its_time(self):
        # A name with two addresses, the first of which never answers, as
        # a dual-stack relay's IPv6 one on a host with no IPv6 route.
        good = self.relay("good")
        works = ("127.0.0.1", int(good.url.rsplit(":", 1)[1]))
        first = [self.hung()]

        def addresses(host, port, *args, **kwargs):
            self.assertEqual(host, "relay.test")
            return [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ad) for ad in first + [works]]

        url = f"ws://relay.test:{works[1]}"
        with mock.patch.object(a, "TIMEOUT", 0.2), mock.patch.object(a.socket, "getaddrinfo", addresses):
            start = time.monotonic()
            self.assertEqual(a.publish(self.event, url, timeout=1.0), "")
            self.assertLess(time.monotonic() - start, 0.8)
            # Only dead ones: given up at the deadline, not after each has
            # had TIMEOUT.
            first, works = [self.hung() for _ in range(4)], self.hung()
            start = time.monotonic()
            with self.assertRaises(a.AdvertError) as said:
                a.publish(self.event, url, timeout=self.DEADLINE)
            self.assertEqual(str(said.exception), a.LATE)
            self.assertLess(time.monotonic() - start, self.DEADLINE + 0.3)

    def test_a_slow_relay_delays_no_other(self):
        slow, good = self.relay("trickle"), self.relay("good")
        start = time.monotonic()
        said = a.publish_all(self.event, [slow.url, good.url], timeout=self.DEADLINE)
        self.assertLess(time.monotonic() - start, self.DEADLINE + 0.5)
        self.assertEqual(said, [(False, a.LATE), (True, "")])
        # In order, it would have been asked only once the first gave up.
        self.assertLess(good.got_at - start, self.DEADLINE / 2)

    def test_the_wait_ends_even_where_a_relay_ignores_its_deadline(self):
        stuck = threading.Event()
        self.addCleanup(stuck.set)

        def send(event, url, timeout):
            if url == "wss://stuck.example":
                stuck.wait()  # as a name lookup with no timeout would
            return "fine"

        start = time.monotonic()
        said = a.publish_all(self.event, ["wss://stuck.example", "wss://ok.example"], timeout=0.2, send=send)
        self.assertLess(time.monotonic() - start, 0.2 + 1.5)
        self.assertEqual(said, [(False, a.LATE), (True, "fine")])

    def test_publish_prints_one_line_per_relay_in_order(self):
        slow, reject, good = self.relay("trickle"), self.relay("reject"), self.relay("good")
        out = io.StringIO()
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key, mock.patch.object(a, "DEADLINE", self.DEADLINE):
            key.write(KEY.hex())
            key.flush()
            with contextlib.redirect_stdout(out):
                code = a.main(["publish", key.name, "open", "", "", "", "", "", "3600", slow.url, reject.url, good.url])
        self.assertEqual(code, 3, "some relays took it")
        # The entrypoint takes a line that starts with a URL for a relay to
        # try again: a relay's remark stays on its own line.
        self.assertEqual(
            out.getvalue().splitlines(),
            [
                f"{slow.url}: {a.LATE}",
                f"{reject.url}: the relay rejected the advert: blocked wss://evil.example: accepted",
                f"{good.url}: accepted",
            ],
        )



class OperatorList(unittest.TestCase):
    """An organization's list as the exit checks it before it says whether
    it names the exit, and before it carries it: against the cases the
    shim's reader (fips-exit-proto) is held to."""

    def test_a_list_is_read_as_the_vectors_say(self):
        self.assertGreaterEqual(len(OPERATOR_VECTORS["read"]), 20)
        for case in OPERATOR_VECTORS["read"]:
            with self.subTest(case["case"]):
                exits = a.operator_list_read(case["tags"], case["created_at"], case["now"])
                want = case["list"]
                self.assertEqual(exits, None if want is None else want["exits"])

    def test_the_newer_list_is_the_one_the_vectors_say(self):
        for case in OPERATOR_VECTORS["order"]:
            with self.subTest(case["case"]):
                at = lambda side: (case[side]["created_at"], case[side]["id"])  # noqa: E731
                self.assertEqual(a.newer(at("list"), at("than")), case["newer"])

    def test_an_event_holds_only_as_it_was_signed(self):
        event = a.signed(OPERATOR_KEY, [["d", a.OPERATOR_LIST_D], ["name", "Ex\u00e4mple"]], 1_800_000_000, ZERO)
        self.assertTrue(a.event_holds(event))
        for field, value in (("tags", [["d", a.OPERATOR_LIST_D]]), ("created_at", 1_800_000_001), ("content", "x"),
                             ("pubkey", EXIT), ("sig", "00" * 64), ("id", "00" * 32), ("kind", "30078"),
                             ("tags", [["d", 1]]), ("created_at", -1), ("created_at", True),
                             ("tags", [["d", "\ud800"]])):
            with self.subTest(field=field, value=value):
                self.assertFalse(a.event_holds(dict(event, **{field: value})))
        self.assertFalse(a.event_holds({"id": event["id"]}))
        self.assertFalse(a.event_holds("an event"))


class ListRelay:
    """A relay on 127.0.0.1 that answers a REQ with the events it holds
    (whatever the filter: the exit checks what comes back) and then EOSE,
    and keeps what it is sent, saying OK. With `closed` it refuses the REQ;
    with `silent` it upgrades and then says nothing."""

    def __init__(self, *events, mode="good"):
        self.held, self.sent, self.mode, self.questions = list(events), [], mode, []
        self.server = socket.create_server(("127.0.0.1", 0))
        self.url = f"ws://127.0.0.1:{self.server.getsockname()[1]}"
        threading.Thread(target=self._accept, daemon=True).start()

    def close(self):
        self.server.close()

    def _accept(self):
        while True:
            try:
                conn, _ = self.server.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    @staticmethod
    def _frame(conn):
        exact = LocalRelay._exact
        b0, b1 = exact(conn, 2)
        n = b1 & 0x7F
        if n == 126:
            (n,) = struct.unpack(">H", exact(conn, 2))
        elif n == 127:
            (n,) = struct.unpack(">Q", exact(conn, 8))
        mask = exact(conn, 4)
        return bytes(b ^ mask[i % 4] for i, b in enumerate(exact(conn, n)))

    @staticmethod
    def _text(text):
        data = text.encode()
        if len(data) < 126:
            return bytes([0x81, len(data)]) + data
        if len(data) < 65536:
            return bytes([0x81, 126]) + struct.pack(">H", len(data)) + data
        return bytes([0x81, 127]) + struct.pack(">Q", len(data)) + data

    def _serve(self, conn):
        with conn:
            try:
                head = b""
                while b"\r\n\r\n" not in head:
                    head += LocalRelay._exact(conn, 1)
                conn.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n")
                while True:
                    msg = json.loads(self._frame(conn))
                    if msg[0] == "REQ":
                        self.questions.append(msg[2])
                        if self.mode == "silent":
                            time.sleep(5)
                            return
                        if self.mode == "closed":
                            conn.sendall(self._text(json.dumps(["CLOSED", msg[1], "restricted: not for you"])))
                            continue
                        for event in self.held:
                            conn.sendall(self._text(json.dumps(["EVENT", msg[1], event])))
                        conn.sendall(self._text(json.dumps(["EOSE", msg[1]])))
                    elif msg[0] == "EVENT":
                        self.sent.append(msg[1])
                        conn.sendall(self._text(json.dumps(["OK", msg[1]["id"], True, ""])))
                    elif msg[0] == "CLOSE":
                        return
            except (OSError, ValueError):
                pass


class Carrying(unittest.TestCase):
    """After the advert, the organization's newest list: whether it names
    this exit, and carried, as it was signed, to the relays that answered
    without it."""

    DEADLINE = 2
    NOW = int(time.time())

    def a_list(self, at, *exits, key=OPERATOR_KEY, name="Example Networks"):
        return a.signed(key, [["d", a.OPERATOR_LIST_D], ["name", name]] + [["p", e] for e in exits], at)

    def relay(self, *events, mode="good"):
        r = ListRelay(*events, mode=mode)
        self.addCleanup(r.close)
        return r

    def run_it(self, *relays, exit_key=EXIT):
        return a.operator_list(OPERATOR, OPERATOR_NPUB, exit_key, [r.url for r in relays], timeout=self.DEADLINE)

    def test_the_newest_list_is_said_and_carried_where_it_is_not(self):
        newest, older = self.a_list(self.NOW - 60, EXIT), self.a_list(self.NOW - 3600, EXIT, "0c" * 32)
        has, has_older, has_none = self.relay(newest, older), self.relay(older), self.relay()
        lines = self.run_it(has, has_older, has_none)
        when = time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime(self.NOW - 60))
        self.assertEqual(lines, [
            f"operator {OPERATOR_NPUB}: its list of {when} names this exit",
            f"operator's list on {has_older.url}: carried",
            f"operator's list on {has_none.url}: carried",
        ])
        self.assertEqual((has.sent, has_older.sent, has_none.sent), ([], [newest], [newest]))
        # What was asked: the organization's lists, and nothing else.
        self.assertEqual(has.questions[0], {"kinds": [30078], "authors": [OPERATOR], "#d": [a.OPERATOR_LIST_D],
                                            "limit": a.MOST})

    def test_a_list_that_takes_the_exit_off_is_carried_too_and_said(self):
        off = self.a_list(self.NOW - 60, "0c" * 32)
        has, has_older = self.relay(off), self.relay(self.a_list(self.NOW - 7200, EXIT))
        lines = self.run_it(has, has_older)
        self.assertIn("does not name this exit: the app shows it as run by nobody until the organization signs one "
                      "that does", lines[0])
        self.assertEqual(has_older.sent, [off])

    def test_what_does_not_hold_is_not_carried(self):
        forged = dict(self.a_list(self.NOW - 60, EXIT), sig="00" * 64)
        ahead = self.a_list(self.NOW + 3600, EXIT)
        someone_elses = self.a_list(self.NOW - 60, EXIT, key=KEY)
        out_of_form = a.signed(OPERATOR_KEY, [["d", a.OPERATOR_LIST_D], ["p", EXIT], ["t", "x"]], self.NOW - 60)
        an_advert = a.signed(OPERATOR_KEY, [["d", "fips-exit"], ["p", EXIT]], self.NOW - 60)
        has, has_none = self.relay(forged, ahead, someone_elses, out_of_form, an_advert, "not an event"), self.relay()
        self.assertEqual(self.run_it(has, has_none), [
            f"operator {OPERATOR_NPUB}: no relay has a list of its: the organization has to sign one and publish it "
            "(fips-exit-pay operator, or any Nostr tool)"])
        self.assertEqual(has_none.sent, [])

    def test_a_relay_that_cannot_be_asked_does_not_stop_the_others(self):
        newest = self.a_list(self.NOW - 60, EXIT)
        listener = socket.create_server(("127.0.0.1", 0))
        gone = "ws://127.0.0.1:%d" % listener.getsockname()[1]
        listener.close()
        has, closed, has_none = self.relay(newest), self.relay(mode="closed"), self.relay()
        lines = a.operator_list(OPERATOR, OPERATOR_NPUB, EXIT, [gone, has.url, closed.url, has_none.url],
                                timeout=self.DEADLINE)
        self.assertTrue(lines[0].startswith(f"operator's list on {gone}: not asked: "), lines)
        self.assertEqual(lines[1], f"operator's list on {closed.url}: not asked: the relay would not say: "
                                   "restricted: not for you")
        self.assertEqual(lines[3:], [f"operator's list on {has_none.url}: carried"])
        self.assertEqual(has_none.sent, [newest])
        self.assertEqual(closed.sent, [], "a relay that would not say is not sent to")

    def test_relays_not_asked_are_not_counted_as_having_no_list(self):
        listener = socket.create_server(("127.0.0.1", 0))
        gone = "ws://127.0.0.1:%d" % listener.getsockname()[1]
        listener.close()
        has_none = self.relay()
        lines = a.operator_list(OPERATOR, OPERATOR_NPUB, EXIT, [gone, has_none.url], timeout=self.DEADLINE)
        self.assertEqual(lines[1], f"operator {OPERATOR_NPUB}: none of the relays that answered has a list of its, "
                                   "and 1 could not be asked")

    def test_a_copy_with_the_id_and_signature_of_a_list_but_not_its_exits_is_not_taken(self):
        genuine = self.a_list(self.NOW - 60, "0c" * 32)
        tampered = dict(genuine, tags=genuine["tags"] + [["p", EXIT]])
        lying, has = self.relay(tampered), self.relay(genuine)
        lines = self.run_it(lying, has)
        self.assertIn("does not name this exit", lines[0])
        self.assertEqual(lying.sent, [genuine], "where a relay has only a copy that does not hold, it lacks the list")
        self.assertEqual(has.sent, [])

    def test_each_signature_is_checked_once_and_only_where_it_could_count(self):
        newest, older = self.a_list(self.NOW - 60, EXIT), self.a_list(self.NOW - 3600, EXIT)
        strangers = [self.a_list(self.NOW - i, EXIT, key=KEY) for i in range(5)]
        relays = [self.relay(older, newest, *strangers) for _ in range(3)]
        real_verify, checked = a.verify, []
        with mock.patch.object(a, "verify", lambda *args: checked.append(args) or real_verify(*args)):
            lines = self.run_it(*relays)
        self.assertIn("names this exit", lines[0])
        self.assertEqual(len(checked), 1, "the newest, once: not the older one, nor what another key signed")
        # A forged newest costs one check more, and the genuine one is still found.
        forged = dict(self.a_list(self.NOW - 30, EXIT), sig="11" * 64)
        checked.clear()
        with mock.patch.object(a, "verify", lambda *args: checked.append(args) or real_verify(*args)):
            lines = self.run_it(self.relay(forged, newest), self.relay(newest))
        self.assertEqual(len(checked), 2)
        when = time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime(self.NOW - 60))
        self.assertEqual(lines, [f"operator {OPERATOR_NPUB}: its list of {when} names this exit"])

    def test_no_relay_answering_is_said(self):
        listener = socket.create_server(("127.0.0.1", 0))
        gone = "ws://127.0.0.1:%d" % listener.getsockname()[1]
        listener.close()
        lines = a.operator_list(OPERATOR, OPERATOR_NPUB, EXIT, [gone], timeout=self.DEADLINE)
        self.assertEqual(lines[-1], f"operator {OPERATOR_NPUB}: no relay answered, its list not looked for")

    def test_a_silent_relay_is_given_up_on_at_the_deadline(self):
        newest = self.a_list(self.NOW - 60, EXIT)
        silent, has = self.relay(mode="silent"), self.relay(newest)
        start = time.monotonic()
        lines = a.operator_list(OPERATOR, OPERATOR_NPUB, EXIT, [silent.url, has.url], timeout=0.5)
        self.assertLess(time.monotonic() - start, 0.5 * 2 + 2)
        self.assertEqual(lines[0], f"operator's list on {silent.url}: not asked: {a.LATE}")

    def test_fetch_stops_at_the_most_it_asked_for(self):
        lists = [self.a_list(self.NOW - 60 - i, EXIT) for i in range(5)]
        r = self.relay(*lists)
        self.assertEqual(a.fetch({"kinds": [30078]}, r.url, timeout=self.DEADLINE, most=3), lists[:3])
        self.assertEqual(r.questions[0]["limit"], 3)

    def test_publish_names_the_operator_and_says_its_list_after_the_relays(self):
        newest = self.a_list(self.NOW - 60, EXIT)
        has, has_none = self.relay(newest), self.relay()
        out = io.StringIO()
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key, mock.patch.object(a, "DEADLINE", self.DEADLINE):
            key.write(KEY.hex())
            key.flush()
            with contextlib.redirect_stdout(out):
                code = a.main(["publish", key.name, "open", "", "", "", OPERATOR_NPUB, "", "3600", has.url, has_none.url])
        self.assertEqual(code, 0)
        lines = out.getvalue().splitlines()
        self.assertEqual(lines[:2], [f"{has.url}: accepted", f"{has_none.url}: accepted"])
        self.assertTrue(lines[2].startswith(f"operator {OPERATOR_NPUB}: its list of "), lines)
        self.assertEqual(lines[3:], [f"operator's list on {has_none.url}: carried"])
        # The entrypoint sends the advert again to a relay on a line that starts
        # with its URL and does not say accepted: no list line does.
        self.assertEqual([line for line in lines if line.startswith("ws") and ": accepted" not in line], [])
        advert = next(e for e in has.sent if e["tags"][0] == ["d", "fips-exit"])
        self.assertIn(["operator", OPERATOR], advert["tags"])
        self.assertEqual([e for e in has_none.sent if e["id"] == newest["id"]], [newest])

    def test_a_retry_asks_every_relay_for_the_list(self):
        # The entrypoint sends the advert again only to the relays that missed
        # it, and names all of ADVERT_RELAYS after --list: the list is still
        # asked of all, and carried to the relay on the mesh that missed both.
        newest = self.a_list(self.NOW - 60, EXIT)
        public, mesh = self.relay(newest), self.relay()
        out = io.StringIO()
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key, mock.patch.object(a, "DEADLINE", self.DEADLINE):
            key.write(KEY.hex())
            key.flush()
            with contextlib.redirect_stdout(out):
                code = a.main(["publish", key.name, "open", "", "", "", OPERATOR_NPUB, "", "3600", mesh.url,
                               "--list", public.url, mesh.url])
        self.assertEqual(code, 0)
        lines = out.getvalue().splitlines()
        self.assertEqual(lines[0], f"{mesh.url}: accepted")
        self.assertTrue(lines[1].startswith(f"operator {OPERATOR_NPUB}: its list of "), lines)
        self.assertEqual(lines[2:], [f"operator's list on {mesh.url}: carried"])
        self.assertEqual(public.sent, [], "the advert went only where it was missed")
        self.assertEqual([e["id"] for e in mesh.sent if e["id"] == newest["id"]], [newest["id"]])
        # What follows --list is held to what a relay is, like the rest, and
        # before anything is sent.
        before = len(mesh.sent)
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key, \
                contextlib.redirect_stderr(io.StringIO()) as said:
            key.write(KEY.hex())
            key.flush()
            self.assertEqual(a.main(["publish", key.name, "open", "", "", "", OPERATOR_NPUB, "", "3600",
                                     mesh.url, "--list", "http://not-a-relay"]), 1)
        self.assertIn("not a relay URL (ws:// or wss://): 'http://not-a-relay'", said.getvalue())
        self.assertEqual(len(mesh.sent), before)

    def test_publish_without_an_operator_asks_for_no_list(self):
        r = self.relay(self.a_list(self.NOW - 60, EXIT))
        out = io.StringIO()
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key, mock.patch.object(a, "DEADLINE", self.DEADLINE):
            key.write(KEY.hex())
            key.flush()
            with contextlib.redirect_stdout(out):
                self.assertEqual(a.main(["publish", key.name, "open", "", "", "", "", "", "3600", r.url]), 0)
        self.assertEqual(out.getvalue().splitlines(), [f"{r.url}: accepted"])
        self.assertEqual(r.questions, [])


if __name__ == "__main__":
    unittest.main()
