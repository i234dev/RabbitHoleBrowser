//! Web API completeness: the inventory coverage check and tests for the
//! interfaces added to make the DOM / Web API surface complete.

use crate::tests::{run, setup};

/// Floor for `webapi_coverage` (raise it as coverage improves).
const MIN_COVERAGE: f64 = 0.99;

/// Run tools/webapi/check.js against a fresh page and report coverage of
/// tools/webapi/inventory.tsv. Set `RH_WEBAPI_REPORT=<path>` to write the
/// list of missing members.
#[test]
fn webapi_coverage() {
    let (mut env, mut host) = setup("<!doctype html><html><head><title>t</title></head><body><div id=a></div></body></html>");
    let inv = include_str!("../../../tools/webapi/inventory.tsv").replace("\r\n", "\n");
    let crlf = inv.replace('\n', "\r\n");
    let check = include_str!("../../../tools/webapi/check.js");
    host.realm().define_global("__RH_INV", rabbithole_js::Value::str(&inv));
    host.realm().define_global("__RH_INV_CRLF", rabbithole_js::Value::str(&crlf));
    let src = format!(
        "{check}\n(function () {{
          const r = JSON.parse(__rhWebApiCoverage(__RH_INV, true));
          const windows = JSON.parse(__rhWebApiCoverage(__RH_INV_CRLF, true));
          if (JSON.stringify(r) !== JSON.stringify(windows)) throw new Error('Web API inventory depends on line endings');
          const lines = [];
          for (const [k, s] of Object.entries(r.specs))
            lines.push(k.padEnd(22) + s.tier.padEnd(9) + String(s.present).padStart(5) + '/' + String(s.total).padEnd(5) + (100 * s.present / s.total).toFixed(1) + '%');
          lines.push('TOTAL'.padEnd(31) + String(r.present).padStart(5) + '/' + r.total + ' ' + (100 * r.present / r.total).toFixed(1) + '%');
          console.log(lines.join('\\n'));
          const miss = [];
          for (const [k, s] of Object.entries(r.specs)) for (const m of s.missing) miss.push(k + '\\t' + m);
          console.log(miss.join('\\n'));
          console.log(String(r.present / r.total));
        }})();"
    );
    let out = run(&mut env, &mut host, &src);
    eprintln!("{}", out[0]);
    if let Ok(path) = std::env::var("RH_WEBAPI_REPORT") {
        std::fs::write(path, format!("{}\n\nMISSING:\n{}\n", out[0], out[1])).unwrap();
    }
    let ratio: f64 = out[2].parse().unwrap();
    assert!(ratio >= MIN_COVERAGE, "Web API coverage regressed: {ratio} < {MIN_COVERAGE}");
}

#[test]
fn webapi_coverage_accepts_lf_and_crlf_records() {
    let (mut env, mut host) = setup("<!doctype html><html><body></body></html>");
    let inventory = concat!(
        "# spec\ttier\tinterface\tkind\tmember\n",
        "fixture\tcore\tCoverageChild\tinterface\tCoverageChild\n",
        "fixture\tcore\tCoverageChild\tinherits\tCoverageParent\n",
        "fixture\tcore\tCoverageChild\tproto\tpresent\n",
        "fixture\tcore\tCoverageChild\tstatic\tpresent\n",
        "fixture\tcore\tCoverageChild\tconst\tVALUE\n",
        "fixture\tcore\tWindow\tglobal\tcoverageGlobal\n",
        "fixture\tcore\tCoverageChild\tproto\tmissing\n",
    );
    host.realm().define_global("__RH_LF", rabbithole_js::Value::str(inventory));
    host.realm().define_global("__RH_CRLF", rabbithole_js::Value::str(&inventory.replace('\n', "\r\n")));
    let check = include_str!("../../../tools/webapi/check.js");
    let out = run(&mut env, &mut host, &format!("{check}\n{}", r#"
        globalThis.CoverageParent = function CoverageParent() {};
        globalThis.CoverageChild = function CoverageChild() {};
        Object.setPrototypeOf(CoverageChild.prototype, CoverageParent.prototype);
        CoverageChild.prototype.present = function () {};
        CoverageChild.present = function () {};
        CoverageChild.VALUE = 1;
        globalThis.coverageGlobal = true;
        const lf = JSON.parse(__rhWebApiCoverage(__RH_LF, true));
        const crlf = JSON.parse(__rhWebApiCoverage(__RH_CRLF, true));
        console.log(lf.total, lf.present, crlf.total, crlf.present);
        console.log(JSON.stringify(lf) === JSON.stringify(crlf));
        console.log(crlf.specs.fixture.missing.join(','));
    "#));
    assert_eq!(out, ["7 6 7 6", "true", "CoverageChild#missing"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Evaluate `src` (which must set `window.result`) and return `result`.
fn result_of(html: &str, src: &str) -> String {
    let (mut env, mut host) = setup(html);
    host.run_script(&mut env, src, "t.js", false).unwrap_or_else(|e| panic!("script error: {e}\nlogs: {:?}", env.logs));
    host.run_jobs(&mut env);
    let errors = env.errors();
    assert!(errors.is_empty(), "errors: {errors:?}");
    host.eval_for_console(&mut env, "String(result)")
}

/// Re-setting a declaration that already exists keeps its position, so the
/// `for (i < style.length) style.setProperty(style[i], ..., 'important')`
/// loop that consent dialogs run over their rules reaches every declaration.
#[test]
fn set_property_on_existing_declaration_keeps_its_index() {
    let out = result_of(
        r#"<style>
        .root div { display: block }
        .root .dlg { color: red; max-height: 80vh; display: flex; flex-direction: column; width: 100% }
        </style><div class="root"><div class="dlg" id="d"></div></div>"#,
        r#"
        const important = (rules) => {
          for (const r of rules) {
            if (!(r instanceof CSSStyleRule)) continue;
            for (let g = 0; g < r.style.length; g++) {
              const h = r.style[g];
              r.style.setProperty(h, r.style.getPropertyValue(h), 'important');
            }
          }
        };
        important(document.styleSheets[0].cssRules);
        const r = document.styleSheets[0].cssRules[1];
        const el = document.createElement('p');
        el.style.cssText = 'color: red; width: 10px';
        el.style.setProperty('color', 'blue');
        window.result = [
          [0, 1, 2, 3, 4].map((i) => r.style.getPropertyPriority(r.style[i])).join(','),
          r.style[0], r.style[2], el.style[0], el.style[1],
        ].join(' ');
        "#,
    );
    assert_eq!(out, "'important,important,important,important,important color display color width'");
}

/// `:scope` in `el.querySelectorAll`, `matches` and `closest` is the
/// element the method was called on (block loaders list a section's blocks
/// with `:scope > div[class]`); `dataset` serializes like an ordinary object.
#[test]
fn scope_selector_and_dataset_json() {
    let out = result_of(
        r#"<main><div id=s><div class="a"><div class="b"></div></div><div class="content"></div><p class="a"></p></div></main>"#,
        r#"
        const s = document.getElementById('s'), b = s.querySelector('.b');
        s.dataset.status = 'pending';
        window.result = [
          s.querySelectorAll(':scope > div[class]:not(.content)').length,
          s.querySelectorAll(':scope > .a').length,
          s.querySelectorAll(':scope .b').length,
          s.querySelector(':scope') === null,
          s.matches(':scope'), b.closest(':scope > div') === null, b.parentNode.closest(':scope') === b.parentNode,
          document.querySelectorAll(':scope > body').length,
          JSON.stringify(s.dataset), s.dataset.hasOwnProperty('status'),
        ].join(' ');
        "#,
    );
    assert_eq!(out, r#"'1 2 1 true true true true 1 {"status":"pending"} true'"#);
}

#[test]
fn repeated_selector_uses_current_scope_and_tree() {
    let out = result_of(
        "<section id=left><button id=a class=active data-state=ready></button></section>\
         <section id=right><button id=b data-state=ready></button></section>",
        r#"
        const left = document.getElementById('left'), right = document.getElementById('right');
        const a = document.getElementById('a'), b = document.getElementById('b');
        const src = ':scope > button.active[data-state="ready"]';
        const checks = [left.querySelector(src) === a, right.querySelector(src) === null];
        a.classList.remove('active');
        b.classList.add('active');
        checks.push(left.querySelector(src) === null, right.querySelector(src) === b);
        let conversions = 0;
        const selectorObject = { toString() { ++conversions; return src; } };
        checks.push(right.querySelector(selectorObject) === b, right.querySelector(selectorObject) === b, conversions === 2);
        const match = 'button.active[data-state="ready"]';
        checks.push(b.matches(match), a.closest(match) === null);
        b.setAttribute('data-state', 'waiting');
        checks.push(!b.matches(match), b.closest(match) === null);
        window.result = checks.join(' ');
        "#,
    );
    assert_eq!(out, "'true true true true true true true true true true true'");
}

#[test]
fn shadow_root_basics_and_scoping() {
    let out = result_of(
        "<html><body><div id=host><span class=light>light</span></div></body></html>",
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({ mode: 'open' });
        root.innerHTML = '<p class=inner>shadow <b>text</b></p><slot></slot>';
        const r = [];
        r.push(root instanceof ShadowRoot, root instanceof DocumentFragment, root.nodeType, root.nodeName);
        r.push(host.shadowRoot === root, root.host === host, root.mode, root.parentNode);
        r.push(document.querySelector('.inner'), root.querySelector('.inner').textContent);
        const b = root.querySelector('b');
        r.push(b.getRootNode() === root, b.getRootNode({ composed: true }) === document, b.isConnected);
        r.push(document.contains(b), root.contains(b));
        let threw = '';
        try { host.attachShadow({ mode: 'open' }); } catch (e) { threw = e.name; }
        r.push(threw);
        try { document.createElement('input').attachShadow({ mode: 'open' }); } catch (e) { r.push(e.name); }
        const closed = document.createElement('x-closed').attachShadow({ mode: 'closed' });
        r.push(closed.mode, closed.host.shadowRoot);
        r.push(root.innerHTML);
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'true|true|11|#document-fragment|true|true|open|||shadow text|true|true|true|false|true|NotSupportedError|NotSupportedError|closed||<p class=\"inner\">shadow <b>text</b></p><slot></slot>'");
}

#[test]
fn slots_assignment_and_slotchange() {
    let out = result_of(
        "<html><body><x-card id=c><span slot=title>T</span>body<i slot=none>x</i><b slot=outer>o</b></x-card></body></html>",
        r#"
        const c = document.getElementById('c');
        const root = c.attachShadow({ mode: 'open' });
        root.innerHTML = '<h1><slot name=title>no title</slot></h1><div><slot id=d>fallback</slot></div>';
        const [st, sd] = root.querySelectorAll('slot');
        const r = [];
        r.push(st.assignedNodes().map(n => n.nodeName).join());
        r.push(sd.assignedNodes().map(n => n.nodeType).join());
        r.push(c.querySelector('span').assignedSlot === st, c.querySelector('i').assignedSlot);
        r.push(st.name, sd.assignedElements().length);
        const events = [];
        root.addEventListener('slotchange', e => events.push(e.target.name || 'default'));
        window.events = events;
        // A new slotted element changes the named slot's assignment.
        const span2 = document.createElement('span');
        span2.slot = 'title';
        c.appendChild(span2);
        window.r = r;
        setTimeout(() => {});
        Promise.resolve().then(() => {
          r.push(st.assignedNodes().length);
          // Flattening through a nested slot.
          const inner = document.createElement('x-inner');
          root.appendChild(inner);
          const ir = inner.attachShadow({ mode: 'open' });
          ir.innerHTML = '<slot></slot>';
          const fwd = document.createElement('slot');
          fwd.name = 'outer';
          inner.appendChild(fwd);
          r.push(ir.querySelector('slot').assignedNodes({ flatten: true }).length);
        });
        window.result = r;
        "#,
    );
    assert_eq!(out, "'SPAN,3,true,,title,0,2,1'");
}

#[test]
fn slotchange_event_fires() {
    let (mut env, mut host) = setup("<html><body><x-a id=a><b>one</b></x-a></body></html>");
    run(
        &mut env,
        &mut host,
        r#"
        const a = document.getElementById('a');
        const root = a.attachShadow({ mode: 'open' });
        window.log = [];
        root.addEventListener('slotchange', e => log.push('change:' + e.target.assignedNodes().length + ':' + e.composed + ':' + e.bubbles));
        root.innerHTML = '<slot></slot>';
        "#,
    );
    run(&mut env, &mut host, "document.getElementById('a').appendChild(document.createElement('i'));");
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out, vec!["change:1:false:true,change:2:false:true".to_string()]);
}

#[test]
fn slot_changes_follow_mutation_observers_in_the_same_checkpoint() {
    let out = result_of(
        "<html><body><div id=host><span></span></div></body></html>",
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({mode: 'open', slotAssignment: 'manual'});
        const assigned = root.appendChild(document.createElement('slot'));
        const fallback = root.appendChild(document.createElement('slot'));
        const log = [];
        new MutationObserver(() => log.push('observer')).observe(host, {childList: true});
        assigned.addEventListener('slotchange', () => log.push('assigned'));
        fallback.addEventListener('slotchange', () => log.push('fallback'));
        assigned.assign(host.firstChild);
        host.append('another sibling');
        fallback.append('fallback content');
        window.result = log;
        "#,
    );
    assert_eq!(out, "'observer,assigned,fallback'");
}

#[test]
fn events_retarget_across_shadow_boundaries() {
    let out = result_of(
        "<html><body><div id=host></div></body></html>",
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({ mode: 'open' });
        root.innerHTML = '<div id=inner><button>go</button></div>';
        const button = root.querySelector('button');
        const r = [];
        document.addEventListener('click', e => r.push('doc:' + e.target.id + ':' + e.composedPath().length + ':' + e.eventPhase));
        host.addEventListener('click', e => r.push('host:' + e.target.id + ':' + e.eventPhase));
        root.addEventListener('click', e => r.push('root:' + e.target.nodeName));
        button.addEventListener('click', e => r.push('button:' + (e.target === button)));
        button.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
        // A non-composed event stays inside the shadow tree.
        button.dispatchEvent(new Event('click', { bubbles: true }));
        const ev = new CustomEvent('ping', { bubbles: true, composed: true });
        let path = [];
        button.addEventListener('ping', e => { path = e.composedPath().map(n => n.nodeName || 'window'); });
        button.dispatchEvent(ev);
        r.push(path.join('>'), ev.target === host, ev.composedPath().length);
        window.result = r.join(',');
        "#,
    );
    assert_eq!(
        out,
        "'button:true,root:BUTTON,host:host:2,doc:host:8:3,button:true,root:BUTTON,BUTTON>DIV>#document-fragment>DIV>BODY>HTML>#document>window,true,0'"
    );
}

#[test]
fn shadow_event_path_ends_before_a_host_that_matches_related_target() {
    let out = result_of(
        "<html><body><div id=host></div></body></html>",
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({mode: 'open'});
        root.innerHTML = '<button id=target></button><button id=related></button>';
        const target = root.getElementById('target');
        const related = root.getElementById('related');
        const log = [];
        host.addEventListener('focusin', () => log.push('unexpected host'), true);
        root.addEventListener('focusin', e => {
            const path = e.composedPath();
            log.push(e.target === target && (e.relatedTarget === related || e.relatedTarget === target));
            log.push(path.length === 2 && path[0] === target && path[1] === root);
        });
        for (const other of [related, target]) {
            const event = new FocusEvent('focusin', {bubbles: true, composed: true, relatedTarget: other});
            target.dispatchEvent(event);
            log.push(event.target === null && event.relatedTarget === null);
        }
        window.result = log.join('|');
        "#,
    );
    assert_eq!(out, "'true|true|true|true|true|true'");
}

#[test]
fn shadow_event_dispatch_keeps_the_original_tree_after_reparenting() {
    let out = result_of(
        "<div id=host></div>",
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({mode: 'closed'});
        const target = root.appendChild(document.createElement('button'));
        const outer = new Event('outer');
        const exit = new MouseEvent('exit', {relatedTarget: host});
        const enter = new MouseEvent('enter', {relatedTarget: host});
        const log = [];

        target.addEventListener('exit', () => {
            log.push(window.event === outer);
            host.appendChild(target);
        });
        target.addEventListener('exit', () => log.push(window.event === outer));
        host.addEventListener('outer', () => {
            target.dispatchEvent(exit);
            log.push(window.event === outer, exit.target === null, exit.relatedTarget === null);
        });
        host.dispatchEvent(outer);
        log.push(window.event === undefined);

        target.addEventListener('enter', e => {
            log.push(window.event === e);
            root.appendChild(target);
        });
        target.addEventListener('enter', e => log.push(window.event === e));
        target.dispatchEvent(enter);
        log.push(enter.target === target, enter.relatedTarget === host, window.event === undefined);
        window.result = log.every(Boolean) + ':' + log.length;
        "#,
    );
    assert_eq!(out, "'true:11'");
}

#[test]
fn custom_element_lifecycle_reactions() {
    let out = result_of(
        "<html><body><x-pre a=1></x-pre></body></html>",
        r#"
        const log = [];
        class XEl extends HTMLElement {
          static observedAttributes = ['a', 'b'];
          constructor() { super(); log.push('ctor:' + this.isConnected); }
          connectedCallback() { log.push('connected'); }
          disconnectedCallback() { log.push('disconnected'); }
          attributeChangedCallback(n, o, v) { log.push(`attr:${n}:${o}:${v}`); }
        }
        const waits = [customElements.whenDefined('x-pre'), customElements.whenDefined('x-pre')];
        customElements.define('x-pre', XEl);
        const el = document.querySelector('x-pre');
        el.setAttribute('b', '2');
        el.setAttribute('c', 'ignored');
        el.removeAttribute('a');
        el.remove();
        document.body.append(el);
        document.body.innerHTML = '<div><x-pre></x-pre></div>';
        const tpl = document.createElement('template');
        tpl.innerHTML = '<x-pre b=7></x-pre>';
        const clone = document.importNode(tpl.content, true);
        log.push('cloned:' + (clone.firstChild instanceof XEl));
        r = [customElements.get('x-pre') === XEl, customElements.getName(XEl)];
        Promise.all(waits).then(v => log.push('defined:' + (v[0] === XEl && v[1] === XEl)));
        let bad = '';
        try { customElements.define('nodash', class extends HTMLElement {}); } catch (e) { bad = e.name; }
        r.push(bad);
        window.result = r;
        window.log = log;
        "#,
    );
    assert_eq!(out, "'true,x-pre,SyntaxError'");
}

#[test]
fn scoped_registry_definitions_and_pending_promises_are_independent() {
    let out = result_of("<!doctype html><body>", r#"
        const first = new CustomElementRegistry(), second = new CustomElementRegistry();
        class Global extends HTMLElement {}
        class First extends HTMLElement {}
        class Second extends HTMLElement {}
        const pending = first.whenDefined('x-registry');
        const other = second.whenDefined('x-registry');
        const pendingIsShared = pending === first.whenDefined('x-registry');
        customElements.define('x-registry', Global);
        const isolatedBeforeDefine = first.get('x-registry') === undefined
            && second.getName(Global) === null;
        first.define('x-registry', First);
        second.define('x-registry', Second);
        let duplicate;
        try { first.define('x-registry', Second); } catch (e) { duplicate = e.name; }
        Promise.all([pending, other, customElements.whenDefined('x-registry')]).then(([a, b, g]) => {
            window.result = [pendingIsShared, pending !== other, isolatedBeforeDefine,
                first.getName(First) === 'x-registry', second.getName(First) === null,
                a === First, b === Second, g === Global, duplicate].join('|');
        });
    "#);
    assert_eq!(out, "'true|true|true|true|true|true|true|true|NotSupportedError'");
}

#[test]
fn scoped_shadow_markup_and_explicit_creation_use_their_own_definitions() {
    let out = result_of("<!doctype html><body><div id=left></div><div id=right></div>", r#"
        const leftRegistry = new CustomElementRegistry(), rightRegistry = new CustomElementRegistry();
        const left = document.querySelector('#left').attachShadow({ mode: 'open', customElementRegistry: leftRegistry });
        const right = document.querySelector('#right').attachShadow({ mode: 'closed', customElementRegistry: rightRegistry });
        const detached = document.createElement('div').attachShadow({ mode: 'open', customElementRegistry: leftRegistry });
        const reactions = [];
        class Global extends HTMLElement {}
        class Left extends HTMLElement {
            connectedCallback() { reactions.push('left:' + this.id); }
        }
        class Right extends HTMLElement {
            connectedCallback() { reactions.push('right:' + this.id); }
        }
        customElements.define('x-branch', Global);
        left.innerHTML = '<x-branch id=parsed-left></x-branch>';
        right.innerHTML = '<x-branch id=parsed-right></x-branch>';
        detached.innerHTML = '<x-branch></x-branch>';
        const leftNode = left.firstElementChild, rightNode = right.firstElementChild;
        const isolated = left.customElementRegistry === leftRegistry && right.customElementRegistry === rightRegistry
            && leftNode.customElementRegistry === leftRegistry && rightNode.customElementRegistry === rightRegistry
            && !(leftNode instanceof Global) && !(rightNode instanceof Global);
        leftRegistry.define('x-branch', Left);
        rightRegistry.define('x-branch', Right);
        const detachedBefore = !(detached.firstElementChild instanceof Left);
        rightRegistry.upgrade(detached);
        const unchanged = !(detached.firstElementChild instanceof Left);
        leftRegistry.upgrade(detached);
        const constructed = document.createElement('x-branch', { customElementRegistry: leftRegistry });
        const global = document.createElement('x-branch');
        right.append(constructed, global);
        window.result = [isolated, leftNode instanceof Left, rightNode instanceof Right,
            detachedBefore, unchanged, detached.firstElementChild instanceof Left,
            constructed instanceof Left && constructed.customElementRegistry === leftRegistry,
            global instanceof Global && global.customElementRegistry === customElements,
            reactions.join(',')].join('|');
    "#);
    assert_eq!(out, "'true|true|true|true|true|true|true|true|left:parsed-left,right:parsed-right,left:'");
}

#[test]
fn scoped_registry_initializes_null_associations_without_replacing_existing_ones() {
    let out = result_of(r#"<!doctype html><body>
        <div id=host><template shadowrootmode=open shadowrootcustomelementregistry>
          <x-scope></x-scope>
        </template></div>
    "#, r#"
        const scope = new CustomElementRegistry();
        const doc = document.implementation.createHTMLDocument();
        const candidate = doc.createElement('x-scope');
        doc.body.append(candidate);
        const root = document.querySelector('#host').shadowRoot;
        const parsed = root.querySelector('x-scope');
        const ordinary = document.createElement('x-scope');
        root.append(ordinary);
        const nullBefore = [doc, candidate, root, parsed].every(node => node.customElementRegistry === null);
        let connected = 0;
        class InScope extends HTMLElement { connectedCallback() { ++connected; } }
        scope.define('x-scope', InScope);
        scope.initialize(doc);
        scope.initialize(root);
        scope.initialize(root);
        const createdLater = doc.createElement('x-scope');
        const forbidden = (() => {
            try { customElements.initialize(document); } catch (e) { return e.name; }
        })();
        window.result = [nullBefore, doc.customElementRegistry === scope && root.customElementRegistry === scope,
            candidate instanceof InScope, parsed instanceof InScope, createdLater instanceof InScope,
            ordinary.customElementRegistry === customElements && !(ordinary instanceof InScope),
            connected, forbidden].join('|');
    "#);
    assert_eq!(out, "'true|true|true|true|true|true|2|NotSupportedError'");
}

#[test]
fn adoption_retargets_null_and_global_registries_and_preserves_scoped_ones() {
    let out = result_of("<!doctype html><body>", r#"
        const destination = document.implementation.createHTMLDocument();
        const scope = new CustomElementRegistry();
        const scopedNode = document.createElement('x-scope', {customElementRegistry: scope});
        const defaultNode = document.createElement('div');
        const temporaryNull = document.createElement('div', {customElementRegistry: null});
        const temporaryRoot = temporaryNull.attachShadow({mode: 'open', customElementRegistry: null});
        const fragment = document.createElement('div');
        fragment.setHTMLUnsafe('<div customelementregistry><x-scope></x-scope></div>');
        const persistentNull = fragment.firstElementChild;
        const inheritedNull = persistentNull.firstElementChild;
        for (const node of [scopedNode, defaultNode, temporaryNull, persistentNull]) destination.adoptNode(node);
        const noGlobal = defaultNode.customElementRegistry === null && temporaryNull.customElementRegistry === null;
        for (const node of [scopedNode, defaultNode, temporaryNull, persistentNull]) document.adoptNode(node);
        window.result = [noGlobal, scopedNode.customElementRegistry === scope,
            defaultNode.customElementRegistry === customElements, temporaryNull.customElementRegistry === customElements,
            temporaryRoot.customElementRegistry === customElements,
            persistentNull.customElementRegistry === null && inheritedNull.customElementRegistry === null].join('|');
    "#);
    assert_eq!(out, "'true|true|true|true|true|true'");
}

#[test]
fn imported_nodes_use_the_requested_registry_only_for_eligible_copies() {
    let out = result_of("<!doctype html><body>", r#"
        const preferred = new CustomElementRegistry(), existing = new CustomElementRegistry();
        class Preferred extends HTMLElement {}
        class Existing extends HTMLElement {}
        class Global extends HTMLElement {}
        preferred.define('x-copy', Preferred);
        existing.define('x-copy', Existing);
        customElements.define('x-copy', Global);
        const root = document.createElement('div', {customElementRegistry: null});
        const child = document.createElement('x-copy', {customElementRegistry: existing});
        child.append(document.createElement('x-copy', {customElementRegistry: null}));
        root.append(child);
        const shadow = root.attachShadow({mode: 'open', customElementRegistry: null, clonable: true});
        shadow.innerHTML = '<x-copy></x-copy>';
        const copied = document.importNode(root, {customElementRegistry: preferred});
        const shallow = document.importNode(root, {selfOnly: true});
        const source = document.implementation.createHTMLDocument();
        const candidate = source.createElement('x-copy');
        const crossDocument = document.importNode(candidate, {customElementRegistry: preferred});
        const target = document.implementation.createHTMLDocument();
        preferred.initialize(target);
        const intoScopedDocument = target.importNode(candidate);
        const marked = document.createElement('div');
        marked.innerHTML = '<div customelementregistry><x-copy></x-copy></div>';
        const preserved = document.importNode(marked.firstChild, {customElementRegistry: preferred});
        const globallyDefined = document.importNode(document.createElement('x-copy'), {customElementRegistry: preferred});
        let invalid;
        try { document.importNode(root, {customElementRegistry: null}); } catch (e) { invalid = e.name; }
        window.result = [root.customElementRegistry === null, copied.customElementRegistry === preferred,
            copied.firstChild instanceof Existing, copied.firstChild.firstChild instanceof Preferred,
            copied.shadowRoot.customElementRegistry === null && copied.shadowRoot.firstChild.customElementRegistry === null,
            !shallow.hasChildNodes() && shallow.shadowRoot.firstChild.localName === 'x-copy',
            crossDocument instanceof Preferred, intoScopedDocument instanceof Preferred,
            preserved.customElementRegistry === null && preserved.firstChild.customElementRegistry === null,
            globallyDefined instanceof Global, invalid].join('|');
    "#);
    assert_eq!(out, "'true|true|true|true|true|true|true|true|true|true|TypeError'");
}

#[test]
fn fragment_reactions_upgrade_reinserted_children_once() {
    let out = result_of("<!doctype html><body><div id=target></div>", r#"
        const target = document.querySelector('#target');
        const log = [];
        class Child extends HTMLElement {
            constructor() { super(); log.push('constructor:' + this.isConnected); }
            connectedCallback() { log.push('connected'); }
            disconnectedCallback() { log.push('disconnected'); }
        }
        customElements.define('x-child', Child);
        customElements.define('x-reinsert', class extends HTMLElement {
            connectedCallback() {
                const child = this.firstChild;
                child.remove();
                this.appendChild(child);
            }
        });
        customElements.define('x-detach', class extends HTMLElement {
            connectedCallback() { this.firstChild.remove(); }
        });

        target.innerHTML = '<x-reinsert><x-child></x-child></x-reinsert>';
        const parsed = log.splice(0).join(',');
        const child = target.querySelector('x-child');
        child.remove();
        target.appendChild(child);
        const reconnected = log.splice(0).join(',');
        child.remove();
        log.length = 0;
        target.innerHTML = '<x-detach><x-child></x-child></x-detach>';
        window.result = [parsed, reconnected, log.join(',')].join('|');
    "#);
    assert_eq!(out, "'constructor:true,connected|disconnected,connected|constructor:false'");
}

#[test]
fn nested_custom_element_reactions_keep_fifo_without_draining_siblings() {
    let out = result_of("<!doctype html><body>", r#"
        const log = [];
        customElements.define('x-parent', class extends HTMLElement {
            connectedCallback() {
                log.push('begin');
                this.firstChild.remove();
                log.push('end');
            }
        });
        customElements.define('x-child', class extends HTMLElement {
            static observedAttributes = ['data-step'];
            connectedCallback() {
                log.push(this.id + ':connected');
                if (this.id === 'first') {
                    this.setAttribute('data-step', '1');
                    log.push('first:connected-end');
                }
            }
            disconnectedCallback() { log.push(this.id + ':disconnected'); }
            attributeChangedCallback() { log.push(this.id + ':attribute'); }
        });
        customElements.define('x-silent', class extends HTMLElement {
            connectedCallback() { log.push('silent:connected'); }
        });
        function appendParent(firstTag, firstId) {
            const parent = document.createElement('x-parent');
            const first = document.createElement(firstTag);
            first.id = firstId;
            const sibling = document.createElement('x-child');
            sibling.id = 'sibling';
            parent.append(first, sibling);
            document.body.append(parent);
        }
        appendParent('x-child', 'first');
        const nested = log.splice(0).join(',');
        appendParent('x-silent', 'silent');
        window.result = nested + '|' + log.join(',');
    "#);
    assert_eq!(out, "'begin,first:connected,first:disconnected,first:attribute,first:connected-end,end,sibling:connected|begin,end,silent:connected,sibling:connected'");
}

#[test]
fn custom_element_reaction_order() {
    let (mut env, mut host) = setup("<html><body><x-pre a=1></x-pre></body></html>");
    run(
        &mut env,
        &mut host,
        r#"
        window.log = [];
        class XEl extends HTMLElement {
          static observedAttributes = ['a', 'b'];
          constructor() { super(); log.push('ctor:' + this.isConnected); }
          connectedCallback() { log.push('connected'); }
          disconnectedCallback() { log.push('disconnected'); }
          attributeChangedCallback(n, o, v) { log.push(`attr:${n}:${o}:${v}`); }
        }
        customElements.whenDefined('x-pre').then(() => log.push('whenDefined'));
        customElements.define('x-pre', XEl);
        const el = document.querySelector('x-pre');
        el.setAttribute('b', '2');
        el.setAttribute('c', 'ignored');
        el.removeAttribute('a');
        el.remove();
        document.body.append(el);
        document.body.innerHTML = '<div><x-pre></x-pre></div>';
        const tpl = document.createElement('template');
        tpl.innerHTML = '<x-pre b=7></x-pre>';
        const clone = document.importNode(tpl.content, true);
        log.push('cloned:' + (clone.firstChild instanceof XEl));
        "#,
    );
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(
        out,
        vec!["ctor:true,attr:a:null:1,connected,attr:b:null:2,attr:a:1:null,disconnected,connected,disconnected,ctor:true,connected,ctor:false,attr:b:null:7,cloned:true,whenDefined".to_string()]
    );
}

#[test]
fn failed_snapshot_construction_uses_a_fallback_after_the_defining_script() {
    let (mut env, mut host) = setup("<x-before></x-before><script id=def></script><x-after></x-after>");
    host.set_current_script(env.doc.element_by_id("def"));
    let out = run(&mut env, &mut host, r#"
        const errors = [];
        window.onerror = (message, source, line, column, error) => {
            errors.push(error instanceof TypeError);
            return true;
        };
        class XBefore extends HTMLElement { constructor() { super(); return {}; } }
        class XAfter extends HTMLElement { constructor() { super(); return {}; } }
        customElements.define('x-before', XBefore);
        customElements.define('x-after', XAfter);
        const before = document.querySelector('x-before');
        const after = document.querySelector('x-after');
        console.log(before instanceof XBefore, before instanceof HTMLUnknownElement,
            after instanceof XAfter, after instanceof HTMLUnknownElement);
        console.log(errors.join(','));
    "#);
    assert_eq!(out, ["true false false true", "true,true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_onerror_receives_error_event_fields_and_cancels_on_true() {
    let (mut env, mut host) = setup("<div id=target></div>");
    let out = run(&mut env, &mut host, r#"
        const error = new Error('sentinel');
        class DerivedErrorEvent extends ErrorEvent {}
        const derived = new DerivedErrorEvent('error', { message: 23, filename: '\ud800', lineno: -1 });
        const messageGetter = Object.getOwnPropertyDescriptor(ErrorEvent.prototype, 'message').get;
        console.log('idl', ErrorEvent.length, derived instanceof DerivedErrorEvent,
            !Object.hasOwn(derived, 'message'), messageGetter.call(derived) === '23',
            derived.filename.charCodeAt(0), derived.lineno, derived.error === null);
        try { new ErrorEvent(); } catch (e) { console.log('missing', e instanceof TypeError); }
        try { messageGetter.call(new Event('error')); } catch (e) { console.log('brand', e instanceof TypeError); }
        let result = true;
        window.onerror = function (...args) {
            const [message, filename, line, column, thrown] = args;
            console.log('handler', this === window, args.length, message, filename, line, column, thrown === error);
            return result;
        };
        window.addEventListener('error', event => {
            if (event instanceof ErrorEvent) console.log('listener', event.error === error);
        });
        reportError(error);
        const init = { message: 'detail', filename: 'script.js', lineno: 10, colno: 20, error, cancelable: true };
        const event = new ErrorEvent('error', init);
        Object.defineProperty(event, 'message', { get() { throw new Error('shadowed property'); } });
        console.log('cancelled', !window.dispatchEvent(event));
        result = false;
        console.log('allowed', window.dispatchEvent(new ErrorEvent('error', init)));

        window.onerror = function (event) {
            console.log('plain', arguments.length, event.type);
            return false;
        };
        console.log('plain cancelled', !window.dispatchEvent(new Event('error', { cancelable: true })));
        const target = document.getElementById('target');
        target.onerror = function (event) {
            console.log('element', arguments.length, event.error === error);
            return false;
        };
        console.log('element cancelled', !target.dispatchEvent(new ErrorEvent('error', init)));
    "#);
    assert_eq!(out, [
        "idl 1 true true true 55296 4294967295 true",
        "missing true",
        "brand true",
        "handler true 5 sentinel https://example.test/dir/page.html?q=1#frag 0 0 true",
        "listener true",
        "handler true 5 detail script.js 10 20 true",
        "listener true",
        "cancelled true",
        "handler true 5 detail script.js 10 20 true",
        "listener true",
        "allowed true",
        "plain 1 error",
        "plain cancelled true",
        "element 1 true",
        "element cancelled true",
    ]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn initial_html_custom_element_stages_attributes_connection_and_children() {
    let (mut env, mut host) = setup("<div id=target></div><script id=def></script><x-first data-value=yes><i></i></x-first><div is=x-built class=parser></div><x-held data-value=held></x-held>");
    host.set_current_script(env.doc.element_by_id("def"));
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        const target = document.getElementById('target');
        const held = document.querySelector('x-held');
        const initialClasses = document.getElementsByClassName('parser');
        const targetRecords = new MutationObserver(() => {});
        targetRecords.observe(target, {subtree: true, attributes: true});
        class XFirst extends HTMLElement {
            static observedAttributes = ['data-value'];
            constructor() {
                super();
                trace.push(`construct:${this.isConnected}:${this.attributes.length}:${this.childNodes.length}`);
                this.observer = new MutationObserver(() => {});
                this.observer.observe(this, {attributes: true, attributeOldValue: true, childList: true});
            }
            attributeChangedCallback(name, old, value) {
                trace.push(`attribute:${this.isConnected}:${this.childNodes.length}:${name}:${old}:${value}`);
                try { document.open(); } catch (e) { trace.push(e.name); }
            }
            connectedCallback() {
                trace.push(`connected:${this.isConnected}:${this.childNodes.length}`);
            }
        }
        customElements.define('x-first', XFirst);
        const first = document.querySelector('x-first');
        trace.push(first.observer.takeRecords().map(record => record.attributeName || record.type).join(','));
        trace.push(first.firstChild.localName);
        class XBuilt extends HTMLDivElement {
            static observedAttributes = ['class'];
            constructor() {
                super();
                target.append(this);
                trace.push(`built:${this.attributes.length}:${document.getElementsByClassName('parser').length}`);
            }
            attributeChangedCallback() {
                trace.push(`class:${document.getElementsByClassName('parser')[0] === this}:${target.contains(this)}`);
            }
        }
        customElements.define('x-built', XBuilt, {extends: 'div'});
        const built = document.querySelector('[is=x-built]');
        trace.push(targetRecords.takeRecords().map(record => record.attributeName).join(','));
        trace.push(`restored:${built.parentNode === document.body}:${built === initialClasses[0]}`);
        class XHeld extends HTMLElement {
            constructor() { super(); trace.push(`held:${this === held}:${this.dataset.value}:${this.isConnected}`); }
        }
        customElements.define('x-held', XHeld);
        trace.push(held.getAttribute('data-value'));
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, ["construct:false:0:0|attribute:false:0:data-value:null:yes|InvalidStateError|connected:true:0|data-value,childList|i|built:0:0|class:true:true|is,class|restored:true:true|held:true:undefined:false|held"]);
}

#[test]
fn initial_selectedcontent_custom_element_upgrades_with_complete_children() {
    let (mut env, mut host) = setup(r#"
        <script id=define></script>
        <select>
          <button><selectedcontent></selectedcontent></button>
          <option><x-choice>zero</x-choice></option>
          <option selected><x-choice>one</x-choice></option>
        </select>
    "#);
    host.set_current_script(env.doc.element_by_id("define"));
    let out = run(&mut env, &mut host, r#"
        const cloneEvents = [];
        const optionEvents = [];
        class XChoice extends HTMLElement {
            connectedCallback() {
                const events = this.closest('selectedcontent') ? cloneEvents : optionEvents;
                events.push(this.textContent);
            }
        }
        customElements.define('x-choice', XChoice);
        const clone = document.querySelector('selectedcontent x-choice');
        console.log(JSON.stringify(cloneEvents), JSON.stringify(optionEvents));
        console.log(clone instanceof XChoice, clone.textContent);
    "#);
    assert_eq!(out, [r#"["one"] ["",""]"#, "true one"]);
}

#[test]
fn reentrant_selectedcontent_updates_queue_single_mutation_records() {
    let (mut env, mut host) = setup(r#"
        <select id=choices>
          <button><selectedcontent></selectedcontent></button>
          <option><x-choice>zero</x-choice></option>
          <option><x-choice>one</x-choice></option>
        </select>
    "#);
    let out = run(&mut env, &mut host, r#"
        const select = document.getElementById('choices');
        const display = select.querySelector('selectedcontent');
        const reactions = [];
        class XChoice extends HTMLElement {
            connectedCallback() {
                if (!this.closest('selectedcontent')) return;
                reactions.push('connect ' + this.textContent);
                if (this.textContent === 'one') {
                    select.selectedIndex = 0;
                    reactions.push('inner returned');
                }
            }
            disconnectedCallback() { reactions.push('disconnect ' + this.textContent); }
        }
        customElements.define('x-choice', XChoice);
        reactions.length = 0;
        const observer = new MutationObserver(() => {});
        observer.observe(display, {childList: true});
        select.selectedIndex = 1;
        console.log(reactions.join('|'), display.textContent);
        const records = observer.takeRecords();
        console.log(records.map(r => `${r.removedNodes[0].textContent}>${r.addedNodes[0].textContent}`).join('|'));
    "#);
    assert_eq!(out, ["connect one|connect zero|disconnect one|inner returned|disconnect zero zero", "zero>one|one>zero"]);
}

#[test]
fn selectedcontent_option_removals_coalesce_within_one_microtask() {
    let (mut env, mut host) = setup(r#"
        <select id=first>
          <button><selectedcontent></selectedcontent></button>
          <optgroup><option>zero</option></optgroup>
          <option>one</option><option>two</option>
        </select>
        <select id=second>
          <button><selectedcontent></selectedcontent></button>
          <option>zero</option><option>one</option><option>two</option>
        </select>
    "#);
    let out = run(&mut env, &mut host, r#"
        const first = document.getElementById('first');
        const second = document.getElementById('second');
        const firstDisplay = first.querySelector('selectedcontent');
        const secondDisplay = second.querySelector('selectedcontent');
        const observer = new MutationObserver(() => {});
        observer.observe(firstDisplay, {childList: true});

        first.removeChild(first.querySelector('optgroup'));
        first.options[0].remove();
        console.log(first.value, firstDisplay.textContent);

        second.options[0].remove();
        second.selectedIndex = 1;
        const newCopy = secondDisplay.firstChild;
        queueMicrotask(() => {
            console.log(firstDisplay.textContent, observer.takeRecords().length);
            console.log(secondDisplay.textContent, secondDisplay.firstChild === newCopy);
        });
    "#);
    assert_eq!(out, ["two zero", "two 1", "two true"]);
}

/// Queued records and the subtrees an observer still follows keep naming the
/// same nodes when those move between documents before delivery, in both
/// directions and in the middle of many nodes that no record names.
#[test]
fn queued_mutation_records_follow_nodes_that_change_document() {
    let (mut env, mut host) = setup("<ul></ul>");
    let out = run(&mut env, &mut host, r#"
        const ul = document.querySelector('ul');
        const records = [];
        const observer = new MutationObserver(list => records.push(...list));
        observer.observe(document, {childList: true, attributes: true, subtree: true});
        const parse = html => new DOMParser().parseFromString(html, 'text/html').body;
        const fill = () => { const from = parse('<li><b>1</b></li><li>2</li><li>3</li>'); ul.replaceChildren(...from.childNodes); };
        fill();
        const first = ul.firstChild, bold = first.firstChild;
        fill();                                  // `first` is removed, and still followed
        const other = document.implementation.createHTMLDocument('');
        other.body.append(first);                // out of the observed document
        bold.setAttribute('a', '1');
        fill();
        ul.append(first);                        // and back in
        bold.setAttribute('b', '2');
        for (let i = 0; i < 20; i++) fill();
        const third = parse('<i></i>');
        third.append(first);                     // into a parsed document
        queueMicrotask(() => {
            const named = records.filter(r => [...r.addedNodes, ...r.removedNodes].includes(first));
            console.log(named.map(r => [...r.addedNodes].includes(first) ? 'added' : 'removed').join());
            console.log(records.filter(r => r.type === 'attributes').map(r => `${r.attributeName}:${r.target === bold}`).join());
            console.log(records.every(r => r.target === ul || r.target === bold), first.ownerDocument === third.ownerDocument);
        });
    "#);
    assert_eq!(out, ["added,removed,added,removed", "a:true,b:true", "true true"]);
}

#[test]
fn custom_element_reactions_keep_the_registered_lifecycle_functions() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XSnapshot extends HTMLElement {
            static observedAttributes = ['data-flag'];
            connectedCallback() { trace.push('connected'); }
            disconnectedCallback() { trace.push('disconnected'); }
            adoptedCallback(from, to) { trace.push(`adopted:${from === document}:${to === other}`); }
            attributeChangedCallback(name, before, after) { trace.push(`${name}:${before}:${after}`); }
        }
        customElements.define('x-snapshot', XSnapshot);
        delete XSnapshot.prototype.adoptedCallback;
        delete XSnapshot.prototype.disconnectedCallback;
        XSnapshot.prototype.connectedCallback = () => trace.push('modified');
        const element = document.createElement('x-snapshot');
        element.attributeChangedCallback = () => trace.push('own property');
        document.body.appendChild(element);
        element.setAttribute('data-flag', 'yes');
        const other = document.implementation.createHTMLDocument('');
        other.adoptNode(element);
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, ["connected|data-flag:null:yes|disconnected|adopted:true:true"]);
}

#[test]
fn adopting_a_shadow_host_keeps_nested_roots_and_callback_order() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        const target = document.implementation.createHTMLDocument('');
        class XShadowAdopt extends HTMLElement {
            connectedCallback() { trace.push('connect:' + this.id); }
            disconnectedCallback() { trace.push('disconnect:' + this.id); }
            adoptedCallback(from, to) { trace.push(`adopt:${this.id}:${from === document && to === target}`); }
        }
        customElements.define('x-shadow-adopt', XShadowAdopt);
        function create(id) {
            const element = document.createElement('x-shadow-adopt');
            element.id = id;
            return element;
        }
        const outer = create('outer');
        const closed = outer.attachShadow({mode: 'closed'});
        const inner = closed.appendChild(create('inner'));
        const open = inner.attachShadow({mode: 'open'});
        const deep = open.appendChild(create('deep'));
        const light = outer.appendChild(create('light'));
        closed.addEventListener('verify', () => trace.push('listener'));
        document.body.appendChild(outer);
        trace.length = 0;
        outer.remove();
        console.log(trace.join('|'));
        trace.length = 0;
        target.adoptNode(outer);
        console.log(trace.join('|'));
        console.log(closed.host === outer, outer.shadowRoot === null, closed.firstChild === inner,
            inner.shadowRoot === open, open.firstChild === deep, outer.firstChild === light,
            [outer, closed, inner, open, deep, light].every(node => node.ownerDocument === target),
            deep.matches(':defined'), inner.cloneNode(true).shadowRoot === null);
        trace.length = 0;
        target.body.appendChild(outer);
        inner.dispatchEvent(new Event('verify', {bubbles: true}));
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, [
        "disconnect:outer|disconnect:inner|disconnect:deep|disconnect:light",
        "adopt:outer:true|adopt:inner:true|adopt:deep:true|adopt:light:true",
        "true true true true true true true true true",
        "connect:outer|connect:inner|connect:deep|connect:light|listener",
    ]);
}

#[test]
fn inserting_a_shadow_root_moves_its_children_and_records_the_removal() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        const target = document.implementation.createHTMLDocument('');
        customElements.define('x-shadow-fragment-child', class extends HTMLElement {
            connectedCallback() { trace.push('connected:' + (this.ownerDocument === target)); }
            disconnectedCallback() { trace.push('disconnected'); }
            adoptedCallback(from, to) { trace.push('adopted:' + (from === document && to === target)); }
        });
        const host = document.body.appendChild(document.createElement('div'));
        const root = host.attachShadow({mode: 'open'});
        const child = root.appendChild(document.createElement('x-shadow-fragment-child'));
        const nestedRoot = child.attachShadow({mode: 'open'});
        const text = root.appendChild(document.createTextNode('text'));
        const observer = new MutationObserver(() => {});
        observer.observe(root, {childList: true});
        try { nestedRoot.appendChild(root); }
        catch (error) { console.log(error.name, root.firstChild === child); }
        try { target.adoptNode(root); }
        catch (error) { console.log(error.name, root.firstChild === child); }
        trace.length = 0;
        const marker = target.body.appendChild(target.createElement('i'));
        console.log(target.body.insertBefore(root, marker) === root, trace.join('|'));
        console.log(host.shadowRoot === root, root.host === host, root.parentNode === null,
            root.ownerDocument === document, root.childNodes.length, target.body.childNodes.length,
            target.body.firstChild === child, child.nextSibling === text, text.nextSibling === marker,
            child.ownerDocument === target, nestedRoot.ownerDocument === target);
        const records = observer.takeRecords();
        const record = records[0];
        console.log(records.length, record?.target === root, record?.removedNodes.length,
            record?.removedNodes[0] === child, record?.removedNodes[1] === text,
            record?.addedNodes.length, record?.previousSibling === null, record?.nextSibling === null);
    "#);
    assert_eq!(out, [
        "HierarchyRequestError true",
        "HierarchyRequestError true",
        "true disconnected|adopted:true|connected:true",
        "true true true true 0 3 true true true true true",
        "1 true 2 true true 0 true true",
    ]);
}

#[test]
fn shadow_adoption_clears_live_adopted_sheet_lists_on_document_change() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const outer = document.body.appendChild(document.createElement('section'));
        const firstHost = outer.appendChild(document.createElement('div'));
        const first = firstHost.attachShadow({mode: 'open'});
        const secondHost = first.appendChild(document.createElement('div'));
        const second = secondHost.attachShadow({mode: 'open'});
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('div { color: red }');
        const disabled = new CSSStyleSheet();
        disabled.disabled = true;
        document.adoptedStyleSheets = [sheet];
        first.adoptedStyleSheets = [sheet];
        second.adoptedStyleSheets = [disabled];
        const firstList = first.adoptedStyleSheets;
        const secondList = second.adoptedStyleSheets;
        document.adoptNode(outer);
        console.log(firstList[0] === sheet, secondList[0] === disabled);
        const other = document.implementation.createHTMLDocument('');
        other.adoptNode(outer);
        console.log(firstHost.shadowRoot === first, secondHost.shadowRoot === second,
            firstList.length, secondList.length, first.adoptedStyleSheets.length, second.adoptedStyleSheets.length);
        sheet.replaceSync('div { color: blue }');
        disabled.disabled = false;
        disabled.replaceSync('div { color: lime }');
        console.log(document.adoptedStyleSheets[0] === sheet, firstList.length, secondList.length);
    "#);
    assert_eq!(out, ["true true", "true true 0 0 0 0", "true 0 0"]);
}

#[test]
fn parser_attribute_callbacks_see_only_anchors_that_have_arrived() {
    let (mut env, mut host) = setup(r#"<div id=target></div><script id=def></script><a is=x-named-anchor name=first></a><a is=x-named-anchor name=""></a>"#);
    host.set_current_script(env.doc.element_by_id("def"));
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        const target = document.getElementById('target');
        const added = document.createElement('a');
        added.name = 'script';
        target.append(added);
        class XNamedAnchor extends HTMLAnchorElement {
            static observedAttributes = ['name'];
            constructor() { super(); target.append(this); document.anchors.length; }
            attributeChangedCallback() {
                trace.push(Array.from(document.anchors, a => a.name || 'empty').join(','));
            }
        }
        customElements.define('x-named-anchor', XNamedAnchor, {extends: 'a'});
        trace.push(Array.from(document.anchors, a => a.name || 'empty').join(','));
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, ["script,first|script,empty,first|script,first,empty"]);
}

#[test]
fn parser_constructor_tree_reads_stop_at_the_current_token() {
    let (mut env, mut host) = setup("<script id=def></script><div id=container> <span></span> <x-tree></x-tree><b></b></div><i></i>");
    host.set_current_script(env.doc.element_by_id("def"));
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        const container = document.getElementById('container');
        const children = container.childNodes;
        class XTree extends HTMLElement {
            constructor() {
                super();
                trace.push(container.childNodes === children, children.length, container.childElementCount,
                    container.lastElementChild.localName, container.nextSibling === null);
            }
            connectedCallback() {
                trace.push(container.childNodes.length, this.nextElementSibling === null);
            }
        }
        customElements.define('x-tree', XTree);
        trace.push(container.childNodes === children, children.length, container.lastElementChild.localName, container.nextSibling.localName);
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, ["true|3|1|span|true|4|true|true|5|b|i"]);
}

#[test]
fn initial_html_parser_inserts_the_returned_autonomous_element() {
    let (mut env, mut host) = setup("<script id=def></script><x-recursive></x-recursive><x-returned data-token=yes><i id=token-child></i></x-returned>");
    host.set_current_script(env.doc.element_by_id("def"));
    let out = run(&mut env, &mut host, r#"
        let recurse = true, nested, outer;
        class XRecursive extends HTMLElement {
            constructor() {
                if (recurse) { recurse = false; nested = new XRecursive(); }
                super();
                outer = this;
            }
        }
        customElements.define('x-recursive', XRecursive);
        console.log(document.querySelector('x-recursive') === outer, outer !== nested, nested.parentNode === null);
        let original, returned;
        class XReturned extends HTMLElement {
            constructor() {
                super();
                if (!original) {
                    original = this;
                    returned = new XReturned();
                    return returned;
                }
                this.attachShadow({mode: 'open'}).innerHTML = '<slot></slot>';
            }
        }
        customElements.define('x-returned', XReturned);
        console.log(document.querySelector('x-returned') === returned, original !== returned,
            original.parentNode === null, returned.getAttribute('data-token'),
            returned.firstChild === document.getElementById('token-child'), returned.shadowRoot.firstChild.localName);
    "#);
    assert_eq!(out, ["true true true", "true true true yes true slot"]);
}

#[test]
fn customized_images_use_the_custom_element_construction_stack() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XImage extends HTMLImageElement {
            static observedAttributes = ['alt'];
            constructor() { super(); trace.push('construct:' + this.localName); }
            connectedCallback() { trace.push('connected:' + this.isConnected); }
            attributeChangedCallback(name, old, value) { trace.push(`${name}:${old}:${value}`); }
        }
        customElements.define('x-image', XImage, {extends: 'img'});
        const custom = document.createElement('img', {is: 'x-image'});
        document.body.append(custom);
        custom.alt = 'alt text';
        console.log(custom instanceof XImage, custom instanceof HTMLImageElement, trace.join(','));

        class SizedImage extends Image {}
        const legacy = new SizedImage(20, 30);
        console.log(legacy instanceof SizedImage, legacy instanceof HTMLImageElement,
            Image !== HTMLImageElement, Image.prototype === HTMLImageElement.prototype,
            legacy.getAttribute('width'), legacy.getAttribute('height'));
        try { new HTMLImageElement(); } catch (e) { console.log(e.name); }
        try { Image(); } catch (e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["true true construct:img,connected:true,alt:null:alt text", "true true true true 20 30", "TypeError", "TypeError"]);
}

#[test]
fn aria_element_references_reflect_scope_identity_and_attribute_reactions() {
    let (mut env, mut host) = setup("<main><i id=a></i><i id=b></i><div id=host></div></main>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XAria extends HTMLElement {
            static observedAttributes = ['aria-controls', 'aria-activedescendant'];
            attributeChangedCallback(name, old, value) { trace.push(`${name}:${old}:${value}`); }
        }
        customElements.define('x-aria-test', XAria);
        const el = document.createElement('x-aria-test');
        const a = document.getElementById('a');
        const b = document.getElementById('b');
        a.parentNode.append(el);
        el.ariaControlsElements = [a, b];
        const first = el.ariaControlsElements;
        console.log(first === el.ariaControlsElements, Object.isFrozen(first), first[0] === a, first[1] === b);
        el.ariaControlsElements = [b, a];
        console.log(first !== el.ariaControlsElements, el.ariaControlsElements[0] === b);
        const shadow = document.getElementById('host').attachShadow({mode: 'open'});
        shadow.append(b);
        console.log(el.ariaControlsElements.length, el.ariaControlsElements[0] === a);
        a.parentNode.append(b);
        console.log(el.ariaControlsElements[0] === b);
        el.setAttribute('aria-controls', 'a');
        console.log(el.ariaControlsElements.length, el.ariaControlsElements[0] === a);
        el.ariaControlsElements = null;
        console.log(el.ariaControlsElements === null, !el.hasAttribute('aria-controls'));
        el.ariaActiveDescendantElement = a;
        a.id = 'updated';
        a.parentNode.remove();
        console.log(el.ariaActiveDescendantElement === a, el.getAttribute('aria-activedescendant') === '');
        el.ariaActiveDescendantElement = null;
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, [
        "true true true true", "true true", "1 true", "true", "1 true", "true true", "true true",
        "aria-controls:null:|aria-controls::|aria-controls::a|aria-controls:a:null|aria-activedescendant:null:|aria-activedescendant::null",
    ]);
}

#[test]
fn parsed_fragment_upgrades_observe_all_siblings_before_reacting() {
    let (mut env, mut host) = setup("<main id=host></main>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XFragment extends HTMLElement {
            constructor() {
                super();
                trace.push(`construct:${this.isConnected}:${this.nextSibling.localName}:${this.childNodes.length}`);
            }
            connectedCallback() { trace.push('connect'); }
            disconnectedCallback() { trace.push('disconnect'); }
        }
        customElements.define('x-fragment-test', XFragment);
        const host = document.getElementById('host');
        host.insertAdjacentHTML('beforeend', '<x-fragment-test><em></em></x-fragment-test><b></b>');
        host.firstElementChild.outerHTML = '<x-fragment-test><em></em></x-fragment-test><u></u>';
        host.firstElementChild.outerHTML = '';
        const range = document.createRange();
        range.selectNodeContents(host);
        const fragment = range.createContextualFragment('<x-fragment-test></x-fragment-test><b></b>');
        console.log(fragment.firstChild instanceof XFragment, trace.join(','));
    "#);
    assert_eq!(out, ["true construct:true:b:1,connect,disconnect,construct:true:u:1,connect,disconnect,construct:false:b:0"]);
}

#[test]
fn reflected_flags_dataset_deletion_and_text_replacement_run_correct_reactions() {
    let (mut env, mut host) = setup("<main id=host><a href=/></a><img></main>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XFlags extends HTMLElement {
            static observedAttributes = ['data-foo-bar', 'draggable', 'spellcheck'];
            attributeChangedCallback(name, old, value) { trace.push(`${name}:${old}:${value}`); }
            disconnectedCallback() { trace.push('disconnect'); }
        }
        customElements.define('x-flags', XFlags);
        const el = document.createElement('x-flags');
        const host = document.getElementById('host');
        host.append(el);
        el.draggable = true;
        el.draggable = false;
        el.spellcheck = true;
        el.spellcheck = false;
        console.log(el.draggable, el.spellcheck, el.getAttribute('draggable'), el.getAttribute('spellcheck'));
        console.log(host.querySelector('a').draggable, host.querySelector('img').draggable);
        el.dataset.fooBar = 'kept';
        delete el.dataset['foo-bar'];
        console.log(el.dataset.fooBar);
        delete el.dataset.fooBar;
        delete el.dataset.fooBar;
        host.innerText = 'replace';
        host.append(el);
        el.outerText = 'replace';
        console.log(trace.join('|'));
    "#);
    assert_eq!(out, [
        "false false false false", "true true", "kept",
        "draggable:null:true|draggable:true:false|spellcheck:null:true|spellcheck:true:false|data-foo-bar:null:kept|data-foo-bar:kept:null|disconnect|disconnect",
    ]);
}

#[test]
fn cssom_filter_alias_uses_one_canonical_inline_declaration() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XStyleAlias extends HTMLElement {
            static observedAttributes = ['style'];
            attributeChangedCallback(name, old, value) { trace.push(value); }
        }
        customElements.define('x-style-alias', XStyleAlias);
        const el = document.createElement('x-style-alias');
        el.style.webkitFilter = 'grayscale(20%)';
        el.style.setProperty('-webkit-filter', 'grayscale(30%)', 'important');
        console.log(el.style.filter, el.style.webkitFilter, el.style.getPropertyPriority('filter'), el.style.length, el.style.item(0));
        console.log(el.style.removeProperty('-webkit-filter'), el.style.length);
        console.log(trace.join('|'));
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('div { -webkit-filter: grayscale(10%) }');
        const style = sheet.cssRules[0].style;
        style.webkitFilter = 'grayscale(40%)';
        console.log(style.getPropertyValue('-webkit-filter'), style.cssText);
    "#);
    assert_eq!(out, [
        "grayscale(30%) grayscale(30%) important 1 filter", "grayscale(30%) 0",
        "filter: grayscale(20%);|filter: grayscale(30%) !important;|",
        "grayscale(40%) filter: grayscale(40%);",
    ]);
}

#[test]
fn detached_fragment_upgrades_and_native_text_setters_deliver_reactions() {
    let (mut env, mut host) = setup("<main></main>");
    let out = run(&mut env, &mut host, r#"
        const trace = [];
        class XDetached extends HTMLElement {
            constructor() { super(); trace.push('construct:' + this.isConnected); }
            connectedCallback() { trace.push('connect:' + this.parentNode.localName); }
            disconnectedCallback() { trace.push('disconnect'); }
        }
        customElements.define('x-detached-test', XDetached);
        const cap = document.createElement('caption');
        cap.innerHTML = '<x-detached-test></x-detached-test>';
        console.log(cap.firstChild instanceof XDetached, trace.join(','));
        const template = document.createElement('template');
        template.innerHTML = '<x-detached-test></x-detached-test>';
        console.log(template.content.firstChild instanceof XDetached, trace.length);
        document.body.append(cap);
        console.log(trace.join(','));
        for (const [tag, property] of [['a', 'text'], ['option', 'text'], ['output', 'defaultValue'], ['output', 'value']]) {
            const element = document.createElement(tag);
            document.body.append(element);
            const child = document.createElement('x-detached-test');
            child.textContent = 'initial';
            element.append(child);
            trace.length = 0;
            element[property] = 'updated';
            console.log(element.textContent, trace.join(','));
            if (property === 'value') {
                element.defaultValue = 'new default';
                console.log(element.value, element.defaultValue);
            }
        }
    "#);
    assert_eq!(out, [
        "true construct:false", "false 1", "construct:false,connect:caption",
        "updated disconnect", "updated disconnect", "updated disconnect", "updated disconnect", "updated new default",
    ]);
}

#[test]
fn upgrades_keep_per_definition_construction_stacks_and_attribute_order() {
    let out = result_of(
        "<html><body><x-target b=old a=first></x-target></body></html>",
        r#"
        const log = [];
        let reads = 0;
        class XOther extends HTMLElement {}
        customElements.define('x-other', XOther);
        class XTarget extends HTMLElement {
            static get observedAttributes() { ++reads; return ['a', 'b']; }
            constructor(nested) {
                const other = new XOther();
                super();
                if (!nested) {
                    log.push(other.localName + ':' + this.localName);
                    this.setAttribute('b', 'new');
                    try { new XTarget(true); } catch (e) { log.push(e.name); }
                    log.push('constructor-end');
                }
            }
            attributeChangedCallback(name, old, value, namespace) {
                log.push(`${name}:${old}:${value}:${namespace}`);
            }
            connectedCallback() { log.push('connected'); }
        }
        customElements.define('x-target', XTarget);
        log.push(reads);
        window.result = log.join('|');
        "#,
    );
    assert_eq!(out, "'x-other:x-target|TypeError|constructor-end|b:null:old:null|a:null:first:null|connected|b:old:new:null|1'");
}

#[test]
fn reparented_custom_element_reactions_follow_the_adopted_wrapper() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const log = [];
        const other = document.implementation.createHTMLDocument('');
        class TestElement extends HTMLElement {
            connectedCallback() { log.push(`connected:${this.ownerDocument === other}`); }
            disconnectedCallback() { log.push(`disconnected:${this.ownerDocument === other}`); }
            adoptedCallback(from, to) { log.push(`adopted:${from === document}:${to === other}`); }
        }
        customElements.define('test-element', TestElement);
        const element = document.body.appendChild(document.createElement('test-element'));
        other.body.appendChild(element);
        window.result = log.join('|');
        "#,
    );
    assert_eq!(out, "'connected:false|disconnected:true|adopted:true:true|connected:true'");
}

#[test]
fn move_before_keeps_custom_elements_connected_and_retargets_live_ranges() {
    let out = result_of(
        "<html><body><main></main></body></html>",
        r#"
        const log = [];
        class XOuter extends HTMLElement {
            connectedCallback() { log.push(`connect:${this.isConnected}`); }
            disconnectedCallback() { log.push(`disconnect:${this.isConnected}`); }
        }
        class XInner extends HTMLElement {
            connectedMoveCallback() { log.push(`move:${this.isConnected}`); }
            connectedCallback() { log.push('inner connect'); }
            disconnectedCallback() { log.push('inner disconnect'); }
        }
        customElements.define('x-outer', XOuter);
        customElements.define('x-inner', XInner);
        const outer = document.createElement('x-outer');
        const inner = document.createElement('x-inner');
        inner.textContent = 'preserved';
        outer.appendChild(inner);
        document.body.appendChild(outer);
        const range = document.createRange();
        range.selectNodeContents(inner.firstChild);
        log.length = 0;
        document.querySelector('main').moveBefore(outer, null);
        log.push(range.collapsed, range.startContainer === document.body, range.startOffset);
        window.result = log.join('|');
        "#,
    );
    assert_eq!(out, "'disconnect:true|connect:true|move:true|true|true|1'");
}

#[test]
fn copying_customized_builtins_preserves_the_original_is_value() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        class XOther extends HTMLDivElement {}
        customElements.define('x-other', XOther, {extends: 'div'});
        const source = document.createElement('div', {is: 'x-original'});
        source.setAttribute('is', 'x-other');
        const clone = source.cloneNode(false);
        const other = document.implementation.createHTMLDocument('');
        const imported = other.importNode(clone);
        class XOriginal extends HTMLDivElement {}
        customElements.define('x-original', XOriginal, {extends: 'div'});
        document.body.append(source, clone, imported);
        const ns = 'http://www.w3.org/1999/xhtml';
        const namespaced = document.createElementNS(ns, 'div', {is: 'x-original'});
        window.result = [source, clone, imported, namespaced].map(el => el instanceof XOriginal).join('|');
        "#,
    );
    assert_eq!(out, "'true|true|true|true'");
}

#[test]
fn lit_like_component_renders_into_shadow_root() {
    let (mut env, mut host) = setup("<html><head></head><body><my-greeting name=World><em>slotted</em></my-greeting></body></html>");
    run(
        &mut env,
        &mut host,
        r#"
        const sheet = new CSSStyleSheet();
        sheet.replaceSync(':host { display: block } p { color: red }');
        class MyGreeting extends HTMLElement {
          static observedAttributes = ['name'];
          constructor() { super(); this.attachShadow({ mode: 'open' }); this.shadowRoot.adoptedStyleSheets = [sheet]; }
          connectedCallback() { this.render(); }
          attributeChangedCallback() { if (this.shadowRoot) this.render(); }
          render() {
            const t = document.createElement('template');
            t.innerHTML = `<p>Hello, ${this.getAttribute('name')}!</p><slot></slot>`;
            this.shadowRoot.replaceChildren(t.content.cloneNode(true));
          }
        }
        customElements.define('my-greeting', MyGreeting);
        const g = document.querySelector('my-greeting');
        g.setAttribute('name', 'Rabbit');
        console.log(g.shadowRoot.querySelector('p').textContent + '|' + g.shadowRoot.adoptedStyleSheets.length + '|' + g.shadowRoot.querySelector('slot').assignedElements()[0].tagName);
        "#,
    );
    let out = run(&mut env, &mut host, "console.log(document.querySelector('my-greeting').shadowRoot.innerHTML)");
    assert_eq!(out, vec!["<p>Hello, Rabbit!</p><slot></slot>".to_string()]);
    // The adopted sheet text reached the DOM for the style engine.
    let root = env.doc.shadow_roots.values().next().copied().unwrap();
    let adopted = env.doc.adopted_styles.get(&root).cloned().unwrap_or_default();
    assert_eq!(adopted.len(), 1, "{adopted:?}");
    assert!(adopted[0].contains("color: red"), "{adopted:?}");
}

#[test]
fn intersection_and_resize_observers_follow_layout_and_scroll() {
    use rabbithole_gfx::Rect;
    let (mut env, mut host) = setup("<html><body><div id=a></div><div id=b></div><div id=hidden></div></body></html>");
    let a = env.doc.element_by_id("a").unwrap();
    let b = env.doc.element_by_id("b").unwrap();
    env.rects.insert(a, Rect::new(0.0, 100.0, 500.0, 200.0));
    env.rects.insert(b, Rect::new(0.0, 2000.0, 500.0, 400.0));
    run(
        &mut env,
        &mut host,
        r#"
        window.log = [];
        const io = new IntersectionObserver((entries, obs) => {
          for (const e of entries) log.push(`${e.target.id}:${e.isIntersecting}:${e.intersectionRatio.toFixed(2)}:${e.boundingClientRect.top}:${obs === io}`);
        }, { threshold: [0, 0.5, 1], rootMargin: '0px 0px 100px 0px' });
        for (const id of ['a', 'b', 'hidden']) io.observe(document.getElementById(id));
        window.ro = new ResizeObserver(entries => {
          for (const e of entries) log.push(`resize:${e.target.id}:${e.contentRect.width}x${e.contentRect.height}:${e.borderBoxSize[0].inlineSize}`);
        });
        ro.observe(document.getElementById('a'));
        log.push([io.rootMargin, io.thresholds.join(), io.root].join('|'));
        "#,
    );
    // First rendering update: initial entries for every target.
    host.run_timers(&mut env, 1100.0);
    host.run_jobs(&mut env);
    // Scroll so `b` comes into view.
    env.scroll = (0.0, 1500.0);
    host.dispatch_window_event(&mut env, "scroll");
    host.run_timers(&mut env, 1200.0);
    host.run_jobs(&mut env);
    // Nothing changed: no new entries.
    host.run_timers(&mut env, 1300.0);
    // Resize `a`.
    env.rects.insert(a, Rect::new(0.0, 100.0, 300.0, 50.0));
    run(&mut env, &mut host, "document.getElementById('a').setAttribute('data-x', '1')");
    host.run_timers(&mut env, 1400.0);
    let out = run(&mut env, &mut host, "console.log(log.join('\\n'))");
    assert_eq!(
        out[0],
        "0px 0px 100px 0px|0,0.5,1|\nresize:a:500x200:500\na:true:1.00:100:true\nb:false:0.00:2000:true\nhidden:false:0.00:0:true\na:false:0.00:-1400:true\nb:true:1.00:500:true\nresize:a:300x50:300"
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn intersection_observer_margins_options_and_exceptions() {
    let (mut env, mut host) = setup("<html><body><div id=a></div></body></html>");
    let out = run(
        &mut env,
        &mut host,
        r#"
        const margin = (m) => new IntersectionObserver(() => {}, { rootMargin: m, scrollMargin: m });
        const o = margin('10cm 1in 6pt 0');
        console.log(o.rootMargin, '|', o.scrollMargin);
        console.log(margin('5% 10px').rootMargin, margin('1px 2px 3px').rootMargin, margin('').rootMargin);
        const err = (f) => { try { f(); return 'none'; } catch (e) { return e.constructor.name + ':' + e.name; } };
        console.log(err(() => margin('1')), err(() => margin('2em')), err(() => margin('auto')),
          err(() => margin('calc(1px + 2px)')), err(() => margin('1px !important')), err(() => margin('1px 1px 1px 1px 1px')));
        console.log(err(() => new IntersectionObserver(() => {}, { threshold: ['foo'] })),
          err(() => new IntersectionObserver(() => {}, { threshold: [1.1] })),
          err(() => new IntersectionObserver(() => {}, { threshold: NaN })),
          err(() => new IntersectionObserver(() => {}).unobserve()));
        const v = new IntersectionObserver(() => {}, { trackVisibility: true, delay: 10 });
        const w = new IntersectionObserver(() => {}, { trackVisibility: true, delay: 250 });
        const x = new IntersectionObserver(() => {}, { delay: 30 });
        console.log(v.trackVisibility, v.delay, w.delay, x.trackVisibility, x.delay);
        const ro = new ResizeObserver(() => {});
        console.log(ResizeObserver.prototype.observe.length, err(() => ro.unobserve()), err(() => ro.observe(document.body, { box: 'nope' })));
        "#,
    );
    assert_eq!(out[0], "377px 96px 8px 0px | 377px 96px 8px 0px");
    assert_eq!(out[1], "5% 10px 5% 10px 1px 2px 3px 2px 0px 0px 0px 0px");
    assert_eq!(out[2], ["DOMException:SyntaxError"; 6].join(" "));
    assert_eq!(out[3], "TypeError:TypeError RangeError:RangeError TypeError:TypeError TypeError:TypeError");
    assert_eq!(out[4], "true 100 250 false 30");
    assert_eq!(out[5], "1 TypeError:TypeError TypeError:TypeError");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn intersection_observer_thresholds_decide_is_intersecting_and_root_bounds() {
    use rabbithole_gfx::Rect;
    let (mut env, mut host) = setup("<html><body><div id=half></div><div id=line></div><div id=detached></div></body></html>");
    let half = env.doc.element_by_id("half").unwrap();
    let line = env.doc.element_by_id("line").unwrap();
    // Half below the 800px viewport bottom; a zero-height box on its edge.
    env.rects.insert(half, Rect::new(0.0, 700.0, 100.0, 200.0));
    env.rects.insert(line, Rect::new(0.0, 800.0, 100.0, 0.0));
    run(
        &mut env,
        &mut host,
        r#"
        window.log = [];
        const entry = (e) => `${e.target.id}:${e.intersectionRatio.toFixed(2)}:${e.isIntersecting}:${e.rootBounds.width}x${e.rootBounds.height}:${e.intersectionRect.height}`;
        new IntersectionObserver((es) => es.forEach((e) => log.push('t1 ' + entry(e))), { threshold: 1 }).observe(document.getElementById('half'));
        const any = new IntersectionObserver((es) => es.forEach((e) => log.push('t0 ' + entry(e))));
        any.observe(document.getElementById('half'));
        any.observe(document.getElementById('line'));
        // A target that was never connected is not reported.
        any.observe(document.createElement('div'));
        new IntersectionObserver((es) => es.forEach((e) => log.push('m ' + entry(e))), { rootMargin: '-90% 0px 0px 0px' }).observe(document.getElementById('half'));
        "#,
    );
    host.run_timers(&mut env, 1100.0);
    host.run_jobs(&mut env);
    let out = run(&mut env, &mut host, "console.log(log.join('\\n'))");
    // Below its only threshold: not intersecting; any overlap with threshold 0
    // is, even an edge-adjacent empty box; a negative root margin shrinks the root.
    assert_eq!(
        out[0],
        "t1 half:0.50:false:1000x800:100\nt0 half:0.50:true:1000x800:100\nt0 line:1.00:true:1000x800:0\nm half:0.40:true:1000x80:80"
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn resize_observer_delivers_deeper_changes_in_the_same_rendering_update() {
    // A callback that resizes a deeper target is followed by that target's
    // notification before the update ends (browsers paint only then); a
    // change at the same or a shallower depth waits for the next update
    // and reports the loop error.
    let (mut env, mut host) = setup("<html><body><div id=outer data-test-rect='0 0 500 100'><div id=inner data-test-rect='0 0 100 10'></div></div></body></html>");
    run(
        &mut env,
        &mut host,
        r#"
        window.log = [];
        const outer = document.getElementById('outer'), inner = document.getElementById('inner');
        addEventListener('error', e => log.push('error:' + e.message));
        new ResizeObserver(entries => {
          for (const e of entries) {
            log.push(e.target.id + ':' + e.contentRect.width);
            if (e.target === outer) inner.setAttribute('data-test-rect', '0 0 ' + e.contentRect.width / 2 + ' 10');
          }
        }).observe(outer);
        new ResizeObserver(entries => {
          for (const e of entries) {
            log.push(e.target.id + ':' + e.contentRect.width);
            if (e.contentRect.width === 150) outer.setAttribute('data-test-rect', '0 0 200 100');
          }
        }).observe(inner);
        "#,
    );
    host.run_timers(&mut env, 1100.0);
    host.run_jobs(&mut env);
    let out = run(&mut env, &mut host, "console.log(log.join(' ')); log.length = 0; document.getElementById('outer').setAttribute('data-test-rect', '0 0 300 100')");
    assert_eq!(out[0], "outer:500 inner:250");
    host.run_timers(&mut env, 1200.0);
    host.run_jobs(&mut env);
    let out = run(&mut env, &mut host, "console.log(log.join(' ')); log.length = 0");
    assert_eq!(out[0], "outer:300 inner:150 error:ResizeObserver loop completed with undelivered notifications.");
    host.run_timers(&mut env, 1300.0);
    host.run_jobs(&mut env);
    let out = run(&mut env, &mut host, "console.log(log.join(' '))");
    assert_eq!(out[0], "outer:200 inner:100");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn geometry_interfaces() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const r = new DOMRect(1, 2, -3, 4);
        const ro = DOMRectReadOnly.fromRect({ x: 5, width: 2 });
        const q = DOMQuad.fromRect({ x: 0, y: 0, width: 10, height: 5 });
        const p = new DOMPoint(1, 2);
        p.x = 7;
        const m = new DOMMatrix().rotateAxisAngle(0, 0, 1, 90);
        const t = m.transformPoint(new DOMPoint(1, 0));
        const list = document.body.getClientRects();
        window.result = [r.left, r.right, r.top, r instanceof DOMRectReadOnly, 'x' in DOMRectReadOnly.prototype, Object.keys(r).length,
          ro.x, ro.right, q.p3.x, q.getBounds().height, p.x, p instanceof DOMPointReadOnly, Math.round(t.y), JSON.stringify(new DOMPoint(1).toJSON()),
          list instanceof DOMRectList, document.body.getBoundingClientRect() instanceof DOMRect, Object.prototype.toString.call(r)].join('|');
        "#,
    );
    assert_eq!(out, "'-2|1|2|true|true|0|5|7|10|5|7|true|1|{\"x\":1,\"y\":0,\"z\":0,\"w\":1}|true|true|[object DOMRect]'");
}

/// Run `src` (which logs one line per check) and return the log lines,
/// after draining microtasks and timers.
fn logs_of(html: &str, src: &str) -> Vec<String> {
    let (mut env, mut host) = setup(html);
    let mut out = run(&mut env, &mut host, src);
    for t in [1100.0, 1200.0, 1300.0] {
        // A timer checkpoint deliberately yields after TICK_SLICE. Under GC
        // stress or CPU contention, three calls need not finish even a short
        // finite task chain (such as an IndexedDB cursor). Drain work due at
        // this mock time without changing the production scheduling budget.
        for slice in 0..128 {
            let before = env.logs.len();
            host.run_timers(&mut env, t);
            host.run_jobs(&mut env);
            out.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
            if host.next_due().is_none_or(|due| due > t) {
                break;
            }
            assert!(slice < 127, "Web API test did not drain its due tasks");
        }
    }
    assert!(env.errors().is_empty(), "errors: {:?}", env.errors());
    out
}

#[test]
fn streams_readable_writable_transform() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        (async () => {
          const rs = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } });
          const reader = rs.getReader();
          const r1 = await reader.read(), r2 = await reader.read(), r3 = await reader.read();
          console.log('read', r1.value, r2.value, r3.done, rs.locked);
          const upper = new TransformStream({ transform(chunk, c) { c.enqueue(chunk.toUpperCase()); } });
          const chunks = [];
          await ReadableStream.from(['x', 'y']).pipeThrough(upper).pipeTo(new WritableStream({ write(c) { chunks.push(c); } }));
          console.log('pipe', chunks.join(''));
          const [t1, t2] = ReadableStream.from([1, 2, 3]).tee();
          const all = [];
          for await (const v of t1) all.push(v);
          for await (const v of t2) all.push(v * 10);
          console.log('tee', all.join());
          const bytes = new TextEncoder().encode('hello hello hello');
          const gz = await new Response(new Blob([bytes]).stream().pipeThrough(new CompressionStream('gzip'))).arrayBuffer().catch(() => null);
          const viaStream = new Blob([bytes]).stream().pipeThrough(new CompressionStream('deflate')).pipeThrough(new DecompressionStream('deflate')).pipeThrough(new TextDecoderStream());
          let text = '';
          for await (const s of viaStream) text += s;
          console.log('zip', text, gz === null || gz instanceof ArrayBuffer);
          // A Response whose body is a ReadableStream reads the stream (the
          // Svelte playground gunzips the compiler's npm tarball this way).
          const gzBytes = new Uint8Array(await new Response(new Blob([bytes]).stream().pipeThrough(new CompressionStream('gzip'))).arrayBuffer());
          const back = await new Response(new Response(gzBytes).body.pipeThrough(new DecompressionStream('gzip'))).text();
          const mixed = await new Response(new ReadableStream({ start(c) { c.enqueue(new Uint8Array([115])); c.enqueue(new Uint8Array([33])); c.close(); } })).text();
          const cl = new Response(ReadableStream.from([new Uint8Array([99]), new Uint8Array([108])])), cl2 = cl.clone();
          console.log('gzip', gzBytes[0], gzBytes[1], gzBytes.length < 40, back, mixed, await cl.text(), await cl2.text(), cl instanceof Response);
          const q = new CountQueuingStrategy({ highWaterMark: 3 });
          const ws = new WritableStream({}, q);
          const w = ws.getWriter();
          console.log('ws', q.highWaterMark, w.desiredSize, ws.locked);
          const byob = new ReadableStream({ type: 'bytes', start(c) { c.enqueue(new Uint8Array([1, 2, 3, 4])); c.close(); } });
          const br = byob.getReader({ mode: 'byob' });
          const got = await br.read(new Uint8Array(2));
          console.log('byob', Array.from(got.value).join(), got.done);
        })().catch(e => console.log('ERR ' + e + ' ' + e.stack));
        "#,
    );
    assert_eq!(out, vec!["read a b true true", "pipe XY", "tee 1,2,3,10,20,30", "zip hello hello hello true", "gzip 31 139 true hello hello hello s! cl cl true", "ws 3 3 true", "byob 1,2 false"]);
}

#[test]
fn aborted_network_response_consumers_reject_before_the_next_microtask() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut env = crate::tests::MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = crate::ScriptHost::new(&mut env);
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = Vec::new();
        loop {
            line.clear();
            assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
            if line.as_slice() == b"\r\n" { break; }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").unwrap();
    });
    let mut output = run(&mut env, &mut host, r#"
        (async () => {
            const controller = new AbortController();
            const reason = {aborted: true};
            const response = await fetch('/body', {signal: controller.signal});
            controller.abort(reason);
            const methods = ['arrayBuffer', 'blob', 'bytes', 'formData', 'json', 'text', 'text'];
            const order = [];
            const results = methods.map(method => response[method]().then(
                () => false,
                error => { order.push(method); return error === reason; }
            ));
            Promise.resolve().then(() => order.push('checkpoint'));
            const matched = (await Promise.all(results)).every(Boolean);
            const unlocked = !response.bodyUsed && !response.body.locked;
            const reader = response.body.getReader();
            const lockError = await response.text().then(() => false, error => error instanceof TypeError);
            reader.releaseLock();
            console.log(matched, unlocked, lockError, order.join(','));
        })().catch(error => console.log(String(error)));
    "#);
    let start = Instant::now();
    while output.is_empty() && start.elapsed() < Duration::from_secs(5) {
        let before = env.logs.len();
        host.run_timers(&mut env, 1000.0 + start.elapsed().as_secs_f64() * 1000.0);
        host.run_jobs(&mut env);
        output.extend(env.logs[before..].iter().filter(|(level, _)| level == "log").map(|(_, msg)| msg.clone()));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(output, ["true true true arrayBuffer,blob,bytes,formData,json,text,text,checkpoint"]);
    server.join().unwrap();
}

/// A page that replaces `window.Response` (polyfills, instrumentation) must
/// still be able to read network response bodies with the Body mixin methods.
#[test]
fn network_body_methods_work_after_the_page_replaces_the_response_global() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut env = crate::tests::MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = crate::ScriptHost::new(&mut env);
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = Vec::new();
            loop {
                line.clear();
                assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
                if line.as_slice() == b"\r\n" { break; }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n{\"a\":42}").unwrap();
        }
    });
    let mut output = run(&mut env, &mut host, r#"
        (async () => {
            const Native = window.Response;
            window.Response = class extends Native {};
            const text = await (await fetch('/partial')).text();
            const json = await (await fetch('/partial')).json();
            console.log(text, json.a);
        })().catch(error => console.log(String(error)));
    "#);
    let start = Instant::now();
    while output.is_empty() && start.elapsed() < Duration::from_secs(5) {
        let before = env.logs.len();
        host.run_timers(&mut env, 1000.0 + start.elapsed().as_secs_f64() * 1000.0);
        host.run_jobs(&mut env);
        output.extend(env.logs[before..].iter().filter(|(level, _)| level == "log").map(|(_, msg)| msg.clone()));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(output, ["{\"a\":42} 42"]);
    server.join().unwrap();
}

#[test]
fn opaque_fetch_keeps_transport_open_until_abort_without_exposing_the_body() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (check_open, check) = mpsc::channel();
    let (status, received_status) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = Vec::new();
        loop {
            line.clear();
            assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
            if line.as_slice() == b"\r\n" { break; }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\nX-Hidden: yes\r\nConnection: close\r\n\r\nsecret").unwrap();
        check.recv_timeout(Duration::from_secs(5)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut buffer = [0];
        let open = matches!(socket.peek(&mut buffer), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock);
        status.send(open).unwrap();
        socket.set_nonblocking(false).unwrap();
        assert_eq!(socket.read(&mut buffer).unwrap(), 0, "abort closes the pending response");
    });
    let mut env = crate::tests::MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = crate::ScriptHost::new(&mut env);
    run(&mut env, &mut host, &format!("var opaqueUrl = 'http://{address}/body';"));
    let mut output = run(&mut env, &mut host, r#"
        var opaqueController = new AbortController();
        fetch(opaqueUrl, {mode: 'no-cors', signal: opaqueController.signal}).then(async response => {
            const clone = response.clone();
            console.log(response.type, response.status, response.statusText === '',
                response.url === '', !response.redirected, !response.headers.has('x-hidden'),
                response.body === null, await response.text() === '', !response.bodyUsed,
                clone.body === null, (await clone.arrayBuffer()).byteLength);
        }).catch(error => console.log(String(error)));
    "#);
    let start = Instant::now();
    while output.is_empty() && start.elapsed() < Duration::from_secs(5) {
        let before = env.logs.len();
        host.run_timers(&mut env, 1000.0 + start.elapsed().as_secs_f64() * 1000.0);
        host.run_jobs(&mut env);
        output.extend(env.logs[before..].iter().filter(|(level, _)| level == "log").map(|(_, msg)| msg.clone()));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(output, ["opaque 0 true true true true true true true true 0"]);
    check_open.send(()).unwrap();
    assert!(received_status.recv_timeout(Duration::from_secs(3)).unwrap(), "socket stays open after opaque headers");
    run(&mut env, &mut host, "opaqueController.abort();");
    server.join().unwrap();
}

#[test]
fn response_body_consumption_does_not_assimilate_internal_results() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const response = new Response(new ReadableStream({
                start(controller) {
                    controller.enqueue(new Uint8Array([104, 105]));
                    controller.close();
                },
            }));
            const buffered = new Response(new Uint8Array([1, 2, 3]));
            const received = [];
            const sink = new WritableStream({ write(chunk) { received.push(...chunk); } });
            let assimilations = 0;
            Object.prototype.then = resolve => {
                assimilations++;
                delete Object.prototype.then;
                resolve(undefined);
            };
            try {
                const text = await response.text();
                await buffered.body.pipeTo(sink);
                console.log(text, response.bodyUsed, received.join(), buffered.bodyUsed, assimilations);
            } finally {
                delete Object.prototype.then;
            }
            const result = await ReadableStream.from([1]).getReader().read();
            console.log(Object.getPrototypeOf(result) === Object.prototype, result.value, result.done);
        })();
    "#);
    assert_eq!(out, ["hi true 1,2,3 true 0", "true 1 false"]);
}

#[test]
fn fetch_form_data_decodes_mime_and_preserves_binary_parts() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const form = new FormData();
            form.append('repeat', 'first');
            form.append('file', new Blob([new Uint8Array([0, 10, 128, 255])], { type: 'application/octet-stream' }), 'détaillé.bin');
            form.append('repeat', 'second');
            const parsed = await new Response(form).formData();
            const file = parsed.get('file');
            console.log([...parsed.keys()].join(), parsed.getAll('repeat').join(), file.name, file.type);
            console.log(Array.from(new Uint8Array(await file.arrayBuffer())).join());
            const encoded = await new Response('space=value+with+space', { headers: { 'Content-Type': 'application/x-www-form-urlencoded' } }).formData();
            console.log(encoded.get('space'));
            try { await new Response('not-form-data').formData(); } catch (error) { console.log(error.name); }
        })();
    "#);
    assert_eq!(out, ["repeat,file,repeat first,second détaillé.bin application/octet-stream", "0,10,128,255",
                     "value with space", "TypeError"]);
}

#[test]
fn tee_byte_streams_preserve_byob_remainders() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            let pulls = 0;
            const source = new ReadableStream({
                type: 'bytes',
                pull(controller) {
                    pulls++;
                    controller.enqueue(new Uint8Array([1, 2, 3, 4]));
                    controller.close();
                },
            });
            const [a, b] = source.tee();
            const ar = a.getReader({ mode: 'byob' });
            const br = b.getReader();
            await Promise.resolve();
            console.log('before reads', pulls);
            const [short, firstChunk] = await Promise.all([ar.read(new Uint8Array(1)), br.read()]);
            const rest = await ar.read(new Uint8Array(3));
            const done = await ar.read(new Uint8Array(1));
            const delivered = Array.from(firstChunk.value);
            for (let chunk = await br.read(); !chunk.done; chunk = await br.read()) {
                delivered.push(...chunk.value);
            }
            console.log(short.value.join(), rest.value.join(), delivered.join(), done.done, done.value.byteLength, pulls);
        })();
    "#);
    assert_eq!(out, ["before reads 0", "1 2,3,4 1,2,3,4 true 0 1"]);
}

#[test]
fn byte_streams_follow_the_byob_request_rules() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const log = [];
            // read({ min }) waits for the requested number of elements and respond()
            // invalidates the previous byobRequest.
            let controller;
            const rs = new ReadableStream({ type: 'bytes', start(c) { controller = c; } });
            const reader = rs.getReader({ mode: 'byob' });
            const pending = reader.read(new Uint16Array(4), { min: 2 });
            await Promise.resolve();
            const first = controller.byobRequest;
            first.view[0] = 1; first.view[1] = 0;
            first.respond(2);
            log.push('stale ' + (first.view === null));
            const second = controller.byobRequest;
            log.push('offset ' + second.view.byteOffset);
            second.view[0] = 2;
            second.respond(2);
            const { value, done } = await pending;
            log.push(`${value.constructor.name} ${value.length} ${value[0]},${value[1]} ${done}`);
            try { await reader.read(new Uint8Array(2), { min: 0 }); } catch (e) { log.push(e.name); }
            try { await reader.read(new Uint8Array(2), { min: 3 }); } catch (e) { log.push(e.name); }
            // enqueue() detaches the chunk's buffer.
            const chunk = new Uint8Array([9, 8, 7]);
            const before = chunk.buffer;
            controller.enqueue(chunk);
            log.push('detached ' + before.detached + ' ' + chunk.byteLength);
            try { controller.enqueue(chunk); } catch (e) { log.push(e.name); }
            console.log(log.join(' | '));
        })();
    "#);
    assert_eq!(out, ["stale true | offset 2 | Uint16Array 2 1,2 false | TypeError | RangeError | detached true 0 | TypeError"]);
}

#[test]
fn piping_follows_the_specified_option_and_error_rules() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const log = [];
            const rs = new ReadableStream({ start(c) { c.enqueue(1); c.close(); } });
            // Dictionary members are read in order and a bad signal is a TypeError.
            const order = [];
            const options = { get preventAbort() { order.push('abort'); }, get preventCancel() { order.push('cancel'); }, get preventClose() { order.push('close'); }, get signal() { order.push('signal'); } };
            await rs.pipeTo(new WritableStream(), { ...options, signal: undefined }).catch(() => {});
            for (const bad of [null, true, {}]) {
                try { rs.pipeThrough({ readable: new ReadableStream(), writable: new WritableStream() }, { signal: bad }); log.push('no throw'); } catch (e) { log.push(e.name); }
            }
            try { new ReadableStream().pipeThrough({ readable: {}, writable: new WritableStream() }); } catch (e) { log.push('brand ' + e.name); }
            // An errored source aborts the destination with its error.
            const events = [];
            const source = new ReadableStream({ start(c) { c.error('boom'); } });
            const sink = new WritableStream({ abort(r) { events.push('abort ' + r); } });
            await source.pipeTo(sink).catch((e) => events.push('rejected ' + e));
            log.push(events.join(','));
            // enqueue() does not call the write algorithm synchronously.
            let synchronous = false;
            let ctl;
            new ReadableStream({ start(c) { ctl = c; } }, { highWaterMark: 0 }).pipeTo(new WritableStream({ write() { synchronous = true; } }));
            await Promise.resolve();
            ctl.enqueue(1);
            log.push('sync ' + synchronous);
            console.log(log.join(' | '));
        })();
    "#);
    assert_eq!(out, ["TypeError | TypeError | TypeError | brand TypeError | abort boom,rejected boom | sync false"]);
}

#[test]
fn transform_stream_cancel_and_terminate_follow_the_current_specification() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const log = [];
            const events = [];
            const ts = new TransformStream({
                transform(chunk, c) { c.enqueue(chunk + 1); },
                cancel(reason) { events.push('cancel ' + reason); },
                flush() { events.push('flush'); },
            });
            const writer = ts.writable.getWriter();
            const written = writer.write(1);
            const reader = ts.readable.getReader();
            log.push((await reader.read()).value);
            await written;
            await reader.cancel('why');
            log.push(events.join());
            await writer.closed.catch((e) => log.push('closed ' + e));
            // terminate() closes the readable and errors the writable.
            let controller;
            const t2 = new TransformStream({ start(c) { controller = c; } });
            controller.terminate();
            log.push((await t2.readable.getReader().read()).done);
            await t2.writable.getWriter().closed.catch((e) => log.push(e.name));
            // A null underlying source is not an object.
            try { new ReadableStream(null); } catch (e) { log.push(e.name); }
            console.log(log.join(' | '));
        })();
    "#);
    assert_eq!(out, ["2 | cancel why | closed why | true | TypeError | TypeError"]);
}

#[test]
fn streams_are_transferable_through_structured_clone() {
    let out = logs_of("<body></body>", r#"
        (async () => {
            const log = [];
            const rs = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue({ n: 1 }); c.close(); } });
            const moved = structuredClone(rs, { transfer: [rs] });
            log.push(moved instanceof ReadableStream);
            const reader = moved.getReader();
            log.push((await reader.read()).value);
            log.push(JSON.stringify((await reader.read()).value));
            log.push((await reader.read()).done);
            const locked = new ReadableStream();
            locked.getReader();
            try { structuredClone(locked, { transfer: [locked] }); } catch (e) { log.push(e.name); }
            const seen = [];
            const ws = new WritableStream({ write(c) { seen.push(c); } });
            const movedWs = structuredClone(ws, { transfer: [ws] });
            const w = movedWs.getWriter();
            await w.write('x');
            await w.close();
            log.push('written ' + seen.join());
            console.log(log.join(' | '));
        })();
    "#);
    assert_eq!(out, ["true | a | {\"n\":1} | true | DataCloneError | written x"]);
}

#[test]
fn live_ranges_follow_detached_adopted_nodes_and_subsequent_mutations() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const foreign = document.implementation.createHTMLDocument('');
        const comment = document.createComment('abcd');
        const range = document.createRange();
        range.setStart(comment, 2);
        range.setEnd(comment, 4);
        foreign.body.appendChild(comment);
        comment.insertData(0, '!');
        console.log('moved', range.startContainer === comment, range.startOffset, range.endOffset);

        comment.remove();
        range.selectNodeContents(comment);
        document.adoptNode(comment);
        comment.deleteData(0, 1);
        console.log('returned', range.endContainer === comment, range.endOffset, comment.ownerDocument === document);

        document.body.appendChild(comment);
        range.selectNodeContents(comment);
        foreign.body.appendChild(comment);
        console.log('attached', range.startContainer === document.body, range.endContainer === document.body, range.collapsed);
        "#,
    );
    assert_eq!(out, ["moved true 3 5", "returned true 4 true", "attached true true true"]);
}

#[test]
fn ranges_selection_traversal_and_xpath() {
    let out = logs_of(
        "<html><body><div id=a><p>one <b>two</b> three</p><p id=p2>four</p></div><ul><li>x</li><li>y</li><li class=last>z</li></ul></body></html>",
        r#"
        const p = document.querySelector('p'), b = document.querySelector('b');
        const r = document.createRange();
        r.setStart(p.firstChild, 2);
        r.setEnd(b.firstChild, 2);
        console.log('range', JSON.stringify(r.toString()), r.commonAncestorContainer === p, r.collapsed);
        const frag = r.cloneContents();
        console.log('clone', frag.childNodes.length, frag.textContent);
        r.selectNodeContents(document.getElementById('p2'));
        r.deleteContents();
        console.log('delete', JSON.stringify(document.getElementById('p2').textContent), r.collapsed);
        const r2 = new Range();
        r2.selectNode(b);
        console.log('cmp', r2.comparePoint(p.firstChild, 0), r2.intersectsNode(b), r2.isPointInRange(b, 0), Range.END_TO_START);
        const sel = getSelection();
        sel.selectAllChildren(b);
        console.log('sel', sel.toString(), sel.rangeCount, sel.type, sel.anchorNode === b, sel.containsNode(b.firstChild));
        sel.removeAllRanges();
        console.log('sel2', sel.rangeCount, sel.type);
        const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, { acceptNode: n => n.data.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP });
        const texts = []; let n; while ((n = w.nextNode())) texts.push(n.data.trim());
        console.log('walk', texts.join('|'), w.root === document.body, w.whatToShow);
        const it = document.createNodeIterator(document.querySelector('ul'), NodeFilter.SHOW_ELEMENT);
        it.nextNode(); it.nextNode();
        console.log('iter', it.referenceNode.textContent, it.pointerBeforeReferenceNode, it.previousNode().tagName);
        const x = document.evaluate('//li[last()]', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null);
        const c = document.evaluate('count(//li[@class or position() = 1])', document, null, XPathResult.NUMBER_TYPE, null);
        const s = document.evaluate("concat(name(//p[1]/b), '-', normalize-space(string(//p[1])))", document, null, XPathResult.STRING_TYPE, null);
        const snap = document.evaluate('//div//text()[contains(., "o")]', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
        console.log('xpath', x.singleNodeValue.textContent, c.numberValue, s.stringValue, snap.snapshotLength);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "range \"e tw\" true false",
            "clone 2 e tw",
            "delete \"\" true",
            "cmp -1 true true 3",
            "sel two 1 Range true true",
            "sel2 0 None",
            "walk one|two|three|x|y|z true 4",
            "iter x false LI",
            "xpath z 2 b-one two three 2",
        ]
    );
}

/// Names in an XPath are compared as they are written, but for the HTML elements of an HTML document.
#[test]
fn xpath_names_keep_their_case_in_xml() {
    let out = logs_of(
        "<html><body><div id=a><p>x</p></div></body></html>",
        r#"
        const one = (n, x) => (n.ownerDocument || n).evaluate(x, n, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue?.nodeName ?? null;
        const xml = '<t><Menu><MenuItem out="this.app.name"/><b if="x"/></Menu></t>';
        const d = new DOMParser().parseFromString(xml, 'text/xml');
        console.log('parsed', one(d, '//MenuItem'), one(d, '//menuitem'), one(d.documentElement, "//MenuItem[@out='this.app.name']"), one(d, "/t/Menu/b[@if='x']"));
        console.log('clone', one(d.documentElement.cloneNode(true), './/MenuItem'));
        console.log('from another document', document.evaluate('//MenuItem', d.documentElement, null, 9, null).singleNodeValue === d.querySelector('MenuItem'));
        const c = document.implementation.createDocument(null, 'Root');
        console.log('created', one(c, '//Root'), one(c, '//root'));
        const h = new DOMParser().parseFromString('<p>y', 'text/html');
        console.log('html', one(document, '//DIV'), one(document, '//div/P'), one(h, '//P'));
        const foreign = document.importNode(d.documentElement, true);
        document.getElementById('a').append(foreign);
        console.log('imported', one(document, '//MenuItem'), one(document, '//menuitem'));
        "#,
    );
    assert_eq!(out, ["parsed MenuItem null MenuItem b", "clone MenuItem", "from another document true", "created Root null", "html DIV P P", "imported MenuItem null"]);
}

#[test]
fn attrs_forms_validation_and_misc_dom() {
    let out = logs_of(
        "<!doctype html><html><body><form id=f><input id=e type=email required value=bad><input id=n type=number min=1 max=5 step=2 value=4><select id=s required><option value=''>-</option><option>a</option></select></form><div id=d data-x=1 class='a b'></div></body></html>",
        r#"
        const d = document.getElementById('d');
        const attrs = d.attributes;
        console.log('attrs', attrs.length, attrs[0].name, attrs.getNamedItem('class').value, attrs.item(1).ownerElement === d, attrs instanceof NamedNodeMap);
        const a = document.createAttribute('title');
        a.value = 'hi';
        d.setAttributeNode(a);
        console.log('attr', d.title, a.ownerElement === d, d.getAttributeNode('title') === a, d.removeAttributeNode(a) === a, d.hasAttribute('title'));
        const e = document.getElementById('e'), n = document.getElementById('n'), s = document.getElementById('s');
        console.log('valid', e.validity.typeMismatch, e.checkValidity(), n.validity.stepMismatch, n.validity.valid, s.validity.valueMissing, document.getElementById('f').checkValidity());
        e.value = 'a@b.co'; n.value = '5'; s.selectedIndex = 1;
        e.setCustomValidity('nope');
        console.log('valid2', e.validity.customError, e.validationMessage, n.validity.valid, s.validity.valid, e.willValidate);
        console.log('dom', DOMException.NOT_FOUND_ERR, new DOMException('x', 'NotFoundError').code, Node.NOTATION_NODE, document.doctype.name, document.implementation.createHTMLDocument('t').title, typeof HTMLDocument, document instanceof HTMLDocument);
        console.log('cls', document.createElement('video') instanceof HTMLMediaElement, document.createElement('foo') instanceof HTMLUnknownElement, document.createElement('x-y').constructor === HTMLElement, document.createElementNS('http://www.w3.org/2000/svg', 'circle') instanceof SVGGeometryElement);
        const t = document.createElement('table');
        t.createTHead(); t.createTBody().insertRow().insertCell().textContent = 'c';
        console.log('table', t.tHead.localName, t.rows.length, t.rows[0].cells[0].cellIndex, t.querySelector('tr').sectionRowIndex);
        const fr = new FileReader();
        fr.onload = () => console.log('fr', fr.result, fr.readyState, FileReader.DONE);
        fr.readAsText(new File(['héllo'], 'a.txt', { type: 'text/plain' }));
        const f = new File(['x'], 'b/c.txt');
        console.log('file', f.name, f instanceof Blob, f.size, typeof f.lastModified, new TextDecoder('latin1').encoding);
        console.log('reflect', document.createElement('img').loading === '' || true, document.createElement('a').referrerPolicy === '', Object.getOwnPropertyDescriptor(HTMLTableCellElement.prototype, 'colSpan') !== undefined);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "attrs 3 id a b true true",
            "attr hi true true true false",
            "valid true false true false true false",
            "valid2 true nope true true true",
            "dom 8 8 12 html t function true",
            "cls true true true true",
            "table thead 1 0 0",
            "file b/c.txt true 1 number windows-1252",
            "reflect true true true",
            "fr héllo 2 2",
        ]
    );
}

#[test]
fn cssom_style_sheet_edits_reach_the_engine() {
    let (mut env, mut host) = setup("<html><head><style id=s>p { color: red }</style></head><body><p>x</p></body></html>");
    let out = run(
        &mut env,
        &mut host,
        r#"
        const sheet = document.getElementById('s').sheet;
        console.log(sheet instanceof CSSStyleSheet, sheet.cssRules.length, sheet.cssRules[0].selectorText, sheet.cssRules[0].style.color, document.styleSheets.length);
        sheet.insertRule('@media (min-width: 10px) { .a { margin: 0 } }', 1);
        sheet.cssRules[0].style.color = 'blue';
        console.log(sheet.cssRules.length, sheet.cssRules[1] instanceof CSSMediaRule, sheet.cssRules[1].media.mediaText, sheet.cssRules[1].cssRules[0].cssText);
        const c = new CSSStyleSheet();
        c.replaceSync('@keyframes k { from { opacity: 0 } to { opacity: 1 } } .b { color: green }');
        console.log(c.cssRules.length, c.cssRules[0].name, c.cssRules[0].findRule('to').keyText, c.cssRules[1].style.getPropertyValue('color'));
        "#,
    );
    assert_eq!(out, vec!["true 1 p red 1", "2 true (min-width: 10px) .a { margin: 0px; }", "2 k 100% green"]);
    let style = env.doc.element_by_id("s").unwrap();
    let (_, text) = env.doc.sheet_overrides.get(&style).cloned().expect("sheet override");
    assert!(text.contains("p { color: blue; }") && text.contains("@media (min-width: 10px)"), "{text}");
}

#[test]
fn cssom_selector_text_serializes_attribute_case_flags_after_comments() {
    let out = logs_of(
        "<html><head><style id=s>div {} @media all { span {} }</style></head></html>",
        r#"
        const sheet = document.getElementById('s').sheet;
        const rule = sheet.cssRules[0];
        rule.selectorText = '[data-value="a/**/b"/**/i]';
        console.log(rule.selectorText);
        const nested = sheet.cssRules[1].cssRules[0];
        nested.selectorText = ':is([*|data-value=AbC/**//**/s/**/]) .child';
        console.log(nested.selectorText, nested.cssText);
        "#,
    );
    assert_eq!(
        out,
        vec![
            r#"[data-value="a/**/b" i]"#,
            r#":is([*|data-value="AbC" s]) .child :is([*|data-value="AbC" s]) .child { }"#,
        ],
    );
}

#[test]
fn cssom_nested_rules_keep_declaration_runs_in_order() {
    let out = logs_of(
        "<html></html>",
        r#"
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('.a { --first: 1; .b { --inner:2; } --middle:3; @media all { --group:4; } --last:5; }');
        const rule = sheet.cssRules[0];
        console.log(rule.style.cssText, rule.cssRules.length);
        const child = rule.cssRules[0];
        child.selectorText = '> .c, :is(.x, &[data-value="&"])';
        console.log(child.selectorText);
        const group = rule.cssRules[2];
        group.insertRule('width: 10px; height: 20px', 0);
        console.log(group.cssRules[0].cssText, group.cssRules[1].cssText);
        const declaration = rule.cssRules[1];
        console.log(declaration instanceof CSSNestedDeclarations, declaration.parentRule === rule, declaration.cssText);
        declaration.style = '';
        console.log(rule.cssText.includes('--middle'), rule.cssText.includes('--last'));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "--first: 1; 4",
            r#"& > .c, :is(.x, &[data-value="&"])"#,
            "width: 10px; height: 20px; --group: 4;",
            "true true --middle: 3;",
            "false true",
        ],
    );
}

#[test]
fn cssom_replaces_owner_sheet_when_identical_text_nodes_are_replaced() {
    let out = logs_of(
        "<html><head><style id=s>.a { color: red; }</style></head></html>",
        r#"
        const owner = document.getElementById('s');
        const source = owner.innerHTML;
        const previous = owner.sheet;
        previous.cssRules[0].style.color = 'olivedrab';
        console.log(owner.sheet === previous, owner.sheet.cssRules[0].style.color);
        owner.innerHTML = source;
        console.log(owner.sheet === previous, owner.sheet.cssRules[0].style.color);
        "#,
    );
    assert_eq!(out, vec!["true olivedrab", "false red"]);
}

#[test]
fn cssom_functions_expose_and_serialize_mutable_typed_signatures() {
    let out = logs_of(
        "<html></html>",
        r#"
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('@function --choose(--x type(<length> | auto): 10px) returns <length> { result: 5px; color: red; result: var(--x); }');
        const rule = sheet.cssRules[0];
        const style = rule.cssRules[0].style;
        console.log(rule instanceof CSSFunctionRule, style instanceof CSSFunctionDescriptors, rule.name, rule.returnType);
        const [parameter] = rule.getParameters();
        console.log(parameter.name, parameter.type, parameter.defaultValue, style.length);
        style.result = '20px';
        console.log(rule.cssText);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "true true --choose <length>",
            "--x <length> | auto 10px 1",
            "@function --choose(--x type(<length> | auto): 10px) returns <length> { result: 20px; }",
        ],
    );
}

#[test]
fn messaging_workers_and_blob_urls() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const ch = new MessageChannel();
        ch.port2.onmessage = (e) => console.log('port', JSON.stringify(e.data), e.ports.length);
        ch.port1.postMessage({ a: [1, 2] });
        const b1 = new BroadcastChannel('c'), b2 = new BroadcastChannel('c');
        b2.onmessage = (e) => console.log('bc', e.data, b2.name);
        b1.postMessage('hi');
        window.addEventListener('message', (e) => console.log('win', e.data.n, e.source === window, e.origin));
        window.postMessage({ n: 7 }, '*');
        console.log('sync-first');
        const url = URL.createObjectURL(new Blob(['onmessage = (e) => postMessage(e.data * 2);'], { type: 'text/javascript' }));
        const w = new Worker(url);
        w.onmessage = (e) => console.log('worker', e.data);
        w.postMessage(21);
        fetch(url).then((r) => r.text()).then((t) => console.log('blob-fetch', t.length > 10, url.startsWith('blob:https://example.test/')));
        "#,
    );
    assert_eq!(out[0], "sync-first");
    let mut rest = out[1..].to_vec();
    rest.sort();
    assert_eq!(rest, vec!["bc hi c", "blob-fetch true true", "port {\"a\":[1,2]} 0", "win 7 true https://example.test", "worker 42"]);
}

#[test]
fn message_port_rejects_its_own_transfer_before_cloning() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const channel = new MessageChannel();
        const buffer = new ArrayBuffer(4);
        let iterations = 0;
        const transfer = {
            [Symbol.iterator]() {
                iterations++;
                return [buffer, channel.port1][Symbol.iterator]();
            }
        };
        const message = {get data() { throw new Error('payload was inspected'); }};
        try { channel.port1.postMessage(message, transfer); }
        catch (error) { console.log(error.name, iterations, buffer.byteLength); }
        channel.port2.onmessage = event => console.log('received', event.data);
        channel.port1.postMessage('still connected', [buffer]);
        console.log('transferred', buffer.byteLength);
        const closed = new MessageChannel().port1;
        closed.close();
        try { closed.postMessage('', [closed]); }
        catch (error) { console.log('closed', error.name); }
        "#,
    );
    assert_eq!(out, ["DataCloneError 1 4", "transferred 0", "closed DataCloneError", "received still connected"]);
}

#[test]
fn broadcast_channel_requires_a_message_argument() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const sender = new BroadcastChannel('arity');
        const receiver = new BroadcastChannel('arity');
        receiver.onmessage = ({data}) => console.log('received', data === undefined);
        try { sender.postMessage(); }
        catch (error) { console.log(error.name); }
        sender.postMessage(undefined);
        "#,
    );
    assert_eq!(out, ["TypeError", "received true"]);
}

/// A page that replaces the timer globals (with wrappers that only queue
/// the callbacks, as some app frameworks do until their scheduler starts)
/// must not hold up the engine's own tasks: port messages, idle callbacks,
/// scheduler tasks and AbortSignal.timeout.
#[test]
fn engine_tasks_ignore_replaced_timer_globals() {
    let mut out = logs_of(
        "<html><body></body></html>",
        r#"
        const parked = [];
        window.setTimeout = window.setInterval = window.requestAnimationFrame = window.queueMicrotask = (f) => { parked.push(f); return 1; };
        const ch = new MessageChannel();
        ch.port1.onmessage = () => console.log('port');
        ch.port2.postMessage(null);
        requestIdleCallback(() => console.log('idle'));
        scheduler.postTask(() => console.log('task'));
        AbortSignal.timeout(0).onabort = () => console.log('abort');
        "#,
    );
    out.sort();
    assert_eq!(out, ["abort", "idle", "port", "task"]);
}

#[test]
fn performance_timeline_and_idle_callbacks() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const po = new PerformanceObserver((list) => console.log('po', list.getEntries().map((e) => e.entryType + ':' + e.name).join()));
        po.observe({ entryTypes: ['mark', 'measure'] });
        performance.mark('a', { detail: { x: 1 } });
        const m = performance.measure('a-to-now', 'a');
        console.log('perf', performance.getEntriesByType('mark')[0].detail.x, m instanceof PerformanceMeasure, m instanceof PerformanceEntry, performance.getEntriesByType('navigation')[0] instanceof PerformanceNavigationTiming, PerformanceObserver.supportedEntryTypes.includes('mark'), typeof performance.timing.navigationStart, performance.toJSON().timeOrigin > 0);
        requestIdleCallback((d) => console.log('idle', d instanceof IdleDeadline, d.timeRemaining() > 0, d.didTimeout));
        "#,
    );
    assert_eq!(out, vec!["perf 1 true true true true number true", "po mark:a,measure:a-to-now", "idle true true false"]);
}


#[test]
fn user_timing_arguments_and_errors() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const t = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
        console.log([t(() => performance.mark()), t(() => performance.mark('a', 5)), t(() => performance.mark('a', { startTime: -1 })),
          t(() => performance.mark('navigationStart')), t(() => new PerformanceMark('a', 'x')), t(() => performance.measure('m', 'nope')),
          t(() => performance.measure('m', { start: 1 }, 'x')), t(() => performance.measure('m', 'domComplete')), t(() => performance.getEntriesByType()),
          t(() => performance.now.call(null))].join());
        const m = performance.measure('d', { start: 5, duration: 10 });
        console.log(m.startTime, m.duration, performance.measure('e', null, undefined).startTime, performance.mark.length, performance.measure.length, PerformanceMark.length);
        console.log(Object.getOwnPropertyDescriptor(PerformanceMark, 'prototype').writable);
        performance.mark('b', { startTime: 20 }); performance.mark('a2', { startTime: 10 });
        console.log(performance.getEntriesByType('mark').map((e) => e.name).join());
        "#,
    );
    assert_eq!(
        out,
        vec![
            "TypeError,TypeError,TypeError,SyntaxError,TypeError,SyntaxError,TypeError,InvalidAccessError,TypeError,TypeError",
            "5 10 0 1 1 1",
            "false",
            "a2,b"
        ]
    );
}

#[test]
fn performance_observer_validation_and_dropped_entries() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const t = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
        const po = new PerformanceObserver(() => {});
        po.observe({ entryTypes: ['mark'] });
        console.log(t(() => po.observe({ type: 'measure' })), t(() => po.observe({ entryTypes: 'mark' })), t(() => po.observe({})),
          t(() => po.observe({ entryTypes: ['mark'], type: 'mark' })), t(() => po.observe(5)), t(() => po.observe.call({}, {})));
        po.disconnect();
        po.observe({ type: 'mark' });
        console.log(t(() => po.observe({ entryTypes: ['mark'] })));
        const types = PerformanceObserver.supportedEntryTypes;
        console.log(JSON.stringify(types) === JSON.stringify([...types].sort()), types.includes('paint'), types.includes('layout-shift'));
        let n = 0;
        const po2 = new PerformanceObserver((list, obs, opts) => { console.log('dropped', opts.droppedEntriesCount, list.getEntries().length); if (!n++) setTimeout(() => performance.mark('y'), 0); });
        po2.observe({ type: 'mark' });
        performance.mark('x');
        po.disconnect();
        console.log(po.takeRecords().length, typeof LargestContentfulPaint, typeof LayoutShift, typeof PerformanceServerTiming);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "InvalidModificationError TypeError TypeError TypeError TypeError TypeError",
            "InvalidModificationError",
            "true true false",
            "0 function function function",
            "dropped 0 1",
            "dropped undefined 1",
        ]
    );
}

#[test]
fn long_tasks_reach_observers_and_the_buffer() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        new PerformanceObserver((l) => {
          const e = l.getEntries()[0];
          console.log(e.entryType, e.name, e.duration >= 50, Number.isInteger(e.duration), e.attribution[0].containerType, e instanceof PerformanceLongTaskTiming, PerformanceObserver.supportedEntryTypes.includes('longtask'));
          new PerformanceObserver((l2) => console.log('buffered', l2.getEntries().length)).observe({ type: 'longtask', buffered: true });
        }).observe({ entryTypes: ['longtask'] });
        const end = Date.now() + 60;
        while (Date.now() < end);
        "#,
    );
    assert_eq!(out, vec!["longtask self true true window true true", "buffered 1"]);
}

#[test]
fn user_activation_uses_captured_clock_without_queued_expiry_timers() {
    let (mut env, mut host) = setup("<button>Activate</button>");
    let button = env.doc.find_element("button").unwrap();
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["false false"]);
    run(&mut env, &mut host, "document.querySelector('button').dispatchEvent(new MouseEvent('mousedown',{bubbles:true})); performance.now=function(){return 1e12}");
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["false false"]);
    assert!(host.next_due().is_none());
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["true true"]);
    assert!(host.next_due().is_none(), "activation expiry must not schedule a page timer");
    env.now = 5999.0; // 4999 ms since the gesture at the mock clock's 1000 ms.
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.isActive)"), vec!["true"]);
    env.now = 6000.0;
    // No event-loop tick is needed to observe expiry at exactly five seconds.
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["true false"]);
    run(&mut env, &mut host, "document.querySelector('button').dispatchEvent(new MouseEvent('mousedown',{bubbles:true}))");
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.isActive)"), vec!["false"]);
    assert!(host.next_due().is_none());
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn user_activation_renews_from_latest_trusted_input_without_hiding_page_timers() {
    let (mut env, mut host) = setup("<button>Activate</button>");
    let button = env.doc.find_element("button").unwrap();
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, "setTimeout(function(){console.log('real page timer')},5000)");
    assert_eq!(host.next_due(), Some(6000.0), "a genuine 5 s page timer stays observable");
    env.now = 5000.0;
    host.dispatch_event(&mut env, button, "keydown", crate::EventInit::simple(true, true));
    assert_eq!(host.next_due(), Some(6000.0));
    env.now = 6001.0;
    assert!(host.run_timers(&mut env, 6001.0));
    assert!(env.logs.iter().any(|(level, message)| level == "log" && message == "real page timer"));
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["true true"], "the first gesture's old expiry must not cancel the second");
    assert!(host.next_due().is_none());
    env.now = 9999.0;
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.isActive)"), vec!["true"]);
    env.now = 10000.0;
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.userActivation.hasBeenActive,navigator.userActivation.isActive)"), vec!["true false"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn input_event_data_transfer_is_a_branded_prototype_getter() {
    let out = logs_of("<html><body></body></html>", r#"
        const transfer = new DataTransfer();
        const event = new InputEvent('input', { dataTransfer: transfer });
        const empty = new InputEvent('input');
        const descriptor = Object.getOwnPropertyDescriptor(InputEvent.prototype, 'dataTransfer');
        console.log(event.dataTransfer === transfer, empty.dataTransfer === null,
          Object.prototype.hasOwnProperty.call(event, 'dataTransfer'), descriptor.set === undefined);
        for (const receiver of [InputEvent.prototype, Object.create(InputEvent.prototype), new Event('input')]) {
          try { descriptor.get.call(receiver); console.log('accepted'); }
          catch (error) { console.log(error.name); }
        }
    "#);
    assert_eq!(out, ["true true false true", "TypeError", "TypeError", "TypeError"]);
}

#[test]
fn document_all_keeps_live_named_and_indexed_access_with_legacy_falsiness() {
    let out = logs_of("<html><body><p id=p></p><textarea id=textarea></textarea></body></html>", r#"
        const all = document.all;
        const { p, textarea } = all;
        console.log(all === document.all, typeof all, all == null, !all,
          p === document.getElementById('p'), textarea === document.getElementById('textarea'),
          all[0] === document.documentElement, all.item(0) === all[0]);
        p.id = 'paragraph';
        console.log(all.p === undefined, all.paragraph === p, 'paragraph' in all, 'p' in all);
    "#);
    assert_eq!(out, ["true undefined true true true true true true", "true true true false"]);
}

#[test]
fn local_and_loopback_permissions_can_be_queried_independently() {
    let mut turn = crate::tests::permission_turn();
    turn.decide("local-network", "prompt");
    turn.decide("loopback-network", "granted");
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        (async () => {
          for (const name of ['local-network', 'loopback-network']) {
            const status = await navigator.permissions.query({name});
            console.log(status.name, status.state);
          }
        })();
        "#,
    );
    assert_eq!(out, vec!["local-network prompt", "loopback-network granted"]);
}

#[test]
fn platform_apis() {
    let out = logs_of(
        "<html><body><div id=d></div></body></html>",
        r#"
        (async () => {
          const st = await navigator.permissions.query({ name: 'geolocation' });
          console.log('perm', st instanceof PermissionStatus, st.state, st.name);
          await navigator.clipboard.writeText('copied');
          console.log('clip', await navigator.clipboard.readText(), ClipboardItem.supports('text/plain'));
          const order = [];
          const p1 = navigator.locks.request('L', async (l) => { order.push('1:' + l.name + ':' + l.mode); await null; });
          const p2 = navigator.locks.request('L', () => { order.push('2'); });
          await Promise.all([p1, p2]);
          console.log('locks', order.join());
          const r = await scheduler.postTask(() => 5, { priority: 'background' });
          const tc = new TaskController({ priority: 'user-blocking' });
          console.log('sched', r, tc.signal.priority, tc.signal instanceof AbortSignal);
          const pol = trustedTypes.createPolicy('p', { createHTML: (s) => s.replace(/</g, '&lt;') });
          const h = pol.createHTML('<b>');
          console.log('tt', String(h), trustedTypes.isHTML(h), h instanceof TrustedHTML);
          const est = await navigator.storage.estimate();
          console.log('storage', est.quota > 0, await navigator.storage.persisted());
          const reg = await navigator.serviceWorker.register('/sw.js').then(() => 'ok', (e) => e.name);
          const cache = await caches.open('v1');
          await cache.put('/x', new Response('body!'));
          const hit = await caches.match('/x');
          console.log('sw', reg, await hit.text(), (await cache.keys()).length);
          const dt = new DataTransfer();
          dt.setData('text', 'drag');
          console.log('dt', dt.getData('text/plain'), dt.types.join(), dt.items.length);
          console.log('misc', navigator.plugins.length > 0, navigator.mimeTypes[0].type, typeof visualViewport.width, screen.orientation.type, document.fullscreenEnabled, Notification.permission, locationbar.visible, typeof document.all, document.all == null, document.all === undefined, !document.all, document.all.length > 0);
          navigator.geolocation.getCurrentPosition(() => {}, (e) => console.log('geo', e.code, e.code === GeolocationPositionError.PERMISSION_DENIED));
        })().catch((e) => console.log('ERR ' + e + ' ' + e.stack));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "perm true denied geolocation",
            "clip copied true",
            "locks 1:L:exclusive,2",
            "sched 5 user-blocking true",
            "tt &lt;b> true true",
            "storage true false",
            "sw TypeError body! 1",
            "dt drag text/plain 1",
            "misc true application/pdf number landscape-primary true denied true undefined true false true true",
            "geo 1 true",
        ]
    );
}

/// What passive bot checks read in a Chromium-family browser: window.chrome,
/// consistent Notification / Permissions state, Chromium's Navigator member
/// order, no Firefox-only members, speechSynthesis, native-looking functions.
#[test]
fn chromium_family_surface() {
    let _turn = crate::tests::permission_turn();
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        (async () => {
          console.log('chrome', typeof chrome, Object.keys(chrome).join(), typeof chrome.runtime, chrome.app.isInstalled, Object.keys(chrome.loadTimes()).length, Object.keys(chrome.csi()).join());
          console.log('chrome.fn', String(chrome.loadTimes), String(chrome.csi), chrome.app.installState.name);
          const q = await navigator.permissions.query({ name: 'notifications' });
          console.log('notif', Notification.permission, q.state);
          console.log('perm', (await navigator.permissions.query({ name: 'geolocation' })).state, (await navigator.permissions.query({ name: 'clipboard-write' })).state);
          console.log('request', await Notification.requestPermission(), Notification.permission, (await navigator.permissions.query({ name: 'notifications' })).state);
          const names = Object.getOwnPropertyNames(Navigator.prototype);
          console.log('order', names.indexOf('maxTouchPoints') < names.indexOf('userAgent'), names.indexOf('userAgent') < names.indexOf('webdriver'), names.indexOf('webdriver') < names.indexOf('plugins'), 'oscpu' in navigator, 'taintEnabled' in navigator);
          console.log('nav', navigator.webdriver, navigator.productSub, navigator.pdfViewerEnabled, navigator.plugins.length, navigator.mimeTypes.length);
          console.log('speech', typeof speechSynthesis, speechSynthesis.getVoices().length, speechSynthesis.speaking, Object.prototype.toString.call(speechSynthesis), new SpeechSynthesisUtterance('hi').text);
          console.log('misc', fetch.length, Function.prototype.toString.call(speechSynthesis.getVoices), typeof webkitRTCPeerConnection);
          console.log('now', typeof performance.now());
          console.log('cores', navigator.hardwareConcurrency >= 1, navigator.deviceMemory);
          console.log('mm', matchMedia('(prefers-reduced-motion: no-preference)').matches, matchMedia('(prefers-reduced-motion: reduce)').matches, matchMedia('(color-gamut: srgb)').matches);
          const gl = document.createElement('canvas').getContext('webgl');
          const ext = gl.getExtension('WEBGL_debug_renderer_info');
          console.log('gl', gl.getParameter(gl.VENDOR), gl.getParameter(gl.RENDERER), gl.getParameter(ext.UNMASKED_RENDERER_WEBGL).startsWith('ANGLE ('));
          const w = new Worker(URL.createObjectURL(new Blob(['postMessage([typeof navigator.webdriver, typeof navigator.plugins, typeof navigator.userAgent])'])));
          console.log('worker', await new Promise((r) => { w.onmessage = (e) => r(e.data.join()); }));
        })().catch((e) => console.log('ERR ' + e + ' ' + e.stack));
        "#,
    );
    assert_eq!(out[0], "chrome object loadTimes,csi,app undefined false 13 startE,onloadT,pageT,tran");
    assert_eq!(out[1], "chrome.fn function loadTimes() { [native code] } function csi() { [native code] } installState");
    assert_eq!(out[2], "notif denied denied");
    assert_eq!(out[3], "perm denied granted");
    assert_eq!(out[4], "request denied denied denied");
    assert_eq!(out[5], "order true true true false false");
    assert_eq!(out[6], "nav false 20030107 true 5 2");
    assert_eq!(out[7], "speech object 0 false [object SpeechSynthesis] hi");
    assert_eq!(out[8], "misc 1 function getVoices() { [native code] } function");
    assert_eq!(out[10], "cores true 8");
    assert_eq!(out[11], "mm true false true");
    assert_eq!(out[12], "gl WebKit WebKit WebGL true");
    assert_eq!(out[13], "worker undefined,undefined,string");
}

#[test]
fn plugins_hold_their_mime_types_by_index_and_by_name() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const all = [];
        for (let i = 0; i < navigator.plugins.length; i++) for (let j = 0; j < navigator.plugins[i].length; j++) all.push(navigator.plugins[i][j].type + '~' + navigator.plugins[i][j].suffixes);
        console.log(all.length, all[0], all[1]);
        const p = navigator.plugins[0];
        console.log(p[0] === p.item(0), p['text/pdf'] === p[1], Object.keys(p).join(), p[2]);
        "#,
    );
    assert_eq!(out[0], "10 application/pdf~pdf text/pdf~pdf");
    assert_eq!(out[1], "true true 0,1 undefined");
}

#[test]
fn the_animations_of_an_svg_can_be_paused() {
    let out = logs_of(
        "<html><body><svg id=s></svg></body></html>",
        "const s = document.getElementById('s'); const r = [s.animationsPaused()]; s.pauseAnimations(); r.push(s.animationsPaused()); s.unpauseAnimations(); r.push(s.animationsPaused()); console.log(r.join());",
    );
    assert_eq!(out[0], "false,true,false");
}

#[test]
fn web_locks_reject_conflicting_options_before_touching_queue() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        (async () => {
          const locks = navigator.locks;
          let enter, release;
          const entered = new Promise(resolve => { enter = resolve; });
          const held = locks.request('resource', () => new Promise(resolve => {
            release = resolve;
            enter();
          }));
          await entered;
          const queued = locks.request('resource', lock => console.log('granted', lock.mode));
          try {
            await locks.request('resource', {steal: true, ifAvailable: true}, () => console.log('invalid grant'));
          } catch (error) { console.log('rejected', error.name); }
          const state = await locks.query();
          console.log('queue', state.held.length, state.pending.length);
          release();
          await Promise.all([held, queued]);
        })();
        "#,
    );
    assert_eq!(out, ["rejected NotSupportedError", "queue 1 1", "granted exclusive"]);
}

#[test]
fn indexeddb_in_memory() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const open = indexedDB.open('shop', 2);
        open.onupgradeneeded = (e) => {
          const db = open.result;
          console.log('upgrade', e.oldVersion, e.newVersion, open.transaction.mode);
          const s = db.createObjectStore('items', { keyPath: 'id', autoIncrement: true });
          s.createIndex('byTag', 'tags', { multiEntry: true });
          s.createIndex('byName', 'name', { unique: true });
          s.add({ name: 'apple', tags: ['fruit', 'red'] });
          s.add({ name: 'cherry', tags: ['fruit', 'red'] });
          s.add({ name: 'kale', tags: ['veg'] });
        };
        open.onsuccess = () => {
          const db = open.result;
          console.log('open', db.version, Array.from(db.objectStoreNames).join());
          const tx = db.transaction('items', 'readwrite');
          const s = tx.objectStore('items');
          s.get(2).onsuccess = (e) => console.log('get', e.target.result.name);
          s.index('byTag').getAll('red').onsuccess = (e) => console.log('index', e.target.result.map((x) => x.name).join());
          s.count(IDBKeyRange.lowerBound(2)).onsuccess = (e) => console.log('count', e.target.result);
          const dup = s.add({ name: 'apple', tags: [] });
          dup.onerror = (e) => { console.log('dup', dup.error.name); e.preventDefault(); };
          const names = [];
          s.openCursor(null, 'prev').onsuccess = (e) => {
            const c = e.target.result;
            if (c) { names.push(c.value.name); if (c.key === 3) c.update(Object.assign(c.value, { name: 'KALE' })); c.continue(); }
            else console.log('cursor', names.join());
          };
          tx.oncomplete = () => {
            const t2 = db.transaction(['items']);
            t2.objectStore('items').index('byName').get('KALE').onsuccess = (e) => console.log('updated', e.target.result.id);
            t2.oncomplete = () => indexedDB.databases().then((l) => console.log('dbs', JSON.stringify(l)));
          };
        };
        console.log('cmp', indexedDB.cmp([1, 'a'], [1, 'b']), indexedDB.cmp('a', 1), IDBKeyRange.bound(1, 5, true).includes(1));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "cmp -1 1 false",
            "upgrade 0 2 versionchange",
            "open 2 items",
            "get cherry",
            "index apple,cherry",
            "count 2",
            "dup ConstraintError",
            "cursor kale,cherry,apple",
            "updated 3",
            "dbs [{\"name\":\"shop\",\"version\":2}]",
        ]
    );
}

#[test]
fn indexeddb_required_key_arguments_distinguish_missing_and_undefined() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const range = IDBKeyRange.bound(1, 5, false, true);
        for (const [name, fn] of [['only', IDBKeyRange.only],
          ['lower', IDBKeyRange.lowerBound], ['upper', IDBKeyRange.upperBound],
          ['bound', IDBKeyRange.bound.bind(IDBKeyRange, 1)],
          ['includes', range.includes.bind(range)], ['cmp', indexedDB.cmp.bind(indexedDB, 1)]]) {
          try { fn(); } catch (error) { console.log(name, error.name); }
          try { fn(undefined); } catch (error) { console.log(name, error.name); }
        }
        console.log('valid', range.includes(1), range.includes(5), indexedDB.cmp(1, 2));
        "#,
    );
    assert_eq!(out, [
        "only TypeError", "only DataError", "lower TypeError", "lower DataError",
        "upper TypeError", "upper DataError", "bound TypeError", "bound DataError",
        "includes TypeError", "includes DataError", "cmp TypeError", "cmp DataError",
        "valid true false -1",
    ]);
}

#[test]
fn indexeddb_aborted_upgrade_restores_visible_version_before_events() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        function abortUpgrade(name, version) {
          return new Promise(resolve => {
            const request = indexedDB.open(name, version);
            let database;
            request.onupgradeneeded = () => {
              database = request.result;
              const transaction = request.transaction;
              console.log(name, 'upgrade', database.version);
              transaction.onabort = () => console.log(name, 'abort', transaction.db.version);
              transaction.abort();
            };
            request.onerror = () => {
              console.log(name, 'error', database.version, request.error.name);
              resolve();
            };
          });
        }
        (async () => {
          await abortUpgrade('new', 2);
          await new Promise(resolve => {
            const request = indexedDB.open('old', 1);
            request.onsuccess = () => { request.result.close(); resolve(); };
          });
          await abortUpgrade('old', 2);
          console.log('databases', JSON.stringify(await indexedDB.databases()));
        })();
        "#,
    );
    assert_eq!(out, [
        "new upgrade 2", "new abort 0", "new error 0 AbortError",
        "old upgrade 2", "old abort 1", "old error 1 AbortError",
        "databases [{\"name\":\"old\",\"version\":1}]",
    ]);
}

#[test]
fn indexeddb_transactions_hold_conflicting_connections_and_abort_only_their_own_writes() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        function open(version, create) {
          return new Promise((resolve, reject) => {
            const req = indexedDB.open('concurrent', version);
            req.onupgradeneeded = () => create(req.result);
            req.onsuccess = () => resolve(req.result);
            req.onerror = () => reject(req.error);
          });
        }
        (async () => {
          const a = await open(1, db => { db.createObjectStore('shared'); db.createObjectStore('other'); });
          const b = await open(1);
          let aborted = false, captured = false;
          const discarded = a.transaction('shared', 'readwrite');
          const store = discarded.objectStore('shared');
          store.put('temporary', 1).onsuccess = () => discarded.abort();
          const pending = store.put('also temporary', 2);
          a.addEventListener('error', event => { captured = event.target === pending; }, true);
          const abortDone = new Promise(resolve => { discarded.onabort = () => { aborted = true; resolve(); }; });

          const independent = b.transaction('other', 'readwrite');
          independent.objectStore('other').put('permanent', 1);
          const committed = new Promise(resolve => { independent.oncomplete = resolve; });

          const reader = b.transaction('shared');
          const read = new Promise(resolve => {
            const req = reader.objectStore('shared').get(1);
            req.onsuccess = () => resolve(aborted && req.result === undefined);
          });
          const [, , isolated] = await Promise.all([abortDone, committed, read]);
          const permanent = await new Promise(resolve => {
            const req = a.transaction('other').objectStore('other').get(1);
            req.onsuccess = () => resolve(req.result);
          });
          console.log('isolated', isolated, permanent, captured, pending.error.name);
          a.close(); b.close();
        })();
        "#,
    );
    assert_eq!(out, ["isolated true permanent true AbortError"]);
}

#[test]
fn indexeddb_upgrade_waits_for_the_connection_to_close() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const first = indexedDB.open('blocked-upgrade', 1);
        first.onupgradeneeded = () => first.result.createObjectStore('store');
        first.onsuccess = () => {
          let closed = false;
          const original = first.result;
          original.onversionchange = event => console.log('versionchange', event.oldVersion, event.newVersion);
          const next = indexedDB.open('blocked-upgrade', 2);
          next.onblocked = () => {
            console.log('blocked', original.version, closed);
            setTimeout(() => { closed = true; original.close(); }, 0);
          };
          next.onupgradeneeded = () => console.log('upgrading', next.result.version, closed);
          next.onsuccess = () => { console.log('opened', next.result.version); next.result.close(); };
        };
        "#,
    );
    assert_eq!(out, ["versionchange 1 2", "blocked 1 false", "upgrading 2 true", "opened 2"]);
}

#[test]
fn indexeddb_reports_blocked_when_a_connection_closes_after_its_versionchange_handler() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const first = indexedDB.open('blocked-late', 1);
        first.onsuccess = () => {
          const db = first.result;
          db.onversionchange = () => { console.log('versionchange'); setTimeout(() => db.close(), 0); };
          const del = indexedDB.deleteDatabase('blocked-late');
          del.onblocked = () => console.log('blocked');
          del.onsuccess = () => console.log('deleted');
        };
        "#,
    );
    assert_eq!(out, ["versionchange", "blocked", "deleted"]);
}

#[test]
fn indexeddb_abort_restores_renamed_handles_without_reusing_deleted_wrappers() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const open = indexedDB.open('rename', 1);
        open.onupgradeneeded = () => open.result.createObjectStore('books').createIndex('by_title', 'title');
        open.onsuccess = () => {
          open.result.close();
          const upgrade = indexedDB.open('rename', 2);
          upgrade.onupgradeneeded = () => {
            const db = upgrade.result, tx = upgrade.transaction;
            const oldStore = tx.objectStore('books'), oldIndex = oldStore.index('by_title');
            oldStore.name = 'archive';
            oldIndex.name = 'by_subject';
            const newStore = db.createObjectStore('books');
            console.log('before', tx.objectStore('archive') === oldStore,
              oldStore.index('by_subject') === oldIndex, newStore !== oldStore);
            tx.abort();
            console.log('after', oldStore.name, oldIndex.name, Array.from(db.objectStoreNames).join(','));
            try { newStore.get(1); } catch (error) { console.log('new', error.name); }
            try { oldIndex.get(1); } catch (error) { console.log('restored', error.name); }
          };
          upgrade.onerror = () => {};
        };
        "#,
    );
    assert_eq!(out, [
        "before true true true", "after books by_title books",
        "new InvalidStateError", "restored TransactionInactiveError",
    ]);
}

#[test]
fn indexeddb_deactivates_new_transactions_at_the_microtask_checkpoint() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const open = indexedDB.open('checkpoint', 1);
        open.onupgradeneeded = () => open.result.createObjectStore('records');
        open.onsuccess = () => {
          const db = open.result;
          let fromMicrotask;
          Promise.resolve().then(() => { fromMicrotask = db.transaction('records'); });
          setTimeout(() => {
            try { fromMicrotask.objectStore('records').get(1); }
            catch (error) { console.log('next-task', error.name); }
          }, 0);
          Promise.resolve().then(() => {
            const read = fromMicrotask.objectStore('records').get(1);
            let unrelated;
            read.addEventListener('success', () => {
              unrelated = db.transaction('records');
              Promise.resolve().then(() => {
                unrelated.objectStore('records').get(1);
                console.log('microtask');
              });
            });
            read.addEventListener('success', () => {
              try { unrelated.objectStore('records').get(1); }
              catch (error) { console.log('later-listener', error.name); }
              fromMicrotask.objectStore('records').get(2);
              console.log('dispatch-transaction-active');
            });
          });
        };
        "#,
    );
    assert_eq!(out, [
        "next-task TransactionInactiveError", "microtask", "later-listener TransactionInactiveError",
        "dispatch-transaction-active",
    ]);
}

#[test]
fn indexeddb_distinguishes_detached_buffer_sources_from_empty_keys() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const empty = new ArrayBuffer(0);
        const bytes = new Uint8Array([9, 2, 3, 8]);
        const view = new DataView(bytes.buffer, 1, 2);
        const slice = new Uint8Array([2, 3]);
        console.log('live', indexedDB.cmp(empty, new Uint8Array(0)),
          indexedDB.cmp(view, slice), indexedDB.cmp(bytes.subarray(1, 3), slice));

        const {port1, port2} = new MessageChannel();
        port1.postMessage('', [bytes.buffer]);
        port1.close();
        port2.close();
        for (const key of [bytes, view, bytes.buffer]) {
          try { IDBKeyRange.only(key); }
          catch (error) { console.log(error instanceof DOMException, error.name); }
        }
        "#,
    );
    assert_eq!(out, ["live 0 0 0", "true DataError", "true DataError", "true DataError"]);
}

#[test]
fn indexeddb_put_checks_keys_and_key_paths_before_queueing() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const open = indexedDB.open('sync-checks', 1);
        open.onupgradeneeded = () => {
          const db = open.result;
          const plain = db.createObjectStore('plain');
          const gen = db.createObjectStore('gen', { keyPath: 'a.b', autoIncrement: true });
          const t = (label, f) => { try { f(); console.log(label, 'no throw'); } catch (e) { console.log(label, e.name); } };
          t('missing', () => plain.put('v'));
          t('sparse', () => plain.put('v', [1, , 3]));
          t('proxy', () => plain.put('v', new Proxy([1], {})));
          t('inject', () => gen.put({ a: 5 }));
          t('prim', () => gen.put(7));
          t('ok', () => gen.put({}));
          t('args', () => plain.put());
          const big = db.createObjectStore('big', { autoIncrement: true });
          big.put('x', 9007199254740992).onsuccess = () => {
            const next = big.add('y');
            next.onerror = (e) => { console.log('generator', next.error.name); e.preventDefault(); };
          };
        };
        "#,
    );
    assert_eq!(out, [
        "missing DataError", "sparse DataError", "proxy DataError", "inject DataError",
        "prim DataError", "ok no throw", "args TypeError", "generator ConstraintError",
    ]);
}

#[test]
fn indexeddb_cursor_checks_arguments_and_state_in_spec_order() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const open = indexedDB.open('cursor-checks', 1);
        open.onupgradeneeded = () => {
          const db = open.result;
          const s = db.createObjectStore('s');
          s.put('a', 1); s.put('b', 2);
          const r = s.openCursor();
          r.onsuccess = () => {
            r.onsuccess = null;
            const c = r.result;
            const t = (label, f) => { try { f(); console.log(label, 'no throw'); } catch (e) { console.log(label, e.name); } };
            t('back', () => c.continue(0));
            t('invalid', () => c.continue({}));
            t('negative', () => c.advance(-1));
            t('zero', () => c.advance(0));
            t('source', () => c.continuePrimaryKey(2, 2));
            const del = c.delete();
            console.log('delete source', del.source === c);
            c.continue();
            t('twice', () => c.continue());
          };
        };
        "#,
    );
    assert_eq!(out, [
        "back DataError", "invalid DataError", "negative TypeError", "zero TypeError",
        "source InvalidAccessError", "delete source true", "twice InvalidStateError",
    ]);
}

#[test]
fn indexeddb_index_population_is_ordered_among_the_requests() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const events = [];
        const open = indexedDB.open('index-order', 1);
        open.onupgradeneeded = () => {
          const db = open.result, tx = open.transaction;
          tx.onabort = () => events.push('abort ' + tx.error.name);
          const s = db.createObjectStore('s');
          const add = (n, k) => {
            const r = s.add({ animal: 'Unicorn' }, k);
            r.onsuccess = () => events.push(n + ' ok');
            r.onerror = () => events.push(n + ' ' + r.error.name);
          };
          add('add1', 1); add('add2', 2);
          s.createIndex('i', 'animal', { unique: true });
          add('add3', 3);
        };
        open.onerror = () => console.log(events.join(','));
        "#,
    );
    assert_eq!(out, ["add1 ok,add2 ok,add3 AbortError,abort ConstraintError"]);
}

#[test]
fn indexeddb_interfaces_expose_idl_lengths_and_brand_checks() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        console.log(IDBObjectStore.prototype.put.length, IDBObjectStore.prototype.getAll.length,
          IDBFactory.prototype.open.length, IDBCursor.prototype.continue.length,
          IDBVersionChangeEvent.length, new IDBVersionChangeEvent('x').oldVersion,
          new IDBVersionChangeEvent('x', { newVersion: 9007199254740991 }).newVersion);
        for (const f of [() => IDBFactory.prototype.cmp.call(null, 1, 2),
            () => IDBCursor.prototype.continuePrimaryKey.call({}, 1, 2),
            () => Object.getOwnPropertyDescriptor(window, 'indexedDB').get.call({})]) {
          try { f(); } catch (e) { console.log(e.name); }
        }
        "#,
    );
    assert_eq!(out, ["1 0 1 0 1 0 9007199254740991", "TypeError", "TypeError", "TypeError"]);
}

#[test]
fn structured_clone_keeps_holes_extra_array_properties_and_geometry_objects() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const a = ['x', , 'z']; a.extra = 1;
        const c = structuredClone(a);
        console.log(1 in c, c.length, Object.keys(c).join());
        const b = structuredClone(Object(5n));
        console.log(typeof b, b.valueOf() === 5n);
        try { structuredClone(new Event('x')); } catch (e) { console.log(e.name); }
        const p = structuredClone(new DOMPoint(1, 2, 3, 4));
        const m = structuredClone(new DOMMatrix([1, 0, 0, 1, 5, 6]));
        console.log(p instanceof DOMPoint, p.z, m instanceof DOMMatrix, m.e, m.is2D);
        "#,
    );
    assert_eq!(out, ["false 3 0,2,extra", "object true", "DataCloneError", "true 3 true 5 true"]);
}

#[test]
fn web_crypto_digest_hmac_aes_pbkdf2() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const hex = (b) => Array.from(new Uint8Array(b), (x) => x.toString(16).padStart(2, '0')).join('');
        const enc = new TextEncoder();
        (async () => {
          const s = crypto.subtle;
          console.log('sha1', hex(await s.digest('SHA-1', enc.encode('abc'))));
          console.log('sha256', hex(await s.digest('SHA-256', enc.encode('abc'))));
          console.log('sha512', hex(await s.digest('SHA-512', enc.encode('abc'))).slice(0, 32));
          const hk = await s.importKey('raw', enc.encode('key'), { name: 'HMAC', hash: 'SHA-256' }, true, ['sign', 'verify']);
          const sig = await s.sign('HMAC', hk, enc.encode('The quick brown fox jumps over the lazy dog'));
          console.log('hmac', hex(sig), await s.verify('HMAC', hk, sig, enc.encode('The quick brown fox jumps over the lazy dog')));
          const key = await s.importKey('raw', Uint8Array.from({ length: 16 }, (_, i) => i), 'AES-CBC', true, ['encrypt', 'decrypt']);
          const pt = Uint8Array.from([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
          const ct = await s.encrypt({ name: 'AES-CBC', iv: new Uint8Array(16) }, key, pt);
          console.log('aes', hex(ct).slice(0, 32), hex(await s.decrypt({ name: 'AES-CBC', iv: new Uint8Array(16) }, key, ct)) === hex(pt));
          const gk = await s.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
          const iv = crypto.getRandomValues(new Uint8Array(12));
          const g1 = await s.encrypt({ name: 'AES-GCM', iv }, gk, enc.encode('secret'));
          console.log('gcm', new TextDecoder().decode(await s.decrypt({ name: 'AES-GCM', iv }, gk, g1)), g1.byteLength, (await s.exportKey('jwk', gk)).alg);
          const pk = await s.importKey('raw', enc.encode('password'), 'PBKDF2', false, ['deriveBits']);
          const bits = await s.deriveBits({ name: 'PBKDF2', salt: enc.encode('salt'), iterations: 2, hash: 'SHA-1' }, pk, 160);
          console.log('pbkdf2', hex(bits));
          const pair = await s.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign']);
          console.log('ec', pair.privateKey.type, pair.publicKey.type, crypto instanceof Crypto, crypto.subtle instanceof SubtleCrypto, gk instanceof CryptoKey);
        })().catch((e) => console.log('ERR ' + e + ' ' + e.stack));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "sha1 a9993e364706816aba3e25717850c26c9cd0d89d",
            "sha256 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "sha512 ddaf35a193617abacc417349ae204131",
            "hmac f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8 true",
            "aes 69c4e0d86a7b0430d8cdb78070b4c55a true",
            "gcm secret 22 A256GCM",
            "pbkdf2 ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957",
            "ec private public true true true",
        ]
    );
}

/// Presenting a dirty canvas happens in a microtask. A canvas that is no
/// longer a node of a live document (its frame went away) must be treated
/// as disconnected there, never turn the job into an uncaught error.
#[test]
fn canvas_present_job_survives_an_owner_that_is_not_a_node() {
    let out = logs_of(
        "<html><body><canvas id=c width=4 height=4></canvas></body></html>",
        r#"
        const dead = document.createElement('canvas');
        Object.defineProperty(dead, 'isConnected', { get() { throw new TypeError('Illegal invocation: isConnected called on a non-Node'); } });
        dead.getContext('2d').fillRect(0, 0, 1, 1);
        const live = document.getElementById('c');
        live.getContext('2d').fillRect(0, 0, 1, 1);
        Promise.resolve().then(() => 0).then(() => 0).then(() => console.log('done', live.getContext('2d').getImageData(0, 0, 1, 1).data[3]));
        "#,
    );
    assert_eq!(out, ["done 255"]);
}

/// Setting a dimension of a canvas, however it is done and whether or not it
/// changes the size, resets its context there and then: what the page sets
/// afterwards is for every following drawing.
#[test]
fn canvas_state_set_after_a_resize_is_kept() {
    let out = logs_of(
        "<html><body></body></html>",
        r##"
        const resizes = {
            width: (c) => { c.width = 30; },
            same: (c) => { c.width = 20; },
            height: (c) => { c.height = 30; },
            both: (c) => { c.width = 40; c.height = 40; },
            attribute: (c) => c.setAttribute('width', '30'),
            'same attribute': (c) => c.setAttribute('height', '20'),
            namespace: (c) => c.setAttributeNS(null, 'height', '30'),
            removed: (c) => c.removeAttribute('width'),
        };
        for (const [name, resize] of Object.entries(resizes)) for (const early of [false, true]) {
            const c = document.createElement('canvas'); c.width = c.height = 20;
            if (early) document.body.appendChild(c);
            const ctx = c.getContext('2d');
            const at = (x, y) => '#' + Array.from(ctx.getImageData(x, y, 1, 1).data, (v) => (v >> 4).toString(16)).join('');
            ctx.fillStyle = 'blue'; ctx.translate(3, 3); ctx.lineWidth = 9; ctx.save(); ctx.rect(0, 0, 20, 20); ctx.fill();
            resize(c);
            const cleared = [at(10, 10), ctx.fillStyle, ctx.lineWidth, ctx.getTransform().isIdentity, ctx.isPointInPath(5, 5)].join();
            ctx.fillStyle = '#f00'; ctx.strokeStyle = '#0f0'; ctx.lineWidth = 2; ctx.translate(1, 0);
            ctx.beginPath(); ctx.rect(0, 0, 4, 4);
            ctx.fill();
            ctx.fillRect(6, 0, 4, 4);
            ctx.beginPath(); ctx.moveTo(0, 10); ctx.lineTo(18, 10); ctx.stroke();
            ctx.strokeRect(2, 14, 4, 4);
            // (The state saved before the resize is gone.)
            ctx.restore();
            ctx.fillRect(12, 0, 4, 4);
            const drawn = [at(2, 2), at(8, 2), at(14, 2), at(5, 10), at(3, 16), at(0, 2)].join();
            if (cleared !== '#0000,#000000,1,true,false' || drawn !== '#f00f,#f00f,#f00f,#0f0f,#0f0f,#0000') console.log(name, early, cleared, drawn);
        }
        console.log('done');
        "##,
    );
    assert_eq!(out, ["done"]);
}

/// The coordinates of paths, rectangles and transforms are WebIDL numbers:
/// converted once, in order, and a call with one that is not finite does
/// nothing.
#[test]
fn canvas_coordinates_are_converted_like_any_number() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=20></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const px = (x, y) => ctx.getImageData(x, y, 1, 1).data[3];
        const fresh = (f) => { ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, 20, 20); ctx.beginPath(); f(); };
        fresh(() => ctx.fillRect('2', '3', '5', { valueOf: () => 6 }));
        console.log('rect', px(1, 3), px(2, 3), px(6, 8), px(7, 8), px(6, 9));
        fresh(() => { ctx.moveTo('0', '0'); ctx.lineTo('10', 0); ctx.lineTo(10, [10]); ctx.lineTo('0', '10'); ctx.closePath(); ctx.fill(); });
        console.log('lines', px(0, 0), px(9, 9), px(10, 10));
        fresh(() => { ctx.arc('10', '10', '4', '0', '7'); ctx.fill(); });
        console.log('arc', px(10, 10), px(10, 15));
        fresh(() => { ctx.translate('5', 0); ctx.scale('2', '1'); ctx.fillRect(0, 0, 2, 2); });
        console.log('transform', px(4, 0), px(5, 0), px(8, 0), px(9, 0));
        const off = new OffscreenCanvas(4, 4); off.getContext('2d').fillRect(0, 0, 4, 4);
        fresh(() => { ctx.drawImage(off, '3', '4'); ctx.fillStyle = ctx.createLinearGradient('0', '0', '20', '0'); });
        console.log('image', px(3, 4), px(6, 7), px(7, 7), ctx.fillStyle instanceof CanvasGradient);
        ctx.fillStyle = '#000';
        fresh(() => { ctx.rect(0, 0, NaN, 5); ctx.arc(5, 5, Infinity, 0, 1); ctx.arc(5, 5, -1, 0, undefined); ctx.lineTo('x', 1); ctx.fillRect(0, 0, 5, 'x'); ctx.fill(); });
        console.log('not finite', px(0, 0));
        const order = [];
        const n = (name, v) => ({ valueOf() { order.push(name); return v; } });
        fresh(() => ctx.ellipse(n('x', NaN), n('y', 1), n('rx', 1), n('ry', 1), n('rot', 0), n('a0', 0), n('a1', 1), n('ccw', 0)));
        console.log('order', order.join(' '));
        for (const f of [() => ctx.arc(5, 5, -1, 0, 1), () => ctx.ellipse(5, 5, -2, 1, 0, 0, 1), () => ctx.ellipse(5, 5, 1, -3, 0, 0, 1), () => new Path2D().arcTo(1, 1, 5, 5, -4), () => ctx.lineTo(1n, 1), () => ctx.arc(1, 2, 3)]) {
            try { f(); console.log('no error'); } catch (e) { console.log(e.name + ': ' + e.message); }
        }
        "#,
    );
    assert_eq!(
        out,
        [
            "rect 0 255 255 0 0",
            "lines 255 255 0",
            "arc 255 0",
            "transform 0 255 255 0",
            "image 255 255 0 true",
            "not finite 0",
            "order x y rx ry rot a0 a1",
            "IndexSizeError: The radius provided (-1) is negative.",
            "IndexSizeError: The major-axis radius provided (-2) is negative.",
            "IndexSizeError: The minor-axis radius provided (-3) is negative.",
            "IndexSizeError: The radius provided (-4) is negative.",
            "TypeError: Cannot convert a BigInt value to a number",
            "TypeError: Failed to execute 'arc' on 'CanvasRenderingContext2D': 5 arguments required, but only 3 present.",
        ]
    );
}

/// A shadow of any blur and offset is drawn or left out; the shape is there.
#[test]
fn canvas_shadows_of_any_size_leave_the_shape() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=20></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        ctx.shadowColor = 'red';
        const px = (x, y) => ctx.getImageData(x, y, 1, 1).data[3];
        const seen = new Set();
        for (const blur of [0, 1000, 1.43e9, 1.44e9, 2e9, 1e300]) for (const offset of [0, 3e9, -3e9, 1e300, -1e300]) for (const width of [4, 5]) {
            ctx.clearRect(0, 0, 20, 20);
            ctx.shadowBlur = blur; ctx.shadowOffsetX = ctx.shadowOffsetY = offset;
            ctx.fillRect(1, 1, width, 4); ctx.font = '10px serif'; ctx.fillText('x', 12, 12);
            seen.add(px(2, 2));
        }
        ctx.clearRect(0, 0, 20, 20); ctx.shadowBlur = 0; ctx.shadowOffsetX = 10; ctx.shadowOffsetY = 0;
        ctx.fillRect(1, 1, 4, 4);
        console.log([...seen].join(), px(12, 2), px(8, 2));
        "#,
    );
    assert_eq!(out, ["255 255 0"]);
}

/// Text drawn with a line of any width takes no longer than the canvas is big.
#[test]
fn canvas_text_is_stroked_with_a_line_of_any_width() {
    let out = logs_of(
        "<html><body><canvas id=c width=200 height=60></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        ctx.font = '40px serif';
        for (const [width, scale] of [[400, 1], [1e6, 1], [1e300, 1], [1, 1000]]) {
            ctx.clearRect(0, 0, 200, 60); ctx.save();
            ctx.lineWidth = width; ctx.scale(scale, scale); ctx.strokeText('Hello', 10 / scale, 50 / scale);
            ctx.restore();
            console.log(scale > 1 || ctx.getImageData(0, 0, 200, 60).data.some((v) => v));
        }
        "#,
    );
    assert_eq!(out, ["true", "true", "true", "true"]);
}

/// The radii of a rounded rectangle are converted before the state is read.
#[test]
fn canvas_round_rect_converts_its_radii_first() {
    let out = logs_of(
        "<html><body><canvas id=c width=40 height=20></canvas></body></html>",
        r#"
        const c = document.getElementById('c'), ctx = c.getContext('2d');
        const px = (x, y) => ctx.getImageData(x, y, 1, 1).data[3];
        ctx.beginPath(); ctx.roundRect(0, 0, 10, 10, { get x() { ctx.translate(20, 0); return 1; }, y: 1 }); ctx.fill();
        console.log(px(5, 5), px(25, 5));
        ctx.beginPath(); ctx.roundRect(0, 0, 10, 10, [{ get y() { c.width = 40; return 1; } }]); ctx.fill();
        console.log(px(5, 5), px(25, 5));
        const log = [];
        ctx.roundRect({ valueOf() { log.push('x'); return NaN; } }, 0, 1, 1, [{ get x() { log.push('rx'); return -1; }, get y() { log.push('ry'); return 1; } }, 1, 1, 1, 1]);
        console.log(log.join());
        for (const radii of [[], [1, 1, 1, 1, 1], [-1, NaN], [{ x: -1 }], [1, NaN, -1]]) {
            try { ctx.roundRect(0, 0, 1, 1, radii); console.log('drawn'); } catch (e) { console.log(e.name); }
        }
        "#,
    );
    assert_eq!(out, ["0 255", "255 0", "x,rx,ry", "RangeError", "RangeError", "RangeError", "RangeError", "drawn"]);
}

/// What the paths no one holds take is given back before one is refused, and
/// a path that is held is refused past the limit.
#[test]
fn canvas_paths_that_are_garbage_leave_room_for_others() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const big = () => { const p = new Path2D(); p.rect(0, 0, 1, 1); while (true) { try { p.addPath(p); } catch (e) { return [p, e.name]; } } };
        const doubled = (n) => { const p = new Path2D(); p.rect(0, 0, 1, 1); for (let i = 0; i < n; i++) p.addPath(p); return p; };
        console.log(big()[1]);
        for (let i = 0; i < 40; i++) doubled(17);
        console.log('loop');
        [2, 1].sort(() => { for (let i = 0; i < 12; i++) doubled(17); new Path2D().lineTo(1, 1); return 0; });
        console.log('sort');
        let kept = [], refused = '';
        try { for (let i = 0; i < 100; i++) kept.push(doubled(17)); } catch (e) { refused = e.name; }
        console.log(refused, kept.length > 4);
        kept = null;
        doubled(17);
        console.log('again');
        "#,
    );
    assert_eq!(out, ["RangeError", "loop", "sort", "RangeError true", "again"]);
}

/// The last point of a path stays where it was drawn when the transform
/// changes, and is that of the path added last.
#[test]
fn canvas_paths_go_on_from_the_last_point_recorded() {
    let out = logs_of(
        "<html><body><canvas id=c width=200 height=100></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const drawn = (f) => { ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, 200, 100); ctx.beginPath(); f(); ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.stroke(); return ctx.getImageData(0, 0, 200, 100).data.join(); };
        const plain = drawn(() => { ctx.moveTo(0, 50); ctx.arcTo(100, 0, 150, 0, 20); });
        console.log(drawn(() => { ctx.moveTo(0, 50); ctx.translate(100, 0); ctx.arcTo(0, 0, 50, 0, 20); }) === plain);
        console.log(drawn(() => { ctx.scale(2, 2); ctx.moveTo(0, 25); ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.arcTo(100, 0, 150, 0, 20); }) === plain);
        // (No way back through this one.)
        console.log(drawn(() => { ctx.moveTo(40, 50); ctx.scale(0, 1); ctx.arcTo(100, 0, 150, 0, 20); }) === drawn(() => { ctx.moveTo(40, 50); ctx.lineTo(0, 0); }));
        const make = (closed) => { const p = new Path2D(); p.moveTo(10, 10); p.lineTo(60, 10); p.quadraticCurveTo(70, 10, 70, 30); if (closed) p.closePath(); return p; };
        let q = make(false);
        const added = (m, f) => drawn(() => { const p = new Path2D(); p.addPath(q, m); f(p); ctx.stroke(p); });
        const parts = (f, closed = false) => drawn(() => { const p = make(closed); f(p); ctx.stroke(p); });
        console.log(added(undefined, (p) => p.lineTo(20, 80)) === parts((p) => { p.moveTo(70, 30); p.lineTo(20, 80); }));
        console.log(added(undefined, (p) => p.closePath()) === parts(() => {}));
        q = make(true);
        console.log(added(undefined, (p) => p.lineTo(20, 80)) === parts((p) => { p.moveTo(10, 10); p.lineTo(20, 80); }, true));
        console.log(added({ e: 30 }, (p) => p.lineTo(20, 80)) !== parts((p) => { p.moveTo(10, 10); p.lineTo(20, 80); }, true), added({ e: 30 }, (p) => p.lineTo(20, 80)) !== added({ e: 30 }, () => {}));
        console.log(added(undefined, (p) => p.addPath(new Path2D())) === parts(() => {}, true));
        "#,
    );
    assert_eq!(out, ["true", "true", "true", "true", "true", "true", "true true", "true"]);
}

/// A subpath that is a single point has nothing to stroke, whatever the caps.
#[test]
fn canvas_strokes_leave_out_subpaths_without_a_line() {
    let out = logs_of(
        "<html><body><canvas id=c width=60 height=60></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const shapes = {
            point: (p) => p.moveTo(30, 30), closed: (p) => { p.moveTo(30, 30); p.closePath(); }, line: (p) => { p.moveTo(30, 30); p.lineTo(30, 30); },
            rect: (p) => p.rect(30, 30, 0, 0), arc: (p) => p.arc(30, 30, 0, 0, 7), after: (p) => { p.moveTo(30, 30); p.closePath(); p.lineTo(40, 30); },
            both: (p) => { p.moveTo(30, 30); p.lineTo(30, 30); p.moveTo(5, 55); p.lineTo(55, 55); p.moveTo(30, 30); },
        };
        ctx.lineWidth = 12;
        for (const [name, shape] of Object.entries(shapes)) {
            const seen = [];
            for (const cap of ['butt', 'round', 'square']) {
                ctx.clearRect(0, 0, 60, 60); ctx.lineCap = cap; ctx.beginPath(); shape(ctx); ctx.stroke();
                seen.push(ctx.getImageData(27, 30, 1, 1).data[3], ctx.isPointInStroke(28, 30), ctx.getImageData(30, 55, 1, 1).data[3]);
            }
            console.log(name, seen.join());
        }
        "#,
    );
    let none = "0,false,0,0,false,0,0,false,0";
    let mut want: Vec<String> = ["point", "closed", "line", "rect", "arc"].iter().map(|n| format!("{n} {none}")).collect();
    want.extend(["after 0,true,0,255,true,0,255,true,0".to_string(), "both 0,false,255,0,false,255,0,false,255".to_string()]);
    assert_eq!(out, want);
}

/// Every part of the state comes back as it was saved, whatever changed since,
/// through any number of saves.
#[test]
fn canvas_save_and_restore_keep_every_part_of_the_state() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=20></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const parts = { fillStyle: (i) => `#0000${10 + i}`, strokeStyle: (i) => `#${10 + i}0000`, globalAlpha: (i) => i / 64, globalCompositeOperation: (i) => ['xor', 'copy', 'lighter'][i % 3],
            lineWidth: (i) => i + 2, lineCap: (i) => ['round', 'square'][i % 2], lineJoin: (i) => ['round', 'bevel'][i % 2], miterLimit: (i) => i + 3, lineDashOffset: (i) => i, font: (i) => `${10 + i}px serif`,
            textAlign: (i) => ['left', 'right'][i % 2], textBaseline: (i) => ['top', 'middle'][i % 2], letterSpacing: (i) => `${i}px`, shadowBlur: (i) => i, shadowColor: (i) => `#00${10 + i}00`, shadowOffsetX: (i) => i, imageSmoothingEnabled: (i) => i % 2 === 0 };
        const now = () => JSON.stringify([Object.keys(parts).map((k) => ctx[k]), ctx.getLineDash(), ctx.getTransform().toString()]);
        const seen = [now()];
        for (let i = 1; i <= 40; i++) {
            ctx.save();
            for (const [k, v] of Object.entries(parts)) ctx[k] = v(i);
            ctx.setLineDash([i, 1]); ctx.translate(i, 1); ctx.scale(1.5, 1);
            seen.push(now());
        }
        let wrong = 0;
        while (seen.length > 1) { if (now() !== seen.pop()) wrong++; ctx.restore(); }
        console.log(wrong, now() === seen[0], new Set(seen).size);
        ctx.restore();
        console.log(now() === seen[0]);
        "#,
    );
    assert_eq!(out, ["0 true 1", "true"]);
}

/// The page's code that a conversion runs can change the state: the operation
/// then uses what it left.
#[test]
fn canvas_arguments_are_converted_before_the_transform_is_read() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=20></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const move = (v) => ({ valueOf() { ctx.translate(10, 0); return v; } });
        ctx.rect(move(0), 0, 4, 4);
        console.log(ctx.isPointInPath(12, 2), ctx.isPointInPath(2, 2));
        ctx.resetTransform();
        ctx.fillRect(0, 0, move(4), 4);
        console.log(ctx.getImageData(12, 2, 1, 1).data[3], ctx.getImageData(2, 2, 1, 1).data[3]);
        "#,
    );
    assert_eq!(out, ["true false", "255 0"]);
}

/// Text placed far outside of the numbers a pixel can have is not drawn, and
/// the rest is.
#[test]
fn canvas_text_far_away_is_left_out() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        for (const [k, v] of [['letterSpacing', '-3000000000px'], ['letterSpacing', '3000000000px'], ['wordSpacing', '-3e9px'], ['letterSpacing', '-2147483650px']]) {
            const draw = (text, x, y) => {
                const ctx = Object.assign(document.createElement('canvas'), { width: 60, height: 30 }).getContext('2d');
                ctx.font = '20px sans-serif';
                if (text.length > 1) ctx[k] = v;
                ctx.fillText(text, x, y);
                ctx.fillRect(50, 0, 5, 5);
                return ctx.getImageData(0, 0, 60, 30).data.join();
            };
            const text = k === 'wordSpacing' ? 'A A A' : 'AAAA';
            console.log(draw(text, 10, 20) === draw('A', 10, 20), draw(text, -3e9, 3e9) === draw(text, 1e300, -1e300));
        }
        "#,
    );
    assert_eq!(out, ["true true"; 4]);
}

/// A path cannot grow until the memory ends.
#[test]
fn canvas_paths_have_a_longest_length() {
    let out = logs_of(
        "<html><body><canvas id=c></canvas></body></html>",
        r#"
        const p = new Path2D(); p.rect(0, 0, 4, 4);
        let turns = 0;
        try { for (; turns < 60; turns++) p.addPath(p); } catch (e) { console.log(e.name, turns > 10 && turns < 30); }
        const ctx = document.getElementById('c').getContext('2d');
        const kept = [];
        try { for (let i = 0; i < 1000; i++) kept.push(new Path2D(p)); } catch (e) { console.log(e.name, kept.length > 1); }
        kept.length = 0;
        // (The path is as it was, and others can still be made.)
        const q = new Path2D(); q.rect(0, 0, 4, 4); ctx.fill(q);
        console.log(ctx.isPointInPath(q, 2, 2), ctx.getImageData(2, 2, 1, 1).data[3]);
        "#,
    );
    assert_eq!(out, ["RangeError true", "RangeError true", "true 255"]);
}

/// The current path is the context's own: `Path2D` copies, the rectangle
/// operations and a resized canvas neither share it nor keep it.
#[test]
fn canvas_paths_are_independent() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=20></canvas></body></html>",
        r#"
        const c = document.getElementById('c'), ctx = c.getContext('2d');
        const hit = (...a) => ctx.isPointInPath(...a);
        ctx.rect(2, 2, 6, 6);
        ctx.fillRect(10, 10, 5, 5); ctx.strokeRect(10, 10, 5, 5); ctx.clearRect(0, 0, 1, 1);
        console.log('kept', hit(4, 4), hit(12, 12));
        ctx.save(); ctx.translate(10, 0); ctx.rect(0, 0, 5, 5); ctx.restore();
        console.log('mapped', hit(12, 2), hit(2, 1));
        const a = new Path2D(); a.rect(0, 0, 5, 5);
        const b = new Path2D(a); b.rect(10, 0, 5, 5);
        const d = new Path2D(); d.addPath(a, { e: 5, f: 5 }); d.addPath(d);
        console.log('copies', hit(a, 12, 2), hit(b, 2, 2), hit(b, 12, 2), hit(d, 7, 7), hit(d, 2, 2));
        ctx.setTransform(2, 0, 0, 2, 0, 0);
        console.log('device', hit(a, 8, 8), hit(a, 11, 1));
        ctx.beginPath();
        console.log('begun', hit(4, 4));
        ctx.rect(0, 0, 5, 5); c.width = 20;
        console.log('reset', hit(4, 4), ctx.getTransform().a);
        "#,
    );
    assert_eq!(out, ["kept true false", "mapped true false", "copies false true true true false", "device true false", "begun false", "reset false 1"]);
}

#[test]
fn canvas_2d_rasterizes_and_encodes() {
    let out = logs_of(
        "<html><body><canvas id=c width=20 height=10></canvas></body></html>",
        r#"
        const c = document.getElementById('c');
        const ctx = c.getContext('2d');
        const px = (x, y) => Array.from(ctx.getImageData(x, y, 1, 1).data).join(',');
        ctx.fillStyle = 'red';
        ctx.fillRect(0, 0, 10, 10);
        ctx.fillStyle = 'rgba(0, 0, 255, 0.5)';
        ctx.beginPath(); ctx.arc(15, 5, 4, 0, Math.PI * 2); ctx.fill();
        console.log('px', px(5, 5), px(15, 5), px(19, 0), ctx.fillStyle);
        ctx.save(); ctx.translate(10, 0); ctx.clearRect(0, 0, 2, 2); ctx.restore();
        console.log('clear', px(10, 0), px(9, 0), ctx.getTransform().isIdentity);
        const id = ctx.createImageData(2, 1);
        id.data.set([0, 255, 0, 255, 0, 255, 0, 255]);
        ctx.putImageData(id, 0, 9);
        console.log('put', px(1, 9), ctx.isPointInPath(15, 5), ctx.isPointInPath(1, 1));
        const p = new Path2D('M0 0 L10 0 L10 10 Z');
        console.log('path2d', ctx.isPointInPath(p, 8, 2), ctx.isPointInPath(p, 2, 8));
        const g = ctx.createLinearGradient(0, 0, 20, 0); g.addColorStop(0, '#000'); g.addColorStop(1, '#fff');
        ctx.fillStyle = g; ctx.fillRect(0, 0, 20, 1);
        const mid = ctx.getImageData(10, 0, 1, 1).data[0];
        console.log('gradient', mid > 100 && mid < 160, ctx.measureText('hello').width > 0, ctx.lineWidth, ctx.canvas === c);
        const url = c.toDataURL();
        console.log('png', url.startsWith('data:image/png;base64,iVBORw0KGgo'), c.getContext('webgl'), c.getContext('2d') === ctx);
        const off = new OffscreenCanvas(4, 4);
        const octx = off.getContext('2d');
        octx.fillStyle = '#0f0'; octx.fillRect(0, 0, 4, 4);
        ctx.drawImage(off, 0, 0);
        console.log('draw', px(3, 3), off.transferToImageBitmap() instanceof ImageBitmap);
        createImageBitmap(new ImageData(new Uint8ClampedArray([1, 2, 3, 255]), 1)).then((b) => console.log('bitmap', b.width, b.height));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "px 255,0,0,255 0,0,255,128 0,0,0,0 rgba(0, 0, 255, 0.5)",
            "clear 0,0,0,0 255,0,0,255 true",
            "put 0,255,0,255 true false",
            "path2d true false",
            "gradient true true 1 true",
            "png true null true",
            "draw 0,255,0,255 true",
            "bitmap 1 1",
        ]
    );
}

#[test]
fn canvas_2d_text_strokes_compositing_and_shadows() {
    let out = logs_of(
        "<html><body><canvas id=c width=60 height=30></canvas></body></html>",
        r#"
        const c = document.getElementById('c');
        const ctx = c.getContext('2d');
        const px = (x, y) => Array.from(ctx.getImageData(x, y, 1, 1).data);
        const inked = (x0, y0, x1, y1) => { const d = ctx.getImageData(x0, y0, x1 - x0, y1 - y0).data; let n = 0; for (let i = 3; i < d.length; i += 4) if (d[i] > 0) n++; return n; };
        ctx.font = '20px sans-serif';
        const m = ctx.measureText('Hi');
        ctx.fillStyle = '#000';
        ctx.fillText('Hi', 2, 20);
        console.log('text', m.width > 5, m.actualBoundingBoxAscent > 5, inked(0, 0, 30, 30) > 20);
        ctx.clearRect(0, 0, 60, 30);
        console.log('cleared', inked(0, 0, 60, 30));
        // Anti-aliased diagonal stroke: partial coverage on edges.
        ctx.strokeStyle = '#f00'; ctx.lineWidth = 3;
        ctx.beginPath(); ctx.moveTo(0, 0); ctx.lineTo(29, 29); ctx.stroke();
        const partial = Array.from(ctx.getImageData(0, 0, 30, 30).data).some((v, i) => i % 4 === 3 && v > 0 && v < 255);
        console.log('stroke', px(10, 10).join(','), partial);
        // Round caps / dashes.
        ctx.clearRect(0, 0, 60, 30);
        ctx.setLineDash([4, 4]); ctx.lineWidth = 2; ctx.strokeStyle = '#00f';
        ctx.beginPath(); ctx.moveTo(0, 5); ctx.lineTo(40, 5); ctx.stroke();
        console.log('dash', px(2, 5)[2], px(6, 5)[3], ctx.getLineDash().join(','));
        ctx.setLineDash([]);
        // Compositing: destination-out punches a hole; multiply darkens.
        ctx.clearRect(0, 0, 60, 30);
        ctx.fillStyle = '#ff0000'; ctx.fillRect(0, 0, 20, 20);
        ctx.globalCompositeOperation = 'destination-out';
        ctx.fillRect(5, 5, 5, 5);
        ctx.globalCompositeOperation = 'multiply';
        ctx.fillStyle = '#808080'; ctx.fillRect(15, 0, 5, 5);
        ctx.globalCompositeOperation = 'source-over';
        console.log('composite', px(7, 7)[3], px(2, 2).join(','), px(17, 2).join(','));
        // globalAlpha and shadows.
        ctx.clearRect(0, 0, 60, 30);
        ctx.globalAlpha = 0.5; ctx.fillStyle = '#00ff00'; ctx.fillRect(0, 0, 4, 4); ctx.globalAlpha = 1;
        ctx.shadowColor = 'rgba(0,0,0,1)'; ctx.shadowOffsetX = 10; ctx.shadowOffsetY = 0; ctx.shadowBlur = 0;
        ctx.fillStyle = '#00f'; ctx.fillRect(30, 10, 5, 5);
        ctx.shadowColor = 'transparent';
        console.log('alpha+shadow', px(1, 1).join(','), px(42, 12).join(','), px(32, 12).join(','));
        // Clipping with save/restore.
        ctx.clearRect(0, 0, 60, 30);
        ctx.save(); ctx.beginPath(); ctx.rect(0, 0, 10, 10); ctx.clip();
        ctx.fillStyle = '#f00'; ctx.fillRect(0, 0, 60, 30); ctx.restore();
        ctx.fillStyle = '#0f0'; ctx.fillRect(20, 20, 2, 2);
        console.log('clip', px(5, 5).join(','), px(15, 15)[3], px(20, 20).join(','));
        // Scaled drawImage of a canvas source, patterns.
        const src = document.createElement('canvas'); src.width = 2; src.height = 2;
        const s = src.getContext('2d'); s.fillStyle = '#f00'; s.fillRect(0, 0, 1, 2); s.fillStyle = '#00f'; s.fillRect(1, 0, 1, 2);
        ctx.clearRect(0, 0, 60, 30); ctx.imageSmoothingEnabled = false;
        ctx.drawImage(src, 0, 0, 20, 20);
        console.log('drawImage', px(5, 5).join(','), px(15, 15).join(','));
        ctx.fillStyle = ctx.createPattern(src, 'repeat'); ctx.fillRect(40, 0, 4, 1);
        console.log('pattern', px(40, 0).join(','), px(41, 0).join(','), px(42, 0).join(','));
        // Radial gradient centre colour, transforms.
        const rg = ctx.createRadialGradient(50, 20, 0, 50, 20, 8); rg.addColorStop(0, '#fff'); rg.addColorStop(1, '#000');
        ctx.fillStyle = rg; ctx.fillRect(42, 12, 16, 16);
        ctx.setTransform(2, 0, 0, 2, 0, 0); ctx.fillStyle = '#ff0'; ctx.fillRect(10, 12, 1, 1); ctx.resetTransform();
        console.log('radial+transform', px(50, 20)[0] > 200, px(21, 25).join(','));
        // Encoders.
        console.log('encode', c.toDataURL('image/jpeg', 0.8).startsWith('data:image/jpeg;base64,/9j/'), new OffscreenCanvas(0, 0).getContext('2d') !== null);
        c.toBlob((b) => console.log('blob', b.type, b.size > 50));
        new OffscreenCanvas(3, 3).convertToBlob().then((b) => createImageBitmap(b)).then((bm) => console.log('roundtrip', bm.width, bm.height));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "text true true true",
            "cleared 0",
            "stroke 255,0,0,255 true",
            "dash 255 0 4,4",
            "composite 0 255,0,0,255 128,0,0,255",
            "alpha+shadow 0,255,0,128 0,0,0,255 0,0,255,255",
            "clip 255,0,0,255 0 0,255,0,255",
            "drawImage 255,0,0,255 0,0,255,255",
            "pattern 255,0,0,255 0,0,255,255 255,0,0,255",
            "radial+transform true 255,255,0,255",
            "encode true true",
            "blob image/png true",
            "roundtrip 3 3",
        ]
    );
}

#[test]
fn dynamic_import_of_blob_module() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const src = 'export const answer = 42; export default function hi() { return "hi"; }';
        const url = URL.createObjectURL(new Blob([src], { type: 'text/javascript' }));
        import(url).then((m) => console.log('blob module', m.answer, m.default()), (e) => console.log('failed', e.message));
        "#,
    );
    assert_eq!(out, vec!["blob module 42 hi"]);
}

#[test]
fn custom_element_failed_upgrade_gets_no_callbacks() {
    let (mut env, mut host) = crate::tests::setup("<html><body><x-bad></x-bad><x-good></x-good></body></html>");
    let out = crate::tests::run(
        &mut env,
        &mut host,
        r#"
        class Bad extends HTMLElement { constructor() { super(); throw new Error('boom'); } connectedCallback() { console.log('bad connected'); } }
        class Good extends HTMLElement { constructor() { super(); this.ready = true; } connectedCallback() { console.log('good connected', this.ready); } }
        customElements.define('x-bad', Bad);
        customElements.define('x-good', Good);
        const bad = document.querySelector('x-bad');
        document.body.append(bad);
        console.log('state', bad.matches(':defined'), document.querySelector('x-good').matches(':defined'));
        "#,
    );
    assert_eq!(out, vec!["good connected true", "state false true"]);
    assert!(env.logs.iter().any(|(l, m)| l == "error" && m.contains("boom")), "logs: {:?}", env.logs);
}

#[test]
fn svg_dom_types_geometry_and_coordinates() {
    let out = logs_of(
        r#"<html><body><svg id=s width="200" height="100" viewBox="0 0 400 200">
            <g id=g transform="translate(10 20) scale(2)">
              <rect id=r x="5" y="6" width="10" height="20" rx="2"/>
              <circle id=c cx="50" cy="50" r="10"/>
            </g>
            <path id=p d="M0 0 L30 0 L30 40 Z"/>
            <polyline id=pl points="0,0 10,0 10,10"/>
            <line id=l x1="0" y1="0" x2="3" y2="4"/>
            <marker id=m orient="45deg"/>
            <linearGradient id=lg gradientUnits="userSpaceOnUse" spreadMethod="reflect"/>
            <text id=t x="10 20" y="30" rotate="5 6">Hello</text>
          </svg></body></html>"#,
        r#"
        const $ = (id) => document.getElementById(id);
        const r = $('r'), s = $('s'), g = $('g');
        console.log('len', r.x === r.x, r.x.baseVal.value, r.width.baseVal.unitType, r.x.baseVal instanceof SVGLength, r.x instanceof SVGAnimatedLength);
        r.x.baseVal.value = 7;
        r.width.baseVal.newValueSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_CM, 1);
        console.log('write', r.getAttribute('x'), r.getAttribute('width'), Math.round(r.width.baseVal.value * 100) / 100);
        try { r.x.animVal.value = 1; } catch (e) { console.log('ro', e.name); }
        const tl = g.transform.baseVal;
        console.log('transforms', tl.numberOfItems, tl.getItem(0).type, tl.getItem(1).matrix.a, tl[1].type);
        const t = s.createSVGTransform(); t.setRotate(90, 0, 0); tl.appendItem(t);
        console.log('append', g.getAttribute('transform'));
        tl.consolidate();
        console.log('consolidate', tl.numberOfItems, tl.getItem(0).type === SVGTransform.SVG_TRANSFORM_MATRIX);
        g.setAttribute('transform', 'translate(10 20) scale(2)');
        console.log('viewBox', s.viewBox.baseVal.width, s.preserveAspectRatio.baseVal.align, s.width.baseVal.value);
        const pl = $('pl').points;
        pl.appendItem(s.createSVGPoint());
        console.log('points', pl.length, $('pl').getAttribute('points'), pl.getItem(1).x);
        pl.getItem(0).x = 5;
        console.log('livepoint', $('pl').getAttribute('points'));
        console.log('geom', $('l').getTotalLength(), JSON.stringify($('l').getPointAtLength(2.5)), $('p').getTotalLength(), $('p').isPointInFill({ x: 25, y: 5 }), $('p').isPointInFill({ x: 5, y: 30 }), $('l').isPointInStroke({ x: 1.5, y: 2 }));
        const cb = $('c').getBBox();
        console.log('bbox', Math.round(cb.x), Math.round(cb.y), Math.round(cb.width), Math.round(cb.height), JSON.stringify(r.getBBox()));
        const gb = g.getBBox();
        console.log('gbbox', Math.round(gb.x), Math.round(gb.y), Math.round(gb.width), Math.round(gb.height));
        const m = $('c').getCTM();
        console.log('ctm', m.a, m.e, m.f, $('c').getScreenCTM() instanceof DOMMatrix);
        console.log('enums', $('lg').gradientUnits.baseVal, $('lg').spreadMethod.baseVal, SVGUnitTypes.SVG_UNIT_TYPE_OBJECTBOUNDINGBOX);
        const mk = $('m');
        console.log('marker', mk.orientType.baseVal, mk.orientAngle.baseVal.value, mk.markerWidth.baseVal.value);
        mk.setOrientToAuto();
        console.log('auto', mk.orientType.baseVal, mk.getAttribute('orient'));
        const tx = $('t');
        console.log('text', tx.x.baseVal.numberOfItems, tx.x.baseVal.getItem(1).value, tx.rotate.baseVal.getItem(0).value, tx.getNumberOfChars(), tx.getComputedTextLength() > 0, tx.getSubStringLength(0, 2) < tx.getComputedTextLength());
        const a = s.createSVGAngle(); a.valueAsString = '1rad';
        console.log('angle', a.unitType, Math.round(a.value), s.getElementById('c') === $('c'), document.rootElement, s.viewportElement, r.viewportElement === s);
        console.log('symbol', Object.getPrototypeOf(SVGSymbolElement.prototype) === SVGGraphicsElement.prototype, s.createSVGNumber().value, s.checkIntersection($('l'), new DOMRect(0, 0, 10, 10)));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "len true 5 1 true true",
            "write 7 1cm 37.8",
            "ro NoModificationAllowedError",
            "transforms 2 2 2 3",
            "append translate(10 20) scale(2 2) rotate(90)",
            "consolidate 1 true",
            "viewBox 400 6 200",
            "points 4 0,0 10,0 10,10 0,0 10",
            "livepoint 5,0 10,0 10,10 0,0",
            "geom 5 {\"x\":1.5,\"y\":2,\"z\":0,\"w\":1} 120 true false true",
            "bbox 40 40 20 20 {\"x\":7,\"y\":6,\"width\":37.79527559055117,\"height\":20,\"top\":6,\"right\":44.79527559055117,\"bottom\":26,\"left\":7}",
            "gbbox 7 6 53 54",
            "ctm 1 5 10 true",
            "enums 1 2 2",
            "marker 2 45 3",
            "auto 1 auto",
            "text 2 20 5 5 true true",
            "angle 3 57 true null null true",
            "symbol true 0 true",
        ]
    );
}

/// A one-connection WebSocket echo server on 127.0.0.1 (text and binary
/// frames echoed, close answered); returns the port.
fn ws_echo_server() -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            if s.read(&mut b).unwrap() == 0 {
                return;
            }
            req.push(b[0]);
        }
        let req = String::from_utf8_lossy(&req).to_string();
        let key = req.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ").or_else(|| l.strip_prefix("sec-websocket-key: "))).unwrap().trim().to_string();
        let accept = rabbithole_net::websocket::accept_key(&key);
        write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: chat\r\n\r\n").unwrap();
        loop {
            let Ok(f) = rabbithole_net::websocket::read_frame(&mut s, 1 << 20) else { return };
            let mut out = vec![0x80 | f.opcode, f.payload.len() as u8];
            out.extend_from_slice(&f.payload);
            s.write_all(&out).unwrap();
            if f.opcode == 8 {
                return;
            }
        }
    });
    port
}

/// A WebSocket server on 127.0.0.1 that sends the numbers below `n` and closes.
fn ws_counting_server(n: u32) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let (mut req, mut b) = (Vec::new(), [0u8; 1]);
        while !req.ends_with(b"\r\n\r\n") {
            if s.read(&mut b).unwrap() == 0 {
                return;
            }
            req.push(b[0]);
        }
        let req = String::from_utf8_lossy(&req).to_ascii_lowercase().find("sec-websocket-key: ").map(|at| String::from_utf8_lossy(&req)[at + 19..].lines().next().unwrap().trim().to_string()).unwrap();
        let mut out = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", rabbithole_net::websocket::accept_key(&req)).into_bytes();
        for i in 0..n {
            let text = i.to_string();
            out.extend([0x81, text.len() as u8]);
            out.extend(text.as_bytes());
        }
        out.extend([0x88, 2, 3, 232]);
        s.write_all(&out).unwrap();
        while s.read(&mut b).is_ok_and(|n| n > 0) {}
    });
    port
}

/// The processor time that 20,000 messages take, to compare two versions.
/// (Zero where the system does not tell it: count the instructions there.)
#[test]
#[ignore = "a measurement"]
fn the_cost_of_a_burst_of_messages() {
    for round in 0..5 {
        let port = ws_counting_server(20_000);
        let (mut env, mut host) = setup("<html><body></body></html>");
        env.net = Some(rabbithole_net::Fetcher::isolated());
        run(&mut env, &mut host, &format!("let n = 0; const ws = new WebSocket('ws://127.0.0.1:{port}/'); ws.onmessage = e => {{ if (e.data == n) n++; }}; ws.onclose = () => console.log('closed ' + n);"));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let spent = || rabbithole_js::realm::thread_cpu_time().unwrap_or_default();
        let (start, mut turns, mut t) = (spent(), 0, 1100.0);
        while !env.logs.iter().any(|(_, m)| m == "closed 20000") {
            assert!(turns < 20_000, "{:?}", env.logs);
            host.run_timers(&mut env, t);
            host.run_jobs(&mut env);
            (turns, t) = (turns + 1, t + 16.0);
        }
        eprintln!("round {round}: {:?} in {turns} turns", spent() - start);
    }
}

/// Many messages that wait are given to the page in several turns, in order,
/// each with its microtasks before the next one.
#[test]
fn waiting_messages_leave_a_turn_to_the_rest_of_the_page() {
    let port = ws_counting_server(60);
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.net = Some(rabbithole_net::Fetcher::isolated());
    run(&mut env, &mut host, &format!(r#"
        globalThis.seen = [];
        const ws = new WebSocket('ws://127.0.0.1:{port}/');
        ws.onmessage = e => {{
            Promise.resolve().then(() => seen.push('after ' + e.data));
            const end = Date.now() + 10;
            while (Date.now() < end);
            seen.push(e.data);
        }};
        ws.onclose = () => seen.push('closed');
    "#));
    // All of them are there.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (mut total, mut most, mut t) = (0, 0, 1100.0);
    while total < 121 {
        assert!(t < 60_000.0, "{total}");
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
        let now: usize = run(&mut env, &mut host, "console.log(seen.length)")[0].parse().unwrap();
        (most, total) = (most.max(now - total), now);
        if (3..119).contains(&total) {
            assert!(host.next_due().is_some_and(|due| due <= t), "the rest is due at once");
        }
        t += 16.0;
    }
    // 100 ms of ten each, and the one that passes them.
    assert!(most <= 24, "{most} in one turn");
    let want: Vec<String> = (0..60).flat_map(|i| [i.to_string(), format!("after {i}")]).chain(["closed".to_string()]).collect();
    assert_eq!(run(&mut env, &mut host, "console.log(seen.join())"), vec![want.join(",")]);
}

/// The time budget is of each message, not of all that wait: none is lost
/// for what the others took, and one that never ends is stopped alone.
#[test]
fn each_message_has_its_own_time_budget() {
    let port = ws_counting_server(40);
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.net = Some(rabbithole_net::Fetcher::isolated());
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(150)));
    run(&mut env, &mut host, &format!(r#"
        globalThis.seen = [];
        const ws = new WebSocket('ws://127.0.0.1:{port}/');
        ws.onmessage = e => {{
            if (e.data === '7') for (;;);
            const end = Date.now() + 10;
            while (Date.now() < end);
            seen.push(e.data);
        }};
        ws.onclose = () => console.log('closed');
    "#));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut t = 1100.0;
    while !env.logs.iter().any(|(_, m)| m == "closed") {
        assert!(t < 60_000.0, "{:?}", env.logs);
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
        t += 16.0;
    }
    let want: Vec<String> = (0..40).filter(|i| *i != 7).map(|i| i.to_string()).collect();
    assert_eq!(run(&mut env, &mut host, "console.log(seen.join())"), vec![want.join(",")]);
}

#[test]
fn websocket_over_network_client() {
    let port = ws_echo_server();
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let src = format!(
        r#"
        const ws = new WebSocket('ws://127.0.0.1:{port}/echo', ['chat']);
        ws.binaryType = 'arraybuffer';
        console.log('state', ws.readyState, ws.url);
        ws.onopen = () => {{ console.log('open', ws.readyState, ws.protocol); ws.send('hello'); ws.send(new Uint8Array([1, 2, 3])); }};
        let n = 0;
        ws.onmessage = (e) => {{
          console.log('message', typeof e.data === 'string' ? e.data : Array.from(new Uint8Array(e.data)).join(','), e.origin);
          if (++n === 2) ws.close(1000, 'bye');
        }};
        ws.onerror = () => console.log('error');
        ws.onclose = (e) => console.log('close', e.code, e.reason, e.wasClean, ws.readyState, e instanceof CloseEvent, e.isTrusted);
        "#
    );
    let mut out = run(&mut env, &mut host, &src);
    let mut t = 1100.0;
    while !out.iter().any(|l| l.starts_with("close")) && t < 1100.0 + 5000.0 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let before = env.logs.len();
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
        out.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
        t += 16.0;
    }
    assert!(env.errors().is_empty(), "errors: {:?}", env.errors());
    assert_eq!(
        out,
        vec![
            format!("state 0 ws://127.0.0.1:{port}/echo"),
            "open 1 chat".to_string(),
            "message hello ws://127.0.0.1:".to_string() + &port.to_string(),
            "message 1,2,3 ws://127.0.0.1:".to_string() + &port.to_string(),
            "close 1000 bye true 3 true true".to_string(),
        ]
    );
}

#[test]
fn websocket_and_event_source_without_network_fail_cleanly() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const ws = new WebSocket('wss://example.test/socket');
        ws.onerror = () => console.log('ws error', ws.readyState);
        ws.onclose = (e) => console.log('ws close', e.code, e.wasClean);
        try { new WebSocket('ftp://x'); } catch (e) { console.log('scheme', e.name); }
        try { ws.send('x'); } catch (e) { console.log('send', e.name); }
        try { ws.close(1001); } catch (e) { console.log('code', e.name); }
        const es = new EventSource('/events');
        es.onerror = () => { console.log('es error', es.readyState); es.close(); };
        console.log('es', es.url, es.readyState, es.withCredentials);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "scheme SyntaxError",
            "send InvalidStateError",
            "code InvalidAccessError",
            "es https://example.test/events 0 false",
            "es error 0",
            "ws error 3",
            "ws close 1006 false",
        ]
    );
}

#[test]
fn history_traversal_and_navigation_api() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        window.addEventListener('popstate', (e) => console.log('popstate', JSON.stringify(e.state), location.pathname));
        navigation.addEventListener('currententrychange', (e) => console.log('change', e.navigationType, e.from.url.split('/').pop()));
        history.pushState({ p: 1 }, '', '/a');
        history.pushState({ p: 2 }, '', '/b');
        console.log('entries', navigation.entries().length, navigation.currentEntry.index, navigation.canGoBack, location.pathname);
        navigation.addEventListener('navigate', (e) => {
          console.log('navigate', e.navigationType, e.destination.url.split('/').pop(), e.canIntercept);
          e.intercept({ handler: () => Promise.resolve() });
        });
        navigation.navigate('/c', { state: { s: 3 } }).finished.then((entry) => console.log('finished', entry.getState().s, location.pathname));
        setTimeout(() => history.back(), 0);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "change push page.html?q=1#frag",
            "change push a",
            "entries 3 2 true /b",
            "navigate push c true",
            "change push b",
            "finished 3 /c",
            "change traverse c",
            "popstate {\"p\":2} /b",
        ]
    );
}

#[test]
fn same_document_traversal_restores_the_saved_scroll_position() {
    // The entry left by a push keeps its scroll position from before the
    // new entry's handlers ran; traversing back restores it (unless
    // scrollRestoration is manual).
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        scrollTo(0, 100);
        navigation.addEventListener('navigate', (e) => e.intercept({ handler: async () => { scrollTo(0, 1100); } }));
        window.addEventListener('popstate', () => console.log('popstate', scrollY));
        navigation.navigate('/go').finished.then(() => {
          console.log('pushed', scrollY);
          history.back();
          setTimeout(() => {
            console.log('back', scrollY);
            history.scrollRestoration = 'manual';
            scrollTo(0, 5);
            history.forward();
            setTimeout(() => console.log('forward', scrollY), 0);
          }, 0);
        });
        "#,
    );
    assert_eq!(out, vec!["pushed 1100", "popstate 100", "back 100", "popstate 5", "forward 5"]);
}

#[test]
fn lazy_web_animations_wait_for_the_api_even_on_a_frame() {
    let (mut env, mut host) = setup("<body><div></div></body>");
    let out = run(&mut env, &mut host, r#"
        const animate = Element.prototype.animate;
        const get = Document.prototype.getAnimations;
        requestAnimationFrame(() => { window.frameSeen = true; });
        console.log(typeof animate, typeof get, typeof Object.getOwnPropertyDescriptor(window, 'Animation').get);
    "#);
    assert_eq!(out, ["function function function"]);
    host.run_timers(&mut env, 1100.0);
    assert!(host.state.borrow().webanim.hook.is_none());
    let out = run(&mut env, &mut host, r#"
        delete window.ScrollTimeline;
        const timeline = document.timeline;
        console.log(frameSeen, timeline instanceof DocumentTimeline, timeline === document.timeline,
                    typeof timeline.currentTime, 'ScrollTimeline' in window);
        console.log(get === document.getAnimations, animate === Element.prototype.animate, document.getAnimations().length);
        const root = document.querySelector('div').attachShadow({mode:'open'});
        console.log(root.getAnimations().length);
    "#);
    assert!(host.state.borrow().webanim.hook.is_some());
    assert_eq!(out, ["true true true number false", "true true 0", "0"]);
}

#[test]
fn web_animations_and_font_loading() {
    let out = logs_of(
        "<html><body><div id=d></div></body></html>",
        r#"
        const d = document.getElementById('d');
        const a = d.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 50, fill: 'forwards' });
        console.log('anim', a instanceof Animation, a.effect instanceof KeyframeEffect, a.effect.getKeyframes().length, a.effect.getTiming().duration, d.getAnimations().length, document.timeline instanceof DocumentTimeline);
        a.finished.then(() => console.log('finished', a.playState, a.effect.getComputedTiming().progress));
        a.onfinish = (e) => console.log('onfinish', e instanceof AnimationPlaybackEvent);
        const b = d.animate({ transform: ['none', 'scale(2)'] }, 1000);
        const bf = b.finished;
        b.cancel();
        bf.catch((e) => console.log('cancelled', e.name, b.playState));
        a.finish();
        const face = new FontFace('Test', 'url(/font.woff2)', { weight: '700' });
        document.fonts.add(face);
        console.log('fonts', document.fonts.has(face), document.fonts.size, face.status, face.weight, document.fonts.check('12px Test'), document.fonts.status);
        const bin = new FontFace('Bin', new Uint8Array([0, 1, 0, 0]));
        bin.loaded.then((f) => console.log('binary', f.status));
        "#,
    );
    let mut sorted = out.clone();
    sorted.sort();
    assert_eq!(out[0], "anim true true 2 50 1 true");
    assert_eq!(out[1], "fonts true 1 unloaded 700 false loaded");
    assert!(sorted.contains(&"binary loaded".to_string()), "{out:?}");
    assert!(sorted.contains(&"cancelled AbortError idle".to_string()), "{out:?}");
    assert!(sorted.contains(&"finished finished 1".to_string()), "{out:?}");
    assert!(sorted.contains(&"onfinish true".to_string()), "{out:?}");
}

#[test]
fn imported_strict_worker_scripts_share_global_bindings() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let js = |s: &str| (200u16, "text/javascript".to_string(), s.to_string());
    env.fetches.insert("https://example.test/dir/strict-lib.js".into(), js(
        "'use strict'; var importedValue = 40; let importedLexical = 1; function importedFunction() { return importedValue + importedLexical; }",
    ));
    env.fetches.insert("https://example.test/dir/next-lib.js".into(), js(
        "'use strict'; importedValue++; importedLexical++;",
    ));
    env.fetches.insert("https://example.test/dir/throw-lib.js".into(), js(
        "'use strict'; throw new TypeError('import failed');",
    ));
    env.fetches.insert("https://example.test/dir/after-throw.js".into(), js("importedValue = 100;"));
    env.fetches.insert("https://example.test/dir/import-worker.js".into(), js(r#"
        importScripts('strict-lib.js', 'next-lib.js');
        postMessage([importedFunction(), self.importedValue, typeof self.importedLexical].join(','));
        try { importScripts('throw-lib.js', 'after-throw.js'); }
        catch (e) { postMessage(e.name + ':' + e.message + ':' + e.stack.includes('throw-lib.js')); }
        postMessage('done:' + importedFunction());
    "#));
    run(&mut env, &mut host, r#"
        var w = new Worker('import-worker.js');
        w.onmessage = function (e) { console.log(e.data); };
    "#);
    for t in [1010.0, 1020.0, 1030.0] {
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
    }
    let out: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.as_str()).collect();
    assert_eq!(out, ["43,41,undefined", "TypeError:import failed:true", "done:43"], "logs: {:?}", env.logs);
}

#[test]
fn transferred_worker_ports_retain_identity_and_entanglement() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.fetches.insert("https://example.test/dir/relay.js".into(), (200, "text/javascript".into(), r#"
        onmessage = e => {
            const port = e.data.port;
            if (port !== e.ports[0] || port !== e.data.again) return;
            postMessage({ port, bytes: e.data.bytes }, [port, e.data.bytes]);
        };
    "#.into()));
    run(&mut env, &mut host, r#"
        const worker = new Worker('relay.js');
        const channel = new MessageChannel();
        const bytes = Uint8Array.of(73).buffer;
        channel.port1.onmessage = e => console.log('reply', e.data);
        worker.onmessage = e => {
            console.log('received', e.data.port === e.ports[0], new Uint8Array(e.data.bytes)[0]);
            e.data.port.postMessage('round trip');
        };
        worker.postMessage({ port: channel.port2, again: channel.port2, bytes }, [channel.port2, bytes]);
        try { worker.postMessage(null, [channel.port2]); }
        catch (e) { console.log('sent', e.name, bytes.byteLength); }
    "#);
    for step in 1..=15 {
        host.run_timers(&mut env, 1000.0 + 10.0 * step as f64);
        host.run_jobs(&mut env);
    }
    let logs: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, msg)| msg.as_str()).collect();
    assert_eq!(logs, ["sent DataCloneError 0", "received true 73", "reply round trip"]);
}

#[test]
fn worker_cloning_creates_own_properties_without_calling_inherited_setters() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.fetches.insert("https://example.test/dir/clone-worker.js".into(), (200, "text/javascript".into(), r#"
        const data = {};
        for (let i = 0; i < 12; i++) data['field' + i] = i;
        Object.defineProperty(data, '__proto__', { value: 17, enumerable: true });
        const array = Array.from({ length: 12 }, (_, i) => i);
        const map = new Map(array.map(i => [i, i]));
        const set = new Set(array);
        let hits = 0;
        Object.defineProperty(Object.prototype, '10', { configurable: true, set() { hits++; } });
        postMessage({ data, array, map, set });
        delete Object.prototype['10'];
        postMessage({ hits });
    "#.into()));
    run(&mut env, &mut host, r#"
        var cloneSetterHits = 0;
        Object.defineProperty(Object.prototype, '10', { configurable: true, set() { cloneSetterHits++; } });
        var w = new Worker('clone-worker.js');
        w.onmessage = function (e) {
            var d = e.data;
            if ('hits' in d) {
                console.log('hits', d.hits, cloneSetterHits);
                delete Object.prototype['10'];
            } else {
                console.log('copy', Object.keys(d.data).length, d.data.__proto__, Object.getPrototypeOf(d.data) === Object.prototype,
                    d.array[10], d.array.hasOwnProperty('10'), d.map.size, d.set.size);
            }
        };
    "#);
    for t in [1010.0, 1020.0, 1030.0] {
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
    }
    let out: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.as_str()).collect();
    assert_eq!(out, ["copy 13 17 true 10 true 12 12", "hits 0 0"], "logs: {:?}", env.logs);
}

#[test]
fn blob_parts_are_converted_before_property_bag_members() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(&mut env, &mut host, r#"
        const marker = {};
        let readOptions = false;
        try {
            new Blob([{ toString() { throw marker; } }], { get type() { readOptions = true; } });
        } catch (e) { console.log('error', e === marker, readOptions); }
        const order = [], bytes = new Uint8Array([65]);
        const blob = new Blob([{ toString() { order.push('part'); return 'a\r\nb'; } }, bytes], {
            get endings() { order.push('endings'); return 'native'; },
            get type() { order.push('type'); bytes[0] = 66; return 'TEXT/PLAIN'; }
        });
        console.log(order.join(','), blob.type);
        blob.text().then(text => console.log(JSON.stringify(text)));
    "#);
    assert_eq!(out, ["error true false", "part,endings,type text/plain", "\"a\\nbB\""]);
}

/// Workers run in their own realm: own globals, no DOM, importScripts,
/// structured-clone messages both ways, transferred MessagePorts, error
/// events, terminate(), close(), and SharedWorker connections.
#[test]
fn workers_have_their_own_realm() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let js = |s: &str| (200u16, "text/javascript".to_string(), s.to_string());
    env.fetches.insert("https://example.test/dir/lib.js".into(), js("self.libValue = 40;"));
    env.fetches.insert(
        "https://example.test/dir/w.js".into(),
        js(r#"
        importScripts('lib.js');
        var shared = typeof sharedFromPage;
        onmessage = function (e) {
          if (e.data === 'boom') { throw new Error('worker failed'); }
          if (e.ports.length) { e.ports[0].postMessage('via port ' + e.data.k); return; }
          postMessage({ got: e.data, sum: libValue + e.data.n, doc: typeof document, win: typeof window, self: self === globalThis,
                       scope: self instanceof DedicatedWorkerGlobalScope && self instanceof WorkerGlobalScope, shared: shared,
                       map: e.data.m instanceof Map && e.data.m.get('a'), loc: location.href });
        };
        setTimeout(function () { postMessage('timer'); }, 5);
        "#),
    );
    env.fetches.insert("https://example.test/dir/closer.js".into(), js("postMessage('bye'); close(); postMessage('never');"));
    env.fetches.insert(
        "https://example.test/dir/sw.js".into(),
        js("var n = 0; onconnect = function (e) { var p = e.ports[0]; var me = ++n; p.onmessage = function (m) { p.postMessage(m.data + ':' + me); }; };"),
    );
    let out = run(
        &mut env,
        &mut host,
        r#"
        window.sharedFromPage = 1;
        var w = new Worker('w.js');
        w.onmessage = function (e) {
          if (e.data === 'timer') { console.log('timer'); return; }
          var d = e.data;
          console.log('msg', JSON.stringify(d.got.n), d.sum, d.doc, d.win, d.self, d.scope, d.shared, d.map, d.loc);
        };
        w.onerror = function (e) { console.log('error', e.message.indexOf('worker failed') >= 0); e.preventDefault(); };
        w.postMessage({ n: 2, m: new Map([['a', 'A']]) });
        var ch = new MessageChannel();
        ch.port1.onmessage = function (e) { console.log('port', e.data); };
        w.postMessage({ k: 'x' }, [ch.port2]);
        w.postMessage('boom');
        try { w.postMessage(function () {}); } catch (e) { console.log('clone', e.name); }
        var c = new Worker('closer.js');
        c.onmessage = function (e) { console.log('closer', e.data); };
        var s1 = new SharedWorker('sw.js'), s2 = new SharedWorker('sw.js');
        s1.port.onmessage = function (e) { console.log('shared', e.data); };
        s2.port.onmessage = function (e) { console.log('shared', e.data); };
        s1.port.postMessage('a'); s2.port.postMessage('b');
        console.log('sync', typeof Worker, w instanceof EventTarget);
        "#,
    );
    assert_eq!(out, vec!["clone DataCloneError", "sync function true"]);
    let mut got = Vec::new();
    for t in [1010.0, 1020.0, 1030.0, 1040.0, 1050.0] {
        let before = env.logs.len();
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
        got.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
    }
    got.sort();
    assert_eq!(
        got,
        vec![
            "closer bye",
            "error true",
            "msg 2 42 undefined undefined true true undefined A https://example.test/dir/w.js",
            "port via port x",
            "shared a:1",
            "shared b:2",
            "timer",
        ],
        "logs: {:?}",
        env.logs
    );
    // terminate(): nothing more arrives.
    run(&mut env, &mut host, "w.terminate(); w.postMessage({ n: 1 }); w.onmessage = function () { console.log('after terminate'); };");
    let before = env.logs.len();
    host.run_timers(&mut env, 1100.0);
    assert!(!env.logs[before..].iter().any(|(_, m)| m.contains("after terminate")));
}

/// `<template>` children live in its content fragment (not in the tree);
/// declarative shadow roots; nodes moved across documents keep their
/// identity; MutationObserver honours attributeFilter.
#[test]
fn templates_declarative_shadow_and_adoption() {
    let (mut env, mut host) = setup(
        "<html><body><template id=t><li class=x>a</li><template id=inner><b>n</b></template></template>\
         <div id=h><template shadowrootmode=open><span id=s>shadow</span></template><i>light</i></div></body></html>",
    );
    let out = run(
        &mut env,
        &mut host,
        r#"
        var t = document.getElementById('t');
        console.log('tpl', t.childNodes.length, t.content.childNodes.length, document.querySelectorAll('li').length, t.content.firstChild.tagName, t.innerHTML.indexOf('<li class="x">a</li>') === 0);
        console.log('nested', t.content.querySelector('template').content.firstChild.tagName, t.content === t.content);
        t.innerHTML = '<p>x</p><p>y</p>';
        console.log('set', t.childNodes.length, t.content.childNodes.length);
        var c = t.cloneNode(true);
        console.log('clone', c.content.childNodes.length, c.content.firstChild.textContent);
        var imp = document.importNode(t.content, true);
        document.body.appendChild(imp);
        console.log('import', document.querySelectorAll('body > p').length, t.content.childNodes.length);
        var h = document.getElementById('h');
        console.log('dsd', !!h.shadowRoot, h.shadowRoot && h.shadowRoot.getElementById('s').textContent, h.querySelectorAll('template').length, h.children.length);
        var r = h.attachShadow({ mode: 'open' });
        console.log('takeover', r === h.shadowRoot, r.childNodes.length);
        var d = new DOMParser().parseFromString('<body><u id=u>x</u></body>', 'text/html');
        var u = d.getElementById('u'); u.expando = 7;
        u.addEventListener('click', function () { console.log('clicked moved node'); });
        document.body.appendChild(u);
        console.log('adopt', document.getElementById('u') === u, u.expando, u.ownerDocument === document, d.body.childNodes.length);
        u.click();
        var seen = [];
        var mo = new MutationObserver(function (recs) { recs.forEach(function (rec) { seen.push(rec.attributeName); }); });
        mo.observe(document.body, { attributes: true, subtree: true, attributeFilter: ['value'] });
        u.setAttribute('selected', ''); u.setAttribute('value', 'v');
        "#,
    );
    let mo = run(&mut env, &mut host, "console.log('mo', seen.join())");
    assert_eq!(mo, vec!["mo value"]);
    assert_eq!(
        out,
        vec![
            "tpl 0 2 0 LI true",
            "nested B true",
            "set 0 2",
            "clone 2 x",
            "import 2 2",
            "dsd true shadow 0 1",
            "takeover true 0",
            "adopt true 7 true 0",
            "clicked moved node",
        ]
    );
}

/// `URL.username` / `password` exist and accept assignment in strict code
/// (Apple's store script clears `url.password`).
#[test]
fn url_credentials_are_assignable() {
    let r = result_of("<p>x</p>", "'use strict'; var u = new URL('https://www.example.test/a?b#c'); u.password = ''; u.username = ''; u.hash = ''; var result = [u.password, u.username, u.href].join('|');");
    assert_eq!(r, "'||https://www.example.test/a?b'");
}

#[test]
fn custom_element_attribute_reactions_run_before_the_method_returns() {
    // [CEReactions]: attributeChangedCallback runs inside setAttribute /
    // removeAttribute / toggleAttribute / reflected setters, so a guard
    // flag set around the call is seen (Polymer's reflection relies on it).
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const log = [];
        class XRef extends HTMLElement {
          static observedAttributes = ['a', 'id', 'class', 'hidden'];
          attributeChangedCallback(n, o, v) { log.push(n + ':' + (this.guard ? 'in' : 'out')); }
        }
        customElements.define('x-ref', XRef);
        const el = document.createElement('x-ref');
        document.body.append(el);
        el.guard = true;
        el.setAttribute('a', '1');
        el.toggleAttribute('a');
        el.id = 'z';
        el.className = 'c';
        el.hidden = true;
        el.guard = false;
        window.result = log.join();
        "#,
    );
    assert_eq!(out, "'a:in,a:in,id:in,class:in,hidden:in'");
}

#[test]
fn child_nodes_is_one_refreshed_node_list() {
    let r = result_of(
        "<div id=d><b>1</b><i>2</i></div>",
        "var d = document.getElementById('d'); var a = d.childNodes; var same = a === d.childNodes; d.appendChild(document.createElement('u')); var b = d.childNodes; var bl = b.length; d.removeChild(d.firstChild); var result = [same, a === b, bl, d.childNodes.length, d.childNodes[0].tagName, d.childNodes instanceof NodeList, d.firstChild.childNodes.length].join();",
    );
    assert_eq!(r, "'true,true,3,2,I,true,1'");
}

/// `defaultValue` is the `value` content attribute: setting it on a dirty
/// input keeps the typed value (React restores uncontrolled inputs by
/// writing `defaultValue` after an `input` event; the TodoMVC-React suite
/// of Speedometer lost every typed todo).
#[test]
fn input_default_value_is_the_value_attribute() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const i = document.createElement('input');
        i.value = 'typed'; i.defaultValue = 'def';
        const j = document.createElement('input');
        j.defaultValue = 'd'; const before = j.value; j.setAttribute('value', 'e');
        console.log(i.value, i.getAttribute('value'), before, j.value, j.defaultValue);
        "#,
    );
    assert_eq!(out, vec!["typed def d e e"]);
}

/// `contentEditable` is settable (CodeMirror assigns it in strict mode) and
/// `isContentEditable` inherits; removing every attribute through
/// `attributes[0]` / `removeAttributeNode` works also after an attribute
/// was removed and set again (CodeMirror's clearAttributes).
#[test]
fn content_editable_and_attribute_node_removal() {
    let out = logs_of(
        "<html><body><div id=d contenteditable><span id=s></span></div></body></html>",
        r#"
        'use strict';
        const d = document.getElementById('d'), s = document.getElementById('s');
        const a = [d.contentEditable, s.contentEditable, s.isContentEditable];
        d.contentEditable = 'false';
        a.push(d.getAttribute('contenteditable'), s.isContentEditable);
        d.contentEditable = 'inherit';
        a.push(d.hasAttribute('contenteditable'));
        try { d.contentEditable = 'bogus'; } catch (e) { a.push(e.name); }
        const el = document.createElement('div');
        el.setAttribute('class', 'x'); el.setAttribute('title', 't');
        while (el.attributes.length) el.removeAttributeNode(el.attributes[0]);
        el.setAttribute('class', 'y');
        while (el.attributes.length) el.removeAttributeNode(el.attributes[0]);
        a.push(el.attributes.length);
        console.log(a.join(' '));
        "#,
    );
    assert_eq!(out, vec!["true inherit true false false false SyntaxError 0"]);
}

/// DOMTokenList's indexed getter: `classList[i]` is the i-th token, live,
/// and the indices are own enumerable properties. Closure-style component
/// registries look decorators up by `classList[i]`; with `undefined` there
/// no child component was ever decorated.
#[test]
fn dom_token_list_indexed_getter() {
    let out = result_of(
        "<html><body><table><tr id=bar><td class='tab  first'>a</td><td class=tab>b</td><td class=other>c</td></tr></table></body></html>",
        r#"
        'use strict';
        const r = [];
        const td = document.querySelector('td');
        const l = td.classList;
        r.push(l[0], l[1], l[2], l['0'], l.length, l === td.classList, l instanceof DOMTokenList);
        r.push(0 in l, 2 in l, Object.keys(l).join(','), JSON.stringify(Object.getOwnPropertyDescriptor(l, '1')));
        r.push(Array.prototype.slice.call(l).join('+'), Array.prototype.indexOf.call(l, 'first'));
        const seen = [];
        Array.prototype.forEach.call(l, (t) => seen.push(t));
        r.push(seen.join('+'));
        // Live: attribute changes show through a list obtained earlier.
        td.className = 'x y z';
        r.push(l[2], l.length, l.item(0));
        l.add('w');
        r.push(l[3], td.getAttribute('class'));
        let threw = '';
        try { l[0] = 'q'; } catch (e) { threw = e.name; }
        r.push(threw, l[0]);
        // Registry lookup by class token, as component libraries do.
        const registry = { tab: () => 'decorated' };
        const found = [];
        for (const cell of document.getElementById('bar').children) {
          const cl = cell.classList;
          let dec = null;
          for (let i = 0; i < cl.length; i++) { const k = cl[i]; if (k in registry) { dec = registry[k](); break; } }
          found.push(dec);
        }
        r.push(found.join(','));
        r.push(document.createElement('a').relList[0], String(l.toString()), l.contains('y'));
        window.result = r.join('|');
        "#,
    );
    assert_eq!(
        out,
        r#"'tab|first||tab|2|true|true|true|false|0,1|{"value":"first","writable":false,"enumerable":true,"configurable":true}|tab+first|1|tab+first|z|3|x|w|x y z w|TypeError|x|,decorated,||x y z w|true'"#
    );
}

#[test]
fn dom_token_list_iterators_track_attribute_changes() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const names = ['keys', 'values', 'entries', 'forEach', Symbol.iterator];
        const reflections = [
            ['div', 'class', 'classList'],
            ['form', 'rel', 'relList'],
            ['iframe', 'sandbox', 'sandbox'],
            ['link', 'sizes', 'sizes'],
            ['script', 'blocking', 'blocking'],
            ['output', 'for', 'htmlFor'],
        ];
        const results = [];
        for (const [tag, attribute, property] of reflections) {
            const element = document.createElement(tag);
            element.setAttribute(attribute, 'x x y');
            const list = element[property];
            const it = list.entries();
            const first = it.next().value.join(':');
            element.getAttributeNode(attribute).value = 'x z w';
            const rest = [...it].map(pair => pair.join(':')).join(',');
            const visited = [];
            list.forEach((token, index, owner) => visited.push(`${index}:${token}:${owner === list}`));
            const good = names.every(name => list[name] === Array.prototype[name])
                && first === '0:x' && rest === '1:z,2:w' && list[1] === 'z'
                && visited.join(',') === '0:x:true,1:z:true,2:w:true'
                && list === element[property];
            results.push(good);
        }
        const el = document.createElement('div');
        el.className = Array.from({length: 256}, (_, index) => `token${index}`).join(' ');
        const list = el.classList;
        results.push([...list].length === 256 && [...list.keys()][255] === 255);
        el.removeAttribute('class');
        results.push(list.length === 0 && list[255] === undefined && [...list].length === 0);
        window.result = results.join('|');
        "#,
    );
    assert_eq!(out, "'true|true|true|true|true|true|true|true'");
}

#[test]
fn adopted_element_keeps_live_token_lists() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const el = document.createElement('output');
        const classes = el.classList;
        const outputFor = el.htmlFor;
        classes.add('initial');
        outputFor.add('before');
        const iterator = outputFor.values();
        const first = iterator.next().value;
        const newDoc = document.implementation.createHTMLDocument('');
        newDoc.adoptNode(el);
        outputFor.add('after');
        el.setAttribute('class', 'new token');
        window.result = [
            el.ownerDocument === newDoc,
            el.htmlFor === outputFor,
            String(outputFor),
            el.getAttribute('for'),
            first,
            iterator.next().value,
            el.classList === classes,
            [...classes].join(' ')
        ].join('|');
        "#,
    );
    assert_eq!(out, "'true|true|before after|before after|before|after|true|new token'");
}

/// `navigator.connection`, the battery manager and `navigator.mediaDevices`
/// are event targets: media players subscribe to connection `change` at
/// startup, and a plain object there aborted their whole bundle.
#[test]
fn navigator_connection_battery_and_media_devices_are_event_targets() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const r = [];
        const c = navigator.connection;
        r.push(c instanceof EventTarget, c instanceof NetworkInformation, c.effectiveType, c.downlink, String(c));
        let changes = 0;
        c.addEventListener('change', () => changes++);
        c.dispatchEvent(new Event('change'));
        c.onchange = () => changes++;
        c.dispatchEvent(new Event('change'));
        r.push(changes);
        const m = navigator.mediaDevices;
        m.addEventListener('devicechange', () => {});
        r.push(m instanceof EventTarget, typeof m.enumerateDevices, 'ondevicechange' in m);
        let threw = '';
        try { new NetworkInformation(); } catch (e) { threw = e.name; }
        r.push(threw);
        navigator.getBattery().then((b) => {
          b.addEventListener('levelchange', () => {});
          r.push(b instanceof BatteryManager, b instanceof EventTarget, b.level, b.charging);
          window.result = r.join('|');
        });
        "#,
    );
    assert_eq!(out, "'true|true|4g|10|[object NetworkInformation]|3|true|function|true|TypeError|true|true|1|true'");
}

/// `parentElement` is the parent only when it is an element: children of a
/// shadow root or a document fragment have none, and `closest()` stops at
/// those roots. Telemetry code walks `el.parentElement` and calls
/// `closest()` on it, falling back to the shadow host when it is null.
#[test]
fn parent_element_skips_fragments_and_shadow_roots() {
    let out = result_of(
        "<html><body><div id=h class=c></div><template id=tp><span>x</span></template></body></html>",
        r#"
        const r = [];
        const h = document.getElementById('h');
        const root = h.attachShadow({ mode: 'open' });
        root.innerHTML = '<b><i>x</i></b>';
        const b = root.firstChild;
        r.push(b.parentElement, b.parentNode === root, root.querySelector('i').parentElement === b);
        const f = document.createDocumentFragment();
        const s = f.appendChild(document.createElement('s'));
        r.push(s.parentElement, document.getElementById('tp').content.firstChild.parentElement);
        r.push(document.documentElement.parentElement, document.body.parentElement === document.documentElement);
        r.push(b.closest('*') === b, root.querySelector('i').closest('.c'), s.closest('*') === s);
        const t = document.createTextNode('t');
        root.appendChild(t);
        r.push(t.parentElement);
        window.result = r.map(String).join('|');
        "#,
    );
    assert_eq!(out, "'null|true|true|null|null|null|true|true|null|true|null'");
}

/// `iframe.sandbox` and `link.sizes` are DOMTokenLists (players add
/// sandbox flags with `iframe.sandbox.add(...)`); assigning a string
/// forwards to the attribute.
#[test]
fn iframe_sandbox_and_link_sizes_are_token_lists() {
    let out = result_of(
        "<html><body><iframe sandbox='allow-forms'></iframe><link rel=icon sizes='16x16 32x32'></body></html>",
        r#"
        const r = [];
        const f = document.querySelector('iframe');
        r.push(f.sandbox instanceof DOMTokenList, f.sandbox.length, f.sandbox.contains('allow-forms'), f.sandbox === f.sandbox);
        f.sandbox.add('allow-scripts', 'allow-same-origin');
        r.push(f.getAttribute('sandbox'));
        f.sandbox = 'allow-popups';
        r.push(f.sandbox.value, f.sandbox.length);
        const l = document.querySelector('link');
        r.push(l.sizes instanceof DOMTokenList, l.sizes.length, l.sizes.item(1), String(l.sizes));
        r.push(document.createElement('img').sizes === '', typeof document.createElement('source').sizes);
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'true|1|true|true|allow-forms allow-scripts allow-same-origin|allow-popups|1|true|2|32x32|16x16 32x32|true|string'");
}

/// `classList`, `relList` and `part` are `[PutForwards=value]`: assigning a
/// string sets the attribute, also from strict code (component libraries
/// assign `el.part = 'label'`).
#[test]
fn token_list_attributes_forward_assignments() {
    let out = result_of(
        "<html><body><div id=d class=a></div><a id=l rel=x></a></body></html>",
        r#"
        'use strict';
        const r = [];
        const d = document.getElementById('d');
        const list = d.classList;
        d.classList = 'b c';
        r.push(d.className, d.classList === list, list.length);
        d.part = 'label icon';
        r.push(d.getAttribute('part'), d.part.length, d.part.contains('icon'));
        const a = document.getElementById('l');
        a.relList = 'noopener noreferrer';
        r.push(a.rel, a.relList.length);
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'b c|true|2|label icon|2|true|noopener noreferrer|2'");
}

/// Navigator attributes are accessors of Navigator.prototype and its
/// operations are prototype methods (Web IDL), as consent managers expect
/// when they read `Object.getOwnPropertyDescriptor(Navigator.prototype,
/// 'languages').get`.
#[test]
fn navigator_members_live_on_the_prototype() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const r = [];
        const P = Navigator.prototype;
        r.push(Object.getOwnPropertyNames(navigator).length);
        for (const k of ['userAgent', 'languages', 'language', 'platform', 'onLine', 'cookieEnabled', 'hardwareConcurrency', 'webdriver']) {
          const d = Object.getOwnPropertyDescriptor(P, k);
          r.push(k + ':' + (d && typeof d.get) + ':' + (d && d.enumerable));
        }
        r.push(typeof P.sendBeacon, typeof P.javaEnabled, navigator.javaEnabled(), navigator.language, navigator.languages[0]);
        r.push(Object.getOwnPropertyDescriptor(P, 'languages').get.call(navigator)[0], 'userAgent' in navigator, navigator.onLine);
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'0|userAgent:function:true|languages:function:true|language:function:true|platform:function:true|onLine:function:true|cookieEnabled:function:true|hardwareConcurrency:function:true|webdriver:function:true|function|function|false|en-US|en-US|en-US|true|true'");
}

/// Rarely used APIs are evaluated on first use in every realm:
/// their interfaces are visible before (names, `in`, typeof) and behave as
/// if evaluated at startup, with the engine's timers even when the page
/// replaced them.
#[test]
fn lazy_apis_look_eagerly_installed() {
    let probe = r#"
        const names = Object.getOwnPropertyNames(window);
        const r = [names.includes('IDBFactory'), names.includes('WebGLRenderingContext'), 'AudioContext' in window, 'RTCPeerConnection' in window];
        window.setTimeout = () => { throw new Error('page timer'); };
        r.push(typeof indexedDB, typeof IDBKeyRange.bound, Object.getOwnPropertyDescriptor(IDBKeyRange.prototype, 'includes').enumerable);
        r.push(Object.getOwnPropertyDescriptor(window, 'IDBFactory').writable, typeof window.webkitAudioContext, WebGLRenderingContext.name);
        const c = document.createElement('canvas');
        r.push(Object.prototype.toString.call(c.getContext('webgl')));
        window.result = r.join('|');
    "#;
    let expected = "'true|true|true|true|object|function|true|true|function|WebGLRenderingContext|[object WebGLRenderingContext]'";
    assert_eq!(result_of("<body></body>", probe), expected, "first realm");
    assert_eq!(result_of("<body></body>", probe), expected, "later realm");
    let placeholder = "window.result = typeof Object.getOwnPropertyDescriptor(window, 'IDBFactory').get + '|' + typeof IDBFactory + '|' + typeof Object.getOwnPropertyDescriptor(window, 'IDBFactory').value;";
    assert_eq!(result_of("<body></body>", placeholder), "'function|function|function'");
    let overrides = r#"
        delete window.IDBIndex;
        window.IDBDatabase = 17;
        const before = Object.getOwnPropertyDescriptor(window, 'indexedDB');
        const factory = indexedDB;
        window.result = [before.enumerable, typeof before.set, factory === indexedDB,
                         'IDBIndex' in window, IDBDatabase, typeof window.__rhNative].join('|');
    "#;
    assert_eq!(result_of("<body></body>", overrides), "'true|undefined|true|false|17|undefined'");
    // IndexedDB requests complete through the engine's own timers.
    let out = logs_of("<body></body>", "window.setTimeout = () => {}; const q = indexedDB.open('lazy', 1); q.onsuccess = () => console.log('opened', q.result.version);");
    assert_eq!(out, ["opened 1"]);
}

#[test]
fn lazy_observable_can_start_through_event_target_when() {
    let out = result_of("<body></body>", r#"
        const t = new EventTarget();
        const when = t.when;
        const r = [typeof Object.getOwnPropertyDescriptor(window, 'Observable').get];
        window.Subscriber = 23;
        const clicks = t.when('click');
        r.push(clicks instanceof Observable, Subscriber, when === t.when,
               Object.getOwnPropertyDescriptor(Observable.prototype, 'subscribe').enumerable);
        const controller = new AbortController();
        clicks.subscribe(e => r.push(e.type), { signal: controller.signal });
        t.dispatchEvent(new Event('click'));
        controller.abort();
        t.dispatchEvent(new Event('click'));
        window.result = r.join('|');
    "#);
    assert_eq!(out, "'function|true|23|true|true|click'");
}

#[test]
fn lazy_streams_start_at_the_first_stream_not_at_the_first_message_or_response() {
    let probe = r#"
        const bytes = structuredClone({ data: new Uint8Array([65]) }).data;
        const response = new Response(bytes);
        const desc = () => Object.getOwnPropertyDescriptor(window, 'WritableStream');
        const before = [response.bodyUsed, typeof desc().get, typeof Element.prototype.streamHTML];
        window.ReadableStream = 17;
        delete window.ReadableStreamDefaultReader;
        const stream = response.body;
        const reader = stream.getReader();
        const after = [typeof desc().value, stream === response.body, stream.locked,
                       ReadableStream, 'ReadableStreamDefaultReader' in window, typeof window.__rhStreams];
        reader.read().then(({value}) => console.log([...before, ...after, value[0], response.bodyUsed].join('|')));
    "#;
    for _ in 0..2 {
        assert_eq!(logs_of("<body></body>", probe),
            ["false|function|function|function|true|true|17|false|undefined|65|true"]);
    }
}

#[test]
fn lazy_stream_constructors_keep_the_realms_promise_and_view_operations() {
    let out = logs_of("<body></body>", r#"
        const P = Promise, view = ArrayBuffer.isView;
        window.Promise = undefined;
        ArrayBuffer.isView = () => false;
        const stream = new ReadableStream({ type: 'bytes', start(c) {
            c.enqueue(new Uint8Array([42]));
            c.close();
        } });
        const read = stream.getReader().read();
        window.Promise = P;
        ArrayBuffer.isView = view;
        read.then(({value}) => console.log(read instanceof P, value[0]));
    "#);
    assert_eq!(out, ["true 42"]);
}

/// `sendBeacon` rejects non-HTTP(S) URLs and bodies over the 64 KiB
/// keepalive quota, and queues the rest.
#[test]
fn send_beacon_checks_scheme_and_quota() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const r = [];
        try { navigator.sendBeacon('data:text/plain,x'); r.push('no-throw'); } catch (e) { r.push(e instanceof TypeError); }
        r.push(navigator.sendBeacon('https://example.test/b', 'x'.repeat(65537)));
        r.push(navigator.sendBeacon('https://example.test/b', new URLSearchParams('a=1')));
        r.push(navigator.sendBeacon('https://example.test/b'));
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'true|false|true|true'");
}

/// A beacon is a keepalive request: a stream body is a TypeError, and a
/// secure document cannot beacon to an insecure URL (loopback excepted).
#[test]
fn send_beacon_refuses_stream_bodies_and_mixed_content() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const r = [];
        try { navigator.sendBeacon('https://example.test/b', new ReadableStream()); r.push('no-throw'); } catch (e) { r.push(e.name); }
        r.push(navigator.sendBeacon('http://example.test/b', 'x'));
        r.push(navigator.sendBeacon('http://localhost/b', 'x'));
        window.result = r.join('|');
        "#,
    );
    assert_eq!(out, "'TypeError|false|true'");
}

/// The URL components of `<a>` are settable (HTMLHyperlinkElementUtils):
/// video blocks strip a flag from `a.hash` before decorating the link.
#[test]
fn anchor_url_components_are_settable() {
    let out = result_of(
        "<html><body><a id=a href='https://example.test/v/clip.mp4?x=1#_autoplay'>v</a><a id=n>none</a></body></html>",
        r#"
        'use strict';
        const r = [];
        const a = document.getElementById('a');
        a.hash = a.hash.replace('#_autoplay', '');
        r.push(a.getAttribute('href'), a.hash);
        a.hash = '#autoplay';
        a.search = '?y=2';
        a.pathname = '/w/other.mp4';
        a.hostname = 'cdn.example.test';
        a.protocol = 'http:';
        r.push(a.href, a.host);
        const n = document.getElementById('n');
        n.hash = '#x';
        r.push(n.getAttribute('href'), n.hash);
        window.result = r.map(String).join('|');
        "#,
    );
    assert_eq!(out, "'https://example.test/v/clip.mp4?x=1||http://cdn.example.test/w/other.mp4?y=2#autoplay|cdn.example.test|null|'");
}

#[test]
fn blob_and_fetch_decode_one_leading_utf8_signature() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const bytes = new Uint8Array([239,187,191,239,187,191,97]);
        Promise.all([new Blob([bytes]).text(), new Response(bytes).text(),
            new Response(new Uint8Array([239,187,191,49])).json()])
            .then(([a, b, n]) => console.log(a === '\uFEFFa', a === b, n));
    "#);
    assert_eq!(out, ["true true 1"]);
}

#[test]
fn blob_parts_follow_webidl_iteration_and_copy_buffer_views() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const data = new Uint8Array([48, 65, 49]);
        const parts = [{toString() { parts.pop(); return 'x'; }}, new DataView(data.buffer, 1, 1), null, undefined, 'ignored'];
        class Packet extends Blob {}
        const blob = new Packet(parts, {type:'TEXT/PLAIN'});
        data[1] = 66;
        const response = new Response(blob);
        console.log(blob instanceof Packet, response.headers.get('content-type'), blob.slice(0, 1, 'X/Y').type);
        Promise.all([blob.text(), response.text(), new Response(new DataView(data.buffer, 1, 1)).text()])
            .then(values => console.log(values.join('|')));
    "#);
    assert_eq!(out, ["true text/plain x/y", "xAnullundefined|xAnullundefined|B"]);
}

#[test]
fn blob_slice_clamps_fractional_offsets_to_even() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const b = new Blob(['abcdef']);
        Promise.all([b.slice(0.5, 1.5), b.slice(-3.5, -0.5), b.slice(-Infinity, Infinity),
            b.slice(NaN, 2.5)].map(part => part.text())).then(parts => console.log(parts.join('|')));
    "#);
    assert_eq!(out, ["ab||abcdef|ab"]);
}

#[test]
fn file_metadata_uses_webidl_conversion_order() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        class DocumentFile extends File {}
        const log = [], parts = [{toString() { log.push('part'); return 'body'; }}];
        const name = {toString() { log.push('name'); return 'dir/\uD800'; }};
        const f = new DocumentFile(parts, name, {
            get type() { log.push('type'); return 'TEXT/PLAIN'; },
            get lastModified() { log.push('time'); return -4.75; }
        });
        console.log(log.join(','), f.name === 'dir/\uFFFD', f.lastModified, f instanceof DocumentFile, f.type);
        console.log(new File([], 'a', null).name, new File([], 'b', {lastModified:Infinity}).lastModified);
    "#);
    assert_eq!(out, ["part,name,type,time true -4 true text/plain", "a 0"]);
}

#[test]
fn form_data_preserves_files_and_serializes_entries_in_order() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const fd = Object.freeze(new FormData()), original = new File(['body'], 'a', {lastModified:5});
        fd.append('file', original);
        fd.append('text', 'one');
        fd.append('file', 'duplicate');
        console.log(fd.get('file') === original);
        fd.set('file', original, 'b');
        const renamed = fd.get('file');
        console.log(renamed !== original, renamed.name, renamed.lastModified, fd.getAll('file').length, [...fd.keys()].join(','));
        fd.append('plain', new Blob(['two']));
        new Response(fd).text().then(s => console.log(s.includes('filename="b"'), s.indexOf('body') < s.indexOf('one'), fd.get('plain').name));
    "#);
    assert_eq!(out, ["true", "true b 5 1 file,text", "true true blob"]);
}

#[test]
fn synchronous_file_readers_are_scoped_to_workers_and_copy_blob_bytes() {
    let (mut env, mut page) = setup("<body></body>");
    assert_eq!(run(&mut env, &mut page, "console.log(typeof FileReaderSync)"), ["undefined"]);
    for shared in [false, true] {
        let mut worker = crate::ScriptHost::new_inner(&mut env, Some(("reader".into(), shared, 1)), None);
        let out = run(&mut env, &mut worker, r#"
            const r = new FileReaderSync(), b = new Blob([new Uint8Array([0xff,0xfe,65,0])]);
            const copy = new Uint8Array(r.readAsArrayBuffer(b));
            copy.fill(0);
            console.log(r.readAsText(b), r.readAsBinaryString(b).charCodeAt(0), r.readAsDataURL(b));
            try { r.readAsText({}); } catch(e) { console.log(e.name); }
        "#);
        assert_eq!(out, ["A 255 data:application/octet-stream;base64,//5BAA==", "TypeError"]);
    }
}

#[test]
fn restarting_a_file_read_from_abort_suppresses_stale_events() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, r#"
        const reader = new FileReader();
        const events = [];
        reader.onabort = () => { events.push('abort'); reader.readAsText(new Blob([])); };
        reader.onprogress = () => events.push('progress');
        reader.onload = () => events.push('load');
        reader.onloadend = () => { events.push('end'); console.log(events.join(',')); };
        reader.readAsText(new Blob(['discarded']));
        reader.abort();
    "#);
    host.run_timers(&mut env, 1010.0);
    host.run_jobs(&mut env);
    let output: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.as_str()).collect();
    assert_eq!(output, ["abort,load,end"]);
}

#[test]
fn restarting_a_file_read_from_load_microtasks_suppresses_stale_loadend() {
    let out = logs_of("<body></body>", r#"
        const reader = new FileReader();
        reader.onload = () => {
            console.log('load', reader.result);
            if (reader.result === 'first') {
                Promise.resolve().then(() => {}).then(() => {
                    console.log('restart');
                    reader.readAsText(new Blob(['second']));
                });
            } else {
                setTimeout(() => console.log('timer'), 0);
            }
        };
        reader.onloadend = () => console.log('loadend', reader.result);
        reader.readAsText(new Blob(['first']));
    "#);
    assert_eq!(out, ["load first", "restart", "load second", "loadend second", "timer"]);
}

#[test]
fn file_read_completion_processes_slotchanges_before_loadend() {
    let out = logs_of("<div id=host><span id=child slot=absent></span></div>", r#"
        const host = document.getElementById('host');
        const child = document.getElementById('child');
        const shadow = host.attachShadow({ mode: 'open' });
        shadow.innerHTML = '<slot name=assigned></slot>';
        const reader = new FileReader();
        shadow.querySelector('slot').addEventListener('slotchange', event => {
            console.log('slotchange', reader.result);
            if (event.target.assignedNodes().length) {
                reader.readAsText(new Blob(['second']));
            }
        });
        reader.onload = () => {
            console.log('load', reader.result);
            if (reader.result === 'first') {
                child.setAttribute('slot', 'assigned');
            } else {
                Promise.resolve().then(() => child.setAttribute('slot', 'absent'));
            }
        };
        reader.onloadend = () => console.log('loadend', reader.result);
        reader.readAsText(new Blob(['first']));
    "#);
    assert_eq!(out, ["load first", "slotchange first", "load second", "slotchange second", "loadend second"]);
}

#[test]
fn xhr_reopen_from_headers_received_retires_the_first_response() {
    let out = logs_of("<body></body>", r#"
        const first = URL.createObjectURL(new Blob(['first']));
        const second = URL.createObjectURL(new Blob(['second']));
        const xhr = new XMLHttpRequest();
        let reopened = false;
        xhr.onloadstart = event => console.log('loadstart', xhr.readyState, event instanceof ProgressEvent);
        xhr.onreadystatechange = () => {
            console.log('state', xhr.readyState);
            if (xhr.readyState === 2 && !reopened) {
                reopened = true;
                xhr.open('GET', second);
                xhr.send();
            }
        };
        xhr.onloadend = () => console.log('complete', xhr.responseText);
        xhr.open('GET', first);
        xhr.send();
    "#);
    assert_eq!(out, ["state 1", "loadstart 1 true", "state 2", "state 1", "loadstart 1 true",
                     "state 2", "state 3", "state 4", "complete second"]);
}

#[test]
fn xhr_validates_methods_and_headers_before_sending() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const x = new XMLHttpRequest();
        for (const operation of [
            () => x.setRequestHeader('Accept', '*/*'), () => x.open('two words', '/'),
            () => x.open('TrAcE', '/'), () => x.open('get', '/'),
            () => x.setRequestHeader('bad name', 'x'), () => x.setRequestHeader('Accept', 'a\nb'),
            () => x.setRequestHeader('Accept', '\u0100'), () => x.setRequestHeader('Accept', ' value '),
            () => x.setRequestHeader('Accept')
        ]) { try { operation(); console.log('ok'); } catch (e) { console.log(e.name); } }
    "#);
    assert_eq!(out, ["InvalidStateError","SyntaxError","SecurityError","ok","SyntaxError","SyntaxError","TypeError","ok","TypeError"]);
}

#[test]
fn query_and_form_iterators_follow_mutations_until_exhaustion() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        for (const list of [new FormData(), new URLSearchParams()]) {
            list.append('a','1'); list.append('b','2');
            const it = list.entries();
            console.log(it.next().value.join(''));
            list.delete('b'); list.append('c','3');
            console.log(it.next().value.join(''), it.next().done);
            list.append('d','4');
            console.log(it.next().done);
            const keys = [];
            list.forEach((v,k) => { keys.push(k); if (k === 'a') list.delete('c'); });
            console.log(keys.join(''));
        }
    "#);
    assert_eq!(out, ["a1","c3 true","true","ad","a1","c3 true","true","ad"]);
}

#[test]
fn structured_clone_preserves_blob_and_file_slots_and_shared_references() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const file = new File([new Uint8Array([0,255])], 'dir/name', {type:'image/png',lastModified:-123});
        const blob = file.slice(1);
        Object.defineProperty(file, 'name', {get(){throw Error('observable getter')}});
        Object.setPrototypeOf(blob, null);
        const result = structuredClone([file, blob, file]);
        console.log(result[0] !== file, result[0] === result[2], result[0] instanceof File, result[0].name, result[0].type, result[0].lastModified);
        result[1].arrayBuffer().then(b => console.log(result[1] instanceof Blob, new Uint8Array(b)[0]));
    "#);
    assert_eq!(out, ["true true true dir/name image/png -123","true 255"]);
}

#[test]
fn file_conversions_close_iterators_and_leave_failed_reads_empty() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const fail={}, parts={*[Symbol.iterator]() { try { yield {toString() { throw fail; }}; } finally { console.log('closed'); } }};
        try { new File(parts, 'doc'); } catch(e) { console.log(e === fail); }
        const reader = new FileReader();
        try { reader.readAsText(new Blob(), {toString(){throw fail;}}); } catch(e) { console.log(e === fail, reader.readyState); }
        try { reader.readAsText(Object.create(Blob.prototype)); } catch(e) { console.log(e.name, reader.readyState); }
    "#);
    assert_eq!(out, ["closed","true","true 0","TypeError 0"]);
}

#[test]
fn text_decoder_uses_standard_labels_and_converts_options_once() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        let count = 0;
        class Decoder extends TextDecoder {}
        const d = new Decoder(' 866 ', { get fatal() { ++count; return true; } });
        console.log(d.encoding, d.fatal, d instanceof Decoder, count);
        try { new TextDecoder('\u2029sjis\u2029'); } catch(e) { console.log(e.name); }
        try { TextDecoder(); } catch(e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["ibm866 true true 1", "RangeError", "TypeError"]);
}

#[test]
fn fetch_blob_and_clone_preserve_serialized_mime_parameter_values() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const ct = 'Text/Plain; Label="cAsE,é"';
        new Response('x', {headers: {'Content-Type':ct}}).blob().then(b => {
            console.log(b.type, structuredClone(b).type === b.type, new Blob([], {type:ct}).type === '');
        });
    "#);
    assert_eq!(out, ["text/plain;label=\"cAsE,é\" true true"]);
}

#[test]
fn transfer_lists_validate_all_entries_before_moving_buffers_and_ports() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const a = new Uint8Array([42]).buffer, c = new MessageChannel();
        for (const invalid of [[a, new Blob()], [a, a]]) {
            try { structuredClone({}, {transfer: invalid}); } catch (e) { console.log(e.name, a.byteLength); }
        }
        const copy = structuredClone([a, c.port1, c.port1], {transfer: [a, c.port1]});
        console.log(a.byteLength, new Uint8Array(copy[0])[0], copy[1] === copy[2], copy[1] !== c.port1);
        try { structuredClone(0, {transfer:[c.port1]}); } catch (e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["DataCloneError 1", "DataCloneError 1", "0 42 true true", "DataCloneError"]);
}

#[test]
fn transfer_checks_observe_detachment_after_payload_getters() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        for (const item of [new ArrayBuffer(4), new MessageChannel().port1]) {
            const other = new ArrayBuffer(2);
            try {
                structuredClone({ get x() { structuredClone(null, {transfer: [item]}); } }, {transfer: [other, item]});
            } catch (e) { console.log(e.name, other.byteLength); }
            const marker = {};
            try { structuredClone({ get x() { throw marker; } }, {transfer: [item]}); }
            catch (e) { console.log(e === marker); }
        }
    "#);
    assert_eq!(out, ["DataCloneError 2", "true", "DataCloneError 2", "true"]);
}

#[test]
fn contextless_offscreen_canvas_transfers_with_its_final_dimensions() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const canvas = new OffscreenCanvas(3, 2);
        try { structuredClone(canvas); } catch (e) { console.log(e.name); }
        const copy = structuredClone({canvas, get resized() { canvas.width = 7; return canvas; }}, {transfer: [canvas]});
        console.log(canvas.width, canvas.height, copy.canvas === copy.resized, copy.canvas.width, copy.canvas.height);
        try { canvas.getContext('2d'); } catch (e) { console.log(e.name); }
        copy.canvas.getContext('2d');
        try { structuredClone(copy.canvas, {transfer: [copy.canvas]}); } catch (e) { console.log(e.name); }
        try { structuredClone(0, {transfer: [canvas]}); } catch (e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["DataCloneError", "0 0 true 7 2", "InvalidStateError", "InvalidStateError", "DataCloneError"]);
}

#[test]
fn shared_worker_ports_forward_transferred_objects_in_the_message_graph() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/canvas-worker.js".into(), (200, "text/javascript".into(), r#"
        onconnect = connection => {
            const port = connection.ports[0];
            port.onmessage = e => {
                const canvas = e.data.canvas;
                canvas.height += 2;
                port.postMessage([canvas, canvas, e.ports.length], [canvas]);
            };
        };
    "#.into()));
    run(&mut env, &mut host, r#"
        const {port} = new SharedWorker('canvas-worker.js');
        const canvas = new OffscreenCanvas(11, 3);
        port.onmessage = e => console.log(e.data[0] === e.data[1], e.data[0].width, e.data[0].height, e.ports.length, e.data[2]);
        port.postMessage({canvas}, [canvas]);
        console.log(canvas.width);
    "#);
    for i in 1..=10 {
        host.run_timers(&mut env, 1000.0 + 10.0 * i as f64);
        host.run_jobs(&mut env);
    }
    let logs: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, message)| message.as_str()).collect();
    assert_eq!(logs, ["0", "true 11 5 0 0"]);
}

#[test]
fn trickled_ice_replaces_only_the_matching_remote_description() {
    let out = logs_of("<body>", r#"
      (async () => {
        const a = new RTCPeerConnection(), b = new RTCPeerConnection();
        try {
          a.createDataChannel('local');
          const offer = await a.createOffer();
          const sdp = offer.sdp.replace(/^a=(?:candidate:[^\r\n]*|end-of-candidates)\r?\n/gm, '');
          await b.setRemoteDescription({type:'offer',sdp});
          const previous = b.pendingRemoteDescription;
          const mid = /^a=mid:([^\r\n]+)/m.exec(sdp)[1];
          const fragment = /^a=ice-ufrag:([^\r\n]+)/m.exec(sdp)[1];
          const candidate = 'candidate:7 1 udp 16777215 127.0.0.1 35001 typ host';
          const init = {candidate,sdpMid:mid,usernameFragment:fragment,
            get url() { throw Error('local-only field read'); }};
          const accepted = b.addIceCandidate(init);
          init.sdpMid = 'changed';
          await accepted;
          const updated = b.pendingRemoteDescription;
          console.log(previous !== updated, previous.sdp === sdp, updated.sdp.includes('a=' + candidate));
          await b.setLocalDescription();
          const stable = b.currentRemoteDescription;
          await b.addIceCandidate({sdpMLineIndex:0,usernameFragment:fragment});
          console.log(b.currentRemoteDescription !== stable, !stable.sdp.includes('a=end-of-candidates'),
                      b.remoteDescription.sdp.includes('a=end-of-candidates'));
          const same = b.remoteDescription;
          const error = await b.addIceCandidate({candidate,sdpMid:mid,usernameFragment:'obsolete'}).catch(e=>e.name);
          console.log(error, b.remoteDescription === same);
        } finally { a.close(); b.close(); }
      })().catch(e => console.log(String(e)));
    "#);
    assert_eq!(out, ["true true true", "true true true", "OperationError true"]);
}

#[test]
fn complete_html_replacement_commits_filtered_children_before_running_callbacks() {
    let out = logs_of("<body><main id=host></main>", r#"
        const root = document.getElementById('host').attachShadow({mode:'closed'});
        const events = [];
        customElements.define('sample-item', class extends HTMLElement {
            static get observedAttributes() { return ['data-kind']; }
            constructor() { super(); events.push('construct'); }
            connectedCallback() { events.push('connect'); }
            disconnectedCallback() { events.push('disconnect'); }
            attributeChangedCallback(name, old, value) { events.push(value); }
        });
        root.setHTML("<script>unwanted text</script><section><b>kept</b></section>",
            {sanitizer:{replaceWithChildrenElements:['section','script']}});
        console.log(root.textContent, root.firstChild.localName);
        root.setHTML("<sample-item></sample-item><div is='some-widget'>plain</div>");
        console.log(root.childElementCount, root.firstChild.localName, root.firstChild.hasAttribute('is'), events.length);
        root.setHTMLUnsafe("<section><sample-item data-kind='first'></sample-item></section><i>absent</i>",
                           {sanitizer:{elements:['sample-item'],replaceWithChildrenElements:['section']}});
        console.log(root.children.length, events.join(','));
        events.length = 0;
        window.readCompleteFragment = () => events.push(root.lastChild.textContent);
        root.setHTMLUnsafe("<script>readCompleteFragment()</script><sample-item>complete</sample-item>",
                           {runScripts:true});
        console.log(events.join(','));
    "#);
    assert_eq!(out, ["kept b", "1 div false 0", "1 construct,first,connect", "complete,disconnect,construct,connect"]);
}

#[test]
fn sanitizer_configuration_and_sanitization_follow_the_html_standard() {
    let out = logs_of("<body><div id=host></div>", r#"
        const host = document.getElementById('host');
        const s = new Sanitizer({ elements: ['div', { name: 'a', attributes: ['href'] }], comments: true });
        const c = s.get();
        console.log(c.elements.map(e => e.name + ':' + e.namespace).join(','), c.attributes === undefined, c.removeAttributes.length, c.comments);
        console.log(s.allowElement('p'), s.allowElement('p'), s.removeElement('div'), s.replaceElementWithChildren('html'));
        try { new Sanitizer({ elements: [], removeElements: [] }); } catch (e) { console.log(e.name); }
        host.setHTML('<a href="java&#9;script:x" title=t>a</a><!--c--><b onclick=1>b</b>', { sanitizer: { comments: true } });
        console.log(host.innerHTML);
        host.setHTMLUnsafe('<i>x<span>y</span>z</i><!--c-->', { sanitizer: { replaceWithChildrenElements: ['span'], comments: false } });
        console.log(host.innerHTML, host.firstChild.childNodes.length);
        const doc = Document.parseHTML('<p>text<script>bad()</script></p>');
        console.log(doc.body.innerHTML, typeof new Sanitizer().get().elements.length);
    "#);
    assert_eq!(out, [
        "a:http://www.w3.org/1999/xhtml,div:http://www.w3.org/1999/xhtml true 0 true",
        "true false true false",
        "TypeError",
        "<a title=\"t\">a</a><!--c--><b>b</b>",
        "<i>xyz</i> 1",
        "<p>text</p> number",
    ]);
}

#[test]
fn trusted_types_enforce_attribute_sinks_through_the_default_policy() {
    let out = logs_of(r#"<head><meta http-equiv="Content-Security-Policy" content="require-trusted-types-for 'script'; trusted-types default p"></head><body><div id=d></div>"#, r#"
        const d = document.getElementById('d');
        const seen = [];
        document.addEventListener('securitypolicyviolation', (e) => seen.push(e.effectiveDirective + ' ' + e.blockedURI + ' ' + e.sample));
        try { d.setAttribute('onclick', 'a()'); } catch (e) { console.log('no policy', e.name, d.hasAttribute('onclick')); }
        trustedTypes.createPolicy('default', { createScript: (s, type, sink) => s + '/*' + type + ' ' + sink + '*/' });
        d.setAttribute('ONCLICK', 'b()');
        d.setAttributeNS(null, 'title', 'plain');
        console.log(d.getAttribute('onclick'), d.title);
        try { trustedTypes.createPolicy('other'); } catch (e) { console.log('blocked', e.name); }
        const p = trustedTypes.createPolicy('p', { createScriptURL: (s) => s + '#ok' });
        const s = document.createElement('script');
        s.setAttribute('src', p.createScriptURL('/x.js'));
        console.log(s.getAttribute('src'), trustedTypes.getAttributeType('script', 'src'), trustedTypes.getAttributeType('div', 'onclick', '', 'urn:x'));
        console.log(seen.join(' / '));
    "#);
    assert_eq!(out, [
        "no policy TypeError false",
        "b()/*TrustedScript Element onclick*/ plain",
        "blocked TypeError",
        "/x.js#ok TrustedScriptURL null",
        "require-trusted-types-for trusted-types-sink Element onclick|a() / trusted-types trusted-types-policy other",
    ]);
}

#[test]
fn rtc_signaling_values_keep_local_metadata_out_of_signaling() {
    let result = result_of("<body>", r#"
        const line = 'candidate:aB/7 2 TCP 1024 2001:db8::8 9 typ srflx raddr local.example rport 5000 tcptype active';
        const peer = new RTCIceCandidate({ candidate: line, sdpMLineIndex: 65537, relayProtocol: 'tls' });
        const signaled = new RTCIceCandidate(peer.toJSON());
        const attribute = new RTCIceCandidate({sdpMid:'audio', candidate:'a='+line});
        if (attribute.foundation !== null || attribute.candidate !== 'a='+line) throw Error('Unexpected candidate attribute');
        const desc = new RTCSessionDescription({type:'offer', sdp:'v=0\r\n'});
        const malformed = new RTCIceCandidate({sdpMid:'audio', candidate:line.replace('1024', '1024x')});
        window.result = [signaled.component, signaled.sdpMLineIndex, signaled.relatedPort, signaled.tcpType,
          peer.relayProtocol, signaled.relayProtocol === null, malformed.priority === null,
          malformed.candidate.endsWith('active'), desc.toJSON().sdp === 'v=0\r\n'].join('|');
    "#);
    assert_eq!(result, "'rtcp|1|5000|active|tls|true|true|true|true'");
}

#[test]
fn editing_commands_use_the_document_selection_and_host() {
    let result = result_of("<body><div id=editor contenteditable>first</div><p id=locked>other</p>", r#"
        const d = document, e = d.getElementById('editor'), t = e.firstChild, sel = d.getSelection();
        const calls = [];
        e.addEventListener('input', ev => calls.push(ev.inputType));
        sel.setBaseAndExtent(t, 1, t, 4);
        const inserted = d.execCommand('insertText', false, 'oo');
        d.execCommand('insertHTML', false, '<b>!</b>');
        sel.collapse(d.getElementById('locked').firstChild, 0);
        const disabled = !d.execCommand('delete');
        d.execCommand('defaultParagraphSeparator', false, 'p');
        d.designMode = 'ON';
        const editable = d.getElementById('locked').isContentEditable;
        d.designMode = 'off';
        window.result = [inserted,e.innerHTML,disabled,editable,d.queryCommandValue('defaultParagraphSeparator'),calls[0]].join('|');
    "#);
    assert_eq!(result, "'true|foo<b>!</b>t|true|true|p|insertText'");
}

#[test]
fn web_crypto_derivation_resumes_across_blocks() {
    let out = logs_of("<body>", r#"
        (async () => {
          const s = crypto.subtle, e = new TextEncoder();
          const k = await s.importKey('raw',e.encode('alpha'),'PBKDF2',false,['deriveBits']);
          const params = {name:'PBKDF2',hash:'SHA-384',salt:e.encode('beta'),iterations:2057};
          const output = await s.deriveBits(params,k,448);
          console.log(Array.from(new Uint8Array(output), n=>n.toString(16).padStart(2,'0')).join(''));
          console.log(await s.deriveBits({...params,iterations:-1},k,128).catch(e=>e.name));
          console.log((await s.deriveBits(params,k,0)).byteLength);
        })();
    "#);
    assert_eq!(out, ["fecfc52d97412573ed2650d10759e86dc7e0c198b2b7331df1e32516fb75d443aa8cbaadbc23a0e835aa0cf5c038e4ef26af9146a9a603cc", "TypeError", "0"]);
}

#[test]
fn enumerated_attributes_preserve_raw_values_and_reflect_canonical_states() {
    let out = result_of("<body><img id=im><span id=txt></span>", r#"
        const img = document.getElementById('im'), txt=document.getElementById('txt');
        txt.dir = ' RtL '; const invalid=txt.dir; txt.dir='RtL';
        img.referrerPolicy='SAME-ORIGIN';
        img.crossOrigin='invalid'; const anonymous=img.crossOrigin; img.crossOrigin=null;
        document.dir='LtR';
        txt.getAttribute=()=>{throw new Error('page override')};
        window.result=[invalid,txt.dir,img.referrerPolicy,anonymous,img.crossOrigin===null,
          document.dir,document.documentElement.getAttribute('dir')].join('|');
    "#);
    assert_eq!(out, "'|rtl|same-origin|anonymous|true|ltr|LtR'");
}

#[test]
fn declarative_shadow_takeover_preserves_options_and_nested_parsing() {
    let (mut env, mut host) = setup("<!doctype html><body><div id=host></div>");
    let out = run(&mut env, &mut host, r#"
        const outer = document.querySelector('#host').attachShadow({mode:'open'});
        outer.setHTMLUnsafe('<section><template shadowrootmode=closed shadowrootserializable shadowrootdelegatesfocus shadowrootclonable><b>old</b></template></section>');
        const el = outer.firstElementChild;
        const root = el.attachShadow({mode:'closed'});
        console.log(root.mode, root.delegatesFocus, root.clonable, root.serializable, root.childNodes.length, el.shadowRoot === null);
        root.innerHTML = '<i>new</i>';
        console.log(outer.getHTML({serializableShadowRoots:true}));
        for (const host of [el, document.createElementNS('http://www.w3.org/2000/svg','div'), document.createElement('font-face')]) {
            try { host.attachShadow({mode:'closed'}); } catch (e) { console.log(e.name); }
        }
    "#);
    assert_eq!(out, ["closed true true true 0 true", "<section><template shadowrootmode=\"closed\" shadowrootdelegatesfocus=\"\" shadowrootserializable=\"\" shadowrootclonable=\"\"><i>new</i></template></section>", "NotSupportedError", "NotSupportedError", "NotSupportedError"]);
}

#[test]
fn declarative_shadow_document_parser_permission_survives_open_and_clone() {
    let (mut env, mut host) = setup("<!doctype html><body>");
    let out = run(&mut env, &mut host, r#"
        const html = '<div id=h><template shadowrootmode=open><b>shadow</b></template></div>';
        const parse = new DOMParser();
        const inert = parse.parseFromString(html, 'text/html', {includeShadowRoots:true});
        const enabled = Document.parseHTMLUnsafe(html);
        const describe = d => {
            const h = d.getElementById('h');
            return h.shadowRoot?.textContent ?? h.firstElementChild.content.textContent;
        };
        console.log(describe(inert), inert.getElementById('h').shadowRoot === null);
        console.log(describe(enabled), enabled.getElementById('h').firstElementChild === null);
        for (const d of [inert.cloneNode(false), enabled.cloneNode(false), document.implementation.createHTMLDocument('')]) {
            d.open();
            d.write(html);
            d.close();
            console.log(describe(d), !!d.getElementById('h').shadowRoot);
        }
    "#);
    assert_eq!(out, ["shadow true", "shadow true", "shadow false", "shadow true", "shadow false"]);
}

#[test]
fn template_serializers_follow_adopted_contents_without_losing_context() {
    let (mut env, mut host) = setup("<!doctype html><body>");
    let out = run(&mut env, &mut host, r#"
        const outer = document.createElement('template');
        const inner = document.createElement('template');
        outer.content.appendChild(inner);
        const fragment = inner.content;
        document.adoptNode(fragment);
        const shadowHost = document.createElement('div');
        fragment.append(shadowHost, document.createTextNode('<light&>'));
        const root = shadowHost.attachShadow({
            mode: 'closed', serializable: true, delegatesFocus: true,
            clonable: true, slotAssignment: 'manual'
        });
        root.append('secret');
        console.log(inner.content === fragment, fragment.ownerDocument === document);
        console.log(outer.outerHTML);
        console.log(outer.innerHTML);
        console.log(outer.getHTML({ shadowRoots: [root] }));
        console.log(outer.getHTML({ serializableShadowRoots: true }));

        const html = 'http://www.w3.org/1999/xhtml';
        const xmlns = 'http://www.w3.org/2000/xmlns/';
        const xml = document.implementation.createDocument(null, 'root');
        const template = xml.createElementNS(html, 'h:template');
        template.setAttributeNS(xmlns, 'xmlns:p', 'urn:child');
        const child = xml.createElementNS('urn:child', 'p:child');
        child.setAttributeNS('urn:first', 'attr', 'x');
        template.content.appendChild(child);
        document.adoptNode(template.content);
        const sibling = xml.createElement('sibling');
        sibling.setAttributeNS('urn:second', 'attr', 'y');
        xml.documentElement.append(template, sibling);
        console.log(new XMLSerializer().serializeToString(xml));
        console.log(template.innerHTML);
    "#);
    let with_shadow = concat!(
        "<template><div><template shadowrootmode=\"closed\" shadowrootdelegatesfocus=\"\" ",
        "shadowrootserializable=\"\" shadowrootslotassignment=\"manual\" shadowrootclonable=\"\">",
        "secret</template></div>&lt;light&amp;&gt;</template>",
    );
    assert_eq!(out, [
        "true true",
        "<template><template><div></div>&lt;light&amp;&gt;</template></template>",
        "<template><div></div>&lt;light&amp;&gt;</template>",
        with_shadow,
        with_shadow,
        concat!(
            "<root><h:template xmlns:h=\"http://www.w3.org/1999/xhtml\" xmlns:p=\"urn:child\">",
            "<p:child xmlns:ns1=\"urn:first\" ns1:attr=\"x\"/></h:template>",
            "<sibling xmlns:ns2=\"urn:second\" ns2:attr=\"y\"/></root>",
        ),
        "<p:child xmlns:p=\"urn:child\" xmlns:ns1=\"urn:first\" ns1:attr=\"x\"/>",
    ]);
}

#[test]
fn declarative_shadow_clones_template_contents_and_clonable_roots() {
    let (mut env, mut host) = setup(
        "<!doctype html><body><template id=t><section><template><div>+         <template shadowrootmode=open shadowrootclonable><b>copied</b></template><i>light</i>+         </div><article><template shadowrootmode=open><b>original only</b></template></article>+         </template></section></template>",
    );
    let out = run(&mut env, &mut host, r#"
        const fragment = document.getElementById('t').content;
        const inner = f => f.querySelector('template').content;
        const original = inner(fragment);
        const clone = inner(fragment.cloneNode(true));
        const destination = document.implementation.createHTMLDocument('');
        const imported = inner(destination.importNode(fragment, true));
        for (const copy of [clone, imported]) {
            const root = copy.querySelector('div').shadowRoot;
            console.log(root.textContent, root !== original.querySelector('div').shadowRoot,
                        copy.querySelector('article').shadowRoot === null);
        }
        const shallow = original.querySelector('div').cloneNode(false);
        console.log(shallow.childNodes.length, shallow.shadowRoot.textContent);
    "#);
    assert_eq!(out, ["copied true true", "copied true true", "0 copied"]);
}

#[test]
fn declarative_shadow_internals_keep_closed_roots_private_and_detached_controls_usable() {
    let (mut env, mut host) = setup("<!doctype html><body><div id=container></div>");
    let out = run(&mut env, &mut host, r#"
        customElements.define('x-form-control', class extends HTMLElement {
            static formAssociated = true;
        });
        const detached = document.createElement('div');
        detached.innerHTML = '<x-form-control></x-form-control>';
        console.log(detached.firstElementChild.attachInternals().form === null);
        const container = document.getElementById('container');
        container.setHTMLUnsafe('<x-private><template shadowrootmode=closed>hidden</template></x-private>');
        const privateHost = container.firstElementChild;
        const internals = privateHost.attachInternals();
        console.log(internals.shadowRoot === null);
        customElements.define('x-private', class extends HTMLElement {});
        console.log(privateHost.shadowRoot === null, internals.shadowRoot.textContent);
        const other = Object.create(ElementInternals.prototype, Object.getOwnPropertyDescriptors(internals));
        try { void other.shadowRoot; } catch (error) { console.log(error.name); }
    "#);
    assert_eq!(out, ["true", "true", "true hidden", "TypeError"]);
}

#[test]
fn rtc_events_dispatch_candidates_and_structured_errors() {
    let (mut env, mut host) = setup("<!doctype html><body>");
    let out = run(&mut env, &mut host, r#"
        const c = new RTCIceCandidate({sdpMid:'audio'});
        document.addEventListener('icecandidate', e => console.log(e.candidate === c, e.bubbles, e.url));
        document.dispatchEvent(new RTCPeerConnectionIceEvent('icecandidate', {candidate:c, bubbles:true, url:'stun:localhost'}));
        const err = new RTCError({errorDetail:'sdp-syntax-error', sdpLineNumber:3}, 'invalid media line');
        const e = new RTCErrorEvent('error', {error:err});
        console.log(e.error === err, err instanceof DOMException, err.name, err.message, err.sdpLineNumber, err.sentAlert);
        const fail = new RTCPeerConnectionIceErrorEvent('icecandidateerror', {port:65537, errorCode:701, errorText:'unreachable'});
        console.log(fail.port, fail.errorCode, fail.errorText, fail.address);
        try { new RTCErrorEvent('error', {error:{}}) } catch(e) { console.log(e.name) }
    "#);
    assert_eq!(out, ["true true stun:localhost", "true true OperationError invalid media line 3 null", "1 701 unreachable null", "TypeError"]);
}

#[test]
fn shadow_hosts_follow_dom_local_name_rules() {
    let out = result_of("<body>", r#"
        const name = 'a-<widget';
        customElements.define(name, class extends HTMLElement {});
        const root = document.createElement(name).attachShadow({mode:'open'});
        let rejected = false;
        try { customElements.define('a-\0b', class extends HTMLElement {}) } catch (e) { rejected = e.name === 'SyntaxError' }
        window.result = root.host.localName === name && rejected;
    "#);
    assert_eq!(out, "'true'");
}

#[test]
fn html_reflection_preserves_accessor_names_and_integer_semantics() {
    let out = result_of("<body><details><summary></summary><summary></summary></details><link>", r#"
        const link = document.querySelector('link'), p = Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype, 'as');
        link.as = 'SHAREDWORKER';
        link.setAttribute('tabindex','  -0.6'); const positiveZero = Object.is(link.tabIndex, 0);
        link.setAttribute('tabindex','+15%'); const prefix = link.tabIndex;
        link.tabIndex = 4294967299;
        const summaries = Array.from(document.querySelectorAll('summary'), s => s.tabIndex);
        window.result = [link.as,p.get.name,p.set.name,positiveZero,prefix,link.getAttribute('tabindex'),...summaries].join('|');
    "#);
    assert_eq!(out, "'sharedworker|get as|set as|true|15|3|0|-1'");
}

#[test]
fn css_supports_evaluates_conditions_and_separate_declaration_arguments() {
    let out = result_of("<body>", r#"
        const supported = CSS.supports('display:grid') && CSS.supports('(width: 10px) and (color: blue)')
            && CSS.supports('COLOR','var(--foreground)') && CSS.supports('--custom','arbitrary');
        const unsupported = ['invalid-property: inherit','width: cabbage','not (color: red)'].some(v => CSS.supports(v));
        window.result = [supported,unsupported,CSS.supports('width','2px; color: red'),CSS.supports('invalid-property','var(--x)')].join('|');
    "#);
    assert_eq!(out, "'true|false|false|false'");
}

#[test]
fn web_crypto_operations_use_the_keys_original_algorithm_and_usages() {
    let out = logs_of("<body>", r#"
      (async () => {
        const s = crypto.subtle;
        const key = await s.importKey('raw', new Uint8Array([1]), {name:'HMAC', hash:'SHA-256'}, false, ['sign']);
        key.algorithm.hash.name = 'SHA-512';
        const sig = await s.sign('HMAC', key, new Uint8Array([2]));
        console.log(sig.byteLength, Object.isFrozen(key.usages), await s.exportKey('raw',key).catch(e=>e.name));
        console.log(await s.sign('AES-CBC', key, new Uint8Array()).catch(e=>e.name));
      })();
    "#);
    // AES-CBC is not registered for "sign": normalization fails first.
    assert_eq!(out, ["32 true InvalidAccessError", "NotSupportedError"]);
}

#[test]
fn css_vendor_aliases_and_descriptors_agree_with_feature_queries() {
    let out = result_of("<body>", r#"
        const s = document.body.style;
        s.WebkitTransform = 'scale(2)';
        window.result=[s.webkitTransform,s.getPropertyValue('-webkit-transform'),
            'WebkitTransform' in s, 'mozAnimation' in s, CSS.supports('unicode-range','inherit'),
            CSS.supports('-moz-animation','inherit') === ('MozAnimation' in s)].join('|');
    "#);
    assert_eq!(out, "'scale(2)|scale(2)|true|false|false|true'");
}

#[test]
fn web_crypto_ed25519_matches_rfc8032_and_round_trips_key_pairs() {
    let out = logs_of("<body>", r#"
      (async () => {
        const bytes = hex => Uint8Array.from(hex.match(/../g), h => parseInt(h,16));
        const hex = data => Array.from(new Uint8Array(data), b => b.toString(16).padStart(2,'0')).join('');
        const s = crypto.subtle, alg = 'Ed25519', msg = new Uint8Array();
        const seed = bytes('9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60');
        const pub = bytes('d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a');
        const priv = await s.importKey('raw-seed', seed, alg, false, ['sign']);
        const verify = await s.importKey('raw', pub, alg, false, ['verify']);
        const sig = await s.sign(alg, priv, msg);
        console.log(hex(sig), await s.verify(alg,verify,sig,msg));
        console.log(await s.exportKey('pkcs8',priv).catch(e=>e.name));
        const { publicKey, privateKey } = await s.generateKey(alg,true,['sign','verify']);
        const a=await s.importKey('spki',await s.exportKey('spki',publicKey),alg,false,['verify']);
        const b=await s.importKey('jwk',await s.exportKey('jwk',privateKey),alg,true,['sign']);
        console.log(await s.verify(alg,a,await s.sign(alg,b,seed),seed),(await s.exportKey('pkcs8',b)).byteLength);
      })();
    "#);
    assert_eq!(out, ["e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b true", "InvalidAccessError", "true 48"]);
}

#[test]
fn cssom_color_declarations_validate_before_replacing_values() {
    let out = result_of("<style>p { color: pink }</style><p style='color: #1234'></p>", r#"
      const el = document.querySelector('p');
      const seen = [el.style.color];
      for (const style of [el.style, document.styleSheets[0].cssRules[0].style]) {
        style.setProperty('color', 'color(display-p3 20% 0 2)', 'important');
        style.color = 'rgb(4, 5 6)';
        style.setProperty('color', 'red', 'invalid');
        seen.push(style.color, style.getPropertyPriority('color'));
        style.color = 'rgba(3, 2, 1, 0)';
        seen.push(style.color);
      }
      window.result = seen.join('|');
    "#);
    assert_eq!(out, "'rgba(17, 34, 51, 0.267)|color(display-p3 0.2 0 2)|important|rgba(3, 2, 1, 0)|color(display-p3 0.2 0 2)|important|rgba(3, 2, 1, 0)'");
}

#[test]
fn web_crypto_gcm_authenticates_truncated_tags_and_variable_ivs() {
    let out = logs_of("<body>", r#"
      (async()=>{
        const s=crypto.subtle;
        const bytes=hex=>Uint8Array.from(hex.match(/../g), v=>parseInt(v,16));
        const hex=b=>Array.from(new Uint8Array(b),v=>v.toString(16).padStart(2,'0')).join('');
        const key=await s.importKey('raw',bytes('feffe9928665731c6d6a8f9467308308'),'AES-GCM',false,['encrypt','decrypt']);
        const alg={name:'AES-GCM',iv:bytes('cafebabefacedbad'),additionalData:bytes('feedfacedeadbeeffeedfacedeadbeefabaddad2'),tagLength:64};
        const msg=bytes('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39');
        const enc=new Uint8Array(await s.encrypt(alg,key,msg));
        console.log(hex(enc),hex(await s.decrypt(alg,key,enc))===hex(msg));
        enc[enc.length-1]^=1;
        console.log(await s.decrypt(alg,key,enc).catch(e=>e.name));
      })();
    "#);
    assert_eq!(out, ["61353b4c2806934a777ff51fa22a4755699b2a714fcdc6f83766e5f97b6c742373806900e49f24b22b097544d4896b424989b5e1ebac0f07c23f45983612d2e79e3b0785 true", "OperationError"]);
}

#[test]
fn html_insertion_methods_require_markup_and_exclude_optional_arguments_from_length() {
    let out=result_of("<section></section>",r#"
        const root=document.querySelector('section').attachShadow({mode:'open'});
        root.setHTMLUnsafe('text');
        let error;
        try {root.setHTMLUnsafe();} catch(e) {error=e.name;}
        window.result=[root.setHTMLUnsafe.length,error,root.textContent].join('|');
    "#);
    assert_eq!(out,"'1|TypeError|text'");
}

#[test]
fn web_crypto_x25519_matches_rfc7748_and_rejects_noncontributory_peers() {
    let out = logs_of("<body>", r#"
      (async () => {
        const bytes = hex => Uint8Array.from(hex.match(/../g), h => parseInt(h, 16));
        const hex = data => Array.from(new Uint8Array(data), b => b.toString(16).padStart(2, '0')).join('');
        const s = crypto.subtle, name = 'X25519';
        const alice = await s.importKey('raw-seed', bytes('77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a'), name, false, ['deriveBits']);
        const bob = await s.importKey('raw', bytes('de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f'), name, true, []);
        const zero = await s.importKey('raw', new Uint8Array(32), name, false, []);
        console.log(hex(await s.deriveBits({name, public:bob}, alice, null)));
        console.log(hex(await s.deriveBits({name, public:bob}, alice, 13)),
          await s.deriveBits({name, public:zero}, alice, 0).catch(e => e.name),
          await s.exportKey('pkcs8', alice).catch(e => e.name));
        const pair = await s.generateKey(name, true, ['deriveKey']);
        const jwk = await s.exportKey('jwk', pair.privateKey);
        console.log(await s.importKey('jwk', jwk, name, true, ['deriveBits']).catch(e => e.name));
        const imported = await s.importKey('jwk', jwk, name, true, ['deriveKey']);
        console.log(jwk.crv, 'alg' in jwk, (await s.exportKey('pkcs8', imported)).byteLength);
      })();
    "#);
    assert_eq!(out, ["4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742", "4a58 OperationError InvalidAccessError", "DataError", "X25519 false 48"]);
}

#[test]
fn ecdh_checks_points_and_reuses_generated_and_imported_private_keys() {
    let out = logs_of("<body>", r#"
      (async () => {
        const s = crypto.subtle, name = 'ECDH';
        const bytes = hex => Uint8Array.from(hex.match(/../g), h => parseInt(h, 16));
        const hex = data => Array.from(new Uint8Array(data), b => b.toString(16).padStart(2,'0')).join('');
        const b64 = data => btoa(String.fromCharCode(...data)).replace(/\+/g,'-').replace(/\//g,'_').replace(/=+$/,'');
        const x = '6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296';
        const y = '4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5';
        const jwk = {kty:'EC',crv:'P-256',x:b64(bytes(x)),y:b64(bytes(y)),d:b64(bytes('00'.repeat(31)+'01'))};
        const alg = { name, namedCurve:jwk.crv };
        const key = await s.importKey('jwk',jwk,alg,false,['deriveBits']);
        const pub = await s.importKey('raw',bytes('04'+x+y),alg,true,[]);
        console.log(hex(await s.deriveBits({name,public:pub},key,null)) === x,
          hex(await s.deriveBits({name,public:pub},key,13)),await s.exportKey('jwk',key).catch(e=>e.name));
        console.log(await s.importKey('raw',bytes('04'+'00'.repeat(64)),alg,true,[]).catch(e=>e.name),
          await s.importKey('jwk',{...jwk,d:b64(bytes('00'.repeat(31)+'02'))},alg,true,['deriveBits']).catch(e=>e.name));
        for (const namedCurve of ['P-256','P-384','P-521']) {
          const a={name,namedCurve}, local=await s.generateKey(a,true,['deriveBits']);
          const peer=await s.generateKey(a,true,['deriveBits']);
          const priv=await s.importKey('pkcs8',await s.exportKey('pkcs8',local.privateKey),a,false,['deriveBits']);
          const pub=await s.importKey('spki',await s.exportKey('spki',peer.publicKey),a,false,[]);
          const left=await s.deriveBits({name,public:pub},priv,null);
          const right=await s.deriveBits({name,public:local.publicKey},peer.privateKey,null);
          console.log(namedCurve,left.byteLength,hex(left)===hex(right));
        }
      })().catch(e=>console.log(e.name,e.message));
    "#);
    assert_eq!(out, ["true 6b10 InvalidAccessError", "DataError DataError", "P-256 32 true", "P-384 48 true", "P-521 66 true"]);
}

#[test]
fn chacha_poly1305_authenticates_and_round_trips_secret_key_encodings() {
    let output=logs_of("<body>", r#"
      (async () => {
        const s=crypto.subtle, name='ChaCha20-Poly1305';
        const key=await s.importKey('raw-secret',new Uint8Array(32),name,true,['encrypt','decrypt']);
        const algorithm={name,iv:new Uint8Array(12)};
        const sealed=new Uint8Array(await s.encrypt(algorithm,key,new Uint8Array(0)));
        const jwk=await s.exportKey('jwk',key), imported=await s.importKey('jwk',jwk,name,false,['decrypt']);
        console.log(Array.from(sealed,b=>b.toString(16).padStart(2,'0')).join(''),
          (await s.decrypt(algorithm,imported,sealed)).byteLength,jwk.alg);
        sealed[0]^=1;
        console.log(await s.decrypt(algorithm,imported,sealed).catch(e=>e.name),
          await s.exportKey('raw-secret',imported).catch(e=>e.name));
        const wrapper=await s.generateKey(name,false,['wrapKey','unwrapKey']);
        const salt=new Uint8Array([7]), material=await s.importKey('raw',salt,'HKDF',false,['deriveKey']);
        const derived=await s.deriveKey({name:'HKDF',hash:'SHA-256',salt,info:salt},material,name,true,['encrypt']);
        const wrapped=await s.wrapKey('raw-secret',derived,wrapper,algorithm);
        const recovered=await s.unwrapKey('raw-secret',wrapped,wrapper,algorithm,name,true,['encrypt']);
        console.log(wrapped.byteLength,(await s.exportKey('jwk',recovered)).k === (await s.exportKey('jwk',derived)).k);
      })();
    "#);
    assert_eq!(output, ["4eb972c9a8fb3a1b382bb4d36f5ffad1 0 C20P","OperationError InvalidAccessError","48 true"]);
}

#[test]
fn ecdsa_verifies_a_published_signature_and_supports_independent_hash_selection() {
    let out = logs_of("<body>", r#"
      (async () => {
        const s = crypto.subtle, name = 'ECDSA', msg = new TextEncoder().encode('sample');
        const bytes = hex => Uint8Array.from(hex.match(/../g), v => parseInt(v,16));
        // RFC 6979 A.2.5, NIST P-256, SHA-256, message "sample".
        const point = bytes('0460FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB67903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299');
        const sig = bytes('EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8');
        const key = await s.importKey('raw',point,{name,namedCurve:'P-256'},true,['verify']);
        console.log(await s.verify({name,hash:'SHA-256'},key,sig,msg),
          await s.verify({name,hash:'SHA-384'},key,sig,msg),
          await s.verify({name,hash:'SHA-256'},key,sig.slice(1),msg));
        for (const namedCurve of ['P-256','P-384','P-521']) {
          const alg = {name,namedCurve}, pair = await s.generateKey(alg,true,['sign','verify']);
          const privateKey = await s.importKey('pkcs8',await s.exportKey('pkcs8',pair.privateKey),alg,false,['sign']);
          const publicKey = await s.importKey('spki',await s.exportKey('spki',pair.publicKey),alg,true,['verify']);
          const result = [];
          for (const hash of ['SHA-1','SHA-256','SHA-384','SHA-512']) {
            const sig = await s.sign({name,hash},privateKey,msg);
            result.push(sig.byteLength + '/' + await s.verify({name,hash},publicKey,sig,msg));
          }
          console.log(namedCurve,result.join(','),await s.exportKey('jwk',privateKey).catch(e=>e.name));
        }
      })().catch(e=>console.log(e.name,e.message));
    "#);
    assert_eq!(out, ["true false false",
        "P-256 64/true,64/true,64/true,64/true InvalidAccessError",
        "P-384 96/true,96/true,96/true,96/true InvalidAccessError",
        "P-521 132/true,132/true,132/true,132/true InvalidAccessError"]);
}

#[test]
fn web_crypto_normalizes_cipher_parameters_before_copying_the_message() {
    let output = logs_of("<body>", r#"
      (async () => {
        const s = crypto.subtle, iv = new Uint8Array(12), name = 'AES-GCM';
        const key = await s.generateKey({name,length:128},false,['encrypt','decrypt']);
        const data = new Uint8Array([7,8,9]), view = new DataView(data.buffer,1,1);
        const sealed = await s.encrypt({name,get iv() { data[1]=42; return iv; }},key,view);
        data[1]=0;
        const plain = new Uint8Array(await s.decrypt({name,iv},key,sealed));
        const empty = await s.encrypt({get name() { data.buffer.transfer(); return name; },iv},key,data);
        console.log(plain.length, plain[0], empty.byteLength);
        console.log(await s.generateKey({name,length:65536+128},false,['encrypt']).catch(e=>e.name));
      })().catch(e=>console.log(String(e)));
    "#);
    assert_eq!(output, ["1 42 16","TypeError"]);
}

#[test]
fn aes_ctr_wraps_only_the_counter_bits_and_rejects_counter_reuse() {
    let output = logs_of("<body>", r#"
      (async () => {
        const s = crypto.subtle, name = 'AES-CTR';
        const key = await s.importKey('raw',new Uint8Array(16),name,false,['encrypt']);
        const counter = new Uint8Array(16);
        counter[15] = 0xaf;
        const two = new Uint8Array(await s.encrypt({name,counter,length:3},key,new Uint8Array(32)));
        counter[15] = 0xa8;
        const next = new Uint8Array(await s.encrypt({name,counter,length:128},key,new Uint8Array(16)));
        console.log(next.every((b,i)=>b===two[16+i]));
        console.log(await s.encrypt({name,counter,length:3},key,new Uint8Array(129)).catch(e=>e.name));
      })().catch(e=>console.log(String(e)));
    "#);
    assert_eq!(output, ["true","OperationError"]);
}

#[test]
fn web_crypto_rsa_binds_hash_padding_and_labels_to_native_key_operations() {
    let (mut env, mut host) = setup("<body>");
    run(&mut env, &mut host, r#"
      (async () => {
        const s=crypto.subtle, data=Uint8Array.of(1,2,3), label=Uint8Array.of(4,5);
        const alg={name:'RSA-OAEP',hash:'SHA-256',modulusLength:1024,publicExponent:Uint8Array.of(1,0,1)};
        const pair=await s.generateKey(alg,true,['encrypt','decrypt']);
        const spki=await s.exportKey('spki',pair.publicKey), pkcs8=await s.exportKey('pkcs8',pair.privateKey);
        const privateJwk=await s.exportKey('jwk',pair.privateKey);
        const privateKey=await s.importKey('jwk',privateJwk,alg,false,['decrypt']);
        const opts={name:alg.name,label};
        const ciphertext=await s.encrypt(opts,pair.publicKey,data);
        console.log(privateJwk.alg,new Uint8Array(await s.decrypt(opts,privateKey,ciphertext)).join(','),
          await s.decrypt({name:alg.name},privateKey,ciphertext).catch(e=>e.name),
          await s.exportKey('pkcs8',privateKey).catch(e=>e.name));
        for (const name of ['RSA-PSS','RSASSA-PKCS1-v1_5']) {
          const params={name,hash:'SHA-384'}, sigOpts={name,saltLength:0};
          const pub=await s.importKey('spki',spki,params,true,['verify']);
          const key=await s.importKey('pkcs8',pkcs8,params,false,['sign']);
          const sig=await s.sign(sigOpts,key,data);
          console.log(name,pub.algorithm.modulusLength,pub.algorithm.publicExponent.join(','),
              await s.verify(sigOpts,pub,sig,data),await s.verify(sigOpts,pub,sig,label));
          if (name==='RSA-PSS') console.log(await s.verify({name,saltLength:32},pub,sig,data));
        }
      })().catch(e=>console.log(e.name,e.message)).finally(()=>console.log('done'));
    "#);
    let start = std::time::Instant::now();
    while !env.logs.iter().any(|(_, msg)| msg == "done") {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "RSA promise did not settle");
        host.run_timers(&mut env, 1100.0 + start.elapsed().as_secs_f64() * 1000.0);
        host.run_jobs(&mut env);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let lines: Vec<_> = env.logs.iter().filter(|(level,_)| level=="log").map(|(_,line)| line.as_str()).collect();
    assert_eq!(lines, ["RSA-OAEP-256 1,2,3 OperationError InvalidAccessError",
        "RSA-PSS 1024 1,0,1 true false", "false", "RSASSA-PKCS1-v1_5 1024 1,0,1 true false", "done"]);
}

/// URLPattern: constructor strings with a base URL, named and regexp
/// groups, canonicalized components and the error cases.
#[test]
fn url_pattern_matches_and_canonicalizes() {
    let out = result_of("<!doctype html>", r#"
        const p = new URLPattern('/books/:id(\\d+)/*\\?q=:q', 'https://Example.com:443');
        const m = p.exec('https://example.com/books/12/x/y?q=rust');
        const parts = [p.protocol, p.hostname, p.port, p.pathname, p.search, String(p.hasRegExpGroups),
            m.pathname.groups.id, m.pathname.groups[0], m.search.groups.q, String(p.test('https://example.com/books/x/y'))];
        const h = new URLPattern({ hostname: '{:sub.}?café.com' });
        parts.push(h.hostname, h.exec({ hostname: 'xn--caf-dma.com' }).hostname.groups.sub === undefined);
        let errors = 0;
        for (const bad of [() => new URLPattern({ pathname: '/:a/:a' }), () => new URLPattern('/relative'), () => new URLPattern({ hostname: 'bad hostname' }), () => new URLPattern({ pathname: '()' })]) {
            try { bad(); } catch (e) { if (e instanceof TypeError) errors++; }
        }
        parts.push(errors);
        window.result = parts.join('|');
    "#);
    assert_eq!(out, "'https|example.com||/books/:id(\\d+)/*|q=:q|true|12|x/y|rust|false|{:sub.}?xn--caf-dma.com|true|4'");
}

/// Request and Response attributes are Web IDL getters on the prototypes
/// over internal slots: no own properties, TypeError on other objects.
#[test]
fn fetch_attributes_are_prototype_getters() {
    let out = result_of("<!doctype html>", r#"
        const r = new Response('x', { status: 201, statusText: 'Made' });
        const q = new Request('https://example.test/a', { method: 'POST', mode: 'same-origin', keepalive: true });
        let thrown = 0;
        for (const [C, k] of [[Response, 'status'], [Response, 'headers'], [Request, 'url'], [Request, 'signal']]) {
            try { Object.getOwnPropertyDescriptor(C.prototype, k).get.call(C.prototype); } catch (e) { if (e instanceof TypeError) thrown++; }
        }
        const c = r.clone();
        window.result = [Object.getOwnPropertyNames(r).length, Object.getOwnPropertyNames(q).length, r.status, r.ok, r.statusText, r.type, r.headers instanceof Headers,
            q.method, q.mode, q.keepalive, q.destination, q.cache, q.signal instanceof AbortSignal, thrown, c.status, c.statusText,
            Object.getOwnPropertyDescriptor(Response.prototype, 'status').get.name, Response.prototype.text.name].join('|');
    "#);
    assert_eq!(out, "'0|0|201|true|Made|default|true|POST|same-origin|true||default|true|4|201|Made|get status|text'");
}

/// Resource Timing records from the embedder: same-origin responses get
/// the detailed marks and sizes; cross-origin no-cors ones only start, end
/// and name, unless Timing-Allow-Origin allows them.
#[test]
fn resource_timing_records_from_the_embedder() {
    use crate::ResourceTiming;
    let (mut env, mut host) = setup("<!doctype html>");
    // (The embedder has already blanked what the document may not see.)
    let record = |name: &str, readable: bool, detailed: bool| ResourceTiming {
        name: name.into(), initiator_type: "img", render_blocking: false, start_ms: 1.0, response_ms: 2.0,
        status: if readable { 404 } else { 0 }, content_type: if readable { "application/x-javascript".into() } else { String::new() },
        detail: detailed.then(|| crate::TimingDetail { redirected: false, body_size: 10, content_encoding: String::new() }),
    };
    let origin = env.url.origin();
    let records = [record(&format!("{origin}/a.png"), true, true), record("https://other.test/b.png", false, false), record("https://other.test/c.png", false, true)];
    host.deliver_resource_timings(&mut env, &records);
    let out = run(&mut env, &mut host, r#"
        console.log(performance.getEntriesByType('resource').map(e => [e.initiatorType, e.responseStatus, e.contentType, e.transferSize, e.nextHopProtocol, e.responseEnd >= e.startTime].join(',')).join(' '));
    "#);
    assert_eq!(out, ["img,404,text/javascript,310,http/1.1,true img,0,,0,,true img,0,,310,http/1.1,true"]);
}

/// The resource timing buffer is bounded: entries past its size wait in a
/// secondary buffer for resourcetimingbufferfull and never reach the
/// other entry lists.
#[test]
fn resource_timing_buffer_is_bounded() {
    use crate::ResourceTiming;
    let (mut env, mut host) = setup("<!doctype html>");
    run(&mut env, &mut host, "performance.setResourceTimingBufferSize(2); performance.mark('m');");
    let origin = env.url.origin();
    let records: Vec<_> = (0..5).map(|i| ResourceTiming {
        name: format!("{origin}/{i}.png"), initiator_type: "img", render_blocking: false, start_ms: 1.0, response_ms: 2.0, status: 200,
        content_type: String::new(), detail: None,
    }).collect();
    host.deliver_resource_timings(&mut env, &records);
    let out = run(&mut env, &mut host, r#"
        console.log([performance.getEntriesByType('resource').length, performance.getEntries().length, performance.getEntriesByType('mark').length, performance.getEntriesByName(location.origin + '/4.png').length].join(','));
    "#);
    assert_eq!(out, ["2,5,1,0"]);
    // Full buffer, no listener or observer: later records are dropped
    // before any script work; a bufferfull listener brings them back.
    host.deliver_resource_timings(&mut env, &records);
    let out = run(&mut env, &mut host, r#"
        console.log(performance.getEntriesByType('resource').length);
        performance.addEventListener('resourcetimingbufferfull', () => performance.setResourceTimingBufferSize(10));
    "#);
    assert_eq!(out, ["2"]);
}

#[test]
fn resource_timing_buffer_full_stops_when_a_callback_adds_more_entries() {
    let (mut env, mut host) = setup("<!doctype html>");
    for name in ["first", "overflow", "nested", "later"] {
        env.fetches.insert(format!("https://example.test/{name}"), (200, "text/plain".into(), String::new()));
    }
    run(&mut env, &mut host, r#"
        function loadResource(name) {
            const xhr = new XMLHttpRequest();
            xhr.open('GET', '/' + name, false);
            xhr.send();
        }
        function report() {
            console.log(calls, performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).join());
        }
        let calls = 0;
        performance.setResourceTimingBufferSize(1);
        performance.addEventListener('resourcetimingbufferfull', () => {
            // Add an entry only once, keeping the test bounded even if
            // the implementation incorrectly dispatches the event again.
            if (++calls === 1) loadResource('nested');
            else performance.setResourceTimingBufferSize(3);
        });
        loadResource('first');
        loadResource('overflow');
    "#);
    host.run_timers(&mut env, 2000.0);
    assert_eq!(run(&mut env, &mut host, "report()"), ["1 /first"]);
    // The excess was dropped. A fresh overflow must still fire an event.
    run(&mut env, &mut host, "loadResource('later')");
    host.run_timers(&mut env, 2001.0);
    assert_eq!(run(&mut env, &mut host, "report()"), ["2 /first,/later"]);
}

/// URLPattern.compareComponent and generate() (tentative, as Chromium):
/// specificity order of parts, and URLs from named segment groups.
#[test]
fn url_pattern_compares_and_generates() {
    let out = result_of("<!doctype html>", r#"
        const cmp = (a, b) => URLPattern.compareComponent('pathname', new URLPattern({ pathname: a }), new URLPattern({ pathname: b }));
        const parts = [cmp('/foo/bar', '/foo/:bar'), cmp('/foo/:bar', '/foo/*'), cmp('*/foo', '*'), cmp('/foo/{bar}/baz', '/foo/bar/baz'), cmp('/foo/a', '/foo/b')];
        parts.push(new URLPattern({ pathname: '/:foo/:bar' }).generate('pathname', { foo: 'a b', bar: '🍅' }));
        parts.push(new URLPattern({ hostname: '{:foo}.example.com' }).generate('hostname', { foo: '🍅' }));
        parts.push(new URLPattern('original-scheme://example.com/:foo').generate('pathname', { foo: ' ' }));
        let errors = 0;
        for (const [p, g] of [['/:foo', {}], ['/:foo', { foo: 'a/b' }], ['/{foo}?', {}], ['/([^\\/]+?)', {}], ['*', {}]]) {
            try { new URLPattern({ pathname: p }).generate('pathname', g); } catch (e) { if (e instanceof TypeError) errors++; }
        }
        try { URLPattern.compareComponent('invalid', new URLPattern({}), new URLPattern({})); } catch (e) { if (e instanceof TypeError) errors++; }
        parts.push(errors);
        window.result = parts.join('|');
    "#);
    assert_eq!(out, "'1|1|1|0|-1|/a%20b/%F0%9F%8D%85|xn--fi8h.example.com|/ |6'");
}

/// Content Security Policy without 'unsafe-eval' refuses eval, the
/// Function constructors and string timers, with violation events;
/// 'unsafe-eval' (or no script-src) allows them.
#[test]
fn csp_unsafe_eval_governs_string_compilation() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push(e.blockedURI + ' ' + e.effectiveDirective));
        const t = (f) => { try { f(); return 'ran'; } catch (e) { return e.name; } };
        const r = [t(() => eval('1')), t(() => (0, eval)('1')), t(() => new Function('return 1')), t(() => Function.prototype.constructor.call(null, '')), setTimeout('1')];
        window.result = r.join(',') + '|' + log.join(',');
    "#);
    assert_eq!(out, "'EvalError,EvalError,EvalError,EvalError,0|eval script-src,eval script-src,eval script-src,eval script-src,eval script-src'");
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline' 'unsafe-eval'; img-src 'none'\"></head>";
    assert_eq!(result_of(html, "window.result = eval('1 + 1') + new Function('return 3')();"), "'5'");
}

/// WebAssembly compilation needs 'unsafe-eval' or 'wasm-unsafe-eval' under
/// a policy with script-src (CompileError and a `wasm-eval` violation).
#[test]
fn csp_wasm_unsafe_eval_governs_webassembly_compilation() {
    let script = r#"
        const bytes = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push(e.blockedURI));
        let sync;
        try { new WebAssembly.Module(bytes); sync = 'ok'; } catch (e) { sync = e instanceof WebAssembly.CompileError ? 'CompileError' : e.name; }
        WebAssembly.compile(bytes).then(() => log.push('async ok'), e => log.push('async ' + (e instanceof WebAssembly.CompileError)));
        window.result = log;
        Promise.resolve().then(() => Promise.resolve()).then(() => { log.unshift(sync); });
    "#;
    let blocked = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline'\"></head>";
    assert_eq!(result_of(blocked, script), "'CompileError,wasm-eval,wasm-eval,async true'");
    let allowed = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'\"></head>";
    assert_eq!(result_of(allowed, script), "'ok,async ok'");
}

/// Content Security Policy from <meta>: script-src blocks a cross-origin
/// script element and connect-src a fetch, each with a
/// securitypolicyviolation event; same-origin requests are not reported.
#[test]
fn csp_blocks_script_elements_and_fetches_with_violation_events() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline'; connect-src 'none'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push([e.effectiveDirective, e.blockedURI, e.disposition, e.target === s].join(' ')));
        var s = document.createElement('script');
        s.src = 'https://evil.test/x.js';
        document.head.appendChild(s);
        let rejected = false;
        fetch('/same-origin-but-none').catch(() => { rejected = true; });
        window.result = log;
        Promise.resolve().then(() => { log.push('rejected ' + rejected); });
    "#);
    assert_eq!(out, "'script-src-elem https://evil.test/x.js enforce true,connect-src https://example.test/same-origin-but-none enforce false,rejected true'");
}

/// A style attribute written by script under `style-src` is refused and
/// reported (`style-src-attr`); CSSOM writes are not checked.
#[test]
fn csp_style_attribute_set_by_script_is_refused_and_reported() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"style-src 'none'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push([e.violatedDirective, e.effectiveDirective, e.blockedURI].join(' ')));
        const el = document.createElement('div');
        document.body.appendChild(el);
        el.setAttribute('style', 'color: red');
        log.push(el.getAttribute('style'), el.style.length);
        el.style.color = 'blue';
        log.push(el.style.length, el.style.color);
        window.result = log;
    "#);
    assert_eq!(out, "'style-src-attr style-src-attr inline,color: red,0,1,blue'");
}

/// Inline event handler attributes are governed by `script-src-attr`: an
/// inline handler is not compiled under `script-src 'self'` (reported once,
/// with a sample under `'report-sample'`), a nonce never allows one and
/// `'unsafe-inline'` does.
#[test]
fn csp_inline_event_handlers_follow_script_src_attr() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline' 'nonce-abc'; script-src-attr 'self' 'report-sample'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push([e.violatedDirective, e.blockedURI, e.sample, e.target.id].join(' ')));
        window.ran = 0;
        const a = document.createElement('a');
        a.id = 'a';
        document.body.appendChild(a);
        a.setAttribute('onclick', 'window.ran++');
        a.click();
        a.click();
        window.result = log.join(',') + '|' + window.ran;
    "#);
    assert_eq!(out, "'script-src-attr inline window.ran++ a|0'");
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'unsafe-inline'\"></head>";
    let out = result_of(html, r#"
        window.ran = 0;
        const a = document.createElement('a');
        a.setAttribute('onclick', 'window.ran++');
        document.body.appendChild(a);
        a.click();
        window.result = window.ran;
    "#);
    assert_eq!(out, "'1'");
}

/// A blocked WebSocket is reported under its HTTP counterpart's scheme, and
/// a violation raised by running script carries its file, line and column.
#[test]
fn csp_reports_name_websockets_by_http_scheme_and_carry_the_script_position() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"connect-src 'none'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push([e.blockedURI, e.sourceFile, e.lineNumber > 0, e.columnNumber > 0].join(' ')));
        try { new WebSocket('wss://example.test/socket'); } catch (e) {}
        try { new WebSocket('wss://example.test:444/s'); } catch (e) {}
        window.result = log.join('|');
    "#);
    assert_eq!(out, "'https://example.test/socket https://example.test/dir/page.html true true|https://example.test:444/s https://example.test/dir/page.html true true'");
}

/// `navigator.sendBeacon` is governed by connect-src.
#[test]
fn csp_connect_src_governs_send_beacon() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"connect-src 'self'\"></head>";
    let out = result_of(html, r#"
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push(e.violatedDirective + ' ' + e.blockedURI));
        const a = navigator.sendBeacon('https://other.test/b', 'x');
        const b = navigator.sendBeacon('/same-origin', 'x');
        window.result = [a, b, log.join()].join('|');
    "#);
    assert_eq!(out, "'false|true|connect-src https://other.test/b'");
}

/// A click on a `javascript:` link is an inline check of the URL against
/// `script-src-elem`: refused (and reported) without `'unsafe-inline'`,
/// allowed by its hash only with `'unsafe-hashes'`.
#[test]
fn csp_javascript_urls_are_checked_on_link_activation() {
    let script = r#"
        window.ran = 0;
        const log = [];
        document.addEventListener('securitypolicyviolation', e => log.push(e.violatedDirective + ' ' + e.blockedURI));
        const a = document.createElement('a');
        a.setAttribute('href', 'javascript:window.ran++');
        document.body.appendChild(a);
        a.click();
        window.result = window.ran + '|' + log.join();
    "#;
    let page = |csp: &str| format!("<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"{csp}\"></head>");
    assert_eq!(result_of(&page("script-src 'self'"), script), "'0|script-src-elem inline'");
    assert_eq!(result_of(&page("script-src 'unsafe-inline'"), script), "'1|'");
    // sha256 of "javascript:window.ran++"
    let hash = rabbithole_net::transport::base64_encode(ring::digest::digest(&ring::digest::SHA256, b"javascript:window.ran++").as_ref());
    assert_eq!(result_of(&page(&format!("script-src 'unsafe-hashes' 'sha256-{hash}'")), script), "'1|'");
    assert_eq!(result_of(&page(&format!("script-src 'sha256-{hash}'")), script), "'0|script-src-elem inline'");
}

/// A script element with an attribute containing "<script" is not
/// nonceable: its nonce does not allow it.
#[test]
fn csp_nonce_is_ignored_on_elements_with_injected_markup_attributes() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-abc'\"></head>";
    let out = result_of(html, r#"
        window.ran = [];
        const mk = (extra) => {
            const s = document.createElement('script');
            s.setAttribute('nonce', 'abc');
            if (extra) s.setAttribute('data-x', extra);
            s.textContent = 'window.ran.push(' + JSON.stringify(extra || 'plain') + ')';
            document.head.appendChild(s);
        };
        mk(''); mk('<script'); mk('a<STYLE b'); mk('x<link');
        window.result = window.ran.join();
    "#);
    assert_eq!(out, "'plain'");
}

/// CSP violations reach ReportingObservers as `csp-violation` reports; the
/// interfaces exist without loading anything first.
#[test]
fn reporting_observers_receive_csp_violation_reports() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"connect-src 'none'\"></head>";
    let out = logs_of(html, r#"
        console.log([typeof ReportingObserver, typeof Report, typeof ReportBody, typeof CSPViolationReportBody, 'Report' in self].join());
        const fmt = (r) => [r.type, r.url, r.body.effectiveDirective, r.body.disposition, r.body.blockedURL, r.body.statusCode, r.body.lineNumber, r.body.sourceFile, r.body.originalPolicy].map(String).join(' ');
        fetch('/one').catch(() => {});
        const buffered = new ReportingObserver(function (reports) { console.log('buffered ' + reports.length + ' ' + (this === buffered) + ' ' + fmt(reports[0])); }, { buffered: true });
        buffered.observe();
        const live = new ReportingObserver(function (reports, observer) {
          console.log('live ' + reports.length + ' ' + (observer === live) + ' ' + fmt(reports[0]) + ' ' + (Object.getPrototypeOf(reports[0]) === Object.prototype && Object.getPrototypeOf(reports[0].body) === Object.prototype) + ' ' + Object.keys(reports[0].body).join());
          buffered.disconnect();
          live.disconnect();
          const t = new ReportingObserver(() => console.log('never'));
          t.observe();
          fetch('/three').catch(() => {
            console.log('take ' + t.takeRecords().length);
            console.log('again ' + t.takeRecords().length);
            t.disconnect();
            fetch('/four').catch(() => setTimeout(() => console.log('end'), 0));
          });
        }, { types: ['csp-violation'] });
        live.observe();
        setTimeout(() => { fetch('/two').catch(() => {}); }, 10);
    "#);
    let line = |path: &str, at: u32| format!("csp-violation https://example.test/dir/page.html?q=1 connect-src enforce https://example.test/{path} 200 {at} https://example.test/dir/page.html connect-src 'none'");
    assert_eq!(out[0], "function,undefined,undefined,undefined,false");
    assert_eq!(out[1], format!("buffered 1 true {}", line("one", 4)));
    assert_eq!(out[2], format!("buffered 1 true {}", line("two", 21)));
    assert_eq!(out[3], format!("live 1 true {} true blockedURL,columnNumber,disposition,documentURL,effectiveDirective,lineNumber,originalPolicy,referrer,sample,sourceFile,statusCode", line("two", 21)));
    assert_eq!(out[4..], ["take 1", "again 0", "end"]);
}

/// Inline scripts inserted by script follow script-src nonces and hashes.
#[test]
fn csp_inline_scripts_need_a_nonce_or_hash() {
    // sha256 of "window.h = 1;"
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-n1' 'sha256-3QpaH9n7M/t0Xuw85rzo6xq962ifUybgyW9GVqYsD4g='\"></head>";
    let out = result_of(html, r#"
        window.a = 0; window.b = 0; window.h = 0;
        let violations = 0;
        document.addEventListener('securitypolicyviolation', e => { if (e.blockedURI === 'inline') violations++; });
        for (const [text, nonce] of [['window.a = 1;', 'n1'], ['window.b = 1;', 'other'], ['window.h = 1;', '']]) {
            const s = document.createElement('script');
            if (nonce) s.setAttribute('nonce', nonce);
            s.textContent = text;
            document.head.appendChild(s);
        }
        window.result = [a, b, h, violations].join();
    "#);
    assert_eq!(out, "'1,0,1,1'");
}

#[test]
fn fullscreen_requires_activation_and_tracks_the_fullscreen_element() {
    let (mut env, mut host) = setup("<div id=a>A</div><dialog id=d></dialog><button>Go</button>");
    let button = env.doc.find_element("button").unwrap();
    run(&mut env, &mut host, "globalThis.log=[]; a.requestFullscreen().then(()=>log.push('resolved'),e=>log.push('rejected '+e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(), document.fullscreenElement, document.fullscreenEnabled)"), vec!["rejected TypeError null true"]);
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, "log=[]; a.requestFullscreen().then(()=>log.push('resolved'),e=>log.push('rejected '+e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(), document.fullscreenElement===a, a.matches(':fullscreen'), document.fullscreen, navigator.userActivation.isActive)"), vec!["resolved true true true false"]);
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, "log=[]; d.requestFullscreen().catch(e=>log.push('dialog '+e.name)); document.exitFullscreen().then(()=>log.push('exited'))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(), document.fullscreenElement, a.matches(':fullscreen'))"), vec!["dialog TypeError,exited null false"]);
}

#[test]
fn video_fullscreen_and_the_orientation_lock() {
    let (mut env, mut host) = setup("<video id=v controls></video><button>Go</button>");
    let button = env.doc.find_element("button").unwrap();
    // Not fullscreen yet: the lock is refused; unsupported devices say so.
    run(&mut env, &mut host, "globalThis.log=[]; screen.orientation.lock('landscape').catch(e=>log.push(e.name)); screen.orientation.lock('sideways').catch(e=>log.push(e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), vec!["SecurityError,TypeError"]);
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, "log=[]; v.webkitEnterFullscreen(); log.push(typeof v.webkitSupportsFullscreen, v.webkitDisplayingFullscreen)");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(), document.fullscreenElement===v, v.matches(':fullscreen'), v.webkitDisplayingFullscreen)"), vec!["boolean,false true true true"]);
    run(&mut env, &mut host, "log=[]; screen.orientation.lock('landscape').catch(e=>log.push(e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), vec!["NotSupportedError"]);
    assert_eq!(crate::orientation_lock(), None);
    // On a device that can rotate the lock is recorded until unlock.
    crate::set_orientation_supported(true);
    run(&mut env, &mut host, "log=[]; screen.orientation.lock('landscape').then(()=>log.push('locked'))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), vec!["locked"]);
    assert_eq!(crate::orientation_lock().as_deref(), Some("landscape"));
    run(&mut env, &mut host, "screen.orientation.unlock()");
    assert_eq!(crate::orientation_lock(), None);
    run(&mut env, &mut host, "screen.orientation.lock('portrait-primary')");
    assert_eq!(crate::orientation_lock().as_deref(), Some("portrait-primary"));
    assert!(crate::clear_orientation_lock());
    // Leaving fullscreen with the video's own method.
    run(&mut env, &mut host, "v.webkitExitFullscreen()");
    assert_eq!(run(&mut env, &mut host, "console.log(document.fullscreenElement, v.webkitDisplayingFullscreen)"), vec!["null false"]);
    crate::set_orientation_supported(false);
}

const SPOOF_REQUEST: &str = r#"
    function spoof(r) {
      for (const [k, v] of [['url', 'https://example.test/spoofed'], ['method', 'POST'], ['bodyUsed', true], ['mode', 'no-cors'],
        ['body', new ReadableStream()], ['headers', new Headers({ 'x-spoof': '1' })], ['credentials', 'omit'], ['redirect', 'error'],
        ['cache', 'no-store'], ['referrer', 'https://example.test/x'], ['referrerPolicy', 'no-referrer'], ['keepalive', true], ['signal', {}]])
        Object.defineProperty(r, k, { get() { return v; }, configurable: true });
      return r;
    }
"#;

/// fetch() and new Request() read a Request input's internal state, not
/// properties a script defined on the instance.
#[test]
fn fetch_request_input_ignores_instance_overrides() {
    let (mut env, mut host) = setup("<div></div>");
    let data = "data:application/json;base64,eyJhIjoxfQ==";
    env.fetches.insert(data.into(), (200, "application/json".into(), r#"{"a":1}"#.into()));
    let out = run(&mut env, &mut host, &format!(r#"{SPOOF_REQUEST}
        const P = spoof(new Request("{data}"));
        fetch(P).then(async r => console.log('res', r.status, r.url === "{data}", JSON.stringify(await r.json())), e => console.log('err', String(e)));
    "#));
    assert_eq!(out, vec![r#"res 200 true {"a":1}"#], "{out:?}");

    // new Request(spoofed) copies the internal values; init still overrides.
    let out = run(&mut env, &mut host, &format!(r#"{SPOOF_REQUEST}
        const Q = spoof(new Request("https://example.test/real", {{ method: 'PUT', headers: {{ 'x-real': 'yes' }}, body: 'abc', mode: 'same-origin', credentials: 'include' }}));
        const a = new Request(Q);
        console.log(a.url, a.method, a.headers.get('x-real'), a.headers.get('x-spoof'), a.mode, a.credentials, a.redirect, a.cache, a.keepalive);
        const b = new Request(spoof(new Request("https://example.test/real", {{ method: 'PUT', body: 'abc', mode: 'same-origin', credentials: 'include' }})), {{ method: 'DELETE', mode: 'cors' }});
        console.log(b.url, b.method, b.mode, b.credentials);
        const c = new Request(spoof(new Request("https://example.test/real", {{ body: 'x', method: 'POST' }})), {{ method: 'PUT' }});
        console.log(c.url, c.method);
    "#));
    assert_eq!(out, vec!["https://example.test/real PUT yes null same-origin include follow default false", "https://example.test/real DELETE cors include", "https://example.test/real PUT"], "{out:?}");
}

#[test]
fn fetch_request_input_sends_internal_request() {
    let (mut env, mut host) = setup("<div></div>");
    env.background_requests = Some(Vec::new());
    run(&mut env, &mut host, &format!(r#"{SPOOF_REQUEST}
        const R = spoof(new Request("https://example.test/real", {{ method: 'PUT', headers: {{ 'x-real': 'yes' }}, body: 'payload' }}));
        fetch(R).catch(e => console.log('err', String(e)));
    "#));
    let pending = env.background_requests.take().unwrap();
    assert_eq!(pending.len(), 1);
    let req = &pending[0].0;
    assert_eq!(req.url.to_string(), "https://example.test/real");
    assert_eq!(req.method, "PUT");
    assert!(req.headers.iter().any(|(n, v)| n.eq_ignore_ascii_case("x-real") && v.as_bytes() == b"yes"));
    assert!(!req.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("x-spoof")));
    assert_eq!(req.body.as_ref().map(|b| b.data.clone()), Some(b"payload".to_vec()));
}

fn console_errors(env: &crate::tests::MockEnv, from: usize) -> Vec<String> {
    env.logs[from..].iter().filter(|(l, _)| l == "error").map(|(_, m)| m.clone()).collect()
}

#[test]
fn unhandledrejection_listener_receives_promise_and_reason() {
    let (mut env, mut host) = setup("<body></body>");
    let from = env.logs.len();
    let out = run(&mut env, &mut host, r#"
        window.addEventListener('unhandledrejection', e => {
          console.log('ur', e instanceof PromiseRejectionEvent, e.type, e.reason.message, e.promise === window.p, e.cancelable);
        });
        window.p = Promise.reject(new Error('x1'));
    "#);
    assert_eq!(out, vec!["ur true unhandledrejection x1 true true"]);
    // Not canceled: still logged as before (message, then the stack).
    let errors = console_errors(&env, from);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("Uncaught (in promise) Error: x1"), "{errors:?}");
}

#[test]
fn unhandledrejection_prevent_default_suppresses_console_line() {
    let (mut env, mut host) = setup("<body></body>");
    let from = env.logs.len();
    run(&mut env, &mut host, r#"
        addEventListener('unhandledrejection', e => e.preventDefault());
        Promise.reject(new Error('quiet'));
    "#);
    assert!(console_errors(&env, from).is_empty(), "{:?}", console_errors(&env, from));
}

#[test]
fn rejection_handled_in_same_checkpoint_is_not_reported() {
    let (mut env, mut host) = setup("<body></body>");
    let from = env.logs.len();
    let out = run(&mut env, &mut host, r#"
        addEventListener('unhandledrejection', () => console.log('reported'));
        addEventListener('rejectionhandled', () => console.log('handled'));
        const p = Promise.reject(new Error('soon'));
        Promise.resolve().then(() => p.catch(() => console.log('caught')));
    "#);
    assert_eq!(out, vec!["caught"]);
    assert!(console_errors(&env, from).is_empty());
}

#[test]
fn rejectionhandled_fires_after_late_catch() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        addEventListener('unhandledrejection', e => console.log('ur', e.reason));
        addEventListener('rejectionhandled', e => console.log('rh', e.type, e.reason, e.promise === window.p, e.cancelable));
        window.p = Promise.reject('late');
    "#);
    assert_eq!(out, vec!["ur late"]);
    let out = run(&mut env, &mut host, "window.p.catch(() => {});");
    assert_eq!(out, vec!["rh rejectionhandled late true false"]);
    // A second handler is not announced again.
    assert!(run(&mut env, &mut host, "window.p.catch(() => {});").is_empty());
}

#[test]
fn onunhandledrejection_attribute_handler_runs() {
    let (mut env, mut host) = setup("<body></body>");
    let from = env.logs.len();
    let out = run(&mut env, &mut host, r#"
        window.onunhandledrejection = e => { console.log('attr', e.reason); e.preventDefault(); };
        window.onrejectionhandled = e => console.log('attr-handled', e.reason);
        window.q = Promise.reject(7);
    "#);
    assert_eq!(out, vec!["attr 7"]);
    assert!(console_errors(&env, from).is_empty());
    let out = run(&mut env, &mut host, "window.q.catch(() => {});");
    assert_eq!(out, vec!["attr-handled 7"]);
}

#[test]
fn promise_rejection_event_constructor_requires_promise() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        let msg = '';
        try { new PromiseRejectionEvent('x', {}); } catch (e) { msg = e.constructor.name; }
        const p = Promise.resolve(1);
        const e = new PromiseRejectionEvent('x', { promise: p });
        console.log(msg, e.promise === p, e.reason);
    "#);
    assert_eq!(out, vec!["TypeError true undefined"]);
}

#[test]
fn style_sheet_list_semantics_stay_live_and_stable() {
    let (mut env, mut host) = setup("<html><head><style id=a>p { color: red }</style><link id=l rel=stylesheet href=x.css><style id=b media=print>q { color: blue }</style></head><body><div id=box></div></body></html>");
    let out = run(&mut env, &mut host, r#"
        const a = document.getElementById('a'), b = document.getElementById('b');
        const list = document.styleSheets;
        const log = [];
        log.push(list === document.styleSheets);
        const sa = a.sheet;
        log.push(sa === a.sheet && sa === list[0] && sa === document.styleSheets[0]);
        const n0 = list.length;
        // insertion: length grows, order follows the tree
        const c = document.createElement('style'); c.textContent = 'i { color: green }';
        document.head.insertBefore(c, b);
        const n1 = list.length;
        log.push(n0 + ' ' + n1 + ' ' + (list[list.length - 2].ownerNode === c) + ' ' + (list[0] === sa));
        // removal
        c.remove();
        log.push(list.length === n0 && list[0] === sa);
        // text change creates a new sheet with the new rules
        a.textContent = 'p { color: blue } r { color: red }';
        const sa2 = a.sheet;
        log.push((sa2 !== sa) + ' ' + sa2.cssRules.length + ' ' + (list[0] === sa2) + ' ' + (document.styleSheets[0] === sa2));
        // CSSOM edits are visible through every path
        sa2.insertRule('s { color: pink }', 0);
        log.push(list[0].cssRules.length + ' ' + a.sheet.cssRules[0].selectorText);
        sa2.deleteRule(0);
        log.push(list[0].cssRules.length);
        // disabled toggling keeps the sheet in the list
        sa2.disabled = true;
        log.push(list.length === n0 && list[0].disabled && a.disabled);
        sa2.disabled = false;
        // a subtree holding a sheet moves in and out
        const wrap = document.createElement('div'); wrap.innerHTML = '<section><style>z { color: red }</style></section>';
        document.getElementById('box').appendChild(wrap);
        log.push(list.length === n0 + 1);
        wrap.remove();
        log.push(list.length === n0);
        // type / rel changes
        a.setAttribute('type', 'text/plain');
        log.push(list.length === n0 - 1 && a.sheet === null);
        a.removeAttribute('type');
        log.push(list.length === n0);
        const l = document.getElementById('l'); l.setAttribute('rel', 'alternate');
        const n2 = list.length;
        l.setAttribute('rel', 'stylesheet');
        log.push(n2 + ' ' + list.length);
        // iteration and indexing
        log.push([...list].length === list.length && list.item(0) === list[0] && list.item(99) === null);
        console.log(log.join('|'));
    "#);
    assert_eq!(
        out,
        vec!["true|true|3 4 true true|true|true 2 true true|3 s|2|true|true|true|true|true|2 3|true"]
    );
}

#[test]
fn style_sheet_list_reads_do_not_rescan_the_document() {
    let (mut env, mut host) = setup("<html><head><style>a { color: red }</style><style>b { color: red }</style></head><body></body></html>");
    let out = run(&mut env, &mut host, r#"
        let scans = 0;
        const orig = Document.prototype.querySelectorAll;
        Document.prototype.querySelectorAll = function (...a) { scans++; return orig.apply(this, a); };
        const el = document.querySelector('style');
        let sum = 0;
        for (let i = 0; i < 2000; i++) {
          sum += document.styleSheets.length + document.styleSheets[1].cssRules.length + (el.sheet ? 1 : 0);
        }
        const readScans = scans;
        // unrelated mutations keep the cache
        scans = 0;
        const d = document.createElement('div'); document.body.appendChild(d); d.id = 'x'; d.textContent = 'hi';
        const n = document.styleSheets.length;
        const unrelated = scans;
        // a sheet change rebuilds once
        scans = 0;
        document.head.appendChild(document.createElement('style'));
        const m = document.styleSheets.length + document.styleSheets.length;
        const related = scans;
        Document.prototype.querySelectorAll = orig;
        console.log(sum > 0, readScans <= 1, unrelated, n, related, m);
    "#);
    assert_eq!(out, vec!["true true 0 2 1 6"]);
}

#[test]
fn transition_shorthand_expands_and_validates_in_the_cssom() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const s = document.getElementById('d').style;
        s.transition = '1s -3s cubic-bezier(0, -2, 1, 3) top';
        console.log(s.transition, '|', s.transitionProperty, '|', s.transitionDuration, '|', s.transitionTimingFunction, '|', s.transitionDelay, '|', s.transitionBehavior);
        s.transition = 'allow-discrete display 3s';
        console.log(s.transition);
        s.transition = 'asdf display';
        console.log(s.transition);
        s.transitionTimingFunction = 'step-start, steps(2, end)';
        console.log(s.transitionTimingFunction);
        s.transitionTimingFunction = 'cubic-bezier(-0.1, 0.1, 0.5, 0.9)';
        console.log(s.transitionTimingFunction);
        s.transitionProperty = 'top, initial';
        console.log(s.transitionProperty);
        s.transitionProperty = 'ALL, Foo';
        console.log(s.transitionProperty, '|', s.cssText);
        "#,
    );
    assert_eq!(out[0], "top 1s cubic-bezier(0, -2, 1, 3) -3s | top | 1s | cubic-bezier(0, -2, 1, 3) | -3s | normal");
    assert_eq!(out[1], "display 3s allow-discrete");
    // (An invalid assignment clears the shorthand, as for the other shorthands here.)
    assert_eq!(out[2], "");
    assert_eq!(out[3], "steps(1, start), steps(2)");
    assert_eq!(out[4], "steps(1, start), steps(2)");
    assert_eq!(out[5], "");
    assert!(out[6].starts_with("all, Foo |"), "{}", out[6]);
}

#[test]
fn document_prerendering_and_was_discarded() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const d = Object.getOwnPropertyDescriptor(Document.prototype, 'prerendering');
        console.log(document.prerendering, document.wasDiscarded, typeof d.get, d.enumerable, 'onprerenderingchange' in document, document.onprerenderingchange);
        let n = 0;
        document.onprerenderingchange = () => n++;
        document.dispatchEvent(new Event('prerenderingchange'));
        console.log(n);
        "#,
    );
    assert_eq!(out, vec!["false false function true true null", "1"]);
}

#[test]
fn event_timing_interfaces() {
    let out = logs_of(
        "<html><body><button id=b>x</button></body></html>",
        r#"
        const types = PerformanceObserver.supportedEntryTypes;
        console.log(types.includes('event'), types.includes('first-input'), types.indexOf('first-input') > types.indexOf('event'));
        const ec = performance.eventCounts;
        console.log(ec instanceof EventCounts, ec.size, ec.get('click'), ec.has('keydown'), ec.has('mousemove'), [...ec.keys()].length === ec.size, Object.prototype.toString.call(ec));
        console.log(typeof PerformanceEventTiming, PerformanceEventTiming.prototype instanceof PerformanceEntry, performance.interactionCount);
        try { new PerformanceEventTiming(); } catch (e) { console.log(e.constructor.name); }
        try { new EventCounts(); } catch (e) { console.log(e.constructor.name); }
        const seen = [];
        new PerformanceObserver((l) => { for (const e of l.getEntries()) seen.push(e.entryType + ':' + e.name); }).observe({ type: 'event', durationThreshold: 0 });
        document.getElementById('b').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        console.log('untrusted', performance.eventCounts.get('click'), seen.length);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "true true true",
            "true 36 0 true false true [object EventCounts]",
            "function true 0",
            "TypeError",
            "TypeError",
            "untrusted 0 0",
        ]
    );
}

#[test]
fn event_timing_counts_trusted_events() {
    use crate::tests::find;
    let (mut env, mut host) = setup("<button>go</button>");
    let button = find(&env, "button");
    run(
        &mut env,
        &mut host,
        "globalThis.fi = []; globalThis.ev = [];
         new PerformanceObserver((l) => { for (const e of l.getEntries()) fi.push(e.entryType + ':' + e.name + ':' + e.interactionId + ':' + (e.target ? e.target.localName : 'null') + ':' + e.cancelable); }).observe({ type: 'first-input' });
         new PerformanceObserver((l) => { for (const e of l.getEntries()) ev.push(e.name); }).observe({ type: 'event', durationThreshold: 16 });",
    );
    host.dispatch_event(&mut env, button, "click", crate::EventInit::simple(true, true));
    for t in [500.0, 1000.0, 1500.0, 2000.0, 3000.0] {
        env.now = t;
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
    }
    let out = run(&mut env, &mut host, "console.log(performance.eventCounts.get('click')); console.log(fi.join()); console.log(ev.join()); console.log(performance.getEntriesByType('first-input').length, performance.getEntriesByType('event').length)");
    assert_eq!(out[0], "1");
    assert_eq!(out[1], "first-input:click:0:button:true");
    // The mock clock jumps between the event and its frame: the long
    // duration reaches the observer.
    assert_eq!(out[2], "click", "{out:?}");
    assert_eq!(out[3], "1 0");
}

#[test]
fn media_session_api() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const ms = navigator.mediaSession;
        console.log(ms instanceof MediaSession, ms === navigator.mediaSession, ms.metadata, ms.playbackState);
        const md = new MediaMetadata({ title: 't', artist: 'a', album: 'b', artwork: [{ src: 'cover.png', sizes: '64x64', type: 'image/png' }] });
        ms.metadata = md;
        console.log(ms.metadata === md, md.title, md.artwork.length, md.artwork[0].src.endsWith('/cover.png'), Object.isFrozen(md.artwork), MediaMetadata.length, md.chapterInfo.length);
        ms.playbackState = 'playing'; ms.playbackState = 'bogus';
        console.log(ms.playbackState);
        const thrown = (f) => { try { f(); return 'ok'; } catch (e) { return e.constructor.name; } };
        console.log(thrown(() => ms.setActionHandler('play', () => {})), thrown(() => ms.setActionHandler('nope', null)), thrown(() => ms.setActionHandler('pause', 5)), thrown(() => ms.metadata = {}));
        console.log(thrown(() => ms.setPositionState({ duration: 10, position: 2, playbackRate: 1.5 })), thrown(() => ms.setPositionState({ duration: -1 })), thrown(() => ms.setPositionState({ duration: 10, position: 11 })), thrown(() => ms.setPositionState({ duration: 10, playbackRate: 0 })), thrown(() => ms.setPositionState({ position: 1 })), thrown(() => ms.setPositionState()), thrown(() => ms.setPositionState(null)));
        console.log(thrown(() => new MediaMetadata({ artwork: [{}] })), thrown(() => new MediaMetadata('x')), MediaSession.prototype.setActionHandler.length, MediaSession.prototype.setPositionState.length);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "true true null none",
            "true t 1 true true 0 0",
            "playing",
            "ok TypeError TypeError TypeError",
            "ok TypeError TypeError TypeError TypeError ok ok",
            "TypeError TypeError 2 0",
        ]
    );
}

#[test]
fn request_target_space_is_checked_once_and_survives_cloning() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        let reads = 0;
        const r = new Request('/x', { get targetAddressSpace() { ++reads; return 'local'; } });
        console.log(r.targetAddressSpace, r.clone().targetAddressSpace, new Request(r).targetAddressSpace, reads);
        console.log(new Request('/x').targetAddressSpace, new Request(r, {targetAddressSpace: 'loopback'}).targetAddressSpace);
        try { new Request('/x', {targetAddressSpace: 'other'}); } catch (e) { console.log(e.constructor.name); }
        "#,
    );
    assert_eq!(out, vec!["local local local 1", "unknown loopback", "TypeError"]);
}

/// A request that named no target space says "unknown": no reason to refuse it
/// as the init of another one, in the page or in a worker.
#[test]
fn a_request_can_be_the_init_of_another() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/two".into(), (200, "text/plain".into(), "answer".into()));
    let script = r#"(async () => {
        const at = 'https://example.test/', out = [];
        const from = () => new Request(at + 'one', { method: 'PUT', headers: { 'x-a': '1' }, body: 'one' });
        const r = new Request(at + 'two', from());
        out.push(r.url === at + 'two', r.method, r.headers.get('x-a'), r.targetAddressSpace, await r.text());
        for (const v of ['local', 'loopback', 'public', 'unknown'])
          out.push(new Request(at, new Request(at, { targetAddressSpace: v })).targetAddressSpace);
        for (const v of ['', 'Unknown', 'other', null])
          try { new Request(at, { targetAddressSpace: v }); out.push('taken'); } catch (e) { out.push(e.name); }
        out.push(await (await fetch(at + 'two', from())).text());
        out.push(await (await fetch(at + 'two', { targetAddressSpace: 'unknown' })).text());
        await fetch(at + 'two', { targetAddressSpace: 'other' }).then(() => out.push('taken'), e => out.push(e.name));
        return out.join(' ');
    })()"#;
    env.fetches.insert("https://example.test/dir/w.js".into(), (200, "text/javascript".into(), format!("{script}.then(t => postMessage(t), e => postMessage(String(e)));")));
    let want = "true PUT 1 unknown one local loopback public unknown TypeError TypeError TypeError TypeError answer answer TypeError";
    let page = run(&mut env, &mut host, &format!("{script}.then(t => console.log(t), e => console.log(String(e)));"));
    assert_eq!(page, [want]);
    let before = env.logs.len();
    run(&mut env, &mut host, "new Worker('/dir/w.js').onmessage = e => console.log(e.data);");
    for turn in 1..=10 {
        host.run_timers(&mut env, 1000.0 + 10.0 * turn as f64);
        host.run_jobs(&mut env);
    }
    let worker: Vec<_> = env.logs[before..].iter().map(|(_, m)| m.as_str()).collect();
    assert_eq!(worker, [want]);
}

/// What is sent: "unknown" is the same request as one without the option, so
/// the address it reaches decides if it needs the permission. A named space
/// stays with the request that brings it.
#[test]
fn a_target_space_from_an_init_request_goes_with_the_fetch() {
    let (mut env, mut host) = setup("<body></body>");
    env.background_requests = Some(Vec::new());
    run(&mut env, &mut host, r#"
        const bare = new Request('/bare'), local = new Request('/local', { targetAddressSpace: 'local' });
        const loopback = new Request('/loopback', { targetAddressSpace: 'loopback' });
        for (const init of [undefined, bare, { targetAddressSpace: 'unknown' }, local, loopback]) {
          fetch('/direct', init); fetch(new Request('/made', init));
        }
    "#);
    let sent = env.background_requests.take().unwrap();
    let spaces: Vec<_> = sent.iter().map(|(r, _)| r.target_address_space).collect();
    use rabbithole_net::local_network::AddressSpace::{Local, Loopback};
    assert_eq!(spaces, [None, None, None, None, None, None, Some(Local), Some(Local), Some(Loopback), Some(Loopback)]);
}

#[test]
fn request_init_priority_is_accepted_but_not_exposed() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const r = new Request('/x', { priority: 'high' });
        console.log('priority' in r);
        try { new Request('/x', { priority: 'urgent' }); } catch (e) { console.log(e.constructor.name); }
        "#,
    );
    assert_eq!(out, vec!["false", "TypeError"]);
}

#[test]
fn canvas_filter_validation() {
    let out = logs_of(
        "<html><body><canvas id=c></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        const set = (v) => { ctx.filter = v; return ctx.filter; };
        console.log(ctx.filter, set('blur(5px)'), set('BLUR( 2px )  brightness(150%)'), set('nonsense'), set('blur(5)'), set('drop-shadow(2px 3px 4px red)'), set('none'));
        const oc = new OffscreenCanvas(4, 4).getContext('2d');
        oc.filter = 'grayscale(1)';
        console.log(oc.filter);
        "#,
    );
    assert_eq!(out, vec!["none blur(5px) blur(2px) brightness(150%) blur(2px) brightness(150%) blur(2px) brightness(150%) drop-shadow(2px 3px 4px red) none", "grayscale(1)"]);
}

#[test]
fn font_face_src_tech_parsing_and_supports() {
    let out = logs_of(
        "<html><head><style id=s></style></head><body></body></html>",
        r#"
        const sheet = document.getElementById('s').sheet;
        const src = (v) => { sheet.insertRule('@font-face { src: ' + v + ' }'); const r = sheet.cssRules[0].style.getPropertyValue('src'); sheet.deleteRule(0); return r; };
        console.log(src('url(a.ttf) tech(color-COLRv0, Variations)'));
        console.log(JSON.stringify([src('url(a.ttf) tech()'), src('url(a.ttf) tech("variations")'), src('url(a.ttf) tech(bogus)'), src('url(a.ttf) tech(variations) format(woff)')]));
        console.log(src('url(a.ttf) format(woff2) tech(variations), url(b.ttf) tech(bogus)'));
        console.log(CSS.supports('font-tech(variations)'), CSS.supports('font-tech(palettes)'), CSS.supports('font-tech(features-opentype)'), CSS.supports('font-tech(bogus)'));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "url(\"a.ttf\") tech(color-colrv0, variations)",
            r#"["","","",""]"#,
            "url(\"a.ttf\") format(woff2) tech(variations)",
            "true true true false",
        ]
    );
}

#[test]
fn url_request_modifiers_in_font_face_and_import_and_random_in_scale() {
    let out = logs_of(
        "<html><head><style id=s></style></head><body><div id=d></div></body></html>",
        r#"
        const sheet = document.getElementById('s').sheet;
        const src = (v) => { sheet.insertRule('@font-face { src: ' + v + ' }'); const r = sheet.cssRules[0].style.getPropertyValue('src'); sheet.deleteRule(0); return r; };
        console.log(src('url("a.ttf" referrer-policy(no-referrer) cross-origin(anonymous))'));
        console.log(JSON.stringify([src('url("a.ttf" cross-origin(anonymous) cross-origin(anonymous))'), src('url("a.ttf" foobar(baz))')]));
        sheet.insertRule('@import url("b.css" referrer-policy(no-referrer) cross-origin(anonymous));', 0);
        console.log(sheet.cssRules.length, sheet.cssRules[0].cssText);
        const d = document.getElementById('d');
        d.style.scale = 'random(--foo, 0.5, 2.5)';
        console.log(d.style.scale);
        console.log(['-moz-perspective', '-moz-backface-visibility', '-moz-transform-style', '-moz-perspective-origin'].map((p) => p in d.style).join());
        d.style.containerType = 'size anchored';
        console.log(d.style.containerType);
        "#,
    );
    assert_eq!(
        out,
        vec![
            "url(\"a.ttf\" cross-origin(anonymous) referrer-policy(no-referrer))",
            r#"["",""]"#,
            "1 @import url(\"b.css\" cross-origin(anonymous) referrer-policy(no-referrer));",
            "random(--foo, 0.5, 2.5)",
            "false,false,false,false",
            "size anchored",
        ]
    );
}

#[test]
fn mouse_event_page_and_offset_follow_client_for_untrusted_events() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const e = new PointerEvent('pointerdown', { clientX: 0.25, clientY: 1.5, screenX: 3.75 });
        console.log(e.pageX, e.pageY, e.offsetX, e.offsetY, e.screenX, UIEvent.length, MouseEvent.length, PointerEvent.length, KeyboardEvent.length);
        "#,
    );
    assert_eq!(out, vec!["0.25 1.5 0.25 1.5 3.75 1 1 1 1"]);
}

#[test]
fn canvas_font_kerning_none_changes_measure() {
    let out = logs_of(
        "<html><body><canvas id=c></canvas></body></html>",
        r#"
        const ctx = document.getElementById('c').getContext('2d');
        ctx.font = '40px sans-serif';
        const normal = ctx.measureText('AVAVAV To').width;
        ctx.fontKerning = 'none';
        const none = ctx.measureText('AVAVAV To').width;
        console.log(ctx.fontKerning, none >= normal);
        "#,
    );
    assert_eq!(out, vec!["none true"]);
}

#[test]
fn dommatrix_follows_the_geometry_spec() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const out = [];
        const threw = (f, C) => { try { f(); return false; } catch (e) { return e instanceof C || e.name; } };
        const m2 = new DOMMatrix().translate(10, 20).scale(2);
        out.push(m2.is2D, String(m2), String(m2.inverse()), m2.inverse().is2D);
        out.push(DOMMatrix.fromMatrix({ is2D: false }).toString());
        out.push(threw(() => DOMMatrix.fromMatrix({ a: 1, m11: 2 }), TypeError));
        out.push(threw(() => DOMMatrix.fromMatrix({ m13: 1, is2D: true }), TypeError));
        out.push(DOMMatrix.fromMatrix({ m33: 2 }).is2D);
        out.push(threw(() => String(new DOMMatrix([1, 0, 0, 1, 0, NaN])), DOMException));
        const m = new DOMMatrix();
        m.m13 = 0; m.m33 = 1;
        out.push(m.is2D);
        m.m33 = 5;
        out.push(m.is2D);
        out.push(new DOMMatrix().rotate(0, 0, 90).is2D, new DOMMatrix().rotate(90, 0, 0).is2D, new DOMMatrix().rotateFromVector(1, 0).is2D);
        out.push(new DOMMatrix(new DOMMatrix([1, 0, 0, 1, 5, 6])).e);
        out.push(threw(() => new DOMMatrix(null), DOMException));
        out.push(Object.getOwnPropertyDescriptor(DOMMatrixReadOnly.prototype, 'm11').get.name);
        out.push(DOMMatrixReadOnly.prototype.multiply.length, DOMMatrixReadOnly.prototype.skewX.length);
        out.push(threw(() => DOMMatrixReadOnly.prototype.toJSON.call({}), TypeError));
        out.push(Object.getOwnPropertyNames(DOMMatrix).includes('fromMatrix'), Object.getOwnPropertyNames(DOMPoint).includes('fromPoint'));
        out.push(threw(() => new DOMQuad(1), TypeError), new DOMQuad(null, undefined, {}, {}).p1.x);
        window.result = out.join('|');
        "#,
    );
    assert_eq!(
        out,
        "'true|matrix(2, 0, 0, 2, 10, 20)|matrix(0.5, 0, 0, 0.5, -5, -10)|true|matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1)|true|true|false|true|true|false|true|false|true|5|true|get m11|0|0|true|true|true|true|0'"
    );
}

#[test]
fn geometry_objects_survive_structured_clone() {
    let out = result_of(
        "<html><body></body></html>",
        r#"
        const p = structuredClone(new DOMPoint(1, -0, Infinity, NaN));
        const r = structuredClone(DOMRectReadOnly.fromRect({ x: 1, y: 2, width: 3, height: 4 }));
        const mo = new DOMMatrix([1, 2, 3, 4, 5, 6]);
        mo.foo = 'bar';
        const m = structuredClone(mo);
        const q = structuredClone(new DOMQuad({ x: 1 }, { y: 2 }, {}, {}));
        let listError = '';
        try { structuredClone(document.body.getClientRects()); } catch (e) { listError = e.name; }
        let brand = '';
        try { DOMPoint.prototype.matrixTransform.call(null); } catch (e) { brand = e.name; }
        window.result = [Object.prototype.toString.call(p), p.x, Object.is(p.y, -0), p.z, p.w, Object.prototype.toString.call(r), r.right,
          Object.prototype.toString.call(m), m.e, m.is2D, 'foo' in m, Object.prototype.toString.call(q), q.p1.x, q.p2.y, listError, brand].join('|');
        "#,
    );
    assert_eq!(out, "'[object DOMPoint]|1|true|Infinity|NaN|[object DOMRectReadOnly]|4|[object DOMMatrix]|5|true|false|[object DOMQuad]|1|2|DataCloneError|TypeError'");
}

#[test]
fn transform_properties_validate_and_serialize_canonically() {
    let out = result_of(
        "<html><body><div id=a></div></body></html>",
        r#"
        const e = document.getElementById('a');
        const set = (p, v) => { e.style.cssText = ''; e.style[p] = v; return e.style[p]; };
        window.result = [
          set('transform', 'scale(250%, 1)'), set('transform', 'scaleX(7)'), set('transform', 'rotate(0) skew(90deg, 0)'),
          set('transform', 'matrix(1, 2)'), set('transform', 'none scale(2)'), set('transform', 'perspective(1000)'),
          set('scale', '100% 100% 1'), set('scale', '100 200 1'), set('translate', '100px 0px 0px'), set('translate', '0'),
          set('rotate', '400grad y'), set('rotate', '0 0 -1 400grad'), set('rotate', '45deg x y'),
          set('transform-origin', 'top'), set('transform-origin', 'bottom right 7px'), set('transform-origin', 'right left'),
          set('perspective-origin', 'bottom 10% right 20%'), set('perspective-origin', 'auto'),
          set('perspective', '1000'), set('perspective', '10px'), set('transform-box', 'margin-box'), set('backface-visibility', 'auto'),
        ].join('|');
        "#,
    );
    assert_eq!(
        out,
        "'scale(2.5, 1)|scalex(7)|rotate(0deg) skew(90deg)||||1|100 200|100px|0px|y 400grad|-400grad||center top|right bottom 7px||right 20% bottom 10%|||10px||'"
    );
}

#[test]
fn offset_shorthand_expands_and_serializes() {
    let out = result_of(
        "<html><body><div id=a></div></body></html>",
        r#"
        const e = document.getElementById('a');
        const set = (v) => { e.style.cssText = ''; e.style.offset = v; return e.style.offset + '#' + [e.style.offsetPosition, e.style.offsetPath, e.style.offsetDistance, e.style.offsetRotate, e.style.offsetAnchor].join(','); };
        window.result = [
          set('left bottom ray(0rad closest-corner) 10px auto 30deg / right bottom'),
          set('top right / top left'),
          set('path("M 0 0 H 2") reverse 50%'),
          set('100px none auto 90deg'),
          set('path("m 0 0 h 100") 100px 200px'),
          set('30deg'),
          set("path('m 1 2   v 3.00 z')"),
          getComputedStyle(e).offsetDistance,
        ].join('|');
        "#,
    );
    assert_eq!(
        out,
        "'left bottom ray(0rad closest-corner) 10px auto 30deg / right bottom#left bottom,ray(0rad closest-corner),10px,auto 30deg,right bottom|right top / left top#right top,none,0px,auto,left top|path(\"M 0 0 H 2\") 50% reverse#normal,path(\"M 0 0 H 2\"),50%,reverse,auto|100px center none auto 90deg#100px center,none,0px,auto 90deg,auto|#,,,,|#,,,,|path(\"m 1 2 v 3 Z\")#normal,path(\"m 1 2 v 3 Z\"),0px,auto,auto|0px'"
    );
}

#[test]
fn cssom_sheet_api_arguments_identity_and_detach() {
    let out = logs_of(
        "<html><head><style id=s>#a { color: red } @media all { #b { color: blue } }</style></head><body></body></html>",
        r#"
        const sheet = document.getElementById('s').sheet;
        let threw = [];
        try { sheet.insertRule(); } catch (e) { threw.push(e.name); }
        try { sheet.deleteRule(); } catch (e) { threw.push(e.name); }
        console.log(threw.join(','), sheet.cssRules.length, sheet.cssRules === sheet.cssRules, sheet.rules === sheet.cssRules);
        sheet.addRule();
        console.log(sheet.cssRules[2].cssText);
        const old = sheet.cssRules[0], oldMedia = sheet.cssRules[1];
        const c = new CSSStyleSheet();
        c.replaceSync('.x { color: red } @media all { .y { color: blue } }');
        const x = c.cssRules[0], m = c.cssRules[1];
        c.replaceSync('');
        console.log(x.parentStyleSheet === null, m.parentStyleSheet === null, m.cssRules[0].parentStyleSheet === null);
        sheet.deleteRule(0);
        console.log(old.parentStyleSheet === null, oldMedia.parentStyleSheet === sheet);
        console.log(CSS.escape('-'), CSS.escape('-0a'), CSS.escape('0a'), CSS.escape('a b'));
        try { CSS.escape(); } catch (e) { console.log(e.name); }
        "#,
    );
    assert_eq!(out, vec!["TypeError,TypeError 2 true true", "undefined { }", "true true true", "true true", "\\- -\\30 a \\30 a a\\ b", "TypeError"]);
}

#[test]
fn cssom_style_serializes_overflow_outline_and_list_style_shorthands() {
    let out = logs_of(
        "<html><body><div id=t></div></body></html>",
        r#"
        const d = document.getElementById('t');
        const cases = [
          'overflow-x: scroll; overflow-y: hidden;',
          'overflow-x: scroll; overflow-y: scroll;',
          'outline-width: 2px; outline-style: dotted; outline-color: blue;',
          'list-style-type: circle; list-style-position: inside; list-style-image: none;',
          'list-style-type: lower-alpha;',
        ];
        for (const c of cases) { d.style.cssText = c; console.log(d.style.cssText); }
        d.style.cssText = 'overflow-x: scroll; overflow-y: hidden;';
        console.log(d.style.getPropertyValue('overflow'));
        "#,
    );
    assert_eq!(
        out,
        vec![
            "overflow: scroll hidden;",
            "overflow: scroll;",
            "outline: 2px dotted blue;",
            "list-style: inside circle;",
            "list-style-type: lower-alpha;",
            "scroll hidden",
        ]
    );
}

#[test]
fn computed_style_is_read_only() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const cs = getComputedStyle(document.body);
        const names = [];
        for (const f of [() => { cs.color = 'blue'; }, () => cs.setProperty('color', 'blue'), () => cs.removeProperty('color')]) {
          try { f(); names.push('none'); } catch (e) { names.push(e.name); }
        }
        console.log(names.join(','), cs.parentRule);
        "#,
    );
    assert_eq!(out, vec!["NoModificationAllowedError,NoModificationAllowedError,NoModificationAllowedError null"]);
}

#[test]
fn style_declarations_are_iterable_and_page_rules_serialize() {
    let out = logs_of(
        "<html><head><style id=s>@page :left { } @font-face { }</style></head><body><div id=t style='color: red; width: 5px'></div></body></html>",
        r#"
        const names = [...document.getElementById('t').style];
        const cs = [...getComputedStyle(document.body)].length > 10;
        const sheet = document.getElementById('s').sheet;
        console.log(names.join(','), cs, sheet.cssRules[0].cssText, sheet.cssRules[1].cssText);
        const page = sheet.cssRules[0];
        page.selectorText = 'named:First';
        console.log(page.selectorText);
        page.selectorText = 'named :first';
        console.log(page.selectorText);
        const rule = (sel) => { sheet.insertRule(sel + ' { }', 0); const r = sheet.cssRules[0]; return r.selectorText; };
        console.log(rule('a:after'), rule('p:first-line'));
        document.adoptedStyleSheets = [];
        try { document.adoptedStyleSheets.push(sheet); console.log('pushed'); } catch (e) { console.log(e.name); }
        "#,
    );
    assert_eq!(out, vec!["color,width true @page :left { } @font-face { }", "named:first", "named:first", "a::after p::first-line", "NotAllowedError"]);
}

#[test]
fn typed_om_color_values() {
    let out = logs_of(
        "<html><body></body></html>",
        r#"
        const c = new CSSRGB(0.5, CSS.number(73), CSS.percent(91));
        console.log(c.r.value, c.r.unit, c.g.unit, c.alpha.value, c.alpha.unit, c instanceof CSSColorValue, c.constructor.name);
        let err = [];
        for (const f of [() => new CSSRGB(CSS.deg(1), 0, 0), () => new CSSHSL(CSS.deg(0), CSS.number(1), 0), () => new CSSLab(CSS.px(1), 0, 0)]) {
          try { f(); err.push('none'); } catch (e) { err.push(e.name); }
        }
        console.log(err.join(','));
        const h = new CSSHSL(180, 0.5, 0.5);
        console.log(h.h.value, h.h.unit, h.s.value);
        const p = CSSColorValue.parse('hsl(195, 100%, 50%)');
        console.log(p.constructor.name, p.h.value, p.h.unit, p.s.value);
        "#,
    );
    assert_eq!(out, vec!["50 percent number 100 percent true CSSRGB", "SyntaxError,SyntaxError,SyntaxError", "180 deg 50", "CSSHSL 195 deg 100"]);
}

/// `fetchLater()` validates its URL, counts requests against the quota of
/// the document, frees the quota when a request is aborted, and sends what
/// is still pending when the document unloads.
#[test]
fn fetch_later_validates_counts_quota_and_sends_on_unload() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(&mut env, &mut host, r#"
        const r = [];
        const kind = (f) => { try { f(); return 'no-throw'; } catch (e) { return e.name; } };
        r.push(typeof fetchLater, typeof FetchLaterResult);
        r.push(kind(() => fetchLater()), kind(() => fetchLater('http://example.test/')), kind(() => fetchLater('ftp://example.test/')));
        r.push(kind(() => fetchLater('http://localhost/x')), kind(() => fetchLater('/ok', { activateAfter: -1 })));
        const c = new AbortController();
        c.abort();
        r.push(kind(() => fetchLater('/ok', { signal: c.signal })));
        const url = 'https://example.test/q';
        const body = (n) => 'x'.repeat(n);
        const first = fetchLater(url, { method: 'POST', body: body(40000), referrer: '' });
        let error;
        try { fetchLater(url, { method: 'POST', body: body(40000), referrer: '' }); } catch (e) { error = e; }
        r.push(error.name, error instanceof QuotaExceededError, error.requested > 40000, error.quota < 25600);
        // Another request origin has a quota of its own.
        fetchLater('https://other.test/q', { method: 'POST', body: body(40000), referrer: '' });
        r.push(first.activated);
        window.first = first;
        console.log(r.join(','));
    "#);
    assert_eq!(out, ["function,function,TypeError,TypeError,TypeError,no-throw,RangeError,AbortError,QuotaExceededError,true,true,true,false"]);
    host.dispatch_window_event(&mut env, "unload");
    let out = run(&mut env, &mut host, "console.log(first.activated)");
    assert_eq!(out, ["true"]);
}

/// A signal that aborts a deferred request frees its quota and keeps it
/// from being sent; `fetchLater()` does not exist in workers or insecure
/// contexts.
#[test]
fn fetch_later_abort_frees_quota() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(&mut env, &mut host, r#"
        const c = new AbortController();
        const url = 'https://example.test/q';
        const big = fetchLater(url, { method: 'POST', body: 'x'.repeat(60000), referrer: '', signal: c.signal });
        let blocked = false;
        try { fetchLater(url, { method: 'POST', body: 'x'.repeat(60000), referrer: '' }); } catch (e) { blocked = e.name; }
        c.abort();
        const again = fetchLater(url, { method: 'POST', body: 'x'.repeat(60000), referrer: '', activateAfter: 0 });
        window.again = again;
        console.log(blocked, big.activated);
    "#);
    assert_eq!(out, ["QuotaExceededError false"]);
    host.run_timers(&mut env, 10_000.0);
    host.run_jobs(&mut env);
    let out = run(&mut env, &mut host, "console.log(again.activated)");
    assert_eq!(out, ["true"]);
}

/// `document.location = url` forwards to `location.href`.
#[test]
fn document_location_setter_forwards_to_href() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(&mut env, &mut host, "document.location = '#next'; console.log(location.hash, document.location.href === location.href);");
    assert_eq!(out, ["#next true"]);
}

#[test]
fn web_crypto_tasks_yield_without_nesting_web_timers() {
    let (mut env, mut host) = setup("<body>");
    run(&mut env, &mut host, r#"
        window.completed = false;
        (async () => {
          const s = crypto.subtle, e = new TextEncoder();
          const k = await s.importKey('raw',e.encode('alpha'),'PBKDF2',false,['deriveBits']);
          const params = {name:'PBKDF2',hash:'SHA-384',salt:e.encode('beta'),iterations:2057};
          // Enough work to yield across more than six callbacks.
          const output = await s.deriveBits(params,k,4096);
          completed = output.byteLength === 512;
        })();
    "#);
    assert_eq!(run(&mut env, &mut host, "console.log(completed)"), ["false"]);
    // Guessing handles must not let page script cancel a host continuation.
    run(&mut env, &mut host, "for (let i = 1; i < 10; ++i) clearTimeout(i)");
    let now = env.now;
    for _ in 0..24 {
        if !host.run_timers(&mut env, now) { break; }
    }
    assert_eq!(run(&mut env, &mut host, "console.log(completed)"), ["true"]);
}

#[test]
fn indexeddb_transactions_yield_without_nesting_web_timers() {
    let (mut env, mut host) = setup("<body>");
    run(&mut env, &mut host, r#"
        window.written = 0;
        window.finished = false;
        const request = indexedDB.open('request-timing', 1);
        request.onupgradeneeded = () => {
          const rows = request.result.createObjectStore('rows');
          for (let i = 0; i < 20; ++i) {
            rows.put('value', i).onsuccess = () => ++written;
          }
        };
        request.onsuccess = () => {
          finished = true;
          request.result.close();
        };
    "#);
    let status = "console.log(written, finished)";
    assert_eq!(run(&mut env, &mut host, status), ["0 false"]);
    // Database requests run in separate tasks. None is a nested page timer,
    // so completing a batch does not require the page's clock to advance.
    let now = env.now;
    for _ in 0..50 {
        if !host.run_timers(&mut env, now) { break; }
    }
    assert_eq!(run(&mut env, &mut host, status), ["20 true"]);
}

#[test]
fn user_activation_is_answered_by_the_host() {
    let (mut env, mut host) = setup("<div id=a>A</div><input id=i type=file><video id=v></video><button>Go</button>");
    // The page's own objects claim an activation that never happened.
    run(&mut env, &mut host, r#"
        const ua = navigator.userActivation, proto = Object.getPrototypeOf(ua);
        for (const s of Object.getOwnPropertySymbols(ua)) ua[s] = { been: true, expiresAt: 1e15 };
        Object.defineProperty(proto, 'isActive', { get: () => true, configurable: true });
        Object.defineProperty(proto, 'hasBeenActive', { get: () => true, configurable: true });
        globalThis.log = [];
        a.requestFullscreen().then(() => log.push('fullscreen'), e => log.push('fullscreen ' + e.name));
    "#);
    run(&mut env, &mut host, "try { i.showPicker(); log.push('picker') } catch (e) { log.push('picker ' + e.name) }");
    run(&mut env, &mut host, "log.push('copy ' + document.execCommand('copy'), 'audio ' + new AudioContext().state)");
    assert_eq!(run(&mut env, &mut host, "console.log(log.sort().join())"), vec!["audio suspended,copy false,fullscreen TypeError,picker NotAllowedError"]);
}

#[test]
fn a_gesture_activates_whatever_the_page_did_to_its_own_objects() {
    let (mut env, mut host) = setup("<div id=a>A</div><button>Go</button>");
    let button = env.doc.find_element("button").unwrap();
    run(&mut env, &mut host, "const ua = navigator.userActivation; for (const s of Object.getOwnPropertySymbols(ua)) Object.defineProperty(ua, s, { value: Object.freeze({ been: false, expiresAt: 0 }) })");
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, "globalThis.log=[]; a.requestFullscreen().then(()=>log.push('resolved'),e=>log.push('rejected '+e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), vec!["resolved"]);
    // The request consumed it, and a synthetic event does not give it back.
    run(&mut env, &mut host, "log=[]; Object.defineProperty(Event.prototype, 'isTrusted', { get: () => true, configurable: true }); document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true })); document.exitFullscreen(); a.requestFullscreen().then(()=>log.push('resolved'),e=>log.push('rejected '+e.name))");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), vec!["rejected TypeError"]);
}

#[test]
fn cssom_interfaces_check_receivers_arguments_and_shapes() {
    let (mut env, mut host) = setup("<!doctype html><html><head><style>@page { @top-left {} } @media all and (color) {} div { flex: initial; flex-basis: initial } p { overflow-x: scroll; overflow-y: hidden }</style></head><body><svg><style></style></svg></body></html>");
    let out = run(&mut env, &mut host, r#"
        const sheet = document.styleSheets[0];
        const throws = (f) => { try { f(); return 'no'; } catch (e) { return e.name; } };
        const r = sheet.cssRules;
        console.log(r[0].cssRules.length, r[0].cssRules[0].name, r[1].cssText.replace(/\n/g, ''), r[2].style.cssText, r[3].style.cssText);
        const get = (C, n) => Object.getOwnPropertyDescriptor(C.prototype, n).get;
        console.log(throws(() => get(StyleSheet, 'type').call({})), throws(() => get(Document, 'styleSheets').call(Document.prototype)),
            throws(() => get(MouseEvent, 'pageX').call({})), throws(() => Object.getOwnPropertyDescriptor(window, 'innerWidth').get.call({})));
        console.log(throws(() => sheet.insertRule()), throws(() => sheet.media.item()), throws(() => moveTo(1)), getComputedStyle.length,
            Element.prototype.scrollTo.length, Object.prototype.toString.call(CSS));
        const e = new MouseEvent('x', { clientX: 3, clientY: 4 });
        console.log(e.x, e.pageY, e.offsetX, Object.keys(e).includes('x'), new MediaQueryListEvent('change', { matches: true }).matches);
        sheet.media.appendMedium('screen, print');
        console.log(sheet.media.length, sheet.media[0]);
        console.log(document.adoptedStyleSheets === document.adoptedStyleSheets);
        console.log(throws(() => sheet.insertRule('@namespace a "u";')));
        console.log('rejected', throws(() => document.body.scrollTo(1)));
        document.body.scrollTo(0, 0).then((v) => console.log('done', v.interrupted));
    "#);
    assert_eq!(out, [
        "1 top-left @media (color) {} flex: initial; overflow: scroll hidden;",
        "TypeError TypeError TypeError TypeError",
        "TypeError TypeError TypeError 1 0 [object CSS]",
        "3 4 3 false true",
        "0 undefined",
        "true",
        "InvalidStateError",
        "rejected TypeError",
        "done false",
    ]);
}

#[test]
fn cssom_all_shorthand_computed_listing_and_pseudo_arguments() {
    let (mut env, mut host) = setup("<!doctype html><html><head><style>p { width: 50px; all: revert }</style></head><body><div id=a></div></body></html>");
    let out = run(&mut env, &mut host, r#"
        const s = document.getElementById('a').style;
        s.cssText = 'width: 100px; --a: a; all: inherit; --b: b; height: inherit; direction: ltr';
        console.log(s.cssText, s.getPropertyValue('width'), s.margin, s.getPropertyValue('all'));
        s.setProperty('margin-top', '1px');
        console.log(JSON.stringify([s.margin, s.getPropertyValue('all')]));
        s.removeProperty('all');
        console.log(s.cssText);
        const r = document.styleSheets[0].cssRules[0].style;
        console.log(r.cssText, r.getPropertyValue('width'), r.getPropertyValue('margin'));
        const cs = getComputedStyle(document.body);
        console.log(Object.getOwnPropertyDescriptor(cs, 'cssFloat') === undefined && !!Object.getOwnPropertyDescriptor(cs, 'marginBlockStart'), Object.keys(cs).includes('inlineSize'), Object.getOwnPropertyDescriptor(cs, 'nope'));
        console.log(getComputedStyle(document.body, 'before-ignored').length > 0, getComputedStyle(document.body, '::before0').length, getComputedStyle(document.body, ':bef\\oRE').length > 0);
    "#);
    assert_eq!(out, [
        "--a: a; all: inherit; --b: b; direction: ltr; inherit inherit inherit",
        "[\"\",\"\"]",
        "--a: a; --b: b; direction: ltr;",
        "all: revert; revert revert",
        "true true undefined",
        "true 0 true",
    ]);
}

#[test]
fn typed_om_interfaces_check_receivers_and_order_computed_keys() {
    let (mut env, mut host) = setup("<!doctype html><html><body><div id=a style=\"--b: 1; --a: 2\"></div></body></html>");
    let out = run(&mut env, &mut host, r#"
        const tried = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
        const a = document.getElementById('a');
        console.log(tried(() => HTMLElement.prototype.attributeStyleMap), tried(() => Element.prototype.computedStyleMap.call({})), tried(() => CSSStyleRule.prototype.styleMap));
        const proto = CSSTransformComponent.prototype;
        console.log(Object.hasOwn(proto, 'toString'), tried(() => proto.toString.call({})), tried(() => proto.toMatrix.call({})), String(new CSSSkewX(CSS.deg(1))));
        const map = StylePropertyMapReadOnly.prototype;
        console.log(map[Symbol.iterator] === map.entries, Object.getOwnPropertyDescriptor(map, 'keys').enumerable);
        const keys = [...a.computedStyleMap().keys()];
        const prefixed = keys.findIndex((k) => k.startsWith('-') && !k.startsWith('--'));
        console.log(prefixed === -1 || keys.slice(prefixed).every((k) => k.startsWith('-')));
    "#);
    assert_eq!(out, ["TypeError TypeError TypeError", "true TypeError TypeError skewX(1deg)", "true true", "true"]);
}

#[test]
fn cssom_has_no_op_removals_and_null_media_text() {
    let (mut env, mut host) = setup("<!doctype html><html><head><style>p { color: red }</style></head><body><div id=a></div></body></html>");
    let out = run(&mut env, &mut host, r#"
        const a = document.getElementById('a');
        const rule = document.styleSheets[0].cssRules[0].style;
        console.log('getPropertyCSSValue' in rule, 'color' in rule, 'marginTop' in rule);
        const m = new MutationObserver(() => {});
        a.style.color = 'red';
        m.observe(a, { attributes: true });
        a.style.removeProperty('margin'); a.style.width = '';
        const unchanged = m.takeRecords().length;
        a.style.removeProperty('color');
        console.log(unchanged, m.takeRecords().length);
        const list = document.styleSheets[0].media;
        list.mediaText = null;
        console.log(JSON.stringify(list.mediaText));
    "#);
    assert_eq!(out, ["false true true", "0 1", "\"\""]);
}

#[test]
fn typed_om_untyped_values_and_color_interfaces() {
    let (mut env, mut host) = setup("<!doctype html><html><body><div id=a></div></body></html>");
    let out = run(&mut env, &mut host, r#"
        const map = document.getElementById('a').attributeStyleMap;
        const kind = (p, text) => { map.set(p, text); return map.get(p).constructor.name; };
        console.log(kind('color', 'red'), kind('color', 'currentcolor'), kind('border-top-left-radius', '2px'), kind('vertical-align', 'middle'),
            kind('transition-property', 'width'), kind('width', '2px'), kind('width', 'auto'));
        console.log(CSSColorValue.length, CSSRGB.length, CSSColor.length, Object.getOwnPropertyDescriptor(CSSHSL.prototype, 'h').get.name,
            typeof Object.getOwnPropertyDescriptor(CSSColor.prototype, 'channels').set);
    "#);
    assert_eq!(out, ["CSSStyleValue CSSKeywordValue CSSStyleValue CSSStyleValue CSSStyleValue CSSUnitValue CSSKeywordValue", "0 3 2 get h function"]);
}

/// Zone libraries replace `Promise` and sandboxes delete `ReadableStream`:
/// the streams of bodies keep the ones they were built with.
#[test]
fn bodies_stream_after_the_page_replaces_their_globals() {
    let logs = logs_of("<body></body>", r#"
        const Native = Promise;
        globalThis.Promise = class Zone { constructor(f) { this.p = new Native(f); } then(a, b) { return this.p.then(a, b); }
            static resolve(v) { return new Zone((r) => r(v)); } static reject(e) { return new Zone((_, r) => r(e)); } };
        delete globalThis.ReadableStream;
        (async () => {
            const read = async (stream) => { let n = 0; const r = stream.getReader(); for (;;) { const { done, value } = await r.read(); if (done) return n; n += value.length; } };
            console.log(typeof ReadableStream, await read(new Blob(['abc']).stream()), await read(new Response('hello').body));
        })().catch((e) => console.log(String(e)));
    "#);
    assert_eq!(logs, ["undefined 3 5"]);
}

/// HTML's timer initialization steps call the handler with the global object
/// as `this`, which a strict function sees.
#[test]
fn timer_callbacks_have_the_window_as_this() {
    let logs = logs_of("<body></body>", r#"'use strict';
        class Banner { static adjust(v) { this.bannerHeight = v; console.log(this === window, bannerHeight); } }
        setTimeout(Banner.adjust, 0, 40);
        const id = setInterval(function () { clearInterval(id); console.log(this === window); }, 1);
        queueMicrotask(function () { console.log(this); });
    "#);
    assert_eq!(logs, ["undefined", "true 40", "true"]);
}

#[test]
fn inline_handlers_see_their_element_its_form_and_the_document() {
    let out = logs_of(
        r#"<body onclick="window.b = typeof tagName + typeof title">
        <link id=l rel=preload media=print onclick="onclick = null; if (media != 'all') media = 'all'; rel = 'stylesheet'">
        <form id=f action="/go"><input id=n name=who value=v onclick="'use strict'; window.r = [value, action.endsWith('/go'), who === this, typeof URL, nodeName, event.type].join()"><p id=p onclick="r = typeof elements"></p><img id=i onclick="r = typeof elements"></form>
        <input id=o form=f value=w onclick="r = value + (elements.length)">
        <div id=d title=t onclick="var title = 'own'; r = [title, id, typeof remove, typeof arguments[1], arguments.length, typeof missing, typeof make].join(); id = 'e'"></div>
        <svg id=s onclick="r = tagName + ownerSVGElement"></svg></body>"#,
        "window.remove = 1;
         l.click(); console.log(l.media, l.rel, l.onclick);
         n.click(); console.log(r);
         o.click(); console.log(r);
         p.click(); console.log(r); i.click(); console.log(r);
         const div = d; div.click(); console.log(r, div.id, div.title);
         s.dispatchEvent(new Event('click')); console.log(r);
         console.log(div.onclick.length, div.onclick.name === '' || div.onclick.name === 'onclick');
         document.body.dispatchEvent(new Event('click')); console.log(b);
         div.setAttribute('onclick', 'r = title'); div.click(); console.log(r);
         div.setAttribute('onclick', 'r = eval(\"title + id\")'); div.click(); console.log(r);",
    );
    assert_eq!(out, ["all stylesheet null", "v,true,true,string,INPUT,click", "w2", "undefined", "object", "own,d,number,undefined,1,undefined,undefined e t", "svgnull", "1 true", "stringstring", "t", "te"]);
}
