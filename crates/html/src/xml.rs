//! A namespace-aware XML parser for XML documents (`application/xml`,
//! XHTML, SVG documents, `DOMParser` with XML types). Well-formedness
//! errors produce a document whose root is a `parsererror` element, as
//! browsers do.

use rabbithole_dom::{DoctypeData, Document, Namespace, NodeData, NodeId};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    pos: usize,
    doc: Document,
    /// Namespace scopes: (prefix, uri) declarations per open element.
    scopes: Vec<Vec<(String, String)>>,
    /// Where an XML declaration may appear (after a byte order mark).
    decl_pos: usize,
    /// General entities declared in the internal DTD subset.
    entities: std::collections::HashMap<String, String>,
    /// The DOCTYPE names an XHTML / MathML DTD: HTML named character
    /// references are defined (HTML "XML parser" entity DTD).
    html_entities: bool,
}

/// Is `s` a QName (`NCName` or `NCName:NCName`)?
fn is_qname(s: &str) -> bool {
    let ncname = |p: &str| !p.is_empty() && !p.contains(':') && p.chars().next().map(|c| is_name_start(c) && c != ':').unwrap_or(false);
    match s.split_once(':') {
        Some((p, l)) => ncname(p) && ncname(l),
        None => ncname(s),
    }
}

/// Public identifiers of the DTDs for which the HTML parser spec's XML
/// parser uses the XHTML entity set.
const XHTML_DTDS: &[&str] = &[
    "-//W3C//DTD XHTML 1.0 Transitional//EN",
    "-//W3C//DTD XHTML 1.1//EN",
    "-//W3C//DTD XHTML 1.0 Strict//EN",
    "-//W3C//DTD XHTML 1.0 Frameset//EN",
    "-//W3C//DTD XHTML Basic 1.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0 plus SVG 1.1//EN",
    "-//W3C//DTD MathML 2.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.0//EN",
];

type R<T> = Result<T, String>;

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == ':' || (c as u32) >= 0xC0
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.' || c as u32 == 0xB7
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn starts(&self, t: &str) -> bool {
        self.s[self.pos..].starts_with(t.as_bytes())
    }

    fn err<T>(&self, msg: &str) -> R<T> {
        let line = self.src[..self.pos.min(self.src.len())].matches('\n').count() + 1;
        Err(format!("error on line {line}: {msg}"))
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn name(&mut self) -> R<String> {
        let rest = &self.src[self.pos..];
        let mut end = 0;
        for (i, c) in rest.char_indices() {
            let ok = if i == 0 { is_name_start(c) } else { is_name_char(c) };
            if !ok {
                break;
            }
            end = i + c.len_utf8();
        }
        if end == 0 {
            return self.err("expected a name");
        }
        self.pos += end;
        Ok(rest[..end].to_string())
    }

    fn expect(&mut self, t: &str) -> R<()> {
        if self.starts(t) {
            self.pos += t.len();
            Ok(())
        } else {
            self.err(&format!("expected '{t}'"))
        }
    }

    /// Text with entity and character references expanded.
    fn decode(&self, raw: &str) -> R<String> {
        if !raw.contains('&') {
            return Ok(raw.to_string());
        }
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let Some(j) = after.find(';') else { return self.err("unterminated entity reference") };
            let ent = &after[..j];
            let c = match ent {
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "amp" => "&".to_string(),
                "apos" => "'".to_string(),
                "quot" => "\"".to_string(),
                _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string()).ok_or("bad character reference".to_string())?,
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string()).ok_or("bad character reference".to_string())?,
                _ => match self.entities.get(ent) {
                    Some(v) => v.clone(),
                    // XHTML documents with an XHTML DTD use HTML named references.
                    None => match crate::entities::lookup(ent).filter(|_| self.html_entities) {
                        Some(v) => v.to_string(),
                        None => return self.err(&format!("undefined entity '{ent}'")),
                    },
                },
            };
            out.push_str(&c);
            rest = &after[j + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn lookup_ns(&self, prefix: &str) -> Option<String> {
        if prefix == "xml" {
            return Some(XML_NS.into());
        }
        if prefix == "xmlns" {
            return Some(XMLNS_NS.into());
        }
        for scope in self.scopes.iter().rev() {
            for (p, u) in scope.iter().rev() {
                if p == prefix {
                    return if u.is_empty() { None } else { Some(u.clone()) };
                }
            }
        }
        None
    }

    fn append_text(&mut self, parent: NodeId, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.doc.last_child(parent).filter(|&l| !self.doc.is_cdata(l)) {
            if let NodeData::Text(t) = &mut self.doc.node_mut(last).data {
                t.push_str(text);
                return;
            }
        }
        let t = self.doc.create_text(text);
        self.doc.append_child(parent, t);
    }

    fn misc(&mut self, parent: NodeId) -> R<bool> {
        if self.starts("<!--") {
            self.pos += 4;
            let Some(end) = self.src[self.pos..].find("-->") else { return self.err("unterminated comment") };
            let c = self.src[self.pos..self.pos + end].to_string();
            self.pos += end + 3;
            let n = self.doc.create(NodeData::Comment(c));
            self.doc.append_child(parent, n);
            return Ok(true);
        }
        if self.starts("<?") {
            let start = self.pos;
            self.pos += 2;
            let target = self.name()?;
            let Some(end) = self.src[self.pos..].find("?>") else { return self.err("unterminated processing instruction") };
            let raw = &self.src[self.pos..self.pos + end];
            if !raw.is_empty() && !raw.starts_with([' ', '\t', '\n', '\r']) {
                return self.err("expected whitespace after the processing instruction target");
            }
            let data = raw.trim_start_matches([' ', '\t', '\n', '\r']).to_string();
            self.pos += end + 2;
            if target.eq_ignore_ascii_case("xml") {
                // The XML declaration, only at the very start.
                if target != "xml" || start != self.decl_pos {
                    return self.err("misplaced XML declaration");
                }
                return Ok(true);
            }
            if target.contains(':') {
                return self.err("a processing instruction target cannot contain ':'");
            }
            let n = self.doc.create_pi(&target, &data);
            self.doc.append_child(parent, n);
            return Ok(true);
        }
        Ok(false)
    }

    fn doctype(&mut self) -> R<()> {
        self.pos += "<!DOCTYPE".len();
        self.skip_ws();
        let name = self.name()?;
        self.skip_ws();
        let mut public_id = String::new();
        let mut system_id = String::new();
        let quoted = |p: &mut Parser| -> R<String> {
            p.skip_ws();
            let q = p.peek().ok_or("unexpected end")?;
            if q != b'"' && q != b'\'' {
                return p.err("expected a quoted literal");
            }
            p.pos += 1;
            let rest = &p.src[p.pos..];
            let Some(end) = rest.find(q as char) else { return p.err("unterminated literal") };
            let v = rest[..end].to_string();
            p.pos += end + 1;
            Ok(v)
        };
        if self.starts("PUBLIC") {
            self.pos += 6;
            public_id = quoted(self)?;
            // PUBLIC needs both literals.
            system_id = quoted(self)?;
        } else if self.starts("SYSTEM") {
            self.pos += 6;
            system_id = quoted(self)?;
        }
        self.html_entities = XHTML_DTDS.contains(&public_id.as_str());
        self.skip_ws();
        if self.peek() == Some(b'[') {
            // Internal subset: general entity declarations with literal
            // values are kept; everything else is skipped.
            self.pos += 1;
            loop {
                self.skip_ws();
                match self.peek() {
                    None => return self.err("unterminated internal subset"),
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    _ => {}
                }
                if self.starts("<!ENTITY") {
                    self.pos += 8;
                    self.skip_ws();
                    let parameter = self.peek() == Some(b'%');
                    if parameter {
                        self.pos += 1;
                        self.skip_ws();
                    }
                    let name = self.name()?;
                    self.skip_ws();
                    let value = if matches!(self.peek(), Some(b'"' | b'\'')) { Some(quoted(self)?) } else { None };
                    let end = self.src[self.pos..].find('>').ok_or("unterminated entity declaration".to_string())?;
                    self.pos += end + 1;
                    if let (false, Some(v)) = (parameter, value) {
                        let v = self.decode(&v)?;
                        self.entities.entry(name).or_insert(v);
                    }
                } else if self.starts("<!--") {
                    let end = self.src[self.pos..].find("-->").ok_or("unterminated comment".to_string())?;
                    self.pos += end + 3;
                } else if self.starts("<") {
                    // Other declarations / processing instructions, quotes respected.
                    let mut quote: Option<u8> = None;
                    while let Some(b) = self.peek() {
                        self.pos += 1;
                        match (quote, b) {
                            (None, b'"' | b'\'') => quote = Some(b),
                            (Some(q), _) if b == q => quote = None,
                            (None, b'>') => break,
                            _ => {}
                        }
                    }
                } else {
                    // Parameter entity references and the like.
                    self.pos += 1;
                }
            }
            self.skip_ws();
        }
        self.expect(">")?;
        let n = self.doc.create(NodeData::Doctype(DoctypeData { name, public_id, system_id }));
        self.doc.append_child(Document::ROOT, n);
        Ok(())
    }

    fn element(&mut self, parent: NodeId) -> R<()> {
        self.expect("<")?;
        let qname = self.name()?;
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        loop {
            let before = self.pos;
            self.skip_ws();
            match self.peek() {
                Some(b'>') | Some(b'/') => break,
                None => return self.err("unexpected end of input in a start tag"),
                _ => {}
            }
            if self.pos == before {
                return self.err("expected whitespace between attributes");
            }
            let an = self.name()?;
            self.skip_ws();
            self.expect("=")?;
            self.skip_ws();
            let q = self.peek().ok_or("unexpected end")?;
            if q != b'"' && q != b'\'' {
                return self.err("attribute values must be quoted");
            }
            self.pos += 1;
            let rest = &self.src[self.pos..];
            let Some(end) = rest.find(q as char) else { return self.err("unterminated attribute value") };
            let raw = &rest[..end];
            if raw.contains('<') {
                return self.err("'<' in an attribute value");
            }
            let v = self.decode(raw)?.replace(['\t', '\n', '\r'], " ");
            self.pos += end + 1;
            if raw_attrs.iter().any(|(n, _)| *n == an) {
                return self.err(&format!("duplicate attribute '{an}'"));
            }
            raw_attrs.push((an, v));
        }
        // Namespace declarations of this element.
        let mut scope = Vec::new();
        for (n, v) in &raw_attrs {
            if n == "xmlns" {
                scope.push((String::new(), v.clone()));
            } else if let Some(p) = n.strip_prefix("xmlns:") {
                scope.push((p.to_string(), v.clone()));
            }
        }
        self.scopes.push(scope);
        let (prefix, local) = match qname.split_once(':') {
            Some((p, l)) => (Some(p.to_string()), l.to_string()),
            None => (None, qname.clone()),
        };
        let ns_uri = self.lookup_ns(prefix.as_deref().unwrap_or(""));
        if prefix.is_some() && ns_uri.is_none() {
            return self.err(&format!("namespace prefix '{}' is not defined", prefix.unwrap_or_default()));
        }
        let ns = Namespace::from_uri(ns_uri.as_deref());
        // Attribute namespaces: prefixed names resolve through the scopes
        // (unprefixed attributes have no namespace); xmlns declarations
        // are in the XMLNS namespace.
        let mut attr_ns = Vec::new();
        for (n, _) in &raw_attrs {
            if n == "xmlns" || n.starts_with("xmlns:") {
                attr_ns.push((n.clone(), XMLNS_NS.to_string()));
            } else if let Some((p, _)) = n.split_once(':') {
                match self.lookup_ns(p) {
                    Some(u) => attr_ns.push((n.clone(), u)),
                    None => return self.err(&format!("namespace prefix '{p}' is not defined")),
                }
            }
        }
        if !is_qname(&qname) {
            return self.err(&format!("'{qname}' is not a qualified name"));
        }
        for (n, _) in &raw_attrs {
            if !is_qname(n) || n == "xmlns:" {
                return self.err(&format!("'{n}' is not a qualified attribute name"));
            }
        }
        // The same expanded name twice is not namespace-well-formed.
        for (i, (n, _)) in raw_attrs.iter().enumerate() {
            if let Some((p, l)) = n.split_once(':') {
                let uri = if p == "xmlns" { Some(XMLNS_NS.to_string()) } else { self.lookup_ns(p) };
                for (m, _) in &raw_attrs[..i] {
                    if let Some((q, k)) = m.split_once(':') {
                        let other = if q == "xmlns" { Some(XMLNS_NS.to_string()) } else { self.lookup_ns(q) };
                        if k == l && other == uri {
                            return self.err(&format!("duplicate attribute '{n}'"));
                        }
                    }
                }
            }
        }
        let el = self.doc.create_element_ns(ns, prefix, &local, raw_attrs);
        for (n, u) in attr_ns {
            self.doc.set_attr_namespace(el, &n, Some(&u));
        }
        self.doc.append_child(parent, el);
        if self.starts("/>") {
            self.pos += 2;
            self.scopes.pop();
            return Ok(());
        }
        self.expect(">")?;
        self.content(el)?;
        self.expect("</")?;
        let end = self.name()?;
        if end != qname {
            return self.err(&format!("mismatched end tag: expected '{qname}', found '{end}'"));
        }
        self.skip_ws();
        self.expect(">")?;
        self.scopes.pop();
        Ok(())
    }

    fn content(&mut self, parent: NodeId) -> R<()> {
        loop {
            if self.pos >= self.s.len() {
                return self.err("unexpected end of input");
            }
            if self.starts("</") {
                return Ok(());
            }
            if self.starts("<![CDATA[") {
                self.pos += 9;
                let Some(end) = self.src[self.pos..].find("]]>") else { return self.err("unterminated CDATA section") };
                let t = self.src[self.pos..self.pos + end].to_string();
                self.pos += end + 3;
                let n = self.doc.create_cdata(&t);
                self.doc.append_child(parent, n);
                continue;
            }
            if self.misc(parent)? {
                continue;
            }
            if self.peek() == Some(b'<') {
                self.element(parent)?;
                continue;
            }
            let rest = &self.src[self.pos..];
            let end = rest.find('<').unwrap_or(rest.len());
            let raw = &rest[..end];
            if raw.contains("]]>") {
                return self.err("']]>' in text");
            }
            let text = self.decode(raw)?;
            self.pos += end;
            self.append_text(parent, &text);
        }
    }

    fn document(&mut self) -> R<()> {
        // Byte order mark.
        if self.starts("\u{feff}") {
            self.pos += 3;
        }
        self.decl_pos = self.pos;
        let mut seen_root = false;
        loop {
            self.skip_ws();
            if self.pos >= self.s.len() {
                break;
            }
            if self.misc(Document::ROOT)? {
                continue;
            }
            if self.starts("<!DOCTYPE") {
                if seen_root {
                    return self.err("DOCTYPE after the root element");
                }
                self.doctype()?;
                continue;
            }
            if self.peek() == Some(b'<') && !seen_root {
                self.element(Document::ROOT)?;
                seen_root = true;
                continue;
            }
            return self.err("content outside the root element");
        }
        if !seen_root {
            return self.err("no root element");
        }
        Ok(())
    }
}

/// Parse an XML document. On a well-formedness error the document holds a
/// `parsererror` element (in the Mozilla parsererror namespace) with the
/// message, as `DOMParser` does.
pub fn parse_xml(input: &str) -> Document {
    match try_parse_xml(input) {
        Ok(d) => d,
        Err(msg) => parser_error_document(&msg),
    }
}

/// Parse an XML document, or the well-formedness error message.
pub fn try_parse_xml(input: &str) -> Result<Document, String> {
    // End-of-line handling (XML 1.0 §2.11): CR LF and lone CR become LF.
    let normalized;
    let input = if input.contains('\r') {
        normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        input
    };
    let mut p = Parser { s: input.as_bytes(), src: input, pos: 0, doc: Document::new(), scopes: Vec::new(), decl_pos: 0, entities: std::collections::HashMap::new(), html_entities: false };
    p.doc.is_html = false;
    p.doc.content_type = "application/xml".to_string();
    p.document()?;
    p.doc.adopt_template_contents(Document::ROOT, false);
    Ok(p.doc)
}

/// The document returned for malformed XML.
pub fn parser_error_document(msg: &str) -> Document {
    let mut doc = Document::new();
    doc.is_html = false;
    doc.content_type = "application/xml".to_string();
    let el = doc.create_element_ns(Namespace::Other("http://www.mozilla.org/newlayout/xml/parsererror.xml".into()), None, "parsererror", vec![]);
    let t = doc.create_text(&format!("XML Parsing Error: {msg}"));
    doc.append_child(el, t);
    doc.append_child(Document::ROOT, el);
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces_and_text() {
        let d = try_parse_xml("<?xml version='1.0'?><!DOCTYPE html><html xmlns='http://www.w3.org/1999/xhtml'><body><p a='1&amp;2'>x &lt; y<![CDATA[<z>]]></p><svg:svg xmlns:svg='http://www.w3.org/2000/svg'/></body></html>").unwrap();
        let p = d.descendants(Document::ROOT).find(|&n| d.tag(n) == Some("p")).unwrap();
        assert_eq!(d.element(p).unwrap().ns, Namespace::Html);
        assert_eq!(d.attr(p, "a"), Some("1&2"));
        assert_eq!(d.text_content(p), "x < y<z>");
        let svg = d.descendants(Document::ROOT).find(|&n| d.tag(n) == Some("svg")).unwrap();
        assert_eq!(d.element(svg).unwrap().ns, Namespace::Svg);
        assert!(d.doctype().is_some());
    }

    #[test]
    fn xhtml_template_uses_an_inert_xml_document() {
        let d = try_parse_xml("<template xmlns='http://www.w3.org/1999/xhtml'><span>inert</span></template>").unwrap();
        let t = d.first_child(Document::ROOT).unwrap();
        assert!(d.first_child(t).is_none());
        let Some(rabbithole_dom::TemplateEndpoint::Remote(contents)) = d.template_content_endpoint(t) else {
            panic!("expected template contents in the inert document");
        };
        let location = contents.location();
        d.associated_template_document().unwrap().read(|inert| {
            assert!(location.document.is_for_live_points(inert));
            assert!(!inert.is_html);
            assert_eq!(inert.text_content(location.node), "inert");
        });
    }

    #[test]
    fn errors() {
        assert!(try_parse_xml("<a><b></a>").is_err());
        assert!(try_parse_xml("<a x=1/>").is_err());
        assert!(try_parse_xml("").is_err());
        assert!(try_parse_xml("<a/><b/>").is_err());
        let d = parse_xml("<a>");
        let root = d.first_child(Document::ROOT).unwrap();
        assert_eq!(d.tag(root), Some("parsererror"));
    }
}
