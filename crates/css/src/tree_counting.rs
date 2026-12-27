//! `sibling-index()` and `sibling-count()`: where an element stands among
//! its element siblings, and which styles read it.

use crate::tokenizer::Token;
use rabbithole_dom::{Document, NodeId};
use std::cell::RefCell;
use std::collections::HashSet;

rabbithole_tls::thread_local! {
    /// (parent whose children were counted, element whose style read it)
    static READS: RefCell<HashSet<(NodeId, NodeId)>> = RefCell::default();
}

/// An element's 1-based index among its element siblings and their count.
pub fn position(doc: &Document, node: NodeId) -> (u32, u32) {
    let Some(parent) = doc.parent(node) else { return (1, 1) };
    let mut index = 0;
    let mut count = 0;
    for c in doc.child_elements(parent) {
        count += 1;
        if c == node {
            index = count;
        }
    }
    (index.max(1), count.max(1))
}

/// The style of `reader` depends on the children of `parent`.
pub fn note_read(parent: NodeId, reader: NodeId) {
    READS.with(|r| r.borrow_mut().insert((parent, reader)));
}

/// The reads noted since the last call.
pub fn take_reads() -> Vec<(NodeId, NodeId)> {
    READS.with(|r| r.borrow_mut().drain().collect())
}

/// Is `name` one of the two functions?
pub fn is_function(name: &str) -> bool {
    name.eq_ignore_ascii_case("sibling-index") || name.eq_ignore_ascii_case("sibling-count")
}

pub fn used_in(value: &[Token]) -> bool {
    value.iter().any(|t| matches!(t, Token::Function(f) if is_function(f)))
}

/// `value` with both functions replaced by the numbers they have for `node`.
pub fn resolve(value: &[Token], (index, count): (u32, u32)) -> Vec<Token> {
    let mut out = Vec::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        match &value[i] {
            Token::Function(f) if is_function(f) && matches!(value.get(i + 1), Some(Token::CloseParen)) => {
                let n = if f.eq_ignore_ascii_case("sibling-index") { index } else { count };
                out.push(Token::computed_number(n.into()));
                i += 2;
            }
            t => {
                out.push(t.clone());
                i += 1;
            }
        }
    }
    out
}
