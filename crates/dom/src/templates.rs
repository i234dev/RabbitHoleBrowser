use crate::{Document, NodeId, StableNode};
use std::fmt;
use std::sync::{Arc, RwLock};

/// One endpoint of an HTML template's host-to-content attachment. Local
/// attachments need no extra identity object while both nodes stay in the
/// same arena. A remote endpoint follows the node if it is adopted again.
#[derive(Clone, Debug)]
pub enum TemplateEndpoint {
    Local(NodeId),
    Remote(StableNode),
}

/// The physical document shared by the content fragments of one document's
/// templates. It is also accessible as an independent script document.
#[derive(Clone)]
pub struct TemplateDocument(Arc<RwLock<Document>>);

impl TemplateDocument {
    pub(crate) fn new(is_html: bool) -> Self {
        let mut document = Document::new();
        document.is_html = is_html;
        document.fallback_base = Some("about:blank".into());
        if !is_html {
            document.content_type = "application/xml".into();
        }
        document.is_template_document = true;
        Self(Arc::new(RwLock::new(document)))
    }

    pub fn read<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        let document = self.0.try_read().expect("template document already in use");
        f(&document)
    }

    pub fn write<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        let mut document = self.0.try_write().expect("template document already in use");
        f(&mut document)
    }

    pub fn try_write<R>(&self, f: impl FnOnce(&mut Document) -> R) -> Option<R> {
        let mut document = self.0.try_write().ok()?;
        Some(f(&mut document))
    }
}

impl PartialEq for TemplateDocument {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for TemplateDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TemplateDocument")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associated_template_document_is_distinct_and_reused() {
        let mut html = Document::new();
        let mut xml = Document::new();
        xml.is_html = false;
        let a = html.template_owner_document().unwrap();
        let b = xml.template_owner_document().unwrap();
        assert_eq!(a, html.template_owner_document().unwrap());
        assert_ne!(a, b);
        assert!(a.read(|doc| doc.is_html));
        assert!(b.read(|doc| !doc.is_html && doc.content_type == "application/xml"));
        assert!(a.write(|doc| doc.template_owner_document().is_none()));
        html.replace_identity();
        assert_eq!(a, html.template_owner_document().unwrap());
    }
}
