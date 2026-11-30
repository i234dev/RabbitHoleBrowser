//! Reader and serializer for html5lib tree-construction `.dat` files,
//! shared by the parser runner (`crates/html/tests/html5lib.rs`) and the
//! scripted runner (`crates/engine/tests/html5lib_scripted.rs`).
#![allow(dead_code)]

use rabbithole_dom::{Document, Namespace, NodeData, NodeId};

pub struct Case {
    pub data: String,
    pub document: String,
    pub fragment: Option<String>,
    pub script_off: bool,
}

/// Mirrors the `.dat` reader in the WPT runner (`resources/test.js`).
pub fn parse_dat(text: &str) -> Vec<Case> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut cases = Vec::new();
    let mut data: Option<Vec<(String, String)>> = None;
    let mut key: Option<String> = None;
    let finish = |d: Vec<(String, String)>, cases: &mut Vec<Case>| {
        let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| v.strip_suffix('\n').unwrap_or(v).to_string());
        cases.push(Case {
            data: get("data").unwrap_or_default(),
            document: get("document").unwrap_or_default(),
            fragment: get("document-fragment"),
            script_off: d.iter().any(|(n, _)| n == "script-off"),
        });
    };
    for (i, l) in lines.iter().enumerate() {
        let line = if i == lines.len() - 1 { l.to_string() } else { format!("{l}\n") };
        let heading = line.strip_prefix('#').map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
        if let Some(h) = heading {
            if let Some(d) = data.as_mut() {
                if h == "description" || (h == "data" && key.as_deref() != Some("description")) {
                    if let Some(k) = &key {
                        if let Some(e) = d.iter_mut().find(|(n, _)| n == k) {
                            e.1.pop();
                        }
                    }
                    finish(data.take().unwrap(), &mut cases);
                }
            }
            data.get_or_insert_with(Vec::new).push((h.clone(), String::new()));
            key = Some(h);
        } else if let (Some(d), Some(k)) = (data.as_mut(), &key) {
            if let Some(e) = d.iter_mut().find(|(n, _)| n == k) {
                e.1.push_str(&line);
            }
        }
    }
    if let Some(d) = data {
        finish(d, &mut cases);
    }
    cases
}

pub fn prefix(ns: &Namespace) -> &'static str {
    match ns {
        Namespace::Svg => "svg",
        Namespace::MathMl => "math",
        _ => "",
    }
}

pub fn serialize(doc: &Document, root: NodeId) -> String {
    let mut lines = Vec::new();
    fn walk(doc: &Document, n: NodeId, depth: usize, lines: &mut Vec<String>) {
        let pad = if depth > 0 { " ".repeat(2 * depth - 1) } else { String::new() };
        let inner = " ".repeat(2 * depth + 1);
        match &doc.node(n).data {
            NodeData::Doctype(d) => {
                if d.name.is_empty() && d.public_id.is_empty() && d.system_id.is_empty() {
                    lines.push(format!("|{pad}<!DOCTYPE >"));
                } else if !d.public_id.is_empty() || !d.system_id.is_empty() {
                    lines.push(format!("|{pad}<!DOCTYPE {} \"{}\" \"{}\">", d.name, d.public_id, d.system_id));
                } else {
                    lines.push(format!("|{pad}<!DOCTYPE {}>", d.name));
                }
            }
            NodeData::Comment(c) => match doc.pi_target(n) {
                Some(t) => lines.push(format!("|{pad}<?{t} {c}?>")),
                None => lines.push(format!("|{pad}<!-- {c} -->")),
            },
            NodeData::Text(t) => lines.push(format!("|{pad}\"{t}\"")),
            NodeData::Element(e) => {
                let tag = match e.ns {
                    Namespace::Html => e.tag.clone(),
                    _ => format!("{} {}", prefix(&e.ns), e.tag),
                };
                lines.push(format!("|{pad}<{tag}>"));
                let mut attrs: Vec<(String, String)> = e
                    .attrs
                    .iter()
                    .map(|(k, v)| {
                        let name = match doc.attr_namespace(n, k) {
                            Some("http://www.w3.org/1999/xlink") => format!("xlink {}", k.split_once(':').map(|x| x.1).unwrap_or(k)),
                            Some("http://www.w3.org/XML/1998/namespace") => format!("xml {}", k.split_once(':').map(|x| x.1).unwrap_or(k)),
                            Some("http://www.w3.org/2000/xmlns/") => format!("xmlns {}", k.split_once(':').map(|x| x.1).unwrap_or(k)),
                            _ => k.clone(),
                        };
                        (name, v.clone())
                    })
                    .collect();
                attrs.sort();
                for (k, v) in attrs {
                    lines.push(format!("|{inner}{k}=\"{v}\""));
                }
                if e.ns == Namespace::Html && e.tag == "template" {
                    lines.push(format!("|{inner}content"));
                    if let Some(c) = doc.template_content_fragment(n) {
                        for k in doc.children(c) {
                            walk(doc, k, depth + 2, lines);
                        }
                    } else if let Some(rabbithole_dom::TemplateEndpoint::Remote(contents)) = doc.template_content_endpoint(n) {
                        let location = contents.location();
                        doc.associated_template_document().unwrap().read(|inert| {
                            assert!(location.document.is_for_live_points(inert));
                            for k in inert.children(location.node) {
                                walk(inert, k, depth + 2, lines);
                            }
                        });
                    }
                }
            }
            NodeData::Document => {}
        }
        for k in doc.children(n) {
            walk(doc, k, depth + 1, lines);
        }
    }

    for k in doc.children(root) {
        walk(doc, k, 1, &mut lines);
    }
    lines.join("\n")
}
