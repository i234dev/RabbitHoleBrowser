//! CSS Syntax Level 3 tokenizer.

/// CSS Syntax §4.3.12. A decimal point or exponent gives a token the
/// number type even if its value is integral, as in 1.0 or 1e1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberType {
    Integer,
    Number,
}

/// Has any style used `cap` or `lh`? They need font metrics that are not
/// asked for otherwise.
static FONT_HEIGHT_UNITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Did [`note_unit`] get `cap` or `lh`? (Every one read from text did.)
pub fn font_height_units_seen() -> bool {
    FONT_HEIGHT_UNITS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A dimension token gets the unit `unit`, in lower case.
pub fn note_unit(unit: &str) {
    if matches!(unit, "cap" | "lh") {
        FONT_HEIGHT_UNITS.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    Function(String),
    AtKeyword(String),
    Hash(String),
    /// A `#name` whose name would not start an identifier (`#1a2b3c`): a
    /// valid color but not an ID selector.
    HashUnrestricted(String),
    String(String),
    Url(String),
    /// Unitless numbers include integers. Keep adjacent stacking levels
    /// distinct across the entire signed 32-bit range, also inside calc().
    Number(f64, NumberType),
    Percentage(f32),
    Dimension(f32, String),
    Whitespace,
    Colon,
    Semicolon,
    Comma,
    OpenBracket,
    CloseBracket,
    OpenParen,
    CloseParen,
    OpenBrace,
    CloseBrace,
    Delim(char),
    BadString,
    BadUrl,
    Cdo,
    Cdc,
}

impl Token {
    /// Computed numeric values are represented by their canonical tokens.
    pub fn computed_number(n: f64) -> Self {
        Self::Number(n, if n.fract() == 0.0 { NumberType::Integer } else { NumberType::Number })
    }
}

pub struct Tokenizer<'a> {
    input: &'a [u8],
    src: &'a str,
    pos: usize,
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}
fn is_name(c: u8) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == b'-'
}

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        Tokenizer {
            input: src.as_bytes(),
            src,
            pos: 0,
        }
    }

    /// Unconsumed byte position in the original CSS source.
    pub fn position(&self) -> usize { self.pos }

    pub fn tokenize(src: &'a str) -> Vec<Token> {
        let mut t = Tokenizer::new(src);
        let mut out = Vec::new();
        while let Some(tok) = t.next_token() {
            out.push(tok);
        }
        out
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.input.get(self.pos + off).copied()
    }

    fn skip_ws_only(&mut self) {
        while self.peek(0).is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn skip_comments_and_ws(&mut self) -> bool {
        let mut saw_ws = false;
        loop {
            match self.peek(0) {
                Some(c) if c.is_ascii_whitespace() => {
                    saw_ws = true;
                    self.pos += 1;
                }
                Some(b'/') if self.peek(1) == Some(b'*') => {
                    self.pos += 2;
                    match self.src[self.pos..].find("*/") {
                        Some(e) => self.pos += e + 2,
                        None => self.pos = self.input.len(),
                    }
                }
                _ => return saw_ws,
            }
        }
    }

    fn would_start_number(&self, off: usize) -> bool {
        match self.peek(off) {
            Some(c) if c.is_ascii_digit() => true,
            Some(b'.') => matches!(self.peek(off + 1), Some(c) if c.is_ascii_digit()),
            Some(b'+') | Some(b'-') => match self.peek(off + 1) {
                Some(c) if c.is_ascii_digit() => true,
                Some(b'.') => matches!(self.peek(off + 2), Some(c) if c.is_ascii_digit()),
                _ => false,
            },
            _ => false,
        }
    }

    fn would_start_ident(&self, off: usize) -> bool {
        match self.peek(off) {
            Some(b'-') => match self.peek(off + 1) {
                Some(b'-') => true,
                Some(c) if is_name_start(c) => true,
                Some(b'\\') => true,
                _ => false,
            },
            Some(c) if is_name_start(c) => true,
            Some(b'\\') => !matches!(self.peek(off + 1), Some(b'\n') | None),
            _ => false,
        }
    }

    fn consume_escape(&mut self) -> char {
        // Assumes the backslash has been consumed.
        match self.peek(0) {
            Some(c) if c.is_ascii_hexdigit() => {
                let start = self.pos;
                while self.pos - start < 6 && matches!(self.peek(0), Some(c) if c.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                let cp = u32::from_str_radix(&self.src[start..self.pos], 16).unwrap_or(0xfffd);
                if matches!(self.peek(0), Some(c) if c.is_ascii_whitespace()) {
                    self.pos += 1;
                }
                if cp == 0 || cp > 0x10ffff || (0xd800..=0xdfff).contains(&cp) {
                    '\u{fffd}'
                } else {
                    char::from_u32(cp).unwrap_or('\u{fffd}')
                }
            }
            Some(_) => {
                let ch = self.src[self.pos..].chars().next().unwrap();
                self.pos += ch.len_utf8();
                ch
            }
            None => '\u{fffd}',
        }
    }

    fn consume_name(&mut self) -> String {
        let mut out = String::new();
        loop {
            match self.peek(0) {
                Some(c) if is_name(c) => {
                    if c < 0x80 {
                        out.push(c as char);
                        self.pos += 1;
                    } else {
                        let ch = self.src[self.pos..].chars().next().unwrap();
                        out.push(ch);
                        self.pos += ch.len_utf8();
                    }
                }
                Some(b'\\') if !matches!(self.peek(1), Some(b'\n') | None) => {
                    self.pos += 1;
                    out.push(self.consume_escape());
                }
                _ => return out,
            }
        }
    }

    fn consume_number(&mut self) -> (&'a str, NumberType) {
        let start = self.pos;
        let mut kind = NumberType::Integer;
        if matches!(self.peek(0), Some(b'+') | Some(b'-')) {
            self.pos += 1;
        }
        while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek(0) == Some(b'.') && matches!(self.peek(1), Some(c) if c.is_ascii_digit()) {
            kind = NumberType::Number;
            self.pos += 1;
            while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(0), Some(b'e') | Some(b'E')) {
            let save = self.pos;
            self.pos += 1;
            if matches!(self.peek(0), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            if matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
                kind = NumberType::Number;
                while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
                    self.pos += 1;
                }
            } else {
                self.pos = save;
            }
        }
        (&self.src[start..self.pos], kind)
    }

    fn consume_string(&mut self, quote: u8) -> Token {
        let mut out = String::new();
        loop {
            match self.peek(0) {
                None => return Token::String(out),
                Some(c) if c == quote => {
                    self.pos += 1;
                    return Token::String(out);
                }
                Some(b'\n') => return Token::BadString,
                Some(b'\\') => {
                    self.pos += 1;
                    match self.peek(0) {
                        None => {}
                        Some(b'\n') => self.pos += 1,
                        Some(_) => out.push(self.consume_escape()),
                    }
                }
                Some(_) => {
                    let ch = self.src[self.pos..].chars().next().unwrap();
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn consume_url(&mut self) -> Token {
        // After "url(" ; whitespace skipped by caller
        let mut out = String::new();
        loop {
            match self.peek(0) {
                None => return Token::Url(out),
                Some(b')') => {
                    self.pos += 1;
                    return Token::Url(out);
                }
                Some(c) if c.is_ascii_whitespace() => {
                    // (No comments inside url(): only whitespace may follow
                    // the URL; anything else makes it a bad URL.)
                    self.skip_ws_only();
                    match self.peek(0) {
                        None => return Token::Url(out),
                        Some(b')') => {
                            self.pos += 1;
                            return Token::Url(out);
                        }
                        Some(_) => {
                            while let Some(c) = self.peek(0) {
                                self.pos += 1;
                                match c {
                                    b')' => break,
                                    b'\\' if self.peek(0).is_some() => self.pos += 1,
                                    _ => {}
                                }
                            }
                            return Token::BadUrl;
                        }
                    }
                }
                Some(b'"') | Some(b'\'') | Some(b'(') => {
                    // bad url: consume to ')'
                    while let Some(c) = self.peek(0) {
                        self.pos += 1;
                        if c == b')' {
                            break;
                        }
                    }
                    return Token::BadUrl;
                }
                Some(b'\\') => {
                    self.pos += 1;
                    out.push(self.consume_escape());
                }
                Some(_) => {
                    let ch = self.src[self.pos..].chars().next().unwrap();
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    pub fn next_token(&mut self) -> Option<Token> {
        if self.skip_comments_and_ws() {
            return Some(Token::Whitespace);
        }
        let c = self.peek(0)?;
        let tok = match c {
            b'"' | b'\'' => {
                self.pos += 1;
                self.consume_string(c)
            }
            b'#' => {
                if matches!(self.peek(1), Some(n) if is_name(n)) || self.peek(1) == Some(b'\\') {
                    let id = self.would_start_ident(1);
                    self.pos += 1;
                    let name = self.consume_name();
                    if id { Token::Hash(name) } else { Token::HashUnrestricted(name) }
                } else {
                    self.pos += 1;
                    Token::Delim('#')
                }
            }
            b'(' => {
                self.pos += 1;
                Token::OpenParen
            }
            b')' => {
                self.pos += 1;
                Token::CloseParen
            }
            b'[' => {
                self.pos += 1;
                Token::OpenBracket
            }
            b']' => {
                self.pos += 1;
                Token::CloseBracket
            }
            b'{' => {
                self.pos += 1;
                Token::OpenBrace
            }
            b'}' => {
                self.pos += 1;
                Token::CloseBrace
            }
            b',' => {
                self.pos += 1;
                Token::Comma
            }
            b':' => {
                self.pos += 1;
                Token::Colon
            }
            b';' => {
                self.pos += 1;
                Token::Semicolon
            }
            b'<' if self.src[self.pos..].starts_with("<!--") => {
                self.pos += 4;
                Token::Cdo
            }
            b'-' if self.src[self.pos..].starts_with("-->") => {
                self.pos += 3;
                Token::Cdc
            }
            b'@' => {
                if self.would_start_ident(1) {
                    self.pos += 1;
                    Token::AtKeyword(self.consume_name())
                } else {
                    self.pos += 1;
                    Token::Delim('@')
                }
            }
            _ if self.would_start_number(0) => {
                let (n, kind) = self.consume_number();
                if self.peek(0) == Some(b'%') {
                    self.pos += 1;
                    Token::Percentage(n.parse().unwrap_or(0.0))
                } else if self.would_start_ident(0) {
                    let unit = self.consume_name().to_ascii_lowercase();
                    note_unit(&unit);
                    Token::Dimension(n.parse().unwrap_or(0.0), unit)
                } else {
                    Token::Number(n.parse().unwrap_or(0.0), kind)
                }
            }
            _ if self.would_start_ident(0) => {
                let name = self.consume_name();
                if self.peek(0) == Some(b'(') {
                    self.pos += 1;
                    if name.eq_ignore_ascii_case("url") {
                        self.skip_ws_only();
                        if matches!(self.peek(0), Some(b'"') | Some(b'\'')) {
                            Token::Function(name)
                        } else {
                            self.consume_url()
                        }
                    } else {
                        Token::Function(name)
                    }
                } else {
                    Token::Ident(name)
                }
            }
            _ => {
                let ch = self.src[self.pos..].chars().next().unwrap();
                self.pos += ch.len_utf8();
                Token::Delim(ch)
            }
        };
        Some(tok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unitless_numbers_preserve_adjacent_large_integers() {
        let tokens = Tokenizer::tokenize("2147483644 -2147483645 2147483648");
        assert_eq!(tokens, [
            Token::Number(2147483644.0, NumberType::Integer), Token::Whitespace,
            Token::Number(-2147483645.0, NumberType::Integer), Token::Whitespace,
            Token::Number(2147483648.0, NumberType::Integer),
        ]);
    }


    #[test]
    fn integer_tokens_require_integer_syntax() {
        for text in ["10", "-10", "+10", "0010"] {
            assert!(matches!(Tokenizer::tokenize(text).as_slice(), [Token::Number(_, NumberType::Integer)]), "{text}");
        }
        for text in ["10.0", "1e1", "1.1E+1", "100e-1", ".0", "-0.0"] {
            assert!(matches!(Tokenizer::tokenize(text).as_slice(), [Token::Number(_, NumberType::Number)]), "{text}");
        }
        assert_eq!(Tokenizer::tokenize("10em"), [Token::Dimension(10.0, "em".into())]);
    }

    #[test]
    fn hash_tokens_distinguish_identifier_starts() {
        let toks = Tokenizer::tokenize("#a #1a #-1a #-\\31 a #-a");
        let hashes: Vec<&Token> = toks.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
        assert_eq!(hashes[0], &Token::Hash("a".into()));
        assert_eq!(hashes[1], &Token::HashUnrestricted("1a".into()));
        assert_eq!(hashes[2], &Token::HashUnrestricted("-1a".into()));
        assert_eq!(hashes[3], &Token::Hash("-1a".into()));
        assert_eq!(hashes[4], &Token::Hash("-a".into()));
    }

    #[test]
    fn basics() {
        let toks = Tokenizer::tokenize("a.b#c > d { color: #fff; width: 10px; x: url(foo.png) 1.5em -2% }");
        assert!(toks.contains(&Token::Hash("c".into())));
        assert!(toks.contains(&Token::Dimension(10.0, "px".into())));
        assert!(toks.contains(&Token::Url("foo.png".into())));
        assert!(toks.contains(&Token::Dimension(1.5, "em".into())));
        assert!(toks.contains(&Token::Percentage(-2.0)));
        assert!(toks.contains(&Token::Delim('>')));
    }

    #[test]
    fn url_tokens_have_no_comments_and_end_at_whitespace() {
        assert_eq!(Tokenizer::tokenize("url( a/*b )"), vec![Token::Url("a/*b".into())]);
        assert_eq!(Tokenizer::tokenize("url(/* x); y"), vec![Token::BadUrl, Token::Semicolon, Token::Whitespace, Token::Ident("y".into())]);
        assert_eq!(Tokenizer::tokenize("url(a b) c"), vec![Token::BadUrl, Token::Whitespace, Token::Ident("c".into())]);
    }
}
