//! Line breaking opportunities (UAX #14) with the CSS Text 3 tailorings
//! of `line-break`, `word-break` and hyphens.
//!
//! Spaces are handled by white-space processing (they always separate
//! words); this module decides the opportunities between two characters
//! with no space between them ([`split_points`], [`direct_break`]) and
//! whether the spaces between two words are one ([`break_after_spaces`]).

mod hyphenate;
mod table;

pub(crate) use hyphenate::hyphenate_en;

/// Line_Break property values.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lb {
    BK,
    CR,
    LF,
    NL,
    SP,
    ZW,
    WJ,
    GL,
    CM,
    ZWJ,
    OP,
    CL,
    CP,
    QU,
    NS,
    EX,
    SY,
    IS,
    PR,
    PO,
    NU,
    AL,
    HL,
    ID,
    IN,
    HY,
    BA,
    BB,
    B2,
    CB,
    CJ,
    H2,
    H3,
    JL,
    JV,
    JT,
    RI,
    EB,
    EM,
    SA,
}

use Lb::*;

/// The Line_Break class of `c` (AI, SG and XX resolved to AL).
pub(crate) fn class(c: char) -> Lb {
    let u = c as u32;
    if u < 0x80 {
        return match c {
            'a'..='z' | 'A'..='Z' | '#' | '&' | '*' | '<' | '=' | '>' | '@' | '^' | '_' | '`' | '~' => AL,
            '0'..='9' => NU,
            ' ' => SP,
            '\t' => BA,
            '\n' => LF,
            '\r' => CR,
            '\x0b' | '\x0c' => BK,
            '!' | '?' => EX,
            '"' | '\'' => QU,
            '$' | '+' | '\\' => PR,
            '%' => PO,
            '(' | '[' | '{' => OP,
            ')' | ']' => CP,
            '}' => CL,
            ',' | '.' | ':' | ';' => IS,
            '-' => HY,
            '/' => SY,
            '|' => BA,
            _ => CM,
        };
    }
    let t = table::LB_RANGES;
    let (mut lo, mut hi) = (0usize, t.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (a, b, cls) = t[mid];
        if u < a {
            hi = mid;
        } else if u > b {
            lo = mid + 1;
        } else {
            return cls;
        }
    }
    AL
}

/// Combining marks of the South-East Asian scripts (their SA class
/// resolves to CM, LB1).
fn sa_mark(c: char) -> bool {
    matches!(c as u32, 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE | 0x102B..=0x103E | 0x1056..=0x1059 | 0x105E..=0x1060 | 0x1062..=0x1064 | 0x1067..=0x106D | 0x1071..=0x1074 | 0x1082..=0x108D | 0x108F | 0x109A..=0x109D | 0x17B4..=0x17D3 | 0x17DD | 0x1A55..=0x1A7F)
}

/// The scripts written without spaces that UAX #14 leaves to a dictionary.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Complex {
    Thai,
    Lao,
    Khmer,
    Myanmar,
    Javanese,
}

fn complex_script(c: char) -> Option<Complex> {
    Some(match c as u32 {
        0x0E01..=0x0E5B => Complex::Thai,
        0x0E81..=0x0EDF => Complex::Lao,
        0x1780..=0x17FF => Complex::Khmer,
        0x1000..=0x109F => Complex::Myanmar,
        0xA980..=0xA9DF => Complex::Javanese,
        _ => return None,
    })
}

/// Is `c` a combining mark of one of these scripts (never starts a unit)?
fn complex_mark(c: char) -> bool {
    sa_mark(c) || matches!(c as u32, 0xA980..=0xA983 | 0xA9B3..=0xA9C0 | 0x1039 | 0x103A | 0x17D2)
}

/// A syllable start inside a word of `script`: the fallback line breaking
/// for the scripts without spaces (no dictionary here). `p` is the
/// previous character, `c` the candidate, `next` the one after it.
/// `forced`: the run since the last opportunity is long, so any syllable
/// start will do.
fn complex_opportunity(script: Complex, p: char, c: char, next: Option<char>, forced: bool) -> bool {
    let (pu, cu) = (p as u32, c as u32);
    match script {
        Complex::Thai | Complex::Lao => {
            let (lead, cons) = if script == Complex::Thai { (0x0E40..=0x0E44u32, 0x0E01..=0x0E2Eu32) } else { (0x0EC0..=0x0EC4, 0x0E81..=0x0EAE) };
            let ends = if script == Complex::Thai {
                matches!(pu, 0x0E30 | 0x0E32 | 0x0E33 | 0x0E35 | 0x0E37 | 0x0E39 | 0x0E2F | 0x0E45 | 0x0E46 | 0x0E48..=0x0E4B)
            } else {
                matches!(pu, 0x0EB0 | 0x0EB2 | 0x0EB3 | 0x0EB5 | 0x0EB7 | 0x0EB9 | 0x0EC6 | 0x0EC8..=0x0ECB)
            };
            if lead.contains(&cu) {
                return !lead.contains(&pu);
            }
            cons.contains(&cu) && !lead.contains(&pu) && (forced || ends)
        }
        Complex::Khmer => (matches!(cu, 0x1780..=0x17B3)) && pu != 0x17D2 && (forced || !matches!(pu, 0x1780..=0x17B3)),
        Complex::Myanmar => {
            matches!(cu, 0x1000..=0x1021 | 0x1023..=0x102A | 0x103F)
                && pu != 0x1039
                && !matches!(next.map(|n| n as u32), Some(0x1039 | 0x103A))
                && (forced || !matches!(pu, 0x1000..=0x1021))
        }
        Complex::Javanese => {
            matches!(cu, 0xA984..=0xA9B2) && pu != 0xA9C0 && next.map(|n| n as u32) != Some(0xA9C0) && (forced || !matches!(pu, 0xA984..=0xA9B2))
        }
    }
}

/// Add the syllable-level opportunities of the scripts written without
/// spaces to `out` (byte offsets, kept sorted).
fn complex_breaks(word: &str, out: &mut Vec<usize>) {
    if word.is_ascii() || !word.chars().any(|c| complex_script(c).is_some()) {
        return;
    }
    let chars: Vec<(usize, char)> = word.char_indices().collect();
    let before = out.len();
    let mut since = 0usize;
    for (k, &(i, c)) in chars.iter().enumerate() {
        let Some(script) = complex_script(c) else {
            since = 0;
            continue;
        };
        if complex_mark(c) {
            continue;
        }
        let Some(&(_, p)) = k.checked_sub(1).and_then(|j| chars.get(j)) else {
            since = 1;
            continue;
        };
        if complex_script(p) != Some(script) {
            since = 1;
            continue;
        }
        let next = chars.get(k + 1).map(|n| n.1);
        let limit = if script == Complex::Thai || script == Complex::Lao { 4 } else { 3 };
        if complex_opportunity(script, p, c, next, since >= limit) {
            out.push(i);
            since = 1;
        } else {
            since += 1;
        }
    }
    if out.len() > before {
        out.sort_unstable();
        out.dedup();
    }
}

/// East Asian Width F, W or H (for LB30's exception on wide brackets).
fn wide(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

/// The CSS properties that tailor the breaking rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Rules {
    /// `line-break`: 0 auto / normal, 1 loose, 2 strict, 3 anywhere.
    pub line_break: u8,
    /// `word-break`: 0 normal, 1 keep-all, 2 auto-phrase, 3 break-all, 4 manual.
    pub word_break: u8,
    /// The content language is Chinese or Japanese (the `normal` and
    /// `loose` tailorings apply).
    pub cjk: bool,
    /// `white-space: break-spaces`.
    pub break_spaces: bool,
}

/// Initial quotation marks (Pi).
fn is_pi(c: char) -> bool {
    matches!(c, '\u{AB}' | '\u{2018}' | '\u{201B}' | '\u{201C}' | '\u{201F}' | '\u{2039}' | '\u{2E02}' | '\u{2E04}' | '\u{2E09}' | '\u{2E0C}' | '\u{2E1C}' | '\u{2E20}')
}

/// Final quotation marks (Pf).
fn is_pf(c: char) -> bool {
    matches!(c, '\u{BB}' | '\u{2019}' | '\u{201D}' | '\u{203A}' | '\u{2E03}' | '\u{2E05}' | '\u{2E0A}' | '\u{2E0D}' | '\u{2E1D}' | '\u{2E21}')
}

/// Space separators (Zs) other than U+0020 and the no-break ones.
pub(crate) fn is_space_separator(c: char) -> bool {
    matches!(c as u32, 0x1680 | 0x2000..=0x2006 | 0x2008..=0x200A | 0x205F | 0x3000)
}

/// A character with its resolved class.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Unit {
    pub c: char,
    pub cls: Lb,
}

impl Rules {
    /// The class of `c` under these rules (LB1 and the CSS tailorings).
    pub(crate) fn resolve(&self, c: char) -> Lb {
        match class(c) {
            CJ => {
                if self.line_break == 2 {
                    NS
                } else {
                    ID
                }
            }
            SA if sa_mark(c) => CM,
            SA | AL | HL | NU if self.word_break == 3 => ID,
            SA => AL,
            cls => cls,
        }
    }

    pub(crate) fn unit(&self, c: char) -> Unit {
        Unit { c, cls: self.resolve(c) }
    }
}

/// Is a letter unit of a word (keep-all suppresses breaks between them)?
fn letter(cls: Lb) -> bool {
    matches!(cls, NU | AL | HL | ID | H2 | H3 | JL | JV | JT | CJ | EB | EM)
}

/// May the line break between `a` and `b` with nothing between them?
/// `before_a`: the unit before `a` (for LB21a / hyphen rules), if any in
/// the same word; `after_b`: the character after `b`, if known.
pub(crate) fn direct_break(rules: &Rules, before_a: Option<Unit>, a: Unit, b: Unit, after_b: Option<char>) -> bool {
    let (ca, cb) = (a.cls, b.cls);
    // LB7-LB9: no break before spaces / combining marks.
    if matches!(cb, CM | ZWJ | SP) {
        return false;
    }
    if ca == ZW {
        return true;
    }
    if matches!(ca, WJ | GL) || cb == WJ {
        return false;
    }
    if rules.word_break == 2 {
        // auto-phrase: keep-all plus a break where a phrase starts (here:
        // kanji or katakana after hiragana).
        let hira = |c: char| matches!(c as u32, 0x3041..=0x309F);
        let starts_phrase = |c: char| matches!(c as u32, 0x30A1..=0x30FA | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF);
        if hira(a.c) && starts_phrase(b.c) {
            return true;
        }
    }
    // LB8a.
    if ca == ZWJ {
        return false;
    }
    // `white-space: break-spaces`: a break after every space separator.
    if rules.break_spaces && is_space_separator(a.c) {
        return true;
    }
    let loose = rules.line_break == 1 && rules.cjk;
    let normal_or_loose = rules.line_break != 2;
    // CSS Text 3 §5.3: tailorings after ideographs.
    if ca == ID {
        // Hyphens, and wave dashes in Chinese or Japanese (normal, loose).
        if normal_or_loose && (matches!(b.c, '\u{2010}' | '\u{2013}') || (rules.cjk && matches!(b.c, '\u{301C}' | '\u{30A0}'))) {
            return true;
        }
        if loose
            && (matches!(b.c, '\u{30FB}' | '\u{FF1A}' | '\u{FF1B}' | '\u{FF65}' | '\u{203C}' | '\u{2047}'..='\u{2049}' | '\u{FF01}' | '\u{FF1F}')
                || cb == PO)
        {
            return true;
        }
        // CSS Text 3 §5.3 (line-break: loose): iteration marks and
        // inseparable characters may start a line whatever the language.
        if rules.line_break == 1 && (cb == IN || matches!(b.c, '\u{3005}' | '\u{303B}' | '\u{309D}' | '\u{309E}' | '\u{30FD}' | '\u{30FE}')) {
            return true;
        }
        // CSS Text 3 §5.3 (line-break: normal, strict; Chinese or Japanese):
        // no break before a prefix character of East Asian Width A, F or W.
        if rules.cjk && rules.line_break != 1 && cb == PR && matches!(b.c, '\u{A4}' | '\u{B1}' | '\u{20AC}' | '\u{2116}' | '\u{FE69}' | '\u{FF04}' | '\u{FFE1}' | '\u{FFE5}' | '\u{FFE6}') {
            return false;
        }
    }
    if loose && ((ca == IN && cb == IN) || (ca == PR && cb == ID)) {
        return true;
    }
    if cb == GL && !matches!(ca, BA | HY) {
        return false;
    }
    // LB13-LB17.
    if matches!(cb, CL | CP | EX | IS | SY) || ca == OP {
        return false;
    }
    if (ca == QU && cb == OP) || (matches!(ca, CL | CP) && cb == NS) || (ca == B2 && cb == B2) {
        return false;
    }
    // LB19-LB21 (LB19a: quotation marks between East Asian characters
    // allow breaks).
    if cb == QU {
        return is_pi(b.c) && wide(a.c) && after_b.is_some_and(wide);
    }
    if ca == QU {
        return is_pf(a.c) && before_a.is_some_and(|u| wide(u.c)) && wide(b.c);
    }
    if ca == CB || cb == CB {
        return true;
    }
    if matches!(cb, BA | HY | NS) || ca == BB {
        return false;
    }
    if matches!(ca, HY | BA) && before_a.is_some_and(|u| u.cls == HL) {
        return false;
    }
    // A hyphen starting a word does not end a line on its own.
    if ca == HY && before_a.is_none() {
        return false;
    }
    if (ca == SY && cb == HL) || cb == IN {
        return false;
    }
    // LB23-LB25: letters with numbers, numbers with affixes.
    match (ca, cb) {
        (AL | HL, NU) | (NU, AL | HL) => return false,
        (PR, ID | EB | EM) | (ID | EB | EM, PO) => return false,
        (PR | PO, AL | HL) | (AL | HL, PR | PO) => return false,
        (CL | CP | NU, PO | PR) | (PO | PR, OP) | (PO | PR | HY | IS | NU | SY, NU) => return false,
        // LB26-LB27: Korean syllables.
        (JL, JL | JV | H2 | H3) | (JV | H2, JV | JT) | (JT | H3, JT) => return false,
        (JL | JV | JT | H2 | H3, PO) | (PR, JL | JV | JT | H2 | H3) => return false,
        // LB28-LB30.
        (AL | HL, AL | HL) | (IS, AL | HL) => return false,
        (AL | HL | NU, OP) if !wide(b.c) => return false,
        (CP, AL | HL | NU) if !wide(a.c) => return false,
        (RI, RI) | (EB, EM) => return false,
        // Browsers keep runs of ASCII prefix and postfix signs together
        // (`\\\`, `$$`), which UAX #14 alone would let break.
        (PR | PO, PR | PO) if a.c.is_ascii() && b.c.is_ascii() => return false,
        _ => {}
    }
    // keep-all: no break between letters.
    if rules.word_break != 0 && rules.word_break != 3 && letter(ca) && letter(cb) {
        return false;
    }
    true
}

/// May the line break at the spaces between a word ending with `a` (the
/// last character before the spaces, if any) and one starting with `b`?
pub(crate) fn break_after_spaces(rules: &Rules, a: Option<char>, b: char) -> bool {
    let cb = rules.resolve(b);
    if matches!(cb, CL | CP | EX | IS | SY | WJ) {
        return false;
    }
    let Some(a) = a else { return true };
    let ca = rules.resolve(a);
    !(ca == OP || (ca == QU && cb == OP) || (matches!(ca, CL | CP) && cb == NS) || (ca == B2 && cb == B2))
}

/// Split `word` (no spaces) at its line break opportunities; `prev`: the
/// character before the word when no space separates them. Returns the
/// byte offsets where a new part starts (empty when there is none).
pub(crate) fn split_points(rules: &Rules, word: &str, out: &mut Vec<usize>) {
    out.clear();
    // ASCII letters, digits and the punctuation that never allows a break
    // inside a word (IS, QU and the AL symbols) have no opportunity.
    if rules.word_break != 3
        && rules.line_break != 3
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b',' | b'.' | b':' | b';' | b'\'' | b'"' | b'#' | b'&' | b'*' | b'<' | b'=' | b'>' | b'@' | b'^' | b'_' | b'`' | b'~'))
    {
        return;
    }
    let anywhere = rules.line_break == 3;
    let mut before: Option<Unit> = None;
    let mut prev: Option<Unit> = None;
    let mut after_zwj = false;
    let mut it = word.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let mut u = rules.unit(c);
        // NBSP inside a word (white-space processing keeps it as a space).
        if c == ' ' {
            u.cls = GL;
        }
        if let Some(p) = prev {
            let brk = if anywhere {
                u.cls != CM
            } else {
                !after_zwj && direct_break(rules, before, p, u, it.peek().map(|n| n.1))
            };
            if brk {
                out.push(i);
            }
            after_zwj = u.cls == ZWJ;
            // LB9: combining marks take the class of their base.
            if matches!(u.cls, CM | ZWJ) {
                continue;
            }
            // LB30a: regional indicators pair up.
            if p.cls == RI && u.cls == RI {
                before = Some(p);
                prev = Some(Unit { c, cls: AL });
                continue;
            }
        } else if matches!(u.cls, CM | ZWJ) {
            // LB10: a mark starting the word is a letter.
            after_zwj = u.cls == ZWJ;
            u.cls = AL;
        }
        before = prev;
        prev = Some(u);
    }
    if rules.word_break != 4 {
        complex_breaks(word, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(rules: Rules, w: &str) -> Vec<String> {
        let mut pts = Vec::new();
        split_points(&rules, w, &mut pts);
        let mut out = Vec::new();
        let mut start = 0;
        for p in pts {
            out.push(w[start..p].to_string());
            start = p;
        }
        out.push(w[start..].to_string());
        out
    }

    #[test]
    fn ascii_signs_stay_together_under_break_all() {
        let rules = Rules { line_break: 0, word_break: 3, cjk: false, break_spaces: false };
        assert_eq!(split(rules, r"XX\\\"), ["X", "X", r"\\\"]);
    }

    #[test]
    fn classes() {
        assert_eq!(class('a'), AL);
        assert_eq!(class('日'), ID);
        assert_eq!(class('。'), CL);
        assert_eq!(class('「'), OP);
        assert_eq!(class('ゃ'), CJ);
        assert_eq!(class('\u{0F3A}'), OP);
        assert_eq!(class('\u{2014}'), B2);
    }

    #[test]
    fn ideographic_breaks() {
        let r = Rules::default();
        assert_eq!(split(r, "日本語"), vec!["日", "本", "語"]);
        assert_eq!(split(r, "中\u{201D}中"), vec!["中\u{201D}", "中"]);
        assert_eq!(split(r, "a\u{200D}日"), vec!["a\u{200D}日"]);
        assert_eq!(split(r, "本。「語」"), vec!["本。", "「語」"]);
        let strict = Rules { line_break: 2, ..r };
        assert_eq!(split(strict, "きゃ"), vec!["きゃ"]);
        assert_eq!(split(r, "きゃ"), vec!["き", "ゃ"]);
        let keep = Rules { word_break: 1, ..r };
        assert_eq!(split(keep, "日本語"), vec!["日本語"]);
        assert_eq!(split(r, "word"), vec!["word"]);
        let anywhere = Rules { line_break: 3, ..r };
        assert_eq!(split(anywhere, "ab"), vec!["a", "b"]);
    }

    #[test]
    fn loose_and_cjk_prefix_tailorings() {
        let loose = Rules { line_break: 1, ..Rules::default() };
        // Inseparable characters and iteration marks start a line in loose
        // mode whatever the language, but not in normal mode.
        assert_eq!(split(loose, "文\u{2024}字"), vec!["文", "\u{2024}", "字"]);
        assert_eq!(split(loose, "文\u{3005}"), vec!["文", "\u{3005}"]);
        assert_eq!(split(Rules::default(), "文\u{2024}字"), vec!["文\u{2024}", "字"]);
        // No break before a wide prefix character in Chinese or Japanese.
        let ja = Rules { cjk: true, ..Rules::default() };
        assert_eq!(split(ja, "文\u{20AC}字"), vec!["文\u{20AC}字"]);
        assert_eq!(split(Rules::default(), "文\u{20AC}字"), vec!["文", "\u{20AC}字"]);
        assert_eq!(split(Rules { line_break: 1, ..ja }, "文\u{20AC}字"), vec!["文", "\u{20AC}", "字"]);
    }

    #[test]
    fn hyphens_and_punctuation() {
        let r = Rules::default();
        assert_eq!(split(r, "foo-bar"), vec!["foo-", "bar"]);
        assert_eq!(split(r, "-foo"), vec!["-foo"]);
        assert_eq!(split(r, "a-1"), vec!["a-1"]);
        assert_eq!(split(r, "(foo)"), vec!["(foo)"]);
        assert_eq!(split(r, "and/or"), vec!["and/", "or"]);
        assert_eq!(split(r, "$100.00"), vec!["$100.00"]);
        let all = Rules { word_break: 3, ..r };
        assert_eq!(split(all, "ab,c"), vec!["a", "b,", "c"]);
    }

    #[test]
    fn thai_breaks_at_syllables() {
        let r = Rules::default();
        assert_eq!(split(r, "ประเทศไทย"), vec!["ประ", "เทศ", "ไทย"]);
        let long = split(r, "ทรัพยากรธรรมชาติ");
        assert!(long.len() > 1, "{long:?}");
        assert_eq!(long.concat(), "ทรัพยากรธรรมชาติ");
    }

    #[test]
    fn manual_word_break_keeps_thai_whole() {
        let r = Rules { word_break: 4, ..Rules::default() };
        assert_eq!(split(r, "ประเทศไทย").len(), 1);
    }

    #[test]
    fn other_complex_scripts_wrap() {
        let r = Rules::default();
        for w in ["ភាសាខ្មែរភាសាខ្មែរ", "မြန်မာဘာသာစကား", "ພາສາລາວພາສາລາວພາສາລາວ", "ꦱꦧꦼꦤ꧀ꦲꦸꦩꦠ꧀ꦩꦤꦸꦁ"] {
            let parts = split(r, w);
            assert!(parts.len() > 1, "{w}: {parts:?}");
            assert_eq!(parts.concat(), w);
        }
    }

    #[test]
    fn spaces() {
        let r = Rules::default();
        assert!(break_after_spaces(&r, Some('a'), 'b'));
        assert!(!break_after_spaces(&r, Some('a'), '!'));
        assert!(!break_after_spaces(&r, Some('('), 'b'));
        assert!(break_after_spaces(&r, None, 'b'));
    }
}
