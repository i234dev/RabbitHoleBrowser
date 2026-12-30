//! A static document can finish before a script realm is requested.
use rabbithole_engine::{Engine, Viewport};
use rabbithole_engine::net::Url;

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

#[test]
fn late_script_realm_observes_a_completed_static_document() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html("<!doctype html><title>Static</title><input id=auto autofocus>", Url::parse("about:blank").unwrap(), VIEW);
    assert!(page.script.host.is_none(), "static loading stays lazy");
    assert_eq!(page.state.focused, page.doc.element_by_id("auto"));
    assert_eq!(engine.eval_in_page(&mut page, "document.readyState+'|'+document.activeElement.id"), "'complete|auto'");
}

#[test]
fn early_script_realm_stays_loading_until_completion_and_fires_load_once() {
    let mut engine = Engine::new_bundled_fonts_only();
    let loaded = engine.loader.load_html("<!doctype html><title>Progressive</title>", Url::parse("https://example.test/").unwrap(), VIEW);
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    assert_eq!(engine.eval_in_page(&mut page, "var seen=[];document.addEventListener('DOMContentLoaded',()=>seen.push('dom'));addEventListener('load',()=>seen.push('load'));document.readyState"), "'loading'");
    engine.finish_page_load(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "document.readyState+'|'+seen.join(',')"), "'complete|dom,load'");
    assert!(engine.continue_page_load(&mut page, None));
    assert_eq!(engine.eval_in_page(&mut page, "seen.join(',')"), "'dom,load'");
}

#[test]
fn a_realm_asked_for_before_the_scripts_arrive_still_runs_them_once() {
    let mut engine = Engine::new_bundled_fonts_only();
    let loaded = engine.loader.load_html("<!doctype html><title>Late</title><script>window.seen=(window.seen||[]).concat('script:'+document.readyState);addEventListener('load',()=>seen.push('load'))</script><script type=module>seen.push('module')</script>", Url::parse("https://example.test/").unwrap(), VIEW);
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    assert_eq!(engine.eval_in_page(&mut page, "window.seen=['early'];document.readyState"), "'loading'");
    engine.start_page_load_scripts(&mut page);
    while !engine.continue_page_load(&mut page, Some(std::time::Duration::ZERO)) {}
    assert_eq!(engine.eval_in_page(&mut page, "document.readyState+'|'+seen.join(',')"), "'complete|early,script:loading,module,load'");
}

#[test]
fn document_autofocus_waits_for_parser_and_filters_candidates() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(r#"<!doctype html>
      <style>#hidden { display:none }</style>
      <dialog><input autofocus></dialog>
      <div popover><input autofocus></div>
      <input id=hidden autofocus>
      <input autofocus disabled>
      <div autofocus>Unfocusable</div>
      <input id=removed autofocus>
      <div id=host autofocus>
        <template shadowrootmode=open shadowrootdelegatesfocus>
          <input id=delegate>
        </template>
      </div>
      <input id=after autofocus>
      <script>
      window.seen = [document.readyState + ':' + document.activeElement.tagName];
      document.getElementById('removed').remove();
      document.addEventListener('DOMContentLoaded', () => seen.push('dom'));
      const host = document.getElementById('host');
      host.shadowRoot.getElementById('delegate').addEventListener('focus', () => {
        seen.push(document.readyState + ':' + document.activeElement.id + '/' + host.shadowRoot.activeElement.id);
      });
      window.addEventListener('load', () => seen.push('load'));
      </script>
    "#, Url::parse("https://example.test/").unwrap(), VIEW);
    assert_eq!(engine.eval_in_page(&mut page, "seen.join(',')"), "'loading:BODY,dom,interactive:host/delegate,load'");
}

#[test]
fn document_autofocus_preserves_fragment_navigation_and_script_focus() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut fragment = engine.load_html(
        "<!doctype html><input autofocus><div id=target></div>",
        Url::parse("https://example.test/#tar%67et").unwrap(), VIEW,
    );
    assert!(fragment.state.focused.is_none());
    assert_eq!(engine.eval_in_page(&mut fragment, "document.activeElement.tagName"), "'BODY'");

    let page = engine.load_html(
        "<!doctype html><input autofocus><button id=chosen>Keep</button><script>document.getElementById('chosen').focus()</script>",
        Url::parse("https://example.test/").unwrap(), VIEW,
    );
    assert_eq!(page.state.focused, page.doc.element_by_id("chosen"));

    let mut redirect = engine.load_html(
        "<!doctype html><input autofocus><script>location.href='/next'</script>",
        Url::parse("https://example.test/").unwrap(), VIEW,
    );
    assert!(redirect.state.focused.is_none());
    assert_eq!(engine.take_page_navigation(&mut redirect).unwrap().request.url.path, "/next");
}

#[test]
fn document_autofocus_applies_to_dynamic_insertion_once_per_page() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=modal><input id=inner autofocus></dialog><input id=invalid autofocus disabled>",
        Url::parse("https://example.test/").unwrap(), VIEW,
    );
    assert!(page.state.focused.is_none());
    assert_eq!(engine.eval_in_page(&mut page, r#"
        const field = document.createElement('input');
        field.autofocus = true;
        field.id = 'first';
        document.body.append(field);
        document.activeElement.tagName
    "#), "'BODY'");
    assert_eq!(page.next_script_due(), Some(0.0));
    engine.tick(&mut page);
    assert_eq!(page.state.focused, page.doc.element_by_id("first"));

    engine.eval_in_page(&mut page, r#"
        document.activeElement.blur();
        document.body.insertAdjacentHTML('beforeend', '<input id=second autofocus>');
    "#);
    engine.tick(&mut page);
    assert!(page.state.focused.is_none());
    let active = engine.eval_in_page(&mut page, "document.getElementById('modal').showModal(); document.activeElement.id");
    assert_eq!(active, "'inner'");
}

#[test]
fn nested_documents_do_not_collect_autofocus_candidates() {
    // Only the top-level document runs the autofocus steps. A frame whose
    // document has an autofocus control must not keep queueing candidates
    // (and walking each inserted subtree for them) for as long as it lives.
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        "<!doctype html><iframe srcdoc=\"<input autofocus><div id=list></div><script>for (let i = 0; i < 3; i++) list.insertAdjacentHTML('beforeend', '<p><input autofocus></p>')</script>\"></iframe>",
        Url::parse("https://example.test/").unwrap(), VIEW,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while page.frames.children.first().and_then(|f| f.page.as_ref()).is_none() && std::time::Instant::now() < deadline {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let child = page.frames.children.first().and_then(|f| f.page.as_ref()).expect("srcdoc child");
    let inputs = child.doc.descendants(rabbithole_engine::dom::Document::ROOT).filter(|&n| child.doc.tag(n) == Some("input")).count();
    assert_eq!(inputs, 4, "the frame's script ran");
    assert!(!child.doc.has_autofocus_candidates());
    assert!(page.state.focused.is_none());
}

/// The `load` of a stylesheet link waits for the page's scripts; a page that
/// waits for nothing else must not be due at once, over and over.
#[test]
fn held_link_events_do_not_keep_the_page_due() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = "<!doctype html><link rel=stylesheet href='data:text/css,p{color:red}' onload=\"window.seen=(window.seen||'')+'link'\"><p>x</p><script>window.seen='script,'</script>";
    let loaded = engine.loader.load_html(html, Url::parse("https://example.test/").unwrap(), VIEW);
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    engine.tick(&mut page);
    assert!(!page.script.link_events.is_empty(), "the event is queued and held");
    assert!(page.next_script_due().is_some_and(|due| due > 0.0), "{:?}", page.next_script_due());
    engine.start_page_load_scripts(&mut page);
    while !engine.continue_page_load(&mut page, Some(std::time::Duration::ZERO)) {}
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "seen"), "'script,link'");
}

/// DOMContentLoaded is a task of its own: after a long last script the event
/// loop has a turn before it, after a short one or a deferred one it follows
/// at once.
#[test]
fn a_long_last_script_leaves_dom_content_loaded_to_the_next_turn() {
    for (kind, busy, turns) in [("", 0, 1), ("", 600, 2), (" type=module", 600, 1)] {
        let mut engine = Engine::new_bundled_fonts_only();
        let html = format!("<!doctype html><title>Long</title><script{kind}>window.seen=[];document.addEventListener('DOMContentLoaded',()=>seen.push('dom'));addEventListener('load',()=>seen.push('load'));setTimeout(()=>seen.push('timer'),0);const t=performance.now();while(performance.now()-t<{busy});seen.push('script')</script>");
        let loaded = engine.loader.load_html(&html, Url::parse("https://example.test/").unwrap(), VIEW);
        let mut page = engine.build_page_unscripted(loaded, VIEW);
        engine.start_page_load_scripts(&mut page);
        let mut taken = 1;
        while !engine.continue_page_load(&mut page, Some(std::time::Duration::from_millis(50))) {
            assert!(engine.page_scripts_pending(&page));
            // (No timer runs in between: scripts of the page are still coming.)
            engine.tick(&mut page);
            assert_eq!(engine.eval_in_page(&mut page, "seen.join(',')"), "'script'");
            taken += 1;
        }
        assert_eq!(taken, turns, "{kind} after {busy} ms");
        assert!(engine.eval_in_page(&mut page, "seen.join(',')").starts_with("'script,dom"), "{kind} after {busy} ms");
    }
}
