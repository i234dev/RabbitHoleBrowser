//! The user's own rules against what lies over the pages of a site: which
//! elements are hidden there, and whether the page may keep itself from
//! scrolling. The syntax is the one of cosmetic filters, always with a
//! domain, and two actions:
//!
//! ```text
//! ! comment
//! example.org##.sheet
//! example.org,~shop.example.org###app-wall
//! example.org#@#.sheet
//! example.org##+js(rh-unlock-scroll)
//! example.org##+js(rh-ignore-touch)
//! ```
//!
//! They are few and belong to sites the user chose, so they are kept as they
//! are and not in the tables of the blocker, which they do not need.

use crate::cosmetic::{parse_line, CosmeticParse};
use crate::network::domain_matches;
use std::fmt;

/// Longest rule, in bytes.
pub const MAX_RULE: usize = 512;
/// Rules sent for one site at most.
pub const MAX_PER_SITE: usize = 200;
/// Rules kept in all, and the longest text they are read from.
pub const MAX_RULES: usize = 5000;
pub const MAX_TEXT: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Hide what this selector matches.
    Hide(String),
    /// The page scrolls whatever its styles say.
    UnlockScroll,
    /// The listeners of the document cannot stop the finger or the wheel.
    IgnoreTouch,
}

impl fmt::Display for Act {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Act::Hide(selector) => selector,
            Act::UnlockScroll => "+js(rh-unlock-scroll)",
            Act::IgnoreTouch => "+js(rh-ignore-touch)",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    exception: bool,
    /// Where it holds (never empty), and where in those it does not.
    domains: Vec<String>,
    but: Vec<String>,
    act: Act,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let list: Vec<String> = self.domains.iter().cloned().chain(self.but.iter().map(|d| format!("~{d}"))).collect();
        write!(f, "{}{}{}", list.join(","), if self.exception { "#@#" } else { "##" }, self.act)
    }
}

impl Rule {
    /// Read one line. `valid` says whether a selector is one that may be used.
    pub fn parse(line: &str, valid: &dyn Fn(&str) -> bool) -> Option<Rule> {
        if line.chars().any(char::is_control) { return None; }
        let line = line.trim();
        if line.len() > MAX_RULE { return None; }
        let own = |action: &str| match action {
            "+js(rh-unlock-scroll)" => Some(Act::UnlockScroll),
            "+js(rh-ignore-touch)" => Some(Act::IgnoreTouch),
            _ => None,
        };
        let (exception, list, act) = if let Some((list, act)) = line.split_once("#@#").and_then(|(d, a)| Some((d, own(a)?))) {
            (true, list, act)
        } else if let Some((list, act)) = line.split_once("##").and_then(|(d, a)| Some((d, own(a)?))) {
            (false, list, act)
        } else {
            let CosmeticParse::Line(l) = parse_line(line) else { return None };
            let selector = l.selector.trim();
            if !valid(selector) { return None; }
            (l.exception, l.domains, Act::Hide(selector.to_string()))
        };
        let (mut domains, mut but) = (Vec::new(), Vec::new());
        for d in list.split(',') {
            let (to, d) = match d.strip_prefix('~') { Some(d) => (&mut but, d), None => (&mut domains, d) };
            let whole = !d.is_empty() && d.split('.').all(|label| !label.is_empty() && label.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')));
            if !whole { return None; }
            to.push(d.to_ascii_lowercase());
        }
        (!domains.is_empty()).then_some(Rule { exception, domains, but, act })
    }

    /// A rule for one domain.
    pub fn new(domain: &str, act: &str, valid: &dyn Fn(&str) -> bool) -> Option<Rule> {
        // (What is after `##` cannot add a domain, nor another rule.)
        if domain.contains([',', '~', '#']) { return None; }
        Rule::parse(&format!("{domain}##{act}"), valid)
    }

    /// The part of the rule that is about `site` and the hosts in it.
    fn within(&self, site: &str) -> Option<Rule> {
        let only = |list: &[String]| list.iter().filter(|d| domain_matches(d, site)).cloned().collect::<Vec<_>>();
        let domains = only(&self.domains);
        (!domains.is_empty()).then(|| Rule { domains, but: only(&self.but), ..self.clone() })
    }

    /// Is it about `site` or a host in it?
    pub fn is_about(&self, site: &str) -> bool {
        self.domains.iter().any(|d| domain_matches(d, site))
    }

    fn holds_on(&self, host: &str) -> bool {
        self.domains.iter().any(|d| domain_matches(host, d)) && !self.but.iter().any(|d| domain_matches(host, d))
    }
}

/// What the rules say about one host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub hide: Vec<String>,
    pub unlock_scroll: bool,
    pub ignore_touch: bool,
}

/// (With the length of its text, so that it can be read again whole.)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules(Vec<Rule>, usize);

impl Rules {
    /// Read a text, with the number of lines that say something else.
    pub fn parse(text: &str, valid: &dyn Fn(&str) -> bool) -> (Rules, usize) {
        let mut rules = Rules::default();
        let mut end = text.len().min(MAX_TEXT);
        while !text.is_char_boundary(end) { end -= 1; }
        // (Part of a rule may be another rule.)
        if end < text.len() && !text[end..].starts_with('\n') { end = text[..end].rfind('\n').map_or(0, |n| n + 1); }
        let mut refused = text[end..].lines().count();
        for line in text[..end].lines().map(str::trim) {
            if line.is_empty() || line.starts_with('!') || line.starts_with("[Adblock") { continue; }
            match Rule::parse(line, valid) {
                Some(rule) if rules.0.contains(&rule) => {}
                Some(rule) if rules.add(rule.clone()) => {}
                _ => refused += 1,
            }
        }
        (rules, refused)
    }

    pub fn len(&self) -> usize { self.0.len() }

    pub fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn iter(&self) -> impl Iterator<Item = &Rule> { self.0.iter() }

    /// Whether it was not there and there is room for it. An exception to it
    /// that the user wrote stays, and wins.
    pub fn add(&mut self, rule: Rule) -> bool {
        let len = rule.to_string().len() + 1;
        let new = !self.0.contains(&rule) && self.0.len() < MAX_RULES && self.1 + len <= MAX_TEXT;
        if new {
            self.0.push(rule);
            self.1 += len;
        }
        new
    }

    /// Forget what is about `site`. A rule for others too stays for them.
    pub fn forget_site(&mut self, site: &str) {
        self.0.retain_mut(|rule| {
            rule.domains.retain(|d| !domain_matches(d, site));
            !rule.domains.is_empty()
        });
        self.1 = self.serialize().len();
    }

    pub fn serialize(&self) -> String {
        self.0.iter().map(|r| format!("{r}\n")).collect()
    }

    /// The rules for `site`, which name no other: what its process is told.
    pub fn for_site(&self, site: &str) -> Rules {
        let mut all: Vec<Rule> = self.0.iter().filter_map(|r| r.within(site)).collect();
        if all.len() > MAX_PER_SITE {
            // (Without its exceptions a rule would hide more than was said.)
            all.sort_by_key(|r| !r.exception);
            all.truncate(MAX_PER_SITE);
        }
        let mut out = Rules(all, 0);
        out.1 = out.serialize().len();
        out
    }

    pub fn on_host(&self, host: &str) -> Chosen {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let here = |exception| self.0.iter().filter(move |r| r.exception == exception);
        let mut out = Chosen::default();
        for rule in here(false).filter(|r| r.holds_on(&host)) {
            if here(true).any(|e| e.act == rule.act && e.holds_on(&host)) { continue; }
            match &rule.act {
                Act::Hide(s) if out.hide.contains(s) => {}
                Act::Hide(s) => out.hide.push(s.clone()),
                Act::UnlockScroll => out.unlock_scroll = true,
                Act::IgnoreTouch => out.ignore_touch = true,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn any(_: &str) -> bool { true }

    fn rules(text: &str) -> Rules { Rules::parse(text, &any).0 }

    use self::rules as rules_of;

    #[test]
    fn a_rule_reads_as_it_is_written() {
        for line in ["example.org##.sheet", "example.org,b.test,~shop.example.org###app-wall", "example.org#@#.sheet", "example.org##+js(rh-unlock-scroll)", "example.org#@#+js(rh-ignore-touch)", "example.org##div[data-a=\"x##y\"] > .b:has(p)"] {
            assert_eq!(Rule::parse(line, &any).map(|r| r.to_string()).as_deref(), Some(line));
        }
    }

    #[test]
    fn what_is_not_supported_is_counted() {
        let text = "! a comment\n\n[Adblock Plus 2.0]\nexample.org##.a\nexample.org##.a\n##.a\n*##.a\nsite.*##.a\n~a.test##.a\n/a.*b/##.a\na.test,,b.test##.a\n.test##.a\n\
            a.test##.b:has-text(x)\na.test##.b:upward(2)\na.test##.b:remove()\na.test##.b:style(top:0)\na.test#?#.b\na.test##^script\na.test##+js(set, a, 1)\na.test##+js(rh-ignore-touch, .b)\n||a.test^\n";
        let valid = |s: &str| !s.starts_with('^');
        let (rules, refused) = Rules::parse(text, &valid);
        assert_eq!((rules.serialize().as_str(), refused), ("example.org##.a\n", 16));
        assert_eq!(Rules::parse(&rules.serialize(), &valid), (rules, 0));
    }

    #[test]
    fn a_text_out_of_measure_is_cut() {
        assert!(Rule::parse(&format!("a.test##.{}", "b".repeat(MAX_RULE)), &any).is_none());
        let many: String = (0..MAX_RULES + 7).map(|i| format!("a.test##.b{i}\n")).collect();
        let (rules, refused) = Rules::parse(&many, &any);
        assert_eq!((rules.len(), refused), (MAX_RULES, 7));
        assert_eq!(rules.for_site("a.test").len(), MAX_PER_SITE);
        let few: String = (0..300).map(|i| format!("a.test##.b{i}\n")).collect();
        assert!(!rules_of(&format!("{few}a.test#@#.b1\n")).for_site("a.test").on_host("a.test").hide.contains(&".b1".to_string()));
        // What is kept can be read again, all of it; what is cut is no rule.
        let wide: String = (0..3000).map(|i| format!("a.test##.c{i}{}\n", "d".repeat(450))).collect();
        let (wide, refused) = Rules::parse(&wide, &any);
        assert!(refused > 0 && wide.serialize().len() <= MAX_TEXT && Rules::parse(&wide.serialize(), &any) == (wide, 0));
        let cut = format!("!{}\na.test###app > .wall", "x".repeat(MAX_TEXT - 14));
        assert_eq!(cut[..MAX_TEXT].lines().last(), Some("a.test###app"));
        assert!(Rules::parse(&cut, &any).0.is_empty());
        // (Cut where a letter takes more than one byte.)
        let long = format!("a.test##.b\n!{}\na.test##.c", "ñ".repeat(MAX_TEXT));
        assert_eq!(Rules::parse(&long, &any).0.len(), 1);
    }

    #[test]
    fn the_rules_of_a_site_name_no_other() {
        let rules = rules("a.test,b.test,~x.a.test,~x.b.test##.one\nsub.a.test##.two\nb.test##.three\nnota.test##.four\ntest##.five\na.test.b.test##.six\n");
        assert_eq!(rules.for_site("a.test").serialize(), "a.test,~x.a.test##.one\nsub.a.test##.two\n");
        assert!(rules.for_site("c.test").is_empty());
        let mut rest = rules.clone();
        rest.forget_site("a.test");
        assert_eq!(rest.for_site("a.test").len(), 0);
        assert_eq!(rest.for_site("b.test").len(), 3);
    }

    #[test]
    fn exceptions_and_hosts() {
        let rules = rules("a.test##.one\na.test##.two\nsub.a.test#@#.one\na.test,~sub.a.test##+js(rh-unlock-scroll)\nsub.a.test##+js(rh-ignore-touch)\n");
        let on = |host| rules.on_host(host);
        assert_eq!(on("A.test."), Chosen { hide: vec![".one".into(), ".two".into()], unlock_scroll: true, ignore_touch: false });
        assert_eq!(on("sub.a.test"), Chosen { hide: vec![".two".into()], unlock_scroll: false, ignore_touch: true });
        assert_eq!(on("nota.test"), Chosen::default());
    }

    #[test]
    fn a_proposal_is_one_rule_for_one_domain() {
        assert_eq!(Rule::new("a.test", ".x", &any).unwrap().to_string(), "a.test##.x");
        for act in ["", ".x\nb.test##.y", ".x\r", "+js(other)", "+js(rh-ignore-touch, b)"] {
            assert!(Rule::new("a.test", act, &any).is_none(), "{act:?}");
        }
        assert!(Rule::new("a.test,b.test", ".x", &any).is_none());
    }
}
