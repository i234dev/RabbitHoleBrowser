//! Deterministic parser regressions for incremental and interrupted loads.
//! All documents are generated locally. No script is executed and no URL
//! is loaded by these checks.

use rabbithole_engine::{css, html};
use std::collections::HashSet;

#[test]
fn interrupted_documents_keep_a_consistent_tree_at_each_character_boundary() {
    // The parser can move nodes during table repair and formatting recovery.
    // Detached nodes are allowed. Every reachable child has one parent.
    for context in ["<div>", "<table><tr>", "<svg><foreignObject>", "<b><i>", "<template>"] {
        for body in ["<td>one&amp;two</td>", "<a title='x>y'>Ω</a></b>", "<!--💬--><p>ç",
            "<iframe srcdoc='&lt;p>child'></iframe>", "<script>let v = '<';</script>"] {
            let input = format!("<!doctype html>{context}{body}</table></template></div>");
            for (end, _) in input.char_indices().chain(std::iter::once((input.len(), ' '))) {
                let doc = html::parse(&input[..end]);
                let root = doc.html_element().expect("implicit or explicit document element");
                let mut seen = HashSet::new();
                for node in doc.descendants(root).take(doc.node_count() + 1) {
                    assert!(seen.insert(node), "duplicate node at byte {end}");
                    for child in doc.children(node).take(doc.node_count() + 1) {
                        assert_eq!(doc.parent(child), Some(node), "inconsistent parent at byte {end}");
                    }
                }
                assert!(seen.contains(&root));
            }
        }
    }
}

#[test]
fn stylesheet_recovery_keeps_a_following_rule_independent() {
    for selector in ["#missing,", ".", ">", "?", ".a, >"] {
        for contents in ["color:red", "content:'}'", "/* } */ padding:1px", "--v:{x:y}", "x:func(a,b)"] {
            let text = format!("{selector} {{{contents}}} .tail {{ color: green }}");
            let sheet = css::parse_stylesheet(&text);
            let Some(css::Rule::Style(tail)) = sheet.rules.last() else { panic!("missing tail for {text}") };
            assert_eq!(tail.declarations.len(), 1, "{text}");
            assert_eq!(tail.declarations[0].name, "color", "{text}");
            assert_eq!(sheet.rules.len(), 1, "invalid selector survived in {text}");
        }
    }
}
