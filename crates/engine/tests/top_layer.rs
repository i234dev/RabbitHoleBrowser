//! The top layer: `dialog.showModal()` paints the dialog above everything
//! (positioned elements with any z-index included) over its `::backdrop`,
//! which takes the clicks outside the dialog; Escape cancels it.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn rgb(c: &Canvas, x: u32, y: u32) -> (u8, u8, u8) {
    let p = c.data[(y * c.width + x) as usize];
    (((p >> 16) & 0xff) as u8, ((p >> 8) & 0xff) as u8, (p & 0xff) as u8)
}

fn render(e: &Engine, page: &mut Page) -> Canvas {
    e.tick(page);
    let mut c = Canvas::new(800, 600);
    e.render(page, &mut c, 0.0, 0.0);
    c
}

#[test]
fn modal_dialog_is_painted_above_everything_over_its_backdrop() {
    let mut e = engine();
    let url = Url::parse("https://example.test/").unwrap();
    let mut page = e.load_html(
        r#"<!doctype html><style>
        body { margin: 0 }
        #overlay { position: fixed; inset: 0; z-index: 50; background: rgb(255, 0, 0) }
        #d { width: 200px; height: 100px; padding: 0; border: 0; background: rgb(0, 255, 0) }
        #d::backdrop { background: rgb(0, 0, 255) }
        </style>
        <div id="overlay"></div>
        <dialog id="d"><p>hello</p></dialog>
        <script>
        window.log = [];
        var d = document.getElementById('d');
        d.addEventListener('cancel', function () { log.push('cancel'); });
        d.addEventListener('close', function () { log.push('close'); });
        </script>"#,
        url,
        Viewport { width: 800.0, height: 600.0 },
    );
    let c = render(&e, &mut page);
    assert_eq!(rgb(&c, 400, 300), (255, 0, 0), "closed dialog: the overlay shows");
    assert_eq!(eval(&e, &mut page, "d.showModal(); [d.open, d.matches(':modal'), document.querySelectorAll(':modal').length].join()"), "true,true,1");
    let c = render(&e, &mut page);
    // Centered in the viewport, above the z-index 50 overlay.
    assert_eq!(rgb(&c, 400, 300), (0, 255, 0));
    assert_eq!(rgb(&c, 10, 10), (0, 0, 255), "::backdrop covers the page");
    let dialog = page.doc.element_by_id("d").unwrap();
    assert_eq!(page.node_at_viewport(10.0, 10.0), Some(dialog), "clicks on the backdrop target the dialog");
    // showModal() on an open modal dialog is a no-op; on a non-modal open
    // one it throws.
    assert_eq!(eval(&e, &mut page, "d.showModal(); document.querySelectorAll(':modal').length"), "1");
    // Escape: cancel, then close.
    assert!(e.cancel_modal(&mut page).is_some());
    assert_eq!(eval(&e, &mut page, "[d.open, d.matches(':modal'), log.join('+')].join()"), "false,false,cancel");
    let c = render(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join('+')"), "cancel+close");
    assert_eq!(rgb(&c, 10, 10), (255, 0, 0));
    assert!(e.cancel_modal(&mut page).is_none());
    assert_eq!(eval(&e, &mut page, "d.show(); var r; try { d.showModal(); r = 'no'; } catch (x) { r = x.name; } d.close(); r"), "InvalidStateError");
}

#[test]
fn dialog_cancel_is_non_reentrant_and_close_is_queued() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=dialog></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        var dialog = document.getElementById('dialog'), log = [];
        dialog.onbeforetoggle = event => log.push(event.newState + ':' + event.cancelable);
        dialog.oncancel = event => {
            log.push('cancel:' + event.isTrusted);
            dialog.requestClose('nested');
            event.preventDefault();
        };
        dialog.onclose = event => log.push('close:' + event.isTrusted);
        const closedBy = dialog.closedBy;
        dialog.showModal();
        dialog.requestClose('blocked');
        const canceled = [dialog.open, dialog.closedBy, dialog.returnValue].join(':');
        dialog.oncancel = null;
        dialog.requestClose('accepted');
        [closedBy, canceled, dialog.open, dialog.returnValue, log.join(',')].join('|')
    "#), "none|true:closerequest:|false|accepted|open:true,cancel:true,closed:false");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "log.join(',')"), "open:true,cancel:true,closed:false,close:true");
}

#[test]
fn modal_focus_stays_inside_and_returns_after_closing() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><button id=invoker>Open</button><button id=background>Other</button>\
         <div inert><dialog id=modal><input autofocus disabled><button id=first autofocus>First</button>\
         <button id=second>Second</button></dialog></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        var invoker = document.getElementById('invoker'), modal = document.getElementById('modal');
        var background = document.getElementById('background');
        invoker.focus();
        modal.showModal();
        background.focus();
        document.activeElement.id
    "#), "first");
    engine.key_input(&mut page, "Tab", "Tab", true, Default::default());
    assert_eq!(eval(&engine, &mut page, "document.activeElement.id"), "second");
    engine.key_input(&mut page, "Tab", "Tab", true, Default::default());
    assert_eq!(eval(&engine, &mut page, "document.activeElement.id"), "first");
    assert_eq!(eval(&engine, &mut page, "modal.close(); document.activeElement.id"), "invoker");
    assert_eq!(eval(&engine, &mut page, "invoker.inert = true; document.activeElement.localName"), "body");
}

#[test]
fn script_focus_scrolls_but_dialog_focus_restoration_does_not() {
    let mut engine = engine();
    for show in ["show", "showModal"] {
        let mut page = engine.load_html(
            r#"<!doctype html>
            <button id=offscreen style="position:absolute;top:610px">Outside the viewport</button>
            <dialog id=dialog><button>Inside the dialog</button></dialog>"#,
            Url::parse("https://example.test/").unwrap(),
            Viewport { width: 800.0, height: 600.0 },
        );
        assert_eq!(eval(&engine, &mut page, r#"
            const button = document.getElementById('offscreen');
            const dialog = document.getElementById('dialog');
            let scrollEvents = 0;
            document.addEventListener('scroll', () => scrollEvents++);
            button.focus({preventScroll: true});
            [document.activeElement === button, scrollY, scrollEvents].join('|');
        "#), "true|0|0");
        engine.tick(&mut page);
        assert_eq!(eval(&engine, &mut page, r#"
            button.blur();
            button.focus();
            [document.activeElement === button, scrollY > 0, scrollEvents].join('|');
        "#), "true|true|0");
        engine.tick(&mut page);
        assert_eq!(eval(&engine, &mut page, "scrollEvents"), "1");
        assert_eq!(eval(&engine, &mut page, &format!(r#"
            dialog.{show}();
            scrollTo(0, 0);
            dialog.close();
            [document.activeElement === button, scrollY].join('|');
        "#)), "true|0", "{show}");
    }
}

#[test]
fn close_watchers_and_modeless_dialogs_are_ordered_for_escape() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=modeless closedby=closerequest></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, r#"
        var closedWatchers = 0;
        modeless.show();
        var watcher = new CloseWatcher();
        watcher.onclose = () => { closedWatchers++; };
    "#);
    engine.key_input(&mut page, "Escape", "Escape", true, Default::default());
    assert_eq!(eval(&engine, &mut page, "[modeless.open, closedWatchers].join('|')"), "true|1");
    engine.key_input(&mut page, "Escape", "Escape", true, Default::default());
    assert_eq!(eval(&engine, &mut page, "[modeless.open, closedWatchers].join('|')"), "false|1");
}

#[test]
fn a_page_keeps_open_what_the_user_closes_once_for_each_press() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=d></dialog><dialog id=held closedby=none></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert!(!engine.has_close_target(&page));
    eval(&engine, &mut page, "var log = []; d.oncancel = e => { log.push(e.cancelable); e.preventDefault() }; d.showModal()");
    assert!(engine.has_close_target(&page));
    assert!(engine.cancel_modal(&mut page).is_some());
    assert_eq!(eval(&engine, &mut page, "d.open + '|' + log.splice(0)"), "false|false", "nobody touched the page");
    eval(&engine, &mut page, "d.showModal()");
    engine.key_input(&mut page, "a", "KeyA", true, Default::default());
    assert!(engine.cancel_modal(&mut page).is_some());
    assert_eq!(eval(&engine, &mut page, "d.open + '|' + log.splice(0)"), "true|true");
    assert!(engine.cancel_modal(&mut page).is_some());
    assert_eq!(eval(&engine, &mut page, "d.open + '|' + log.splice(0)"), "false|false", "the second time in a row");
    // A script that asks is no user.
    assert_eq!(eval(&engine, &mut page, "d.showModal(); d.requestClose(); const kept = d.open; d.close(); kept + '|' + log.splice(0)"), "true|true");

    eval(&engine, &mut page, "var w = new CloseWatcher(); w.oncancel = e => { log.push(e.cancelable); e.preventDefault() }; w.onclose = () => log.push('close')");
    assert!(engine.has_close_target(&page));
    engine.cancel_modal(&mut page);
    assert_eq!(eval(&engine, &mut page, "log.splice(0).join()"), "false,close");
    assert!(!engine.has_close_target(&page));
    // What the user cannot close does not take Back.
    eval(&engine, &mut page, "held.showModal()");
    assert!(!engine.has_close_target(&page));
}

#[test]
fn modal_light_dismiss_requires_press_and_release_outside() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=modal closedby=any style='width:200px;height:100px'>Dialog</dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, "modal.showModal()");
    render(&engine, &mut page);
    engine.pointer_down(&mut page, 400.0, 300.0, 0, Default::default());
    engine.pointer_up(&mut page, 4.0, 6.0, 0, Default::default());
    assert_eq!(eval(&engine, &mut page, "modal.open"), "true");

    engine.click_at(&mut page, 4.0, 6.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "modal.open"), "false");
}

#[test]
fn popover_activation_shares_state_with_selectors_paint_and_hit_testing() {
    let mut e = engine();
    let mut page = e.load_html(
        r#"<!doctype html><style>
          body { margin: 0 }
          #under { position:fixed; inset:0; z-index:50; background:red }
          #panel { width:100px; height:60px; border:0; padding:0; background:lime }
        </style><div id=under></div><button id=show type=button></button>
        <div popover id=panel><span>Menu</span></div><svg><rect id=graphic popover /></svg>"#,
        Url::parse("http://localhost/").unwrap(),
        Viewport { width:800.0, height:600.0 },
    );
    assert_eq!(eval(&e, &mut page, r#"var changes=[];
        panel.onbeforetoggle = e => changes.push([e.oldState,e.newState,e.source === show,e.cancelable].join('/'));
        show.popoverTargetElement = panel;
        [show.getAttribute('popovertarget'),panel.popover,getComputedStyle(panel).display,
         getComputedStyle(graphic).display === 'none'].join('|')"#), "|auto|none|false");
    let button = page.doc.element_by_id("show").unwrap();
    e.click_element(&mut page, button, None, Default::default());
    assert_eq!(eval(&e, &mut page, "[panel.matches(':popover-open'),panel.matches(':modal'),changes.join()].join('|')"),
        "true|false|closed/open/true/true");
    let canvas = render(&e, &mut page);
    assert_eq!(rgb(&canvas, 400, 300), (0, 255, 0));
    assert_eq!(page.node_at_viewport(10.0, 10.0), page.doc.element_by_id("under"));
    assert!(e.cancel_modal(&mut page).is_some());
    assert_eq!(eval(&e, &mut page, r#"
        show.click();
        const opened = panel.matches(':popover-open');
        show.setAttribute('popovertarget','');
        const detached = panel; detached.remove(); document.body.append(detached);
        [opened,panel.matches(':popover-open'),show.popoverTargetElement,changes.join(',')].join('|')"#),
        "true|false||closed/open/true/true,open/closed/false/false,closed/open/true/true");
}

#[test]
fn popover_beforetoggle_can_cancel_and_toggle_events_coalesce() {
    let mut e = engine();
    let mut page = e.load_html(
        "<main popover id=outer><p popover=hint id=inner></p></main><aside popover id=other></aside>",
        Url::parse("http://localhost/").unwrap(), Viewport { width:800.0, height:600.0 },
    );
    assert_eq!(eval(&e, &mut page, r#"var toggles = [];
        outer.addEventListener('beforetoggle', e => e.preventDefault(), {once:true});
        outer.ontoggle = e => toggles.push(e.oldState + '/' + e.newState);
        const canceled = outer.togglePopover(true);
        outer.showPopover(); inner.showPopover();
        const nested = document.querySelectorAll(':popover-open').length;
        other.showPopover();
        [canceled,nested,outer.matches(':popover-open'),inner.matches(':popover-open'),
          other.matches(':popover-open'),toggles.length].join('|')"#), "false|2|false|false|true|0");
    e.tick(&mut page);
    assert_eq!(eval(&e, &mut page, "toggles.join()"), "closed/closed");
}

#[test]
fn details_toggle_events_are_queued_once_for_all_activation_paths() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html>
        <details id=scripted><summary>JavaScript</summary></details>
        <details id=authored><summary>Authored</summary></details>
        <details id=generated>Content</details>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const detailEvents = [];
        function watchDetails(element) {
            element.addEventListener('toggle', e => {
                detailEvents.push([e.target.id, e.oldState, e.newState, e.source === null,
                    e instanceof ToggleEvent && e.isTrusted && !e.bubbles && !e.cancelable].join(':'));
            });
        }
        const scriptedDetails = document.querySelector('#scripted');
        const authoredDetails = document.querySelector('#authored');
        const parsedDetails = new DOMParser().parseFromString('<details id=parsed open>', 'text/html').querySelector('details');
        watchDetails(parsedDetails);
        watchDetails(scriptedDetails);
        watchDetails(authoredDetails);
        watchDetails(document.querySelector('#generated'));
        scriptedDetails.open = true;
        scriptedDetails.setAttribute('open', 'same boolean state');
        scriptedDetails.removeAttributeNS(null, 'open');
        authoredDetails.querySelector('summary').click();
        detailEvents.length
    "#), "0");

    let generated = page.doc.element_by_id("generated").unwrap();
    let rect = page.client_rect_of(generated).unwrap();
    engine.click_at(&mut page, rect.x + 4.0, rect.y + 4.0, Default::default());
    assert!(page.doc.attr(generated, "open").is_some());
    assert_eq!(eval(&engine, &mut page, "detailEvents.length"), "0");

    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "detailEvents.join('|')"), concat!(
        "parsed:closed:open:true:true|",
        "scripted:closed:closed:true:true|",
        "authored:closed:open:true:true|",
        "generated:closed:open:true:true",
    ));
    eval(&engine, &mut page, "authoredDetails.open = true; scriptedDetails.open = false;");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "detailEvents.length"), "4");
}

#[test]
fn named_details_switch_in_the_same_tree_and_notify_implicit_closures() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><main id=group></main><div id=host></div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const group = document.querySelector('#group');
        group.innerHTML = '<details name=group id=first open></details><details name=group id=second open></details>';
        const [first, second] = group.children;
        const shadow = document.querySelector('#host').attachShadow({mode: 'open'});
        shadow.innerHTML = '<details name=group open></details>';
        const isolated = shadow.firstElementChild;
        [first.open, second.open, isolated.open].join('|')
    "#), "true|false|true");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, r#"
        const observed = [];
        const watcher = new MutationObserver(records => observed.push(...records.map(r => [r.target.id, r.oldValue === null].join(':'))));
        watcher.observe(group, { subtree: true, attributes: true, attributeOldValue: true });
        second.open = true;
        const candidate = document.createElement('details');
        candidate.id = 'candidate';
        candidate.name = 'group';
        candidate.open = true;
        watcher.observe(candidate, { attributes: true, attributeOldValue: true });
        group.prepend(candidate);
        [first.open, second.open, isolated.open, candidate.open].join('|')
    "#), "false|true|true|false");
    assert_eq!(eval(&engine, &mut page, "observed.join('|')"), "second:true|first:false|candidate:false");
}

#[test]
fn imperative_popover_options_validate_source_and_no_op_toggles() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><iframe></iframe><div id=panel popover></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel');
        const source = document.querySelector('iframe').contentDocument.body;
        const errors = [];
        for (const attempt of [
            () => panel.showPopover(false),
            () => panel.showPopover({source: null}),
            () => panel.togglePopover({source: Object.create(HTMLElement.prototype)}),
        ]) {
            try { attempt(); } catch (error) { errors.push(error.name); }
        }
        panel.showPopover({source});
        const shownFromFrame = panel.matches(':popover-open');
        panel.addEventListener('beforetoggle', event => { errors.push(String(event.source)); }, {once: true});
        const toggledOff = panel.togglePopover({force: false, source});
        const toggledOn = panel.togglePopover(null);
        panel.remove();
        try { panel.togglePopover(false); } catch (error) { errors.push(error.name); }
        [errors.join(','), shownFromFrame, toggledOff, toggledOn].join('|');
    "#), "TypeError,TypeError,TypeError,null,InvalidStateError|true|false|true");
}

#[test]
fn popover_transitions_stay_in_their_original_document() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><iframe></iframe><div id=opening popover></div><div id=closing popover></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"(() => {
        const other = document.querySelector('iframe').contentDocument;
        const opening = document.getElementById('opening'), closing = document.getElementById('closing');
        function outcome(action) {
            try { action(); return ''; } catch (error) { return error.name; }
        }
        opening.addEventListener('beforetoggle', () => other.body.append(opening), {once:true});
        const showError = outcome(() => opening.showPopover());
        closing.showPopover();
        closing.addEventListener('beforetoggle', () => {
            other.body.append(closing);
            closing.showPopover();
        }, {once:true});
        const hideError = outcome(() => closing.hidePopover());
        return [showError, opening.ownerDocument === other, opening.matches(':popover-open'),
            hideError, closing.ownerDocument === other, closing.matches(':popover-open')].join('|');
    })()"#), "InvalidStateError|true|false|InvalidStateError|true|true");
    assert_eq!(eval(&engine, &mut page, r#"
        var frame = document.querySelector('iframe'), parentKeydowns = 0;
        document.addEventListener('keydown', () => ++parentKeydowns);
        frame.focus();
        document.activeElement === frame
    "#), "true");
    engine.key_input(&mut page, "Escape", "Escape", true, Default::default());
    assert_eq!(eval(&engine, &mut page, "[frame.contentDocument.querySelector('#closing').matches(':popover-open'), parentKeydowns].join('|')"), "false|0");
}

#[test]
fn invoker_commands_share_activation_and_can_be_canceled() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            body {margin:0} #button {width:160px;height:40px}
            #panel {inset:auto;top:200px;left:200px}
        </style>
        <button id=button commandfor=panel command=TOGGLE-POPOVER>Menu</button>
        <div id=panel popover>Popover</div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const button = document.getElementById('button'), panel = document.getElementById('panel'), states = [];
        panel.addEventListener('command', e => {
            states.push([e instanceof CommandEvent, e.command, e.source === button, e.isTrusted, e.cancelable].join(':'));
            e.preventDefault();
        }, {once: true});
        panel.addEventListener('beforetoggle', e => states.push(e.newState + ':' + (e.source === button)));
        button.click();
        [button.type, button.commandForElement === panel, panel.matches(':popover-open'), states.join(',')].join('|');
    "#), "button|true|false|true:toggle-popover:true:true:true");
    render(&engine, &mut page);
    engine.click_at(&mut page, 25.0, 20.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "panel.matches(':popover-open')"), "true");
    render(&engine, &mut page);
    engine.click_at(&mut page, 25.0, 20.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "[panel.matches(':popover-open'), states.slice(1).join(',')].join('|')"), "false|open:true,closed:true");
}

#[test]
fn enter_activates_popover_command_buttons_when_keydown_and_click_are_allowed() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html>
        <button id=invoker commandfor=panel command=show-popover>Open</button>
        <div id=panel popover>
          <button id=dismiss type=button autofocus commandfor=panel command=hide-popover>Close</button>
        </div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, r#"
        const invoker = document.querySelector('#invoker'), dismiss = document.querySelector('#dismiss');
        const panel = document.querySelector('#panel'), activations = [];
        panel.addEventListener('command', e => activations.push(e.command + ':' + e.source.id));
        invoker.addEventListener('click', e => activations.push('click:' + e.isTrusted));
        invoker.addEventListener('keydown', e => e.preventDefault(), { once: true });
        invoker.addEventListener('click', e => e.preventDefault(), { once: true });
        invoker.focus();
    "#);
    for (state, activations) in [
        ("false|invoker", ""),
        ("false|invoker", "click:true"),
        ("true|dismiss", "click:true,click:true,show-popover:invoker"),
        ("false|invoker", "click:true,click:true,show-popover:invoker,hide-popover:dismiss"),
    ] {
        engine.key_input(&mut page, "Enter", "Enter", true, Default::default());
        engine.key_input(&mut page, "Enter", "Enter", false, Default::default());
        assert_eq!(eval(&engine, &mut page, "[panel.matches(':popover-open'), document.activeElement.id].join('|')"), state);
        assert_eq!(eval(&engine, &mut page, "activations.join(',')"), activations);
    }
}

#[test]
fn dialog_command_sources_retarget_across_shadow_roots() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><div id=host></div><dialog id=panel><button id=dismiss commandfor=panel command=request-close value=accepted>Close</button></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), host = document.getElementById('host'), events = [];
        const root = host.attachShadow({mode:'open'}), button = root.appendChild(document.createElement('button'));
        const dismiss = document.getElementById('dismiss');
        button.commandForElement = panel;
        button.command = 'show-modal';
        panel.addEventListener('command', e => events.push(e.command + ':' + e.source.id));
        panel.addEventListener('beforetoggle', e => events.push(e.newState + ':' + e.source.id));
        button.click();
        const wasModal = panel.matches(':modal');
        panel.addEventListener('cancel', e => e.preventDefault(), {once:true});
        dismiss.click();
        const canceled = panel.open;
        dismiss.click();
        [button.getAttribute('commandfor'), button.commandForElement === panel, wasModal, canceled,
            panel.open, panel.returnValue, events.join(',')].join('|');
    "#), "|true|true|true|false|accepted|show-modal:host,open:host,request-close:dismiss,request-close:dismiss,closed:dismiss");
}

#[test]
fn top_layer_focus_respects_shadow_delegation_and_dialog_tab_order() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><button id=prior>Prior</button><dialog id=panel><div id=first></div>\
         <button tabindex=-1>Pointer only</button><button id=keyboard>Keyboard</button>\
         <div id=delegate autofocus></div></dialog><dialog id=menu popover><button id=option>Option</button></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), first = document.getElementById('first');
        const host = document.getElementById('delegate'), prior = document.getElementById('prior');
        const menu = document.getElementById('menu');
        first.attachShadow({mode: 'open'}).innerHTML = '<button autofocus>Unrelated scope</button>';
        host.attachShadow({mode: 'open', delegatesFocus: true}).innerHTML = '<button id=inside>Delegated</button>';
        prior.focus();
        panel.showModal();
        const delegated = [document.activeElement.id, host.shadowRoot.activeElement.id].join(',');
        panel.close();
        host.removeAttribute('autofocus');
        panel.show();
        const sequential = document.activeElement.id;
        panel.close();
        menu.showPopover();
        const popover = document.activeElement.id;
        menu.hidePopover();
        [delegated, sequential, popover, document.activeElement.id].join('|');
    "#), "delegate,inside|keyboard|option|prior");
}

#[test]
fn popover_hidden_during_autofocus_keeps_both_toggle_events() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><div id=panel popover><input id=control autofocus></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), events = [];
        panel.addEventListener('toggle', e => events.push(e.oldState + ':' + e.newState));
        document.getElementById('control').addEventListener('focus', () => panel.removeAttribute('popover'), {once: true});
        panel.showPopover();
        [panel.hasAttribute('popover'), panel.matches(':popover-open')].join('|');
    "#), "false|false");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "events.join(',')"), "open:closed,closed:open");
}

#[test]
fn removing_a_popover_closes_its_external_stack_children_silently() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><div id=holder><div id=outer popover><button id=trigger>Open</button></div></div>
        <div id=child popover><button id=hintTrigger>Show hint</button></div>
        <div id=hint popover=hint></div><div id=manual popover=manual></div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        var holder = document.querySelector('#holder'), outerPanel = document.querySelector('#outer');
        var childPanel = document.querySelector('#child'), hintPanel = document.querySelector('#hint');
        var manualPanel = document.querySelector('#manual'), removalEvents = [];
        var popovers = [outerPanel, childPanel, hintPanel, manualPanel];
        var states = () => popovers.map(p => p.matches(':popover-open')).join();
        outerPanel.showPopover();
        childPanel.showPopover({source: document.querySelector('#trigger')});
        hintPanel.showPopover({source: document.querySelector('#hintTrigger')});
        manualPanel.showPopover();
        document.body.moveBefore(holder, null);
        states()
    "#), "true,true,true,true");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, r#"
        for (const panel of popovers) {
            for (const name of ['beforetoggle', 'toggle']) {
                panel.addEventListener(name, e => removalEvents.push(e.newState));
            }
        }
        holder.remove();
        states()
    "#), "false,false,false,true");
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "removalEvents.length"), "0");
    assert_eq!(eval(&engine, &mut page, r#"
        document.body.append(holder);
        outerPanel.showPopover();
        hintPanel.showPopover();
        outerPanel.remove();
        states()
    "#), "false,false,true,true");
}

#[test]
fn a_label_without_a_control_can_activate_its_popover_button() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            label {display:block;width:120px;height:24px}
        </style>
        <button id=invoker popovertarget=panel>
            <label id=plain>Open menu</label>
            <label id=associated for=check>Toggle checkbox</label>
        </button>
        <input id=check type=checkbox><div id=panel popover>Popover</div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, r#"
        var plain = document.querySelector('#plain'), panel = document.querySelector('#panel');
        var clickedLabels = [];
        document.querySelector('#invoker').addEventListener('click', e => clickedLabels.push(e.target.id));
        plain.addEventListener('click', e => e.preventDefault(), {once:true});
    "#);
    let click = |engine: &Engine, page: &mut Page, id: &str| {
        let node = page.doc.element_by_id(id).unwrap();
        let r = page.client_rect_of(node).unwrap();
        let result = engine.click_at(page, r.x + r.w / 2.0, r.y + r.h / 2.0, Default::default());
        assert_eq!(result.clicked, Some(node));
    };
    click(&engine, &mut page, "plain");
    assert_eq!(eval(&engine, &mut page, "panel.matches(':popover-open')"), "false");
    click(&engine, &mut page, "plain");
    assert_eq!(eval(&engine, &mut page, "[panel.matches(':popover-open'), clickedLabels.join(':')].join()"), "true,plain:plain");
    eval(&engine, &mut page, "panel.hidePopover()");
    click(&engine, &mut page, "associated");
    assert_eq!(eval(&engine, &mut page, "[panel.matches(':popover-open'), document.querySelector('#check').checked].join()"), "false,true");
}

#[test]
fn clicking_inside_a_nested_popover_does_not_reactivate_its_outer_button() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            #panel {inset:auto;top:100px;left:100px}
            #content {display:block;width:70px;height:32px}
        </style>
        <button id=outer popovertarget=panel>Show
          <div id=panel popover><span id=content>Popover</span></div>
        </button>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        var invoker = document.querySelector('#outer'), nestedPanel = document.querySelector('#panel');
        var contents = document.querySelector('#content'), seenClicks = [];
        invoker.addEventListener('click', e => seenClicks.push(e.target.id));
        invoker.click();
        const opened = nestedPanel.matches(':popover-open');
        nestedPanel.click();
        const afterPanelClick = nestedPanel.matches(':popover-open');
        contents.click();
        [opened, afterPanelClick, nestedPanel.matches(':popover-open'), seenClicks.join(':')].join('|')
    "#), "true|true|true|outer:panel:content");
    render(&engine, &mut page);
    let contents = page.doc.element_by_id("content").unwrap();
    let rect = page.client_rect_of(contents).unwrap();
    let click = engine.click_at(&mut page, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, Default::default());
    assert_eq!(click.clicked, Some(contents));
    assert_eq!(eval(&engine, &mut page, "[nestedPanel.matches(':popover-open'), seenClicks.at(-1)].join()"), "true,content");
    assert_eq!(eval(&engine, &mut page, r#"
        const inner = nestedPanel.appendChild(document.createElement('button'));
        inner.popoverTargetElement = nestedPanel;
        inner.click();
        nestedPanel.matches(':popover-open')
    "#), "false");
}

#[test]
fn popover_backdrop_lets_pointer_releases_reach_a_disabled_invoker() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            body {margin:0}
            button {width:160px;height:40px}
            #panel::backdrop {pointer-events:auto!important}
        </style>
        <button id=invoker command=toggle-popover commandfor=panel disabled>Menu</button>
        <div id=panel popover>Popover</div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, r#"
        var invoker = document.querySelector('#invoker'), panel = document.querySelector('#panel');
        var popoverCloseCount = 0, activations = 0;
        panel.addEventListener('beforetoggle', e => { if (e.newState === 'closed') popoverCloseCount++; });
        panel.addEventListener('command', () => activations++);
        invoker.addEventListener('click', () => activations++);
        panel.showPopover();
    "#);
    render(&engine, &mut page);
    assert_eq!(page.node_at_viewport(30.0, 20.0), page.doc.element_by_id("invoker"));
    engine.pointer_down(&mut page, 30.0, 20.0, 0, Default::default());
    assert_eq!(eval(&engine, &mut page, "panel.matches(':popover-open')"), "true");
    engine.pointer_up(&mut page, 30.0, 20.0, 0, Default::default());
    assert_eq!(eval(&engine, &mut page, "[panel.matches(':popover-open'),popoverCloseCount,activations].join()"), "false,1,0");
}

#[test]
fn removing_a_modal_ancestor_drops_modal_state_but_preserves_the_open_attribute() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><main id=container><dialog id=panel>Dialog</dialog></main>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let result = eval(&engine, &mut page, r#"
        const container = document.getElementById('container');
        const panel = document.getElementById('panel');
        panel.showModal();
        const before = panel.matches(':modal');
        container.remove();
        const detached = !panel.matches(':modal') && panel.open;
        document.body.append(container);
        [before, detached, panel.open, panel.matches(':modal'), getComputedStyle(panel).position].join(',');
    "#);
    assert_eq!(result, "true,true,true,false,absolute");
}

#[test]
fn a_dialog_shown_as_popover_accepts_script_focus_without_tabindex() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><button id=prior>Outside</button><dialog id=panel popover><button id=inside>Inside</button></dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let result = eval(&engine, &mut page, r#"
        const prior = document.getElementById('prior');
        const panel = document.getElementById('panel');
        const focusId = () => document.activeElement?.id;
        prior.focus();
        panel.showPopover();
        const initial = focusId();
        panel.focus();
        const direct = focusId();
        panel.hidePopover();
        const restored = focusId();
        panel.focus();
        [initial, direct, restored, focusId()].join(',');
    "#);
    assert_eq!(result, "inside,panel,prior,prior");
}

#[test]
fn computed_overlay_follows_the_top_layer_and_ignores_author_values() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><style>dialog::backdrop { display: contents }</style><dialog id=panel style='overlay:auto!important'>Dialog</dialog>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let result = eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel');
        const style = getComputedStyle(panel);
        const backdrop = getComputedStyle(panel, '::backdrop');
        const overlays = () => [style.overlay, backdrop.overlay].join(',');
        const closed = overlays();
        panel.showModal();
        panel.style.setProperty('overlay', 'none', 'important');
        const modal = overlays();
        const backdropBox = [backdrop.display, backdrop.position].join(',');
        panel.close();
        [CSS.supports('overlay', 'auto'), CSS.supports('overlay', 'fixed'), closed, modal, backdropBox, overlays()].join('|');
    "#);
    assert_eq!(result, "true|false|none,none|auto,none|block,fixed|none,none");
}

#[test]
fn vertical_modal_dialog_lays_out_and_paints_in_the_physical_viewport() {
    let mut engine = engine();
    for (root_mode, ancestor_mode, dialog_mode) in [
        ("vertical-rl", "vertical-rl", "vertical-rl"),
        ("vertical-lr", "vertical-lr", "vertical-lr"),
        ("vertical-rl", "vertical-rl", "horizontal-tb"),
        ("vertical-lr", "horizontal-tb", "vertical-lr"),
        ("horizontal-tb", "vertical-rl", "horizontal-tb"),
        ("horizontal-tb", "horizontal-tb", "vertical-rl"),
    ] {
        let html = format!(r#"<!doctype html><style>
            html {{ writing-mode: {root_mode}; background: white }}
            #ancestor {{
                writing-mode: {ancestor_mode}; position: relative; top: 35px; left: 60px;
                width: 1px; height: 1px; transform: translate(15px, 30px); overflow: hidden;
            }}
            dialog {{
                writing-mode: {dialog_mode}; width: 20px; height: 10px;
                min-width: 0; min-height: 0; max-width: none; max-height: none;
                border: 0; padding: 0; background: lime;
            }}
            dialog::backdrop {{ background: blue }}
        </style><div id=ancestor><dialog id=panel></dialog></div>"#);
        let mut page = engine.load_html(
            &html,
            Url::parse("https://example.test/").unwrap(),
            Viewport { width: 40.0, height: 100.0 },
        );
        let rect = eval(&engine, &mut page, r#"
            const panel = document.getElementById('panel');
            const rect = () => {
                const r = panel.getBoundingClientRect();
                return [r.left, r.top, r.width, r.height].join(',');
            };
            panel.showModal();
            rect();
        "#);
        assert_eq!(rect, "10,45,20,10", "{root_mode} / {ancestor_mode} / {dialog_mode}");
        let canvas = render(&engine, &mut page);
        assert_eq!(rgb(&canvas, 20, 50), (0, 255, 0), "paint must follow CSSOM geometry");
        assert_eq!(rgb(&canvas, 5, 10), (0, 0, 255), "backdrop uses the physical viewport");

        assert_eq!(eval(&engine, &mut page, "document.getElementById('ancestor').style.display = 'none'; rect()"), "0,0,0,0");
        let canvas = render(&engine, &mut page);
        assert_eq!(rgb(&canvas, 20, 50), (255, 255, 255), "display:none hides both the dialog and backdrop");
    }
}

#[test]
fn hidden_backdrop_does_not_target_the_modal_from_a_click_on_inert_content() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            #ancestor { position:absolute; inset:50px auto auto 50px; width:100px; height:100px }
            dialog { position:fixed; inset:50px auto auto 200px; width:100px; height:100px; margin:0 }
            dialog::backdrop { display:none }
        </style><div id=ancestor><dialog id=panel></dialog></div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), targets = [], moves = [];
        panel.showModal();
        document.addEventListener('click', event => targets.push(event.target === document ? 'document' : event.target.id));
        for (const type of ['mouseover', 'mousemove']) {
            document.addEventListener(type, event => { if (event.target === document) moves.push(type); });
        }
    "#);
    render(&engine, &mut page);
    engine.pointer_move(&mut page, 75.0, 75.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "moves.join(',')"), "mouseover,mousemove");
    engine.click_at(&mut page, 75.0, 75.0, Default::default());
    engine.click_at(&mut page, 220.0, 75.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "targets.join(',')"), "document,panel");
}

#[test]
fn dialog_light_dismiss_distinguishes_overflow_from_empty_viewport() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            dialog { inset: 0 auto auto 0; width: 100px; height: 100px; overflow: visible }
            #box { width: 200px; height: 200px; margin: 20px; background: blue }
        </style><dialog id=panel closedby=any><div id=box></div></dialog>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    for method in ["show", "showModal"] {
        eval(&engine, &mut page, &format!("panel.{method}()"));
        render(&engine, &mut page);
        engine.click_at(&mut page, 150.0, 150.0, Default::default());
        assert_eq!(eval(&engine, &mut page, "panel.open"), "true");
        engine.click_at(&mut page, 250.0, 250.0, Default::default());
        assert_eq!(eval(&engine, &mut page, "panel.open"), "false");
    }
}

#[test]
fn modal_dialog_requires_an_active_document() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><body></body>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const doc = document.implementation.createHTMLDocument();
        const panel = doc.body.appendChild(doc.createElement('dialog'));
        let error;
        try { panel.showModal() } catch (e) { error = e.name }
        const failed = [panel.open, error].join(',');
        panel.show();
        [failed, panel.open, panel.matches(':modal')].join('|');
    "#), "false,InvalidStateError|true|false");
}

#[test]
fn dialog_form_submission_preserves_form_events_and_closes_without_navigation() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><dialog id=panel><form id=delivery method=post action='https://invalid.test/' \
         target=another rel=noopener><button id=action formmethod=dialog>Submit</button></form></dialog>",
        Url::parse("https://example.test/initial").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), form = document.getElementById('delivery');
        const button = document.getElementById('action'), log = [];
        form.addEventListener('submit', event => log.push('submit:' + (event.submitter === button)));
        form.addEventListener('formdata', () => log.push('formdata'));
        panel.returnValue = 'prior';
        panel.showModal();
        form.requestSubmit(button);
        const first = [panel.open, panel.returnValue].join(',');
        panel.showModal();
        button.value = '';
        button.click();
        [first, panel.open, panel.returnValue, log.join(','), location.pathname].join('|');
    "#), "false,prior|false||submit:true,formdata,submit:true,formdata|/initial");
}

#[test]
fn changing_a_popover_attribute_closes_it_and_keeps_reentrant_writes() {
    let mut engine = engine();
    let mut page = engine.load_html(
        "<!doctype html><div id=panel popover></div>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        const panel = document.getElementById('panel'), log = [];
        panel.showPopover();
        panel.addEventListener('beforetoggle', e => {
            log.push([e.oldState, e.newState, e.cancelable, panel.popover].join(':'));
            panel.popover = 'manual';
        }, {once: true});
        panel.setAttributeNS(null, 'popover', 'AuTo');
        const stayedOpen = panel.matches(':popover-open');
        panel.popover = 'hint';
        [stayedOpen, panel.matches(':popover-open'), panel.popover, log.join(',')].join('|');
    "#), "true|false|manual|open:closed:false:hint");
    assert_eq!(eval(&engine, &mut page, r#"
        panel.showPopover();
        panel.addEventListener('beforetoggle', () => panel.removeAttribute('popover'), {once: true});
        panel.hidePopover();
        [panel.popover === null, panel.matches(':popover-open')].join('|');
    "#), "true|false");
}

#[test]
fn popover_hint_branch_preserves_only_the_related_auto_stack() {
    let mut engine = engine();
    let mut page = engine.load_html(
        r#"<!doctype html><style>
            [popover] { inset:auto; top:20px; width:70px; height:45px }
            #outer { left:20px } #inner { left:140px }
            #hint { left:260px } #child { left:380px }
        </style>
        <div id=outer popover>Outer</div><div id=inner popover>Inner</div>
        <div id=hint popover=hint>Hint</div><div id=child popover>Child</div>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    assert_eq!(eval(&engine, &mut page, r#"
        var outer = document.getElementById('outer'), inner = document.getElementById('inner');
        var hint = document.getElementById('hint'), child = document.getElementById('child');
        var visible = () => [...document.querySelectorAll(':popover-open')].map(e => e.id).join(',');
        outer.showPopover();
        inner.showPopover({source: outer});
        hint.showPopover({source: outer});
        child.showPopover({source: hint});
        visible() + '|' + child.popover;
    "#), "outer,inner,hint,child|auto");
    render(&engine, &mut page);
    engine.click_at(&mut page, 395.0, 35.0, Default::default());
    assert_eq!(eval(&engine, &mut page, "visible()"), "outer,hint,child");
    assert_eq!(eval(&engine, &mut page, r#"
        var log = [];
        for (const p of [outer,hint,child]) p.onbeforetoggle = () => log.push(p.id);
        outer.hidePopover();
        visible() + '|' + log.join(',');
    "#), "|child,hint,outer");
}

#[test]
fn outside_pointer_release_dismisses_a_popover_before_listeners_even_if_press_was_cancelled() {
    let mut e = engine();
    let mut page = e.load_html(
        r#"<style>body{margin:0} #outside{position:fixed;inset:0} #menu{width:80px;height:40px}</style>
        <button id=outside>Outside</button><div id=menu popover></div>"#,
        Url::parse("http://localhost/").unwrap(), Viewport { width:800.0,height:600.0 },
    );
    eval(&e,&mut page,r#"var log=[];
        menu.showPopover();
        menu.onbeforetoggle=e=>log.push(e.newState);
        outside.onpointerdown=e=>{log.push(e.type);e.preventDefault()};
        outside.onpointerup=e=>log.push(e.type);
        outside.onclick=e=>log.push(e.type);"#);
    render(&e,&mut page);
    e.pointer_down(&mut page,5.0,5.0,0,Default::default());
    assert_eq!(eval(&e,&mut page,"menu.matches(':popover-open')"),"true");
    e.pointer_up(&mut page,5.0,5.0,0,Default::default());
    assert_eq!(eval(&e,&mut page,"[menu.matches(':popover-open'),...log].join('|')"),"false|pointerdown|closed|pointerup|click");
}

#[test]
fn toggle_event_converts_dictionary_states_and_retargets_its_source() {
    let mut e = engine();
    let mut page = e.load_html("<div id=host></div>",Url::parse("http://localhost/").unwrap(),Viewport { width:800.0,height:600.0 });
    let result = eval(&e,&mut page,r#"(() => {
        const root=host.attachShadow({mode:'open'}), button=document.createElement('button');
        root.appendChild(button);
        const options=Object.create({oldState:42,newState:null,source:button,bubbles:true,composed:true});
        const event=new ToggleEvent('toggle',options), log=[];
        button.addEventListener('toggle', e=>log.push(e.source===button));
        host.addEventListener('toggle', e=>log.push(e.source===host));
        button.dispatchEvent(event);
        let invalid=false;
        try { new ToggleEvent('toggle',{source:{}}); } catch(e) { invalid=e instanceof TypeError; }
        return [event.oldState,event.newState,typeof event.oldState,event.source===host,invalid,...log].join('|');
    })()"#);
    assert_eq!(result,"42|null|string|true|true|true|true");
}

#[test]
fn opening_a_dialog_hides_unrelated_popovers_and_preserves_its_ancestor() {
    let mut e = engine();
    let mut page = e.load_html(
        "<div id=menu popover><dialog id=inner></dialog><div id=sub popover=hint></div></div><dialog id=outside></dialog><div id=manual popover=manual></div>",
        Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    assert_eq!(eval(&e,&mut page,r#"(() => {
        menu.showPopover(); sub.showPopover(); manual.showPopover();
        inner.showModal();
        const keep=[menu.matches(':popover-open'),sub.matches(':popover-open')];
        inner.close();
        let nested;
        menu.onbeforetoggle=() => { try { sub.showPopover(); } catch (e) { nested=e.name; } };
        outside.show();
        return [...keep,menu.matches(':popover-open'),manual.matches(':popover-open'),nested].join('|');
    })()"#),"true|false|false|true|InvalidStateError");
}

#[test]
fn an_element_in_fullscreen_matches_modal() {
    let mut e = engine();
    let url = Url::parse("https://example.test/").unwrap();
    let mut page = e.load_html(r#"<!doctype html><div id="d">x</div>"#, url, Viewport { width: 800.0, height: 600.0 });
    let d = page.doc.element_by_id("d").expect("element");
    page.doc.set_fullscreen(d, true);
    assert_eq!(eval(&e, &mut page, "document.getElementById('d').matches(':modal')"), "true");
}

/// What script reads of a `::backdrop` does not depend on the top layer: the
/// rules that match every element apply too, though none is tried for the
/// elements of the page.
#[test]
fn the_computed_style_of_a_backdrop_needs_no_top_layer() {
    let mut e = engine();
    let html = "<!doctype html><style>::backdrop { color: rgb(255, 0, 0) } dialog::backdrop { top: 5px } *, ::backdrop { --x: 1 }</style><dialog id=d></dialog><dialog id=o></dialog><div id=v></div>";
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let ask = "[d, v].map(n => { const s = getComputedStyle(n, '::backdrop'); return [s.color, s.position, s.top, s.getPropertyValue('--x')].join('/') }).join(' ')";
    let closed = eval(&e, &mut page, ask);
    assert_eq!(closed, "rgb(255, 0, 0)/fixed/5px/1 rgb(255, 0, 0)/fixed/0px/1");
    assert_eq!(eval(&e, &mut page, &format!("o.showModal(); {ask}")), closed);
}
