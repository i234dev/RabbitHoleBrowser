//! Cycles between registered lengths and the font they measure, CSS
//! Properties and Values 1 §2.7.1. Inherited lengths have already been
//! computed, so only definitions on this element participate.
use super::{Declaration, Document, Matched, NodeId, Token, Vars};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn unit_edges(value: &[Token], root: bool) -> (bool, bool) {
    let (mut size, mut line) = (false, false);
    for token in value {
        if let Token::Dimension(_, unit) = token {
            let unit = unit.to_ascii_lowercase();
            size |= matches!(unit.as_str(), "em" | "ex" | "cap" | "ch" | "ic" | "lh")
                || root && matches!(unit.as_str(), "rem" | "rlh");
            line |= unit == "lh" || root && unit == "rlh";
        }
    }
    (size, line)
}

/// Follow var() references in authored tokens, including typed attribute
/// substitutions. Plain attr() is a string, never a property reference.
fn references(doc: &Document, node: NodeId, tokens: &[Token]) -> Vec<String> {
    use super::{attr_descriptor, attr_type_matches, AttrKind};
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let mut scan = |tokens: &[Token], pending: &mut Vec<Vec<Token>>| {
        let mut i = 0;
        while i < tokens.len() {
            let t = &tokens[i];
            i += 1;
            let Token::Function(f) = t else { continue };
            if f.eq_ignore_ascii_case("var") {
                if let Some(Token::Ident(name)) = tokens[i..].iter().find(|t| !matches!(t, Token::Whitespace)) {
                    if name.starts_with("--") { names.push(name.clone()); }
                }
            } else if f.eq_ignore_ascii_case("attr") {
                let Some((args, rest)) = rabbithole_css::function::function_contents(&tokens[i..]) else { continue };
                let Some((name, kind, _)) = attr_descriptor(args) else { continue };
                let name = name.to_ascii_lowercase();
                let Some(raw) = doc.attr(node, &name) else { continue };
                // A successfully substituted attribute does not depend on
                // the variables in its unused fallback.
                let used = match kind {
                    AttrKind::String => true,
                    AttrKind::Unit(_) => matches!(rabbithole_css::Tokenizer::tokenize(raw.trim()).as_slice(), [Token::Number(..)]),
                    AttrKind::Syntax(syntax) => {
                        let value = rabbithole_css::Tokenizer::tokenize(raw.trim());
                        let matches = attr_type_matches(&syntax, &value);
                        if seen.len() < super::MAX_VAR_DEPTH as usize && seen.insert(name) {
                            pending.push(value);
                        }
                        matches
                    }
                };
                if used { i = tokens.len() - rest.len(); }
            }
        }
    };
    scan(tokens, &mut pending);
    while let Some(value) = pending.pop() { scan(&value, &mut pending); }
    names
}

/// Find every path from a winning font declaration back to that font.
/// Walk backwards from the dependent lengths to avoid invalidating valid
/// sibling references or trying every path through a diamond.
fn participants(
    doc: &Document, node: NodeId, declaration: &Declaration,
    own: &HashMap<&str, &Declaration>, depends: &HashSet<&str>,
) -> HashSet<String> {
    let mut queue = references(doc, node, &declaration.value);
    let mut incoming = HashMap::<String, Vec<String>>::new();
    let mut active = Vec::new();
    let mut seen = HashSet::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) { continue; }
        let Some(decl) = own.get(name.as_str()) else { continue };
        if depends.contains(name.as_str()) { active.push(name.clone()); }
        for reference in references(doc, node, &decl.value) {
            incoming.entry(reference.clone()).or_default().push(name.clone());
            queue.push(reference);
        }
    }
    let mut invalid = HashSet::new();
    while let Some(name) = active.pop() {
        if invalid.insert(name.clone()) {
            if let Some(mut parents) = incoming.remove(&name) {
                active.append(&mut parents);
            }
        }
    }
    invalid
}

/// The custom properties a font property reads with `var()`.
pub(super) fn feeding_font(doc: &Document, node: NodeId, local: &[Matched]) -> Vec<String> {
    // (Only the declarations that win: `local` is in cascade order.)
    let mut set: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for m in local.iter().rev().filter(|m| m.decl.name.starts_with("font")) {
        let name = m.decl.name.as_str();
        if set.iter().any(|&s| s == name || s == "font") {
            continue;
        }
        set.push(name);
        out.extend(references(doc, node, &m.decl.value));
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve<'a>(
    doc: &Document, node: NodeId, root: bool, local: &mut [Matched<'a>],
    pending: &mut Vec<String>, vars: Rc<Vars>, parent: &Vars,
    replacements: &'a mut Vec<(usize, Declaration)>,
) -> Rc<Vars> {
    if pending.is_empty() { return vars; }
    let mut dependencies = [HashSet::new(), HashSet::new()];
    for name in pending.iter() {
        let Some(value) = vars.get(name) else { continue };
        let (size, line) = unit_edges(value, root);
        if !size && !line { continue; }
        let Some(reg) = crate::registered::lookup(name) else { continue };
        if !reg.syntax.components().any(|(ty, typed, _)| typed && matches!(ty, "length" | "length-percentage")) {
            continue;
        }
        if size { dependencies[0].insert(name.as_str()); }
        if line { dependencies[1].insert(name.as_str()); }
    }
    if dependencies.iter().all(HashSet::is_empty) { return vars; }
    let mut invalid = HashSet::new();
    let mut own = None;
    for (prop, depends) in ["font-size", "line-height"].into_iter().zip(dependencies) {
        if depends.is_empty() { continue; }
        let Some((i, m)) = local.iter().enumerate().rev().find(|(_, m)| m.decl.name == prop || matches!(m.decl.name.as_str(), "font" | "all")) else { continue };
        if !m.decl.value.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("attr"))) {
            continue;
        }
        let own = own.get_or_insert_with(|| local.iter().filter(|m| m.decl.name.starts_with("--")).map(|m| (m.decl.name.as_str(), m.decl)).collect());
        let cycle = participants(doc, node, m.decl, own, &depends);
        if !cycle.is_empty() {
            invalid.extend(cycle);
            let mut unset = m.decl.clone();
            unset.value = vec![Token::Ident("unset".into())];
            replacements.push((i, unset));
        }
    }
    if invalid.is_empty() { return vars; }
    for (i, decl) in replacements.iter() { local[*i].decl = decl; }
    let mut out = Vars::child_of(&vars);
    pending.retain(|name| !invalid.contains(name));
    for name in invalid {
        let fallback = crate::registered::lookup(&name).and_then(|reg| {
            parent.get(&name).filter(|_| reg.inherits).map(Rc::from).or(reg.initial)
        });
        if let Some(value) = fallback { out.insert(&name, value); } else { out.remove(&name); }
    }
    Rc::new(out)
}
