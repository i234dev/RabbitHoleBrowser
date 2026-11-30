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
