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
        with tempfile.NamedTemporaryFile("w", suffix=".key") as key:
            key.write(KEY.hex())
            key.flush()
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "CH", "3600"]), 0)
            self.assertIn(["country", "CH"], json.loads(out.getvalue())["tags"])
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(a.main(["event", key.name, "allow-list", "", "", "ch", "3600"]), 1)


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
                code = a.main(["publish", key.name, "open", "", "", "", "3600", slow.url, reject.url, good.url])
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


if __name__ == "__main__":
    unittest.main()
