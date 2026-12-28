//! HTML forms: the form data set, submission requests (GET/POST,
//! urlencoded/multipart) and control state stored in the DOM.

use crate::{Engine, Modifiers, Page, ScriptOutcome};
use rabbithole_dom::{Document, Namespace, NodeId};
use rabbithole_net::{Body, Request};

/// A file chosen for an `<input type=file>` (kept outside the DOM).
#[derive(Debug, Clone)]
pub struct ChosenFile {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// Nearest ancestor `<form>` of a control (or the form referenced by its
/// `form` attribute).
pub fn form_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.form_owner(node)
}

/// Is this element a form control whose value is submitted?
pub fn is_control(doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some("input" | "select" | "textarea" | "button"))
}

/// Is this element something the user can type into / toggle / click?
pub fn is_interactive(doc: &Document, node: NodeId) -> bool {
    match doc.tag(node) {
        Some("input") => {
            let t = doc.attr(node, "type").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
            t != "hidden"
        }
        Some("textarea" | "select" | "button") => true,
        _ => false,
    }
}

/// Control kinds relevant to interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Text,
    Password,
    Checkbox,
    Radio,
    Submit,
    Reset,
    Button,
    File,
    Select,
    TextArea,
    Hidden,
    Other,
}

pub fn control_kind(doc: &Document, node: NodeId) -> ControlKind {
    match doc.tag(node) {
        Some("textarea") => ControlKind::TextArea,
        Some("select") => ControlKind::Select,
        Some("button") => match doc.attr(node, "type").map(|t| t.to_ascii_lowercase()).as_deref() {
            Some("button") => ControlKind::Button,
            Some("reset") => ControlKind::Reset,
            _ => ControlKind::Submit,
        },
        Some("input") => {
            let t = doc.attr(node, "type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_else(|| "text".into());
            match t.as_str() {
                "checkbox" => ControlKind::Checkbox,
                "radio" => ControlKind::Radio,
                "submit" | "image" => ControlKind::Submit,
                "reset" => ControlKind::Reset,
                "button" => ControlKind::Button,
                "file" => ControlKind::File,
                "hidden" => ControlKind::Hidden,
                "password" => ControlKind::Password,
                "text" | "search" | "email" | "url" | "tel" | "number" | "date" | "time" | "datetime-local" | "month" | "week"
                | "color" | "range" | "" => ControlKind::Text,
                _ => ControlKind::Other,
            }
        }
        _ => ControlKind::Other,
    }
}

fn is_disabled(doc: &Document, node: NodeId) -> bool {
    doc.form_control_disabled(node)
}

fn blocks_implicit_submission(doc: &Document, node: NodeId) -> bool {
    doc.is_element(node, "input") && !matches!(
        doc.attr(node, "type").map(str::to_ascii_lowercase).as_deref(),
        Some("hidden" | "checkbox" | "radio" | "file" | "range" | "color" | "button" | "reset" | "submit" | "image")
    )
}

impl Engine {
    /// Activate a focused button on Enter after the keydown default is allowed.
    pub fn button_enter_default(&self, page: &mut Page, node: NodeId, modifiers: Modifiers) -> Option<ScriptOutcome> {
        let is_button = page.doc.element(node).is_some_and(|e| e.ns == Namespace::Html && e.tag == "button");
        if !is_button && !page.doc.is_submit_button(node) {
            return None;
        }
        if !page.doc.is_connected(node) || page.doc.is_inert(node) || page.doc.form_control_disabled(node) {
            return Some(ScriptOutcome::default());
        }
        Some(self.click_element(page, node, None, modifiers).1)
    }

    /// Enter in a text field clicks the first owned submit button. In its
    /// absence the form submits only when it has at most one text field.
    pub fn implicit_form_submit(&self, page: &mut Page, control: NodeId) -> ScriptOutcome {
        if !blocks_implicit_submission(&page.doc, control) {
            return ScriptOutcome::default();
        }
        let Some(form) = page.form_of(control) else { return ScriptOutcome::default() };
        if let Some(button) = page.default_submitter(form) {
            if page.doc.form_control_disabled(button) {
                return ScriptOutcome::default();
            }
            return self.click_element(page, button, None, Default::default()).1;
        }
        if page.doc.form_controls(form).filter(|&node| blocks_implicit_submission(&page.doc, node)).take(2).count() > 1 {
            return ScriptOutcome::default();
        }
        self.submit_form_from_user(page, form, None)
    }
}

/// Value of a `<select>`: selected options (respecting `multiple`).
fn select_values(doc: &Document, select: NodeId) -> Vec<String> {
    doc.select_options(select).into_iter()
        .filter(|&o| doc.is_option_selected(o) && !doc.option_disabled(o))
        .map(|o| doc.option_value(o))
        .collect()
}

/// Build the form data set (HTML §4.10.21.4) as (name, value) pairs plus
/// files. `submitter` contributes its name/value when it has one.
pub fn form_data_set(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    files: &dyn Fn(NodeId) -> Vec<ChosenFile>,
) -> (Vec<(String, String)>, Vec<(String, String, String, Vec<u8>)>) {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut file_parts = Vec::new();
    for n in doc.form_controls(form).filter(|&n| is_control(doc, n)) {
        if is_disabled(doc, n) {
            continue;
        }
        let kind = control_kind(doc, n);
        let name = doc.attr(n, "name").unwrap_or("").to_string();
        match kind {
            ControlKind::Submit | ControlKind::Button | ControlKind::Reset => {
                if Some(n) == submitter {
                    if doc.is_image_submit_button(n) {
                        let prefix = if name.is_empty() { String::new() } else { format!("{name}.") };
                        let (x, y) = doc.image_submit_coordinates(n);
                        fields.push((format!("{prefix}x"), x.to_string()));
                        fields.push((format!("{prefix}y"), y.to_string()));
                    } else if !name.is_empty() {
                        fields.push((name, doc.attr(n, "value").unwrap_or("").to_string()));
                    }
                }
            }
            ControlKind::Checkbox | ControlKind::Radio => {
                if name.is_empty() || !doc.is_checked(n) {
                    continue;
                }
                fields.push((name, doc.attr(n, "value").unwrap_or("on").to_string()));
            }
            ControlKind::Select => {
                if name.is_empty() {
                    continue;
                }
                for v in select_values(doc, n) {
                    fields.push((name.clone(), v));
                }
            }
            ControlKind::TextArea => {
                if name.is_empty() {
                    continue;
                }
                // The DOM `value` attribute (set when the user types) wins
                // over the initial text content.
                let value = doc.control_value(n).map(|v| v.to_string()).unwrap_or_else(|| doc.text_content(n));
                fields.push((name, value.replace('\n', "\r\n")));
            }
            ControlKind::File => {
                if name.is_empty() {
                    continue;
                }
                let chosen = files(n);
                if chosen.is_empty() {
                    file_parts.push((name, String::new(), "application/octet-stream".into(), Vec::new()));
                } else {
                    for f in chosen {
                        file_parts.push((name.clone(), f.name, f.mime, f.data));
                    }
                }
            }
            ControlKind::Hidden | ControlKind::Text | ControlKind::Password | ControlKind::Other => {
                if name.is_empty() {
                    continue;
                }
                let mut value = doc.control_value(n).unwrap_or("").to_string();
                if name == "_charset_" && kind == ControlKind::Hidden && value.is_empty() {
                    value = "UTF-8".into();
                }
                fields.push((name, value));
            }
        }
    }
    (fields, file_parts)
}

/// Build the HTTP request for submitting `form` (HTML §4.10.21.3).
pub fn submission_request(page: &Page, form: NodeId, submitter: Option<NodeId>, files: &dyn Fn(NodeId) -> Vec<ChosenFile>) -> Option<Request> {
    submit_request_with_entries(page, form, submitter, files, None)
}

pub(crate) fn submit_request_with_entries(
    page: &Page,
    form: NodeId,
    submitter: Option<NodeId>,
    files: &dyn Fn(NodeId) -> Vec<ChosenFile>,
    entries: Option<&[(String, rabbithole_script::FormSubmissionValue)]>,
) -> Option<Request> {
    let mut request = unchecked_request(page, form, submitter, files, entries)?;
    let policies = crate::page_csp(page);
    if rabbithole_net::csp::check_url(&policies, "form-action", &request.url, false).iter().any(|v| !v.report_only) {
        return None;
    }
    request.form_action = rabbithole_net::csp::FormAction::new(&policies, page.frame_id, &request.url);
    Some(request)
}

/// The submission's request, before `form-action` has its say.
pub(crate) fn unchecked_request(
    page: &Page,
    form: NodeId,
    submitter: Option<NodeId>,
    files: &dyn Fn(NodeId) -> Vec<ChosenFile>,
    entries: Option<&[(String, rabbithole_script::FormSubmissionValue)]>,
) -> Option<Request> {
    use rabbithole_net::fetch::form_line_endings;
    use rabbithole_script::FormSubmissionValue;
    if page.frame_forms_disabled { return None; }
    let doc = &page.doc;
    if !doc.is_connected(form) || doc.submission_uses_dialog(form, submitter) {
        return None;
    }
    let attr = |name: &str| -> Option<String> {
        // Submitter attributes (formaction, formmethod, formenctype) override.
        submitter
            .and_then(|s| doc.attr(s, &format!("form{name}")).map(|v| v.to_string()))
            .or_else(|| doc.attr(form, name).map(|v| v.to_string()))
    };
    let action = attr("action").unwrap_or_default();
    let mut url = if action.trim().is_empty() { page.url.clone() } else { page.resolve(&action)? };
    let method = attr("method").map(|m| m.to_ascii_lowercase()).unwrap_or_else(|| "get".into());
    let enctype = attr("enctype").map(|e| e.trim().to_ascii_lowercase()).unwrap_or_default();
    let (fields, file_parts) = if let Some(entries) = entries {
        let fields = entries.iter().map(|(name, value)| {
            let value = match value {
                FormSubmissionValue::Text(text) => text,
                FormSubmissionValue::File { filename, .. } => filename,
            };
            (form_line_endings(name), form_line_endings(value))
        }).collect();
        (fields, Vec::new())
    } else {
        form_data_set(doc, form, submitter, files)
    };

    // The form's encoding: accept-charset, else the document's.
    use rabbithole_net::encoding::{percent_encode_after_encoding, Encoding};
    use rabbithole_net::url::{in_set, EncodeSet};
    let enc = doc
        .attr(form, "accept-charset")
        .and_then(|v| v.split_ascii_whitespace().find_map(Encoding::for_label))
        .or_else(|| Encoding::for_label(&doc.character_set))
        .unwrap_or(Encoding::UTF_8)
        .output_encoding();
    let urlencode = |s: &str| percent_encode_after_encoding(enc, s, |b| in_set(EncodeSet::FormUrlencoded, b), true);
    // Outside multipart/form-data, newlines in names and values are
    // normalized to CRLF and files are submitted as their names.
    let (fields, file_parts) = if enctype != "multipart/form-data" {
        let fields: Vec<(String, String)> = fields.into_iter().map(|(k, v)| (form_line_endings(&k), form_line_endings(&v))).collect();
        (fields, file_parts)
    } else {
        (fields, file_parts)
    };
    let (fields, file_parts) = if enctype != "multipart/form-data" && !file_parts.is_empty() {
        let mut fields = fields;
        fields.extend(file_parts.iter().map(|(name, filename, _, _)| (name.clone(), filename.clone())));
        (fields, Vec::new())
    } else {
        (fields, file_parts)
    };
    let req = match method.as_str() {
        "post" if url.is_http() => {
            let body = if let Some(entries) = entries.filter(|_| enctype == "multipart/form-data") {
                use rabbithole_net::fetch::MultipartValue;
                Body::multipart_entries(entries.iter().map(|(name, value)| {
                    let value = match value {
                        FormSubmissionValue::Text(text) => MultipartValue::Text(text),
                        FormSubmissionValue::File { filename, mime, bytes } => MultipartValue::File { filename, mime, bytes },
                    };
                    (name.as_str(), value)
                }))
            } else if enctype == "multipart/form-data" || !file_parts.is_empty() {
                Body::multipart(&fields, &file_parts)
            } else if enctype == "text/plain" {
                let text = fields.iter().map(|(k, v)| format!("{k}={v}\r\n")).collect::<String>();
                Body { content_type: "text/plain".into(), data: enc.encode_html(&text) }
            } else {
                let data = fields.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&");
                Body { content_type: "application/x-www-form-urlencoded".into(), data: data.into_bytes() }
            };
            Request::post(url, body)
        }
        _ => {
            // GET: replace the query with the urlencoded data set, in the
            // form's encoding (accept-charset, else the document's).
            let query = fields.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&");
            url.query = Some(query);
            // (What an `intent:` address asks for is in its fragment.)
            if url.scheme != "intent" { url.fragment = None; }
            Request::get(url)
        }
    };
    let mut req = req.with_referer(page.navigation_source_url()).from_client(page.client()).with_user_activation(page.user_activation_active());
    // The document's referrer policy; `rel=noreferrer` on the form wins.
    let noreferrer = doc.attr(form, "rel").is_some_and(|r| r.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("noreferrer")));
    req.referrer_policy = if noreferrer { rabbithole_net::ReferrerPolicy::NoReferrer } else { page.referrer_policy };
    Some(req)
}

/// Mutations of control state, stored in the DOM so layout, selectors
/// (`:checked`) and submission all see them.
impl Page {
    pub fn form_of(&self, node: NodeId) -> Option<NodeId> {
        form_of(&self.doc, node)
    }

    /// The interactive control at or above `node`.
    pub fn control_of(&self, node: NodeId) -> Option<NodeId> {
        self.doc.ancestor_or_self(node, |n| is_interactive(&self.doc, n))
    }

    pub fn control_kind(&self, node: NodeId) -> ControlKind {
        control_kind(&self.doc, node)
    }

    /// Current text of a text-like control.
    pub fn control_text(&self, node: NodeId) -> String {
        match control_kind(&self.doc, node) {
            ControlKind::Select => self.doc.select_options(node).into_iter().find(|&o| self.doc.is_option_selected(o))
                .map(|o| self.doc.option_value(o)).unwrap_or_default(),
            ControlKind::TextArea => self.doc.control_value(node).map(|v| v.to_string()).unwrap_or_else(|| self.doc.text_content(node)),
            _ => self.doc.control_value(node).unwrap_or("").to_string(),
        }
    }

    /// Set the text of a text-like control (its dirty value; the `value`
    /// attribute stays the default value).
    pub fn set_control_text(&mut self, node: NodeId, text: &str) {
        self.doc.set_control_value(node, Some(text));
    }

    /// Toggle a checkbox, or select a radio button (unchecking its group).
    pub fn toggle_control(&mut self, node: NodeId) {
        match control_kind(&self.doc, node) {
            ControlKind::Checkbox => {
                let checked = self.doc.is_checked(node);
                self.doc.set_checked(node, Some(!checked));
            }
            ControlKind::Radio => {
                let name = self.doc.attr(node, "name").map(|s| s.to_string());
                let form = form_of(&self.doc, node);
                if let Some(name) = name {
                    let group: Vec<NodeId> = self
                        .doc
                        .descendants(form.unwrap_or(Document::ROOT))
                        .filter(|&n| n != node && control_kind(&self.doc, n) == ControlKind::Radio && self.doc.attr(n, "name") == Some(name.as_str()))
                        .collect();
                    for g in group {
                        self.doc.set_checked(g, Some(false));
                    }
                }
                self.doc.set_checked(node, Some(true));
            }
            _ => {}
        }
    }

    /// Options of a `<select>` as (label, value, selected, disabled).
    pub fn select_options(&self, select: NodeId) -> Vec<(String, String, bool, bool)> {
        self.doc
            .select_options(select)
            .into_iter()
            .map(|n| {
                let label = self.doc.attr(n, "label").map(str::to_owned).unwrap_or_else(|| self.doc.option_text(n));
                let value = self.doc.option_value(n);
                (label, value, self.doc.is_option_selected(n), self.doc.option_disabled(n))
            })
            .collect()
    }

    /// Select the option at `index` (single select semantics unless
    /// `multiple`, where it toggles).
    pub fn select_option(&mut self, select: NodeId, index: usize) {
        let options = self.doc.select_options(select);
        let Some(&option) = options.get(index) else { return };
        if self.doc.attr(select, "multiple").is_some() {
            let selected = !self.doc.is_option_selected(option);
            self.doc.set_option_selected(option, selected);
        } else {
            self.doc.set_select_index(select, Some(index));
        }
    }

    /// Reset all controls of a form to their initial state: dirty values
    /// and checkedness are dropped, so the `value` / `checked` attributes
    /// (the defaults) apply again.
    pub fn reset_form(&mut self, form: NodeId) {
        let outputs: Vec<NodeId> = self.doc.form_controls(form).filter(|&n| self.doc.is_element(n, "output")).collect();
        for n in outputs {
            if let Some(default) = self.doc.output_defaults.remove(&n) {
                self.doc.clear_children(n);
                let text = self.doc.create_text(&default);
                self.doc.append_child(n, text);
            }
        }
        let controls: Vec<NodeId> = self.doc.form_controls(form).filter(|&n| is_control(&self.doc, n)).collect();
        for n in controls {
            match control_kind(&self.doc, n) {
                ControlKind::Text | ControlKind::Password | ControlKind::Other | ControlKind::TextArea => self.doc.set_control_value(n, None),
                ControlKind::Checkbox | ControlKind::Radio => self.doc.set_checked(n, None),
                ControlKind::Select => self.doc.reset_select(n),
                _ => {}
            }
        }
    }

    /// The submit button that `Enter` in a text field would trigger: the
    /// form's first submit control.
    pub fn default_submitter(&self, form: NodeId) -> Option<NodeId> {
        self.doc.form_controls(form).find(|&n| self.doc.is_submit_button(n))
    }

    /// Build the submission request for a form that a click of the user submits.
    pub fn submit_request(&self, form: NodeId, submitter: Option<NodeId>, files: &dyn Fn(NodeId) -> Vec<ChosenFile>) -> Option<Request> {
        submission_request(self, form, submitter, files).map(|request| request.with_user_activation(true))
    }

    /// Placeholder text of a control.
    pub fn placeholder(&self, node: NodeId) -> Option<&str> {
        self.doc.attr(node, "placeholder")
    }

    /// `maxlength` of a text control.
    pub fn max_length(&self, node: NodeId) -> Option<usize> {
        self.doc.attr(node, "maxlength").and_then(|m| m.parse().ok())
    }
}

/// Set (`Some`) or remove (`None`) an attribute.
pub fn set_attr(doc: &mut Document, node: NodeId, name: &str, value: Option<&str>) {
    // Through the DOM API so the change is recorded for incremental restyle.
    doc.set_attr(node, name, value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_set_and_requests() {
        let html = r#"<form action="/search" method="get"><input name="q" value="rabbits"><input type="checkbox" name="safe" checked><input type="checkbox" name="off"><input type="radio" name="r" value="a"><input type="radio" name="r" value="b" checked><select name="s"><option>one</option><option value="2" selected>two</option></select><textarea name="t">hello
world</textarea><input type="hidden" name="h" value="1"><button name="go" value="now">Go</button><input type="submit" name="other" value="x" disabled></form>"#;
        let doc = rabbithole_html::parse(html);
        let form = doc.find_element("form").unwrap();
        let button = doc.find_element("button").unwrap();
        let (fields, files) = form_data_set(&doc, form, Some(button), &|_| Vec::new());
        assert!(files.is_empty());
        let pairs: Vec<(String, String)> = fields;
        assert_eq!(
            pairs,
            vec![
                ("q".to_string(), "rabbits".to_string()),
                ("safe".into(), "on".into()),
                ("r".into(), "b".into()),
                ("s".into(), "2".into()),
                ("t".into(), "hello\r\nworld".into()),
                ("h".into(), "1".into()),
                ("go".into(), "now".into()),
            ]
        );
        let body = Body::form(&pairs);
        assert_eq!(String::from_utf8(body.data).unwrap(), "q=rabbits&safe=on&r=b&s=2&t=hello%0D%0Aworld&h=1&go=now");
    }
}
