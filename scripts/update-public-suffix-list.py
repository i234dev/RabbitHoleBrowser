#!/usr/bin/env python3
"""Regenerate crates/net/data/public_suffix_list.dat from the Public Suffix List.

Usage:
  python3 -B scripts/update-public-suffix-list.py [LOCAL_FILE]

Without an argument the list is downloaded from
https://publicsuffix.org/list/public_suffix_list.dat. With a local file, the
download is skipped (the source line then names the file). Standard library
only.

The output keeps the MPL-2.0 header, records the source, the download date and
the list's own VERSION/COMMIT lines, and then holds one rule per line: ICANN and
PRIVATE sections merged, comments dropped, Unicode rules converted to punycode
(so the browser needs no IDNA code at runtime), duplicates removed, sorted.
Rules that cannot be converted are skipped and reported on stderr.
"""
import datetime
import sys
import urllib.request

URL = "https://publicsuffix.org/list/public_suffix_list.dat"
OUT = "crates/net/data/public_suffix_list.dat"


def to_ascii(rule):
    """Punycode form of one rule (labels may be `*`), or None when impossible."""
    prefix = ""
    if rule.startswith("!"):
        prefix, rule = "!", rule[1:]
    labels = []
    for label in rule.split("."):
        if label == "*" or label.isascii():
            labels.append(label.lower())
            continue
        try:
            labels.append(label.encode("idna").decode("ascii").lower())
        except UnicodeError:
            return None
    return prefix + ".".join(labels)


def main():
    if len(sys.argv) > 1:
        with open(sys.argv[1], encoding="utf-8") as f:
            text = f.read()
        source = "local file " + sys.argv[1]
    else:
        with urllib.request.urlopen(URL, timeout=60) as r:
            text = r.read().decode("utf-8")
        source = URL
    license_lines = []
    meta = []
    rules = set()
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        if line.startswith("//"):
            if len(license_lines) < 3 and not meta and "BEGIN" not in line:
                license_lines.append(line)
            if line.startswith(("// VERSION:", "// COMMIT:")):
                meta.append(line)
            continue
        rule = line.split()[0]
        ascii_rule = to_ascii(rule)
        if ascii_rule is None or not ascii_rule.isascii():
            print("skipped (cannot convert to punycode): " + rule, file=sys.stderr)
            continue
        rules.add(ascii_rule)
    if len(license_lines) < 3 or not rules:
        sys.exit("unexpected input: no license header or no rules")
    today = datetime.date.today().isoformat()
    header = license_lines + [
        "",
        "// Normalized by scripts/update-public-suffix-list.py: ICANN and PRIVATE",
        "// sections merged, comments dropped, rules in punycode, sorted.",
        "// Source: " + source,
        "// Downloaded: " + today,
    ] + meta + [""]
    with open(OUT, "w", encoding="ascii", newline="\n") as f:
        f.write("\n".join(header) + "\n".join(sorted(rules)) + "\n")
    print("wrote %s: %d rules" % (OUT, len(rules)), file=sys.stderr)


if __name__ == "__main__":
    main()
