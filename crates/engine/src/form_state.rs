//! What the user put in a document's form controls, read and put back when
//! its history entry is shown again (HTML "persisted user state restoration").

use crate::forms::ControlKind;
use crate::Page;
use rabbithole_dom::input_value::{input_type_keyword, sanitize, value_mode, ValueMode};
use rabbithole_dom::{Document, Namespace, NodeId};
use std::collections::HashMap;

pub const MAX_SAVED_CONTROLS: usize = 256;
pub const MAX_SAVED_VALUE: usize = 64 * 1024;
pub const MAX_SAVED_ENTRY: usize = 256 * 1024;

/// One control whose state is not the markup's.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedControl {
    /// What tells its form from the others ("" without a form).
    pub form: String,
    /// `name`, or `id` without one.
    pub name: String,
    pub kind: String,
    /// The `value` attribute of a checkbox or radio button.
    pub value: String,
    /// Which of the controls alike in all of the above it is, and how many
    /// there were.
    pub index: u32,
    pub count: u32,
    pub state: SavedState,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SavedState {
    Text(String),
    Checked(bool),
    /// The selected options as (position, value).
    Selected(Vec<(u32, String)>),
}

// (No values in logs or crash reports.)
impl std::fmt::Debug for SavedControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SavedControl(..)")
    }
}

impl SavedControl {
    fn value_bytes(&self) -> usize {
        match &self.state {
            SavedState::Text(v) => v.len(),
            SavedState::Checked(_) => 0,
            SavedState::Selected(v) => v.iter().map(|(_, v)| v.len() + 4).sum(),
        }
    }
}

/// Keep within the limits: what is over them is dropped whole, never cut.
pub fn bounded_form_state(mut controls: Vec<SavedControl>) -> Vec<SavedControl> {
    let mut total = 0;
    controls.retain(|c| {
        let values = c.value_bytes();
        let size = values + c.form.len() + c.name.len() + c.kind.len() + c.value.len();
        let fits = values <= MAX_SAVED_VALUE && total + size <= MAX_SAVED_ENTRY;
        if fits { total += size; }
        fits
    });
    controls.truncate(MAX_SAVED_CONTROLS);
    controls
}

type Key = (String, String, String, String);

fn autocomplete_allows(doc: &Document, node: NodeId) -> bool {
    !doc.attr(node, "autocomplete").is_some_and(|a| {
        a.trim().eq_ignore_ascii_case("off") || a.to_ascii_lowercase().contains("password")
    })
}

/// The controls of the document itself (not of shadow trees or frames) whose
/// state may be kept, in tree order, with their keys.
fn candidates(doc: &Document) -> Vec<(NodeId, Key)> {
    let mut out = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(el) = doc.element(n).filter(|el| el.ns == Namespace::Html) else { continue };
        let (kind, value) = match el.tag.as_str() {
            "textarea" => ("textarea", ""),
            "select" if doc.attr(n, "multiple").is_some() => ("select-multiple", ""),
            "select" => ("select-one", ""),
            "input" => match input_type_keyword(doc.attr(n, "type")) {
                "hidden" | "password" | "file" | "submit" | "reset" | "button" | "image" => continue,
                t @ ("checkbox" | "radio") => (t, doc.attr(n, "value").unwrap_or("on")),
                t => (t, ""),
            },
            _ => continue,
        };
        // (A password field that a button shows as text stays one.)
        if doc.was_password(n) || !autocomplete_allows(doc, n) { continue; }
        let form = match doc.form_owner(n) {
            Some(f) if !autocomplete_allows(doc, f) => continue,
            Some(f) => ["action", "id", "name"].map(|a| doc.attr(f, a).unwrap_or("")).join("\n"),
            None => String::new(),
        };
        let name = doc.attr(n, "name").filter(|s| !s.is_empty()).or_else(|| doc.attr(n, "id")).unwrap_or("");
        out.push((n, (form, name.to_string(), kind.to_string(), value.to_string())));
    }
    out
}

/// The options the markup selects.
fn default_selection(doc: &Document, select: NodeId, options: &[NodeId]) -> Vec<NodeId> {
    let mut chosen: Vec<NodeId> = options.iter().copied().filter(|&o| doc.attr(o, "selected").is_some()).collect();
    if doc.attr(select, "multiple").is_none() {
        chosen = chosen.pop().into_iter().collect();
        let size = doc.attr(select, "size").and_then(|s| s.parse::<u32>().ok()).filter(|&s| s > 0).unwrap_or(1);
        if chosen.is_empty() && size == 1 {
            chosen.extend(options.iter().copied().find(|&o| !doc.option_disabled(o)));
        }
    }
    chosen
}

/// The state of a control when it is not what the markup gives.
fn changed_state(doc: &Document, node: NodeId, kind: &str) -> Option<SavedState> {
    match kind {
        "checkbox" | "radio" => {
            let checked = doc.is_checked(node);
            (checked != doc.attr(node, "checked").is_some()).then_some(SavedState::Checked(checked))
        }
        "select-one" | "select-multiple" => {
            let options = doc.select_options(node);
            let chosen: Vec<NodeId> = options.iter().copied().filter(|&o| doc.is_option_selected(o)).collect();
            (chosen != default_selection(doc, node, &options)).then(|| {
                let picked = options.iter().enumerate().filter(|(_, o)| chosen.contains(o));
                SavedState::Selected(picked.map(|(i, &o)| (i as u32, doc.option_value(o))).collect())
            })
        }
        "textarea" => {
            let value = doc.control_value(node).filter(|_| doc.control_value_is_dirty(node))?;
            let lines = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
            (lines(value) != lines(&doc.text_content(node))).then(|| SavedState::Text(value.to_string()))
        }
        _ => {
            if value_mode(kind) != ValueMode::Value || !doc.control_value_is_dirty(node) { return None; }
            let attr = |name: &str| doc.attr(node, name).map(str::to_string);
            let value = sanitize(kind, doc.control_value(node).unwrap_or(""), &attr);
            let default = sanitize(kind, doc.attr(node, "value").unwrap_or(""), &attr);
            (value != default).then_some(SavedState::Text(value))
        }
    }
}

impl Page {
    /// What the document's controls hold that its markup does not.
    pub fn form_state(&self) -> Vec<SavedControl> {
        let all = candidates(&self.doc);
        let mut counts: HashMap<&Key, u32> = HashMap::new();
        let numbered: Vec<u32> = all.iter().map(|(_, key)| {
            let n = counts.entry(key).or_insert(0);
            *n += 1;
            *n - 1
        }).collect();
        let saved = all.iter().zip(numbered).filter_map(|((node, key), index)| {
            let state = changed_state(&self.doc, *node, &key.2)?;
            let (form, name, kind, value) = key.clone();
            Some(SavedControl { form, name, kind, value, index, count: counts[key], state })
        }).collect();
        bounded_form_state(saved)
    }

    /// Put saved state back into the controls that are still there as they
    /// were and still as the markup gives them. No events fire. True when a
    /// control changed.
    pub fn restore_form_state(&mut self, saved: &[SavedControl]) -> bool {
        let mut alike: HashMap<Key, Vec<NodeId>> = HashMap::new();
        for (node, key) in candidates(&self.doc) {
            alike.entry(key).or_default().push(node);
        }
        // Which controls the page has changed is settled before the first
        // one is restored (a radio button unchecks the others).
        let targets: Vec<(NodeId, &SavedControl)> = saved.iter().filter_map(|c| {
            let nodes = alike.get(&(c.form.clone(), c.name.clone(), c.kind.clone(), c.value.clone()))?;
            let node = *nodes.get(c.index as usize).filter(|_| nodes.len() == c.count as usize)?;
            changed_state(&self.doc, node, &c.kind).is_none().then_some((node, c))
        }).collect();
        let before = self.doc.control_epoch();
        for (node, control) in targets {
            match &control.state {
                SavedState::Text(value) if !matches!(control.kind.as_str(), "checkbox" | "radio" | "select-one" | "select-multiple") => {
                    let value = match control.kind.as_str() {
                        "textarea" | "color" => value.clone(),
                        kind => {
                            let attr = |name: &str| self.doc.attr(node, name).map(str::to_string);
                            sanitize(kind, value, &attr)
                        }
                    };
                    self.doc.set_control_value(node, Some(&value));
                }
                SavedState::Checked(true) if self.control_kind(node) == ControlKind::Radio => self.toggle_control(node),
                SavedState::Checked(checked) if matches!(control.kind.as_str(), "checkbox" | "radio") => {
                    self.doc.set_checked(node, Some(*checked));
                }
                SavedState::Selected(picked) => {
                    let options = self.doc.select_options(node);
                    let found: Vec<usize> = picked.iter().filter_map(|(at, value)| {
                        let is = |i: &usize| options.get(*i).is_some_and(|&o| self.doc.option_value(o) == *value);
                        Some(*at as usize).filter(is).or_else(|| (0..options.len()).find(is))
                    }).collect();
                    if found.len() != picked.len() { continue; }
                    if control.kind == "select-multiple" {
                        for (i, &option) in options.iter().enumerate() {
                            self.doc.set_option_selected(option, found.contains(&i));
                        }
                    } else if control.kind == "select-one" {
                        self.doc.set_select_index(node, found.first().copied());
                    }
                }
                _ => {}
            }
        }
        self.doc.control_epoch() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Viewport};
    use rabbithole_net::Url;

    const FORM: &str = "<form id=f action=/send>\
        <input id=text name=text value=old><input id=search type=search name=q><input id=number type=number name=n>\
        <input id=date type=date name=d><input id=range type=range name=r><input id=color type=color name=c>\
        <textarea id=area name=a>\nfirst</textarea>\
        <input id=box type=checkbox name=box><input id=on type=checkbox name=on checked>\
        <input id=r1 type=radio name=pick value=1 checked><input id=r2 type=radio name=pick value=2>\
        <select id=one name=one><option>a<option>b<option>c</select>\
        <select id=many name=many multiple><option selected>x<option>y<option>z</select>\
        <input id=pw type=password name=pw><input id=shown type=password name=shown>\
        <input id=hid type=hidden name=hid><input id=file type=file name=file>\
        <input id=off name=off autocomplete=OFF><input id=np name=np autocomplete=new-password>\
        </form><form autocomplete=off><input id=formoff name=formoff></form>\
        <input id=loose name=loose><div id=host></div><input id=still name=still>";

    fn page(html: &str) -> (Engine, Page) {
        let mut engine = Engine::new();
        let page = engine.load_html(html, Url::parse("https://example.com/").unwrap(), Viewport { width: 800.0, height: 600.0 });
        (engine, page)
    }

    fn id(page: &Page, id: &str) -> NodeId {
        page.doc.descendants(Document::ROOT).find(|&n| page.doc.attr(n, "id") == Some(id)).unwrap()
    }

    fn set(page: &mut Page, name: &str, value: &str) {
        let n = id(page, name);
        page.doc.set_control_value(n, Some(value));
    }

    fn fill(page: &mut Page) {
        for (name, value) in [("text", "typed"), ("search", "find"), ("number", "42"), ("date", "2020-01-02"),
            ("range", "77"), ("color", "#ff0000"), ("area", "first\nsecond"), ("pw", "secret"), ("shown", "secret2"),
            ("off", "no"), ("np", "no"), ("formoff", "no"), ("loose", "free"), ("hid", "no")] {
            set(page, name, value);
        }
        let shown = id(page, "shown");
        page.doc.set_attr(shown, "type", Some("text"));
        for name in ["box", "on", "r2"] {
            let n = id(page, name);
            page.toggle_control(n);
        }
        let one = id(page, "one");
        page.select_option(one, 2);
        let many = id(page, "many");
        page.select_option(many, 0);
        page.select_option(many, 1);
        page.select_option(many, 2);
    }

    #[test]
    fn saved_form_state_covers_every_control_and_no_excluded_one() {
        let (_, mut first) = page(FORM);
        assert!(first.form_state().is_empty());
        fill(&mut first);
        let saved = first.form_state();
        let names: Vec<&str> = saved.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["text", "q", "n", "d", "r", "c", "a", "box", "on", "pick", "pick", "one", "many", "loose"]);
        assert!(!format!("{saved:?}").contains("typed"));

        let (_, mut second) = page(FORM);
        let shown = id(&second, "shown");
        assert!(second.restore_form_state(&saved));
        assert!(second.form_state() == saved);
        let value = |p: &Page, name: &str| p.doc.control_value(id(p, name)).unwrap_or("").to_string();
        for (name, expected) in [("text", "typed"), ("search", "find"), ("number", "42"), ("date", "2020-01-02"),
            ("range", "77"), ("color", "#ff0000"), ("area", "first\nsecond"), ("loose", "free")] {
            assert_eq!(value(&second, name), expected, "{name}");
        }
        assert!(second.doc.is_checked(id(&second, "box")) && second.doc.is_checked(id(&second, "r2")));
        assert!(!second.doc.is_checked(id(&second, "on")) && !second.doc.is_checked(id(&second, "r1")));
        let one = id(&second, "one");
        assert_eq!(second.select_options(one).iter().map(|o| o.2).collect::<Vec<_>>(), [false, false, true]);
        let many = id(&second, "many");
        assert_eq!(second.select_options(many).iter().map(|o| o.2).collect::<Vec<_>>(), [false, true, true]);
        for name in ["pw", "off", "np", "formoff", "hid"] {
            assert_eq!(value(&second, name), "", "{name}");
        }
        assert!(!second.doc.control_value_is_dirty(shown));
    }

    #[test]
    fn saved_form_state_is_back_after_load_and_before_pageshow_without_events() {
        let engine = Engine::new();
        let html = "<input id=a name=q><script>window.log=[];\
            const seen=at=>log.push(at+'='+document.getElementById('a').value);\
            for (const e of ['input','change']) addEventListener(e,()=>log.push(e),true);\
            document.addEventListener('DOMContentLoaded',()=>seen('parsed'));\
            addEventListener('load',()=>seen('load'));\
            addEventListener('pageshow',()=>{seen('pageshow');console.log(log.join(' '))})</script>";
        let loaded = engine.loader.load_html(html, Url::parse("https://example.com/").unwrap(), Viewport { width: 800.0, height: 600.0 });
        let mut page = engine.build_page_unscripted(loaded, Viewport { width: 800.0, height: 600.0 });
        page.script.form_restore = vec![SavedControl {
            form: String::new(), name: "q".into(), kind: "text".into(), value: String::new(), index: 0, count: 1,
            state: SavedState::Text("back".into()),
        }];
        engine.start_page_load_scripts(&mut page);
        while !engine.continue_page_load(&mut page, None) {}
        assert!(page.script.form_restored);
        let lines: Vec<String> = page.take_console().into_iter().map(|l| l.1).collect();
        assert_eq!(lines, ["parsed= load= pageshow=back"]);
    }

    #[test]
    fn a_changed_page_gets_no_value_in_another_field() {
        let (_, mut first) = page("<input id=a name=q><input name=q><input id=t name=t><select id=s name=s><option>1<option>2</select>");
        set(&mut first, "a", "mine");
        set(&mut first, "t", "text");
        let s = id(&first, "s");
        first.select_option(s, 1);
        let saved = first.form_state();
        // One field more of the name, another type, an option that is gone.
        let (_, mut second) = page("<input name=q><input id=a name=q><input name=q><input id=t name=t type=email><select id=s name=s><option>1<option>3</select>");
        assert!(!second.restore_form_state(&saved));
        assert!(second.form_state().is_empty());
        // What the page's script has changed is left alone.
        let (_, mut third) = page("<input id=a name=q><input name=q><input id=t name=t><select id=s name=s><option>1<option>2</select>");
        set(&mut third, "t", "by script");
        assert!(third.restore_form_state(&saved));
        assert_eq!(third.doc.control_value(id(&third, "t")), Some("by script"));
        assert_eq!(third.doc.control_value(id(&third, "a")), Some("mine"));
    }

    #[test]
    fn saved_form_state_is_bounded_without_cutting_values() {
        let control = |value: usize| SavedControl {
            form: String::new(), name: "n".into(), kind: "text".into(), value: String::new(), index: 0, count: 1,
            state: SavedState::Text("v".repeat(value)),
        };
        assert_eq!(bounded_form_state(vec![control(1); 300]).len(), MAX_SAVED_CONTROLS);
        let kept = bounded_form_state(vec![control(MAX_SAVED_VALUE + 1), control(MAX_SAVED_VALUE)]);
        assert!(kept == [control(MAX_SAVED_VALUE)]);
        assert_eq!(bounded_form_state(vec![control(MAX_SAVED_VALUE); 5]).len(), 3);
    }
}
