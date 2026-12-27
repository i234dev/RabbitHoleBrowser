//! What the built-in Web APIs cost every page in script heap.

use crate::tests::MockEnv;
use crate::*;

/// The heap of a page that has run no script of its own, then the bytes each
/// built-in file added: `cargo test -p rabbithole-script mem_realm -- --nocapture`.
fn report() -> (rabbithole_js::heap::HeapCensus, String) {
    builtin_cost::LOG.with(|l| *l.borrow_mut() = Some(Vec::new()));
    let mut env = MockEnv::new("<!doctype html><p>x</p>");
    let host = ScriptHost::new(&mut env);
    let files = builtin_cost::LOG.with(|l| l.borrow_mut().take()).expect("log");
    let census = host.agent.realm_mut().heap_census();
    let mut text = census.one_line();
    for line in census.detail_lines() {
        text.push('\n');
        text.push_str(&line);
    }
    let mut before = 0;
    for (name, total) in files {
        let name = name.trim_start_matches("rabbithole:");
        text.push_str(&format!("\n{name}: +{}K", (total as isize - before as isize) / 1024));
        before = total;
    }
    (census, text)
}

#[test]
fn mem_realm_report() {
    let (census, text) = report();
    println!("{text}");
    assert!(census.accounted() > 0);
}
