#!/usr/bin/env python3
"""Check the translations of fips2go's string resources against the English.

    python3 -I android/check-translations.py [res dir] [qualifier ...]

With no qualifier (fa, ru, b+zh+Hans, ...) every values-<qualifier> folder
that holds strings is checked, and res/xml/locales_config.xml must list
exactly those languages and English. CI runs it on every pull request: a
placeholder a translation lost or added crashes the screen that formats it.

Errors (exit 1): a missing, extra or misplaced string; a string or plural
item whose placeholders differ from the English (an item of a quantity only
one number takes, as Arabic's two, may write its count as a word: the
plural's only number, or the one COUNT_ARG names); missing
or extra plural quantities for the language; unescaped ' or "; a leading @
or ?; a translation of ui_sentence_space other than the language needs; an
empty translation. Warnings: a different number of \\n; text left in English.
"""
import re
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path

# CLDR plural categories Android uses for integers.
QUANTITIES = {
    "fa": {"one", "other"},
    "ru": {"one", "few", "many", "other"},
    "uk": {"one", "few", "many", "other"},
    "zh": {"other"},
    "ar": {"zero", "one", "two", "few", "many", "other"},
    "es": {"one", "many", "other"},
    "fr": {"one", "many", "other"},
    "pt": {"one", "many", "other"},
    "de": {"one", "other"},
    "tr": {"one", "other"},
    "id": {"other"},
}
# Quantities that only one number takes (Arabic zero, one and two; German
# one): the number may be written as a word there ("رابطان", two links), so
# the count's own %d may go. Every other placeholder stays.
SINGLE = {
    "ar": {"zero", "one", "two"},
    "de": {"one"},
    "es": {"one"},
    "tr": {"one"},
}
# Plurals with more than one number: which of them the code passes to
# getQuantityString as the quantity, the only one an item may write as a
# word. Without an entry here no number of such a plural may go.
COUNT_ARG = {
    "update_error_wrong_size": "%2$d",  # Updater.kt: quantity(apk.length())
    "exits_found_here": "%1$d",  # ExitsActivity.kt: n
    "exits_found_relays_here": "%1$d",
    "exits_found_in_here": "%1$d",
    "exits_found_in_relays_here": "%1$d",
    "exits_packages_from": "%3$d",  # ExitsActivity.kt: days
    "shop_package_offer": "%4$d",  # ShopActivity.kt: days
    "shop_order_title": "%3$d",  # ShopActivity.kt: days
    "exits_others_reports": "%1$d",  # ExitsActivity.kt: count
    "exits_others_age": "%3$d",  # ExitsActivity.kt: periods
}
# Scripts without spaces between words join sentences with nothing.
NO_SPACE = {"zh", "ja"}
# Android's resource folders keep Java's old codes: Indonesian is values-in.
LEGACY = {"id": "in", "he": "iw", "yi": "ji"}

# Java's format conversions; no space flag, so "50% off" holds none.
PH = re.compile(r"%(?:(\d+)\$)?[-#+0,(]*\d*(?:\.\d+)?([sSdfxXoceEgGbBhHn%])")
KEEP = re.compile(
    r"fips2go|FIPS|fips|Nostr|npub|nsec|\.fips|https?://|wss?://|"
    r"IPv[46]|UDP|TCP|DNS|mDNS|VPN|Wi-Fi|Bluetooth|Cashu|Lightning|GitHub|"
    r"Zapstore|Blossom|SHA-256|ws://|OK|kB|MB|GB|TB"
)


def placeholders(text):
    out = Counter()
    for m in PH.finditer(text):
        if m.group(2) == "%":
            continue
        out[f"%{m.group(1) or '?'}${m.group(2)}"] += 1
    return out


def text(el):
    """All of an element's text, inline markup (<b>, <xliff:g>) included."""
    return "".join(el.itertext())


def load(folder):
    """name -> (file, kind, text or {quantity: text}), from every XML file of the folder."""
    out = {}
    for f in sorted(Path(folder).glob("*.xml")):
        root = ET.parse(f).getroot()
        for el in root:
            if not isinstance(el.tag, str) or el.get("translatable") == "false":
                continue
            name = el.get("name")
            if el.tag == "string":
                out[name] = (f.name, "string", text(el))
            elif el.tag == "plurals":
                items = {i.get("quantity"): text(i) for i in el if i.tag == "item"}
                out[name] = (f.name, "plurals", items)
            elif el.tag == "string-array":
                out[name] = (f.name, "array", [text(i) for i in el])
    return out


def raw_problems(text):
    """Escaping mistakes aapt2 would turn into wrong text."""
    probs = []
    s = text.strip()
    quoted = len(s) >= 2 and s[0] == '"' and s[-1] == '"'
    if not quoted:
        if re.search(r"(?<!\\)'", text):
            probs.append("unescaped ' (write \\')")
        if re.search(r'(?<!\\)"', text):
            probs.append('unescaped " (write \\" or use typographic quotes)')
    if s[:1] in ("@", "?"):
        probs.append(f"starts with {s[0]} (write \\{s[0]})")
    if re.search(r"\\u(?![0-9a-fA-F]{4})", text):
        probs.append("\\u not followed by four hex digits")
    return probs


def count_arg(name, src):
    """The placeholder that holds a plural's count: its only number, or COUNT_ARG's."""
    numbers = [p for p in placeholders(src) if p.endswith("d")]
    return numbers[0] if len(numbers) == 1 else COUNT_ARG.get(name)


def count_as_word(lang, quantity, name, src, dst):
    """An item of a one-number quantity that writes its count as a word."""
    if quantity not in SINGLE.get(lang, ()):
        return False
    gone = placeholders(src) - placeholders(dst)
    return not placeholders(dst) - placeholders(src) and list(gone.elements()) == [count_arg(name, src)]


def check(res, qual):
    lang = qual.split("+")[1] if qual.startswith("b+") else qual.split("-")[0]
    lang = {v: k for k, v in LEGACY.items()}.get(lang, lang)
    en = load(res / "values")
    tr_dir = res / f"values-{qual}"
    if not tr_dir.is_dir():
        print(f"error: no folder {tr_dir}")
        return 1
    tr = load(tr_dir)
    want_q = QUANTITIES.get(lang)
    errors, warnings = [], []
    if want_q is None:
        errors.append(f"{lang}: its plural quantities are not known here; add them to QUANTITIES (CLDR)")

    for name, (f, kind, val) in en.items():
        if name not in tr:
            errors.append(f"{f}: {name}: missing")
            continue
        tf, tkind, tval = tr[name]
        if tf != f:
            errors.append(f"{name}: in {tf}, belongs in {f}")
        if tkind != kind:
            errors.append(f"{f}: {name}: is a {tkind}, the English is a {kind}")
            continue
        if kind == "string":
            texts = {"": (val, tval)}
        elif kind == "plurals":
            if want_q is not None and set(tval) != want_q:
                errors.append(
                    f"{f}: {name}: quantities {sorted(tval)}, {lang} needs {sorted(want_q)}"
                )
            ref = val.get("other", "")
            texts = {q: (ref, t) for q, t in tval.items()}
        else:
            continue
        for q, (src, dst) in texts.items():
            where = f"{f}: {name}{'[' + q + ']' if q else ''}"
            if not dst.strip() and src.strip() and name != "ui_sentence_space":
                errors.append(f"{where}: empty")
            if placeholders(src) != placeholders(dst) and not count_as_word(lang, q, name, src, dst):
                errors.append(
                    f"{where}: placeholders {dict(placeholders(dst))}, English has {dict(placeholders(src))}"
                )
            for p in raw_problems(dst):
                errors.append(f"{where}: {p}")
            if src.count("\\n") != dst.count("\\n"):
                warnings.append(f"{where}: {dst.count(chr(92) + 'n')} \\n, English has {src.count(chr(92) + 'n')}")
            words = re.sub(KEEP, "", src)
            if dst == src and len(re.findall(r"[A-Za-z]{3,}", words)) >= 2:
                warnings.append(f"{where}: same as the English")

    for name, (tf, _, _) in tr.items():
        if name not in en:
            errors.append(f"{tf}: {name}: not in the English (removed or misspelt)")

    if "ui_sentence_space" in tr:
        got = tr["ui_sentence_space"][2]
        want = '""' if lang in NO_SPACE else '" "'
        if got != want:
            errors.append(f"ui_sentence_space: {got!r}, {lang} needs {want!r}")

    flag = tr_dir / "translation.xml"
    if not flag.exists() or "<bool name=\"translation_by_machine\">true</bool>" not in flag.read_text():
        errors.append(f"{flag.name}: needs <bool name=\"translation_by_machine\">true</bool>")

    for w in warnings:
        print("warning:", w)
    for e in errors:
        print("error:", e)
    print(f"{qual}: {len(tr)} of {len(en)} names, {len(errors)} errors, {len(warnings)} warnings")
    return len(errors)


def qualifier(tag):
    """The values-<qualifier> folder of a locales_config tag."""
    parts = tag.split("-")
    parts[0] = LEGACY.get(parts[0], parts[0])
    if len(parts) > 1 and len(parts[1]) == 4:  # a script: zh-Hans
        return "b+" + "+".join(parts)
    if len(parts) == 2:  # a region: pt-BR
        return f"{parts[0]}-r{parts[1]}"
    return "-".join(parts)


def main():
    res = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent / "app/src/main/res"
    quals = sys.argv[2:]
    errors = 0
    if not quals:
        # Any folder with text in it, whatever its files are called.
        quals = sorted(d.name[len("values-"):] for d in res.glob("values-*") if load(d))
        config = res / "xml" / "locales_config.xml"
        ns = "{http://schemas.android.com/apk/res/android}name"
        listed = {qualifier(el.get(ns)) for el in ET.parse(config).getroot() if el.tag == "locale"}
        for q in sorted(set(quals) - listed):
            print(f"error: values-{q} is not listed in {config.name}")
            errors += 1
        for q in sorted(listed - set(quals) - {"en"}):
            print(f"error: {config.name} lists {q}, which has no values-{q} folder")
            errors += 1
        if "en" not in listed:
            print(f"error: {config.name} does not list en")
            errors += 1
    en = load(res / "values")
    for name, arg in COUNT_ARG.items():
        if name not in en or en[name][1] != "plurals" or arg not in placeholders(en[name][2]["other"]):
            print(f"error: COUNT_ARG: {name} is no plural of the English with {arg}")
            errors += 1
    for q in quals:
        errors += check(res, q)
    sys.exit(1 if errors else 0)


if __name__ == "__main__":
    main()
