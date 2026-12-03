#!/usr/bin/env python3
"""Generate the Unicode 17.0.0 IDNA data used by the URL host parser.

Usage: gen_idna_tables.py <ucd-dir> > crates/net/src/idna_table.rs

Inputs (all from Unicode 17.0.0, placed in one directory):
  https://www.unicode.org/Public/17.0.0/idna/IdnaMappingTable.txt
  https://www.unicode.org/Public/17.0.0/ucd/extracted/DerivedBidiClass.txt
  https://www.unicode.org/Public/17.0.0/ucd/extracted/DerivedJoiningType.txt
  https://www.unicode.org/Public/17.0.0/ucd/extracted/DerivedGeneralCategory.txt
The pinned hashes make regeneration independent of the host Python Unicode version.
Unicode data is distributed under https://www.unicode.org/license.txt.
"""
import hashlib
import pathlib
import sys

EXPECTED = {
    'IdnaMappingTable.txt': '87f05505dc026fdb2bff16132bdc68a8014675836882a9a2b1844540ad3be382',
    'DerivedBidiClass.txt': '4867b4b7f0731ed1bfcd34cc6251211ff1542541fce0734b6fbda139ee80b3a4',
    'DerivedJoiningType.txt': 'f39ebe974825d6736aee15582250307aa532b2cfab3caf3f86bd23fddc9c5c4d',
    'DerivedGeneralCategory.txt': 'd62e5bab70ca74f099343f71224fa051cb1fdd61a1ab45c0488c44cfc0b6102e',
}
root = pathlib.Path(sys.argv[1])
inputs = {}
for name, expected in EXPECTED.items():
    data = (root / name).read_bytes()
    if hashlib.sha256(data).hexdigest() != expected:
        raise SystemExit(f'{name}: unexpected input hash (Unicode 17.0.0 required)')
    inputs[name] = data.decode('utf-8')


def records(name):
    """Yield (first, last, fields) for each data line of a UCD file."""
    for line in inputs[name].splitlines():
        fields = [s.strip() for s in line.split('#')[0].split(';')]
        if len(fields) < 2:
            continue
        bounds = fields[0].split('..')
        yield int(bounds[0], 16), int(bounds[-1], 16), fields[1:]


def merge(entries):
    """Merge adjacent (first, last, value) ranges with the same value."""
    out = []
    for a, b, value in sorted(entries):
        if out and a == out[-1][1] + 1 and value == out[-1][2]:
            out[-1] = (out[-1][0], b, value)
        else:
            out.append((a, b, value))
    return out


# Mapping table: statuses 0 valid, 1 ignored, 2 mapped, 3 deviation, 4 disallowed.
STATUS = {'valid': 0, 'ignored': 1, 'mapped': 2, 'deviation': 3, 'disallowed': 4}
rows = []
pool = []


def intern(values):
    n = len(values)
    for i in range(len(pool) - n + 1):
        if pool[i:i + n] == values:
            return i
    pool.extend(values)
    return len(pool) - n


for a, b, fields in records('IdnaMappingTable.txt'):
    status = STATUS[fields[0]]
    mapping = [int(v, 16) for v in fields[1].split()] if len(fields) > 1 and status == 2 else []
    if mapping:
        rows.append((a, b, status, intern(mapping), len(mapping)))
    elif rows and rows[-1][1] + 1 == a and rows[-1][2] == status and rows[-1][4] == 0:
        rows[-1] = (rows[-1][0], b, status, 0, 0)
    else:
        rows.append((a, b, status, 0, 0))
assert all(length < 256 for *_, length in rows)

# Bidi classes needed by RFC 5893; Bidi_Class=L is the default (not stored).
# Unlisted code points take the defaults of the @missing lines (later lines win).
BIDI = {'R': 1, 'AL': 2, 'AN': 3, 'EN': 4, 'ES': 5, 'CS': 6, 'ET': 7, 'ON': 8, 'BN': 9, 'NSM': 10}
LONG = {'Left_To_Right': 'L', 'Right_To_Left': 'R', 'Arabic_Letter': 'AL', 'European_Terminator': 'ET',
        'Boundary_Neutral': 'BN'}
bidi_of = bytearray(0x110000)
for line in inputs['DerivedBidiClass.txt'].splitlines():
    if line.startswith('# @missing:'):
        bounds, value = [s.strip() for s in line[len('# @missing:'):].split(';')]
        a, b = (int(v, 16) for v in bounds.split('..'))
        bidi_of[a:b + 1] = bytes([BIDI.get(LONG[value], 0 if LONG[value] == 'L' else 11)]) * (b - a + 1)
for a, b, f in records('DerivedBidiClass.txt'):
    bidi_of[a:b + 1] = bytes([0 if f[0] == 'L' else BIDI.get(f[0], 11)]) * (b - a + 1)
bidi = merge((cp, cp, v) for cp, v in enumerate(bidi_of) if v)

# Joining types used by the ContextJ rule for U+200C (RFC 5892 appendix A.1).
JOINING = {'D': 1, 'L': 2, 'R': 3, 'T': 4}
joining = merge((a, b, JOINING[f[0]]) for a, b, f in records('DerivedJoiningType.txt') if f[0] in JOINING)

# General_Category=Mark (Mn, Mc, Me).
marks = merge((a, b, 0) for a, b, f in records('DerivedGeneralCategory.txt') if f[0] in ('Mn', 'Mc', 'Me'))

print('//! Unicode 17.0.0 IDNA data; generated, do not edit.')
print('//! Regenerate with tools/unicode/gen_idna_tables.py.')
print('//! Sources: https://www.unicode.org/Public/17.0.0/idna/ and https://www.unicode.org/Public/17.0.0/ucd/')
print('//! Data license: https://www.unicode.org/license.txt')
print('//! See tools/unicode/LICENSE-UNICODE.txt for the required notice.')
for name, digest in EXPECTED.items():
    print(f'//! {name} SHA-256: {digest}')
print()
print('/// UTS #46 mapping rows: (first, last, status, offset into MAPPINGS, mapping')
print('/// length); statuses: 0 valid, 1 ignored, 2 mapped, 3 deviation, 4 disallowed.')
print('pub(crate) static ROWS: &[(u32, u32, u8, u32, u8)] = &[')
for a, b, status, offset, length in rows:
    print(f'    (0x{a:X}, 0x{b:X}, {status}, {offset}, {length}),')
print('];')
print()
print('/// Bidi_Class ranges other than L: 1 R, 2 AL, 3 AN, 4 EN, 5 ES, 6 CS, 7 ET,')
print('/// 8 ON, 9 BN, 10 NSM, 11 any other class.')
print('pub(crate) static BIDI: &[(u32, u32, u8)] = &[')
for a, b, v in bidi:
    print(f'    (0x{a:X}, 0x{b:X}, {v}),')
print('];')
print()
print('/// Joining_Type ranges: 1 D, 2 L, 3 R, 4 T (C and U are not stored).')
print('pub(crate) static JOINING: &[(u32, u32, u8)] = &[')
for a, b, v in joining:
    print(f'    (0x{a:X}, 0x{b:X}, {v}),')
print('];')
print()
print('/// General_Category=Mark ranges.')
print('pub(crate) static MARKS: &[(u32, u32)] = &[')
for a, b, _ in marks:
    print(f'    (0x{a:X}, 0x{b:X}),')
print('];')
print()
print('pub(crate) static MAPPINGS: &[u32] = &[')
for start in range(0, len(pool), 16):
    print('    ' + ', '.join(f'0x{cp:X}' for cp in pool[start:start + 16]) + ',')
print('];')
