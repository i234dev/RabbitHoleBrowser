//! GLSL ES 1.00 / 3.00 tokens (ESSL 1.00 §3.6-3.9, ESSL 3.00 §3.6-3.9).
//! Input is the preprocessor's output, so directives and comments are gone.

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    /// Integer literal; `unsigned` for the ESSL 3.00 `u` suffix.
    Int { value: u32, unsigned: bool, overflow: bool },
    Float(f32),
    Punct(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub tok: Tok,
    pub line: u32,
}

const PUNCT: &[&str] = &[
    "<<=", ">>=", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "^^", "+=", "-=", "*=", "/=", "%=", "&=", "|=",
    "^=", "(", ")", "[", "]", "{", "}", ".", ",", ":", "=", ";", "!", "-", "~", "+", "*", "/", "%", "<", ">", "|", "^", "&",
    "?",
];

/// Splits preprocessed source into tokens. `version` selects the literal rules.
pub(crate) fn lex(src: &str, version: u32) -> Result<Vec<Token>, String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1u32);
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' {
            // `#version`, `#extension` and `#pragma` lines survive preprocessing.
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Token { tok: Tok::Ident(src[s..i].to_string()), line });
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let (tok, len) = number(&b[i..], version).map_err(|e| format!("line {line}: {e}"))?;
            out.push(Token { tok, line });
            i += len;
            continue;
        }
        let rest = &src[i..];
        match PUNCT.iter().find(|p| rest.starts_with(**p)) {
            Some(p) => {
                out.push(Token { tok: Tok::Punct(p), line });
                i += p.len();
            }
            None => return Err(format!("line {line}: unexpected character '{}'", rest.chars().next().unwrap_or('?'))),
        }
    }
    out.push(Token { tok: Tok::End, line });
    Ok(out)
}

fn number(b: &[u8], version: u32) -> Result<(Tok, usize), String> {
    // Hexadecimal and octal integers.
    if b[0] == b'0' && b.get(1).is_some_and(|c| *c == b'x' || *c == b'X') {
        let mut i = 2;
        while i < b.len() && b[i].is_ascii_hexdigit() {
            i += 1;
        }
        if i == 2 {
            return Err("hexadecimal literal has no digits".into());
        }
        let text = std::str::from_utf8(&b[2..i]).unwrap_or("");
        let wide = u64::from_str_radix(text, 16).unwrap_or(u64::MAX);
        return int_suffix(b, i, wide, version);
    }
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut float = false;
    if i < b.len() && b[i] == b'.' {
        float = true;
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            float = true;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        } else {
            return Err("exponent has no digits".into());
        }
    }
    let text = std::str::from_utf8(&b[..i]).unwrap_or("0");
    if float {
        let mut len = i;
        if version >= 300 && b.get(i).is_some_and(|c| *c == b'f' || *c == b'F') {
            len += 1;
        }
        let v: f64 = text.parse().map_err(|_| format!("invalid floating-point literal {text}"))?;
        return Ok((Tok::Float(v as f32), len));
    }
    let wide = if text.len() > 1 && text.starts_with('0') {
        if text.bytes().any(|c| c > b'7') {
            return Err(format!("invalid octal literal {text}"));
        }
        u64::from_str_radix(text, 8).unwrap_or(u64::MAX)
    } else {
        text.parse::<u64>().unwrap_or(u64::MAX)
    };
    int_suffix(b, i, wide, version)
}

fn int_suffix(b: &[u8], mut i: usize, wide: u64, version: u32) -> Result<(Tok, usize), String> {
    let mut unsigned = false;
    if version >= 300 && b.get(i).is_some_and(|c| *c == b'u' || *c == b'U') {
        unsigned = true;
        i += 1;
    }
    if b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
        return Err("invalid suffix on integer literal".into());
    }
    let overflow = wide > u32::MAX as u64;
    Ok((Tok::Int { value: wide as u32, unsigned, overflow }, i))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn toks(s: &str) -> Vec<Tok> {
        lex(s, 300).unwrap().into_iter().map(|t| t.tok).collect()
    }
    #[test]
    fn literals_and_operators() {
        assert_eq!(
            toks("x <<= 0x1Fu + 017 - 1.5e1f;"),
            vec![
                Tok::Ident("x".into()),
                Tok::Punct("<<="),
                Tok::Int { value: 31, unsigned: true, overflow: false },
                Tok::Punct("+"),
                Tok::Int { value: 15, unsigned: false, overflow: false },
                Tok::Punct("-"),
                Tok::Float(15.0),
                Tok::Punct(";"),
                Tok::End
            ]
        );
        assert!(lex("09", 300).is_err());
        assert!(lex("1u", 100).is_err());
        assert_eq!(toks("4294967296")[0], Tok::Int { value: 0, unsigned: false, overflow: true });
    }
}
