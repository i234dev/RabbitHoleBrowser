//! A selector by which something that was hidden is known the next time, and
//! by which nothing else of the page is. None is better than one that may
//! hide what the user needs.

use rabbithole_css::selector::{Compound, Pseudo, Selector};
use rabbithole_css::Rule;
use rabbithole_dom::{Document, NodeId};

use super::{ancestors, html_or_body};
use crate::consent::visible_text;
use crate::Page;

/// Names that say what kind of thing it is, which the sign-in and the menu of
/// the same site are too.
const COMMON: &[&str] = &[
    "modal", "dialog", "popup", "pop-up", "overlay", "backdrop", "sheet", "bottom-sheet", "drawer", "container", "wrapper", "content", "inner", "outer", "box", "card", "panel", "layer",
    "mask", "curtain", "scrim", "shade", "dim", "main", "page", "app", "root", "portal", "fixed", "sticky", "absolute", "relative", "flex", "grid", "block", "center", "bottom", "top",
    "left", "right", "full", "screen", "window", "body", "header", "footer", "section", "row", "col", "column", "item", "wrap", "holder", "view", "ui", "menu", "nav", "form", "notice", "banner", "toast", "alert",
];
/// Names that come and go.
const STATES: &[&str] = &["open", "opened", "active", "visible", "show", "shown", "on", "in", "is-open", "is-active", "is-visible", "fade", "hidden", "closed", "enter", "leave", "entering", "entered", "animate", "animated"];
/// Of tools that make the names up.
const MADE: &[&str] = &["css-", "sc-", "jsx-", "jss", "emotion-", "styled-", "svelte-", "astro-", "makeStyles-", "_", "ng-", "data-v-", "chakra-", "radix-", "headlessui-", "react-", "mui-"];

/// May a rule of the user's have this selector? What it is about has to be
/// told by a name, a custom element or a dialog; and it is an element, not
/// part of one or the host of the tree the rule is in.
pub fn valid_rule(text: &str) -> bool {
    if text.is_empty() || text.len() > rabbithole_adblock::overlay::MAX_RULE || text.contains(['{', '}', ';', '\\', '@', '<']) || text.contains("/*") || text.chars().any(char::is_control) { return false; }
    let sheet = rabbithole_css::parse_stylesheet(&format!("{text}{{display:none}}"));
    let [Rule::Style(rule)] = &sheet.rules[..] else { return false };
    !rule.selectors.is_empty() && rule.selectors.iter().all(|s| names_something(s) && s.compounds.iter().all(plain))
}

fn names_something(s: &Selector) -> bool {
    let Some(last) = s.compounds.last() else { return false };
    let page = |tag: &str| tag.eq_ignore_ascii_case("html") || tag.eq_ignore_ascii_case("body");
    let tag = last.tag.as_deref().unwrap_or("");
    s.pseudo_element.is_none() && !page(tag) && (last.id.is_some() || !last.classes.is_empty() || !last.attrs.is_empty() || tag.contains('-') || tag.eq_ignore_ascii_case("dialog"))
}

fn plain(c: &Compound) -> bool {
    let all = |l: &[Selector]| l.iter().all(|s| s.pseudo_element.is_none() && s.compounds.iter().all(plain));
    c.pseudo_element.is_none() && c.pseudos.iter().all(|p| match p {
        Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) => all(l),
        Pseudo::Has(l) => l.iter().all(|(_, s)| s.pseudo_element.is_none() && s.compounds.iter().all(plain)),
        Pseudo::FirstChild | Pseudo::LastChild | Pseudo::OnlyChild | Pseudo::Empty | Pseudo::NthChild(..) | Pseudo::Modal => true,
        // (Those of a host, a part or a slot, and what follows the pointer.)
        _ => false,
    })
}

/// A name somebody gave, and will not be another one tomorrow.
pub(super) fn stable(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() < 3 || b.len() > 60 || !b[0].is_ascii_alphabetic() || !b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) { return false; }
    if STATES.contains(&name) || MADE.iter().any(|p| name.starts_with(p)) { return false; }
    name.split(['-', '_']).filter(|w| !w.is_empty()).all(|w| {
        let digits = w.bytes().filter(u8::is_ascii_digit).count();
        let letters = w.len() - digits;
        let vowels = w.bytes().filter(|c| b"aeiouyAEIOUY".contains(c)).count();
        let turns = w.as_bytes().windows(2).filter(|p| p[0].is_ascii_uppercase() && p[1].is_ascii_uppercase() || p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase()).count();
        // (`h1`, `level2`: a number at the end. `a3f9c`, `kXzQpt`: a hash.)
        (digits == 0 || letters > 0 && digits <= 2 && w.trim_end_matches(|c: char| c.is_ascii_digit()).len() == letters)
            && (w.len() < 5 || vowels > 0) && turns <= 3
    })
}

fn common(name: &str) -> bool {
    COMMON.contains(&name.to_ascii_lowercase().as_str())
}

fn own_names(doc: &Document, n: NodeId) -> Vec<String> {
    let tag = doc.tag(n).unwrap_or("").to_string();
    let mut out = Vec::new();
    if let Some(id) = doc.attr(n, "id").filter(|id| stable(id) && !common(id) && !id.bytes().any(|c| c.is_ascii_digit())) { out.push(format!("#{id}")); }
    if tag.contains('-') && stable(&tag) { out.push(tag.clone()); }
    let classes: Vec<&str> = doc.attr(n, "class").unwrap_or("").split_ascii_whitespace().filter(|c| stable(c)).collect();
    let telling: Vec<&str> = classes.iter().copied().filter(|c| !common(c)).collect();
    out.extend(telling.iter().map(|c| format!(".{c}")));
    for (i, a) in telling.iter().enumerate() {
        out.extend(classes.iter().filter(|c| !telling[..=i].contains(c)).map(|b| format!(".{a}.{b}")));
    }
    for name in ["data-testid", "data-test", "data-component"] {
        if let Some(v) = doc.attr(n, name).filter(|v| stable(v) && !common(v)) { out.push(format!("[{name}=\"{v}\"]")); }
    }
    out
}

/// Every element of the page `sel` matches, in whatever tree.
fn matched(page: &Page, sel: &str) -> Vec<NodeId> {
    let sheet = rabbithole_css::parse_stylesheet(&format!("{sel}{{display:none}}"));
    let Some(Rule::Style(rule)) = sheet.rules.first() else { return Vec::new() };
    let doc = &page.doc;
    let roots = std::iter::once(Document::ROOT).chain(doc.shadow_roots.values().copied().filter(|&r| doc.is_connected(r)));
    roots.flat_map(|root| doc.descendants(root)).filter(|&n| doc.element(n).is_some() && rule.selectors.iter().any(|s| rabbithole_css::selector::matches(s, doc, n))).collect()
}

/// A selector that matches `n`, one of the elements `hidden`, and no element
/// of the page that is not in one of those.
pub(super) fn rule_for(page: &Page, n: NodeId, hidden: &[NodeId]) -> Option<String> {
    let doc = &page.doc;
    let only = |sel: &String, of: NodeId| {
        let all = if valid_rule(sel) { matched(page, sel) } else { Vec::new() };
        all.contains(&of) && all.iter().all(|&m| m == of || hidden.contains(&m))
    };
    // The host of the shadow tree, when it is there for nothing else.
    let mut hosts: Vec<NodeId> = std::iter::successors(doc.containing_shadow_root(n).and_then(|r| doc.shadow_host(r)), |&h| doc.containing_shadow_root(h).and_then(|r| doc.shadow_host(r))).collect();
    hosts.reverse();
    let inside = |h: NodeId| hidden.iter().filter(|&&m| ancestors(doc, m).any(|a| a == h)).map(|&m| own_text(page, m)).sum::<usize>();
    for h in hosts {
        // (What is hidden shows no text now: the rest of the host does.)
        if html_or_body(doc, h) || visible_text(page, h, 200).trim().len() > 20 || inside(h) == 0 && doc.tag(n) != Some("dialog") { continue; }
        if let Some(sel) = own_names(doc, h).into_iter().find(|s| only(s, h)) { return Some(sel); }
    }
    if let Some(sel) = own_names(doc, n).into_iter().find(|s| only(s, n)) { return Some(sel); }
    // By what it is right in: `#wall > .modal`.
    let parent = doc.parent(n).filter(|&p| doc.element(p).is_some() && !html_or_body(doc, p))?;
    let own = doc.attr(n, "class").unwrap_or("").split_ascii_whitespace().find(|c| stable(c)).map(|c| format!(".{c}"))?;
    own_names(doc, parent).into_iter().map(|p| format!("{p} > {own}")).find(|s| only(s, n))
}

/// Length of the text in an element, seen or not.
fn own_text(page: &Page, n: NodeId) -> usize {
    let (mut stack, mut len, mut seen) = (vec![n], 0, 0);
    while let Some(n) = stack.pop() {
        seen += 1;
        if seen > 2000 { break; }
        if matches!(page.doc.tag(n), Some("style" | "script" | "template")) { continue; }
        len += page.doc.text(n).map_or(0, |t| t.trim().len());
        stack.extend(page.doc.flat_children(n));
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_says_what_it_is_about() {
        for good in [".app-wall", "#wall", "app-sheet", "dialog", "div[data-testid=\"wall\"]", ".a > .wall", ".wall:has(> .x)", ".wall:not(.menu)", ".a, .b", "body > .wall", ".list .wall:first-child"] {
            assert!(valid_rule(good), "{good}");
        }
        for bad in ["", "*", "html", "body", "body.locked", "div", ":root", ":not(.a)", ".a, div", ".a::before", "::part(x)", ":host", ":host(.a)", ".a:hover", ".a:has(::slotted(b))", ".a{} .b", ".a{display:block}.b", ".a;", ".a\\{", "@media x", ".a /* b */", ".a,", ">", ".wall:active", "<![CDATA[.wall", "<!-- .wall"] {
            assert!(!valid_rule(bad), "{bad}");
        }
        assert!(!valid_rule(&format!(".{}", "a".repeat(600))));
        assert!(!valid_rule(&"(".repeat(500)) && !valid_rule(&format!(".a{}", ":not(".repeat(100))));
    }

    #[test]
    fn names_that_a_tool_made_up_or_that_change_are_not_used() {
        for good in ["app-wall", "map-sheet", "AppWall", "bottomSheet", "level2", "promo_box"] { assert!(stable(good), "{good}"); }
        for bad in ["css-1x2y3z", "sc-bdVaJa", "_3kqT9", "a1", "wall-a3f9c2", "wall_x7Kp2", "is-open", "active", "bxkzrt", "1wall", "wáll", "id-48213"] { assert!(!stable(bad), "{bad}"); }
    }
}
