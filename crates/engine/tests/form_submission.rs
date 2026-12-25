//! Form ownership and entry order must agree for IDL, FormData and navigation.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn setup(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(
        html,
        Url::parse("https://example.test/form").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    (engine, page)
}

#[test]
fn owner_changes_update_a_retained_collection_and_both_entry_lists() {
    let (engine, mut page) = setup(
        "<!doctype html><input form=f name=before value=1>\
         <form id=f><input name=inside value=2><input form=missing name=ignored></form>\
         <input form=f name=after value=3>",
    );
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            var form = document.getElementById('f'), controls = form.elements;
            var names = () => Array.from(controls, input => input.name).join(',');
            var blocker = document.createElement('span');
            blocker.id = 'f';
            document.body.prepend(blocker);
            const blocked = names() + ':' + (document.querySelector('[name=before]').form === null);
            blocker.remove();
            [blocked, controls === form.elements, names(),
                Array.from(new FormData(form).keys()).join(',')].join('|')
        "#),
        "'inside:true|true|before,inside,after|before,inside,after'",
    );
    let form = page.doc.element_by_id("f").unwrap();
    let (fields, _) = rabbithole_engine::forms::form_data_set(&page.doc, form, None, &|_| vec![]);
    let names = fields.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["before", "inside", "after"]);
}

#[test]
fn submitter_validation_and_form_data_use_the_same_owned_button() {
    let (engine, mut page) = setup(
        "<!doctype html><form id=f><input required name=field value=ok></form>\
         <button form=f name=action value=save>Save</button>",
    );
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            const form = document.getElementById('f'), input = form.elements[0];
            const button = form.elements[1], events = [];
            input.addEventListener('invalid', () => events.push('invalid'));
            form.addEventListener('submit', event => {
                events.push(event instanceof SubmitEvent && event.submitter === button ? 'submit' : 'wrong source');
                event.preventDefault();
            });
            input.setCustomValidity('Blocked');
            form.requestSubmit(button);
            input.setCustomValidity('');
            form.requestSubmit(button);
            form.addEventListener('formdata', event => {
                events.push(event instanceof FormDataEvent && event.bubbles && !event.cancelable ? 'formdata' : 'wrong data event');
                event.formData.append('added', 'yes');
                try { new FormData(form); } catch (error) { events.push(error.name); }
            });
            const data = new FormData(form, button);
            [events.join(','), data.get('action'), data.get('added')].join('|')
        "#),
        "'invalid,submit,formdata,InvalidStateError|save|yes'",
    );
}

#[test]
fn enter_and_native_click_share_validation_and_submit_events() {
    let (engine, mut page) = setup(
        "<!doctype html><button id=first form=f name=action value=first disabled>First</button>\
         <form id=f action=/next><input id=field name=field required>\
         <button id=second name=action value=second>Second</button></form>",
    );
    engine.eval_in_page(&mut page, r#"
        var first = document.getElementById('first'), field = document.getElementById('field');
        var results = [];
        field.addEventListener('invalid', () => results.push('invalid'));
        document.getElementById('f').addEventListener('submit', event => results.push(event.submitter.id));
    "#);
    let field = page.doc.element_by_id("field").unwrap();
    assert!(engine.implicit_form_submit(&mut page, field).navigation.is_none());
    assert_eq!(engine.eval_in_page(&mut page, "results.length"), "0");

    engine.eval_in_page(&mut page, "first.disabled=false");
    assert!(engine.implicit_form_submit(&mut page, field).navigation.is_none());
    assert_eq!(engine.eval_in_page(&mut page, "results.join(',')"), "'invalid'");

    engine.eval_in_page(&mut page, "field.value='yes'");
    let navigation = engine.implicit_form_submit(&mut page, field).navigation.unwrap();
    assert_eq!(navigation.request.url.query.as_deref(), Some("action=first&field=yes"));

    let second = page.doc.element_by_id("second").unwrap();
    let out = engine.click_element(&mut page, second, None, Default::default()).1;
    assert_eq!(out.navigation.unwrap().request.url.query.as_deref(), Some("field=yes&action=second"));
    assert_eq!(engine.eval_in_page(&mut page, "results.join(',')"), "'invalid,first,second'");
}

#[test]
fn navigation_encodes_the_entry_list_modified_by_formdata_listeners() {
    let (engine, mut page) = setup(
        "<!doctype html><form id=f method=post enctype=multipart/form-data action=/next>\
         <input name=original value=one><button id=b>Go</button></form>",
    );
    engine.eval_in_page(&mut page, r#"
        document.getElementById('f').addEventListener('formdata', ({formData}) => {
            formData.delete('original');
            formData.append('first', 'one');
            formData.append('upload', new File(['payload'], 'data.txt', {type:'text/plain'}));
            formData.append('last', 'three');
        });
    "#);
    let button = page.doc.element_by_id("b").unwrap();
    let (_, outcome) = engine.click_element(&mut page, button, None, Default::default());
    let request = outcome.navigation.unwrap().request;
    let body = request.body.unwrap();
    assert!(body.content_type.starts_with("multipart/form-data; boundary="));
    let multipart = String::from_utf8(body.data).unwrap();
    let first = multipart.find("name=\"first\"").unwrap();
    let upload = multipart.find("filename=\"data.txt\"").unwrap();
    let last = multipart.find("name=\"last\"").unwrap();
    assert!(first < upload && upload < last);
    assert!(multipart.contains("payload") && !multipart.contains("name=\"original\""));
}

#[test]
fn autocomplete_reflects_raw_writes_and_normalizes_the_idl_value() {
    let (engine, mut page) = setup("<!doctype html><form autocomplete=off><input><textarea></textarea><select></select></form>");
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            const form = document.forms[0], [input, text, select] = form.elements;
            input.autocomplete = '  SECTION-Order  Billing  HOME  TEL  WebAuthn ';
            text.autocomplete = 'work name';
            select.autocomplete = '  shipping Country  ';
            const canonical = input.autocomplete, reflected = input.getAttribute('autocomplete');
            input.type = 'hidden';
            input.autocomplete = 'on';
            [form.autocomplete, canonical, reflected, input.autocomplete, text.autocomplete, select.autocomplete].join('|')
        "#),
        "'off|section-order billing home tel webauthn|  SECTION-Order  Billing  HOME  TEL  WebAuthn |||shipping country'",
    );
}

#[test]
fn form_controls_follow_shadow_reference_targets_with_host_retargeting() {
    let (engine, mut page) = setup(
        "<!doctype html><button id=reset type=reset form=host>Reset</button>\
         <input id=image type=image form=host>\
         <div id=host><template shadowrootmode=open shadowrootreferencetarget=actual>\
         <form id=actual><input value=default></form></template></div>\
         <div id=other></div>",
    );
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            const host = document.getElementById('host'), reset = document.getElementById('reset');
            const image = document.getElementById('image'), other = document.getElementById('other');
            const form = host.shadowRoot.querySelector('form'), input = form.elements[1];
            input.value = 'changed';
            const before = [reset.form === host, image.form === host, form.elements.length, form.elements[0] === reset];
            reset.click();
            const imperative = other.attachShadow({mode: 'open', referenceTarget: 'target'});
            imperative.innerHTML = '<form id=target></form>';
            reset.setAttribute('form', 'other');
            [...before, input.value, reset.form === other, form.elements.length].join('|')
        "#),
        "'true|true|2|true|default|true|1'",
    );
}

#[test]
fn named_property_form_wrappers_keep_node_and_event_identity_after_adoption() {
    let (engine, mut page) = setup(
        "<!doctype html><form id=f><input required name=elements><input name=reset value=default>\
         <button type=reset>Reset</button></form>",
    );
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            const form = document.getElementById('f'), input = form.elements, reset = form.reset;
            let calls = 0;
            form.addEventListener('reset', e => { if (e.target === form) calls++; });
            const first = [form[0] === input, HTMLFormElement.prototype.checkValidity.call(form)];
            const other = document.implementation.createHTMLDocument('adoption');
            other.body.appendChild(form);
            reset.value = 'changed';
            form[2].click();
            [first, form.ownerDocument === other, other.getElementById('f') === form,
                form[1] === reset, reset.value, calls].join('|')
        "#),
        "'true,false|true|true|true|default|1'",
    );
}

#[test]
fn custom_element_form_values_keep_a_snapshot_in_owned_control_order() {
    let (engine, mut page) = setup(
        "<!doctype html><face-field id=external form=f name=external></face-field>\
         <form id=f><input name=before value=1><face-field id=list></face-field>\
         <fieldset disabled><legend><face-field id=legend name=legend></face-field></legend>\
         <face-field id=blocked name=blocked></face-field></fieldset>\
         <face-field id=disabled name=disabled disabled></face-field>\
         <datalist><face-field id=suggestion name=suggestion></face-field></datalist>\
         <face-field id=other form=separate name=other></face-field>\
         <face-field id=upload name=upload></face-field><input name=after value=2></form>\
         <form id=separate></form>",
    );
    assert_eq!(
        engine.eval_in_page(&mut page, r#"
            class Field extends HTMLElement {
                static formAssociated = true;
                constructor() { super(); this.internals = this.attachInternals(); }
            }
            customElements.define('face-field', Field);
            Field.formAssociated = false;
            const element = id => document.getElementById(id);
            const set = (id, value) => element(id).internals.setFormValue(value);
            for (const id of ['legend', 'blocked', 'disabled', 'suggestion', 'other']) set(id, id);
            set('external', '\uD800');
            const file = new File(['content'], 'file.txt', {type: 'text/plain'});
            set('upload', file);
            const source = new FormData();
            source.append('repeated', 'one');
            source.append('repeated', file);
            source.append('retained', new File(['copied'], 'owned.txt'));
            set('list', source);
            source.delete('repeated');
            source.delete('retained');
            source.append('late', 'omitted');
            const form = element('f'), first = new FormData(form);
            set('external', null);
            set('list', undefined);
            set('upload', new FormData());
            [
                Array.from(first.keys()).join(','),
                first.get('external') === '\uFFFD',
                first.getAll('repeated')[0],
                first.getAll('repeated')[1] === file,
                first.get('retained').name,
                first.get('upload') === file,
                new FormData(element('separate')).get('other'),
                Array.from(new FormData(form).keys()).join(',')
            ].join('|')
        "#),
        "'external,before,repeated,repeated,retained,legend,upload,after|true|one|true|owned.txt|true|other|before,legend,after'",
    );
}

#[test]
fn custom_element_form_values_reach_get_and_multipart_requests() {
    let (engine, mut page) = setup(
        "<!doctype html><form id=f action=/next><input name=before value=1>\
         <face-field id=text></face-field><face-field id=upload name=upload></face-field>\
         <input name=after value=2></form>",
    );
    let (_, outcome) = engine.eval_with_outcome(&mut page, r#"
        customElements.define('face-field', class extends HTMLElement {
            static formAssociated = true;
            constructor() { super(); this.internals = this.attachInternals(); }
        });
        const form = document.getElementById('f'), text = document.getElementById('text');
        const upload = document.getElementById('upload');
        text.setAttribute('name', 'a\nb');
        text.internals.setFormValue('line\rend');
        upload.internals.setFormValue(new File(['file payload'], 'data\rfile.txt', {type:'text/plain'}));
        form.submit();
    "#);
    let request = outcome.navigation.unwrap().request;
    assert_eq!(
        request.url.query.as_deref(),
        Some("before=1&a%0D%0Ab=line%0D%0Aend&upload=data%0D%0Afile.txt&after=2"),
    );

    let (_, outcome) = engine.eval_with_outcome(&mut page, r#"
        form.method = 'post';
        form.enctype = 'multipart/form-data';
        form.addEventListener('formdata', ({formData}) => formData.append('last', 'tail'));
        form.submit();
    "#);
    let body = outcome.navigation.unwrap().request.body.unwrap();
    assert!(body.content_type.starts_with("multipart/form-data; boundary="));
    let multipart = String::from_utf8(body.data).unwrap();
    let before = multipart.find("name=\"before\"").unwrap();
    let text = multipart.find("name=\"a%0D%0Ab\"\r\n\r\nline\r\nend").unwrap();
    let upload = multipart.find("name=\"upload\"; filename=\"data%0Dfile.txt\"\r\nContent-Type: text/plain\r\n\r\nfile payload").unwrap();
    let after = multipart.find("name=\"after\"").unwrap();
    let last = multipart.find("name=\"last\"\r\n\r\ntail").unwrap();
    assert!(before < text && text < upload && upload < after && after < last);
}

#[test]
fn form_action_decides_where_a_form_may_go() {
    let submit = |policy: &str, action: &str| {
        let (engine, mut page) = setup(&format!(
            "<!doctype html><head><meta http-equiv=content-security-policy content=\"{policy}\"></head>\
             <body><form action='{action}'><input name=q value=1></form></body>"));
        let form = page.doc.child_elements(page.doc.body().unwrap()).next().unwrap();
        let request = page.submit_request(form, None, &|_| vec![]);
        let told = engine.eval_in_page(&mut page, "const seen = []; document.addEventListener('securitypolicyviolation', \
            e => seen.push([e.violatedDirective, e.blockedURI, e.disposition].join(' '))); document.forms[0].submit(); seen.join()");
        (request.map(|r| (r.url.to_string(), r.form_action.is_some())), told)
    };
    let allowed = |rules| (Some(("https://example.test/go?q=1".to_string(), rules)), "''".to_string());
    assert_eq!(submit("form-action 'self'", "/go"), allowed(true));
    // Nothing falls back to default-src.
    assert_eq!(submit("default-src 'none'; script-src 'unsafe-inline'", "/go"), allowed(false));
    assert_eq!(submit("form-action 'none'", "/go"), (None, "'form-action https://example.test/go?q=1 enforce'".into()));
    assert_eq!(submit("form-action 'self'", "https://other.test/go"), (None, "'form-action https://other.test/go?q=1 enforce'".into()));
    assert_eq!(submit("form-action 'none'", "javascript:void 0"), (None, "'form-action javascript enforce'".into()));
}
