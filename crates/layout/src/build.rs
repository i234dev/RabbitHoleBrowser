//! Box tree construction from the styled DOM.

use crate::counters::{Counters, Quotes};
use crate::tree::{BoxKind, Flow, Formatting, InlineItem, LayoutBox};
use crate::{pseudo_style, LayoutContext};
use rabbithole_css::PseudoElement;
use rabbithole_dom::{Document, NodeData, NodeId};
use rabbithole_style::{Color, ComputedStyle, Content, ContentItem, CounterStyleRef, Display, Float, ListStyleType, Position};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const REPLACED: &[&str] = &["img", "svg", "video", "canvas", "iframe", "frame", "embed", "object", "audio"];

pub(crate) struct Builder<'a> {
    pub(crate) ctx: &'a LayoutContext<'a>,
    counters: RefCell<Counters>,
    quotes: RefCell<Quotes>,
    /// Boxes of the previous tree that may be reused.
    reuse: Option<&'a crate::incremental::Reuse>,
    /// Counters or quotes were used (document-order state).
    used_counters: std::cell::Cell<bool>,
    /// Number of counter / quote operations so far.
    ops: std::cell::Cell<u64>,
    /// Record counter state around element subtrees (for reuse).
    snapshot: bool,
    /// Run-in boxes waiting to become the first inline box of the block
    /// (keyed by its element) they run into.
    run_ins: RefCell<HashMap<NodeId, LayoutBox>>,
    /// Box values waiting for their descendants, in ancestor order. The
    /// recursive walk keeps the bulky box values off the native stack.
    pending: RefCell<Vec<PendingBox>>,
}

struct PendingBox {
    layout: LayoutBox,
    leading: Vec<LayoutBox>,
}

struct PreparedElement<'a> {
    tag: &'a str,
    style: Rc<ComputedStyle>,
    kind: BoxKind,
    no_generated: bool,
    image_alt: Option<&'a str>,
}

/// Counter and quote state around a box's subtree.
#[derive(Debug)]
pub(crate) struct CounterIo {
    before: (Counters, Quotes),
    after: (Counters, Quotes),
}

impl<'a> Builder<'a> {
    pub fn new(ctx: &'a LayoutContext<'a>, reuse: Option<&'a crate::incremental::Reuse>) -> Self {
        Builder {
            ctx,
            counters: RefCell::new(Counters::new()),
            quotes: RefCell::new(Quotes::default()),
            reuse,
            used_counters: std::cell::Cell::new(false),
            ops: std::cell::Cell::new(0),
            snapshot: reuse.map(|r| r.uses_counters).unwrap_or(false),
            run_ins: RefCell::new(HashMap::new()),
            pending: RefCell::new(Vec::new()),
        }
    }

    fn counter_state(&self) -> (Counters, Quotes) {
        (self.counters.borrow().clone(), self.quotes.borrow().clone())
    }

    /// Did building use CSS counters or quotes?
    pub fn uses_counters(&self) -> bool {
        self.used_counters.get()
    }

    /// Apply `counter-reset`, `counter-increment` and `counter-set` of an
    /// element (or of a pseudo-element of `node`) to the counters set it has
    /// just entered, in that order (CSS Lists 3 §4.4), with the implicit
    /// `list-item` counter of list items. The HTML `start` and `value`
    /// hints have already participated in the cascade.
    fn apply_counters(&self, node: Option<NodeId>, pseudo: Option<PseudoElement>, style: &ComputedStyle) {
        let list_item = style.display == Display::ListItem;
        let implicit_inc = list_item && !style.counter_increment.iter().any(|(n, _)| n == "list-item");
        if style.counter_reset.is_empty() && style.counter_increment.is_empty() && style.counter_set.is_empty() && !implicit_inc {
            self.counters.borrow_mut().seal();
            return;
        }
        self.used_counters.set(true);
        self.ops.set(self.ops.get() + 1);
        for op in &style.counter_reset {
            let value = match op.value {
                Some(v) => v,
                None if op.reversed => self.reversed_start(node, pseudo, &op.name, style),
                None => 0,
            };
            self.counters.borrow_mut().reset(&op.name, value, op.reversed);
        }
        let mut c = self.counters.borrow_mut();
        if implicit_inc {
            c.increment_list_item();
        }
        for (name, v) in &style.counter_increment {
            c.increment(name, *v);
        }
        for (name, v) in &style.counter_set {
            c.set(name, *v);
        }
        c.seal();
    }

    /// The initial value of a `reversed()` counter without one (CSS Lists 3
    /// §4.4.2): derived from the elements and pseudo-elements of its scope
    /// that increment or set it.
    fn reversed_start(&self, node: Option<NodeId>, pseudo: Option<PseudoElement>, name: &str, own: &ComputedStyle) -> i32 {
        self.used_counters.set(true);
        let mut events: Vec<(i32, Option<i32>)> = Vec::new();
        let Some(node) = node else { return 0 };
        let doc = self.doc();
        // Events of one element (its own style) for `name`.
        let own_event = |style: &ComputedStyle| -> Option<(i32, Option<i32>)> {
            let inc: Vec<i32> = style.counter_increment.iter().filter(|(n, _)| n == name).map(|(_, v)| *v).collect();
            let set = style.counter_set.iter().rev().find(|(n, _)| n == name).map(|(_, v)| *v);
            let implicit = name == "list-item" && style.display == Display::ListItem && inc.is_empty();
            if inc.is_empty() && set.is_none() && !implicit {
                return None;
            }
            let total = if implicit { -1 } else { inc.iter().fold(0i32, |a, v| a.saturating_add(*v)) };
            Some((total, set))
        };
        let resets = |style: &ComputedStyle| style.counter_reset.iter().any(|r| r.name == name);
        // Scan: returns false to stop the whole scan.
        struct Scan<'s, 'b> {
            b: &'s Builder<'b>,
            events: &'s mut Vec<(i32, Option<i32>)>,
        }
        let mut scan = Scan { b: self, events: &mut events };
        fn element(scan: &mut Scan, node: NodeId, creator: Option<NodeId>, name: &str, own_event: &dyn Fn(&ComputedStyle) -> Option<(i32, Option<i32>)>, resets: &dyn Fn(&ComputedStyle) -> bool, sibling_level: bool) -> bool {
            let doc = scan.b.doc();
            let Some(style) = scan.b.ctx.styles.get(node).cloned() else { return true };
            if style.display == Display::None {
                return true;
            }
            let is_creator = creator == Some(node);
            let boxed = style.display != Display::Contents;
            if !is_creator && boxed && resets(&style) {
                // A later sibling's reset ends the scope; a descendant's
                // hides the counter inside it.
                return !sibling_level;
            }
            if boxed {
                if let Some(ev) = own_event(&style) {
                    scan.events.push(ev);
                }
            }
            // What a style-contained element holds cannot change its scope's
            // counters.
            if !is_creator && (style.contain_style || style.container_size || style.container_inline) {
                return true;
            }
            for which in [PseudoElement::Before] {
                if let Some(ps) = pseudo_style(scan.b.ctx.styles, node, which) {
                    if ps.display != Display::None && matches!(ps.content, Content::Items(_)) {
                        if !resets(&ps) {
                            if let Some(ev) = own_event(&ps) {
                                scan.events.push(ev);
                            }
                        }
                    }
                }
            }
            for child in doc.child_elements(node) {
                if !element(scan, child, creator, name, own_event, resets, false) {
                    return false;
                }
            }
            if let Some(ps) = pseudo_style(scan.b.ctx.styles, node, PseudoElement::After) {
                if ps.display != Display::None && matches!(ps.content, Content::Items(_)) && !resets(&ps) {
                    if let Some(ev) = own_event(&ps) {
                        scan.events.push(ev);
                    }
                }
            }
            true
        }
        match pseudo {
            Some(PseudoElement::After) => {
                if let Some(ev) = own_event(own) {
                    scan.events.push(ev);
                }
            }
            Some(_) => {
                if let Some(ev) = own_event(own) {
                    scan.events.push(ev);
                }
                // The siblings of a `::before` are the element's children
                // and its `::after`.
                for child in doc.child_elements(node) {
                    if !element(&mut scan, child, None, name, &own_event, &resets, true) {
                        break;
                    }
                }
                if let Some(ps) = pseudo_style(self.ctx.styles, node, PseudoElement::After) {
                    if ps.display != Display::None && matches!(ps.content, Content::Items(_)) && !resets(&ps) {
                        if let Some(ev) = own_event(&ps) {
                            scan.events.push(ev);
                        }
                    }
                }
            }
            None => {
                let mut cur = Some(node);
                let mut first = true;
                while let Some(n) = cur {
                    if !element(&mut scan, n, if first { Some(node) } else { None }, name, &own_event, &resets, !first) {
                        break;
                    }
                    first = false;
                    cur = std::iter::successors(doc.next_sibling(n), |&m| doc.next_sibling(m)).find(|&m| doc.element(m).is_some());
                }
            }
        }
        let events = std::mem::take(scan.events);
        let (mut num, mut last) = (0i32, 0i32);
        for (inc, set) in events {
            let neg = inc.saturating_neg();
            if neg != 0 {
                last = neg;
            }
            match set {
                Some(v) => {
                    num = num.saturating_add(v);
                    break;
                }
                None => num = num.saturating_add(neg),
            }
        }
        num.saturating_add(last)
    }

    /// Build the `::before` / `::after` box of `node`, if it generates one.
    fn build_pseudo(&self, node: NodeId, which: PseudoElement, _in_table_row: bool) -> Option<LayoutBox> {
        let style = pseudo_style(self.ctx.styles, node, which)?;
        if style.display == Display::None {
            return None;
        }
        let items = match &style.content {
            Content::Items(items) => items.clone(),
            _ => return None,
        };
        if items.iter().any(|i| !matches!(i, ContentItem::String(_) | ContentItem::Attr(_) | ContentItem::Url(_) | ContentItem::ScaledUrl(..) | ContentItem::Image(_))) {
            self.used_counters.set(true);
            self.ops.set(self.ops.get() + 1);
        }
        self.build_generated(node, which, style, &items, Vec::new())
    }

    /// The box of a pseudo-element of `node` with the content `items`, then
    /// the boxes `inside` it.
    pub(crate) fn build_generated(&self, node: NodeId, which: PseudoElement, style: Rc<ComputedStyle>, items: &[ContentItem], inside: Vec<LayoutBox>) -> Option<LayoutBox> {
        self.counters.borrow_mut().enter();
        self.apply_counters(Some(node), Some(which), &style);
        let built = self.build_pseudo_box(node, which, style, items, inside);
        self.leave_element();
        built
    }

    fn build_pseudo_box(&self, node: NodeId, which: PseudoElement, style: Rc<ComputedStyle>, items: &[ContentItem], inside: Vec<LayoutBox>) -> Option<LayoutBox> {
        let doc = self.doc();
        let mut children: Vec<LayoutBox> = Vec::new();
        let mut text = String::new();
        let flush_text = |text: &mut String, children: &mut Vec<LayoutBox>| {
            if !text.is_empty() {
                let mut t = LayoutBox::new(BoxKind::Text, Some(node), style.clone());
                t.text = Some(Rc::from(text.as_str()));
                children.push(t);
                text.clear();
            }
        };
        for item in items {
            match item {
                ContentItem::String(s) => text.push_str(s),
                ContentItem::Attr(name) => {
                    if let Some(v) = doc.attr(node, name) {
                        text.push_str(v);
                    }
                }
                ContentItem::Counter(name, ls) => {
                    let v = self.counters.borrow().value(name);
                    text.push_str(&self.counter_text(&style, ls, v));
                }
                ContentItem::Counters(name, sep, ls) => {
                    let vals = self.counters.borrow().values(name);
                    let parts: Vec<String> = vals.iter().map(|v| self.counter_text(&style, ls, *v)).collect();
                    text.push_str(&parts.join(sep));
                }
                ContentItem::OpenQuote => text.push_str(&self.quotes.borrow_mut().open(&style.quotes)),
                ContentItem::CloseQuote => text.push_str(&self.quotes.borrow_mut().close(&style.quotes)),
                ContentItem::NoOpenQuote => self.quotes.borrow_mut().no_open(),
                ContentItem::NoCloseQuote => self.quotes.borrow_mut().no_close(),
                // An unsized image in a mixed inline list contributes
                // no text. A lone image uses the pseudo's box below.
                ContentItem::Image(_) => flush_text(&mut text, &mut children),
                ContentItem::Url(url) | ContentItem::ScaledUrl(url, _) => {
                    flush_text(&mut text, &mut children);
                    let res = if let ContentItem::ScaledUrl(_, r) = item { *r } else { 1.0 };
                    if let Some(img) = self.ctx.background_images.get(url.key()).and_then(|i| at_resolution(i, res)) {
                        // An image of the content list is an anonymous inline
                        // replaced box: the pseudo-element's own outer display
                        // (block when floated or positioned) must not make it
                        // block-level within the pseudo's lines.
                        let image_style = if style.display == Display::Inline {
                            style.clone()
                        } else {
                            let mut s = (*style).clone();
                            s.display = Display::Inline;
                            Rc::new(s)
                        };
                        let mut b = LayoutBox::new(BoxKind::Image, Some(node), image_style);
                        b.image = Some(crate::background::oriented(&img, &style));
                        b.bfc_root = true;
                        children.push(b);
                    }
                }
            }
        }
        flush_text(&mut text, &mut children);
        children.extend(inside);
        let out_of_flow = matches!(style.position, Position::Absolute | Position::Fixed);
        let floated = !out_of_flow && style.float != Float::None;
        let kind = if style.content.generated_image().is_some() {
            BoxKind::Image
        } else if out_of_flow || floated {
            BoxKind::Block
        } else {
            match style.display {
                Display::Inline => BoxKind::Inline,
                Display::TableCell => BoxKind::TableCell,
                Display::TableRow => BoxKind::TableRow,
                Display::Table => BoxKind::Table,
                d if d.is_inline_level() => BoxKind::InlineBlock,
                _ => BoxKind::Block,
            }
        };
        let mut b = LayoutBox::new(kind, Some(node), style.clone());
        b.pseudo = Some(which);
        if style.display == Display::ListItem && which != PseudoElement::Marker {
            if let Some((t, raw)) = self.list_marker_text(node, &style) {
                b.marker_text = Some(t);
                b.marker_raw = raw;
            }
        }
        b.flow = if out_of_flow {
            Flow::Absolute
        } else if floated {
            match style.float {
                Float::Right => Flow::FloatRight,
                _ => Flow::FloatLeft,
            }
        } else {
            Flow::InFlow
        };
        b.bfc_root = kind != BoxKind::Inline;
        b.clips = style.overflow_x.clips() || style.overflow_y.clips();
        if kind == BoxKind::Image {
            return Some(b);
        }
        if kind == BoxKind::Inline {
            b.children = children;
            b.formatting = Formatting::Inline;
        } else if !(out_of_flow || floated) && matches!(style.display, Display::Table | Display::InlineTable) {
            // Table-level generated content gets the table fix-ups.
            let captions = self.finish_table(&mut b, children);
            return Some(self.wrap_table(b, captions));
        } else if kind == BoxKind::TableRow {
            self.finish_row(&mut b, children);
        } else if crate::table::is_row_group(&b) {
            self.finish_row_group(&mut b, children);
        } else {
            if kind == BoxKind::TableCell {
                b.bfc_root = true;
            }
            // (Only the carousel pseudo-elements have boxes of their own to
            // lay out as flex or grid items.)
            match style.display {
                Display::Flex | Display::InlineFlex if matches!(which, PseudoElement::Carousel(_)) => self.finish_flex(&mut b, children),
                Display::Grid | Display::InlineGrid if matches!(which, PseudoElement::Carousel(_)) => self.finish_grid(&mut b, children),
                _ => self.finish_container(&mut b, children, false),
            }
        }
        Some(b)
    }

    fn doc(&self) -> &'a Document {
        self.ctx.doc
    }

    /// A standalone drawing uses the initial containing block as its
    /// viewport. Keep the SVG element as the root of the layout tree.
    fn build_svg_root(&self) -> Option<LayoutBox> {
        let n = self.doc().svg_root()?;
        let mut style = self.ctx.styles.get(n)?.clone();
        if style.display == Display::None { return None; }
        if style.width.is_auto() { Rc::make_mut(&mut style).width = rabbithole_style::Length::Percent(100.0); }
        if style.height.is_auto() { Rc::make_mut(&mut style).height = rabbithole_style::Length::Percent(100.0); }
        let mut root = self.build_replaced(n, "svg", &style)?;
        root.flow = Flow::InFlow;
        Some(root)
    }

    /// Build the document element's root box.
    pub fn build_root(&self) -> LayoutBox {
        let doc = self.doc();
        let html = doc.html_element();
        if html.is_none() {
            if let Some(root) = self.build_svg_root() { return root; }
        }
        let style = html
            .and_then(|h| self.ctx.styles.get(h).cloned())
            .unwrap_or_else(|| Rc::new(ComputedStyle::initial()));
        if let (Some(r), Some(h)) = (self.reuse, html) {
            r.open(h);
        }
        let mut root = LayoutBox::new(BoxKind::Block, html, style);
        root.bfc_root = true;
        let children = match html {
            Some(h) => {
                // The root element's own `::before` / `::after`.
                let before = self.build_pseudo(h, PseudoElement::Before, false);
                let mut children = self.build_children(h, &root.style, false);
                let after = self.build_pseudo(h, PseudoElement::After, false);
                if let Some(bf) = before {
                    children.insert(0, bf);
                }
                children.extend(after);
                if self.has_carousel_boxes(h) {
                    self.add_carousel_boxes(h, &mut children, 0);
                }
                children
            }
            None => Vec::new(),
        };
        let children = self.fix_misparented(children, &root.style, false);
        self.finish_container(&mut root, children, false);
        root
    }

    /// Build the boxes for the children of `node`.
    fn build_children(&self, node: NodeId, parent_style: &Rc<ComputedStyle>, in_table_row: bool) -> Vec<LayoutBox> {
        let doc = self.doc();
        let mut out = Vec::new();
        // A closed `<details>` renders only its summary: the rest sits in a
        // hidden slot of its shadow tree, so no author `display` can show it.
        let is_details = doc.element(node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Html && e.tag == "details")
            && doc.shadow_root(node).is_none();
        let closed_details = is_details && doc.attr(node, "open").is_none();
        let summary = if is_details { doc.first_details_summary(node) } else { None };
        if is_details && summary.is_none() {
            let mut style = ComputedStyle::inherit_from(parent_style);
            style.display = Display::Block;
            let style = Rc::new(style);
            let mut summary = LayoutBox::new(BoxKind::Block, Some(node), style.clone());
            summary.pseudo = Some(PseudoElement::DetailsSummary);
            let label = if closed_details { "▸ Details" } else { "▾ Details" };
            self.finish_container(&mut summary, vec![Self::text_box(style, label)], false);
            out.push(summary);
        }
        // Flat tree: shadow trees replace their host's children and slots
        // render their assigned nodes.
        let children = doc.flat_children(node);
        let block_container = matches!(
            parent_style.display,
            Display::Block | Display::ListItem | Display::FlowRoot | Display::InlineBlock | Display::TableCell | Display::TableCaption
        );
        for (i, &child) in children.iter().enumerate() {
            if closed_details && Some(child) != summary {
                continue;
            }
            if block_container {
                if let Some(target) = self.run_in_target(child, &children[i + 1..], parent_style.white_space) {
                    if self.build_run_in(child, target) {
                        continue;
                    }
                }
            }
            match &doc.node(child).data {
                NodeData::Text(t) => {
                    if t.is_empty() {
                        continue;
                    }
                    Self::push_dom_text(&mut out, child, parent_style, t);
                }
                NodeData::Element(_) => {
                    self.build_element(child, parent_style, in_table_row, &mut out);
                }
                _ => {}
            }
        }
        out
    }

    #[inline(never)]
    fn push_dom_text(out: &mut Vec<LayoutBox>, node: NodeId, style: &Rc<ComputedStyle>, text: &str) {
        let mut layout = LayoutBox::new(BoxKind::Text, Some(node), style.clone());
        layout.text = Some(Rc::from(text));
        out.push(layout);
    }

    #[inline(never)]
    fn build_run_in(&self, node: NodeId, target: NodeId) -> bool {
        let Some(style) = self.ctx.styles.get(node) else { return false };
        let mut inline = (**style).clone();
        inline.display = Display::Inline;
        let mut boxes = Vec::new();
        self.build_element_inner(node, &Rc::new(inline), false, &mut boxes);
        if let Some(layout) = boxes.into_iter().next() {
            self.run_ins.borrow_mut().insert(target, layout);
            true
        } else {
            false
        }
    }

    /// The block element a run-in `node` runs into (CSS 2.1 §9.2.3): the
    /// next in-flow sibling, past whitespace, comments, `display: none` and
    /// out-of-flow elements, when it is a block container that is not
    /// itself a run-in, and the run-in holds no block-level boxes.
    fn run_in_target(&self, node: NodeId, following: &[NodeId], white_space: rabbithole_style::WhiteSpace) -> Option<NodeId> {
        let doc = self.doc();
        let styles = &self.ctx.styles;
        let style = styles.get(node)?;
        if !style.run_in || style.display != Display::Block || style.float != rabbithole_style::Float::None || matches!(style.position, Position::Absolute | Position::Fixed) {
            return None;
        }
        // In-flow block-level boxes inside it, also inside its inlines.
        fn holds_block(doc: &Document, styles: &rabbithole_style::StyledTree, node: NodeId) -> bool {
            doc.flat_children(node).into_iter().any(|c| match styles.get(c) {
                Some(cs) if cs.float != rabbithole_style::Float::None || matches!(cs.position, Position::Absolute | Position::Fixed) => false,
                Some(cs) if cs.display.is_block_level() => true,
                Some(cs) if matches!(cs.display, Display::Inline | Display::Contents) => holds_block(doc, styles, c),
                _ => false,
            })
        }
        if holds_block(doc, styles, node) {
            return None;
        }
        for &n in following {
            match &doc.node(n).data {
                // Collapsible white space only.
                NodeData::Text(t)
                    if t.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}'))
                        && (white_space.collapses() && (!white_space.is_pre_line() || !t.contains('\n'))) =>
                {
                    continue
                }
                NodeData::Text(_) => return None,
                NodeData::Element(_) => {
                    let Some(ns) = styles.get(n) else { continue };
                    if ns.display == Display::None || ns.float != rabbithole_style::Float::None || matches!(ns.position, Position::Absolute | Position::Fixed) {
                        continue;
                    }
                    let replaced = matches!(doc.tag(n), Some("img" | "input" | "select" | "textarea" | "button" | "video" | "canvas" | "iframe" | "object" | "embed" | "svg"));
                    return (matches!(ns.display, Display::Block | Display::ListItem) && !ns.run_in && !replaced).then_some(n);
                }
                _ => continue,
            }
        }
        None
    }

    fn build_element(&self, node: NodeId, _parent_style: &Rc<ComputedStyle>, in_table_row: bool, out: &mut Vec<LayoutBox>) {
        let style = match self.ctx.styles.get(node) {
            Some(s) => s.clone(),
            None => return,
        };
        if style.display == Display::None {
            return;
        }
        if style.display == Display::Contents {
            if let Some(r) = self.reuse {
                r.open(node);
            }
            // The element has no box, but its generated content does.
            self.push_pseudo(out, node, PseudoElement::Before, in_table_row);
            out.extend(self.build_children(node, &style, in_table_row));
            self.push_pseudo(out, node, PseudoElement::After, in_table_row);
            return;
        }
        if matches!(style.display, Display::TableColumn | Display::TableColumnGroup) {
            self.build_table_column(node, &style, out);
            return;
        }
        let carousel = self.has_carousel_boxes(node);
        if self.reuse.is_some() && !carousel && self.reuse_element(node, &style, out) {
            return;
        }
        let ops0 = self.ops.get();
        if crate::incremental::debug_timing() {
            crate::incremental::BUILD_STATS.with(|c| c.set(c.get() + 1));
        }
        let before = if self.snapshot { Some(self.counter_state()) } else { None };
        let len0 = out.len();
        self.build_element_inner(node, &style, in_table_row, out);
        // Remember the computed style the box was built from (its own
        // style may be adjusted: table wrappers, rows, collapsed borders).
        for b in &mut out[len0..] {
            b.built_from = Some(style.clone());
        }
        if self.ops.get() != ops0 {
            let io = before.map(|before| Rc::new(CounterIo { before, after: self.counter_state() }));
            for b in &mut out[len0..] {
                b.counter_touch = true;
                b.counter_io = io.clone();
            }
        }
        if carousel {
            self.add_carousel_boxes(node, out, len0);
        }
    }

    #[inline(never)]
    fn push_pseudo(&self, out: &mut Vec<LayoutBox>, node: NodeId, which: PseudoElement, in_table_row: bool) {
        out.extend(self.build_pseudo(node, which, in_table_row));
    }

    #[inline(never)]
    fn build_table_column(&self, node: NodeId, style: &Rc<ComputedStyle>, out: &mut Vec<LayoutBox>) {
        let doc = self.doc();
        // Columns only matter inside tables (widths, backgrounds); the
        // fix-up drops them elsewhere. They have no borders or padding.
        // (Their counter properties still apply.)
        self.counters.borrow_mut().enter();
        self.apply_counters(Some(node), None, style);
        let mut b = LayoutBox::new(BoxKind::Block, Some(node), Rc::new(without_box_edges(style)));
        b.formatting = Formatting::None;
        if style.display == Display::TableColumnGroup {
            for c in doc.child_elements(node) {
                if let Some(cs) = self.ctx.styles.get(c) {
                    if cs.display == Display::TableColumn {
                        self.counters.borrow_mut().enter();
                        self.apply_counters(Some(c), None, cs);
                        self.leave_element();
                        let mut col = LayoutBox::new(BoxKind::Block, Some(c), Rc::new(without_box_edges(cs)));
                        col.formatting = Formatting::None;
                        b.children.push(col);
                    }
                }
            }
        }
        self.leave_element();
        out.push(b);
    }

    #[inline(never)]
    fn reuse_element(&self, node: NodeId, style: &Rc<ComputedStyle>, out: &mut Vec<LayoutBox>) -> bool {
        let doc = self.doc();
        let has_run_in = !self.run_ins.borrow().is_empty() && self.run_ins.borrow().contains_key(&node);
        if let Some(r) = self.reuse.filter(|_| !has_run_in && !matches!(doc.tag(node),Some("frame"|"frameset"))) {
            if let Some(mut b) = r.take(node, style).and_then(|b| if b.run_in_host || b.never_reuse { r.give_back(b); None } else { Some(b) }) {
                // Set by the fieldset it was in, which may not hold it first
                // (or at all) now: one that does sets it again.
                b.rendered_legend = false;
                if !b.counter_touch {
                    out.push(b);
                    return true;
                }
                // The subtree uses counters: reusable when it would see the
                // same counter state as when it was built.
                let io = b.counter_io.clone();
                if let Some(io) = io.filter(|io| io.before.0 == *self.counters.borrow() && io.before.1 == *self.quotes.borrow()) {
                    *self.counters.borrow_mut() = io.after.0.clone();
                    *self.quotes.borrow_mut() = io.after.1.clone();
                    self.ops.set(self.ops.get() + 1);
                    self.used_counters.set(true);
                    out.push(b);
                    return true;
                }
                r.give_back(b);
            }
        }
        false
    }

    /// Build a fresh box for an element (after the reuse check).
    fn build_element_inner(&self, node: NodeId, style: &Rc<ComputedStyle>, _in_table_row: bool, out: &mut Vec<LayoutBox>) {
        let Some(prepared) = self.prepare_element(node, style, out) else { return };
        let style = &prepared.style;
        let children = match prepared.tag {
            "input" | "select" | "textarea" => self.build_control_children(node, prepared.tag, style),
            _ if style.content_visibility_hidden && !self.ctx.doc.forced_contents.contains(&node) => Vec::new(),
            "img" => self.build_alt_text(style, prepared.image_alt),
            "frameset" => self.build_frameset_children(node, style),
            _ => self.build_children(node, style, prepared.kind == BoxKind::TableRow),
        };
        self.finish_element(node, prepared, children, out);
    }

    /// Leave the counter (and quote) scope of an element.
    fn leave_element(&self) {
        if let Some(depth) = self.counters.borrow_mut().leave() {
            self.quotes.borrow_mut().depth = depth;
        }
    }

    #[inline(never)]
    fn prepare_element(&self, node: NodeId, style: &Rc<ComputedStyle>, out: &mut Vec<LayoutBox>) -> Option<PreparedElement<'a>> {
        let doc = self.doc();
        let style = crate::frameset::style(doc,node,style,(self.ctx.viewport_width,self.ctx.viewport_height))
            .map(Rc::new).unwrap_or_else(||style.clone());
        // The element's counters set; its descendants' counters live in it.
        if style.contain_style || style.container_size || style.container_inline {
            self.counters.borrow_mut().enter_contained();
        } else {
            self.counters.borrow_mut().enter();
        }
        if style.contain_style {
            let depth = self.quotes.borrow().depth;
            self.counters.borrow_mut().scope_quotes(depth);
        }
        self.apply_counters(Some(node), None, &style);
        let prepared = self.prepare_element_inner(node, style, out);
        if prepared.is_none() {
            self.leave_element();
        }
        prepared
    }

    #[inline(never)]
    fn prepare_element_inner(&self, node: NodeId, style: Rc<ComputedStyle>, out: &mut Vec<LayoutBox>) -> Option<PreparedElement<'a>> {
        let doc = self.doc();
        let tag = doc.tag(node).unwrap_or("");

        // Replaced elements. An `<object>` whose resource cannot be shown
        // (unknown type, failed load, plugin content) renders its fallback
        // content instead, as an ordinary element (HTML §4.8.7).
        // (One showing a document is replaced until its load fails.)
        let object_fallback = tag == "object" && self.ctx.images.get(&node).map_or(!crate::object_shows_document(doc, node), |i| i.broken);
        let image_alt = if tag == "img"
            && self.ctx.images.get(&node).is_some_and(|image| image.broken)
            && doc.attr(node, "width").and_then(parse_dimension_attr).is_none()
            && doc.attr(node, "height").and_then(parse_dimension_attr).is_none()
            && style.width.is_auto()
            && style.height.is_auto()
        {
            doc.attr(node, "alt").map(str::trim).filter(|alt| !alt.is_empty())
        } else {
            None
        };
        // Failed, unsized images represent their alt as non-replaced text.
        // Keep the element around that text, so inline fragments, hit tests
        // and :hover belong to the image rather than its parent.
        // `content: <image>` replaces the element's contents.
        if rabbithole_style::props::content::is_single_image(&style.content) {
            let mut b = LayoutBox::new(BoxKind::Image, Some(node), style.clone());
            if let Content::Items(items) = &style.content {
                if let [item @ (ContentItem::Url(url) | ContentItem::ScaledUrl(url, _))] = items.as_slice() {
                    let res = if let ContentItem::ScaledUrl(_, r) = item { *r } else { 1.0 };
                    b.image = self.ctx.background_images.get(url.key()).and_then(|i| at_resolution(i, res)).map(|i| crate::background::oriented(&i, &style));
                }
            }
            b.bfc_root = true;
            b.flow = match style.position {
                Position::Absolute | Position::Fixed => Flow::Absolute,
                _ => match style.float {
                    Float::Left => Flow::FloatLeft,
                    Float::Right => Flow::FloatRight,
                    Float::None => Flow::InFlow,
                },
            };
            out.push(b);
            return None;
        }
        let image_button = tag == "input" && doc.is_image_submit_button(node)
            && self.ctx.images.get(&node).is_some_and(|image| !image.broken);
        if (REPLACED.contains(&tag) || image_button) && !object_fallback && image_alt.is_none() {
            if let Some(b) = self.build_replaced(node, tag, &style) {
                out.push(b);
            }
            return None;
        }
        if tag == "wbr" {
            // A line break opportunity (HTML §4.5.29).
            let mut t = LayoutBox::new(BoxKind::Text, None, style.clone());
            t.text = Some(Rc::from("\u{200B}"));
            out.push(t);
            return None;
        }
        if tag == "br" {
            out.push(LayoutBox::new(BoxKind::LineBreak, Some(node), style));
            return None;
        }

        let out_of_flow = matches!(style.position, Position::Absolute | Position::Fixed);
        let floated = !out_of_flow && style.float != Float::None;

        let kind = if out_of_flow || floated {
            BoxKind::Block
        } else {
            match style.display {
                // Progress and meter are sized widgets even as inline boxes.
                Display::Inline if matches!(tag, "progress" | "meter")
                    && doc.element(node).is_some_and(|element| element.ns == rabbithole_dom::Namespace::Html) => BoxKind::InlineBlock,
                // A sticky inline box moves as a whole: laid out as an
                // atomic inline so the sticky offset can shift it (it no
                // longer breaks across lines).
                Display::Inline if style.position == Position::Sticky && !REPLACED.contains(&tag) => BoxKind::InlineBlock,
                Display::Inline => BoxKind::Inline,
                Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable => BoxKind::InlineBlock,
                Display::TableCell => BoxKind::TableCell,
                Display::Table => BoxKind::Table,
                Display::TableRow => BoxKind::TableRow,
                _ => BoxKind::Block,
            }
        };
        let mut b = LayoutBox::new(kind, Some(node), style.clone());
        b.flow = if out_of_flow {
            Flow::Absolute
        } else if floated {
            match style.float {
                Float::Right => Flow::FloatRight,
                _ => Flow::FloatLeft,
            }
        } else {
            Flow::InFlow
        };
        if style.display == Display::InlineTable && !out_of_flow && !floated {
            b.kind = BoxKind::InlineBlock;
        }
        // The body's overflow propagates to the viewport when the root's is
        // visible (CSS Overflow 3 §3.3); its used value is then `visible`.
        // (Not when the root or the body has containment: the body then
        // clips its own overflow.)
        let contained_root_or_body = tag == "body"
            && (style.has_containment() || doc.parent(node).and_then(|p| self.ctx.styles.get(p)).is_some_and(|root| root.has_containment()));
        // (Only the first `<body>` propagates; another one keeps its own.)
        let overflow_propagated = tag == "body"
            && doc.parent(node).and_then(|p| doc.child_elements(p).find(|&c| doc.tag(c) == Some("body"))) == Some(node)
            && !style.has_containment()
            && doc.parent(node).filter(|&p| doc.tag(p) == Some("html")).and_then(|p| self.ctx.styles.get(p)).is_some_and(|root| !root.overflow_x.clips() && !root.overflow_y.clips() && !root.has_containment());
        b.bfc_root = out_of_flow
            || floated
            || matches!(kind, BoxKind::InlineBlock | BoxKind::TableCell | BoxKind::Table)
            || (!overflow_propagated && (style.overflow_x.clips() || style.overflow_y.clips()))
            || matches!(style.display, Display::FlowRoot | Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
            // A block fieldset establishes its own formatting context
            // even without padding or a border (HTML §15.3.12).
            || (tag == "fieldset" && style.display == Display::Block)
            // A block container with `align-content` other than normal
            // is an independent formatting context (CSS Align §5.4).
            || (style.align_content != rabbithole_style::ContentDistribution::Stretch && style.display.is_block_level())
            // A multi-column container (Multicol 1 §2).
            || (style.multicol && !matches!(style.display, Display::Inline | Display::Contents));
        let contained = !matches!(style.display, Display::Inline | Display::Contents) && !matches!(tag, "html" | "body");
        b.clips = (style.overflow_x.clips() || style.overflow_y.clips() || (style.contain_paint && contained)) && (!matches!(tag, "html" | "body") || (tag == "body" && (contained_root_or_body || !overflow_propagated)));
        if contained && (style.contain_paint || style.contain_layout) {
            b.bfc_root = true;
        }
        if b.clips && crate::scrollbars::classic_scrollbars() {
            crate::scrollbars::reserve_static(&mut b);
        }
        if matches!(tag, "td" | "th") {
            if let Some(cs) = doc.attr(node, "colspan").and_then(|v| v.trim().parse::<u32>().ok()) {
                b.colspan = cs.clamp(1, 1000);
            }
        }
        if kind == BoxKind::TableRow || matches!(style.display, Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup) && b.flow.is_in_flow() {
            // Rows and row groups have no borders or padding (CSS 2.1 §17.6.1;
            // collapsed borders read them from the cascaded style).
            b.style = Rc::new(without_box_edges(&style));
        }
        // A loaded `list-style-image` replaces the marker text: outside, a
        // marker image; inside, an inline image before the contents.
        let mut inside_marker_image = None;
        if style.display == Display::ListItem {
            match crate::background::marker_size(&style, self.ctx.background_images) {
                Some(size) if style.list_style_position == rabbithole_style::ListStylePosition::Inside => inside_marker_image = Some(size),
                Some(size) => b.marker_image = Some(size),
                None => {
                    if let Some((t, raw)) = self.list_marker_text(node, &style) {
                        b.marker_text = Some(t);
                        b.marker_raw = raw;
                    }
                }
            }
        }

        // Form controls get synthesized text content. Generated content
        // (`::before` / `::after`) wraps the element's children; counters
        // created by the children live in this element's scope.
        // Text fields, text areas and menus show no generated content (like
        // Blink: only buttons, checkboxes and radios render it).
        let no_generated = match tag {
            "textarea" | "select" | "frameset" => true,
            "input" => !matches!(input_type(doc, node).as_str(), "checkbox" | "radio"),
            _ => false,
        };
        let no_generated = no_generated || style.content_visibility_hidden && !doc.forced_contents.contains(&node) || image_alt.is_some();
        let marker_box = inside_marker_image.zip(style.list_style_image.as_deref()).map(|((w, h), image)| {
            let mut s = ComputedStyle::inherit_from(&style);
            s.display = Display::Inline;
            s.width = rabbithole_style::Length::Px(w);
            s.height = rabbithole_style::Length::Px(h);
            s.content = Content::Items(vec![ContentItem::Image(Box::new(image.clone()))]);
            let mut m = LayoutBox::new(BoxKind::Image, Some(node), Rc::new(s));
            m.bfc_root = true;
            m
        });
        let mut leading = Vec::new();
        leading.extend(marker_box);
        if !no_generated {
            leading.extend(self.build_pseudo(node, PseudoElement::Before, kind == BoxKind::TableRow));
        }
        self.pending.borrow_mut().push(PendingBox { layout: b, leading });
        Some(PreparedElement { tag, style, kind, no_generated, image_alt })
    }

    #[inline(never)]
    fn build_control_children(&self, node: NodeId, tag: &str, style: &Rc<ComputedStyle>) -> Vec<LayoutBox> {
        let doc = self.doc();
        if style.field_sizing_content() {
            let text_like = tag != "input" || matches!(input_type(doc, node).as_str(), "text" | "search" | "url" | "tel" | "email" | "password" | "number");
            if text_like {
                // The box sizes to its text: the width and height the UA
                // sheet (or `cols`/`rows`) gave are dropped.
                let mut s = (**style).clone();
                if tag == "select" || s.ua_default_size & 5 != 0 {
                    s.width = rabbithole_style::Length::Auto;
                }
                if s.ua_default_size & 10 != 0 {
                    s.height = rabbithole_style::Length::Auto;
                }
                self.pending.borrow_mut().last_mut().expect("prepared box").layout.style = Rc::new(s);
            }
        }
        match tag {
            "input" => self.build_input(node, style),
            "select" => {
                let (kids, min_w) = self.build_select(node, style);
                // (Size containment with a `contain-intrinsic-width` sizes
                // the control as if it had no options.)
                let contained = (style.contain_size || style.container_size) && style.contain_intrinsic_width.is_some();
                let min_w = min_w.filter(|_| !style.field_sizing_content() && !contained);
                if let Some(w) = min_w {
                    // Wide enough for the longest option (a menu sizes to
                    // its options, not to the selected one).
                    let mut s = (**style).clone();
                    s.min_width = rabbithole_style::Length::Px(match s.min_width {
                        rabbithole_style::Length::Px(m) => m.max(w),
                        _ => w,
                    });
                    self.pending.borrow_mut().last_mut().expect("prepared box").layout.style = Rc::new(s);
                }
                kids
            }
            "textarea" => {
                // The edited ("dirty") value, else the default value (the
                // text content); the placeholder when empty.
                let value = doc.control_value(node).map(str::to_string).unwrap_or_else(|| doc.text_content(node));
                let mut t;
                if value.is_empty() {
                    let ph = doc.attr(node, "placeholder").unwrap_or("");
                    t = LayoutBox::new(BoxKind::Text, None, self.placeholder_style(node, style));
                    t.text = Some(Rc::from(if ph.is_empty() { "\u{200B}" } else { ph }));
                } else {
                    // A text area shows the spaces and line breaks of its
                    // value whatever `white-space` says (HTML §15.5.14,
                    // as browsers do): only wrapping follows it.
                    use rabbithole_style::WhiteSpace;
                    let preserving = match style.white_space {
                        WhiteSpace::Normal | WhiteSpace::PreLine => Some(WhiteSpace::PreWrap),
                        WhiteSpace::Nowrap => Some(WhiteSpace::Pre),
                        _ => None,
                    };
                    let style = preserving.map_or_else(|| style.clone(), |ws| {
                        let mut s = (**style).clone();
                        s.white_space = ws;
                        Rc::new(s)
                    });
                    t = LayoutBox::new(BoxKind::Text, None, style);
                    t.text = Some(Rc::from(value.as_str()));
                }
                vec![t]
            }
            _ => unreachable!("not a form control"),
        }
    }

    #[inline(never)]
    fn build_alt_text(&self, style: &Rc<ComputedStyle>, alt: Option<&str>) -> Vec<LayoutBox> {
        alt.into_iter().map(|text| Self::text_box(style.clone(), text)).collect()
    }

    fn build_frameset_children(&self, node: NodeId, style: &Rc<ComputedStyle>) -> Vec<LayoutBox> {
        let doc = self.doc();
        let mut children = Vec::new();
        for child in doc.child_elements(node)
            .filter(|&child| matches!(doc.tag(child), Some("frame" | "frameset")))
            .take(crate::frameset::capacity(style)) {
            self.build_element(child, style, false, &mut children);
        }
        children
    }

    #[inline(never)]
    fn finish_element(&self, node: NodeId, prepared: PreparedElement<'a>, mut children: Vec<LayoutBox>, out: &mut Vec<LayoutBox>) {
        let doc = self.doc();
        let PreparedElement { tag, style, kind, no_generated, .. } = prepared;
        let after = if no_generated { None } else { self.build_pseudo(node, PseudoElement::After, kind == BoxKind::TableRow) };
        self.leave_element();
        let PendingBox { layout: mut b, mut leading } = self.pending.borrow_mut().pop().expect("prepared box");
        if !leading.is_empty() {
            leading.append(&mut children);
            children = leading;
        }
        // A run-in is the first inline box of the block it runs into.
        let run_in = if self.run_ins.borrow().is_empty() { None } else { self.run_ins.borrow_mut().remove(&node) };
        if let Some(r) = run_in {
            children.insert(0, r);
            b.run_in_host = true;
        }
        if let Some(af) = after {
            children.push(af);
        }
        if tag == "fieldset" {
            if let Some(c) = children.iter_mut().find(|c| c.flow == Flow::InFlow && c.pseudo.is_none()) {
                c.rendered_legend = c.node.is_some_and(|n| doc.tag(n) == Some("legend"));
            }
        }
        let is_table_part = matches!(
            style.display,
            Display::Table | Display::InlineTable | Display::TableRow | Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup
        ) && b.flow.is_in_flow() || matches!(style.display, Display::Table);
        if !is_table_part {
            children = self.fix_misparented(children, &style, kind == BoxKind::Inline);
        }

        if kind == BoxKind::Inline {
            // Inline boxes keep their inline-level children as a tree. A
            // block-level child splits the inline (CSS 2.1 §9.2.1.1): the
            // inline content before and after it become separate inline
            // boxes of the same element and the block becomes a sibling in
            // the parent, which then wraps the inline runs in anonymous
            // blocks.
            if tag == "ruby" && children.iter().any(|c| c.kind == BoxKind::Inline && c.node.is_some_and(|n| doc.tag(n) == Some("rt"))) {
                children = self.ruby_pairs(children, &style);
            }
            let splits = children.iter().any(LayoutBox::splits_inline);
            if !splits {
                b.children = children;
                b.formatting = Formatting::Inline;
                out.push(b);
                return;
            }
            let mut run: Vec<LayoutBox> = Vec::new();
            let mut parts: Vec<LayoutBox> = Vec::new();
            let make_inline = |kids: Vec<LayoutBox>| {
                let mut part = LayoutBox::new(BoxKind::Inline, b.node, b.style.clone());
                part.flow = b.flow;
                part.children = kids;
                part.formatting = Formatting::Inline;
                // Several boxes for one element: never reused as one.
                part.never_reuse = true;
                part
            };
            for c in children {
                if c.splits_inline() {
                    if !run.is_empty() || parts.is_empty() {
                        parts.push(make_inline(std::mem::take(&mut run)));
                    }
                    let mut c = c;
                    c.never_reuse = true;
                    if style.position == Position::Relative {
                        // A block inside a relatively positioned inline
                        // moves with it: an anonymous block carries the
                        // inline's offsets.
                        let mut s = anonymous_style(&style, Display::Block);
                        s.position = Position::Relative;
                        s.inset = style.inset;
                        let mut w = LayoutBox::new(BoxKind::AnonymousBlock, None, Rc::new(s));
                        w.never_reuse = true;
                        w.children = vec![c];
                        w.formatting = Formatting::Block;
                        c = w;
                    }
                    parts.push(c);
                } else {
                    run.push(c);
                }
            }
            parts.push(make_inline(run));
            // The inline's start edge (margin, border, padding) belongs to
            // its first part and the end edge to its last (the box is
            // sliced, CSS 2.1 §9.2.1.1 / css-break box-decoration-break).
            let inline_parts: Vec<usize> = (0..parts.len()).filter(|&i| parts[i].kind == BoxKind::Inline && parts[i].node == b.node).collect();
            let rtl = style.direction == rabbithole_style::Direction::Rtl;
            for (k, &i) in inline_parts.iter().enumerate() {
                let (first, last) = (k == 0, k + 1 == inline_parts.len());
                // `box-decoration-break: clone` gives every part both
                // edges (CSS Break 3 §5.4).
                if style.box_decoration_clone && !(first && last) && inline_part_is_empty(&parts[i]) {
                    // A fragment without content is not a box fragment to
                    // clone the decoration onto: it generates no line and
                    // has no size between the block-level boxes.
                    let s = std::rc::Rc::make_mut(&mut parts[i].style);
                    s.margin.left = rabbithole_style::Length::ZERO;
                    s.margin.right = rabbithole_style::Length::ZERO;
                    s.padding.left = rabbithole_style::Length::ZERO;
                    s.padding.right = rabbithole_style::Length::ZERO;
                    s.border_width.left = 0.0;
                    s.border_width.right = 0.0;
                    continue;
                }
                if (first && last) || style.box_decoration_clone {
                    continue;
                }
                let s = std::rc::Rc::make_mut(&mut parts[i].style);
                let (cut_left, cut_right) = if rtl { (!last, !first) } else { (!first, !last) };
                if cut_left {
                    s.margin.left = rabbithole_style::Length::ZERO;
                    s.padding.left = rabbithole_style::Length::ZERO;
                    s.border_width.left = 0.0;
                }
                if cut_right {
                    s.margin.right = rabbithole_style::Length::ZERO;
                    s.padding.right = rabbithole_style::Length::ZERO;
                    s.border_width.right = 0.0;
                }
            }
            out.extend(parts);
            return;
        }

        // grid/flex hook: flex and grid containers blockify their children.
        if matches!(style.display, Display::Table | Display::InlineTable) {
            let captions = self.finish_table(&mut b, children);
            out.push(self.wrap_table(b, captions));
            return;
        }
        match kind {
            BoxKind::TableRow => self.finish_row(&mut b, children),
            _ => {
                if matches!(style.display, Display::Flex | Display::InlineFlex) {
                    self.finish_flex(&mut b, children);
                } else if tag=="frameset" || matches!(style.display, Display::Grid | Display::InlineGrid) {
                    self.finish_grid(&mut b, children);
                } else if crate::table::is_row_group(&b) {
                    self.finish_row_group(&mut b, children);
                } else {
                    self.finish_container(&mut b, children, false);
                    // An empty list item with an inside marker: the marker
                    // is its inline content.
                    if b.marker_text.is_some() && b.children.is_empty() && b.items.is_empty() && style.list_style_position == rabbithole_style::ListStylePosition::Inside {
                        b.formatting = Formatting::Inline;
                    }
                    let first_letter = self.ctx.styles.any_first_letter && !matches!(tag, "input" | "select" | "textarea");
                    if let Some(fl) = first_letter.then(|| self.ctx.styles.pseudo(node, PseudoElement::FirstLetter)).flatten() {
                        crate::first_letter::apply(&mut b, fl, self.ctx.fonts);
                    }
                }
            }
        }
        out.push(b);
    }

    fn build_replaced(&self, node: NodeId, tag: &str, style: &Rc<ComputedStyle>) -> Option<LayoutBox> {
        let doc = self.doc();
        // `<video>` shows its poster image (stored under the node too).
        let image = if matches!(tag, "img" | "svg" | "input" | "video" | "canvas" | "object" | "embed" | "iframe" | "frame") { self.ctx.images.get(&node).map(|i| crate::background::oriented(i, style)) } else { None };
        // (A frame has no natural size but the 300x150 default: its `width` and
        // `height` attributes only map to the CSS properties, so `width: auto` or
        // a `revert` gives the default.)
        let framed = matches!(tag, "iframe" | "frame");
        let attr_w = doc.attr(node, "width").and_then(parse_dimension_attr).filter(|_| !framed);
        let attr_h = doc.attr(node, "height").and_then(parse_dimension_attr).filter(|_| !framed);
        let broken = image.as_ref().map(|i| i.broken).unwrap_or(false);
        let mut b = LayoutBox::new(BoxKind::Image, Some(node), style.clone());
        b.image = image;
        if tag == "img" && b.image.is_none() {
            // Loading may be disabled or still pending. Keep a replaced box
            // so CSS/attribute dimensions apply, with alt text as its fallback
            // intrinsic content rather than an invented decoded image size.
            if let Some(alt) = doc.attr(node, "alt").map(str::trim).filter(|s| !s.is_empty()) {
                b.text = Some(Rc::from(alt));
            }
        }
        b.attr_size = (attr_w, attr_h);
        if tag == "img" && broken && doc.attr(node, "alt").is_none() && b.attr_size == (None, None) {
            // No alt at all: a 16×16 broken-image icon.
            b.attr_size = (Some(16.0), Some(16.0));
        }
        b.ratio_only = tag == "svg" && attr_w.is_none() && attr_h.is_none() && b.image.is_some() && (doc.attr(node, "viewBox").is_some() || doc.attr(node, "viewbox").is_some());
        let has_media = b.image.as_ref().map(|i| !i.broken).unwrap_or(false);
        if matches!(tag, "iframe" | "frame" | "video" | "object" | "embed" | "canvas") && !has_media {
            if b.attr_size.0.is_none() {
                b.attr_size.0 = Some(300.0);
            }
            if b.attr_size.1.is_none() {
                b.attr_size.1 = Some(150.0);
            }
        }
        b.bfc_root = true;
        b.flow = match style.position {
            Position::Absolute | Position::Fixed => Flow::Absolute,
            _ => match style.float {
                Float::Left => Flow::FloatLeft,
                Float::Right => Flow::FloatRight,
                Float::None => Flow::InFlow,
            },
        };
        if style.display.is_block_level() && b.flow.is_in_flow() {
            // A block-level image: wrap semantics are handled by the
            // container (it is treated as a block child).
            b.kind = BoxKind::Image;
        }
        Some(b)
    }

    /// Style of the placeholder text of a text field: its `::placeholder`
    /// style (carried in the marker slot for `input` / `textarea`), else
    /// the field's style.
    fn placeholder_style(&self, node: NodeId, style: &Rc<ComputedStyle>) -> Rc<ComputedStyle> {
        self.ctx.styles.pseudo(node, PseudoElement::Marker).cloned().unwrap_or_else(|| style.clone())
    }

    fn text_box(style: Rc<ComputedStyle>, text: &str) -> LayoutBox {
        let mut t = LayoutBox::new(BoxKind::Text, None, style);
        t.text = Some(Rc::from(text));
        t
    }

    // HTML §15.5.6. A text entry with an auto inline size takes its
    // intrinsic width from the primary font even when the value is empty.
    fn size_text_entry(&self, node: NodeId, style: &ComputedStyle) {
        use rabbithole_style::{BoxSizing, Length};
        let vertical = style.writing_mode.is_vertical();
        let (inline_size, start, end) = if vertical {
            (style.height, style.inset.top, style.inset.bottom)
        } else {
            (style.width, style.inset.left, style.inset.right)
        };
        if !inline_size.is_auto() {
            return;
        }
        // Auto-sized, absolutely positioned controls stretch between
        // opposing insets. Keep auto for the positioned layout algorithm.
        if matches!(style.position, Position::Absolute | Position::Fixed)
            && !start.is_auto() && !end.is_auto()
            && matches!(style.justify_self, rabbithole_style::ItemAlign::Auto | rabbithole_style::ItemAlign::Normal | rabbithole_style::ItemAlign::Stretch)
        {
            return;
        }
        let mut size = text_entry_width(self.ctx, node, style);
        if style.box_sizing == BoxSizing::BorderBox {
            size += if vertical { crate::block::vertical_extras(style) } else { crate::block::horizontal_extras(style, 0.0) };
        }
        let mut s = style.clone();
        if vertical {
            s.height = Length::Px(size);
            s.ua_default_size |= 2;
        } else {
            s.width = Length::Px(size);
            s.ua_default_size |= 1;
        }
        self.pending.borrow_mut().last_mut().expect("prepared box").layout.style = Rc::new(s);
    }

    fn build_input(&self, node: NodeId, style: &Rc<ComputedStyle>) -> Vec<LayoutBox> {
        let doc = self.doc();
        let ty = input_type(doc, node);
        if is_text_entry(&ty) && !style.field_sizing_content() {
            self.size_text_entry(node, style);
        }
        let appearance_none = style.appearance == rabbithole_style::Appearance::None;
        let text = match ty.as_str() {
            "submit" => doc.attr(node, "value").unwrap_or("Submit").to_string(),
            "reset" => doc.attr(node, "value").unwrap_or("Reset").to_string(),
            "button" => doc.attr(node, "value").unwrap_or("").to_string(),
            "checkbox" | "radio" | "range" | "color" | "hidden" => return Vec::new(),
            // An image button without an image represents its `alt` text
            // (HTML §4.10.5.1.19).
            "image" => {
                let missing = doc.attr(node, "src").is_none_or(|src| src.trim().is_empty())
                    || self.ctx.images.get(&node).is_some_and(|image| image.broken);
                let alt = doc.attr(node, "alt").map(str::trim).filter(|alt| missing && !alt.is_empty());
                return alt.map(|alt| Self::text_box(style.clone(), alt)).into_iter().collect();
            }
            "file" => {
                // "Choose File" button and the selection label.
                let mut s = ComputedStyle::inherit_from(style);
                s.display = Display::InlineBlock;
                s.white_space = rabbithole_style::WhiteSpace::Pre;
                if !appearance_none {
                    let c = Color::rgb(118, 118, 118);
                    s.border_width = rabbithole_style::Edges::all(1.0);
                    s.border_style = rabbithole_style::Edges::all(rabbithole_style::BorderStyle::Solid);
                    s.border_color = rabbithole_style::Edges::all(c);
                    s.background_color = if style.color_scheme_dark { Color::rgb(107, 107, 107) } else { Color::rgb(239, 239, 239) };
                    s.border_radius = 2.0;
                    s.border_radii = [(rabbithole_style::Length::Px(2.0), rabbithole_style::Length::Px(2.0)); 4];
                    s.padding = rabbithole_style::Edges {
                        top: rabbithole_style::Length::Px(1.0),
                        right: rabbithole_style::Length::Px(6.0),
                        bottom: rabbithole_style::Length::Px(1.0),
                        left: rabbithole_style::Length::Px(6.0),
                    };
                }
                s.margin.right = rabbithole_style::Length::Px(4.0);
                // `::file-selector-button` (the UA sheet gives it the look
                // of a button).
                if let Some(ps) = self.ctx.styles.pseudo(node, PseudoElement::Marker) {
                    s = (**ps).clone();
                    if !matches!(s.display, Display::None | Display::InlineFlex | Display::InlineGrid) {
                        s.display = Display::InlineBlock;
                    }
                }
                if s.display == Display::None {
                    let label = if doc.attr(node, "multiple").is_some() { "No files chosen" } else { "No file chosen" };
                    return vec![Self::text_box(style.clone(), label)];
                }
                let s = Rc::new(s);
                let mut btn = LayoutBox::new(BoxKind::InlineBlock, None, s.clone());
                btn.bfc_root = true;
                let multiple = doc.attr(node, "multiple").is_some();
                self.finish_container(&mut btn, vec![Self::text_box(s, if multiple { "Choose Files" } else { "Choose File" })], false);
                let label = if multiple { "No files chosen" } else { "No file chosen" };
                return vec![btn, Self::text_box(style.clone(), label)];
            }
            "date" | "month" | "week" | "time" | "datetime-local" => {
                let v = doc.control_value(node).unwrap_or("").trim().to_string();
                format_date_value(&ty, &v)
            }
            "password" => doc.control_value(node).map(|v| "\u{2022}".repeat(v.chars().count())).unwrap_or_default(),
            _ => doc.control_value(node).unwrap_or("").to_string(),
        };
        if text.is_empty() {
            if matches!(ty.as_str(), "submit" | "reset" | "button") {
                // An empty button keeps the height of a line.
                return vec![Self::text_box(style.clone(), "\u{200B}")];
            }
            // An empty field keeps one line of height (and its baseline);
            // the placeholder is shown in its own style.
            let ph = doc.attr(node, "placeholder").map(|p| p.replace(['\n', '\r'], "")).unwrap_or_default();
            if !ph.is_empty() {
                return vec![Self::text_box(self.placeholder_style(node, style), &ph)];
            }
            return vec![Self::text_box(style.clone(), "\u{200B}")];
        }
        vec![Self::text_box(style.clone(), &text)]
    }

    /// The menu's children and, for a drop-down, the width (border box
    /// when `box-sizing: border-box`, else content box) fitting its
    /// longest option and the arrow.
    fn build_select(&self, node: NodeId, style: &Rc<ComputedStyle>) -> (Vec<LayoutBox>, Option<f32>) {
        let doc = self.doc();
        let options = doc.select_options(node);
        let label = |o: NodeId| -> String {
            let t = doc.attr(o, "label").map(str::to_string).unwrap_or_else(|| doc.text_content(o));
            t.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let multiple = doc.attr(node, "multiple").is_some();
        let size = doc.attr(node, "size").and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
        if multiple || size > 1 {
            // List box: every option on its own row, selected ones
            // highlighted.
            let mut rows = Vec::new();
            for &o in &options {
                let mut s = ComputedStyle::inherit_from(style);
                s.display = Display::Block;
                s.white_space = rabbithole_style::WhiteSpace::Pre;
                s.padding = rabbithole_style::Edges {
                    top: rabbithole_style::Length::ZERO,
                    right: rabbithole_style::Length::Px(2.0),
                    bottom: rabbithole_style::Length::Px(1.0),
                    left: rabbithole_style::Length::Px(2.0),
                };
                if doc.is_option_selected(o) {
                    s.background_color = if style.color_scheme_dark { Color::rgb(90, 90, 90) } else { Color::rgb(206, 206, 206) };
                }
                if doc.attr(o, "disabled").is_some() {
                    s.color = if style.color_scheme_dark { Color::rgba(255, 255, 255, 102) } else { Color::rgba(16, 16, 16, 77) };
                }
                let s = Rc::new(s);
                let mut row = LayoutBox::new(BoxKind::Block, None, s.clone());
                let text = label(o);
                self.finish_container(&mut row, vec![Self::text_box(s, if text.is_empty() { "\u{200B}" } else { &text })], false);
                rows.push(row);
            }
            if !style.width.is_auto() {
                return (rows, None);
            }
            // Wide enough for the longest option and a scroll bar.
            let font = self.ctx.fonts.select_family_stretch(&style.font_family_list, style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
            let widest = options.iter().map(|&o| self.ctx.fonts.measure(font, style.font_size, &label(o))).fold(0.0f32, f32::max);
            let mut w = widest.ceil() + 4.0 + 16.0;
            if style.box_sizing == rabbithole_style::BoxSizing::BorderBox {
                let px = |l: rabbithole_style::Length| if let rabbithole_style::Length::Px(v) = l { v } else { 0.0 };
                w += px(style.padding.left) + px(style.padding.right) + style.border_width.left + style.border_width.right;
            }
            return (rows, Some(w));
        }
        let chosen = options.iter().copied().rev().find(|&o| doc.is_option_selected(o));
        let text = chosen.map(label).unwrap_or_default();
        let t = Self::text_box(style.clone(), if text.is_empty() { "\u{200B}" } else { &text });
        if !style.width.is_auto() {
            return (vec![t], None);
        }
        let font = self.ctx.fonts.select_family_stretch(&style.font_family_list, style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
        let widest = options.iter().map(|&o| self.ctx.fonts.measure(font, style.font_size, &label(o))).fold(0.0f32, f32::max);
        let arrow = if style.appearance == rabbithole_style::Appearance::None { 0.0 } else { SELECT_ARROW_WIDTH };
        let mut w = widest.ceil() + arrow;
        if style.box_sizing == rabbithole_style::BoxSizing::BorderBox {
            let px = |l: rabbithole_style::Length| if let rabbithole_style::Length::Px(v) = l { v } else { 0.0 };
            w += px(style.padding.left) + px(style.padding.right) + style.border_width.left + style.border_width.right;
        }
        (vec![t], Some(w))
    }

    /// Decide block vs inline formatting for a container and wrap inline
    /// runs in anonymous blocks when the content is mixed.
    pub(crate) fn finish_container(&self, b: &mut LayoutBox, children: Vec<LayoutBox>, blockify: bool) {
        let has_block = children
            .iter()
            .any(|c| c.flow.is_in_flow() && !c.is_inline_level());
        let has_inline = children.iter().any(|c| c.is_inline_level());
        if blockify {
            // Flex column / grid: every element child is a block; text runs
            // become anonymous blocks.
            let mut out = Vec::new();
            let mut run: Vec<LayoutBox> = Vec::new();
            for c in children {
                if c.is_inline_level() && !matches!(c.kind, BoxKind::InlineBlock | BoxKind::Image) {
                    run.push(c);
                } else {
                    self.flush_run(&mut run, &mut out, &b.style, false);
                    let mut c = c;
                    if c.kind == BoxKind::InlineBlock {
                        c.kind = BoxKind::Block;
                    }
                    if c.kind == BoxKind::Inline {
                        // An inline element as a flex item becomes a block.
                        let mut blk = LayoutBox::new(BoxKind::Block, c.node, c.style.clone());
                        blk.bfc_root = true;
                        blk.counter_touch = c.counter_touch;
                        blk.never_reuse = c.never_reuse;
                        blk.built_from = c.built_from.take();
                        blk.counter_io = c.counter_io.take();
                        let kids = std::mem::take(&mut c.children);
                        self.finish_container(&mut blk, kids, false);
                        out.push(blk);
                        continue;
                    }
                    out.push(c);
                }
            }
            self.flush_run(&mut run, &mut out, &b.style, false);
            b.children = out;
            b.formatting = Formatting::Block;
            return;
        }
        if has_inline && !has_block {
            b.formatting = Formatting::Inline;
            let mut items = Vec::new();
            let mut atomics = Vec::new();
            flatten_inline(children, b.node, &mut items, &mut atomics);
            crate::spacing::apply(&mut items);
            b.items = items;
            b.children = atomics;
        } else if has_inline {
            let mut out = Vec::new();
            let mut run: Vec<LayoutBox> = Vec::new();
            for c in children {
                if c.is_inline_level() || (!c.flow.is_in_flow() && !run.is_empty()) {
                    run.push(c);
                } else {
                    self.flush_run(&mut run, &mut out, &b.style, true);
                    out.push(c);
                }
            }
            self.flush_run(&mut run, &mut out, &b.style, true);
            b.children = out;
            b.formatting = Formatting::Block;
        } else {
            b.children = children;
            b.formatting = Formatting::Block;
        }
    }

    /// The contents of a `<ruby>`: each run of base content followed by an
    /// `<rt>` becomes an atomic pair box (CSS Ruby 1, simplified): the
    /// annotation is a block centered over (`ruby-position: under`: under)
    /// the base, both with lines as tall as their glyphs, and the pair takes
    /// its baseline from the base. Content after the last `<rt>` stays
    /// inline.
    fn ruby_pairs(&self, children: Vec<LayoutBox>, ruby_style: &Rc<ComputedStyle>) -> Vec<LayoutBox> {
        let doc = self.doc();
        let is_rt = |c: &LayoutBox| c.kind == BoxKind::Inline && c.pseudo.is_none() && c.node.is_some_and(|n| doc.tag(n) == Some("rt"));
        let mut out = Vec::new();
        let mut base: Vec<LayoutBox> = Vec::new();
        for c in children {
            if is_rt(&c) {
                let b = std::mem::take(&mut base);
                out.push(self.ruby_pair(b, c, ruby_style));
            } else {
                base.push(c);
            }
        }
        out.extend(base);
        out
    }

    fn ruby_pair(&self, mut base: Vec<LayoutBox>, mut rt: LayoutBox, ruby_style: &Rc<ComputedStyle>) -> LayoutBox {
        let mut ps = ComputedStyle::inherit_from(ruby_style);
        ps.display = Display::InlineBlock;
        ps.line_height_tight = true;
        ps.text_align = rabbithole_style::TextAlign::Center;
        ps.white_space = rabbithole_style::WhiteSpace::Nowrap;
        let ps = Rc::new(ps);
        let mut pair = LayoutBox::new(BoxKind::InlineBlock, None, ps.clone());
        pair.bfc_root = true;
        pair.counter_touch = true;
        pair.ruby = 1;
        // Whitespace around a base does not count.
        while base.first().is_some_and(is_whitespace_text) {
            base.remove(0);
        }
        while base.last().is_some_and(is_whitespace_text) {
            base.pop();
        }
        let mut cache = HashMap::new();
        for c in &mut base {
            tighten(c, &mut cache);
        }
        let mut bs = ComputedStyle::inherit_from(&ps);
        bs.display = Display::Block;
        let mut bblk = LayoutBox::new(BoxKind::AnonymousBlock, None, Rc::new(bs));
        bblk.ruby = 2;
        self.finish_container(&mut bblk, base, false);
        if bblk.items.is_empty() && bblk.children.is_empty() {
            // An empty base still gives the pair a line (and a baseline).
            let mut t = LayoutBox::new(BoxKind::Text, None, bblk.style.clone());
            t.text = Some(Rc::from("\u{200B}"));
            self.finish_container(&mut bblk, vec![t], false);
        }
        let mut rs = (*rt.style).clone();
        rs.display = Display::Block;
        rs.line_height_tight = true;
        // Size, layout and paint containment do not apply to internal ruby
        // boxes.
        rs.contain_size = false;
        rs.contain_layout = false;
        rs.contain_paint = false;
        rs.text_align = rabbithole_style::TextAlign::Center;
        rs.white_space = rabbithole_style::WhiteSpace::Nowrap;
        let mut ablk = LayoutBox::new(BoxKind::Block, rt.node, Rc::new(rs));
        ablk.counter_touch = true;
        let mut kids = std::mem::take(&mut rt.children);
        for c in &mut kids {
            tighten(c, &mut cache);
        }
        self.finish_container(&mut ablk, kids, false);
        // `over` is the line's over side: the logical top, except in
        // `vertical-lr` (laid out turned) where it is the logical bottom.
        let under = ruby_style.ruby_under != (ruby_style.writing_mode == rabbithole_style::WritingMode::VerticalLr);
        pair.children = if under { vec![bblk, ablk] } else { vec![ablk, bblk] };
        pair.formatting = Formatting::Block;
        pair
    }

    /// Wrap an inline run in an anonymous block (dropping whitespace-only runs).
    fn flush_run(&self, run: &mut Vec<LayoutBox>, out: &mut Vec<LayoutBox>, parent_style: &Rc<ComputedStyle>, flow: bool) {
        if run.is_empty() {
            return;
        }
        let run = std::mem::take(run);
        let only_ws = run.iter().all(|c| match c.kind {
            // (Only collapsible white space: a no-break space is content.)
            BoxKind::Text => c.text.as_deref().map(|t| t.chars().all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c'))).unwrap_or(true),
            _ => !c.flow.is_in_flow(),
        });
        if only_ws {
            // Keep out-of-flow boxes, drop the whitespace.
            for c in run.into_iter().filter(|c| !c.flow.is_in_flow()) {
                out.push(c);
            }
            return;
        }
        let mut anon_style = ComputedStyle::inherit_from(parent_style);
        // `text-indent` only affects the first formatted line of the
        // element: an anonymous block after another block is not it.
        if flow && parent_style.text_indent_flags == 0 && out.iter().any(|c| c.flow.is_in_flow()) {
            anon_style.text_indent = rabbithole_style::Length::ZERO;
        }
        // `text-overflow` applies to the block container's lines, also to
        // those an anonymous block holds for it (CSS Overflow 3 §6.1). The
        // box never clips: the line layout asks this of anonymous boxes only.
        if parent_style.text_overflow != rabbithole_style::TextOverflow::Clip
            && (parent_style.overflow_x.clips() || parent_style.overflow_y.clips())
            && !matches!(parent_style.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
        {
            anon_style.text_overflow = parent_style.text_overflow.clone();
        }
        let style = Rc::new(anon_style);
        let mut anon = LayoutBox::new(BoxKind::AnonymousBlock, None, style);
        anon.formatting = Formatting::Inline;
        let mut items = Vec::new();
        let mut atomics = Vec::new();
        flatten_inline(run, parent_style_node(out), &mut items, &mut atomics);
        crate::spacing::apply(&mut items);
        anon.items = items;
        anon.children = atomics;
        out.push(anon);
    }

    // grid/flex hook
    fn finish_flex(&self, b: &mut LayoutBox, children: Vec<LayoutBox>) {
        self.finish_container(b, children, true);
        b.formatting = Formatting::Flex;
        // Items are laid out and painted in order-modified document order.
        b.children.sort_by_key(|c| c.style.order);
        for c in &mut b.children {
            if c.flow.is_in_flow() || c.flow.is_float() {
                // Floats do not float inside flex containers.
                c.flow = Flow::InFlow;
                c.bfc_root = true;
            }
        }
    }

    // grid/flex hook
    fn finish_grid(&self, b: &mut LayoutBox, children: Vec<LayoutBox>) {
        self.finish_container(b, children, true);
        b.formatting = Formatting::Grid;
        b.children.sort_by_key(|c| c.style.order);
        for c in &mut b.children {
            if c.flow.is_in_flow() || c.flow.is_float() {
                c.flow = Flow::InFlow;
                c.bfc_root = true;
            }
        }
    }

    /// Table box fix-up (CSS 2.1 §17.2.1): rows, row groups and columns
    /// stay; runs of anything else get an anonymous row (with anonymous
    /// cells). Captions are returned for the wrapper box.
    fn finish_table(&self, b: &mut LayoutBox, children: Vec<LayoutBox>) -> Vec<LayoutBox> {
        // Intrinsic sizing sees the grid before collapsed borders are
        // resolved. Its used padding is zero in the collapsing model.
        let no_padding = rabbithole_style::Edges::all(rabbithole_style::Length::ZERO);
        if b.style.border_collapse && b.style.padding != no_padding {
            Rc::make_mut(&mut b.style).padding = no_padding;
        }
        let mut out = Vec::new();
        let mut captions = Vec::new();
        let mut stray: Vec<LayoutBox> = Vec::new();
        for c in children {
            if crate::table::is_caption(&c) {
                self.flush_stray_row(&mut stray, &mut out, &b.style);
                captions.push(c);
            } else if (c.kind == BoxKind::TableRow && c.flow.is_in_flow()) || crate::table::is_row_group(&c) || crate::table::is_column(&c) {
                self.flush_stray_row(&mut stray, &mut out, &b.style);
                out.push(c);
            } else {
                stray.push(c);
            }
        }
        self.flush_stray_row(&mut stray, &mut out, &b.style);
        b.children = out;
        b.formatting = Formatting::Table;
        b.bfc_root = true;
        // A container that sizes the table as its item reads its borders
        // before the table is laid out. (The table of a pseudo-element has
        // no other record of its own ones.)
        if b.style.border_collapse && b.pseudo.is_none() && b.node.is_some() {
            crate::table::resolve_collapsed_borders(self.ctx, b);
        }
        captions
    }

    /// Row group fix-up: runs of non-rows get an anonymous row.
    fn finish_row_group(&self, b: &mut LayoutBox, children: Vec<LayoutBox>) {
        let mut out = Vec::new();
        let mut stray: Vec<LayoutBox> = Vec::new();
        for c in children {
            if c.kind == BoxKind::TableRow && c.flow.is_in_flow() {
                self.flush_stray_row(&mut stray, &mut out, &b.style);
                out.push(c);
            } else if crate::table::is_column(&c) {
            } else {
                stray.push(c);
            }
        }
        self.flush_stray_row(&mut stray, &mut out, &b.style);
        b.children = out;
        b.formatting = Formatting::Block;
    }

    /// Wrap a run of non-row children of a table / row group in an
    /// anonymous row (dropping white space only runs).
    fn flush_stray_row(&self, stray: &mut Vec<LayoutBox>, out: &mut Vec<LayoutBox>, parent_style: &Rc<ComputedStyle>) {
        if stray.is_empty() {
            return;
        }
        let kids = std::mem::take(stray);
        if kids.iter().all(is_whitespace_text) {
            return;
        }
        let style = Rc::new(anonymous_style(parent_style, Display::TableRow));
        let mut row = LayoutBox::new(BoxKind::TableRow, None, style);
        self.finish_row(&mut row, kids);
        out.push(row);
    }

    /// Row fix-up: runs of non-cells get an anonymous cell.
    fn finish_row(&self, b: &mut LayoutBox, children: Vec<LayoutBox>) {
        let mut out = Vec::new();
        let mut stray: Vec<LayoutBox> = Vec::new();
        for c in children {
            if c.kind == BoxKind::TableCell && c.flow.is_in_flow() {
                if !stray.is_empty() {
                    let kids = std::mem::take(&mut stray);
                    if !kids.iter().all(is_whitespace_text) {
                        out.push(self.anon_cell(kids, &b.style));
                    }
                }
                out.push(c);
            } else if crate::table::is_column(&c) {
            } else {
                stray.push(c);
            }
        }
        if !stray.is_empty() && !stray.iter().all(is_whitespace_text) {
            let kids = std::mem::take(&mut stray);
            out.push(self.anon_cell(kids, &b.style));
        }
        b.children = out;
        b.formatting = Formatting::TableRow;
    }

    fn anon_cell(&self, kids: Vec<LayoutBox>, row_style: &Rc<ComputedStyle>) -> LayoutBox {
        let style = Rc::new(anonymous_style(row_style, Display::TableCell));
        let mut cell = LayoutBox::new(BoxKind::TableCell, None, style);
        cell.bfc_root = true;
        self.finish_container(&mut cell, kids, false);
        cell
    }

    /// Generate missing table parents (CSS 2.1 §17.2.1 step 2) for table
    /// parts outside a table: consecutive cells get an anonymous row and
    /// runs of rows / row groups / captions an anonymous table (inline
    /// table inside inline boxes). Stray columns are dropped.
    pub(crate) fn fix_misparented(&self, children: Vec<LayoutBox>, parent_style: &Rc<ComputedStyle>, inline_parent: bool) -> Vec<LayoutBox> {
        let internal = |c: &LayoutBox| {
            c.flow.is_in_flow()
                && (c.kind == BoxKind::TableCell
                    || c.kind == BoxKind::TableRow
                    || crate::table::is_row_group(c)
                    || crate::table::is_caption(c)
                    || crate::table::is_column(c))
        };
        if !children.iter().any(|c| internal(c)) {
            return children;
        }
        let mut out = Vec::new();
        let mut run: Vec<LayoutBox> = Vec::new();
        let mut pending_ws: Vec<LayoutBox> = Vec::new();
        let flush = |run: &mut Vec<LayoutBox>, out: &mut Vec<LayoutBox>| {
            if run.is_empty() {
                return;
            }
            let kids = std::mem::take(run);
            let display = if inline_parent { Display::InlineTable } else { Display::Table };
            let style = Rc::new(anonymous_style(parent_style, display));
            let kind = if inline_parent { BoxKind::InlineBlock } else { BoxKind::Table };
            let mut table = LayoutBox::new(kind, None, style.clone());
            table.bfc_root = true;
            // Consecutive cells first get an anonymous row.
            let mut grouped: Vec<LayoutBox> = Vec::new();
            let mut cells: Vec<LayoutBox> = Vec::new();
            for k in kids {
                if k.kind == BoxKind::TableCell {
                    cells.push(k);
                } else {
                    if !cells.is_empty() {
                        let mut row = LayoutBox::new(BoxKind::TableRow, None, Rc::new(anonymous_style(&style, Display::TableRow)));
                        self.finish_row(&mut row, std::mem::take(&mut cells));
                        grouped.push(row);
                    }
                    if !crate::table::is_column(&k) {
                        grouped.push(k);
                    }
                }
            }
            if !cells.is_empty() {
                let mut row = LayoutBox::new(BoxKind::TableRow, None, Rc::new(anonymous_style(&style, Display::TableRow)));
                self.finish_row(&mut row, cells);
                grouped.push(row);
            }
            let captions = self.finish_table(&mut table, grouped);
            out.push(self.wrap_table(table, captions));
        };
        for c in children {
            if internal(&c) {
                // White space between table parts is dropped.
                pending_ws.clear();
                run.push(c);
            } else if is_whitespace_text(&c) && !run.is_empty() {
                pending_ws.push(c);
            } else {
                flush(&mut run, &mut out);
                out.append(&mut pending_ws);
                out.push(c);
            }
        }
        flush(&mut run, &mut out);
        out.append(&mut pending_ws);
        out
    }

    /// Put a table with captions inside a table wrapper box (CSS 2.1
    /// §17.4): the wrapper takes the table's margins and positioning, the
    /// table keeps borders, padding and backgrounds.
    fn wrap_table(&self, mut table: LayoutBox, captions: Vec<LayoutBox>) -> LayoutBox {
        if captions.is_empty() {
            return table;
        }
        let ts = table.style.clone();
        let mut ws = (*ts).clone();
        ws.border_width = rabbithole_style::Edges::all(0.0);
        ws.border_style = rabbithole_style::Edges::all(rabbithole_style::BorderStyle::None);
        ws.padding = rabbithole_style::Edges::all(rabbithole_style::Length::ZERO);
        ws.background_color = rabbithole_gfx::Color::TRANSPARENT;
        ws.background_layers.clear();
        ws.background_image = None;
        ws.box_shadow.clear();
        ws.outline_width = 0.0;
        ws.outline_style = rabbithole_style::BorderStyle::None;
        ws.width = rabbithole_style::Length::Auto;
        ws.height = rabbithole_style::Length::Auto;
        ws.min_width = rabbithole_style::Length::Auto;
        ws.max_width = rabbithole_style::Length::Auto;
        ws.min_height = rabbithole_style::Length::Auto;
        ws.max_height = rabbithole_style::Length::Auto;
        ws.box_sizing = rabbithole_style::BoxSizing::ContentBox;
        ws.display = if ts.display == Display::InlineTable { Display::InlineBlock } else { Display::Block };
        let mut inner = (*ts).clone();
        inner.margin = rabbithole_style::Edges::all(rabbithole_style::Length::ZERO);
        inner.position = Position::Static;
        inner.inset = rabbithole_style::Edges::all(rabbithole_style::Length::Auto);
        inner.float = Float::None;
        inner.clear = rabbithole_style::Clear::None;
        inner.z_index = None;
        inner.transform.clear();
        inner.opacity = 1.0;
        // The wrapper filters the table and caption as one group.
        inner.filters.clear();
        let mut wrapper = LayoutBox::new(if table.kind == BoxKind::InlineBlock { BoxKind::InlineBlock } else { BoxKind::Block }, table.node, Rc::new(ws));
        wrapper.flow = table.flow;
        wrapper.bfc_root = true;
        wrapper.formatting = Formatting::TableWrapper;
        table.flow = Flow::InFlow;
        table.kind = BoxKind::Table;
        table.style = Rc::new(inner);
        let (top, bottom): (Vec<LayoutBox>, Vec<LayoutBox>) = captions.into_iter().partition(|c| !c.style.caption_side_bottom);
        wrapper.children.extend(top);
        wrapper.children.push(table);
        wrapper.children.extend(bottom);
        wrapper
    }
}

/// Give the text of a ruby base or annotation lines as tall as its glyphs.
fn tighten(b: &mut LayoutBox, cache: &mut HashMap<*const ComputedStyle, Rc<ComputedStyle>>) {
    if !matches!(b.kind, BoxKind::Text | BoxKind::Inline | BoxKind::LineBreak) {
        return;
    }
    if !b.style.line_height_tight {
        let key = Rc::as_ptr(&b.style);
        let s = cache
            .entry(key)
            .or_insert_with(|| {
                let mut s = (*b.style).clone();
                s.line_height_tight = true;
                Rc::new(s)
            })
            .clone();
        b.style = s;
    }
    for c in &mut b.children {
        tighten(c, cache);
    }
}

fn is_whitespace_text(c: &LayoutBox) -> bool {
    c.kind == BoxKind::Text && c.text.as_deref().map(|t| t.chars().all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c'))).unwrap_or(true)
}

/// Style of an anonymous table box: inherits from the parent, with the
/// given display.
fn anonymous_style(parent: &ComputedStyle, display: Display) -> ComputedStyle {
    let mut s = ComputedStyle::inherit_from(parent);
    s.display = display;
    s
}

/// Width reserved for the drop-down arrow of a `<select>` (painted by the
/// display list at the right of the content box).
pub(crate) const SELECT_ARROW_WIDTH: f32 = 20.0;

/// Whether an `<input>` of this type is a line of text `size` characters wide.
pub(crate) fn is_text_entry(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "tel" | "url" | "email" | "password")
}

/// The content width of a text entry sized by its `size` attribute, whatever
/// its value or placeholder.
pub(crate) fn text_entry_width(ctx: &LayoutContext, node: NodeId, style: &ComputedStyle) -> f32 {
    let columns = ctx.doc.attr(node, "size").and_then(|s| {
        let s = s.trim_start_matches([' ', '\t', '\r', '\n', '\x0c']);
        let s = s.strip_prefix('+').unwrap_or(s);
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        s[..digits].parse::<u32>().ok().filter(|&n| n > 0)
    }).unwrap_or(20);
    let font = ctx.fonts.select_family_stretch(&style.font_family_list, style.font_family, style.font_weight, style.is_italic(), style.font_stretch_percent());
    ctx.fonts.text_entry_width(font, style.font_size, columns)
}

/// The `type` of an `<input>`, lower-cased (`text` when missing or
/// unknown).
pub(crate) fn input_type(doc: &Document, node: NodeId) -> String {
    const KNOWN: &[&str] = &[
        "hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range", "color", "checkbox", "radio",
        "file", "submit", "image", "reset", "button",
    ];
    let t = doc.attr(node, "type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
    if KNOWN.contains(&t.as_str()) {
        t
    } else {
        "text".into()
    }
}

/// What a date/time field shows: its value in the en-US format, or the
/// format mask when empty.
fn format_date_value(ty: &str, v: &str) -> String {
    let parts: Vec<&str> = v.split(['-', 'T', ':', 'W']).collect();
    let time = |h: &str, m: &str| -> Option<String> {
        let h: u32 = h.parse().ok()?;
        let m: u32 = m.get(..2)?.parse().ok()?;
        let (h12, ampm) = match h {
            0 => (12, "AM"),
            1..=11 => (h, "AM"),
            12 => (12, "PM"),
            _ => (h - 12, "PM"),
        };
        Some(format!("{h12:02}:{m:02} {ampm}"))
    };
    let date = |y: &str, mo: &str, d: &str| -> Option<String> {
        let (y, mo, d): (u32, u32, u32) = (y.parse().ok()?, mo.parse().ok()?, d.parse().ok()?);
        Some(format!("{mo:02}/{d:02}/{y:04}"))
    };
    let shown = match ty {
        "date" if parts.len() == 3 => date(parts[0], parts[1], parts[2]),
        "time" if parts.len() >= 2 => time(parts[0], parts[1]),
        "datetime-local" if parts.len() >= 5 => date(parts[0], parts[1], parts[2]).zip(time(parts[3], parts[4])).map(|(d, t)| format!("{d}, {t}")),
        "month" if parts.len() == 2 => {
            const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
            parts[1].parse::<usize>().ok().filter(|m| (1..=12).contains(m)).map(|m| format!("{} {}", MONTHS[m - 1], parts[0]))
        }
        "week" if v.contains("-W") => {
            let (y, w) = v.split_once("-W").unwrap_or(("", ""));
            Some(format!("Week {w}, {y}"))
        }
        _ => None,
    };
    shown.unwrap_or_else(|| {
        match ty {
            "date" => "mm/dd/yyyy",
            "time" => "--:-- --",
            "datetime-local" => "mm/dd/yyyy, --:-- --",
            "month" => "--------- ----",
            _ => "Week --, ----",
        }
        .to_string()
    })
}

/// A copy of `style` without borders and padding (rows, row groups and
/// columns cannot have them).
fn without_box_edges(style: &ComputedStyle) -> ComputedStyle {
    let mut s = style.clone();
    s.border_width = rabbithole_style::Edges::all(0.0);
    s.padding = rabbithole_style::Edges::all(rabbithole_style::Length::ZERO);
    s
}

fn parent_style_node(_out: &[LayoutBox]) -> Option<NodeId> {
    None
}

/// Flatten an inline subtree into `items`, moving atomic boxes to `atomics`.
fn flatten_inline(children: Vec<LayoutBox>, container_node: Option<NodeId>, items: &mut Vec<InlineItem>, atomics: &mut Vec<LayoutBox>) {
    for c in children {
        flatten_one(c, container_node, items, atomics);
    }
}

fn flatten_one(mut c: LayoutBox, elem: Option<NodeId>, items: &mut Vec<InlineItem>, atomics: &mut Vec<LayoutBox>) {
    match c.flow {
        Flow::FloatLeft | Flow::FloatRight => {
            atomics.push(c);
            items.push(InlineItem::Float(atomics.len() - 1));
            return;
        }
        Flow::Absolute => {
            atomics.push(c);
            items.push(InlineItem::Absolute(atomics.len() - 1));
            return;
        }
        Flow::InFlow => {}
    }
    match c.kind {
        BoxKind::Text => {
            if let Some(t) = c.text.take() {
                items.push(InlineItem::Text {
                    text: t,
                    style: c.style.clone(),
                    node: c.node,
                    elem,
                });
            }
        }
        BoxKind::LineBreak if c.style.clear != rabbithole_style::Clear::None => items.push(InlineItem::ClearBreak(c.style.clear)),
        BoxKind::LineBreak => items.push(InlineItem::Break),
        BoxKind::Inline => {
            let node = c.node;
            items.push(InlineItem::Open {
                node,
                style: c.style.clone(),
            });
            let kids = std::mem::take(&mut c.children);
            flatten_inline(kids, node.or(elem), items, atomics);
            items.push(InlineItem::Close);
        }
        _ => {
            // Atomic inline-level box (inline-block, image, table-as-inline...)
            atomics.push(c);
            items.push(InlineItem::Atomic(atomics.len() - 1));
        }
    }
}

fn parse_dimension_attr(v: &str) -> Option<f32> {
    let v = v.trim();
    if v.ends_with('%') {
        return None;
    }
    let num: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    num.parse::<f32>().ok().filter(|n| *n >= 0.0)
}

/// Marker text for a list item: bullet or counter (with trailing ". ").
impl Builder<'_> {
    /// Marker text for a list item: a bullet, or the `list-item` counter in
    /// the item's list style (with its suffix); `::marker { content }`
    /// replaces it.
    fn list_marker_text(&self, node: NodeId, style: &ComputedStyle) -> Option<(Rc<str>, bool)> {
        let counters = self.counters.borrow();
        if let Some(ms) = self.ctx.styles.pseudo(node, PseudoElement::Marker) {
            if matches!(ms.content, Content::None) {
                return None;
            }
            if let Content::Items(items) = &ms.content {
                let mut text = String::new();
                for item in items {
                    match item {
                        ContentItem::String(s) => text.push_str(s),
                        ContentItem::Attr(name) => text.push_str(self.doc().attr(node, name).unwrap_or("")),
                        ContentItem::OpenQuote => text.push_str(&self.quotes.borrow_mut().open(&ms.quotes)),
                        ContentItem::CloseQuote => text.push_str(&self.quotes.borrow_mut().close(&ms.quotes)),
                        ContentItem::NoOpenQuote => self.quotes.borrow_mut().no_open(),
                        ContentItem::NoCloseQuote => self.quotes.borrow_mut().no_close(),
                        ContentItem::Counter(name, ls) => text.push_str(&self.counter_text(ms, ls, counters.value(name))),
                        ContentItem::Counters(name, sep, ls) => {
                            let parts: Vec<String> = counters.values(name).iter().map(|v| self.counter_text(ms, ls, *v)).collect();
                            text.push_str(&parts.join(sep));
                        }
                        _ => {}
                    }
                }
                self.used_counters.set(true);
                return Some((Rc::from(text.as_str()), true));
            }
        }
        let authored = &self.ctx.styles.counter_styles;
        let number = i64::from(counters.value("list-item"));
        let text = match style.list_style_type {
            ListStyleType::None => return None,
            ListStyleType::Disc => return Some((Rc::from("•"), false)),
            ListStyleType::Circle => return Some((Rc::from("◦"), false)),
            ListStyleType::Square => return Some((Rc::from("▪"), false)),
            ListStyleType::Str => return Some((Rc::from(style.list_style_name().map_or("", |n| &**n)), true)),
            ListStyleType::Named if style.list_style_name().is_some_and(|n| n.starts_with('\0')) => {
                let CounterStyleRef::Symbols(system, symbols) = style.list_style_ref() else { return None };
                let body = rabbithole_style::counter_style::symbols_text(&system, &symbols, number).unwrap_or_default();
                (body, false)
            }
            ListStyleType::Named => rabbithole_style::counter_style::styled_marker_text(style.list_style_name().map_or("decimal", |n| &**n), number, authored, Some(style)),
            other => rabbithole_style::counter_style::styled_marker_text(other.css_name(), number, authored, Some(style)),
        };
        self.used_counters.set(true);
        Some((Rc::from(text.0.as_str()), text.1))
    }

    /// The text of a counter value in a counter style.
    fn counter_text(&self, context: &ComputedStyle, style: &CounterStyleRef, value: i32) -> String {
        let authored = &self.ctx.styles.counter_styles;
        let value = i64::from(value);
        match style {
            CounterStyleRef::Type(ListStyleType::None) => String::new(),
            CounterStyleRef::Type(ListStyleType::Disc) => "•".into(),
            CounterStyleRef::Type(ListStyleType::Circle) => "◦".into(),
            CounterStyleRef::Type(ListStyleType::Square) => "▪".into(),
            CounterStyleRef::Type(t) => rabbithole_style::counter_style::styled_counter_text(t.css_name(), value, authored, context),
            CounterStyleRef::Named(n) => rabbithole_style::counter_style::styled_counter_text(n, value, authored, context),
            CounterStyleRef::Symbols(system, symbols) => rabbithole_style::counter_style::symbols_text(system, symbols, value).unwrap_or_default(),
        }
    }
}

/// An image at a resolution (dppx): its natural size divided by it (None
/// for zero, an infinite size).
fn at_resolution(img: &std::sync::Arc<rabbithole_gfx::Image>, res: f32) -> Option<std::sync::Arc<rabbithole_gfx::Image>> {
    if (res - 1.0).abs() < 1e-6 {
        return Some(img.clone());
    }
    if res <= 0.0 || !res.is_finite() {
        return None;
    }
    let (w, h) = img.natural_size();
    Some(std::sync::Arc::new((**img).clone().with_natural_size((w / res).round() as u32, (h / res).round() as u32)))
}

/// Whether a part of an inline split by a block holds nothing that could
/// carry decoration: no text beyond collapsible white space, no replaced or
/// atomic content, and only nested inlines that are themselves empty and
/// undecorated.
fn inline_part_is_empty(part: &LayoutBox) -> bool {
    part.children.iter().all(|c| match c.kind {
        BoxKind::Text => c.style.white_space.collapses() && c.text.as_deref().is_some_and(|t| t.trim().is_empty()),
        BoxKind::Inline => {
            let s = &c.style;
            s.border_width.left == 0.0
                && s.border_width.right == 0.0
                && s.padding.left.resolve_or_zero(0.0) == 0.0
                && s.padding.right.resolve_or_zero(0.0) == 0.0
                && s.margin.left.resolve_or_zero(0.0) == 0.0
                && s.margin.right.resolve_or_zero(0.0) == 0.0
                && inline_part_is_empty(c)
        }
        _ => false,
    })
}
