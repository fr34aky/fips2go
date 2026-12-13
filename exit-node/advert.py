#!/usr/bin/env python3
"""fips2go exit node: the exit's advert on Nostr.

An exit that wants to be found says so with one Nostr event, signed with its
own fips key. A fips identity is a Nostr key, so the advert's author IS the
exit: a phone that reads it knows the npub to route to, and nobody else can
advertise that exit. Standard library only, like exitctl.py: the signature
(BIP-340) and the WebSocket client are written out here so the container
needs no further tool, and so both can be tested.

    advert.py check   ACCESS NAME ABOUT COUNTRY OPERATOR UPLINK RELAY...
                                                          validate, print nothing
    advert.py event   KEYFILE ACCESS NAME ABOUT COUNTRY OPERATOR UPLINK TTL
                                                          the signed event (stdout)
    advert.py publish KEYFILE ACCESS NAME ABOUT COUNTRY OPERATOR UPLINK TTL RELAY... [--list RELAY...]
                                                          sign and send, to every relay at
                                                          once; one line per relay, in the
                                                          order named; ends 0 when every
                                                          relay took it, 3 when some did,
                                                          1 when none did. With OPERATOR,
                                                          then the organization's list
                                                          (below), on lines that start
                                                          with "operator", asked of the
                                                          relays after --list (all of
                                                          ADVERT_RELAYS, where a retry
                                                          sends the advert to fewer), or
                                                          else of the advert's

NAME, ABOUT, COUNTRY, OPERATOR and UPLINK may each be "" for none.

The event (the contract with the phone, shim/src/exitfind.rs):

    kind     30078  (NIP-78 application data: addressable, one per author)
    tags     ["d", "fips-exit"]
             ["v", "1"]                  the wire contract: IPv4-in-IPv6, next
                                         header 4, inner 100.64.0.0/10 address
             ["access", "open" | "allow-list"]
             ["name", <up to 40 characters>]        optional
             ["about", <up to 200 characters>]      optional
             ["country", <ISO 3166-1 alpha-2>]      optional: "DE", "IS", …
             ["operator", <a key, 64 hex digits>]   optional: who runs it (below)
             ["uplink", <Mbit/s, 1 to 100000>]      optional: the operator's word
             ["expiration", <unix seconds>]         NIP-40
    content  ""

`access` is what the operator says, not a promise: `open` serves any fips
node, `allow-list` only npubs the operator added (the phone shows its own
npub to send them). `country` is the operator's word for where the exit's
traffic leaves, and nothing checks it. The phone shows it, and finds exits
by it. A reader drops an advert whose country is not one of the assigned
codes, as fips-exit's reader does (the phone reads with fips-exit's own,
`fips-exit-proto`): a country is what a list is filtered by, and an odd one
is not shown rather than half shown. A phone from before country ignores
the tag, as it ignores any tag it does not know. The same tag, with the same
codes, is in the adverts of fips-exit (github.com/fr34aky/fips-exit,
docs/paid-exit.md). `uplink` is the operator's word for the uplink's speed,
in Mbit/s, as fips-exit's UPLINK_MBIT says it (its docs/reputation.md, The
exit's own figures); the phone shows it as the exit's word. fips-exit also
says how much of the last 30 days the exit was up (`up`), as its own hourly
runs found it; this container does not measure that. The advert expires TTL seconds after it was made and is
published again well before that, so an exit that has gone away drops out of
the lists by itself.

A relay is `wss://host[:port][/path]`, `ws://…`, or one on the mesh:
`ws://<npub>.fips[:port][/path]`. A mesh relay's address is asked of the fips
daemon's own resolver on [::1]:5354 — which is also what tells the daemon
whose address it is, so that it can route there.

Each relay has DEADLINE seconds for all of it (the address, the connection,
TLS, the WebSocket upgrade and the relay's OK), however its answers arrive:
one that sends a byte at a time is cut off there, not given a timeout per
byte. Each of a relay's addresses is tried for TIMEOUT seconds at most, so
that a dead first one (IPv6 with no route, say) leaves the next its time.
The relays are asked at the same time, so a slow one delays no other, and a
run ends within DEADLINE whatever a relay does.

OPERATOR, the npub of an organization that runs the exit, puts its key in
the advert, as fips-exit's OPERATOR does (its docs/being-found.md, Run by an
organization). That alone proves nothing: any exit can name any key. The
phone shows the exit as run by the organization only where the
organization's own list of its exits, signed with its key, names the exit
too (shim/src/runby.rs). The organization signs that list itself, never
here. After the advert, each publish asks the same relays for the newest
list, checks it as the phone does, says whether it names this exit, and
sends it, as it was signed, to those of them that answered without it: the
relay on the mesh above all, which the organization may not reach, and
which is all a phone without internet reads. It cannot change a list, nor
bring an older one back (a relay keeps the newest of an author's lists).
Asking and carrying have DEADLINE each, the relays at once again; how they
went changes nothing in how the run ends, which is the advert's.
"""

import base64
import functools
import hashlib
import json
import os
import re
import socket
import ssl
import struct
import sys
import threading
import time

# Run with `python3 -I` (isolated: no script directory on the path).
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import exitctl  # noqa: E402

KIND = 30078
D_TAG = "fips-exit"
VERSION = "1"
ACCESS = ("open", "allow-list")
MAX_NAME = 40
MAX_ABOUT = 200
# The fastest uplink an advert may say, in Mbit/s: fips-exit's MAX_UPLINK_MBIT.
MAX_UPLINK_MBIT = 100_000
MAX_RELAYS = 12
# What `default` stands for in ADVERT_RELAYS: where the app and fips-exit's
# clients look (fips-exit-proto's DEFAULT_RELAYS, in payd/proto/src/lib.rs of
# fr34aky/fips-exit, and the same in the shim's exitfind.rs and the app's
# Settings). First a relay on the mesh, which a phone reads without the
# internet; then public relays.
DEFAULT_RELAYS = [
    "ws://npub1lx2m36mtzpvae7caw6tphqzhuyufg82y63p8lvd8n6nvkdkw0thq08hdpz.fips",
    "wss://nos.lol",
    "wss://offchain.pub",
    "wss://relay.snort.social",
    "wss://relay.nostr.net",
    "wss://nostr.bitcoiner.social",
    "wss://relay.primal.net",
]
# ISO 3166-1 alpha-2, as assigned: the same list as fips-exit's
# (payd/proto/src/lib.rs), so that what one publishes the other would.
COUNTRIES = frozenset(
    (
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
    ).split()
)
TIMEOUT = 10
# All of one relay's publish. A relay on the mesh may need a route found
# first; a run that takes this long still ends long before the advert does.
DEADLINE = 30
FIPS_DNS = ("::1", 5354)
LATE = "the relay did not answer in time"
# An organization's list of its exits, as fips-exit's payd/proto/src/operator.rs
# reads it (held to the same cases: shim/src/exitfind_operator_vectors.json).
OPERATOR_LIST_D = "fips-exit-operator-list"
MAX_EXITS = 100
MAX_SKEW = 600  # how far ahead of this clock a list may be dated
MOST = 20  # lists one relay is asked for: an author has one, a relay may keep a few
HEX_KEY = re.compile(r"[0-9a-f]{64}")


class AdvertError(Exception):
    pass


# ---- BIP-340 Schnorr signatures over secp256k1 ----------------------------
# The reference algorithm, as in the BIP. Not constant-time: it signs one
# public event an hour with a key that never leaves this container.

P = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (
    0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
    0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
)


def _tagged(tag: str, msg: bytes) -> bytes:
    t = hashlib.sha256(tag.encode()).digest()
    return hashlib.sha256(t + t + msg).digest()


def _add(a, b):
    if a is None:
        return b
    if b is None:
        return a
    if a[0] == b[0] and a[1] != b[1]:
        return None
    if a == b:
        lam = 3 * a[0] * a[0] * pow(2 * a[1], P - 2, P) % P
    else:
        lam = (b[1] - a[1]) * pow(b[0] - a[0], P - 2, P) % P
    x = (lam * lam - a[0] - b[0]) % P
    return x, (lam * (a[0] - x) - a[1]) % P


def _mul(point, k: int):
    out = None
    while k:
        if k & 1:
            out = _add(out, point)
        point = _add(point, point)
        k >>= 1
    return out


def _lift_x(x: int):
    if x >= P:
        return None
    c = (pow(x, 3, P) + 7) % P
    y = pow(c, (P + 1) // 4, P)
    if pow(y, 2, P) != c:
        return None
    return x, y if y % 2 == 0 else P - y


def _b(x: int) -> bytes:
    return x.to_bytes(32, "big")


def pubkey(seckey: bytes) -> bytes:
    """The 32-byte x-only public key of a 32-byte secret key."""
    d = int.from_bytes(seckey, "big")
    if not 1 <= d < N:
        raise AdvertError("not a secp256k1 secret key")
    return _b(_mul(G, d)[0])


def sign(msg: bytes, seckey: bytes, aux: bytes) -> bytes:
    """A BIP-340 signature of the 32-byte `msg`."""
    d0 = int.from_bytes(seckey, "big")
    if not 1 <= d0 < N:
        raise AdvertError("not a secp256k1 secret key")
    point = _mul(G, d0)
    d = d0 if point[1] % 2 == 0 else N - d0
    t = _b(d ^ int.from_bytes(_tagged("BIP0340/aux", aux), "big"))
    k0 = int.from_bytes(_tagged("BIP0340/nonce", t + _b(point[0]) + msg), "big") % N
    if k0 == 0:
        raise AdvertError("nonce is zero")
    r = _mul(G, k0)
    k = k0 if r[1] % 2 == 0 else N - k0
    e = int.from_bytes(_tagged("BIP0340/challenge", _b(r[0]) + _b(point[0]) + msg), "big") % N
    sig = _b(r[0]) + _b((k + e * d) % N)
    if not verify(msg, _b(point[0]), sig):
        raise AdvertError("the signature just made does not verify")
    return sig


def verify(msg: bytes, pub: bytes, sig: bytes) -> bool:
    if len(msg) != 32 or len(pub) != 32 or len(sig) != 64:
        return False
    point = _lift_x(int.from_bytes(pub, "big"))
    r, s = int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big")
    if point is None or r >= P or s >= N:
        return False
    e = int.from_bytes(_tagged("BIP0340/challenge", sig[:32] + pub + msg), "big") % N
    rr = _add(_mul(G, s), _mul(point, N - e))
    return rr is not None and rr[1] % 2 == 0 and rr[0] == r


# ---- the key file ----------------------------------------------------------


def _bech32_decode(text: str, hrp: str) -> bytes:
    s = text.strip().lower()
    head, sep, data = s.rpartition("1")
    if head != hrp or not sep or any(c not in exitctl.CHARSET for c in data) or len(data) < 7:
        raise AdvertError(f"not an {hrp}")
    values = [exitctl.CHARSET.index(c) for c in data]
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    if exitctl._polymod(expanded + values) != 1:  # noqa: SLF001 — one bech32 for both files
        raise AdvertError(f"{hrp} checksum does not match")
    acc, bits, out = 0, 0, bytearray()
    for v in values[:-6]:
        acc = (acc << 5) | v
        bits += 5
        while bits >= 8:
            bits -= 8
            out.append((acc >> bits) & 0xFF)
    if len(out) != 32:
        raise AdvertError(f"{hrp} is not a 32-byte key")
    return bytes(out)


def read_key(path: str) -> bytes:
    """The secret key in fips's key file (an `nsec1…`, or 64 hex digits)."""
    with open(path) as f:
        text = f.read().strip()
    if re.fullmatch(r"[0-9a-fA-F]{64}", text):
        return bytes.fromhex(text)
    return _bech32_decode(text, "nsec")


# ---- the event -------------------------------------------------------------


def clean(text: str, limit: int, what: str) -> str:
    """Operator text for the advert: one line, printable, bounded."""
    text = " ".join(text.split())
    if any(ord(c) < 32 or ord(c) == 127 for c in text):
        raise AdvertError(f"{what} contains control characters")
    if len(text) > limit:
        raise AdvertError(f"{what} is longer than {limit} characters")
    return text


def check_country(country: str) -> str:
    """The country an operator named, or "" for none: two capital letters
    that ISO 3166-1 assigned to a country."""
    if country and country not in COUNTRIES:
        raise AdvertError(
            f"ADVERT_COUNTRY {country[:8]!r} is not a country: two capital letters, ISO 3166-1 (DE, IS, US, …)"
        )
    return country


def check_operator(npub: str) -> str:
    """The key (hex) of the organization an operator named by its npub, or
    "" for none. Only an npub: the advert's tag holds the key in hex, and an
    nsec here would be a secret key typed where everyone reads it."""
    if not npub:
        return ""
    try:
        return _bech32_decode(npub, "npub").hex()
    except AdvertError as e:
        raise AdvertError(f"ADVERT_OPERATOR is the npub of the organization that runs this exit: {e}") from None


def check_uplink(text: str):
    """The uplink an operator named, in Mbit/s, or None for none: a whole
    number from 1 to MAX_UPLINK_MBIT, written as the advert writes it (no
    sign, no leading zero), as fips-exit's UPLINK_MBIT is."""
    text = text.strip()
    if not text:
        return None
    if not (re.fullmatch(r"[1-9][0-9]{0,5}", text) and int(text) <= MAX_UPLINK_MBIT):
        raise AdvertError(f"ADVERT_UPLINK_MBIT is the uplink's speed in Mbit/s, 1 to {MAX_UPLINK_MBIT}, "
                          f"not {text[:20]!r}")
    return int(text)


def build_event(seckey: bytes, access: str, name: str, about: str, ttl: int, now=None, aux=None, country="",
                operator="", uplink=None):
    """The signed advert, as a dict ready for `["EVENT", …]`. `operator` is
    a key in hex (check_operator), or "" for none; `uplink` Mbit/s
    (check_uplink), or None for none."""
    if access not in ACCESS:
        raise AdvertError(f"access must be one of {', '.join(ACCESS)}")
    if not 300 <= ttl <= 30 * 86400:
        raise AdvertError("the advert's lifetime must be between 5 minutes and 30 days")
    now = int(time.time()) if now is None else now
    tags = [["d", D_TAG], ["v", VERSION], ["access", access]]
    name, about = clean(name, MAX_NAME, "ADVERT_NAME"), clean(about, MAX_ABOUT, "ADVERT_ABOUT")
    if name:
        tags.append(["name", name])
    if about:
        tags.append(["about", about])
    if check_country(country):
        tags.append(["country", country])
    if operator:
        if not HEX_KEY.fullmatch(operator):
            raise AdvertError("the operator is not a key: 64 lowercase hex digits")
        tags.append(["operator", operator])
    if uplink is not None:
        if not (isinstance(uplink, int) and not isinstance(uplink, bool) and 1 <= uplink <= MAX_UPLINK_MBIT):
            raise AdvertError(f"the uplink is 1 to {MAX_UPLINK_MBIT} Mbit/s")
        tags.append(["uplink", str(uplink)])
    tags.append(["expiration", str(now + ttl)])
    return signed(seckey, tags, now, aux)


def signed(seckey: bytes, tags, now: int, aux=None) -> dict:
    """An event of KIND with `tags` and no content, signed at `now`."""
    pub = pubkey(seckey).hex()
    body = json.dumps([0, pub, now, KIND, tags, ""], separators=(",", ":"), ensure_ascii=False)
    event_id = hashlib.sha256(body.encode()).digest()
    sig = sign(event_id, seckey, os.urandom(32) if aux is None else aux)
    return {
        "id": event_id.hex(),
        "pubkey": pub,
        "created_at": now,
        "kind": KIND,
        "tags": tags,
        "content": "",
        "sig": sig.hex(),
    }


# ---- an organization's list -------------------------------------------------


def in_form(event):
    """The fields of `event` (id, pubkey, created_at, kind, tags, content,
    sig) where each is of its kind (NIP-01), or None. Nothing is hashed or
    checked against the signature here: event_holds does that."""
    try:
        fields = (event["id"], event["pubkey"], event["created_at"], event["kind"],
                  event["tags"], event["content"], event["sig"])
    except (KeyError, TypeError):
        return None
    id_, pub, created_at, kind, tags, content, sig = fields
    whole = lambda v, high: isinstance(v, int) and not isinstance(v, bool) and 0 <= v <= high  # noqa: E731
    if not (isinstance(id_, str) and HEX_KEY.fullmatch(id_) and isinstance(pub, str) and HEX_KEY.fullmatch(pub)
            and isinstance(sig, str) and re.fullmatch(r"[0-9a-f]{128}", sig)
            and whole(created_at, 2**63) and whole(kind, 65535) and isinstance(content, str)
            and isinstance(tags, list)
            and all(isinstance(tag, list) and all(isinstance(w, str) for w in tag) for tag in tags)):
        return None
    return fields


def event_holds(event) -> bool:
    """Does `event` hold: its id the hash of what it says (NIP-01), its
    signature its author's? Anything a relay sends is a stranger's. The
    signature takes a tenth of a second here: check what is cheap first."""
    fields = in_form(event)
    if fields is None:
        return False
    id_, pub, created_at, kind, tags, content, sig = fields
    try:
        # A string with half a surrogate pair in it (JSON lets "\ud800"
        # through) cannot be written as UTF-8: it was never signed.
        body = json.dumps([0, pub, created_at, kind, tags, content], separators=(",", ":"), ensure_ascii=False)
        if hashlib.sha256(body.encode()).hexdigest() != id_:
            return False
        return verify(bytes.fromhex(id_), bytes.fromhex(pub), bytes.fromhex(sig))
    except (ValueError, ArithmeticError):
        return False


def operator_list_read(tags, created_at: int, now: int):
    """The exits (keys, hex, in their order, each once) of a list event's
    tags, as fips-exit's List::read reads them, or None for a list not in its
    form or dated later than this clock allows. Its name and note are the
    phone's to show: here only whether it names this exit counts."""
    if created_at > now + MAX_SKEW:
        return None
    if not all(isinstance(tag, list) and len(tag) == 2 and tag[0] in ("d", "name", "about", "p") for tag in tags):
        return None
    count = lambda name: sum(1 for tag in tags if tag[0] == name)  # noqa: E731
    if count("d") != 1 or count("name") > 1 or count("about") > 1 or count("p") > MAX_EXITS:
        return None
    if next(tag[1] for tag in tags if tag[0] == "d") != OPERATOR_LIST_D:
        return None
    exits = []
    for tag in tags:
        if tag[0] == "p":
            if not HEX_KEY.fullmatch(tag[1]):
                return None
            if tag[1] not in exits:
                exits.append(tag[1])
    return exits


def newer(lst, than) -> bool:
    """Does the list `(created_at, id)` replace `than`, of the same author:
    later, or of the same second with a lower id (NIP-01)?"""
    return lst[0] > than[0] or (lst[0] == than[0] and lst[1] < than[1])


def operator_list(operator: str, npub: str, exit_key: str, urls, timeout=DEADLINE, ask=None, send=None, now=None):
    """Ask `urls` for the newest list of `operator` (hex; `npub` as the
    operator wrote it, for what is said), say whether it names this exit
    (`exit_key`, hex), and send it, as it is, to those of them that answered
    without it. Returns the lines to print, each starting with "operator":
    the entrypoint takes a line that starts with a URL for a relay the
    advert is to be sent to again."""
    ask = fetch if ask is None else ask
    send = publish if send is None else send
    now = int(time.time()) if now is None else now
    question = {"kinds": [KIND], "authors": [operator], "#d": [OPERATOR_LIST_D]}
    lines, answers = [], {}  # url -> what it sent, for each relay that answered
    for url, (ok, answer) in zip(urls, _at_once(urls, lambda url: ask(question, url, timeout=timeout), timeout)):
        if ok:
            answers[url] = answer
        else:
            lines.append(f"operator's list on {url}: not asked: {_one_line(answer)[:160]}")
    # Of all the relays sent, the newest list that holds: the cheap checks
    # first, then the signatures newest first, each event once however many
    # relays sent it (by all it says, not its id alone), until one holds.
    lists = {}
    for events in answers.values():
        for event in events:
            fields = in_form(event)
            if (fields is not None and event["pubkey"] == operator and event["kind"] == KIND
                    and event["content"] == "" and operator_list_read(event["tags"], event["created_at"], now) is not None):
                lists.setdefault(json.dumps(fields), event)
    at = lambda event: (event["created_at"], event["id"])  # noqa: E731
    newest_first = sorted(lists.values(), key=functools.cmp_to_key(
        lambda x, y: -1 if newer(at(x), at(y)) else 1 if newer(at(y), at(x)) else 0))
    newest = next((event for event in newest_first if event_holds(event)), None)
    who = f"operator {npub}"
    if newest is None:
        if not answers:
            lines.append(f"{who}: no relay answered, its list not looked for")
        elif len(answers) < len(urls):
            lines.append(f"{who}: none of the relays that answered has a list of its, and "
                         f"{len(urls) - len(answers)} could not be asked")
        else:
            lines.append(f"{who}: no relay has a list of its: the organization has to sign one and publish it "
                         "(fips-exit-pay operator, or any Nostr tool)")
        return lines
    when = time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime(newest["created_at"]))
    if exit_key in operator_list_read(newest["tags"], newest["created_at"], now):
        lines.append(f"{who}: its list of {when} names this exit")
    else:
        lines.append(f"{who}: its newest list, of {when}, does not name this exit: the app shows it as run by "
                     "nobody until the organization signs one that does")
    whole = json.dumps(in_form(newest))
    lacking = [url for url, events in answers.items()
               if not any(json.dumps(in_form(event)) == whole for event in events)]
    carried = _at_once(lacking, lambda url: send(newest, url, timeout=timeout, what="list"), timeout)
    for url, (ok, said) in zip(lacking, carried):
        lines.append(f"operator's list on {url}: carried" if ok
                     else f"operator's list on {url}: not carried: {_one_line(said)[:160]}")
    return lines
    newest = lists[0]
    for event in lists[1:]:
        if newer((event["created_at"], event["id"]), (newest["created_at"], newest["id"])):
            newest = event
    when = time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime(newest["created_at"]))
    if exit_key in operator_list_read(newest["tags"], newest["created_at"], now):
        lines.append(f"{who}: its list of {when} names this exit")
    else:
        lines.append(f"{who}: its newest list, of {when}, does not name this exit: the app shows it as run by "
                     "nobody until the organization signs one that does")
    lacking = [url for url, event in held.items() if event is None or event["id"] != newest["id"]]
    carried = _at_once(lacking, lambda url: send(newest, url, timeout=timeout, what="list"), timeout)
    for url, (ok, said) in zip(lacking, carried):
        lines.append(f"operator's list on {url}: carried" if ok
                     else f"operator's list on {url}: not carried: {_one_line(said)[:160]}")
    return lines


# ---- relays ----------------------------------------------------------------


def parse_relay(url: str):
    """(tls, host, port, path, npub-or-None) of a relay URL. A `.fips` host
    must be `<npub>.fips`, and is plain `ws`: fips already encrypts."""
    m = re.fullmatch(r"(wss?)://([A-Za-z0-9.-]+)(?::(\d{1,5}))?(/[!-~]*)?", url.strip())
    if not m:
        raise AdvertError(f"not a relay URL (ws:// or wss://): {url!r}")
    tls, host = m.group(1) == "wss", m.group(2).lower()
    port = int(m.group(3) or (443 if tls else 80))
    if not 1 <= port <= 65535:
        raise AdvertError(f"port out of range in {url!r}")
    npub = None
    if host.endswith(".fips"):
        npub = host[: -len(".fips")]
        try:
            exitctl.npub_to_pubkey(npub)
        except exitctl.ConfigError:
            raise AdvertError(f"a relay on the mesh is ws://<npub>.fips: {url!r}") from None
        if tls:
            raise AdvertError(f"a relay on the mesh is ws://, not wss://: {url!r}")
    return tls, host, port, m.group(4) or "/", npub


def parse_relays(text: str):
    """The relays named, in order and each once; `default` stands for
    DEFAULT_RELAYS, where it is written."""
    urls = []
    for word in exitctl._split_specs(text):  # noqa: SLF001
        for url in DEFAULT_RELAYS if word == "default" else [word]:
            if url not in urls:
                urls.append(url)
    if not urls:
        raise AdvertError("ADVERT_RELAYS is empty: name at least one relay to publish to, or default")
    if len(urls) > MAX_RELAYS:
        raise AdvertError(f"ADVERT_RELAYS: at most {MAX_RELAYS} relays (default is {len(DEFAULT_RELAYS)} of them)")
    for url in urls:
        parse_relay(url)
    return urls


def fips_resolve(npub: str, server=FIPS_DNS, timeout=TIMEOUT) -> str:
    """The mesh address of `npub`, asked of the fips daemon's resolver. The
    answer is known without asking; asking is what registers the identity
    with the daemon, without which it cannot route to the address."""
    name = f"{npub}.fips"
    query = os.urandom(2) + b"\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00"
    for label in name.split("."):
        query += bytes([len(label)]) + label.encode()
    query += b"\x00\x00\x1c\x00\x01"  # AAAA, IN
    s = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    try:
        s.settimeout(timeout)
        s.sendto(query, server)
        reply = s.recv(512)
    finally:
        s.close()
    if len(reply) < 12 or reply[:2] != query[:2] or reply[3] & 15 or reply[7] == 0:
        raise AdvertError(f"the fips daemon does not know {name}")
    return str(exitctl.fips_address(npub))


def _left(deadline: float) -> float:
    """The seconds left before `deadline` (time.monotonic()), for the next
    blocking call; none left is the relay's failure."""
    left = deadline - time.monotonic()
    if left <= 0:
        raise AdvertError(LATE)
    return left


def _connect(target: str, port: int, deadline: float) -> socket.socket:
    """A connection to `target`, each of its addresses tried in turn for at
    most TIMEOUT seconds, and none past `deadline`. socket.create_connection
    gives every address the whole timeout: a dead first address took all
    of the deadline, and the one that works was then too late."""
    error = None
    for family, kind, proto, _, address in socket.getaddrinfo(target, port, type=socket.SOCK_STREAM):
        sock = socket.socket(family, kind, proto)
        try:
            sock.settimeout(min(TIMEOUT, _left(deadline)))
            sock.connect(address)
            return sock
        except OSError as e:
            sock.close()
            error = e
        except BaseException:
            sock.close()
            raise
    raise error if error is not None else AdvertError(f"{target} has no address")


def _recv_exact(sock, n: int, deadline: float) -> bytes:
    buf = b""
    while len(buf) < n:
        sock.settimeout(_left(deadline))
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise AdvertError("the relay closed the connection")
        buf += chunk
    return buf


def _send_frame(sock, opcode: int, payload: bytes, deadline: float):
    """One masked, unfragmented client frame."""
    head = bytes([0x80 | opcode])
    n = len(payload)
    if n < 126:
        head += bytes([0x80 | n])
    elif n < 65536:
        head += bytes([0x80 | 126]) + struct.pack(">H", n)
    else:
        head += bytes([0x80 | 127]) + struct.pack(">Q", n)
    mask = os.urandom(4)
    sock.settimeout(_left(deadline))  # sendall's timeout is for all of it
    sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))


def _recv_message(sock, deadline: float) -> str:
    """The next text message, answering pings and skipping the rest."""
    while True:
        b0, b1 = _recv_exact(sock, 2, deadline)
        n = b1 & 0x7F
        if n == 126:
            (n,) = struct.unpack(">H", _recv_exact(sock, 2, deadline))
        elif n == 127:
            (n,) = struct.unpack(">Q", _recv_exact(sock, 8, deadline))
        if n > 65536:
            raise AdvertError("the relay sent an oversized frame")
        mask = _recv_exact(sock, 4, deadline) if b1 & 0x80 else None
        payload = _recv_exact(sock, n, deadline)
        if mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        opcode = b0 & 0x0F
        if opcode == 0x9:
            _send_frame(sock, 0xA, payload, deadline)
        elif opcode == 0x8:
            raise AdvertError("the relay closed the connection")
        elif opcode == 0x1 and b0 & 0x80:
            return payload.decode("utf-8", "replace")


def _open(url: str, resolve, deadline: float) -> socket.socket:
    """A WebSocket to the relay at `url`, upgraded and ready, within
    `deadline`. The caller closes it."""
    tls, host, port, path, npub = parse_relay(url)
    target = resolve(npub, timeout=min(TIMEOUT, _left(deadline))) if npub else host
    sock = _connect(target, port, deadline)
    try:
        if tls:
            sock.settimeout(_left(deadline))  # the handshake's timeout is for all of it
            sock = ssl.create_default_context().wrap_socket(sock, server_hostname=host)
        key = base64.b64encode(os.urandom(16)).decode()
        default_port = 443 if tls else 80
        host_header = host if port == default_port else f"{host}:{port}"
        sock.settimeout(_left(deadline))
        sock.sendall(
            (
                f"GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\n"
                f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                "Sec-WebSocket-Version: 13\r\nUser-Agent: fips2go-exit\r\n\r\n"
            ).encode()
        )
        # A byte at a time, so that nothing after the head is read here.
        head = b""
        while b"\r\n\r\n" not in head:
            if len(head) > 8192:
                raise AdvertError("the relay's answer is not a WebSocket upgrade")
            head += _recv_exact(sock, 1, deadline)
        status = head.split(b"\r\n", 1)[0].decode("latin-1")
        if " 101" not in status:
            raise AdvertError(f"the relay refused the WebSocket: {status}")
        return sock
    except BaseException:
        _close(sock)
        raise


def _close(sock):
    try:
        if sock is not None:
            sock.close()
    except OSError:
        pass


def publish(event: dict, url: str, resolve=fips_resolve, timeout=DEADLINE, what="advert") -> str:
    """Send `event` to one relay and return what it said ("" = accepted
    with no remark). Raises AdvertError when it was not accepted, or not
    within `timeout` seconds from now for all of it. `what` names the event
    in what is said: the advert, or an organization's list carried."""
    deadline = time.monotonic() + timeout
    sock = None
    try:
        sock = _open(url, resolve, deadline)
        _send_frame(
            sock, 0x1, json.dumps(["EVENT", event], separators=(",", ":"), ensure_ascii=False).encode(), deadline
        )
        while True:
            try:
                msg = json.loads(_recv_message(sock, deadline))
            except ValueError:
                continue
            if isinstance(msg, list) and len(msg) >= 3 and msg[0] == "OK" and msg[1] == event["id"]:
                remark = str(msg[3]) if len(msg) > 3 else ""
                if msg[2] is True:
                    return remark
                raise AdvertError(f"the relay rejected the {what}: {remark[:120]}")
    except socket.timeout:
        raise AdvertError(LATE) from None
    finally:
        _close(sock)


def fetch(question: dict, url: str, resolve=fips_resolve, timeout=DEADLINE, most=MOST) -> list:
    """The events one relay has for one filter (`question`), at most `most`,
    until it says it has sent all it has (EOSE), within `timeout` seconds
    from now for all of it; what it sent before the time was up, if it sent
    anything. Nothing in them is checked: they are a stranger's."""
    deadline = time.monotonic() + timeout
    sub_id = "fips2go-exit"
    events, sock = [], None
    try:
        sock = _open(url, resolve, deadline)
        _send_frame(sock, 0x1, json.dumps(["REQ", sub_id, dict(question, limit=most)], separators=(",", ":")).encode(),
                    deadline)
        while len(events) < most:
            try:
                msg = json.loads(_recv_message(sock, deadline))
            except ValueError:
                continue
            if not isinstance(msg, list) or len(msg) < 2 or msg[1] != sub_id:
                continue
            if msg[0] == "EVENT" and len(msg) >= 3 and isinstance(msg[2], dict):
                events.append(msg[2])
            elif msg[0] == "EOSE":
                break
            elif msg[0] == "CLOSED":
                raise AdvertError(f"the relay would not say: {str(msg[2] if len(msg) > 2 else '')[:120]}")
        return events
    except (AdvertError, OSError) as e:
        if events:
            return events
        if isinstance(e, socket.timeout):
            raise AdvertError(LATE) from None
        raise
    finally:
        _close(sock)


def _one_line(text: str) -> str:
    """What a relay said, as one printable line: the entrypoint reads the
    output a line per relay, and takes a line that starts with a URL for a
    relay to try again."""
    return "".join(c if c.isprintable() else " " for c in " ".join(text.split()))


def _at_once(urls, job, timeout):
    """`job(url)` for each relay, in a thread of its own, all at once:
    (True, what it returned) or (False, why it failed), in the order named.
    The wait ends `timeout` seconds from now (and a second later at most),
    so a relay stuck where no timeout reaches (looking up its name) is given
    up on all the same: its thread is left behind, and ends with the
    process."""
    results = [None] * len(urls)

    def one(i, url):
        try:
            results[i] = (True, job(url))
        except Exception as e:  # noqa: BLE001 — any failure is that relay's
            results[i] = (False, str(e) or type(e).__name__)

    threads = [threading.Thread(target=one, args=(i, url), daemon=True) for i, url in enumerate(urls)]
    end = time.monotonic() + timeout + 1
    for t in threads:
        t.start()
    for t in threads:
        t.join(max(0.0, end - time.monotonic()))
    return [r if r else (False, LATE) for r in list(results)]


def publish_all(event: dict, urls, timeout=DEADLINE, send=publish):
    """What each relay said, in the order named: (True, remark) where it
    took the advert, (False, why) where it did not. Each relay has `timeout`
    seconds, and they are asked at once (_at_once)."""
    return [(ok, _one_line(said)) for ok, said in _at_once(urls, lambda url: send(event, url, timeout=timeout), timeout)]


def main(argv):
    if not argv:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd, args = argv[0], argv[1:]
    try:
        if cmd == "check":
            access, name, about, country, operator, uplink = args[:6]
            if access not in ACCESS:
                raise AdvertError(f"access must be one of {', '.join(ACCESS)}")
            clean(name, MAX_NAME, "ADVERT_NAME")
            clean(about, MAX_ABOUT, "ADVERT_ABOUT")
            check_country(country)
            check_operator(operator)
            check_uplink(uplink)
            parse_relays(" ".join(args[6:]))
        elif cmd == "event":
            keyfile, access, name, about, country, operator, uplink, ttl = args
            print(json.dumps(build_event(read_key(keyfile), access, name, about, int(ttl), country=country,
                                         operator=check_operator(operator), uplink=check_uplink(uplink))))
        elif cmd == "publish":
            keyfile, access, name, about, country, npub, uplink, ttl = args[:8]
            named = args[8:]
            listing = named[named.index("--list") + 1:] if "--list" in named else None
            relays = parse_relays(" ".join(named if listing is None else named[:named.index("--list")]))
            list_relays = relays if listing is None else parse_relays(" ".join(listing))
            operator = check_operator(npub)
            event = build_event(read_key(keyfile), access, name, about, int(ttl), country=country, operator=operator,
                                uplink=check_uplink(uplink))
            accepted = 0
            for url, (ok, said) in zip(relays, publish_all(event, relays, DEADLINE)):
                if ok:
                    accepted += 1
                    print(f"{url}: accepted{' (' + said[:80] + ')' if said else ''}")
                else:
                    print(f"{url}: {said}")
            sys.stdout.flush()
            if operator:
                for line in operator_list(operator, npub.strip().lower(), event["pubkey"], list_relays, DEADLINE):
                    print(line)
            # 0: every relay took it; 3: some did; 1: none did. The
            # entrypoint tries again soon after anything but 0: a relay on
            # the mesh is often not reachable yet right after a start.
            return 0 if accepted == len(relays) else 3 if accepted else 1
        else:
            print(f"unknown command: {cmd}", file=sys.stderr)
            return 2
    except (AdvertError, exitctl.ConfigError, OSError, ValueError, IndexError) as e:
        print(f"advert: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
