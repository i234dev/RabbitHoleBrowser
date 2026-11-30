//! Keyboard focus candidates must use rendering and tabindex, not style presence.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

fn load(engine: &mut Engine, body: &str) -> Page {
    engine.load_html(body, Url::parse("https://example.test/signin").unwrap(), Viewport { width: 800., height: 600. })
}

fn order(page: &Page) -> Vec<String> {
    page.sequential_focus_order().into_iter().map(|n| page.doc.attr(n, "id").unwrap_or("").to_string()).collect()
}

#[test]
fn reentrant_script_focus_clears_the_old_target_and_skips_superseded_focusin() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = load(&mut engine, "<button id=a>A</button><button id=b>B</button>");
    let trace = engine.eval_in_page(&mut page, r#"(() => {
        const a = document.getElementById('a'), b = document.getElementById('b');
        const trace = [];
        const active = () => document.activeElement.id || document.activeElement.localName;
        for (const node of [a, b]) {
            for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                node.addEventListener(type, event => {
                    trace.push([node.id, type, event.relatedTarget?.id || '-', active()].join(':'));
                });
            }
        }
        a.addEventListener('focus', () => b.focus(), {once: true});
        a.addEventListener('focus', () => trace.push('a:tail:' + active()));
        a.focus();
        trace.push('return:' + active());
        return trace.join('|');
    })()"#);
    assert_eq!(trace.trim_matches('\''), concat!(
        "a:focus:-:a|a:blur:b:body|a:focusout:b:body|",
        "b:focus:a:b|b:focusin:a:b|a:tail:b|return:b"
    ));
}

#[test]
fn reentrant_blur_preserves_the_old_focusout_and_redirects_the_pending_focus() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = load(&mut engine, "<button id=a>A</button><button id=b>B</button><button id=c>C</button>");
    let trace = engine.eval_in_page(&mut page, r#"(() => {
        const a = document.getElementById('a'), b = document.getElementById('b');
        const c = document.getElementById('c');
        const trace = [];
        const active = () => document.activeElement.id || document.activeElement.localName;
        a.focus();
        for (const node of [a, b, c]) {
            for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                node.addEventListener(type, event => {
                    trace.push([node.id, type, event.relatedTarget?.id || '-', active()].join(':'));
                });
            }
        }
        a.addEventListener('blur', () => c.focus(), {once: true});
        a.addEventListener('focusout', () => c.blur(), {once: true});
        b.focus();
        trace.push('return:' + active());
        return trace.join('|');
    })()"#);
    assert_eq!(trace.trim_matches('\''), concat!(
        "a:blur:b:body|c:focus:-:c|c:focusin:-:c|a:focusout:-:c|",
        "c:blur:-:body|c:focusout:-:body|return:body"
    ));
}

#[test]
fn input_focus_uses_the_same_reentrant_transition_as_script_focus() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = load(&mut engine, "<button id=a>A</button><button id=b>B</button>");
    engine.eval_in_page(&mut page, r#"
        const a = document.getElementById('a'), b = document.getElementById('b');
        const trace = [];
        a.addEventListener('focus', () => {
            trace.push('a:focus:' + document.activeElement.id);
            b.focus();
        });
        a.addEventListener('blur', e => {
            trace.push('a:blur:' + e.relatedTarget.id + ':' + document.activeElement.localName);
        });
        a.addEventListener('focusin', () => trace.push('a:stale-focusin'));
        b.addEventListener('focusin', e => {
            trace.push('b:focusin:' + e.relatedTarget.id + ':' + document.activeElement.id);
        });
    "#);
    let initial_target = page.doc.element_by_id("a").unwrap();
    engine.focus_element(&mut page, Some(initial_target));
    assert_eq!(
        engine.eval_in_page(&mut page, "trace.join('|')").trim_matches('\''),
        "a:focus:a|a:blur:b:body|b:focusin:a:b",
    );
}

#[test]
fn sequential_focus_skips_hidden_disabled_and_negative_controls() {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = load(&mut engine, r#"<!doctype html>
      <input id=identity>
      <input id=auxiliary type=password tabindex=-1 style="display:none">
      <input id=programmatic tabindex=-1>
      <input id=secret type=password>
      <button id=next>Next</button>
      <input id=disabled disabled>
      <input id=positive2 tabindex=2>
      <input id=positive1a tabindex=1><a id=positive1b href=/ tabindex=1>earlier</a>
      <div style="display:none"><input id=hiddenAncestor style="display:block"></div>
      <div style="visibility:hidden"><input id=invisible><input id=visibleOverride style="visibility:visible"></div>
      <div inert><input id=inertChild style="visibility:visible"></div>
      <input id=readonly readonly>
      <div id=editable contenteditable=true>Editable</div>
      <div id=notEditable contenteditable=FALSE>Not editable</div>
      <details><summary id=summary>More</summary><a id=closedContent href=/>Hidden</a></details>
    "#);
    assert_eq!(order(&page), ["positive1a", "positive1b", "positive2", "identity", "secret", "next", "visibleOverride", "readonly", "editable", "summary"]);
}

#[test]
fn disabled_fieldset_keeps_only_controls_in_its_first_legend() {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = load(&mut engine, r#"<!doctype html>
      <fieldset disabled>
        <legend><input id=allowed><fieldset disabled><input id=nestedDisabled></fieldset></legend>
        <legend><input id=secondLegend></legend><input id=disabledByFieldset>
        <fieldset><input id=disabledNested></fieldset>
      </fieldset>
      <input id=after>
    "#);
    assert_eq!(order(&page), ["allowed", "after"]);
}

#[test]
fn focus_order_reflects_visibility_and_tabindex_changes() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, "<!doctype html><input id=a><input id=b><input id=c>");
    assert_eq!(order(&page), ["a", "b", "c"]);
    let result = engine.eval_in_page(&mut page, "document.getElementById('a').style.display='none';document.getElementById('b').setAttribute('tabindex','-1');document.getElementById('c').setAttribute('tabindex','2');'changed'");
    assert!(result.contains("changed"), "{result}");
    engine.restyle(&mut page);
    assert_eq!(order(&page), ["c"]);
}

#[test]
fn invoked_popover_focus_follows_the_trigger_and_nested_slots() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <button id=before>Before</button>
        <div id=child popover>
            <div><template shadowrootmode=open><slot></slot></template>
            <button id=leaf>Child item</button></div>
        </div>
        <button id=after>After</button>
        <div id=parent popover tabindex=0>
            <button id=submenu>Open submenu</button><button id=tail>Last item</button>
        </div>
        <button id=trigger tabindex=1>Open menu</button>
    "#);
    let opened = engine.eval_in_page(&mut page, r#"
        const trigger = document.querySelector('#trigger'), submenu = document.querySelector('#submenu');
        const menu = document.querySelector('#parent'), child = document.querySelector('#child');
        menu.showPopover({source: trigger});
        child.showPopover({source: submenu});
        menu.matches(':popover-open') && child.matches(':popover-open')
    "#);
    assert_eq!(opened, "true");
    assert_eq!(order(&page), ["trigger", "parent", "submenu", "leaf", "tail", "before", "after"]);
    let submenu = page.doc.element_by_id("submenu");
    engine.focus_element(&mut page, submenu);
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers::default());
    assert_eq!(page.state.focused, page.doc.element_by_id("leaf"));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers { shift: true, ..Modifiers::default() });
    assert_eq!(page.state.focused, submenu);

    engine.eval_in_page(&mut page, "trigger.inert = true");
    assert_eq!(order(&page), ["before", "after", "parent", "submenu", "leaf", "tail"]);
}

#[test]
fn tab_traverses_shadow_focus_scopes_in_both_directions() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
      <input id=before>
      <div id=host>
        <template shadowrootmode=open>
          <input id=inner tabindex=2>
          <slot name=main tabindex=1></slot>
        </template>
        <input id=unassigned>
        <input id=slotted2 slot=main tabindex=2>
        <input id=slotted1 slot=main tabindex=1>
      </div>
      <input id=after>
    "#);
    assert_eq!(order(&page), ["before", "slotted1", "slotted2", "inner", "after"]);
    let before = page.doc.element_by_id("before").unwrap();
    let slotted1 = page.doc.element_by_id("slotted1").unwrap();
    engine.focus_element(&mut page, Some(before));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers::default());
    assert_eq!(page.state.focused, Some(slotted1));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers { shift: true, ..Modifiers::default() });
    assert_eq!(page.state.focused, Some(before));
}

#[test]
fn focusing_body_without_tabindex_preserves_current_keyboard_position() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, "<!doctype html><input id=a><input id=b>");
    let first = page.doc.element_by_id("a").unwrap();
    let second = page.doc.element_by_id("b").unwrap();
    let body = page.doc.body().unwrap();
    engine.focus_element(&mut page, Some(first));
    engine.eval_in_page(&mut page, "document.body.focus()");
    assert_eq!(page.state.focused, Some(first));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers::default());
    assert_eq!(page.state.focused, Some(second));

    engine.eval_in_page(&mut page, "document.body.tabIndex = -1; document.body.focus()");
    assert_eq!(page.state.focused, Some(body));
    engine.eval_in_page(&mut page, "document.documentElement.focus()");
    assert_eq!(page.state.focused, None);
}

#[test]
fn tab_starts_at_a_non_focusable_pointer_target() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <button id=before>Before</button>
        <div id=start style="width:200px;height:80px">Pick this area</div>
        <button id=after>After</button>
    "#);
    let start = page.doc.element_by_id("start").unwrap();
    let rect = page.client_rect_of(start).unwrap();
    for (shift, next) in [(false, "after"), (true, "before")] {
        let press = engine.click_at(&mut page, rect.x + 5.0, rect.y + 5.0, Modifiers::default());
        assert_eq!(press.target, Some(start));
        assert_eq!(page.state.focused, None);
        engine.key_input(&mut page, "Tab", "Tab", true, Modifiers { shift, ..Modifiers::default() });
        assert_eq!(page.state.focused, page.doc.element_by_id(next));
    }
}

#[test]
fn script_label_focus_respects_the_label_and_control_focusability() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <label id=outside for=control>Outside the modal</label>
        <dialog id=modal><input id=first><input id=control>
          <label id=inside for=control tabindex=-1>Focusable label</label>
        </dialog>
    "#);
    let result = engine.eval_in_page(&mut page, r#"(() => {
        const modal = document.querySelector('#modal');
        const outside = document.querySelector('#outside'), inside = document.querySelector('#inside');
        const first = document.querySelector('#first'), control = document.querySelector('#control');
        const results = [];
        const recordFocus = () => results.push(document.activeElement.id);
        modal.showModal();
        inside.focus();
        recordFocus();
        inside.style.display = 'none';
        inside.focus();
        recordFocus();
        first.focus();
        outside.focus();
        recordFocus();
        first.focus();
        control.disabled = true;
        outside.focus();
        recordFocus();
        control.disabled = false;
        control.inert = true;
        outside.focus();
        recordFocus();
        control.inert = false;
        control.style.visibility = 'hidden';
        outside.focus();
        recordFocus();
        control.style.visibility = 'visible';
        outside.remove();
        outside.focus();
        recordFocus();
        return results.join('|');
    })()"#);
    assert_eq!(result.trim_matches(|c| c == '\'' || c == '"'), "inside|control|control|first|first|first|first");
}

#[test]
fn default_details_summary_renders_and_activates_without_becoming_a_dom_child() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <button id=before>Before</button>
        <details id=disclosure style="line-height:20px;padding:10px">
          <button id=content>Content</button>
        </details>
        <button id=after>After</button>
    "#);
    let details = page.doc.element_by_id("disclosure").unwrap();
    let before = page.doc.element_by_id("before").unwrap();
    let content = page.doc.element_by_id("content").unwrap();
    let after = page.doc.element_by_id("after").unwrap();
    let mods = Modifiers::default();
    assert_eq!(order(&page), ["before", "disclosure", "after"]);
    assert!(page.client_rect_of(details).unwrap().h >= 40.0);
    assert_eq!(engine.eval_in_page(&mut page, r#"
        document.querySelector('#before').focus();
        const disclosure = document.querySelector('#disclosure');
        disclosure.focus();
        disclosure.click();
        document.activeElement.id === 'before' && disclosure.tabIndex === -1
            && !disclosure.querySelector('summary') && !disclosure.open
    "#), "true");

    engine.key_input(&mut page, "Tab", "Tab", true, mods);
    assert_eq!(page.state.focused, Some(details));
    engine.eval_in_page(&mut page, "disclosure.addEventListener('keydown', e => e.preventDefault(), { once: true })");
    engine.key_input(&mut page, "Enter", "Enter", true, mods);
    assert!(page.doc.attr(details, "open").is_none());
    engine.key_input(&mut page, "Enter", "Enter", true, mods);
    assert!(page.doc.attr(details, "open").is_some());
    engine.key_input(&mut page, "Tab", "Tab", true, mods);
    assert_eq!(page.state.focused, Some(content));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers { shift: true, ..mods });
    assert_eq!(page.state.focused, Some(details));
    engine.key_input(&mut page, " ", "Space", true, mods);
    assert!(page.doc.attr(details, "open").is_some());
    engine.key_input(&mut page, " ", "Space", false, mods);
    assert!(page.doc.attr(details, "open").is_none());
    engine.key_input(&mut page, "Tab", "Tab", true, mods);
    assert_eq!(page.state.focused, Some(after));

    let rect = page.client_rect_of(details).unwrap();
    engine.click_at(&mut page, rect.x + 3.0, rect.y + 3.0, mods);
    assert!(page.doc.attr(details, "open").is_none());
    assert_ne!(page.state.focused, Some(details));
    engine.eval_in_page(&mut page, "disclosure.addEventListener('click', e => e.preventDefault(), { once: true })");
    engine.click_at(&mut page, rect.x + 16.0, rect.y + 16.0, mods);
    assert_eq!(page.state.focused, Some(details));
    assert!(page.doc.attr(details, "open").is_none());
    engine.click_at(&mut page, rect.x + 16.0, rect.y + 16.0, mods);
    assert!(page.doc.attr(details, "open").is_some());
    let content_rect = page.client_rect_of(content).unwrap();
    engine.click_at(&mut page, content_rect.x + 3.0, content_rect.y + 3.0, mods);
    assert!(page.doc.attr(details, "open").is_some());
    assert_eq!(page.state.focused, Some(content));

    engine.eval_in_page(&mut page, r#"
        disclosure.open = false;
        const authorSummary = document.createElement('summary');
        authorSummary.id = 'authored';
        authorSummary.textContent = 'Label';
        disclosure.prepend(authorSummary);
    "#);
    engine.focus_element(&mut page, Some(before));
    engine.key_input(&mut page, "Tab", "Tab", true, mods);
    assert_eq!(page.state.focused, page.doc.element_by_id("authored"));
    engine.key_input(&mut page, "Enter", "Enter", true, mods);
    assert!(page.doc.attr(details, "open").is_some());
}

#[test]
fn tab_uses_tree_order_from_focus_outside_the_sequential_order() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
      <button id=before>Before</button>
      <div id=host><template shadowrootmode=open>
        <span id=first tabindex=-1>First</span>
        <button id=middle>Middle</button>
        <span id=last tabindex=-1>Last</span>
      </template></div>
      <div id=sorted><template shadowrootmode=open>
        <button id=usual>Usual</button><button id=priority tabindex=1>Priority</button>
      </template></div>
      <div id=excluded tabindex=-1><template shadowrootmode=open>
        <input id=one tabindex=2><input id=two tabindex=1>
      </template></div>
      <button id=after>After</button>
    "#);
    let find_shadow = |page: &Page, host, id| {
        let host = page.doc.element_by_id(host).unwrap();
        page.doc.descendants(page.doc.shadow_root(host).unwrap()).find(|&node| page.doc.attr(node, "id") == Some(id)).unwrap()
    };
    let before = page.doc.element_by_id("before").unwrap();
    let after = page.doc.element_by_id("after").unwrap();
    let first = find_shadow(&page, "host", "first");
    let last = find_shadow(&page, "host", "last");
    let usual = find_shadow(&page, "sorted", "usual");
    let priority = find_shadow(&page, "sorted", "priority");
    let one = find_shadow(&page, "excluded", "one");
    let two = find_shadow(&page, "excluded", "two");
    assert_eq!(order(&page), ["before", "middle", "priority", "usual", "after"]);
    engine.focus_element(&mut page, Some(last));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers::default());
    assert_eq!(page.state.focused, Some(priority));
    assert_eq!(page.next_sequential_focus(Some(usual), true), Some(after));
    assert_eq!(page.next_sequential_focus(Some(first), false), Some(before));
    assert_eq!(page.next_sequential_focus(Some(one), true), Some(two));
    assert_eq!(page.next_sequential_focus(Some(one), false), Some(usual));
    assert_eq!(page.next_sequential_focus(Some(two), false), Some(one));
    assert_eq!(page.next_sequential_focus(Some(two), true), Some(after));
}

#[test]
fn pointer_focus_follows_shadow_delegates_and_slotted_ancestors() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
      <div id=host><template shadowrootmode=open shadowrootdelegatesfocus>
        <div id=spacer style=height:80px>Spacer</div>
        <button style=display:none>Hidden</button>
        <div><template shadowrootmode=open shadowrootdelegatesfocus><button id=delegate>Delegate</button></template></div>
        <button id=alternate>Alternate</button>
      </template></div>
      <div id=editor><template shadowrootmode=open>
        <div id=receiver tabindex=0><slot></slot></div>
      </template><div id=slotted>Slotted text</div></div>
    "#);
    let shadow_node = |page: &Page, id| {
        page.doc.shadow_including_descendants(rabbithole_engine::dom::Document::ROOT).into_iter()
            .find(|&node| page.doc.attr(node, "id") == Some(id)).unwrap()
    };
    let click = |engine: &Engine, page: &mut Page, node| {
        let rect = page.client_rect_of(node).unwrap();
        let x = rect.x + rect.w / 2.;
        let y = rect.y + rect.h / 2.;
        engine.pointer_down(page, x, y, 0, Modifiers::default());
        engine.pointer_up(page, x, y, 0, Modifiers::default());
    };
    let spacer = shadow_node(&page, "spacer");
    let delegate = shadow_node(&page, "delegate");
    let alternate = shadow_node(&page, "alternate");
    let receiver = shadow_node(&page, "receiver");
    let slotted = page.doc.element_by_id("slotted").unwrap();
    let editor = page.doc.element_by_id("editor").unwrap();
    click(&engine, &mut page, spacer);
    assert_eq!(page.state.focused, Some(delegate));
    engine.focus_element(&mut page, Some(alternate));
    click(&engine, &mut page, spacer);
    assert_eq!(page.state.focused, Some(alternate));
    click(&engine, &mut page, slotted);
    assert_eq!(page.state.focused, Some(receiver));
    engine.eval_in_page(&mut page, "document.getElementById('editor').contentEditable = 'true'");
    click(&engine, &mut page, slotted);
    assert_eq!(page.state.focused, Some(editor));
}

#[test]
fn reading_flow_orders_slotted_items_with_shadow_focus_and_local_tabindex() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
      <button id=before>Before</button>
      <div id=host style="display:grid;reading-flow:grid-order">
        <template shadowrootmode=open shadowrootdelegatesfocus>
          <slot></slot>
          <button id=second style="order:2">Second</button>
        </template>
        <div id=wrapper tabindex=0 style="display:contents">
          <div id=third tabindex=0 style="order:3">
            <button id=local2 tabindex=2>Local 2</button>
            <button id=local1 tabindex=1>Local 1</button>
          </div>
          <button id=first tabindex=7 style="order:1">First</button>
        </div>
      </div>
      <button id=after>After</button>
    "#);
    assert_eq!(order(&page), ["before", "wrapper", "first", "second", "third", "local1", "local2", "after"]);
    let first = page.doc.element_by_id("first").unwrap();
    engine.focus_element(&mut page, Some(first));
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers::default());
    let active = engine.eval_in_page(&mut page, r#"document.activeElement.id + '/' + document.getElementById('host').shadowRoot.activeElement.id"#);
    assert_eq!(active, "'host/second'");
    engine.key_input(&mut page, "Tab", "Tab", true, Modifiers { shift: true, ..Modifiers::default() });
    assert_eq!(page.state.focused, Some(first));
}

#[test]
fn reading_flow_applies_cascaded_reading_order_and_preserves_ordinary_css_order() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
      <div id=source style="display:flex;reading-flow:source-order">
        <button id=a style="order:-5">A</button>
        <button id=b style="reading-order:-2">B</button>
      </div>
      <div style="display:flex;flex-flow:row-reverse wrap-reverse;reading-flow:flex-flow">
        <button id=c>C</button>
        <button id=d style="order:-1">D</button>
        <button id=e style="reading-order:-1">E</button>
      </div>
      <div style="display:grid;reading-flow:grid-order">
        <button id=f style="order:-10;position:absolute">F</button>
        <button id=g style="order:1">G</button>
      </div>
    "#);
    assert_eq!(order(&page), ["b", "a", "e", "d", "c", "g", "f"]);
    let css = engine.eval_in_page(&mut page, r#"
        CSS.supports('reading-flow', 'source-order') &&
        CSS.supports('reading-order', 'calc(2 + 3)') &&
        !CSS.supports('reading-order', '1.2') &&
        !CSS.supports('reading-flow', 'source-order normal') &&
        getComputedStyle(document.getElementById('source')).readingFlow === 'source-order' &&
        getComputedStyle(document.getElementById('b')).readingOrder === '-2'
    "#);
    assert_eq!(css, "true");
    engine.eval_in_page(&mut page, "document.getElementById('a').style.setProperty('reading-order', '-3')");
    engine.restyle(&mut page);
    assert_eq!(order(&page), ["a", "b", "e", "d", "c", "g", "f"]);
}

#[test]
fn rendered_focus_fixup_waits_for_script_and_keeps_focus_set_by_blur() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <style>#host:focus { display:none }</style>
        <div id=host></div><input id=after>
    "#);
    engine.eval_in_page(&mut page, r#"
        var host = document.getElementById('host'), after = document.getElementById('after');
        var root = host.attachShadow({mode: 'closed', delegatesFocus: true});
        var input = root.appendChild(document.createElement('input'));
        var blurCount = 0, blurState = false;
    "#);
    let intermediate = engine.eval_in_page(&mut page, r#"
        input.focus({preventScroll: true});
        const hiddenWhileFocused = getComputedStyle(host).display === 'none' &&
            document.activeElement === host && root.activeElement === input;
        input.addEventListener('blur', () => {
            ++blurCount;
            blurState = getComputedStyle(host).display === 'block' &&
                document.activeElement === document.body && root.activeElement === null;
            after.focus({preventScroll: true});
        });
        hiddenWhileFocused
    "#);
    assert_eq!(intermediate, "true");
    assert_eq!(page.next_script_due(), Some(0.0));
    engine.tick(&mut page);
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, r#"
        blurCount === 1 && blurState && document.activeElement === after && root.activeElement === null
    "#), "true");
}

#[test]
fn rendered_focus_fixup_rechecks_an_ordinary_controls_ancestor_after_script() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, r#"<!doctype html>
        <section id=wrapper><input id=field style="width:0;height:0;padding:0;border:0"></section>
    "#);
    let intermediate = engine.eval_in_page(&mut page, r#"
        var wrapper = document.getElementById('wrapper'), field = document.getElementById('field');
        var blurCount = 0;
        field.focus({preventScroll: true});
        field.addEventListener('blur', () => blurCount++);
        wrapper.style.display = 'none';
        const hiddenWhileFocused = getComputedStyle(wrapper).display === 'none' && document.activeElement === field;
        wrapper.style.display = 'block';
        hiddenWhileFocused
    "#);
    assert_eq!(intermediate, "true");
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "blurCount === 0 && document.activeElement === field"), "true");
    engine.eval_in_page(&mut page, "wrapper.style.display = 'none'");
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "blurCount === 1 && document.activeElement === document.body"), "true");
}

#[test]
fn detached_shadow_hosts_clear_focus_but_state_preserving_moves_keep_it() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = load(&mut engine, "<!doctype html><main></main>");
    let result = engine.eval_in_page(&mut page, r#"
        const destination = document.querySelector('main');
        const results = [];
        for (const mode of ['open', 'closed']) {
            const host = document.createElement('div');
            const root = host.attachShadow({mode});
            const field = document.createElement('input');
            root.append(field);
            document.body.append(host);
            field.focus();
            results.push(root.activeElement === field && document.activeElement === host);
            destination.moveBefore(host, null);
            results.push(root.activeElement === field && document.activeElement === host);
            host.remove();
            results.push(root.activeElement === null && document.activeElement === document.body);
            document.body.append(host);
            results.push(root.activeElement === null && document.activeElement === document.body);
        }
        results.every(Boolean)
    "#);
    assert_eq!(result, "true");
    assert!(page.state.focused.is_none());
}
