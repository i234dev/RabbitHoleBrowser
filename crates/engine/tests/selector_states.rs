//! Selector state and validity regressions: `:state()` of custom elements,
//! `:disabled` options and optgroups, and rules with unknown pseudos.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

fn load(e: &mut Engine, html: &str) -> Page {
    e.scripting = true;
    e.loader.load_scripts = true;
    e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 })
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn custom_states_match_state_pseudo_classes_also_inside_has() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, r#"<!doctype html><style>
        #subject { background-color: rgb(255, 0, 0) }
        #subject:has(:state(--green)) { background-color: rgb(0, 255, 0) }
        my-element:state(blue) { color: rgb(0, 0, 255) }
        </style><div id=subject><my-element id=child></my-element></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        customElements.define('my-element', class extends HTMLElement { constructor() { super(); this.i = this.attachInternals(); } });
        const bg = () => getComputedStyle(subject).backgroundColor + '/' + getComputedStyle(child).color;
        const log = [bg()];
        child.i.states.add('--green'); log.push(bg());
        child.i.states.add('blue'); log.push(child.matches(':state(blue)') + ' ' + bg());
        child.i.states.delete('--green'); child.i.states.delete('blue'); log.push(bg());
        return log.join(' | ');
    })()"#);
    assert_eq!(
        out,
        "rgb(255, 0, 0)/rgb(0, 0, 0) | rgb(0, 255, 0)/rgb(0, 0, 0) | true rgb(0, 255, 0)/rgb(0, 0, 255) | rgb(255, 0, 0)/rgb(0, 0, 0)"
    );
}

#[test]
fn options_and_optgroups_are_disabled_by_a_disabled_select_or_fieldset() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, r#"<!doctype html><style>
        option, optgroup { color: rgb(0, 0, 0) }
        option:disabled, optgroup:disabled { color: rgb(255, 0, 0) }
        #wrap:has(option:disabled) { background-color: rgb(0, 128, 0) }
        </style><div id=wrap><select id=s><optgroup id=g label=g><option id=o>a</option></optgroup></select></div>
        <fieldset id=fs><select><option id=o2>b</option></select></fieldset>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const c = (el) => getComputedStyle(el).color.replace(/[^0-9,]/g, '');
        const log = [c(o), c(g), getComputedStyle(wrap).backgroundColor];
        s.disabled = true;
        log.push(c(o), c(g), getComputedStyle(wrap).backgroundColor);
        s.disabled = false;
        log.push(c(o), getComputedStyle(wrap).backgroundColor);
        fs.disabled = true;
        log.push(c(o2));
        return log.join(' | ');
    })()"#);
    assert_eq!(out, "0,0,0 | 0,0,0 | rgba(0, 0, 0, 0) | 255,0,0 | 255,0,0 | rgb(0, 128, 0) | 0,0,0 | rgba(0, 0, 0, 0) | 255,0,0");
}

#[test]
fn a_rule_with_an_unknown_pseudo_in_its_list_is_dropped() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, r#"<!doctype html><style>
        p { color: rgb(0, 128, 0) }
        ::x-something-nobody-would-think-of, p { color: rgb(255, 0, 0) }
        ::-webkitfoo, p { background-color: rgb(255, 0, 0) }
        span::-webkit-something-invalid, #q { text-decoration-color: rgb(0, 255, 0) }
        </style><p id=p>x</p><div id=q></div>"#);
    let out = eval(&e, &mut page, "const cs = (id) => getComputedStyle(document.getElementById(id)); [cs('p').color, cs('p').backgroundColor, cs('q').textDecorationColor].join(' | ')");
    assert_eq!(out, "rgb(0, 128, 0) | rgba(0, 0, 0, 0) | rgb(0, 255, 0)");
}

#[test]
fn a_key_press_makes_a_pointer_focused_element_focus_visible() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, r#"<!doctype html><style>#t { outline: none } #t:focus-visible { outline: 3px solid rgb(0, 128, 0) }</style><div id=t tabindex=0>Click me.</div>"#);
    e.pointer_down(&mut page, 10.0, 10.0, 0, Modifiers::default());
    e.pointer_up(&mut page, 10.0, 10.0, 0, Modifiers::default());
    let probe = "[document.activeElement === t, t.matches(':focus-visible'), getComputedStyle(t).outlineStyle].join()";
    assert_eq!(eval(&e, &mut page, probe), "true,false,none");
    e.key_input(&mut page, "Shift", "ShiftLeft", true, Modifiers::default());
    assert_eq!(eval(&e, &mut page, probe), "true,false,none", "a modifier alone does not count");
    e.key_input(&mut page, "ArrowRight", "ArrowRight", true, Modifiers::default());
    assert_eq!(eval(&e, &mut page, probe), "true,true,solid");
}

#[test]
fn script_focus_after_a_press_on_plain_content_shows_the_user_agent_ring() {
    // No author rule at all: the ring is the user agent's `:focus-visible`.
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = load(&mut e, "<!doctype html><p style='margin:0;height:40px'>text</p><div id=t tabindex=0>a</div><div id=u tabindex=0 style='height:30px'>b</div>");
    e.pointer_down(&mut page, 20.0, 20.0, 0, Modifiers::default());
    e.pointer_up(&mut page, 20.0, 20.0, 0, Modifiers::default());
    let ring = "t.focus(); [t.matches(':focus-visible'), getComputedStyle(t).outlineStyle, (t.blur(), getComputedStyle(t).outlineStyle)].join()";
    assert_eq!(eval(&e, &mut page, ring), "true,solid,none");
    // A press on a focusable element moves focus by pointer: no ring.
    let y = 70.0;
    e.pointer_down(&mut page, 20.0, y, 0, Modifiers::default());
    e.pointer_up(&mut page, 20.0, y, 0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "[document.activeElement.id, ring = t.focus(), t.matches(':focus-visible'), getComputedStyle(t).outlineStyle].join()"), "u,,false,none");
}
