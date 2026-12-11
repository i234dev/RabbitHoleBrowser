use super::{engine, eval, load, settle};

const HTML: &str = r#"
    <button id=outside>Outside</button>
    <iframe id=first srcdoc="<button id='a'>A</button><button id='d'>D</button>"></iframe>
    <iframe id=second srcdoc="<button id='c'>C</button><button id='e'>E</button>"></iframe>
"#;

const SETUP: &str = r#"
    const outside = document.getElementById('outside');
    const first = document.getElementById('first'), second = document.getElementById('second');
    const one = first.contentDocument, two = second.contentDocument;
    const a = one.getElementById('a'), d = one.getElementById('d'), c = two.getElementById('c');
    const e = two.getElementById('e');
    const firstWindow = first.contentWindow, secondWindow = second.contentWindow;
    const docs = [document, one, two];
    const snapshot = () => docs.map(doc => {
        const node = doc.activeElement;
        return (node?.id || node?.localName || '-') + '/' + Number(doc.hasFocus());
    }).join(',');
    const trace = [];
    const listen = () => {
        for (const [object, label, owner, types] of [
            [window, 'top', window, ['blur', 'focus']],
            [firstWindow, 'first-window', firstWindow, ['blur', 'focus']],
            [secondWindow, 'second-window', secondWindow, ['blur', 'focus']],
            ...[[outside, window], [first, window], [second, window], [a, firstWindow],
                [d, firstWindow], [c, secondWindow], [e, secondWindow]].map(([node, owner]) =>
                    [node, node.id, owner, ['blur', 'focusout', 'focus', 'focusin']])
        ]) {
            for (const type of types) object.addEventListener(type, ev => {
                if (ev.target !== object) return;
                const elementDetails = object === owner ||
                    (ev.view === owner && ev instanceof owner.FocusEvent && ev.composed &&
                    (ev.relatedTarget === null || ev.relatedTarget?.id));
                const valid = elementDetails && ev.currentTarget === object &&
                    ev.isTrusted && !ev.cancelable && ev.bubbles === (type === 'focusout' || type === 'focusin');
                const related = ev.relatedTarget?.id;
                trace.push(label + ':' + type + ':' + snapshot() +
                    (related ? ':related-' + related : '') + (valid ? '' : ':invalid'));
            });
        }
    };
"#;

#[test]
fn shared_frame_focus_transfer_dispatches_element_and_window_phases() {
    let cases = [
        ("outside.focus()", "a.focus()", concat!(
            "outside:blur:body/1,body/0,body/0|outside:focusout:body/1,body/0,body/0|",
            "top:blur:first/1,body/1,body/0|first-window:focus:first/1,body/1,body/0|",
            "a:focus:first/1,a/1,body/0|a:focusin:first/1,a/1,body/0|return:first/1,a/1,body/0",
        )),
        ("a.focus()", "outside.focus()", concat!(
            "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
            "first-window:blur:body/1,body/0,body/0|top:focus:body/1,body/0,body/0|",
            "outside:focus:outside/1,body/0,body/0|outside:focusin:outside/1,body/0,body/0|",
            "return:outside/1,body/0,body/0",
        )),
        ("a.focus()", "c.focus()", concat!(
            "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
            "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
            "c:focus:second/1,body/0,c/1|c:focusin:second/1,body/0,c/1|return:second/1,body/0,c/1",
        )),
    ];
    for (before, transfer, expected) in cases {
        let mut engine = engine();
        engine.shared_frame_agents = true;
        let mut page = load(&mut engine, HTML);
        eval(&engine, &mut page, SETUP);
        assert_eq!(eval(&engine, &mut page, &format!(
            "{before}; listen(); {transfer}; trace.push('return:' + snapshot()); trace.join('|')"
        )), expected, "{before} then {transfer}");
    }
}

#[test]
fn shared_frame_focus_transfer_retains_local_focus_set_during_outgoing_blur() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        a.addEventListener('blur', () => {
            trace.push('callback-start:' + snapshot());
            d.focus();
            trace.push('callback-end:' + snapshot());
        }, {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|callback-start:first/1,body/1,body/0|",
        "d:focus:first/1,d/1,body/0|d:focusin:first/1,d/1,body/0|callback-end:first/1,d/1,body/0|",
        "a:focusout:first/1,d/1,body/0|first-window:blur:second/1,d/0,body/1|",
        "second-window:focus:second/1,d/0,body/1|c:focus:second/1,d/0,c/1|",
        "c:focusin:second/1,d/0,c/1|return:second/1,d/0,c/1",
    ));
}

#[test]
fn shared_frame_focus_transfer_stops_when_outgoing_blur_removes_the_destination() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        a.addEventListener('blur', () => second.remove(), {once: true});
        c.focus();
        trace.push('return:' + snapshot() + ':' + second.isConnected + ':' + (second.contentWindow === null));
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:body/0,body/0,body/0|return:body/0,body/0,body/0:false:true",
    ));
}

#[test]
fn shared_frame_focus_transfer_reaches_the_current_document_before_srcdoc_replacement() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        a.addEventListener('blur', () => second.srcdoc = '<button id=fresh>Fresh</button>', {once: true});
        c.focus();
        trace.push('return:' + snapshot() + ':' + (second.contentDocument === two));
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "c:focus:second/1,body/0,c/1|c:focusin:second/1,body/0,c/1|return:second/1,body/0,c/1:true",
    ));
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, r#"
        const current = second.contentDocument;
        [
            document.activeElement === second, document.hasFocus(),
            current !== two, !!current.getElementById('fresh'), current.activeElement === current.body, current.hasFocus(),
            two.activeElement === two.body, two.hasFocus()
        ].join(',')
    "#), "true,true,true,true,true,true,true,false");
}

#[test]
fn shared_frame_focus_transfer_preserves_context_during_outgoing_window_blur() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        first.contentWindow.addEventListener('blur', () => outside.focus(), {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|outside:focus:outside/1,body/0,body/1|",
        "outside:focusin:outside/1,body/0,body/1|second-window:focus:outside/1,body/0,body/1|",
        "c:focus:outside/1,body/0,c/1|c:focusin:outside/1,body/0,c/1|return:outside/1,body/0,c/1",
    ));
    eval(&engine, &mut page, r#"
        const keys = [];
        for (const node of [outside, c]) {
            for (const type of ['keydown', 'keyup']) {
                node.addEventListener(type, ev => keys.push(node.id + ':' + ev.type + ':' + ev.key));
            }
        }
    "#);
    engine.key_input(&mut page, "x", "KeyX", true, Default::default());
    engine.key_input(&mut page, "x", "KeyX", false, Default::default());
    assert_eq!(eval(&engine, &mut page, "keys.join('|')"), "c:keydown:x|c:keyup:x");
}

#[test]
fn shared_frame_focus_transfer_preserves_context_during_incoming_window_focus() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        second.contentWindow.addEventListener('focus', () => d.focus(), {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "d:focus:second/1,d/0,body/1|d:focusin:second/1,d/0,body/1|",
        "c:focus:second/1,d/0,c/1|c:focusin:second/1,d/0,c/1|return:second/1,d/0,c/1",
    ));
}

#[test]
fn shared_frame_focus_transfer_stops_when_incoming_window_focus_removes_the_destination() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        second.contentWindow.addEventListener('focus', () => second.remove(), {once: true});
        c.focus();
        trace.push('return:' + snapshot() + ':' + second.isConnected + ':' + (second.contentWindow === null));
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "return:body/0,body/0,body/0:false:true",
    ));
}

#[test]
fn shared_frame_focus_transfer_resumes_the_incoming_documents_element_transition() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        second.contentWindow.addEventListener('focus', () => e.focus(), {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "e:focus:second/1,body/0,e/1|e:focusin:second/1,body/0,e/1|",
        "e:blur:second/1,body/0,body/1:related-c|e:focusout:second/1,body/0,body/1:related-c|",
        "c:focus:second/1,body/0,c/1:related-e|c:focusin:second/1,body/0,c/1:related-e|",
        "return:second/1,body/0,c/1",
    ));
}

#[test]
fn shared_frame_focus_transfer_skips_entry_focused_by_the_incoming_window_listener() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        second.contentWindow.addEventListener('focus', () => {
            c.focus();
            trace.push('window-listener-return:' + snapshot());
        }, {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "c:focus:second/1,body/0,c/1|c:focusin:second/1,body/0,c/1|",
        "window-listener-return:second/1,body/0,c/1|return:second/1,body/0,c/1",
    ));
}

#[test]
fn shared_frame_focus_transfer_skips_outgoing_events_after_removing_the_outgoing_frame() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        a.addEventListener('blur', () => {
            first.remove();
            trace.push('removed:' + snapshot() + ':' + first.isConnected);
        }, {once: true});
        c.focus();
        trace.push('return:' + snapshot());
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|removed:body/0,body/0,body/0:false|",
        "second-window:focus:second/1,body/0,body/1|",
        "c:focus:second/1,body/0,c/1|c:focusin:second/1,body/0,c/1|return:second/1,body/0,c/1",
    ));
}

#[test]
fn shared_frame_focus_transfer_keeps_the_destination_viewport_after_removing_its_element() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        a.addEventListener('blur', () => c.remove(), {once: true});
        c.focus();
        trace.push('return:' + snapshot() + ':' + c.isConnected);
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|second-window:focus:second/1,body/0,body/1|",
        "return:second/1,body/0,body/1:false",
    ));
}

#[test]
fn shared_frame_focus_transfer_skips_the_incoming_window_removed_by_outgoing_window_blur() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, HTML);
    eval(&engine, &mut page, SETUP);
    assert_eq!(eval(&engine, &mut page, r#"
        a.focus();
        listen();
        firstWindow.addEventListener('blur', () => second.remove(), {once: true});
        c.focus();
        trace.push('return:' + snapshot() + ':' + second.isConnected + ':' + (second.contentWindow === null));
        trace.join('|')
    "#), concat!(
        "a:blur:first/1,body/1,body/0|a:focusout:first/1,body/1,body/0|",
        "first-window:blur:second/1,body/0,body/1|return:body/0,body/0,body/0:false:true",
    ));
}
