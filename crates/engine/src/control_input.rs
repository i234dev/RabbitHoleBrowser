//! What the pointer and the keyboard do to sliders, number fields, radio
//! buttons and closed drop-downs, as their default actions.

use std::time::{Duration, Instant};

use rabbithole_dom::{input_value, Document, NodeId};
use rabbithole_script::HostEnv;
use rabbithole_style::{Appearance, Direction, WritingMode};

use crate::scripting::{input_init, plain_init, EngineEnv, ScriptOutcome};
use crate::{Engine, Modifiers, Page};

/// Pause after which typing in a drop-down starts a new word.
const TYPEAHEAD_PAUSE: Duration = Duration::from_secs(1);

/// State between the events of one gesture or one typed word.
#[derive(Debug, Clone, Default)]
pub(crate) struct ControlInput {
    /// The slider held by the pointer, with its value at the press.
    slider: Option<(NodeId, String)>,
    typed: Option<(NodeId, String, Instant)>,
}

/// The default action a key had on a control.
pub enum ControlKey {
    Done(ScriptOutcome),
    /// The embedder shows the list of this drop-down.
    OpenList,
}

fn input_type(doc: &Document, node: NodeId) -> Option<String> {
    doc.is_element(node, "input").then(|| doc.attr(node, "type").map(str::to_ascii_lowercase).unwrap_or_default())
}

fn usable(doc: &Document, node: NodeId) -> bool {
    doc.is_connected(node) && !doc.is_inert(node) && !doc.form_control_disabled(node)
}

/// The number in `text`, sanitized as a slider's value.
fn slider_value(doc: &Document, node: NodeId, text: &str) -> String {
    let attr = |name: &str| doc.attr(node, name).map(str::to_string);
    input_value::sanitize("range", text, &attr)
}

fn bounds(doc: &Document, node: NodeId) -> (f64, f64) {
    let number = |name, or| doc.attr(node, name).and_then(input_value::parse_float).unwrap_or(or);
    let min = number("min", 0.0);
    (min, number("max", 100.0).max(min))
}

/// (One laid out lying down is upright on the screen.)
fn is_tall(mode: WritingMode, w: f32, h: f32) -> bool {
    mode != WritingMode::HorizontalTb || h > w * 1.5
}

/// A finger on a slider. It takes the thumb along once it moves along the
/// track; one that moves across it is the browser's, to scroll.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Slide {
    node: NodeId,
    from: (f32, f32),
    tall: bool,
}

/// How far (CSS px) the finger goes before that is decided.
const SLIDE_SLOP: f32 = 8.0;

impl Slide {
    /// For a finger that goes down on `node` at viewport point `from`.
    pub(crate) fn begin(page: &Page, node: NodeId, from: (f32, f32)) -> Option<Slide> {
        page.upright_slider(node).map(|tall| Slide { node, from, tall })
    }

    /// Is the thumb this finger's?
    pub(crate) fn holds(&self, page: &Page) -> bool {
        page.pointer.controls.slider.as_ref().is_some_and(|s| s.0 == self.node)
    }

    /// Whether the finger, now at `at`, moved along the track. `None`: not
    /// far enough to say.
    fn along(&self, at: (f32, f32)) -> Option<bool> {
        let (dx, dy) = ((at.0 - self.from.0).abs(), (at.1 - self.from.1).abs());
        (dx.hypot(dy) > SLIDE_SLOP).then_some(if self.tall { dy > dx } else { dx > dy })
    }
}

impl Page {
    /// Is `node` a slider? It takes no typed text, unlike the other fields.
    pub fn is_slider(&self, node: NodeId) -> bool {
        input_type(&self.doc, node).as_deref() == Some("range")
    }

    pub fn slider_held(&self) -> bool {
        self.pointer.controls.slider.is_some()
    }

    /// Does the track of the slider at `node` run up and down the screen?
    /// `None`: it is no slider, or none that can be used.
    pub(crate) fn upright_slider(&self, node: NodeId) -> Option<bool> {
        if !self.is_slider(node) || !usable(&self.doc, node) {
            return None;
        }
        let b = self.layout.box_of(&self.doc, node)?;
        Some(is_tall(b.style.writing_mode, b.content_rect.w, b.content_rect.h))
    }

    fn slider_now(&self, node: NodeId) -> String {
        slider_value(&self.doc, node, self.doc.control_value(node).unwrap_or(""))
    }

    /// The value of a slider pointed at viewport `(x, y)`: the thumb's
    /// centre follows the pointer along the track.
    fn slider_at(&mut self, engine: &Engine, node: NodeId, x: f32, y: f32) -> Option<String> {
        let (dx, dy) = EngineEnv { engine, page: self }.mouse_offset(node, x, y)?;
        let b = self.layout.box_of(&self.doc, node)?;
        let style = b.style.clone();
        let (w, h) = (b.content_rect.w, b.content_rect.h);
        let upright = style.writing_mode != WritingMode::HorizontalTb;
        let tall = is_tall(style.writing_mode, w, h);
        // (The box of a vertical one is laid out lying down: the track runs
        // along its width, while the pointer moves on the screen.)
        let (length, across, edge) = if tall && !upright { (h, w, b.rect.h - h) } else { (w, h, b.rect.w - w) };
        let (offset, border) = if tall { (dy, style.border_width.top) } else { (dx, style.border_width.left) };
        let at = offset + border - edge / 2.0;
        let thumb = if style.appearance == Appearance::None {
            let own = self.styles.pseudo(node, rabbithole_css::PseudoElement::Marker);
            own.and_then(|s| s.width.resolve(length)).unwrap_or(16.0)
        } else {
            across.clamp(8.0, 16.0)
        };
        let mut t = f64::from((at - thumb / 2.0) / (length - thumb).max(1.0)).clamp(0.0, 1.0);
        // A box that is only tall has its minimum at the bottom.
        if tall && !upright {
            t = 1.0 - t;
        }
        if (style.direction == Direction::Rtl) != (style.writing_mode == WritingMode::SidewaysLr) {
            t = 1.0 - t;
        }
        let (min, max) = bounds(&self.doc, node);
        Some(slider_value(&self.doc, node, &input_value::float_to_string(min + t * (max - min))))
    }
}

impl Engine {
    /// Give a control the value the user chose, with `input` when it differs.
    fn set_by_user(&self, page: &mut Page, out: &mut ScriptOutcome, node: NodeId, value: &str) -> bool {
        page.doc.set_control_value(node, Some(value));
        self.restyle(page);
        out.relayout = true;
        self.dispatch_into(page, out, node, "input", input_init(None))
    }

    /// A press that nothing cancelled on a slider: the value jumps there and
    /// follows the pointer until the release.
    pub(crate) fn slider_press(&self, page: &mut Page, out: &mut ScriptOutcome, node: NodeId, x: f32, y: f32) {
        if !page.is_slider(node) || !usable(&page.doc, node) {
            return;
        }
        page.pointer.controls.slider = Some((node, page.slider_now(node)));
        self.slider_move(page, out, x, y);
    }

    /// The finger of `slide` moved to viewport `(x, y)`. Returns what is left
    /// of the slide: nothing when the finger goes another way.
    pub(crate) fn slide(&self, page: &mut Page, out: &mut ScriptOutcome, slide: Slide, x: f32, y: f32) -> Option<Slide> {
        if self.held_slider(page) != Some(slide.node) {
            let Some(along) = slide.along((x, y)) else { return Some(slide) };
            if !along || page.slider_held() || !usable(&page.doc, slide.node) {
                return None;
            }
            page.pointer.controls.slider = Some((slide.node, page.slider_now(slide.node)));
        }
        self.slider_move(page, out, x, y);
        Some(slide)
    }

    pub(crate) fn slider_move(&self, page: &mut Page, out: &mut ScriptOutcome, x: f32, y: f32) {
        let Some(node) = page.pointer.controls.slider.as_ref().map(|s| s.0) else { return };
        if !usable(&page.doc, node) {
            return;
        }
        if let Some(value) = page.slider_at(self, node, x, y).filter(|value| *value != page.slider_now(node)) {
            self.set_by_user(page, out, node, &value);
        }
    }

    /// The pointer let go of the slider: `change`, if the value differs from
    /// the one before the press.
    pub(crate) fn slider_end(&self, page: &mut Page, out: &mut ScriptOutcome) {
        let Some((node, before)) = page.pointer.controls.slider.take() else { return };
        if page.doc.is_connected(node) && page.slider_now(node) != before {
            self.dispatch_into(page, out, node, "change", plain_init(false));
        }
    }

    /// The slider the pointer holds, which gets the release wherever it is.
    pub(crate) fn held_slider(&self, page: &Page) -> Option<NodeId> {
        page.pointer.controls.slider.as_ref().map(|s| s.0).filter(|&n| page.doc.is_connected(n))
    }

    /// A release outside the page.
    pub fn cancel_slider(&self, page: &mut Page) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        self.slider_end(page, &mut out);
        out
    }

    /// The default action of `key` on the focused control `node`, once its
    /// `keydown` was not cancelled. `None`: the key has none here.
    pub fn control_key_default(&self, page: &mut Page, node: NodeId, key: &str, m: Modifiers) -> Option<ControlKey> {
        if m.ctrl || m.alt || m.meta || !usable(&page.doc, node) {
            return None;
        }
        match input_type(&page.doc, node).as_deref() {
            Some("range") => self.slider_key(page, node, key).map(ControlKey::Done),
            Some("number") => self.number_key(page, node, key).map(ControlKey::Done),
            Some("radio") => self.radio_key(page, node, key).map(ControlKey::Done),
            _ => self.select_key(page, node, key),
        }
    }

    fn input_and_change(&self, page: &mut Page, node: NodeId, value: &str) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        self.set_by_user(page, &mut out, node, value);
        self.dispatch_into(page, &mut out, node, "change", plain_init(false));
        out
    }

    fn slider_key(&self, page: &mut Page, node: NodeId, key: &str) -> Option<ScriptOutcome> {
        let style = page.styles.get(node)?;
        let (rtl, upright) = (style.direction == Direction::Rtl, style.writing_mode != WritingMode::HorizontalTb);
        let (min, max) = bounds(&page.doc, node);
        let attr = |name: &str| page.doc.attr(node, name).map(str::to_string);
        let step = input_value::allowed_step("range", &attr).unwrap_or((max - min) / 100.0);
        let page_step = ((max - min) / 10.0).max(step);
        let now = page.slider_now(node);
        let at = input_value::parse_float(&now)?;
        let right = if rtl && !upright { -step } else { step };
        let up = if upright && !rtl { -step } else { step };
        let to = match key {
            "ArrowRight" => at + right,
            "ArrowLeft" => at - right,
            "ArrowUp" => at + up,
            "ArrowDown" => at - up,
            "PageUp" => at + page_step,
            "PageDown" => at - page_step,
            "Home" => min,
            "End" => max,
            _ => return None,
        };
        let value = slider_value(&page.doc, node, &input_value::float_to_string(to.clamp(min, max)));
        Some(if value == now { ScriptOutcome::default() } else { self.input_and_change(page, node, &value) })
    }

    fn number_key(&self, page: &mut Page, node: NodeId, key: &str) -> Option<ScriptOutcome> {
        let up = match key {
            "ArrowUp" => true,
            "ArrowDown" => false,
            _ => return None,
        };
        if page.doc.attr(node, "readonly").is_some() {
            return None;
        }
        // `step=any` steps by the default step.
        let attr = |name: &str| page.doc.attr(node, name).filter(|v| !(name == "step" && v.eq_ignore_ascii_case("any"))).map(str::to_string);
        let now = input_value::sanitize("number", page.doc.control_value(node).unwrap_or(""), &attr);
        let value = if now.is_empty() {
            let diff = input_value::allowed_step("number", &attr).unwrap_or(1.0) * if up { 1.0 } else { -1.0 };
            let mut from = 0.0f64;
            if let Some(min) = input_value::minimum("number", &attr) {
                from = from.max(min - diff);
            }
            if let Some(max) = input_value::maximum("number", &attr) {
                from = from.min(max - diff);
            }
            input_value::number_to_string("number", from + diff)
        } else {
            input_value::step("number", &now, 1.0, up, &attr).ok().flatten()
        };
        Some(match value.filter(|value| *value != now) {
            Some(value) => self.input_and_change(page, node, &value),
            None => ScriptOutcome::default(),
        })
    }

    /// Arrows move to the next button of the group and choose it.
    fn radio_key(&self, page: &mut Page, node: NodeId, key: &str) -> Option<ScriptOutcome> {
        let rtl = page.styles.get(node).is_some_and(|s| s.direction == Direction::Rtl);
        let forward = match key {
            "ArrowDown" => true,
            "ArrowUp" => false,
            "ArrowRight" => !rtl,
            "ArrowLeft" => rtl,
            _ => return None,
        };
        let group: Vec<NodeId> = page.radio_group(node).into_iter().filter(|&n| n == node || page.rendered_focusable(n)).collect();
        let at = group.iter().position(|&n| n == node)?;
        let next = group[(at + if forward { 1 } else { group.len() - 1 }) % group.len()];
        if next == node {
            return Some(ScriptOutcome::default());
        }
        let document = page.doc.weak_identity();
        let mut out = self.focus_element(page, Some(next));
        if document.is_for(&page.doc) && page.doc.is_connected(next) {
            out.merge(self.click_element(page, next, None, Modifiers::default()).1);
        }
        Some(out)
    }

    /// A closed drop-down: arrows and typing choose an option.
    fn select_key(&self, page: &mut Page, node: NodeId, key: &str) -> Option<ControlKey> {
        let size = page.doc.attr(node, "size").and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
        if !page.doc.is_element(node, "select") || page.doc.attr(node, "multiple").is_some() || size > 1 {
            return None;
        }
        let options = page.doc.select_options(node);
        let selected = options.iter().position(|&o| page.doc.is_option_selected(o));
        let shown = |i: usize| {
            let option = options[i];
            !page.doc.option_disabled(option) && page.doc.attr(option, "hidden").is_none()
        };
        let mut all = 0..options.len();
        let typing = page.pointer.controls.typed.as_ref().is_some_and(|(n, _, at)| *n == node && at.elapsed() < TYPEAHEAD_PAUSE);
        let chosen = match key {
            // As in other browsers there, macOS opens the list instead.
            "ArrowDown" | "ArrowUp" if cfg!(target_os = "macos") => return Some(ControlKey::OpenList),
            "ArrowLeft" | "ArrowRight" if cfg!(target_os = "macos") => None,
            "ArrowDown" | "ArrowRight" => all.find(|&i| selected.is_none_or(|s| i > s) && shown(i)),
            "ArrowUp" | "ArrowLeft" => all.rev().find(|&i| selected.is_none_or(|s| i < s) && shown(i)),
            "Home" => all.find(|&i| shown(i)),
            "End" => all.rev().find(|&i| shown(i)),
            " " if !typing => return Some(ControlKey::OpenList),
            _ if key.chars().count() == 1 => {
                let mut word = if typing { page.pointer.controls.typed.as_ref().map(|t| t.1.clone()).unwrap_or_default() } else { String::new() };
                word.push_str(&key.to_lowercase());
                page.pointer.controls.typed = Some((node, word.clone(), Instant::now()));
                // One letter, maybe repeated, walks the options starting with
                // it; a longer word may stay on the option chosen.
                let first = word.chars().next()?;
                let one = word.chars().all(|c| c == first);
                let prefix = if one { first.to_string() } else { word };
                let from = selected.map_or(0, |s| s + usize::from(one));
                (0..options.len()).map(|i| (from + i) % options.len().max(1)).find(|&i| {
                    let option = options[i];
                    let label = page.doc.attr(option, "label").map(str::to_owned).unwrap_or_else(|| page.doc.option_text(option));
                    !page.doc.option_disabled(option) && label.trim().to_lowercase().starts_with(&prefix)
                })
            }
            _ => return None,
        };
        let mut out = ScriptOutcome::default();
        if let Some(index) = chosen.filter(|&i| Some(i) != selected) {
            page.doc.set_select_index(node, Some(index));
            self.restyle(page);
            out.relayout = true;
            self.dispatch_into(page, &mut out, node, "input", input_init(None));
            self.dispatch_into(page, &mut out, node, "change", plain_init(false));
        }
        Some(ControlKey::Done(out))
    }
}

impl Page {
    /// The radio buttons that share a group with `node`, in tree order
    /// (`node` alone when it has no name).
    pub(crate) fn radio_group(&self, node: NodeId) -> Vec<NodeId> {
        let doc = &self.doc;
        let Some(name) = doc.attr(node, "name").filter(|n| !n.is_empty()) else { return vec![node] };
        let form = self.form_of(node);
        doc.descendants(form.unwrap_or(Document::ROOT))
            .filter(|&n| input_type(doc, n).as_deref() == Some("radio") && doc.attr(n, "name") == Some(name) && self.form_of(n) == form)
            .collect()
    }

    /// Tab stops once in a radio group: at its checked button, else at the
    /// first one going forward and the last going back.
    pub(crate) fn one_stop_per_radio_group(&self, candidates: &mut Vec<NodeId>, current: Option<NodeId>, forward: bool) {
        let radio = |n: NodeId| input_type(&self.doc, n).as_deref() == Some("radio");
        let mut skipped = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::new();
        for &n in candidates.iter() {
            if seen.contains(&n) || !radio(n) {
                continue;
            }
            let group = self.radio_group(n);
            let members: Vec<NodeId> = group.iter().copied().filter(|&m| candidates.contains(&m)).collect();
            let stop = current.filter(|c| group.contains(c))
                .or_else(|| group.iter().copied().find(|&m| self.doc.is_checked(m) && members.contains(&m)))
                .or_else(|| if forward { members.first() } else { members.last() }.copied());
            seen.extend(group.iter().copied());
            skipped.extend(members.into_iter().filter(|&m| Some(m) != stop));
        }
        candidates.retain(|n| !skipped.contains(n));
    }
}
