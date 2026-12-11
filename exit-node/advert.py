#!/usr/bin/env python3
"""fips2go exit node: the exit's advert on Nostr.

An exit that wants to be found says so with one Nostr event, signed with its
own fips key. A fips identity is a Nostr key, so the advert's author IS the
exit: a phone that reads it knows the npub to route to, and nobody else can
advertise that exit. Standard library only, like exitctl.py: the signature
(BIP-340) and the WebSocket client are written out here so the container
needs no further tool, and so both can be tested.

    advert.py check   ACCESS NAME ABOUT COUNTRY RELAY...  validate, print nothing
    advert.py event   KEYFILE ACCESS NAME ABOUT COUNTRY TTL
                                                          the signed event (stdout)
    advert.py publish KEYFILE ACCESS NAME ABOUT COUNTRY TTL RELAY...
                                                          sign and send; one line per relay;
                                                          ends 0 when every relay took it,
                                                          3 when some did, 1 when none did
    advert.py operator [--days N]                         the event for the operator to sign
                                                          with their own Nostr key: that they
                                                          run this exit, for N days (182; 366
                                                          at most)
    advert.py operator SIGNED | -                         take it back signed, check it, and
                                                          keep it beside the key: each advert
                                                          then names the operator

NAME, ABOUT and COUNTRY may each be "" for none. `operator` works on the
exit's key in KEY_FILE (/data/fips.key), and keeps the signed event beside
it, in operator.json, which `event` and `publish` read beside KEYFILE.

The event (the contract with the phone, shim/src/exitfind.rs):

    kind     30078  (NIP-78 application data: addressable, one per author)
    tags     ["d", "fips-exit"]
             ["v", "1"]                  the wire contract: IPv4-in-IPv6, next
                                         header 4, inner 100.64.0.0/10 address
             ["access", "open" | "allow-list"]
             ["name", <up to 40 characters>]        optional
             ["about", <up to 200 characters>]      optional
             ["country", <ISO 3166-1 alpha-2>]      optional: "DE", "IS", …
             ["p", <operator, hex>, "", "operator", <created_at>, <expiration>, <sig, hex>]
                                                    optional: who runs it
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
docs/paid-exit.md). The advert expires TTL seconds after it was made and is
published again well before that, so an exit that has gone away drops out of
the lists by itself.

Who runs it (fips-exit's docs/web-of-trust.md, phase 1): the operator signs,
with their own Nostr key and their own signer, an event that says they run
this exit until a date,

    kind 30078, by the operator's key
    tags     ["d", "fips-exit-operator"] ["p", <the exit's key, hex>]
             ["expiration", <unix seconds>]      at most 366 days after created_at
    content  ""

and each advert carries their key, the two dates and their signature in the
`p` tag above, from which a reader rebuilds that event and checks it. Their
secret key never comes here: `operator` prints the event, and takes it back
signed. A reader names the operator only when the signature holds; any exit
can write any key there.

A relay is `wss://host[:port][/path]`, `ws://…`, or one on the mesh:
`ws://<npub>.fips[:port][/path]`. A mesh relay's address is asked of the fips
daemon's own resolver on [::1]:5354 — which is also what tells the daemon
whose address it is, so that it can route there.
"""

import base64
import hashlib
import json
import os
import re
import socket
import ssl
import struct
import sys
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
FIPS_DNS = ("::1", 5354)
# The operator's word that they run this exit (fips-exit-proto's
# OPERATOR_D_TAG, OPERATOR_ROLE and MAX_OPERATOR_SECS): signed for
# OPERATOR_DAYS unless asked otherwise, and said to run out from
# OPERATOR_WARN before it does. MAX_SKEW is how far ahead of this clock an
# event may be dated, as a reader allows.
OPERATOR_D_TAG = "fips-exit-operator"
OPERATOR_ROLE = "operator"
OPERATOR_DAYS = 182
MAX_OPERATOR = 366 * 86400
OPERATOR_WARN = 30 * 86400
OPERATOR_MAX_BYTES = 64 * 1024
MAX_SKEW = 600
# The exit's key in the container; the operator's signed event is kept
# beside it.
KEY_FILE = "/data/fips.key"
SIGN_AGAIN = "docker compose exec -T fips-exit /opt/exit/advert.py operator, to sign again"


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


def npub_of(pub: bytes) -> str:
    """The npub (NIP-19) of an x-only public key."""
    values, acc, bits = [], 0, 0
    for byte in pub:
        acc, bits = (acc << 8) | byte, bits + 8
        while bits >= 5:
            bits -= 5
            values.append((acc >> bits) & 31)
    if bits:
        values.append((acc << (5 - bits)) & 31)
    expanded = [ord(c) >> 5 for c in "npub"] + [0] + [ord(c) & 31 for c in "npub"]
    check = exitctl._polymod(expanded + values + [0] * 6) ^ 1
    values += [(check >> (5 * (5 - i))) & 31 for i in range(6)]
    return "npub1" + "".join(exitctl.CHARSET[v] for v in values)


# ---- who runs it -----------------------------------------------------------
# As fips-exit's own script does it (`fips-exit operator`), and as
# fips-exit-proto reads it.


def _is_hex(text, digits):
    return isinstance(text, str) and re.fullmatch(f"[0-9a-f]{{{digits}}}", text) is not None


def _whole(value, low, high):
    return isinstance(value, int) and not isinstance(value, bool) and low <= value <= high


def _when(unix):
    """A moment for the operator, in UTC, as clients show it."""
    try:
        return time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime(unix))
    except (OverflowError, OSError, ValueError):
        return str(unix)


def operator_signed(operator, exit_key):
    """What the operator signed for the exit whose key is `exit_key` (hex):
    NIP-01's serialization of their event, whose SHA-256 is its id. As
    fips-exit-proto's Operator::signed writes it."""
    return (
        f'[0,"{operator["key"]}",{operator["created_at"]},{KIND},[["d","{OPERATOR_D_TAG}"],'
        f'["p","{exit_key}"],["expiration","{operator["expiration"]}"]],""]'
    )


def operator_in_date(operator, now):
    """Whether the operator's fields may be believed at `now`, the signature
    aside: as fips-exit-proto's Operator::in_date says."""
    created_at, expiration = operator.get("created_at"), operator.get("expiration")
    return (
        _is_hex(operator.get("key"), 64)
        and _is_hex(operator.get("sig"), 128)
        and _whole(created_at, 0, 10**20 - 1)
        and _whole(expiration, 0, 10**20 - 1)
        and created_at <= now + MAX_SKEW
        and expiration > now
        and created_at < expiration <= created_at + MAX_OPERATOR
    )


def operator_holds(operator, exit_key, now):
    """Whether the operator's fields are in date and their signature is
    theirs, over what they signed for this exit."""
    if not operator_in_date(operator, now):
        return False
    said = hashlib.sha256(operator_signed(operator, exit_key).encode()).digest()
    return verify(said, bytes.fromhex(operator["key"]), bytes.fromhex(operator["sig"]))


def operator_unsigned(exit_key, now, days):
    """The event for the operator to sign, as signers take one: no pubkey,
    id or signature, which the signer adds."""
    return {
        "kind": KIND,
        "created_at": now,
        "content": "",
        "tags": [["d", OPERATOR_D_TAG], ["p", exit_key], ["expiration", str(now + days * 86400)]],
    }


def operator_of(event, exit_key, now):
    """The operator's fields from `event`, as a signer gave it back: the
    event that was printed, signed by anyone, holding at `now`. AdvertError
    says what is wrong with it."""
    if not isinstance(event, dict):
        raise AdvertError("not a Nostr event (a JSON object)")
    tags = event.get("tags")
    if (
        event.get("kind") != KIND
        or event.get("content") != ""
        or not isinstance(tags, list)
        or len(tags) != 3
        or tags[0] != ["d", OPERATOR_D_TAG]
        or not isinstance(tags[2], list)
        or len(tags[2]) != 2
        or tags[2][0] != "expiration"
        or not isinstance(tags[2][1], str)
        or not re.fullmatch(r"[1-9][0-9]{0,19}", tags[2][1])
    ):
        raise AdvertError("not the event `advert.py operator` prints: its kind, tags or content differ")
    if tags[1] != ["p", exit_key]:
        raise AdvertError("signed for another exit, not this one (its p tag names another key)")
    operator = {
        "key": event.get("pubkey"),
        "created_at": event.get("created_at"),
        "expiration": int(tags[2][1]),
        "sig": event.get("sig"),
    }
    if not (
        _is_hex(operator["key"], 64)
        and _is_hex(operator["sig"], 128)
        and _is_hex(event.get("id"), 64)
        and _whole(operator["created_at"], 0, 10**20 - 1)
    ):
        raise AdvertError("not signed: no pubkey, id or sig in lower-case hex, or no created_at")
    if operator["key"] == exit_key:
        raise AdvertError("signed with this exit's own key: the operator signs with theirs")
    if hashlib.sha256(operator_signed(operator, exit_key).encode()).hexdigest() != event["id"]:
        raise AdvertError("its id is not the hash of what it says")
    if operator["expiration"] <= now:
        raise AdvertError(f"it ran out on {_when(operator['expiration'])}")
    if operator["expiration"] <= operator["created_at"]:
        raise AdvertError("it ends before it was signed")
    if operator["created_at"] > now + MAX_SKEW:
        raise AdvertError(f"signed at {_when(operator['created_at'])}, ahead of this clock")
    if not operator_in_date(operator, now):
        raise AdvertError(f"it holds for longer than 366 days: signed at {_when(operator['created_at'])}, until "
                          f"{_when(operator['expiration'])}. A signer that sets its own created_at, earlier than in "
                          f"the event printed, makes it so: print it again for fewer days")
    if not operator_holds(operator, exit_key, now):
        raise AdvertError("its signature is not its pubkey's")
    return operator


def operator_file(keyfile):
    """Where the operator's signed event is kept: beside the exit's key."""
    return os.path.join(os.path.dirname(os.path.abspath(keyfile)), "operator.json")


def _shown(text, limit):
    """Text as it may be printed: cut, and with nothing that would do
    something to the terminal or the log it goes to."""
    return "".join(c if c.isprintable() else "?" for c in str(text)[:limit])


def kept_operator(keyfile, exit_key, now, expires):
    """The operator's fields for an advert that runs until `expires`, from
    operator_file(keyfile), and what to tell the operator: (fields or None,
    note or None). No file, no operator, and nothing to say."""
    path = operator_file(keyfile)
    try:
        with open(path, "rb") as file:
            held = file.read(OPERATOR_MAX_BYTES + 1)
    except FileNotFoundError:
        return None, None
    except OSError as error:
        return None, f"{path}: {error.strerror}: the advert names no operator"
    try:
        if len(held) > OPERATOR_MAX_BYTES:
            raise AdvertError("too large for one event")
        operator = operator_of(json.loads(held), exit_key, now)
    except (ValueError, RecursionError, AdvertError) as error:
        return None, f"{path}: {_shown(error, 160)}: the advert names no operator ({SIGN_AGAIN})"
    if operator["expiration"] < expires:
        return None, (
            f"the operator's event runs out on {_when(operator['expiration'])}, before this advert would: "
            f"the advert names no operator ({SIGN_AGAIN})"
        )
    if operator["expiration"] - now <= OPERATOR_WARN:
        return operator, (
            f"the operator's event runs out on {_when(operator['expiration'])}: sign again before then "
            f"({SIGN_AGAIN}), or the adverts stop naming them"
        )
    return operator, None


def take_operator(keyfile, held, now, ttl_least):
    """Keep the signed event in `held` (bytes) for the exit whose key is in
    `keyfile`, if it holds for an advert of `ttl_least` seconds made now.
    Its fields, and where it is kept."""
    exit_key = pubkey(read_key(keyfile)).hex()
    if len(held) > OPERATOR_MAX_BYTES:
        raise AdvertError("not taken: too large for one event")
    try:
        event = json.loads(held)
    except (ValueError, RecursionError) as error:
        raise AdvertError(f"not JSON: {_shown(error, 120)}") from None
    try:
        operator = operator_of(event, exit_key, now)
    except AdvertError as error:
        raise AdvertError(f"not taken: {error}") from None
    if operator["expiration"] < now + ttl_least:
        raise AdvertError(
            f"not taken: it runs out on {_when(operator['expiration'])}, before an advert made now would; "
            "sign it again, for longer"
        )
    path = operator_file(keyfile)
    temporary = path + ".new"
    try:
        with open(temporary, "w") as file:
            file.write(json.dumps(event, separators=(",", ":"), ensure_ascii=True) + "\n")
        os.chmod(temporary, 0o644)
        os.replace(temporary, path)
    except OSError:
        try:
            os.remove(temporary)
        except OSError:
            pass
        raise
    return operator, path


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


def build_event(
    seckey: bytes, access: str, name: str, about: str, ttl: int, now=None, aux=None, country="", operator=None
):
    """The signed advert, as a dict ready for `["EVENT", …]`. `operator`:
    the fields kept_operator() gives, to name who runs it."""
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
    pub = pubkey(seckey).hex()
    if operator is not None:
        if not (isinstance(operator, dict) and operator_in_date(operator, now)
                and operator["expiration"] >= now + ttl and operator["key"] != pub):
            raise AdvertError("the operator's event is not in shape, or runs out before the advert would")
        tags.append(["p", operator["key"], "", OPERATOR_ROLE, str(operator["created_at"]),
                     str(operator["expiration"]), operator["sig"]])
    tags.append(["expiration", str(now + ttl)])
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


def _recv_exact(sock, n: int) -> bytes:
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise AdvertError("the relay closed the connection")
        buf += chunk
    return buf


def _send_frame(sock, opcode: int, payload: bytes):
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
    sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))


def _recv_message(sock) -> str:
    """The next text message, answering pings and skipping the rest."""
    while True:
        b0, b1 = _recv_exact(sock, 2)
        n = b1 & 0x7F
        if n == 126:
            (n,) = struct.unpack(">H", _recv_exact(sock, 2))
        elif n == 127:
            (n,) = struct.unpack(">Q", _recv_exact(sock, 8))
        if n > 65536:
            raise AdvertError("the relay sent an oversized frame")
        mask = _recv_exact(sock, 4) if b1 & 0x80 else None
        payload = _recv_exact(sock, n)
        if mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        opcode = b0 & 0x0F
        if opcode == 0x9:
            _send_frame(sock, 0xA, payload)
        elif opcode == 0x8:
            raise AdvertError("the relay closed the connection")
        elif opcode == 0x1 and b0 & 0x80:
            return payload.decode("utf-8", "replace")


def publish(event: dict, url: str, resolve=fips_resolve, timeout=TIMEOUT) -> str:
    """Send `event` to one relay and return what it said ("" = accepted
    with no remark). Raises AdvertError when it was not accepted."""
    tls, host, port, path, npub = parse_relay(url)
    target = resolve(npub) if npub else host
    sock = socket.create_connection((target, port), timeout=timeout)
    try:
        if tls:
            sock = ssl.create_default_context().wrap_socket(sock, server_hostname=host)
        sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        default_port = 443 if tls else 80
        host_header = host if port == default_port else f"{host}:{port}"
        sock.sendall(
            (
                f"GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\n"
                f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                "Sec-WebSocket-Version: 13\r\nUser-Agent: fips2go-exit\r\n\r\n"
            ).encode()
        )
        head = b""
        while b"\r\n\r\n" not in head:
            if len(head) > 8192:
                raise AdvertError("the relay's answer is not a WebSocket upgrade")
            head += _recv_exact(sock, 1)
        status = head.split(b"\r\n", 1)[0].decode("latin-1")
        if " 101" not in status:
            raise AdvertError(f"the relay refused the WebSocket: {status}")
        _send_frame(sock, 0x1, json.dumps(["EVENT", event], separators=(",", ":"), ensure_ascii=False).encode())
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                msg = json.loads(_recv_message(sock))
            except ValueError:
                continue
            if isinstance(msg, list) and len(msg) >= 3 and msg[0] == "OK" and msg[1] == event["id"]:
                remark = str(msg[3]) if len(msg) > 3 else ""
                if msg[2] is True:
                    return remark
                raise AdvertError(f"the relay rejected the advert: {remark[:120]}")
        raise AdvertError("the relay did not answer in time")
    finally:
        try:
            sock.close()
        except OSError:
            pass


def signed_advert(keyfile, access, name, about, country, ttl, now=None):
    """The advert for the exit whose key is in `keyfile`, naming the operator
    whose signed event is kept beside it where it holds; and what to tell
    the operator about that event, if anything."""
    now = int(time.time()) if now is None else now
    seckey = read_key(keyfile)
    operator, note = kept_operator(keyfile, pubkey(seckey).hex(), now, now + ttl)
    return build_event(seckey, access, name, about, ttl, now=now, country=country, operator=operator), note


def advert_ttl():
    """How long each advert holds: three of ADVERT_INTERVAL, as the
    entrypoint publishes it (`docker compose exec` runs with the container's
    environment)."""
    interval = os.environ.get("ADVERT_INTERVAL", "3600")
    return 3 * (int(interval) if re.fullmatch(r"[0-9]{1,6}", interval) else 3600)


def operator_command(args, keyfile=None, now=None, stdin=None):
    """`operator [--days N]`: print the event to sign. `operator SIGNED | -`:
    take it back signed, and keep it, if it holds for an advert made now."""
    keyfile = KEY_FILE if keyfile is None else keyfile
    now = int(time.time()) if now is None else now
    ttl = advert_ttl()
    days = OPERATOR_DAYS
    if "--days" in args[1:]:
        raise AdvertError("--days goes with printing the event to sign (operator --days N), not with taking it back")
    if args and args[0] == "--days":
        if len(args) != 2 or not re.fullmatch(r"[1-9][0-9]{0,2}", args[1]) or int(args[1]) > MAX_OPERATOR // 86400:
            raise AdvertError(f"--days is a number of days from 1 to {MAX_OPERATOR // 86400}, and nothing after it")
        days, args = int(args[1]), []
    if len(args) > 1:
        raise AdvertError("operator: one file at most")
    if not args:
        exit_key = pubkey(read_key(keyfile)).hex()
        kept, note = kept_operator(keyfile, exit_key, now, now + ttl)
        if kept:
            print(f"advert: now named: {npub_of(bytes.fromhex(kept['key']))}, until {_when(kept['expiration'])}",
                  file=sys.stderr)
        elif note:
            print(f"advert: {note}", file=sys.stderr)
        print(json.dumps(operator_unsigned(exit_key, now, days)))
        print("advert: sign this event with your own Nostr key (nak, a NIP-46 bunker, a browser extension; "
              "with Amber on a phone: fips-exit-pay sign <a file with it>, from fips-exit), and give it back: "
              "docker compose exec -T fips-exit /opt/exit/advert.py operator - < <the signed file>", file=sys.stderr)
        return 0
    if args[0] == "-":
        held = (sys.stdin.buffer if stdin is None else stdin).read(OPERATOR_MAX_BYTES + 1)
    else:
        with open(args[0], "rb") as file:
            held = file.read(OPERATOR_MAX_BYTES + 1)
    operator, path = take_operator(keyfile, held, now, ttl)
    print(f"operator: {npub_of(bytes.fromhex(operator['key']))}, until {_when(operator['expiration'])} "
          f"(kept in {path}). The next advert names them. To end it, delete that file: that stops this exit, "
          f"but whoever holds its key can copy the signature from an advert until that date.")
    return 0


def main(argv):
    if not argv:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd, args = argv[0], argv[1:]
    try:
        if cmd == "check":
            access, name, about, country = args[:4]
            if access not in ACCESS:
                raise AdvertError(f"access must be one of {', '.join(ACCESS)}")
            clean(name, MAX_NAME, "ADVERT_NAME")
            clean(about, MAX_ABOUT, "ADVERT_ABOUT")
            check_country(country)
            parse_relays(" ".join(args[4:]))
        elif cmd == "event":
            keyfile, access, name, about, country, ttl = args
            event, note = signed_advert(keyfile, access, name, about, country, int(ttl))
            if note:
                print(f"advert: {note}", file=sys.stderr)
            print(json.dumps(event))
        elif cmd == "publish":
            keyfile, access, name, about, country, ttl = args[:6]
            relays = parse_relays(" ".join(args[6:]))
            event, note = signed_advert(keyfile, access, name, about, country, int(ttl))
            # Said with what each relay answered: the entrypoint logs it all.
            named = [t for t in event["tags"] if t[0] == "p" and t[3:4] == [OPERATOR_ROLE]]
            if named:
                print(f"names its operator {npub_of(bytes.fromhex(named[0][1]))}, until {_when(int(named[0][5]))}")
            if note:
                print(note)
            accepted = 0
            for url in relays:
                try:
                    remark = publish(event, url)
                    accepted += 1
                    print(f"{url}: accepted{' (' + remark[:80] + ')' if remark else ''}")
                except (AdvertError, OSError) as e:
                    print(f"{url}: {e}")
            # 0: every relay took it; 3: some did; 1: none did. The
            # entrypoint tries again soon after anything but 0: a relay on
            # the mesh is often not reachable yet right after a start.
            return 0 if accepted == len(relays) else 3 if accepted else 1
        elif cmd == "operator":
            return operator_command(args)
        else:
            print(f"unknown command: {cmd}", file=sys.stderr)
            return 2
    except (AdvertError, exitctl.ConfigError, OSError, ValueError, IndexError) as e:
        print(f"advert: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
