use crate::{Document, Namespace, NodeData, NodeId, NodeLocation, StableNode, TemplateEndpoint};

/// Read the live arenas needed to serialize a tree. The serializer releases
/// each borrow before resolving a template attachment or visiting a child.
pub trait SerializationSource {
    type Address: Copy;

    fn read<R>(
        &self,
        address: Self::Address,
        read: impl FnOnce(&Document, NodeId) -> R,
    ) -> Result<R, String>;

    /// Qualify a local node ID without borrowing a document.
    fn local(&self, address: Self::Address, node: NodeId) -> Self::Address;
    fn resolve(&self, location: &NodeLocation) -> Option<Self::Address>;
}

pub(crate) struct DocumentSource<'a>(pub &'a Document);

#[derive(Clone, Copy)]
pub(crate) struct LocalAddress {
    node: NodeId,
    in_template_document: bool,
}

impl LocalAddress {
    pub(crate) fn new(node: NodeId) -> Self {
        Self { node, in_template_document: false }
    }
}

impl SerializationSource for DocumentSource<'_> {
    type Address = LocalAddress;

    fn read<R>(
        &self,
        address: LocalAddress,
        read: impl FnOnce(&Document, NodeId) -> R,
    ) -> Result<R, String> {
        if address.in_template_document {
            let doc = self.0.template_document.as_ref().ok_or("the template contents document is unavailable")?;
            Ok(doc.read(|doc| read(doc, address.node)))
        } else {
            Ok(read(self.0, address.node))
        }
    }

    fn local(&self, address: LocalAddress, node: NodeId) -> LocalAddress {
        LocalAddress { node, ..address }
    }

    fn resolve(&self, location: &NodeLocation) -> Option<LocalAddress> {
        let matches = |doc: &Document| location.document.is_for_live_points(doc);
        if matches(self.0) {
            return Some(LocalAddress::new(location.node));
        }
        let doc = self.0.template_document.as_ref()?;
        doc.read(matches).then_some(LocalAddress { node: location.node, in_template_document: true })
    }
}

pub(crate) enum Children<A> {
    Local(Option<A>),
    Remote(StableNode),
}

impl<A: Copy> Children<A> {
    pub(crate) fn first(self, source: &impl SerializationSource<Address = A>) -> Result<Option<A>, String> {
        match self {
            Self::Local(first) => Ok(first),
            Self::Remote(fragment) => {
                let at = source.resolve(&fragment.location()).ok_or("the template contents document is unavailable")?;
                source.read(at, |doc, node| doc.first_child(node).map(|child| source.local(at, child)))
            }
        }
    }
}

pub(crate) fn children_of<S: SerializationSource>(
    source: &S,
    at: S::Address,
    doc: &Document,
    node: NodeId,
) -> Children<S::Address> {
    let node = if doc.element(node).is_some_and(|e| e.ns == Namespace::Html && e.tag == "template") {
        match doc.template_content_endpoint(node) {
            Some(TemplateEndpoint::Local(fragment)) => *fragment,
            Some(TemplateEndpoint::Remote(fragment)) => return Children::Remote(fragment.clone()),
            None => node,
        }
    } else {
        node
    };
    Children::Local(doc.first_child(node).map(|child| source.local(at, child)))
}

impl Document {
    /// Whether a local reader could encounter an attachment in another arena.
    pub fn has_remote_template_contents(&self) -> bool {
        self.template_contents.values().any(|endpoint| matches!(endpoint, TemplateEndpoint::Remote(_)))
    }

    /// Serialize a subtree back to HTML (for `innerHTML`/`outerHTML`).
    pub fn serialize(&self, id: NodeId, include_self: bool) -> String {
        self.serialize_with_shadows(id, include_self, None)
    }

    /// The caller can select shadow roots in this document and give their
    /// opening declarative `<template>` tag.
    pub fn serialize_with_shadows(
        &self,
        id: NodeId,
        include_self: bool,
        shadows: Option<&dyn Fn(NodeId) -> Option<(NodeId, String)>>,
    ) -> String {
        let select = |_: &Document, host: LocalAddress| {
            if host.in_template_document {
                return None;
            }
            shadows?(host.node)
        };
        let select: &ShadowSelector<'_, LocalAddress> = &select;
        serialize_html(&DocumentSource(self), LocalAddress::new(id), include_self, shadows.map(|_| select))
            .unwrap_or_default()
    }
}

type ShadowSelector<'a, A> = dyn Fn(&Document, A) -> Option<(NodeId, String)> + 'a;

/// The HTML fragment serialization algorithm. A shadow selector receives
/// the actual host's address and arena, even inside a template.
pub fn serialize_html<S: SerializationSource>(
    source: &S,
    at: S::Address,
    include_self: bool,
    shadows: Option<&ShadowSelector<'_, S::Address>>,
) -> Result<String, String> {
    let mut serializer = HtmlSerializer { source, shadows, out: String::new() };
    if include_self {
        serializer.node(at)?;
    } else {
        let contents = source.read(at, |doc, node| serializer.contents_of(at, doc, node))?;
        serializer.contents(contents)?;
    }
    Ok(serializer.out)
}

const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

fn escape(s: &str, out: &mut String, attr: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

struct HtmlSerializer<'a, S: SerializationSource> {
    source: &'a S,
    shadows: Option<&'a ShadowSelector<'a, S::Address>>,
    out: String,
}

struct HtmlContents<A> {
    children: Children<A>,
    shadow: Option<(Option<A>, String)>,
}

impl<S: SerializationSource> HtmlSerializer<'_, S> {
    fn contents_of(&self, at: S::Address, doc: &Document, node: NodeId) -> HtmlContents<S::Address> {
        let shadow = self.shadows.and_then(|select| select(doc, at)).map(|(root, open)| {
            (doc.first_child(root).map(|child| self.source.local(at, child)), open)
        });
        HtmlContents { children: children_of(self.source, at, doc, node), shadow }
    }

    fn contents(&mut self, contents: HtmlContents<S::Address>) -> Result<(), String> {
        if let Some((first, open)) = contents.shadow {
            self.out.push_str(&open);
            self.children(first)?;
            self.out.push_str("</template>");
        }
        self.children(contents.children.first(self.source)?)
    }

    fn children(&mut self, mut next: Option<S::Address>) -> Result<(), String> {
        while let Some(child) = next {
            next = self.node(child)?;
        }
        Ok(())
    }

    fn node(&mut self, at: S::Address) -> Result<Option<S::Address>, String> {
        let (next, contents) = self.source.read(at, |doc, node| {
            let next = doc.next_sibling(node).map(|sibling| self.source.local(at, sibling));
            let contents = self.write_node(at, doc, node);
            (next, contents)
        })?;
        if let Some((contents, closing_tag)) = contents {
            self.contents(contents)?;
            if let Some(tag) = closing_tag {
                self.out.push_str("</");
                self.out.push_str(&tag);
                self.out.push('>');
            }
        }
        Ok(next)
    }

    /// Write a single node. Return the traversal to perform after the
    /// source document is released.
    fn write_node(
        &mut self,
        at: S::Address,
        doc: &Document,
        node: NodeId,
    ) -> Option<(HtmlContents<S::Address>, Option<String>)> {
        match &doc.node(node).data {
            NodeData::Document => {
                let contents = HtmlContents { children: children_of(self.source, at, doc, node), shadow: None };
                return Some((contents, None));
            }
            NodeData::Element(e) => {
                let tag = match (&e.ns, &e.prefix) {
                    (Namespace::Html | Namespace::Svg | Namespace::MathMl, _) | (_, None) => e.tag.clone(),
                    (_, Some(p)) => format!("{p}:{}", e.tag),
                };
                self.out.push('<');
                self.out.push_str(&tag);
                for (k, v) in &e.attrs {
                    self.out.push(' ');
                    self.out.push_str(k);
                    self.out.push_str("=\"");
                    escape(v, &mut self.out, true);
                    self.out.push('"');
                }
                self.out.push('>');
                if e.ns != Namespace::Html || !VOID.contains(&e.tag.as_str()) {
                    return Some((self.contents_of(at, doc, node), Some(tag)));
                }
            }
            NodeData::Text(t) => {
                // Raw-text elements keep their text even when the element
                // itself is outside the serialized range.
                let raw = doc.parent(node).and_then(|parent| doc.element(parent)).is_some_and(|e| {
                    e.ns == Namespace::Html
                        && matches!(e.tag.as_str(), "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext")
                });
                if raw {
                    self.out.push_str(t);
                } else {
                    escape(t, &mut self.out, false);
                }
            }
            NodeData::Comment(c) => match doc.pi_target(node) {
                Some(target) => {
                    self.out.push_str("<?");
                    self.out.push_str(target);
                    self.out.push(' ');
                    self.out.push_str(c);
                    self.out.push_str("?>");
                }
                None => {
                    self.out.push_str("<!--");
                    self.out.push_str(c);
                    self.out.push_str("-->");
                }
            },
            NodeData::Doctype(d) => {
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(&d.name);
                self.out.push('>');
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShadowInfo, XMLNS_NS};

    #[test]
    fn html_serialization_can_return_to_the_first_arena_through_nested_templates() {
        let mut doc = Document::new();
        let outer = doc.create_element("template", Vec::new());
        let stale_light_child = doc.create_element("b", Vec::new());
        doc.append_child(outer, stale_light_child);
        let returned_fragment = doc.create_element("#fragment", Vec::new());
        let host = doc.create_element("div", Vec::new());
        doc.append_child(returned_fragment, host);
        let shadow = doc.attach_shadow(host);
        doc.shadow_info.insert(shadow, ShadowInfo { serializable: true, ..Default::default() });
        let shadow_text = doc.create_text("secret");
        doc.append_child(shadow, shadow_text);
        let text = doc.create_text("<light&>");
        doc.append_child(returned_fragment, text);

        let returned = doc.stable_node(returned_fragment);
        let contents = doc.template_owner_document().unwrap().write(|inert| {
            let contents = inert.create_element("#fragment", Vec::new());
            let inner = inert.create_element("template", Vec::new());
            inert.attach_template_content(inner, TemplateEndpoint::Remote(returned));
            inert.append_child(contents, inner);
            inert.stable_node(contents)
        });
        doc.attach_template_content(outer, TemplateEndpoint::Remote(contents));

        assert_eq!(
            doc.serialize(outer, true),
            "<template><template><div></div>&lt;light&amp;&gt;</template></template>",
        );
        assert_eq!(
            doc.serialize(outer, false),
            "<template><div></div>&lt;light&amp;&gt;</template>",
        );

        let select = |arena: &Document, host: LocalAddress| {
            let root = arena.shadow_root(host.node)?;
            let info = arena.shadow_info.get(&root)?;
            info.serializable.then(|| (root, "<template shadowrootmode=\"closed\">".into()))
        };
        assert_eq!(
            serialize_html(&DocumentSource(&doc), LocalAddress::new(outer), false, Some(&select)).unwrap(),
            "<template><div><template shadowrootmode=\"closed\">secret</template></div>&lt;light&amp;&gt;</template>",
        );
    }

    #[test]
    fn xml_serialization_keeps_prefix_state_across_template_contents() {
        let mut doc = Document::new();
        doc.is_html = false;
        let root = doc.create_element_ns(Namespace::None, None, "root", Vec::new());
        doc.append_child(Document::ROOT, root);
        let template = doc.create_element_ns(
            Namespace::Html, Some("h".into()), "template", vec![("xmlns:p".into(), "urn:child".into())],
        );
        doc.set_attr_namespace(template, "xmlns:p", Some(XMLNS_NS));
        doc.append_child(root, template);
        let sibling = doc.create_element_ns(Namespace::None, None, "sibling", vec![("attr".into(), "y".into())]);
        doc.set_attr_namespace(sibling, "attr", Some("urn:second"));
        doc.append_child(root, sibling);

        let fragment = doc.template_owner_document().unwrap().write(|inert| {
            let fragment = inert.create_element("#fragment", Vec::new());
            let child = inert.create_element_ns(
                Namespace::Other("urn:child".into()), Some("p".into()), "child", vec![("attr".into(), "x".into())],
            );
            inert.set_attr_namespace(child, "attr", Some("urn:first"));
            inert.append_child(fragment, child);
            inert.stable_node(fragment)
        });
        doc.attach_template_content(template, TemplateEndpoint::Remote(fragment));
        assert_eq!(
            doc.serialize_xml(Document::ROOT, true).unwrap(),
            concat!(
                "<root><h:template xmlns:h=\"http://www.w3.org/1999/xhtml\" xmlns:p=\"urn:child\">",
                "<p:child xmlns:ns1=\"urn:first\" ns1:attr=\"x\"/></h:template>",
                "<sibling xmlns:ns2=\"urn:second\" ns2:attr=\"y\"/></root>",
            ),
        );
        assert_eq!(
            doc.serialize_xml_children(template, true).unwrap(),
            "<p:child xmlns:p=\"urn:child\" xmlns:ns1=\"urn:first\" ns1:attr=\"x\"/>",
        );
    }
}
