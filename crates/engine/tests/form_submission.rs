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
        "<!doctype html><input form=f name=before value=1>+         <form id=f><input name=inside value=2><input form=missing name=ignored></form>+         <input form=f name=after value=3>",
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
        "<!doctype html><form id=f><input required name=field value=ok></form>+         <button form=f name=action value=save>Save</button>",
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
