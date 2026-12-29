//! Request modifiers belong to a single CSS URL (CSS Values 5). Parsing
//! and CSSOM serialization use the same grammar as resource selection.

use crate::function::{function_contents, trim};
use crate::Token;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct UrlModifiers {
    /// None means use the destination's default. Some(false) is anonymous.
    pub cross_origin: Option<bool>,
    pub integrity: Option<String>,
    pub referrer_policy: Option<&'static str>,
}

const POLICIES: [&str; 8] = [
    "no-referrer", "no-referrer-when-downgrade", "same-origin", "origin",
    "strict-origin", "origin-when-cross-origin", "strict-origin-when-cross-origin", "unsafe-url",
];

impl UrlModifiers {
    pub fn is_empty(&self) -> bool {
        self.cross_origin.is_none() && self.integrity.is_none() && self.referrer_policy.is_none()
    }

    /// The grammar permits any order. CSSOM emits the canonical one.
    pub fn serialize(&self, name: &str, url: &str, quote: impl Fn(&str) -> String) -> String {
        let mut out = format!("{}({}", name.to_ascii_lowercase(), quote(url));
        out.push_str(&self.suffix(quote));
        out.push(')');
        out
    }

    pub fn suffix(&self, quote: impl Fn(&str) -> String) -> String {
        let mut out = String::new();
        if let Some(credentials) = self.cross_origin {
            out.push_str(if credentials { " cross-origin(use-credentials)" } else { " cross-origin(anonymous)" });
        }
        if let Some(metadata) = &self.integrity {
            out.push_str(&format!(" integrity({})", quote(metadata)));
        }
        if let Some(policy) = self.referrer_policy {
            out.push_str(&format!(" referrer-policy({policy})"));
        }
        out
    }
}

/// One component value, including its closing parenthesis when present.
/// A bad or duplicate modifier invalidates the URL as a whole. Never
/// recover by fetching the string with weaker request options.
pub fn parse_url(block: &[Token]) -> Option<(&str, UrlModifiers)> {
    let mut modifiers = UrlModifiers::default();
    let rest = match block {
        [Token::Url(s)] => return Some((s, modifiers)),
        [Token::Function(f), rest @ ..] if f.eq_ignore_ascii_case("url") || f.eq_ignore_ascii_case("src") => trim(rest),
        _ => return None,
    };
    let [Token::String(url), rest @ ..] = rest else { return None };
    let mut rest = trim(rest);
    while !matches!(rest, [] | [Token::CloseParen]) {
        let [Token::Function(name), tail @ ..] = rest else { return None };
        let (args, after) = function_contents(tail)?;
        match trim(args) {
            [Token::Ident(mode)] if name.eq_ignore_ascii_case("cross-origin") && modifiers.cross_origin.is_none() => {
                modifiers.cross_origin = Some(match mode.to_ascii_lowercase().as_str() {
                    "anonymous" => false,
                    "use-credentials" => true,
                    _ => return None,
                });
            }
            [Token::String(metadata)] if name.eq_ignore_ascii_case("integrity") && modifiers.integrity.is_none() => {
                modifiers.integrity = Some(metadata.clone());
            }
            [Token::Ident(policy)] if name.eq_ignore_ascii_case("referrer-policy") && modifiers.referrer_policy.is_none() => {
                modifiers.referrer_policy = Some(POLICIES.iter().copied().find(|p| p.eq_ignore_ascii_case(policy))?);
            }
            _ => return None,
        }
        rest = trim(after);
    }
    Some((url, modifiers))
}

/// An external stylesheet supplies the referrer for its own URLs. For
/// inline style the source is the document, even with a different base URL.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UrlRequest {
    pub modifiers: UrlModifiers,
    pub source: Option<String>,
}

impl UrlRequest {
    pub fn new(modifiers: UrlModifiers, source: Option<&str>) -> Option<std::sync::Arc<Self>> {
        if modifiers.is_empty() { return None; }
        let source = source.filter(|_| modifiers.referrer_policy.is_some()).map(str::to_owned);
        Some(std::sync::Arc::new(Self { modifiers, source }))
    }

    /// Partition an in-memory resource key without altering the URL on the
    /// wire. Fields of arbitrary length (including empty integrity metadata)
    /// have their byte lengths so no delimiter in them aliases another key.
    pub fn key(&self, base: &str) -> String {
        self.key_with_document(base, None)
    }

    pub fn key_with_document(&self, base: &str, document: Option<&str>) -> String {
        let cors = match self.modifiers.cross_origin { None => '-', Some(false) => 'a', Some(true) => 'c' };
        let policy = self.modifiers.referrer_policy.unwrap_or("-");
        let meta = self.modifiers.integrity.as_deref();
        let source = self.source.as_deref().or(document).unwrap_or("");
        format!("\u{1}css {cors} {policy} {}:{}{}:{}{base}", meta.map_or(0, |v| v.len() + 1), meta.unwrap_or(""), source.len(), source)
    }
}

/// Parse the first component of an import prelude and return its conditions.
pub fn import_url(prelude: &[Token]) -> Option<(&str, UrlModifiers, &[Token])> {
    let prelude = trim(prelude);
    match prelude {
        [Token::String(s) | Token::Url(s), rest @ ..] => Some((s, UrlModifiers::default(), trim(rest))),
        [Token::Function(f), tail @ ..] if f.eq_ignore_ascii_case("url") => {
            let (_, rest) = function_contents(tail)?;
            let (href, modifiers) = parse_url(&prelude[..prelude.len() - rest.len()])?;
            Some((href, modifiers, trim(rest)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tokenizer;

    #[test]
    fn one_url_keeps_each_option_once_in_canonical_order() {
        let tokens = Tokenizer::tokenize(r#"URL("x)y" REFERRER-POLICY( Origin ) integrity( "a)b" ) Cross-Origin( Use-Credentials ))"#);
        let (href, m) = parse_url(&tokens).unwrap();
        assert_eq!(href, "x)y");
        assert_eq!(m.serialize("URL", href, |s| format!("\"{s}\"")),
            r#"url("x)y" cross-origin(use-credentials) integrity("a)b") referrer-policy(origin))"#);
        assert!(parse_url(&Tokenizer::tokenize("url(a.png)")).unwrap().1.is_empty());
        for policy in POLICIES {
            let tokens = Tokenizer::tokenize(&format!("url('i' referrer-policy({policy}))"));
            assert_eq!(parse_url(&tokens).unwrap().1.referrer_policy, Some(policy));
        }
    }

    #[test]
    fn invalid_options_do_not_leave_a_plain_url() {
        for tail in [
            "cross-origin(anonymous) integrity('') CROSS-ORIGIN(anonymous)", "cross-origin()",
            "cross-origin(anonymous,)", "cross-origin('anonymous')", "referrer-policy(no-referrer,origin)",
            "integrity(x)", "integrity('a' 'b')", "integrity('') integrity('x')",
            "referrer-policy(origin) referrer-policy(no-referrer)", "referrer-policy(other)", "foo(x)", "'extra'",
        ] {
            assert!(parse_url(&Tokenizer::tokenize(&format!("url('i' {tail})"))).is_none(), "{tail}");
        }
    }
}
