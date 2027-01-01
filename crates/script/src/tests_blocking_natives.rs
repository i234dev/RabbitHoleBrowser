//! Built-ins that hold values which no root and no word of the stack names (ids inside a list, a
//! table of pairs): the collector waits while they run, so they must not become `gc_safe` as they are.
use crate::js::ObjectKind;
use crate::tests::setup;

#[test]
fn built_ins_that_hold_lists_of_ids_keep_the_collector_waiting() {
    let (mut env, mut host) = setup("<body></body>");
    let mut wrong = Vec::new();
    host.enter(&mut env, |realm| {
        for f in [
            "JSON.stringify", "Array.prototype.join", "Array.prototype.toString",
            "Object.getOwnPropertyDescriptor(Element.prototype, 'ariaLabelledByElements').set", "Object.getOwnPropertyDescriptor(Element.prototype, 'ariaActiveDescendantElement').set",
            "Document.prototype.adoptNode", "Node.prototype.appendChild", "Node.prototype.insertBefore",
        ] {
            let found = realm.eval(f, "natives.js").ok().and_then(|v| v.as_object());
            // (The binding of an interface member checks its receiver and calls the first value it has.)
            let natives: Vec<_> = found.into_iter().flat_map(|id| {
                let inner = match &realm.obj(id).kind {
                    ObjectKind::Native(n) if n.captures.len() >= 4 => n.captures[0].as_object(),
                    _ => None,
                };
                [Some(id).filter(|_| inner.is_none()), inner]
            }).flatten().collect();
            match natives.first().map(|&id| &realm.obj(id).kind) {
                Some(ObjectKind::Native(n)) if !n.gc_safe => {}
                Some(ObjectKind::Native(_)) => wrong.push(format!("{f} lets the collector run")),
                _ => wrong.push(format!("{f} is not a built-in any more: look at what it calls")),
            }
        }
    });
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
